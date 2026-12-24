//! Signing in, setting up a first second factor on the way, and resetting a password.

use axum::response::Response;

use super::super::{AuthenticatorOn, FlowError, PasskeyAdded, PasswordReset, SignIn};
use super::request::Reply;
use super::*;

impl<P: SignedInFields> Call<P> {
    /// How a sign-in went on, with its cookies. Gives [`SignInReply`].
    pub async fn sign_in(&self, result: Result<SignIn, FlowError>) -> Response {
        let reply = match result {
            Err(error) => return self.refuse(error),
            Ok(SignIn::Done(session)) => {
                let reply = self.signed_in(session).await;
                return self.send(reply.map(|reply| reply.map(SignInReply::SignedIn)));
            }
            Ok(SignIn::NeedsSecondFactor(pending)) => SignInReply::SecondFactor(pending.into()),
            Ok(SignIn::NeedsFactorSetup(pending)) => SignInReply::FactorSetup(FactorSetupNeeded {
                setup_state_id: pending.setup_state_id.into_inner(),
            }),
            Ok(SignIn::NeedsEmailCode(pending)) => SignInReply::EmailCode(pending.into()),
        };
        self.answer::<SignInReply<P::Fields>>(Ok(reply))
    }

    pub(super) async fn authenticator_reply(
        &self,
        on: Result<AuthenticatorOn, FlowError>,
    ) -> Response {
        self.send(self.authenticator_on(on).await)
    }

    async fn authenticator_on(
        &self,
        on: Result<AuthenticatorOn, FlowError>,
    ) -> Result<Reply<AuthenticatorOnReply<P::Fields>>, FlowError> {
        let on = on?;
        let codes = on.recovery_codes.iter();
        let recovery_codes = codes.map(|code| code.expose().to_string()).collect();
        let session = self.added(on.added).await?;
        Ok(session.map(|session| AuthenticatorOnReply {
            recovery_codes,
            session,
        }))
    }

    pub(super) async fn passkey_reply(&self, added: Result<PasskeyAdded, FlowError>) -> Response {
        self.send(self.passkey_added(added).await)
    }

    async fn passkey_added(
        &self,
        added: Result<PasskeyAdded, FlowError>,
    ) -> Result<Reply<PasskeyAddedReply<P::Fields>>, FlowError> {
        let added = added?;
        let passkey_id = added.passkey.into_inner();
        let session = self.added(added.added).await?;
        Ok(session.map(|session| PasskeyAddedReply {
            passkey_id,
            session,
        }))
    }
}

/// Email a code to an address, whether or not it has an account. Gives [`AttemptStarted`].
pub async fn email_entry_start<P: SignedInFields>(
    call: Call<P>,
    JsonBody(ask): JsonBody<AddressRequest>,
) -> Response {
    let resend = ask.resend.map(Into::into);
    let started = call
        .accounts()
        .email_entry_start(&call.caller, &ask.email, resend)
        .await;
    call.answer(started.map(AttemptStarted::from))
}

/// Sign in with the code, or create the account. Gives [`SignedInReply`].
pub async fn email_entry_finish<P: SignedInFields>(
    call: Call<P>,
    JsonBody(ask): JsonBody<EmailEntryFinish<P::SignUp>>,
) -> Response {
    let second = ask.second_factor_code.as_deref();
    let finished = call
        .accounts()
        .email_entry_finish(
            &call.caller,
            ask.attempt_id.into(),
            &ask.code,
            second,
            ask.answers.as_ref(),
        )
        .await;
    call.signed_in_reply(finished).await
}

/// Gives [`SignInReply`].
pub async fn password_sign_in<P: SignedInFields>(
    call: Call<P>,
    JsonBody(ask): JsonBody<PasswordSignIn>,
) -> Response {
    let signed_in = call
        .accounts()
        .password_sign_in(&call.caller, &ask.email, &ask.password, ask.second_factor)
        .await;
    call.sign_in(signed_in).await
}

/// The second step, with a code from the app, a recovery code or an emailed one. Gives
/// [`SignInReply`].
pub async fn second_factor<P: SignedInFields>(
    call: Call<P>,
    JsonBody(ask): JsonBody<SecondFactorCode>,
) -> Response {
    let signed_in = call
        .accounts()
        .second_factor(&call.caller, ask.login_state_id.into(), &ask.code)
        .await;
    call.sign_in(signed_in).await
}

/// Email a code for the second step instead, or again. Gives [`SecondFactorNeeded`] with a
/// new `login_state_id`.
pub async fn second_factor_by_email<P: SignedInFields>(
    call: Call<P>,
    JsonBody(ask): JsonBody<SecondFactorByEmail>,
) -> Response {
    let pending = call
        .accounts()
        .second_factor_by_email(&call.caller, ask.login_state_id.into())
        .await;
    call.answer(pending.map(SecondFactorNeeded::from))
}

/// Gives [`AuthenticatorSetupReply`].
pub async fn first_authenticator_start<P: SignedInFields>(
    call: Call<P>,
    JsonBody(ask): JsonBody<FactorSetupStart>,
) -> Response {
    let setup = call
        .accounts()
        .start_authenticator_at_sign_in(&call.caller, ask.setup_state_id.into())
        .await;
    call.answer(setup.map(AuthenticatorSetupReply::from))
}

/// Turn it on and finish the sign-in. Gives [`AuthenticatorOnReply`].
pub async fn first_authenticator_finish<P: SignedInFields>(
    call: Call<P>,
    JsonBody(ask): JsonBody<AuthenticatorFinish>,
) -> Response {
    let on = call
        .accounts()
        .finish_authenticator_at_sign_in(&call.caller, ask.setup_state_id.into(), &ask.code)
        .await;
    call.authenticator_reply(on).await
}

/// Gives [`PasskeyCreationReply`].
pub async fn first_passkey_start<P: SignedInFields>(
    call: Call<P>,
    JsonBody(ask): JsonBody<FactorSetupStart>,
) -> Response {
    let creation = call
        .accounts()
        .add_passkey_at_sign_in_start(&call.caller, ask.setup_state_id.into())
        .await;
    call.answer(creation.map(PasskeyCreationReply::from))
}

/// Store it and finish the sign-in. Gives [`PasskeyAddedReply`].
pub async fn first_passkey_finish<P: SignedInFields>(
    call: Call<P>,
    JsonBody(ask): JsonBody<PasskeyCreated>,
) -> Response {
    let added = call
        .accounts()
        .add_passkey_at_sign_in_finish(
            &call.caller,
            ask.challenge_id.into(),
            &ask.credential,
            ask.name.as_deref(),
        )
        .await;
    call.passkey_reply(added).await
}

/// Start signing in with a passkey. Gives [`PasskeyChallengeReply`].
pub async fn passkey_start<P: SignedInFields>(
    call: Call<P>,
    JsonBody(ask): JsonBody<PasskeyStart>,
) -> Response {
    let challenge = call
        .accounts()
        .passkey_start(&call.caller, ask.email.as_deref())
        .await;
    call.answer(challenge.map(PasskeyChallengeReply::from))
}

/// Gives [`SignedInReply`].
pub async fn passkey_finish<P: SignedInFields>(
    call: Call<P>,
    JsonBody(ask): JsonBody<PasskeyAnswer>,
) -> Response {
    let finished = call
        .accounts()
        .passkey_finish(&call.caller, ask.challenge_id.into(), &ask.credential)
        .await;
    call.signed_in_reply(finished).await
}

/// Email a reset code, if the address has an account. Gives [`AttemptStarted`].
pub async fn reset_start<P: SignedInFields>(
    call: Call<P>,
    JsonBody(ask): JsonBody<AddressRequest>,
) -> Response {
    let resend = ask.resend.map(Into::into);
    let started = call
        .accounts()
        .reset_start(&call.caller, &ask.email, resend)
        .await;
    call.answer(started.map(AttemptStarted::from))
}

/// Gives [`ProofReply`], for [`reset_finish`].
pub async fn reset_verify<P: SignedInFields>(
    call: Call<P>,
    JsonBody(ask): JsonBody<ResetVerify>,
) -> Response {
    let proof = call
        .accounts()
        .reset_verify(&call.caller, ask.attempt_id.into(), &ask.code)
        .await;
    call.answer(proof.map(ProofReply::from))
}

/// Set the new password. It signs nobody in. Gives [`ResetDone`].
pub async fn reset_finish<P: SignedInFields>(
    call: Call<P>,
    JsonBody(ask): JsonBody<ResetFinish>,
) -> Response {
    let reset = call
        .accounts()
        .reset_finish(&call.caller, ask.proof_id.into(), &ask.password)
        .await;
    call.answer(reset.map(|PasswordReset { first_proof, .. }| ResetDone {
        first_proof: first_proof.map(Into::into),
    }))
}
