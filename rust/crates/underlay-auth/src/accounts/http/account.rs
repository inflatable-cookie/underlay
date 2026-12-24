//! What someone does to their account in a session.

use axum::extract::Path;
use axum::http::header;
use axum::response::Response;
use chrono::{DateTime, Utc};
use underlay_core::Uuid;
use underlay_http::{
    etag_header_value, if_match_matches, parse_uuid_path, strong_etag_for_version,
};

use super::super::action_proofs::check_action;
use super::super::refusal::refused;
use super::super::{Action, ChangeWith, FlowError, Purpose};
use super::request::private;
use super::*;

/// The `ETag` that stands for an account row, for an app that sends it with a reply of its
/// own. `updated_at` is the row's.
pub fn account_etag(account: Uuid, updated_at: DateTime<Utc>) -> String {
    strong_etag_for_version("account", account, updated_at.timestamp_micros())
}

/// Only a purpose that gives a proof. Codes to sign in have their own handlers.
fn purpose(named: &str) -> Result<Purpose, FlowError> {
    let unknown = |_| refused("auth.bad_request", "unknown_purpose");
    named.parse().map_err(unknown)
}

impl<P: SignedInFields> InSession<P> {
    fn action<'a>(
        &self,
        purpose: &'a Purpose,
        target: Option<&'a str>,
    ) -> Result<Action<'a>, FlowError> {
        let action = Action {
            account: self.account,
            session: self.session,
            purpose,
            target,
        };
        check_action(&action)?;
        Ok(action)
    }

    /// 204, and no cookies if this browser's session went with it.
    pub(super) fn ended_here(&self, result: Result<(), FlowError>, here: bool) -> Response {
        let over = result.is_ok() && here && !self.in_body;
        let response = self.done(result);
        if over {
            self.forget(response)
        } else {
            response
        }
    }
}

/// The person's address and sign-in methods. Gives [`MethodsReply`] with an `ETag`. Mount it
/// for GET.
pub async fn methods<P: SignedInFields>(call: InSession<P>) -> Response {
    let found = match call.accounts().sign_in_methods(call.account).await {
        Ok(found) => found,
        Err(error) => return call.refuse(error),
    };
    let etag = etag_header_value(&account_etag(call.account, found.updated_at));
    let mut response = call.answer(Ok(MethodsReply::from(found)));
    if let Some(etag) = etag {
        response.headers_mut().insert(header::ETAG, etag);
    }
    response
}

/// Email a code that proves the account's address. Gives [`CodeSentReply`].
pub async fn verify_email_start<P: SignedInFields>(call: InSession<P>) -> Response {
    let sent = call
        .accounts()
        .verify_email_start(&call.caller, call.account, call.session)
        .await;
    call.answer(sent.map(CodeSentReply::from))
}

/// Gives 204.
pub async fn verify_email_finish<P: SignedInFields>(
    call: InSession<P>,
    JsonBody(ask): JsonBody<TypedCode>,
) -> Response {
    let verified = call
        .accounts()
        .verify_email_finish(&call.caller, call.account, call.session, &ask.code)
        .await;
    call.done(verified)
}

/// Email a code for one action. Gives [`CodeSentReply`].
pub async fn request_code<P: SignedInFields>(
    call: InSession<P>,
    JsonBody(ask): JsonBody<ActionRequest>,
) -> Response {
    let sent = async {
        let purpose = purpose(&ask.purpose)?;
        let action = call.action(&purpose, ask.target.as_deref())?;
        let accounts = call.accounts();
        accounts
            .request_code(&call.caller, call.account, &purpose, action.target)
            .await
    };
    call.answer(sent.await.map(CodeSentReply::from))
}

/// Exchange that code for a proof. Gives [`ProofReply`].
pub async fn prove_by_code<P: SignedInFields>(
    call: InSession<P>,
    JsonBody(ask): JsonBody<ActionCode>,
) -> Response {
    let proof = async {
        let purpose = purpose(&ask.purpose)?;
        let action = call.action(&purpose, ask.target.as_deref())?;
        let accounts = call.accounts();
        accounts
            .prove_by_code(&call.caller, &action, &ask.code)
            .await
    };
    call.answer(proof.await.map(ProofReply::from))
}

/// The same with an authenticator or recovery code. Gives [`ProofReply`].
pub async fn prove_by_authenticator<P: SignedInFields>(
    call: InSession<P>,
    JsonBody(ask): JsonBody<ActionCode>,
) -> Response {
    let proof = async {
        let purpose = purpose(&ask.purpose)?;
        let action = call.action(&purpose, ask.target.as_deref())?;
        let accounts = call.accounts();
        accounts
            .prove_by_authenticator(&call.caller, &action, &ask.code)
            .await
    };
    call.answer(proof.await.map(ProofReply::from))
}

/// The same with the password. Gives [`ProofReply`].
pub async fn prove_by_password<P: SignedInFields>(
    call: InSession<P>,
    JsonBody(ask): JsonBody<ActionPassword>,
) -> Response {
    let proof = async {
        let purpose = purpose(&ask.purpose)?;
        let action = call.action(&purpose, ask.target.as_deref())?;
        let accounts = call.accounts();
        accounts
            .prove_by_password(&call.caller, &action, &ask.password)
            .await
    };
    call.answer(proof.await.map(ProofReply::from))
}

/// Gives [`PasskeyChallengeReply`], for [`prove_by_passkey_finish`].
pub async fn prove_by_passkey_start<P: SignedInFields>(
    call: InSession<P>,
    JsonBody(ask): JsonBody<ActionRequest>,
) -> Response {
    let challenge = async {
        let purpose = purpose(&ask.purpose)?;
        let action = call.action(&purpose, ask.target.as_deref())?;
        let accounts = call.accounts();
        accounts.prove_by_passkey_start(&call.caller, &action).await
    };
    call.answer(challenge.await.map(PasskeyChallengeReply::from))
}

/// Gives [`ProofReply`].
pub async fn prove_by_passkey_finish<P: SignedInFields>(
    call: InSession<P>,
    JsonBody(ask): JsonBody<ActionPasskey>,
) -> Response {
    let proof = async {
        let purpose = purpose(&ask.purpose)?;
        let action = call.action(&purpose, ask.target.as_deref())?;
        let id = ask.challenge_id.into();
        let accounts = call.accounts();
        accounts
            .prove_by_passkey_finish(&call.caller, &action, id, &ask.credential)
            .await
    };
    call.answer(proof.await.map(ProofReply::from))
}

/// Raise the session with an authenticator or recovery code. Gives [`SignedInReply`].
pub async fn raise_by_authenticator<P: SignedInFields>(
    call: InSession<P>,
    JsonBody(ask): JsonBody<TypedCode>,
) -> Response {
    let raised = call
        .accounts()
        .raise_by_authenticator(&call.caller, call.account, call.session, &ask.code)
        .await;
    call.renewed_reply(raised).await
}

/// Gives [`CodeSentReply`].
pub async fn raise_by_email_start<P: SignedInFields>(call: InSession<P>) -> Response {
    let sent = call
        .accounts()
        .raise_by_email_start(&call.caller, call.account, call.session)
        .await;
    call.answer(sent.map(CodeSentReply::from))
}

/// Gives [`SignedInReply`].
pub async fn raise_by_email_finish<P: SignedInFields>(
    call: InSession<P>,
    JsonBody(ask): JsonBody<TypedCode>,
) -> Response {
    let raised = call
        .accounts()
        .raise_by_email_finish(&call.caller, call.account, call.session, &ask.code)
        .await;
    call.renewed_reply(raised).await
}

/// Gives [`PasskeyChallengeReply`].
pub async fn raise_by_passkey_start<P: SignedInFields>(call: InSession<P>) -> Response {
    let challenge = call
        .accounts()
        .raise_by_passkey_start(&call.caller, call.account, call.session)
        .await;
    call.answer(challenge.map(PasskeyChallengeReply::from))
}

/// Gives [`SignedInReply`].
pub async fn raise_by_passkey_finish<P: SignedInFields>(
    call: InSession<P>,
    JsonBody(ask): JsonBody<PasskeyAnswer>,
) -> Response {
    let id = ask.challenge_id.into();
    let raised = call
        .accounts()
        .raise_by_passkey_finish(
            &call.caller,
            call.account,
            call.session,
            id,
            &ask.credential,
        )
        .await;
    call.renewed_reply(raised).await
}

/// Gives [`AuthenticatorSetupReply`].
pub async fn authenticator_start<P: SignedInFields>(
    call: InSession<P>,
    JsonBody(ask): JsonBody<MayProve>,
) -> Response {
    let proof = ask.proof_id.map(Into::into);
    let setup = call
        .accounts()
        .start_authenticator(&call.caller, call.account, call.session, proof)
        .await;
    call.answer(setup.map(AuthenticatorSetupReply::from))
}

/// Turn it on, and raise the session. Gives [`AuthenticatorOnReply`].
pub async fn authenticator_finish<P: SignedInFields>(
    call: InSession<P>,
    JsonBody(ask): JsonBody<AuthenticatorFinish>,
) -> Response {
    let id = ask.setup_state_id.into();
    let on = call
        .accounts()
        .finish_authenticator(&call.caller, call.account, call.session, id, &ask.code)
        .await;
    call.authenticator_reply(on).await
}

/// Gives 204.
pub async fn authenticator_remove<P: SignedInFields>(
    call: InSession<P>,
    JsonBody(ask): JsonBody<Proved>,
) -> Response {
    let proof = ask.proof_id.into();
    let removed = call
        .accounts()
        .remove_authenticator(&call.caller, call.account, call.session, proof)
        .await;
    call.done(removed)
}

/// Gives [`PasskeyCreationReply`].
pub async fn passkey_add_start<P: SignedInFields>(
    call: InSession<P>,
    JsonBody(ask): JsonBody<MayProve>,
) -> Response {
    let proof = ask.proof_id.map(Into::into);
    let creation = call
        .accounts()
        .add_passkey_start(&call.caller, call.account, call.session, proof)
        .await;
    call.answer(creation.map(PasskeyCreationReply::from))
}

/// Gives [`PasskeyAddedReply`].
pub async fn passkey_add_finish<P: SignedInFields>(
    call: InSession<P>,
    JsonBody(ask): JsonBody<PasskeyCreated>,
) -> Response {
    let added = call
        .accounts()
        .add_passkey_finish(
            &call.caller,
            call.account,
            call.session,
            ask.challenge_id.into(),
            &ask.credential,
            ask.name.as_deref(),
        )
        .await;
    call.passkey_reply(added).await
}

/// Name the passkey whose ID is the only parameter of the path. Gives 204.
pub async fn passkey_rename<P: SignedInFields>(
    call: InSession<P>,
    Path(passkey): Path<String>,
    JsonBody(ask): JsonBody<PasskeyName>,
) -> Response {
    let passkey = match parse_uuid_path(&passkey, "passkey") {
        Ok(passkey) => passkey,
        Err(response) => return private(response),
    };
    let renamed = call
        .accounts()
        .rename_passkey(call.account, call.session, passkey, ask.name.as_deref())
        .await;
    call.done(renamed)
}

/// Remove the passkey whose ID is the only parameter of the path. Gives 204.
pub async fn passkey_remove<P: SignedInFields>(
    call: InSession<P>,
    Path(passkey): Path<String>,
    JsonBody(ask): JsonBody<Proved>,
) -> Response {
    let passkey = match parse_uuid_path(&passkey, "passkey") {
        Ok(passkey) => passkey,
        Err(response) => return private(response),
    };
    let proof = ask.proof_id.into();
    let removed = call
        .accounts()
        .remove_passkey(&call.caller, call.account, call.session, passkey, proof)
        .await;
    call.done(removed)
}

/// Give the account its first password. Gives 204.
pub async fn password_set<P: SignedInFields>(
    call: InSession<P>,
    JsonBody(ask): JsonBody<PasswordSet>,
) -> Response {
    let proof = ask.proof_id.map(Into::into);
    let set = call
        .accounts()
        .set_password(
            &call.caller,
            call.account,
            call.session,
            &ask.password,
            proof,
        )
        .await;
    call.done(set)
}

/// Change the password. It ends every session, this one too, so the person signs in again.
/// Gives 204.
pub async fn password_change<P: SignedInFields>(
    call: InSession<P>,
    JsonBody(ask): JsonBody<PasswordChange>,
) -> Response {
    let with = match (&ask.current_password, ask.proof_id) {
        (Some(current), None) => ChangeWith::CurrentPassword(current),
        (None, Some(proof)) => ChangeWith::Proof(proof.into()),
        _ => return call.refuse(refused("auth.bad_request", "one_of_password_or_proof")),
    };
    let changed = call
        .accounts()
        .change_password(
            &call.caller,
            call.account,
            call.session,
            with,
            &ask.password,
        )
        .await;
    call.ended_here(changed, true)
}

/// Email a code to the address the account may move to. It needs `If-Match` with the `ETag`
/// from [`methods`]. Gives [`EmailChangeStarted`].
pub async fn email_change_start<P: SignedInFields>(
    call: InSession<P>,
    JsonBody(ask): JsonBody<EmailChangeStart>,
) -> Response {
    let started = async {
        if !call.headers.contains_key(header::IF_MATCH) {
            return Err(refused("resource.precondition_required", "no_if_match"));
        }
        let seen = call.accounts().sign_in_methods(call.account).await?;
        let etag = account_etag(call.account, seen.updated_at);
        if !if_match_matches(&call.headers, &etag) {
            return Err(refused("resource.precondition_failed", "if_match_is_old"));
        }
        let proof = ask.proof_id.into();
        let accounts = call.accounts();
        accounts
            .change_email_start(
                &call.caller,
                call.account,
                call.session,
                proof,
                seen.updated_at,
                &ask.email,
            )
            .await
    };
    call.answer(started.await.map(EmailChangeStarted::from))
}

/// Move the account to the new address. Gives 204.
pub async fn email_change_finish<P: SignedInFields>(
    call: InSession<P>,
    JsonBody(ask): JsonBody<EmailChangeFinish>,
) -> Response {
    let id = ask.challenge_id.into();
    let changed = call
        .accounts()
        .change_email_finish(&call.caller, call.account, call.session, id, &ask.code)
        .await;
    call.done(changed)
}
