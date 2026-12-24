use std::num::NonZeroU32;
use std::time::Duration;

use async_trait::async_trait;
use sqlx::PgConnection;
use underlay_core::Uuid;

use super::*;
use crate::jwt::{JwtConfig, JwtService};
use crate::password::PasswordStrength;
use crate::session::SessionServiceConfig;
use crate::AuthResult;

/// A policy that allows everything and asks for nothing.
pub(super) fn open_policy() -> SignInPolicy {
    SignInPolicy {
        password: true,
        passkey: true,
        email_entry: true,
        google: true,
        second_factor: SecondFactor::WhenEnrolled,
        factor_setup: FactorSetup::AnyTime,
        email_as_second_factor: EmailFactor::Always,
        change_own_email: true,
        session_limit: None,
    }
}

struct Roles(fn(&str) -> Option<SignInPolicy>);

#[async_trait]
impl AccountProduct for Roles {
    type SignUp = ();

    async fn roles(&self, _: &mut PgConnection, _: Uuid) -> AuthResult<Vec<String>> {
        unreachable!("the policy check reads no storage")
    }

    fn policy_for(&self, role: &str) -> Option<SignInPolicy> {
        self.0(role)
    }

    async fn may_create(
        &self,
        _: &mut PgConnection,
        _: &ProvedIdentity,
        _: Option<&()>,
    ) -> Result<(), ProductRefusal> {
        unreachable!()
    }

    async fn created(
        &self,
        _: &mut PgConnection,
        _: Uuid,
        _: &ProvedIdentity,
        _: Option<&()>,
    ) -> AuthResult<()> {
        unreachable!()
    }
}

#[test]
fn combining_takes_the_stricter_answer_for_each_field() {
    let open = open_policy();
    let changed = |change: fn(&mut SignInPolicy)| {
        let mut policy = open_policy();
        change(&mut policy);
        policy
    };
    // Each is stricter than `open` in one field, so it is what both together give.
    for strict in [
        changed(|p| p.password = false),
        changed(|p| p.passkey = false),
        changed(|p| p.email_entry = false),
        changed(|p| p.google = false),
        changed(|p| p.change_own_email = false),
        changed(|p| p.second_factor = SecondFactor::ForAreas),
        changed(|p| p.second_factor = SecondFactor::Always),
        changed(|p| p.factor_setup = FactorSetup::WhileOpen),
        changed(|p| p.email_as_second_factor = EmailFactor::WhenNoneEnrolled),
        changed(|p| p.email_as_second_factor = EmailFactor::Never),
        changed(|p| p.session_limit = NonZeroU32::new(3)),
    ] {
        assert_eq!(open.combine(&strict), strict);
        assert_eq!(strict.combine(&open), strict);
        assert_eq!(strict.combine(&strict), strict);
    }
    // The middle values against the strictest.
    let areas = changed(|p| {
        p.second_factor = SecondFactor::ForAreas;
        p.email_as_second_factor = EmailFactor::WhenNoneEnrolled;
        p.session_limit = NonZeroU32::new(3);
    });
    let always = changed(|p| {
        p.second_factor = SecondFactor::Always;
        p.email_as_second_factor = EmailFactor::Never;
        p.session_limit = NonZeroU32::new(1);
    });
    assert_eq!(areas.combine(&always), always);
    assert_eq!(always.combine(&areas), always);
}

#[test]
fn an_unknown_role_and_no_role_get_the_strictest_policy() {
    let product = Roles(|role| (role == "member").then(open_policy));
    let combined = |roles: &[&str]| {
        let roles: Vec<String> = roles.iter().map(ToString::to_string).collect();
        super::policy::policy_for_roles(&product, &roles)
    };
    assert_eq!(combined(&["member"]), open_policy());
    assert_eq!(combined(&[]), SignInPolicy::default());
    assert_eq!(combined(&["ghost"]), SignInPolicy::default());
    // Beside a known role it still gives nothing away.
    assert_eq!(combined(&["member", "ghost"]), SignInPolicy::default());
    assert_eq!(combined(&["ghost", "member"]), SignInPolicy::default());
}

#[test]
fn a_setup_that_would_lock_people_out_is_reported() {
    let product = Roles(|role| {
        let mut policy = SignInPolicy {
            password: false,
            passkey: false,
            email_entry: false,
            google: false,
            ..open_policy()
        };
        match role {
            "password" => policy.password = true,
            "email" => policy.email_entry = true,
            "google" => policy.google = true,
            "guarded" => {
                policy.google = true;
                policy.second_factor = SecondFactor::Always;
            }
            "areas" => {
                policy.password = true;
                policy.second_factor = SecondFactor::ForAreas;
            }
            "member" => return Some(open_policy()),
            _ => return None,
        }
        Some(policy)
    });

    for fine in [
        vec!["password"],
        vec!["email"],
        vec!["google"],
        vec!["member", "password"],
    ] {
        assert_eq!(check_policies(&product, [fine]), Ok(()));
    }

    let Err(PolicyCheckError(problems)) = check_policies(
        &product,
        [
            vec!["password", "email"],
            vec!["email", "password"],
            vec![],
            vec!["member", "ghost"],
            // Google cannot carry the second factor this role always asks for.
            vec!["guarded"],
        ],
    ) else {
        panic!("nothing was reported");
    };
    let roles = |roles: &[&str]| roles.iter().map(ToString::to_string).collect::<Vec<_>>();
    assert_eq!(
        problems,
        [
            PolicyProblem::NoRoles,
            PolicyProblem::UnknownRole("ghost".to_string()),
            PolicyProblem::NoWayIn(roles(&["email", "password"])),
            PolicyProblem::NoWayIn(roles(&["guarded"])),
        ]
    );

    // `ForAreas` would win for someone with both roles, and let them in without the
    // authenticator the other asks for. It is reported before anyone has both.
    for lists in [
        vec![vec!["areas"], vec!["member"], vec!["password"]],
        vec![vec!["areas", "member", "password"]],
    ] {
        assert_eq!(
            check_policies(&product, lists),
            Err(PolicyCheckError(vec![PolicyProblem::MixedSecondFactor {
                when_enrolled: roles(&["member", "password"]),
                for_areas: roles(&["areas"]),
            }]))
        );
    }
    assert_eq!(check_policies(&product, [["areas"]]), Ok(()));
}

#[tokio::test]
async fn settings_outside_their_limits_stop_start_up() {
    let build = |settings: AccountSettings| {
        let (config, _) = JwtConfig::generate().unwrap();
        Accounts::new(
            sqlx::PgPool::connect_lazy("postgres://localhost/none").unwrap(),
            JwtService::new(config).unwrap(),
            Roles(|_| None),
            settings,
        )
        .is_ok()
    };
    let minutes = |n: u64| Duration::from_secs(n * 60);
    let settings = AccountSettings::new;
    let latest = |end| {
        settings().with_session(SessionServiceConfig::new().with_absolute_session_timeout(end))
    };
    let codes = |change: &dyn Fn(&mut CodeSettings)| {
        let mut codes = CodeSettings::default();
        change(&mut codes);
        settings().with_codes(codes)
    };
    let passwords = |change: &dyn Fn(&mut PasswordSettings)| {
        let mut passwords = PasswordSettings::default();
        change(&mut passwords);
        settings().with_passwords(passwords)
    };
    let window =
        |minutes: u64| settings().with_factor_setup_window(Duration::from_secs(minutes * 60));
    for (ok, settings) in [
        (true, passwords(&|p| p.wrong_before_lockout = 3)),
        (false, passwords(&|p| p.wrong_before_lockout = 2)),
        (true, passwords(&|p| p.wrong_before_lockout = 10)),
        (false, passwords(&|p| p.wrong_before_lockout = 11)),
        (true, passwords(&|p| p.lockout = minutes(5))),
        (false, passwords(&|p| p.lockout = minutes(4))),
        (true, passwords(&|p| p.lockout = minutes(60))),
        (false, passwords(&|p| p.lockout = minutes(61))),
        (false, passwords(&|p| p.tries_per_ip_and_address = 0)),
        // One source could use up all of someone's tries.
        (false, passwords(&|p| p.tries_per_ip_and_address = 30)),
        (true, passwords(&|p| p.guesses_in_session = 5)),
        (false, passwords(&|p| p.guesses_in_session = 4)),
        (true, passwords(&|p| p.guesses_in_session = 30)),
        (false, passwords(&|p| p.guesses_in_session = 31)),
        (false, passwords(&|p| p.min_length = 7)),
        (true, passwords(&|p| p.min_length = 64)),
        (false, passwords(&|p| p.min_length = 65)),
        (
            true,
            passwords(&|p| p.min_strength = PasswordStrength::Fair),
        ),
        (
            false,
            passwords(&|p| p.min_strength = PasswordStrength::Weak),
        ),
        (false, passwords(&|p| p.alert_failures = 0)),
        (false, passwords(&|p| p.alert_accounts = 0)),
        (true, window(60)),
        (false, window(59)),
        (true, window(14 * 24 * 60)),
        (false, window(14 * 24 * 60 + 1)),
        (true, settings()),
        // Twice the access-token life of 15 minutes.
        (true, settings().with_idle_time(Some(minutes(30)))),
        (false, settings().with_idle_time(Some(minutes(29)))),
        (
            true,
            settings().with_shared_device(minutes(600), Some(minutes(30))),
        ),
        (
            false,
            settings().with_shared_device(minutes(600), Some(minutes(29))),
        ),
        (
            false,
            settings().with_shared_device(minutes(24 * 60 + 1), None),
        ),
        (false, settings().with_shared_device(Duration::ZERO, None)),
        (true, settings().with_raise_lifetime(minutes(15))),
        (false, settings().with_raise_lifetime(minutes(14))),
        (true, settings().with_raise_lifetime(minutes(24 * 60))),
        (false, settings().with_raise_lifetime(minutes(24 * 60 + 1))),
        (false, latest(Duration::ZERO)),
        (false, latest(Duration::MAX)),
        (true, codes(&|c| c.code_life = minutes(15))),
        (false, codes(&|c| c.code_life = minutes(16))),
        (false, codes(&|c| c.code_life = Duration::ZERO)),
        (false, codes(&|c| c.action_proof_life = minutes(16))),
        (false, codes(&|c| c.guesses = 6)),
        (false, codes(&|c| c.guesses = 0)),
        (true, codes(&|c| c.sends_per_hour = 10)),
        (false, codes(&|c| c.sends_per_hour = 11)),
        (false, codes(&|c| c.sends_per_ip_and_address = 0)),
        // One source could use up all of someone's sends.
        (false, codes(&|c| c.sends_per_ip_and_address = 5)),
        (false, codes(&|c| c.contact_sends_per_ip_and_address = 5)),
        (false, codes(&|c| c.contact_sends_per_hour = 11)),
        (false, codes(&|c| c.sends_per_ip = 0)),
        (false, codes(&|c| c.guesses_per_ip = 0)),
        (true, codes(&|c| c.authenticator_guesses_per_hour = 30)),
        (false, codes(&|c| c.authenticator_guesses_per_hour = 4)),
        (false, codes(&|c| c.authenticator_guesses_per_hour = 31)),
    ] {
        assert_eq!(build(settings.clone()), ok, "{settings:?}");
    }
}
