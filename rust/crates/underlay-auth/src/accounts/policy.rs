//! One policy from several roles, and what it accepts.

use std::{collections::BTreeSet, fmt, num::NonZeroU32};

use super::product::AccountProduct;
use super::types::{EmailFactor, FactorSetup, SecondFactor, SignInPolicy};

impl SignInPolicy {
    /// The rules of someone who has both roles: the stricter answer, field by field.
    #[must_use]
    pub fn combine(&self, other: &Self) -> Self {
        Self {
            password: self.password && other.password,
            passkey: self.passkey && other.passkey,
            email_entry: self.email_entry && other.email_entry,
            google: self.google && other.google,
            second_factor: match (self.second_factor, other.second_factor) {
                (SecondFactor::Always, _) | (_, SecondFactor::Always) => SecondFactor::Always,
                (SecondFactor::ForAreas, _) | (_, SecondFactor::ForAreas) => SecondFactor::ForAreas,
                (SecondFactor::WhenEnrolled, SecondFactor::WhenEnrolled) => {
                    SecondFactor::WhenEnrolled
                }
            },
            factor_setup: match (self.factor_setup, other.factor_setup) {
                (FactorSetup::AnyTime, FactorSetup::AnyTime) => FactorSetup::AnyTime,
                _ => FactorSetup::WhileOpen,
            },
            email_as_second_factor: match (
                self.email_as_second_factor,
                other.email_as_second_factor,
            ) {
                (EmailFactor::Never, _) | (_, EmailFactor::Never) => EmailFactor::Never,
                (EmailFactor::WhenNoneEnrolled, _) | (_, EmailFactor::WhenNoneEnrolled) => {
                    EmailFactor::WhenNoneEnrolled
                }
                (EmailFactor::Always, EmailFactor::Always) => EmailFactor::Always,
            },
            change_own_email: self.change_own_email && other.change_own_email,
            session_limit: lowest(self.session_limit, other.session_limit),
        }
    }

    /// Whether some methods could together satisfy this policy. Google cannot
    /// carry a second factor. Everything else can, or needs none.
    fn has_way_in(&self) -> bool {
        self.passkey
            || self.password
            || self.email_entry
            || (self.google && self.second_factor != SecondFactor::Always)
    }
}

fn lowest(a: Option<NonZeroU32>, b: Option<NonZeroU32>) -> Option<NonZeroU32> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (limit, None) | (None, limit) => limit,
    }
}

/// The policy for an account with these roles. An unknown role counts as
/// `SignInPolicy::default()`, and so does having none.
pub(super) fn policy_for_roles<P: AccountProduct>(product: &P, roles: &[String]) -> SignInPolicy {
    roles
        .iter()
        .map(|role| product.policy_for(role).unwrap_or_default())
        .reduce(|all, one| all.combine(&one))
        .unwrap_or_default()
}

/// Something in a product's roles or policies that would lock people out.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum PolicyProblem {
    /// Accounts with no role. Return a named base role for them.
    NoRoles,
    /// `policy_for` does not know this role, so it gets the strictest policy.
    UnknownRole(String),
    /// No method, or pair of methods, satisfies these roles together.
    NoWayIn(Vec<String>),
}

impl fmt::Display for PolicyProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoRoles => write!(f, "an account has no role; return a named base role"),
            Self::UnknownRole(role) => write!(f, "role `{role}` has no policy"),
            Self::NoWayIn(roles) => {
                write!(
                    f,
                    "roles `{}` together leave no way to sign in",
                    roles.join("`, `")
                )
            }
        }
    }
}

/// Every problem [`check_policies`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyCheckError(pub Vec<PolicyProblem>);

impl fmt::Display for PolicyCheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "sign-in policies would lock people out:")?;
        for problem in &self.0 {
            write!(f, "\n- {problem}")?;
        }
        Ok(())
    }
}

impl std::error::Error for PolicyCheckError {}

/// Check the product's policies against the role lists it has in use, one list
/// per kind of account.
///
/// Run it in the product's tests, and on real data before adopting a step that
/// moves a way of signing in.
///
/// # Errors
///
/// [`PolicyCheckError`] with each unknown role, empty list and combination that
/// leaves no way in, once each.
pub fn check_policies<P, L, R>(product: &P, role_lists: L) -> Result<(), PolicyCheckError>
where
    P: AccountProduct,
    L: IntoIterator<Item = R>,
    R: IntoIterator,
    R::Item: Into<String>,
{
    let mut problems = BTreeSet::new();
    for roles in role_lists {
        let roles: BTreeSet<String> = roles.into_iter().map(Into::into).collect();
        let roles: Vec<String> = roles.into_iter().collect();
        if roles.is_empty() {
            problems.insert(PolicyProblem::NoRoles);
        }
        for role in &roles {
            if product.policy_for(role).is_none() {
                problems.insert(PolicyProblem::UnknownRole(role.clone()));
            }
        }
        if !policy_for_roles(product, &roles).has_way_in() {
            problems.insert(PolicyProblem::NoWayIn(roles));
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(PolicyCheckError(problems.into_iter().collect()))
    }
}
