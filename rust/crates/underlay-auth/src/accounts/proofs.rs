//! Which proofs start or raise a session.
//!
//! Underlay does not own the code that checks proofs until build steps 4 to 9.
//! Until then that code states what it checked, and only what is listed here can
//! be stated.

use underlay_core::Uuid;

use super::live::{passkey_is_second_factor, Enrolled};
use super::refusal::refused;
use super::types::{FlowError, Method, SecondFactor, SignInPolicy};

/// An emailed code that was entered correctly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmailedCode {
    /// Where the code was sent. It counts only while it is the account's address.
    pub address: String,
    /// The code's ID, for the product's records.
    pub id: Option<Uuid>,
}

/// A correct code from the account's authenticator, or one of its recovery codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthenticatorProof {
    Code,
    RecoveryCode,
}

impl AuthenticatorProof {
    pub(super) fn method(self) -> Method {
        match self {
            Self::Code => Method::Authenticator,
            Self::RecoveryCode => Method::RecoveryCode,
        }
    }
}

/// The second proof given after a password.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PasswordSecond {
    Authenticator(AuthenticatorProof),
    /// Counts only where the policy accepts it as this account's second factor.
    EmailCode(EmailedCode),
}

/// Everything a sign-in checked. There is no other way to start a session.
///
/// `credential` is the ID of the row in `auth.credential`. Google has no second
/// proof, because it cannot carry one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignInProofs {
    /// With user verification. Enough by itself, so state only this even if the
    /// person entered a password as well.
    Passkey {
        credential: Uuid,
    },
    EmailCode {
        code: EmailedCode,
        second: Option<AuthenticatorProof>,
    },
    Google {
        credential: Uuid,
    },
    Password {
        second: Option<PasswordSecond>,
    },
}

/// The second factor that raises a live session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RaiseProof {
    Authenticator(AuthenticatorProof),
    Passkey {
        credential: Uuid,
    },
    /// Counts only in a session that began with a password, where the policy
    /// accepts it as this account's second factor.
    EmailCode(EmailedCode),
}

impl RaiseProof {
    pub(super) fn method(&self) -> Method {
        match self {
            Self::Authenticator(proof) => proof.method(),
            Self::Passkey { .. } => Method::Passkey,
            Self::EmailCode(_) => Method::EmailCode,
        }
    }

    /// The refusal for a proof that is wrong, old or used.
    pub(super) fn not_good(&self, reason: &'static str) -> FlowError {
        refused(
            match self {
                Self::Passkey { .. } => "auth.challenge_invalid",
                Self::Authenticator(_) | Self::EmailCode(_) => "auth.2fa_invalid",
            },
            reason,
        )
    }

    pub(super) fn check(
        &self,
        policy: &SignInPolicy,
        enrolled: &Enrolled,
        address: &str,
        began_with_password: bool,
    ) -> Result<(), FlowError> {
        match self {
            Self::Authenticator(_) if !enrolled.authenticator => {
                Err(refused("auth.2fa_not_set_up", "no_authenticator"))
            }
            Self::Authenticator(_) => Ok(()),
            Self::Passkey { credential } => {
                if enrolled.passkeys.is_empty() || !passkey_is_second_factor(policy) {
                    Err(refused("auth.2fa_not_set_up", "no_passkey_second_factor"))
                } else if !enrolled.passkeys.contains(credential) {
                    Err(refused(
                        "auth.passkey_credential_not_found",
                        "proof_not_on_account",
                    ))
                } else if !policy.passkey {
                    Err(refused(
                        "auth.passkey_authentication_failed",
                        "method_not_allowed",
                    ))
                } else {
                    Ok(())
                }
            }
            Self::EmailCode(code) => {
                if !began_with_password || !enrolled.accepts_email(policy) {
                    Err(refused("auth.forbidden", "email_not_a_second_factor"))
                } else if fold_address(&code.address) != address {
                    Err(self.not_good("address_changed"))
                } else {
                    Ok(())
                }
            }
        }
    }
}

impl SignInProofs {
    pub(super) fn methods(&self) -> Vec<Method> {
        match self {
            Self::Passkey { .. } => vec![Method::Passkey],
            Self::Google { .. } => vec![Method::Google],
            Self::EmailCode { second, .. } => std::iter::once(Method::EmailCode)
                .chain(second.map(AuthenticatorProof::method))
                .collect(),
            Self::Password { second } => std::iter::once(Method::Password)
                .chain(second.as_ref().map(|second| match second {
                    PasswordSecond::Authenticator(proof) => proof.method(),
                    PasswordSecond::EmailCode(_) => Method::EmailCode,
                }))
                .collect(),
        }
    }

    /// Whether someone the account already knows gave the emailed code: a password, or
    /// its authenticator or recovery code, came with it.
    pub(super) fn shows_more_than_the_mailbox(&self) -> bool {
        matches!(
            self,
            Self::EmailCode {
                second: Some(_),
                ..
            } | Self::Password { .. }
        )
    }

    pub(super) fn email_code(&self) -> Option<Uuid> {
        match self {
            Self::EmailCode { code, .. }
            | Self::Password {
                second: Some(PasswordSecond::EmailCode(code)),
            } => code.id,
            _ => None,
        }
    }

    /// The refusal for a proof that is wrong, old or used. Each way of signing in
    /// already has one, so a proof that stopped counting looks like any other.
    pub(super) fn not_good(&self, reason: &'static str) -> FlowError {
        refused(
            match self {
                Self::Passkey { .. } => "auth.passkey_authentication_failed",
                Self::EmailCode { .. } => "auth.email_entry.invalid",
                Self::Password { second: None } => "auth.wrong_credentials",
                Self::Google { .. } | Self::Password { second: Some(_) } => {
                    "auth.challenge_invalid"
                }
            },
            reason,
        )
    }

    /// The refusal for an account that may not sign in. Email entry hides why.
    pub(super) fn account_refused(&self, code: &'static str, reason: &'static str) -> FlowError {
        match self {
            Self::EmailCode { .. } => self.not_good(reason),
            _ => refused(code, reason),
        }
    }

    /// Whether what was proved is still on the account.
    pub(super) fn check_still_there(
        &self,
        enrolled: &Enrolled,
        address: &str,
    ) -> Result<(), FlowError> {
        let there = match self {
            Self::Passkey { credential } => enrolled.passkeys.contains(credential),
            Self::Google { credential } => enrolled.google.contains(credential),
            Self::EmailCode { .. } => true,
            Self::Password { .. } => enrolled.password,
        };
        if !there {
            return Err(self.not_good("proof_not_on_account"));
        }
        match self {
            Self::EmailCode { code, .. }
            | Self::Password {
                second: Some(PasswordSecond::EmailCode(code)),
            } if fold_address(&code.address) != address => {
                return Err(self.not_good("address_changed"));
            }
            _ => {}
        }
        if let Self::EmailCode {
            second: Some(_), ..
        }
        | Self::Password {
            second: Some(PasswordSecond::Authenticator(_)),
        } = self
        {
            if !enrolled.authenticator {
                return Err(self.not_good("authenticator_not_on_account"));
            }
        }
        Ok(())
    }

    /// The contract's proofs table.
    pub(super) fn check_policy(
        &self,
        policy: &SignInPolicy,
        enrolled: &Enrolled,
        second_factor_requested: bool,
    ) -> Result<(), FlowError> {
        const NOT_ALLOWED: &str = "method_not_allowed";
        let allowed = match self {
            Self::Passkey { .. } => policy.passkey,
            Self::EmailCode { .. } => policy.email_entry,
            Self::Google { .. } => policy.google,
            Self::Password { .. } => policy.password,
        };
        if !allowed {
            return Err(match self {
                Self::Google { .. } => refused("auth.2fa_required", NOT_ALLOWED),
                Self::Password { .. } => refused("auth.wrong_credentials", NOT_ALLOWED),
                _ => self.not_good(NOT_ALLOWED),
            });
        }

        match self {
            // User verification makes it two factors in one.
            Self::Passkey { .. } => Ok(()),
            Self::EmailCode {
                second: Some(_), ..
            }
            | Self::Password {
                second: Some(PasswordSecond::Authenticator(_)),
            } => Ok(()),
            Self::Password {
                second: Some(PasswordSecond::EmailCode(_)),
            } => {
                if enrolled.accepts_email(policy) {
                    Ok(())
                } else {
                    Err(refused("auth.forbidden", "email_not_a_second_factor"))
                }
            }
            Self::EmailCode { second: None, .. }
            | Self::Google { .. }
            | Self::Password { second: None } => {
                let enough = match policy.second_factor {
                    SecondFactor::Always => false,
                    SecondFactor::WhenEnrolled => !enrolled.authenticator,
                    SecondFactor::ForAreas => true,
                };
                if enough && !second_factor_requested {
                    Ok(())
                } else {
                    Err(refused("auth.2fa_required", "second_factor_missing"))
                }
            }
        }
    }
}

/// The stored form of an address: outer spaces trimmed, and only `A`–`Z` folded.
///
/// Use it before you store an address or look one up in `auth.users.email`.
pub fn fold_address(address: &str) -> String {
    address.trim_matches(' ').to_ascii_lowercase()
}
