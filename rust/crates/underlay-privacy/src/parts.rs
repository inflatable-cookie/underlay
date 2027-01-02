//! The parts of Underlay that are built, as their migrations leave them.
//!
//! Add the ones whose tables you have. A migration in this repository that adds
//! a table or column without adding it here fails `the_register_matches_every_migration`.
//!
//! A product may change a period or a reason on what these return. A class that can
//! be held needs every delete of it to ask first, the product's own included. If one
//! of yours does not, set that class to [`CanHold::No`] until it does.

use crate::class::{
    CanHold, Class, Column, Export, Kind, LeadsTo, Limit, OnDelete, Period, Table, Tables,
};
use Kind::{MayLose, OthersText, OwnText, Person, Personal, Plain, Secret};

const MINUTES: CanHold = CanHold::No {
    why: "It ends within minutes, and using one deletes it.",
};

const KEPT_FOR_DAYS: OnDelete = OnDelete::Keep {
    reason: "It is a technical record that nobody looks up by person, and goes within days.",
};

/// SQLx's list of migrations that have run.
pub fn sqlx_migrations() -> Tables {
    Tables {
        part: "sqlx",
        plain: vec![
            Table::new("public._sqlx_migrations", LeadsTo::Nobody).columns(
                "version description installed_on success checksum execution_time",
                Plain,
            ),
        ],
        ..Tables::default()
    }
}

/// Contract 030. `records` is how long to keep sessions that have ended, sign-in
/// attempts and security alerts.
pub fn sign_in(records: Period) -> Tables {
    let user = LeadsTo::Person("user_id");
    Tables {
        part: "sign-in",
        classes: vec![
            Class {
                tables: vec![
                    Table::new("auth.session", user)
                        .columns("id is_active status revocation_reason", Plain)
                        .columns("refresh_token_version access_token_expires_at", Plain)
                        .columns("refresh_token_expires_at absolute_expires_at", Plain)
                        .columns("idle_timeout_secs updated_at", Plain)
                        .columns("created_at last_used_at revoked_at", Plain.exported())
                        .columns("user_id", Person)
                        .columns("roles authenticated_at device_kind", Personal)
                        .columns("ip_address user_agent", Personal.exported())
                        .columns(
                            "auth_methods",
                            Kind::Json(vec![("method", Personal), ("at", Personal)]),
                        )
                        .columns("access_token_fingerprint refresh_token_fingerprint", Secret)
                        .columns("refresh_token_id", Secret)
                        .counts_from("refresh_token_expires_at"),
                    Table::new("auth.login_attempt", user)
                        .columns("id failure_reason", Plain)
                        .columns("attempted_at success", Plain.exported())
                        .columns("user_id", Person)
                        .columns("ip_address", Personal.exported())
                        .counts_from("attempted_at"),
                    // The scope is an account ID, an IP or empty.
                    Table::new("auth.security_alert_event", LeadsTo::Person("scope_key"))
                        .columns("id window_started_at window_ended_at", Plain)
                        .columns("failed_attempts distinct_user_count lockout_count", Plain)
                        .columns("created_at alert_type", Plain.exported())
                        .columns("scope_key", Person)
                        .columns("ip_address details", Personal)
                        .counts_from("created_at"),
                ],
                on_delete: OnDelete::Delete,
                limit: Limit::After(records),
                export: Export::Marked,
                hold: CanHold::Yes,
                ..Class::unsorted("auth.records")
            },
            Class {
                tables: vec![
                    Table::new("auth.credential", user)
                        .columns("id verified updated_at", Plain)
                        .columns("type created_at last_used_at", Plain.exported())
                        .columns("user_id", Person)
                        .columns("display_name", OwnText.exported())
                        .columns("secret_encrypted metadata", Secret)
                        // Kept while the account has it.
                        .untimed(),
                    Table::new(
                        "auth.totp_credential",
                        LeadsTo::Row {
                            key: "credential_id",
                            table: "auth.credential",
                        },
                    )
                    .columns("credential_id last_counter", Plain)
                    .columns("backup_code_hashes", Secret),
                    // Evidence. Nothing here can sign in.
                    Table::new("auth.removed_credential", user)
                        .columns("id credential_id verified last_counter", Plain)
                        .columns("type added_at last_used_at", Plain.exported())
                        .columns("removed_at reason", Plain.exported())
                        .columns("user_id", Person)
                        .columns("display_name", OwnText.exported())
                        .columns("secret_encrypted metadata", Secret)
                        .columns("backup_code_hashes", Secret)
                        .counts_from("removed_at"),
                ],
                on_delete: OnDelete::Delete,
                limit: Limit::After(Period::Days(1)),
                export: Export::Marked,
                hold: CanHold::Yes,
                ..Class::unsorted("auth.methods")
            },
            Class {
                tables: vec![
                    Table::new(
                        "auth.email_code",
                        LeadsTo::PersonOrAddress {
                            person: "user_id",
                            address: "email",
                            written_at: "created_at",
                        },
                    )
                    .columns("id purpose security_version attempts max_attempts", Plain)
                    .columns("expires_at used_at created_at", Plain)
                    .columns("user_id", Person)
                    .columns("email target_id", Personal)
                    .columns("code_hash", Secret)
                    .counts_from("expires_at"),
                    Table::new("auth.state", user)
                        .columns(
                            "id security_version state_type created_at expires_at",
                            Plain,
                        )
                        .columns("user_id", Person)
                        .columns("session_id", Personal)
                        .columns("state", Secret)
                        .counts_from("expires_at"),
                    Table::new("auth.verification_session", user)
                        .columns("id purpose method security_version", Plain)
                        .columns("created_at expires_at used_at", Plain)
                        .columns("user_id", Person)
                        .columns("session_id target_id verified_email", Personal)
                        .counts_from("expires_at"),
                ],
                on_delete: OnDelete::Delete,
                limit: Limit::After(Period::Days(1)),
                export: Export::LeftOut {
                    why: "Codes and unfinished sign-ins end within minutes.",
                },
                hold: MINUTES,
                ..Class::unsorted("auth.challenges")
            },
            Class {
                // Each key is a keyed hash, so nobody can look a person up by it.
                tables: vec![Table::new("auth.rate_limit_counters", LeadsTo::Nobody)
                    .columns("window_started_at count", Plain)
                    .columns("key", Personal)
                    .counts_from("window_started_at")],
                on_delete: OnDelete::Keep {
                    reason: "Counts attempts under a scrambled key, and goes within a day or so.",
                },
                limit: Limit::After(Period::Days(1)),
                export: Export::LeftOut {
                    why: "Counts attempts under a scrambled key.",
                },
                hold: CanHold::No {
                    why: "It goes by time and names nobody.",
                },
                ..Class::unsorted("auth.limits")
            },
            Class {
                tables: vec![Table::new("auth.users", LeadsTo::Person("id"))
                    .columns("security_version", Plain)
                    .columns("status created_at updated_at", Plain.exported())
                    .columns("id", Person.stays())
                    // It becomes an address that cannot exist, which frees this one.
                    .columns("email", Personal.exported().blanked_by_own_code())
                    .columns(
                        "email_verified_at provider_verified_email",
                        Personal.blanked(),
                    )
                    .columns("failed_login_count lockout_until", Personal.blanked())
                    .columns("factor_setup_until", Personal.blanked())
                    .columns("last_active_at", Personal.exported().blanked())
                    .columns("suspension_reason", OthersText.blanked())],
                on_delete: OnDelete::Blank,
                limit: Limit::None {
                    why: "It is kept while the account is open. The empty row goes once \
                          nothing points at it.",
                },
                export: Export::Marked,
                hold: CanHold::Yes,
                ..Class::unsorted("auth.account")
            },
        ],
        ..Tables::default()
    }
}

/// `account.user_profile`.
pub fn profile() -> Tables {
    Tables {
        part: "profile",
        classes: vec![Class {
            tables: vec![
                Table::new("account.user_profile", LeadsTo::Person("user_id"))
                    .columns("created_at updated_at", Plain)
                    .columns("user_id", Person)
                    .columns("full_name display_name", Personal.exported())
                    .columns("country_code time_zone language", Personal.exported()),
            ],
            on_delete: OnDelete::Delete,
            limit: Limit::WithRow("auth.account"),
            export: Export::Marked,
            hold: CanHold::Yes,
            ..Class::unsorted("account.profile")
        }],
        ..Tables::default()
    }
}

/// `delivery.message` for both classes that share it. A keyed hash still leads to
/// whoever has the address.
fn message() -> Table {
    Table::new(
        "delivery.message",
        LeadsTo::PersonOrAddress {
            person: "person_id",
            address: "address",
            written_at: "created_at",
        },
    )
    .columns(
        "id dedupe_key_id template_key template_version is_code",
        Plain,
    )
    .columns(
        "address_key_id group_id source_id not_before expires_at reason",
        Plain,
    )
    .columns("status_at", Plain)
    // The database wants this set as the person goes.
    .columns("forgotten_at", Plain.blanked_by_own_code())
    .columns(
        "channel kind purpose status read_at clicked created_at",
        Plain.exported(),
    )
    .columns("person_id", Person.blanked_by_own_code())
    .columns("address", Personal.exported().blanked_by_own_code())
    .columns("inputs", OthersText.blanked_by_own_code())
    .columns("dedupe_hash address_hash erasure_id", Personal.stays())
    .counts_from("status_at")
}

/// Deleted, even where the message is only blanked.
fn click() -> Table {
    Table::new("delivery.click", OF_MESSAGE)
        .columns("id count", Plain)
        // The condition says which class, so the message is always in the same one.
        .columns("message_id", Plain.same_class())
        .columns("link first_at last_at", Personal.exported())
        .columns("expires_at", Plain)
        .counts_from("expires_at")
        .rows_deleted()
}

fn stop() -> Table {
    Table::new(
        "delivery.suppression",
        LeadsTo::PersonOrAddress {
            person: "person_id",
            address: "address",
            written_at: "created_at",
        },
    )
    .columns("id address_key_id source released_at release_reason", Plain)
    .columns("scope reason created_at stopped_at", Plain.exported())
    .columns("person_id", Person.blanked_by_own_code())
    .columns("address", Personal.exported().blanked_by_own_code())
    .columns("address_hash erasure_id released_by", Personal.stays())
    .columns("message_id", MayLose.blanked_by_own_code())
}

const OF_MESSAGE: LeadsTo = LeadsTo::Row {
    key: "message_id",
    table: "delivery.message",
};

/// The same table where its rows are deleted.
fn deleted(mut table: Table) -> Table {
    table.deletes_rows = true;
    for column in &mut table.columns {
        column.on_blank = None;
    }
    table
}

/// Contract 061, one class for each kind. `history` is how long messages are kept.
///
/// If you set a keep date for consent, change that class to [`OnDelete::Blank`] and
/// mark its columns.
pub fn messages(history: Period) -> Tables {
    let own_or_address = |written_at| LeadsTo::PersonOrAddress {
        person: "person_id",
        address: "address",
        written_at,
    };
    Tables {
        part: "messages",
        classes: vec![
            Class {
                tables: vec![
                    message().condition("channel <> 'in_app'"),
                    Table::new("delivery.attempt", OF_MESSAGE)
                        .columns("id number provider stream", Plain)
                        // An in-app message has no attempts and no provider.
                        .columns("message_id", Plain.same_class())
                        .columns("started_at lease_until finished_at outcome reason", Plain)
                        .columns("address_key_id content_key_id", Plain.blanked_by_own_code())
                        .columns("address", Personal.exported().blanked_by_own_code())
                        .columns("address_hash content_hash", Personal.blanked_by_own_code())
                        .columns("provider_message_id", Personal.blanked_by_own_code()),
                    // One that matched no message goes by time.
                    Table::new("delivery.provider_event", OF_MESSAGE)
                        .columns("id provider event_key_id", Plain)
                        .columns("message_id", Plain.same_class())
                        .columns("received_at applied_at", Plain)
                        .columns("kind occurred_at", Plain.exported())
                        .columns("address_key_id", Plain.blanked_by_own_code())
                        .columns(
                            "address_hash provider_message_id",
                            Personal.blanked_by_own_code(),
                        )
                        .columns("event_hash content_hash erasure_id", Personal.stays())
                        .counts_from("received_at"),
                    click().condition(
                        "EXISTS (SELECT 1 FROM delivery.message m
                         WHERE m.id = message_id AND m.channel <> 'in_app')",
                    ),
                ],
                on_delete: OnDelete::Blank,
                limit: Limit::After(history),
                export: Export::Marked,
                hold: CanHold::Yes,
                ..Class::unsorted("delivery.messages")
            },
            Class {
                tables: vec![
                    deleted(message()).condition("channel = 'in_app'"),
                    click().condition(
                        "EXISTS (SELECT 1 FROM delivery.message m
                         WHERE m.id = message_id AND m.channel = 'in_app')",
                    ),
                ],
                on_delete: OnDelete::Delete,
                limit: Limit::After(history),
                export: Export::Marked,
                hold: CanHold::Yes,
                ..Class::unsorted("delivery.in_app")
            },
            Class {
                tables: vec![
                    stop().condition("released_at IS NULL"),
                    // Lifted, so nothing needs it once its person goes.
                    deleted(stop()).condition("released_at IS NOT NULL"),
                ],
                on_delete: OnDelete::Blank,
                limit: Limit::None {
                    why: "An address that asked for no mail must stay stopped for as long \
                          as mail is sent.",
                },
                export: Export::Marked,
                hold: CanHold::Yes,
                ..Class::unsorted("delivery.stops")
            },
            Class {
                tables: vec![
                    Table::new("delivery.consent_record", own_or_address("recorded_at"))
                        .columns("id sequence address_key_id recorded_at", Plain)
                        .columns("imported forgotten_at keep_until", Plain)
                        .columns("purpose decision decided_at place action", Plain.exported())
                        .columns("wording_key wording_version locale", Plain.exported())
                        .columns("person_id", Person)
                        .columns("address address_proved_at", Personal.exported())
                        .columns(
                            "address_hash actor evidence import_key erasure_id",
                            Personal,
                        )
                        .counts_from("keep_until")
                        .delete_trigger("consent_record_keep")
                        .export_note(
                            "An entry with no purpose means you allowed optional email again. \
                             It is not a yes to any one kind.",
                        ),
                ],
                on_delete: OnDelete::Delete,
                // The delivery rule applies this only to forgotten evidence.
                limit: Limit::After(Period::Days(0)),
                export: Export::Marked,
                hold: CanHold::Yes,
                ..Class::unsorted("delivery.consent")
            },
            Class {
                tables: vec![Table::new(
                    "delivery.unsubscribe_token",
                    own_or_address("created_at"),
                )
                .columns("id address_key_id purpose created_at expires_at", Plain)
                .columns("first_used_at", Plain)
                .columns("person_id", Person.blanked_by_own_code())
                .columns("address", Personal.blanked_by_own_code())
                .columns("address_hash erasure_id", Personal.stays())
                .columns("token_hash", Secret.stays())
                .columns("message_id", MayLose.stays())
                .counts_from("expires_at")],
                on_delete: OnDelete::Blank,
                limit: Limit::After(Period::Days(0)),
                export: Export::LeftOut {
                    why: "They are the secret links in old emails.",
                },
                hold: CanHold::Yes,
                ..Class::unsorted("delivery.tokens")
            },
            Class {
                tables: vec![Table::new(
                    "delivery.throttle_claim",
                    LeadsTo::PersonOrAddress {
                        person: "person_id",
                        address: "address_hash",
                        written_at: "reserved_at",
                    },
                )
                .columns("id address_key_id state", Plain)
                .columns("throttle_key reserved_at ends_at", Plain.exported())
                .columns("person_id", Person)
                .columns("address_hash erasure_id", Personal)
                .columns("message_id", MayLose)],
                on_delete: OnDelete::Delete,
                limit: Limit::None {
                    why: "Some messages may be sent only once ever, so their claim has no end.",
                },
                export: Export::Marked,
                hold: CanHold::Yes,
                ..Class::unsorted("delivery.throttles")
            },
            Class {
                tables: vec![
                    Table::new("delivery.erasure", LeadsTo::Person("person_id"))
                        .columns("id started_at subject_cleared_at", Plain)
                        .columns("person_id", Person),
                    Table::new("delivery.erasure_address", OF_ERASURE)
                        .columns("erasure_id address_key_id", Plain)
                        .columns("address_hash", Personal),
                    Table::new("delivery.erasure_kind", OF_ERASURE)
                        .columns("erasure_id kind cleared_at", Plain),
                ],
                on_delete: OnDelete::Keep {
                    reason: "It stops mail to someone who was deleted, and shows it was done.",
                },
                limit: Limit::None {
                    why: "The person and hashes are cleared once the message history time has \
                          passed. The ID, kinds and times that stay name nobody.",
                },
                export: Export::LeftOut {
                    why: "It only records the deletion itself.",
                },
                hold: CanHold::No {
                    why: "No deletion touches it.",
                },
                ..Class::unsorted("delivery.erasures")
            },
        ],
        plain: vec![
            Table::new("delivery.hash_key", LeadsTo::Nobody)
                .columns("id use method check_value is_current created_at", Plain),
            Table::new("delivery.purpose", LeadsTo::Nobody).columns(
                "key kind rule channels replaces created_at retired_at",
                Plain,
            ),
            Table::new("delivery.marker", LeadsTo::Nobody).columns("name value set_at", Plain),
            Table::new("delivery.message_group", LeadsTo::Nobody)
                .columns("id created_at cancelled_at", Plain),
            // How many messages of a group had each status, kept when they are deleted.
            // No person, address, message ID or time.
            Table::new("delivery.group_total", LeadsTo::Nobody)
                .columns("group_id status reason count clicked read", Plain),
            Table::new("delivery.consent_wording", LeadsTo::Nobody)
                .columns("key version locale text published_at", Plain)
                .delete_trigger("consent_wording_keep"),
        ],
        ..Tables::default()
    }
}

const OF_ERASURE: LeadsTo = LeadsTo::Row {
    key: "erasure_id",
    table: "delivery.erasure",
};

/// Contract 062, without subscriptions. Stripe's IDs stay, and lead to a person
/// there.
pub fn payments() -> Tables {
    let of_payment = LeadsTo::Row {
        key: "payment_id",
        table: "payment.payment",
    };
    Tables {
        part: "payments",
        classes: vec![Class {
            tables: vec![
                Table::new("payment.payment", LeadsTo::Person("person_id"))
                    .columns("id account_id source record_kind asks_again", Plain)
                    .columns("erasure_id", Plain.blanked_by_own_code())
                    .columns("expected_currency amount_expected amount_rule", Plain)
                    .columns("attention asked_at read_ticket applied_ticket", Plain)
                    .columns("applied_read_at version told_version updated_at", Plain)
                    .columns(
                        "purpose status currency amount_paid paid_at",
                        Plain.exported(),
                    )
                    .columns("amount_credit amount_discount", Plain.exported())
                    .columns(
                        "amount_credited_back paid_outside uncollectible",
                        Plain.exported(),
                    )
                    .columns("created_at", Plain.exported())
                    .columns("merged_into", Plain.same_person())
                    .columns("person_id", Person.blanked_by_own_code())
                    .columns("record_id", Personal.stays()),
                Table::new("payment.payment_object", of_payment)
                    .columns("account_id kind payment_id created_at updated_at", Plain)
                    .columns("object_id", Personal.stays()),
                Table::new("payment.refund", of_payment)
                    .columns("id account_id payment_id created_at updated_at", Plain)
                    .columns("amount currency status requested_at", Plain.exported())
                    .columns("provider_refund_id", Personal.stays()),
                Table::new("payment.dispute", of_payment)
                    .columns("id account_id payment_id provider_status respond_by", Plain)
                    .columns("created_at updated_at", Plain)
                    .columns(
                        "amount currency stage status reason opened_at",
                        Plain.exported(),
                    )
                    .columns("provider_dispute_id", Personal.stays()),
                Table::new("payment.provider_event", of_payment)
                    .columns("id account_id kind source status settled_at reason", Plain)
                    .columns("attempts next_attempt_at payment_id occurred_at", Plain)
                    .columns("received_at created_at updated_at", Plain)
                    .columns("event_id object_id", Personal.stays()),
            ],
            on_delete: OnDelete::Blank,
            limit: Limit::None {
                why: "The law requires payment records for years, and removing old payments stays \
                      off until Q-012 is settled. Settled applied and ignored provider events \
                      are pruned separately by payments.clean_up.",
            },
            export: Export::Marked,
            hold: CanHold::Yes,
            ..Class::unsorted("payment.link")
        }],
        plain: vec![
            Table::new("payment.account", LeadsTo::Nobody)
                .columns(
                    "id name provider_account_id mode api_key_fingerprint",
                    Plain,
                )
                .columns(
                    "checked_at proved_secrets caught_up_to restore_number",
                    Plain,
                )
                .columns(
                    "held_since held_reason retired_at created_at updated_at",
                    Plain,
                ),
            Table::new("payment.erasure", LeadsTo::Nobody).columns("id created_at", Plain),
        ],
        ..Tables::default()
    }
}

/// Contract 062, with the subscription tables. Use it in place of [`payments`]:
/// the same `forget_person` clears both.
pub fn payments_with_subscriptions() -> Tables {
    let of_payment = LeadsTo::Row {
        key: "payment_id",
        table: "payment.payment",
    };
    let mut part = payments();
    for class in &mut part.classes {
        class.tables.extend([
            Table::new("payment.subscription", LeadsTo::Person("person_id"))
                .columns("id account_id source record_kind purpose", Plain)
                .columns("erasure_id", Plain.blanked_by_own_code())
                .columns("collection_method latest_payment_id attention", Plain)
                .columns("asked_at read_ticket applied_ticket applied_read_at", Plain)
                .columns("version told_version updated_at", Plain)
                .columns("status items cancel_at ended_at", Plain.exported())
                .columns("created_at", Plain.exported())
                .columns("person_id", Person.blanked_by_own_code())
                .columns("record_id provider_subscription_id", Personal.stays()),
            Table::new("payment.subscription_payment", of_payment)
                .columns("account_id payment_id subscription_id reason", Plain)
                .columns("created_at updated_at", Plain)
                .columns("period_start period_end", Plain.exported()),
        ]);
        let mut tables = class.tables.iter_mut();
        if let Some(event) = tables.find(|table| table.name == "payment.provider_event") {
            *event = event.clone().columns("subscription_id", Plain);
        }
    }
    part
}

fn technical(name: &'static str, kept: Period, tables: Vec<Table>) -> Class {
    Class {
        tables,
        on_delete: KEPT_FOR_DAYS,
        limit: Limit::After(kept),
        export: Export::LeftOut {
            why: "It is a technical record, kept for days.",
        },
        hold: CanHold::No {
            why: "It goes by time, and nobody looks it up by person.",
        },
        ..Class::unsorted(name)
    }
}

fn job() -> Table {
    Table::new("platform.job", LeadsTo::Nobody)
        .columns(
            "id job_type status attempts max_attempts scheduled_for",
            Plain,
        )
        .columns(
            "priority claimed_at claimed_by started_at finished_at",
            Plain,
        )
        .columns("heartbeat_at created_at updated_at", Plain)
        .columns("scheduled_task_id", MayLose)
        .columns("payload progress last_error error_history", OthersText)
}

/// The job tables, kept for days.
pub fn jobs(kept: Period) -> Tables {
    let table = |name| Table::new(name, LeadsTo::Nobody);
    Tables {
        part: "jobs",
        classes: vec![technical(
            "platform.jobs",
            kept,
            vec![
                job()
                    .condition("finished_at IS NOT NULL")
                    .counts_from("finished_at"),
                job().condition("finished_at IS NULL").untimed(),
                table("platform.job_history")
                    .columns("id job_type status attempts started_at finished_at", Plain)
                    .columns("duration_ms created_at", Plain)
                    .columns("payload last_error", OthersText)
                    .counts_from("created_at"),
                // It goes with the job that failed.
                Table::new(
                    "platform.job_dead_letter",
                    LeadsTo::Row {
                        key: "original_job_id",
                        table: "platform.job",
                    },
                )
                .columns("id original_job_id job_type attempts max_attempts", Plain)
                .columns("priority failed_at retried_at retried_job_id", Plain)
                .columns("archived_at created_at updated_at", Plain)
                .columns("payload last_error error_history", OthersText)
                .counts_from("failed_at"),
                table("platform.job_outcome_resolution")
                    .columns("job_id attempts claimed_by claimed_at outcome", Plain)
                    .columns(
                        "is_permanent max_attempts retry_delay_ms recorded_at",
                        Plain,
                    )
                    .columns("error", OthersText)
                    // It waits to be put on its job, which deletes it.
                    .untimed(),
                table("platform.job_claim_recovery")
                    .columns(
                        "job_id ordinary_used fence_timeout_ms claim_fence_until",
                        Plain,
                    )
                    .columns("recovered_attempts recovered_claimed_by", Plain)
                    .columns("recovered_claimed_at updated_at", Plain)
                    .counts_from("updated_at"),
                table("platform.job_shutdown_marker")
                    .columns("job_id attempts claimed_by claimed_at marked_at", Plain)
                    .untimed(),
            ],
        )],
        plain: vec![table("platform.scheduled_task")
            .columns("id name job_type schedule payload max_attempts", Plain)
            .columns("timeout_seconds allow_overlap priority enabled", Plain)
            .columns(
                "last_scheduled_at last_completed_at created_at updated_at",
                Plain,
            )
            .columns("retired_at", Plain)],
        ..Tables::default()
    }
}

/// The event outbox, kept for days.
pub fn events(kept: Period) -> Tables {
    let event = || {
        Table::new("platform.domain_events", LeadsTo::Nobody)
            .columns("id event_type occurred_at processed_at", Plain)
            .columns("attempts next_attempt_at failed_at", Plain)
            .columns("payload last_error", OthersText)
    };
    Tables {
        part: "events",
        classes: vec![technical(
            "platform.events",
            kept,
            vec![
                event()
                    .condition("processed_at IS NOT NULL")
                    .counts_from("occurred_at"),
                // One still to be handled is work, whatever its age.
                event()
                    .condition("processed_at IS NULL AND failed_at IS NULL")
                    .untimed(),
                // One that ran out of attempts waits for staff for the same days.
                event()
                    .condition("processed_at IS NULL AND failed_at IS NOT NULL")
                    .counts_from("failed_at"),
                Table::new("platform.domain_event_completion", LeadsTo::Nobody)
                    .columns("event_id completed_at", Plain)
                    // It waits to be put on its event, which deletes it.
                    .untimed(),
            ],
        )],
        ..Tables::default()
    }
}

/// `platform.error_log`, kept for days.
pub fn errors(kept: Period) -> Tables {
    Tables {
        part: "errors",
        classes: vec![technical(
            "platform.errors",
            kept,
            vec![Table::new("platform.error_log", LeadsTo::Nobody)
                .columns("id occurred_at method status_code error_code", Plain)
                .columns("endpoint correlation_id", Personal)
                .columns("message context", OthersText)
                .counts_from("occurred_at")],
        )],
        ..Tables::default()
    }
}

/// `privacy.hold`, with what happens to the columns that say who it is for.
fn hold(clear: fn(Column) -> Column) -> Table {
    Table::new("privacy.hold", LeadsTo::Person("person_id"))
        .columns("id class tables scope reason review_on placed_at", Plain)
        .columns("ended_at end_reason logged_at created_at", Plain)
        .columns("person_id", clear(Person.into()))
        .columns("case_ref", clear(Personal.into()))
        // The database wants this set as the person goes.
        .columns("person_cleared_at", clear(Plain.into()))
        .columns("placed_by ended_by", Personal.stays())
}

fn privacy_request(clear: fn(Column) -> Column, known_as: Kind) -> Table {
    Table::new(
        "privacy.request",
        LeadsTo::PersonOrAddress {
            person: "person_id",
            address: "known_as",
            written_at: "received_at",
        },
    )
    .columns("rule version register_hash due_at", Plain)
    .columns("check_method start_after prepared_at", Plain)
    .columns("started_at logged_at log_parts created_at", Plain)
    .columns("id kind asked_by state received_at", Plain.exported())
    .columns(
        "checked_at approved_at closed_at close_reason",
        Plain.exported(),
    )
    // The person goes once it is closed, and the database wants
    // this set with that.
    .columns("subject_cleared_at", clear(Plain.into()))
    .columns("person_id", clear(Person.into()))
    .columns("known_as", clear(known_as.into()))
    .columns("notice_ids erasure_id approved_by", Personal.stays())
}

fn schedule_run() -> Table {
    Table::new("privacy.schedule_run", LeadsTo::Nobody)
        .columns("id class rule cutoff dry_run started_at finished_at", Plain)
        .columns("result total found deleted held blocked undated", Plain)
        .columns("confirmed_at created_at", Plain)
        .columns("uses_run", MayLose)
        .columns("confirmed_by", Personal)
}

/// This crate's own tables. `proof` is how long to keep what shows that a request
/// or hold was handled.
pub fn privacy(proof: Period) -> Tables {
    let of_request = LeadsTo::Row {
        key: "request_id",
        table: "privacy.request",
    };
    let is_proof = CanHold::No {
        why: "It is the record of requests and holds, and is kept anyway.",
    };
    let known_as = Kind::Json(vec![
        ("kind", Plain),
        ("value", Personal),
        ("proved_at", Personal),
        ("how", Personal),
        ("from", Personal),
        ("to", Personal),
    ]);
    Tables {
        part: "privacy",
        classes: vec![
            Class {
                tables: vec![
                    privacy_request(Column::blanked_by_own_code, known_as.clone())
                        .condition("closed_at IS NOT NULL")
                        .counts_from("closed_at"),
                    // An open request must keep its person until it closes.
                    privacy_request(Column::stays, known_as)
                        .condition("closed_at IS NULL")
                        .untimed(),
                    Table::new("privacy.step", of_request)
                        .columns("request_id register_hash calling_at attempts", Plain)
                        .columns("last_error created_at", Plain)
                        .columns("class state action kept_reason counts", Plain.exported())
                        .columns("cleared_at done_at", Plain.exported())
                        .columns("outside_ids", Personal.blanked_by_own_code()),
                    // Here, not with the files, because deleting a request deletes it.
                    Table::new("privacy.export_file", of_request)
                        .columns("id request_id sha256 bytes ready_at expires_at", Plain)
                        .columns("deleted_at created_at", Plain)
                        .columns("storage_key", EXPORT_FILE.stays())
                        .columns("reader_id", Personal.stays()),
                ],
                on_delete: OnDelete::Blank,
                limit: Limit::After(proof),
                export: Export::Marked,
                after: vec!["privacy.files"],
                hold: is_proof,
                ..Class::unsorted("privacy.requests")
            },
            Class {
                tables: vec![
                    hold(Column::blanked_by_own_code)
                        .condition("ended_at IS NOT NULL")
                        .counts_from("ended_at"),
                    // A live one must still say who it is for.
                    hold(Column::stays).condition("ended_at IS NULL").untimed(),
                ],
                on_delete: OnDelete::Blank,
                limit: Limit::After(proof),
                export: Export::LeftOut {
                    why: "Staff tell the person about a hold, unless the law forbids it.",
                },
                hold: is_proof,
                ..Class::unsorted("privacy.holds")
            },
            Class {
                tables: vec![Table::new("privacy.file_removal", of_request)
                    .columns("store request_id removing_at attempts last_error", Plain)
                    .columns("created_at", Plain)
                    .columns("storage_key", Personal)],
                on_delete: OnDelete::Delete,
                limit: Limit::None {
                    why: "Each row goes as soon as storage confirms the file has gone.",
                },
                export: Export::LeftOut {
                    why: "These files are already being deleted.",
                },
                hold: CanHold::No {
                    why: "A file is added only once its own class has been cleared.",
                },
                ..Class::unsorted("privacy.files")
            },
            Class {
                tables: vec![
                    schedule_run()
                        .condition("finished_at IS NOT NULL")
                        .counts_from("started_at"),
                    schedule_run().condition("finished_at IS NULL").untimed(),
                ],
                on_delete: OnDelete::Keep {
                    reason: "It shows that old records were deleted on time, as counts.",
                },
                limit: Limit::After(proof),
                export: Export::LeftOut {
                    why: "It names nobody but the member of staff who confirmed it.",
                },
                hold: is_proof,
                ..Class::unsorted("privacy.runs")
            },
        ],
        plain: vec![Table::new("privacy.restore_mark", LeadsTo::Nobody)
            .columns("only_row number ready_at seen_at created_at", Plain)
            .columns("shut_at log_read_at timed_since", Plain)],
        ..Tables::default()
    }
}

/// The store for exports. Make it private, keep it out of backups, and let it delete what is
/// 30 days old by itself: after a restore, nothing here remembers a newer file.
pub const EXPORTS: &str = "privacy-exports";
const EXPORT_FILE: Kind = Kind::File { store: EXPORTS };
