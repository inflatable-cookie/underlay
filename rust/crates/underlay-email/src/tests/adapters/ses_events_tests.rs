use std::sync::OnceLock;

use rcgen::{
    BasicConstraints, CertificateParams, CustomExtension, ExtendedKeyUsagePurpose, IsCa, Issuer,
    KeyPair, KeyUsagePurpose, SigningKey, PKCS_RSA_SHA256,
};
use serde_json::json;

use super::*;

const TOPIC: &str = "arn:aws:sns:eu-west-1:123456789012:acme-mail";
const CERTIFICATE: &str =
    "https://sns.eu-west-1.amazonaws.com/SimpleNotificationService-0123abcd.pem";
const ISSUER: &str = "http://crt.r2m01.amazontrust.com/r2m01.cer";
const SENT_AT: &str = "2026-12-20T10:00:00.000Z";
const OURS: &str = "0197a1b2-0000-7000-8000-000000000001";

fn now() -> DateTime<Utc> {
    SENT_AT.parse().unwrap()
}

/// A root, an issuer under it and SNS's certificate under that.
struct Authority {
    root: Vec<u8>,
    issuer: Vec<u8>,
    own: String,
    /// For another name, under the same root.
    other_name: String,
    /// It ran out before the message was sent.
    ended: String,
    key: KeyPair,
}

fn authority() -> &'static Authority {
    static MADE: OnceLock<Authority> = OnceLock::new();
    MADE.get_or_init(|| {
        let ca = |name: &str| {
            let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
            params
                .distinguished_name
                .push(rcgen::DnType::CommonName, name);
            params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
            params.key_usages = vec![KeyUsagePurpose::KeyCertSign];
            params
        };
        let root_key = KeyPair::generate().unwrap();
        let root_params = ca("Test root");
        let root = root_params.self_signed(&root_key).unwrap();
        let root_issuer = Issuer::new(root_params, root_key);
        let issuer_key = KeyPair::generate().unwrap();
        let issuer_params = ca("Test issuer");
        let issuer = issuer_params.signed_by(&issuer_key, &root_issuer).unwrap();
        let issuer_signer = Issuer::new(issuer_params, issuer_key);

        let key = KeyPair::generate_for(&PKCS_RSA_SHA256).unwrap();
        let leaf = |name: &str, end: i32| {
            let mut params = CertificateParams::new(vec![name.to_owned()]).unwrap();
            params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
            params.not_before = rcgen::date_time_ymd(2026, 1, 1);
            params.not_after = rcgen::date_time_ymd(end, 6, 1);
            params.custom_extensions = vec![issuer_extension()];
            params.signed_by(&key, &issuer_signer).unwrap().pem()
        };
        Authority {
            root: root.der().to_vec(),
            issuer: issuer.der().to_vec(),
            own: leaf("sns.amazonaws.com", 2027),
            other_name: leaf("mail.example.com", 2027),
            ended: leaf("sns.amazonaws.com", 2026),
            key,
        }
    })
}

/// Authority information access, naming where the issuer's certificate is.
fn issuer_extension() -> CustomExtension {
    let method = [0x06, 0x08, 0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x30, 0x02];
    let mut place = vec![0x86, ISSUER.len() as u8];
    place.extend(ISSUER.as_bytes());
    let mut description = vec![0x30, (method.len() + place.len()) as u8];
    description.extend(method);
    description.extend(place);
    let mut content = vec![0x30, description.len() as u8];
    content.extend(description);
    CustomExtension::from_oid_content(&[1, 3, 6, 1, 5, 5, 7, 1, 1], content)
}

/// Serves fixed files and counts what was asked for.
#[derive(Default)]
struct Files {
    files: Mutex<HashMap<String, Vec<u8>>>,
    asked: Mutex<Vec<String>>,
}

#[async_trait]
impl Fetch for Files {
    async fn get(&self, url: &str) -> Result<Vec<u8>, EventRefused> {
        self.asked.lock().unwrap().push(url.to_owned());
        let files = self.files.lock().unwrap();
        if files.is_empty() {
            return Err(EventRefused::Unavailable);
        }
        files.get(url).cloned().ok_or(EventRefused::NotGenuine)
    }
}

fn reader(certificate: &str) -> (SesEvents, Arc<Files>) {
    let files = Arc::new(Files::default());
    files.files.lock().unwrap().extend([
        (CERTIFICATE.to_owned(), certificate.as_bytes().to_vec()),
        (ISSUER.to_owned(), authority().issuer.clone()),
    ]);
    let root = CertificateDer::from(authority().root.clone());
    let root = webpki::anchor_from_trusted_cert(&root).unwrap().to_owned();
    let events = SesEvents::build(vec![TOPIC.into()], vec![root], files.clone()).unwrap();
    (events, files)
}

fn notification(message: &str) -> Value {
    json!({
        "Type": "Notification", "MessageId": "22b80b92-fdea-4c2c-8f9d-bdfb0c7bf324",
        "TopicArn": TOPIC, "Subject": "Amazon SES Email Event Notification",
        "Message": message, "Timestamp": SENT_AT, "SignatureVersion": "2",
        "SigningCertURL": CERTIFICATE,
        "UnsubscribeURL": "https://sns.eu-west-1.amazonaws.com/?Action=Unsubscribe"
    })
}

fn sign(mut body: Value) -> Vec<u8> {
    body["Signature"] = json!("");
    let envelope: Envelope = serde_json::from_value(body.clone()).unwrap();
    let text = envelope.signed_text().unwrap();
    body["Signature"] = json!(STANDARD.encode(authority().key.sign(text.as_bytes()).unwrap()));
    body.to_string().into_bytes()
}

fn mail() -> Value {
    json!({
        "timestamp": SENT_AT, "messageId": "EXAMPLE7c191be45-e9aedb9a-000000",
        "source": "sender@example.com", "destination": ["person@example.com"],
        "tags": { "ses:configuration-set": ["codes"], MESSAGE_ID_FIELD: [OURS] }
    })
}

fn bounce(kind: &str, subtype: &str) -> Value {
    json!({
        "eventType": "Bounce", "mail": mail(),
        "bounce": {
            "bounceType": kind, "bounceSubType": subtype, "timestamp": SENT_AT,
            "bouncedRecipients": [{ "emailAddress": "person@example.com", "status": "5.1.1" }],
            "feedbackId": "01000157c44f053b-61b59c11"
        }
    })
}

async fn read(body: &[u8]) -> Result<SesNotice, EventRefused> {
    reader(&authority().own).0.read_at(body, now()).await
}

#[tokio::test]
async fn a_message_from_our_topic_is_read_and_the_issuer_is_found() {
    let (events, files) = reader(&authority().own);
    let body = sign(notification(&bounce("Permanent", "General").to_string()));
    for _ in 0..2 {
        let SesNotice::Events(found) = events.read_at(&body, now()).await.unwrap() else {
            panic!("expected events");
        };
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].kind(), EventKind::HardBounce);
        assert_eq!(found[0].message_id(), Uuid::parse_str(OURS).ok());
        assert_eq!(found[0].recipient().unwrap().email, "person@example.com");
        assert_eq!(
            found[0].provider_message_id(),
            Some("EXAMPLE7c191be45-e9aedb9a-000000")
        );
    }
    assert_eq!(
        *files.asked.lock().unwrap(),
        [CERTIFICATE, ISSUER],
        "kept after the first"
    );
    // A kept certificate still runs out.
    let later: DateTime<Utc> = "2027-07-01T00:00:00Z".parse().unwrap();
    assert_eq!(
        events.read_at(&body, later).await.unwrap_err(),
        EventRefused::NotGenuine
    );
}

#[tokio::test]
async fn another_topic_is_refused_however_well_signed_and_fetches_nothing() {
    let (events, files) = reader(&authority().own);
    let forged = "arn:aws:sns:eu-west-1:999999999999:acme-mail";
    let message = bounce("Permanent", "General").to_string();
    let mut notice = notification(&message);
    notice["TopicArn"] = json!(forged);
    let mut confirm = notification("You have chosen to subscribe");
    confirm["Type"] = json!("SubscriptionConfirmation");
    confirm["TopicArn"] = json!(forged);
    confirm["Token"] = json!("2336412f37");
    confirm["SubscribeURL"] =
        json!("https://sns.eu-west-1.amazonaws.com/?Action=ConfirmSubscription&Token=2336412f37");
    let mut old_method = notification(&message);
    old_method["SignatureVersion"] = json!("1");
    for body in [notice, confirm, old_method] {
        assert_eq!(
            events.read_at(&sign(body), now()).await.unwrap_err(),
            EventRefused::NotGenuine
        );
    }
    assert!(files.asked.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_changed_message_or_a_certificate_that_is_not_sns_is_refused() {
    let body = sign(notification(&bounce("Permanent", "General").to_string()));
    for (field, value) in [
        ("Message", json!(bounce("Permanent", "NoEmail").to_string())),
        ("MessageId", json!("other")),
        ("Subject", json!("other")),
        ("Subject", Value::Null),
        ("Timestamp", json!("2026-12-20T10:00:01.000Z")),
        ("Signature", json!("AAAA")),
        ("Type", json!("UnsubscribeConfirmation")),
    ] {
        let mut changed: Value = serde_json::from_slice(&body).unwrap();
        changed[field] = value;
        let result = read(changed.to_string().as_bytes()).await;
        assert_eq!(result.unwrap_err(), EventRefused::NotGenuine, "{field}");
    }
    for certificate in [&authority().other_name, &authority().ended, ""] {
        let (events, _) = reader(certificate);
        let result = events.read_at(&body, now()).await;
        assert_eq!(result.unwrap_err(), EventRefused::NotGenuine);
    }
    // The same certificate, with nothing we trust above it.
    let files = reader(&authority().own).1;
    let untrusted = SesEvents::build(vec![TOPIC.into()], Vec::new(), files).unwrap();
    let result = untrusted.read_at(&body, now()).await;
    assert_eq!(result.unwrap_err(), EventRefused::NotGenuine);

    // AWS has no such certificate.
    let (events, files) = reader(&authority().own);
    files.files.lock().unwrap().remove(CERTIFICATE);
    let result = events.read_at(&body, now()).await;
    assert_eq!(result.unwrap_err(), EventRefused::NotGenuine);

    // AWS did not answer, so it should send the event again.
    let (events, files) = reader(&authority().own);
    files.files.lock().unwrap().clear();
    assert_eq!(
        events.read_at(&body, now()).await.unwrap_err(),
        EventRefused::Unavailable
    );
}

#[tokio::test]
async fn an_old_event_is_refused_and_a_late_retry_is_not() {
    let (events, _) = reader(&authority().own);
    let body = sign(notification(&bounce("Permanent", "General").to_string()));
    let after = |minutes| now() + chrono::Duration::minutes(minutes);
    assert!(events.read_at(&body, after(70)).await.is_ok());
    assert!(events.read_at(&body, after(-4)).await.is_ok());
    for minutes in [76, -6] {
        let result = events.read_at(&body, after(minutes)).await;
        assert_eq!(result.unwrap_err(), EventRefused::TooOld);
    }
}

#[tokio::test]
async fn our_own_topic_is_confirmed_at_aws_and_nowhere_else() {
    let (events, files) = reader(&authority().own);
    let mut confirm = notification("You have chosen to subscribe");
    confirm["Type"] = json!("SubscriptionConfirmation");
    confirm["Token"] = json!("2336412f37");
    let url = "https://sns.eu-west-1.amazonaws.com/?Action=ConfirmSubscription&Token=2336412f37";
    confirm["SubscribeURL"] = json!(url);
    let SesNotice::Subscribe(subscription) =
        events.read_at(&sign(confirm.clone()), now()).await.unwrap()
    else {
        panic!("expected a subscription");
    };
    assert!(!format!("{subscription:?}").contains("2336412f37"));
    files
        .files
        .lock()
        .unwrap()
        .insert(url.into(), b"<ok/>".to_vec());
    events.confirm(subscription).await.unwrap();
    assert_eq!(files.asked.lock().unwrap().last().unwrap(), url);

    confirm["SubscribeURL"] = json!("https://example.com/?Action=ConfirmSubscription");
    assert_eq!(
        events.read_at(&sign(confirm), now()).await.unwrap_err(),
        EventRefused::NotGenuine
    );
}

#[test]
fn only_an_sns_host_can_supply_a_certificate() {
    for good in [
        CERTIFICATE,
        "https://sns.us-gov-west-1.amazonaws.com/SimpleNotificationService-1.pem",
        "https://sns.cn-north-1.amazonaws.com.cn/SimpleNotificationService-1.pem",
    ] {
        assert!(certificate_host(good).is_some(), "{good}");
    }
    for bad in [
        "http://sns.eu-west-1.amazonaws.com/SimpleNotificationService-1.pem",
        // A bucket named `sns`.
        "https://sns.s3.amazonaws.com/SimpleNotificationService-1.pem",
        "https://sns.s3-eu-west-1.amazonaws.com/SimpleNotificationService-1.pem",
        "https://sns.s3.eu-west-1.amazonaws.com/SimpleNotificationService-1.pem",
        "https://sns.eu-west-1.amazonaws.com.example.com/SimpleNotificationService-1.pem",
        "https://user@sns.eu-west-1.amazonaws.com/SimpleNotificationService-1.pem",
        "https://sns.eu-west-1.amazonaws.com:8443/SimpleNotificationService-1.pem",
        "https://example.com/sns.eu-west-1.amazonaws.com/SimpleNotificationService-1.pem",
        "https://sns.eu-west-1.amazonaws.com/other.pem",
        "https://sns.eu-west-1.amazonaws.com/SimpleNotificationService-1.pem?x=.pem",
        "https://sns.eu-west-1.amazonaws.com/SimpleNotificationService-../x.pem",
    ] {
        assert_eq!(certificate_host(bad), None, "{bad}");
    }
    for topics in [
        vec![],
        vec!["acme-mail".to_owned()],
        vec!["arn:aws:sqs:a:b:c".to_owned()],
    ] {
        assert!(SesEvents::new(topics).is_err());
    }
}

#[test]
fn each_kind_is_translated() {
    let complaint = |subtype: Value, feedback: &str| {
        json!({
            "eventType": "Complaint", "mail": mail(),
            "complaint": {
                "complainedRecipients": [{ "emailAddress": "person@example.com" }],
                "timestamp": SENT_AT, "feedbackId": "01000157c44f053b", "complaintSubType": subtype,
                "complaintFeedbackType": feedback
            }
        })
    };
    let delivery = |field: &str| {
        json!({
            field: "Delivery", "mail": mail(),
            "delivery": { "timestamp": SENT_AT, "recipients": ["person@example.com"] }
        })
    };
    let reject =
        json!({ "eventType": "Reject", "mail": mail(), "reject": { "reason": "Bad content" } });
    for (body, expected) in [
        (bounce("Permanent", "General"), Some(EventKind::HardBounce)),
        (bounce("Permanent", "NoEmail"), Some(EventKind::HardBounce)),
        // Their own list, which is not a new bounce or complaint.
        (
            bounce("Permanent", "Suppressed"),
            Some(EventKind::ProviderBlocked),
        ),
        (
            bounce("Permanent", "OnAccountSuppressionList"),
            Some(EventKind::ProviderBlocked),
        ),
        (
            bounce("Transient", "MailboxFull"),
            Some(EventKind::SoftBounce),
        ),
        (
            bounce("Undetermined", "Undetermined"),
            Some(EventKind::SoftBounce),
        ),
        (complaint(Value::Null, "abuse"), Some(EventKind::Complaint)),
        (
            complaint(json!("OnAccountSuppressionList"), "abuse"),
            Some(EventKind::ProviderBlocked),
        ),
        (complaint(Value::Null, "not-spam"), None),
        (delivery("eventType"), Some(EventKind::Delivered)),
        (delivery("notificationType"), Some(EventKind::Delivered)),
        (reject, Some(EventKind::ProviderBlocked)),
        (
            json!({ "eventType": "Send", "mail": mail(), "send": {} }),
            None,
        ),
    ] {
        let found = events(&body.to_string()).unwrap();
        assert_eq!(found.first().map(ProviderEvent::kind), expected, "{body}");
        for event in &found {
            assert_eq!(event.recipient().unwrap().email, "person@example.com");
            assert!(event.occurred_at().is_some());
        }
    }
    let greeting = "Successfully validated SNS topic for Amazon SES event publishing.";
    assert!(events(greeting).unwrap().is_empty());
    for broken in [
        "text",
        "{}",
        r#"{"eventType":"Bounce","mail":{"messageId":"1"}}"#,
    ] {
        assert_eq!(events(broken).unwrap_err(), EventRefused::Unreadable);
    }

    // One event for each person it names, each with its own key.
    let mut two = bounce("Permanent", "General");
    two["bounce"]["bouncedRecipients"] = json!([
        { "emailAddress": "one@example.com" }, { "emailAddress": "Two <two@example.com>" }
    ]);
    let found = events(&two.to_string()).unwrap();
    assert_eq!(found.len(), 2);
    assert_ne!(found[0].key(), found[1].key());
    assert_eq!(found[1].recipient().unwrap().email, "two@example.com");
}
