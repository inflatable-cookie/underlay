use super::*;
use crate::types::EmailAddress;

#[tokio::test]
async fn test_noop_adapter() {
    let adapter = NoopAdapter::new();
    assert_eq!(adapter.name(), "noop");
    let mail = crate::tests_support::service_mail();
    let from = EmailAddress::new("sender@example.com").unwrap();
    assert_eq!(
        adapter.deliver(&from, &mail).await,
        DeliveryOutcome::Accepted {
            provider_message_id: Some(format!("noop-{}", mail.message_id())),
        }
    );
}

#[tokio::test]
async fn test_noop_adapter_health_check() {
    let adapter = NoopAdapter::new();
    assert!(adapter.health_check().await.is_ok());
}
