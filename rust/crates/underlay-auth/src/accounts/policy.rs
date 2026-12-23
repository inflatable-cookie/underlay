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

    /// Whether a first second factor can be added only while the set-up window is open.
    /// Under `WhenEnrolled` a second factor opens nothing, so there is nothing to guard.
    pub(super) fn keeps_window(&self) -> bool {
        self.second_factor != SecondFactor::WhenEnrolled
            && self.factor_setup == FactorSetup::WhileOpen
    }

    /// Whether an account with this policy has to have a second factor.
    pub(super) fn needs_second_factor(&self) -> bool {
        self.second_factor == SecondFactor::Always || self.keeps_window()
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

/// Something in a product's roles or policies that would lock people out, or let
/// them in too easily.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum PolicyProblem {
    /// Accounts with no role. Return a named base role for them.
    NoRoles,
    /// `policy_for` does not know this role, so it gets the strictest policy.
    UnknownRole(String),
    /// No method, or pair of methods, satisfies these roles together.
    NoWayIn(Vec<String>),
    /// Some roles say `WhenEnrolled` and others `ForAreas`. Someone with one of each
    /// would get `ForAreas`, and sign in without the authenticator the first role
    /// asks for. Use one or the other throughout the app.
    MixedSecondFactor {
        when_enrolled: Vec<String>,
        for_areas: Vec<String>,
    },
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
            Self::MixedSecondFactor {
                when_enrolled,
                for_areas,
            } => write!(
                f,
                "roles `{}` use `WhenEnrolled` and `{}` use `ForAreas`; use one or the other",
                when_enrolled.join("`, `"),
                for_areas.join("`, `")
            ),
        }
    }
}

/// Every problem [`check_policies`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyCheckError(pub Vec<PolicyProblem>);

impl fmt::Display for PolicyCheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "sign-in policies need changing:")?;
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
/// leaves no way in, once each. Also if the app's roles use both `WhenEnrolled` and
/// `ForAreas`, even if nobody has one of each yet.
pub fn check_policies<P, L, R>(product: &P, role_lists: L) -> Result<(), PolicyCheckError>
where
    P: AccountProduct,
    L: IntoIterator<Item = R>,
    R: IntoIterator,
    R::Item: Into<String>,
{
    let mut problems = BTreeSet::new();
    let (mut when_enrolled, mut for_areas) = (BTreeSet::new(), BTreeSet::new());
    for roles in role_lists {
        let roles: BTreeSet<String> = roles.into_iter().map(Into::into).collect();
        let roles: Vec<String> = roles.into_iter().collect();
        if roles.is_empty() {
            problems.insert(PolicyProblem::NoRoles);
        }
        for role in &roles {
            match product.policy_for(role).map(|policy| policy.second_factor) {
                None => {
                    problems.insert(PolicyProblem::UnknownRole(role.clone()));
                }
                Some(SecondFactor::WhenEnrolled) => {
                    when_enrolled.insert(role.clone());
                }
                Some(SecondFactor::ForAreas) => {
                    for_areas.insert(role.clone());
                }
                Some(SecondFactor::Always) => {}
            }
        }
        if !policy_for_roles(product, &roles).has_way_in() {
            problems.insert(PolicyProblem::NoWayIn(roles));
        }
    }
    if !when_enrolled.is_empty() && !for_areas.is_empty() {
        problems.insert(PolicyProblem::MixedSecondFactor {
            when_enrolled: when_enrolled.into_iter().collect(),
            for_areas: for_areas.into_iter().collect(),
        });
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(PolicyCheckError(problems.into_iter().collect()))
    }
}
