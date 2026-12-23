use underlay_email::{DeliveryOutcome, OutcomeReason};

use crate::{AttemptOutcome, MessageStatus, SuppressionReason, SuppressionScope};

#[test]
fn stored_words_read_back_and_unknown_ones_are_not_guessed() {
    for status in MessageStatus::ALL {
        assert_eq!(MessageStatus::parse(status.as_str()), Some(*status));
    }
    assert_eq!(MessageStatus::parse("QUEUED"), None);
    assert_eq!(SuppressionReason::parse("something_new"), None);

    for scope in [
        SuppressionScope::All,
        SuppressionScope::Optional,
        SuppressionScope::Purpose("newsletter".into()),
    ] {
        assert_eq!(SuppressionScope::parse(&scope.to_string()), Some(scope));
    }
    for unknown in ["", "purpose:", "purpose", "everything"] {
        assert_eq!(SuppressionScope::parse(unknown), None);
    }
}

#[test]
fn an_adapter_outcome_is_stored_under_the_same_word() {
    let reason = OutcomeReason::Settings;
    for (outcome, stored) in [
        (
            DeliveryOutcome::Accepted {
                provider_message_id: None,
            },
            AttemptOutcome::Accepted,
        ),
        (DeliveryOutcome::Refused { reason }, AttemptOutcome::Refused),
        (
            DeliveryOutcome::TryLater { reason, wait: None },
            AttemptOutcome::TryLater,
        ),
        (
            DeliveryOutcome::NotReady { reason },
            AttemptOutcome::NotReady,
        ),
        (DeliveryOutcome::Unknown { reason }, AttemptOutcome::Unknown),
    ] {
        assert_eq!(AttemptOutcome::parse(outcome.as_str()), Some(stored));
    }
}
