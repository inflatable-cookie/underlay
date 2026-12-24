use super::*;
use crate::blob::adapter::{BlobAdapter, BlobAdapterUploadExt};
use crate::blob::config::BlobUploadConfig;
use crate::blob::error::BlobError;
use crate::blob::types::DownloadRequest;

use aws_credential_types::provider::SharedCredentialsProvider;
use aws_credential_types::Credentials;
use aws_smithy_runtime::client::http::test_util::{ReplayEvent, StaticReplayClient};
use aws_smithy_types::body::SdkBody;
use aws_types::region::Region;
use aws_types::sdk_config::SdkConfig;

/// Build an `S3Adapter` whose HTTP traffic is served entirely by a
/// `StaticReplayClient`, so conditional-write and bounded-read behavior can
/// be proved against a request/response fixture without live storage.
fn s3_adapter_with_replay(events: Vec<ReplayEvent>) -> (S3Adapter, StaticReplayClient) {
    let replay_client = StaticReplayClient::new(events);

    let sdk_config = SdkConfig::builder()
        .behavior_version(aws_sdk_s3::config::BehaviorVersion::latest())
        .region(Region::new("us-east-1"))
        .credentials_provider(SharedCredentialsProvider::new(Credentials::for_tests()))
        .http_client(replay_client.clone())
        .build();

    let config = S3Config::new("fixture-bucket", "us-east-1");
    let adapter = S3Adapter::from_aws_config(&sdk_config, config);

    (adapter, replay_client)
}

fn json_response(status: u16) -> http::Response<SdkBody> {
    http::Response::builder()
        .status(status)
        .body(SdkBody::empty())
        .unwrap()
}

#[tokio::test]
async fn concurrent_uploads_share_successful_bucket_setup() {
    let uri = "https://fixture-bucket.s3.us-east-1.amazonaws.com";
    let event = |method, uri: String| {
        ReplayEvent::new(
            http::Request::builder()
                .method(method)
                .uri(uri)
                .body(SdkBody::empty())
                .unwrap(),
            json_response(200),
        )
    };
    let (mut adapter, replay) = s3_adapter_with_replay(vec![
        event("HEAD", format!("{uri}/")),
        event("PUT", format!("{uri}/?policy")),
        event("PUT", format!("{uri}/a.bin")),
        event("PUT", format!("{uri}/b.bin")),
    ]);
    adapter.config = adapter.config.public_read(true);

    let (first, second) = tokio::join!(
        adapter.put_bytes("a.bin", b"a", "application/octet-stream"),
        adapter.put_bytes("b.bin", b"b", "application/octet-stream"),
    );
    assert!(first.is_ok(), "{first:?}");
    assert!(second.is_ok(), "{second:?}");
    let requests: Vec<_> = replay.actual_requests().collect();
    assert_eq!(requests.len(), 4);
    assert_eq!(
        requests.iter().filter(|req| req.method() == "HEAD").count(),
        1
    );
    assert_eq!(
        requests
            .iter()
            .filter(|req| req.uri().ends_with("?policy"))
            .count(),
        1
    );
}

#[tokio::test]
async fn finalise_verified_bounds_the_body_even_if_head_reports_a_smaller_size() {
    let uri = "https://fixture-bucket.s3.us-east-1.amazonaws.com/a.png";
    let request = |method| {
        http::Request::builder()
            .method(method)
            .uri(uri)
            .body(SdkBody::empty())
            .unwrap()
    };
    let oversized_image = [b"\x89PNG\r\n\x1a\n".as_slice(), &[0; 24]].concat();
    let (adapter, _) = s3_adapter_with_replay(vec![
        ReplayEvent::new(
            request("HEAD"),
            http::Response::builder()
                .header("Content-Length", "8")
                .body(SdkBody::empty())
                .unwrap(),
        ),
        ReplayEvent::new(
            request("GET"),
            http::Response::new(SdkBody::from(oversized_image)),
        ),
    ]);

    let config = BlobUploadConfig::default().max_file_size_bytes(16);
    let error = adapter
        .finalise_upload_verified("a.png", "image/png", &config)
        .await
        .expect_err("the actual body exceeds the verification cap");
    assert!(matches!(error, BlobError::TooLarge(17, 16)), "{error:?}");
}

#[tokio::test]
async fn put_bytes_create_only_sends_one_conditional_put_with_if_none_match() {
    let (adapter, replay) = s3_adapter_with_replay(vec![ReplayEvent::new(
        http::Request::builder()
            .method("PUT")
            .uri("https://fixture-bucket.s3.us-east-1.amazonaws.com/media/a.png")
            .body(SdkBody::empty())
            .unwrap(),
        http::Response::builder()
            .status(200)
            .header("ETag", "\"abc123\"")
            .body(SdkBody::empty())
            .unwrap(),
    )]);

    let stored = adapter
        .put_bytes_create_only("media/a.png", b"published bytes", "image/png")
        .await
        .expect("first create should succeed");

    assert_eq!(stored.key, "media/a.png");
    assert_eq!(stored.size, b"published bytes".len() as u64);
    assert_eq!(stored.etag.as_deref(), Some("abc123"));

    let requests: Vec<_> = replay.actual_requests().collect();
    assert_eq!(requests.len(), 1, "must send exactly one PUT request");
    assert_eq!(requests[0].method(), "PUT");
    assert_eq!(
        requests[0]
            .headers()
            .get("if-none-match")
            .expect("PUT must carry If-None-Match"),
        "*"
    );
}

#[tokio::test]
async fn put_bytes_create_only_maps_a_412_precondition_failed_to_a_typed_collision() {
    let (adapter, _replay) = s3_adapter_with_replay(vec![ReplayEvent::new(
        http::Request::builder()
            .method("PUT")
            .uri("https://fixture-bucket.s3.us-east-1.amazonaws.com/media/a.png")
            .body(SdkBody::empty())
            .unwrap(),
        json_response(412),
    )]);

    let err = adapter
        .put_bytes_create_only("media/a.png", b"bytes", "image/png")
        .await
        .expect_err("412 must map to a collision, not success");

    assert!(matches!(err, BlobError::DestinationExists(_)));
}

#[tokio::test]
async fn put_bytes_create_only_maps_a_409_conditional_conflict_to_a_typed_collision() {
    let (adapter, _replay) = s3_adapter_with_replay(vec![ReplayEvent::new(
        http::Request::builder()
            .method("PUT")
            .uri("https://fixture-bucket.s3.us-east-1.amazonaws.com/media/a.png")
            .body(SdkBody::empty())
            .unwrap(),
        json_response(409),
    )]);

    let err = adapter
        .put_bytes_create_only("media/a.png", b"bytes", "image/png")
        .await
        .expect_err("409 must map to a collision, not success");

    assert!(matches!(err, BlobError::DestinationExists(_)));
}

#[tokio::test]
async fn put_bytes_create_only_maps_a_500_to_transport_failure_not_a_collision() {
    let (adapter, _replay) = s3_adapter_with_replay(vec![ReplayEvent::new(
        http::Request::builder()
            .method("PUT")
            .uri("https://fixture-bucket.s3.us-east-1.amazonaws.com/media/a.png")
            .body(SdkBody::empty())
            .unwrap(),
        json_response(500),
    )]);

    let err = adapter
        .put_bytes_create_only("media/a.png", b"bytes", "image/png")
        .await
        .expect_err("a real service failure must not read as success");

    assert!(!matches!(err, BlobError::DestinationExists(_)));
}

#[tokio::test]
async fn get_bytes_bounded_stops_at_max_plus_one_even_when_the_body_is_larger() {
    let oversized_body = vec![0x41u8; 1024];
    let (adapter, _replay) = s3_adapter_with_replay(vec![ReplayEvent::new(
        http::Request::builder()
            .method("GET")
            .uri("https://fixture-bucket.s3.us-east-1.amazonaws.com/media/big.bin")
            .body(SdkBody::empty())
            .unwrap(),
        http::Response::builder()
            .status(200)
            .body(SdkBody::from(oversized_body))
            .unwrap(),
    )]);

    let err = adapter
        .get_bytes_bounded("media/big.bin", 16)
        .await
        .expect_err("an over-limit source must be refused");

    match err {
        BlobError::TooLarge(observed, max) => {
            assert_eq!(max, 16);
            assert_eq!(
                observed, 17,
                "must stop at max_bytes + 1, not the full body"
            );
        }
        other => panic!("expected TooLarge, got {other:?}"),
    }
}

#[tokio::test]
async fn get_bytes_bounded_accepts_a_source_within_the_cap() {
    let (adapter, _replay) = s3_adapter_with_replay(vec![ReplayEvent::new(
        http::Request::builder()
            .method("GET")
            .uri("https://fixture-bucket.s3.us-east-1.amazonaws.com/media/small.bin")
            .body(SdkBody::empty())
            .unwrap(),
        http::Response::builder()
            .status(200)
            .body(SdkBody::from(vec![9u8; 5]))
            .unwrap(),
    )]);

    let bytes = adapter
        .get_bytes_bounded("media/small.bin", 16)
        .await
        .expect("a within-cap source must be accepted");

    assert_eq!(bytes, vec![9u8; 5]);
}

#[tokio::test]
async fn initiate_upload_includes_signed_user_metadata_headers_in_required_headers() {
    let (adapter, _replay) = s3_adapter_with_replay(vec![ReplayEvent::new(
        http::Request::builder()
            .method("HEAD")
            .uri("https://fixture-bucket.s3.us-east-1.amazonaws.com/")
            .body(SdkBody::empty())
            .unwrap(),
        json_response(200),
    )]);

    let request = UploadRequest::parse_key("media/photo.png", "image/png", 128)
        .unwrap()
        .metadata("tenant-id", "acme")
        .metadata("uploader", "user-42");

    let plan = adapter
        .initiate_upload(request)
        .await
        .expect("presigned upload plan");

    assert_eq!(
        plan.required_headers
            .get("Content-Type")
            .map(String::as_str),
        Some("image/png")
    );
    assert_eq!(
        plan.required_headers
            .get("x-amz-meta-tenant-id")
            .map(String::as_str),
        Some("acme")
    );
    assert_eq!(
        plan.required_headers
            .get("x-amz-meta-uploader")
            .map(String::as_str),
        Some("user-42")
    );
}

#[test]
fn minio_dev_config_uses_path_style_endpoint_and_bucket_public_base() {
    let config = S3Config::minio_dev("acme-media", "http://s3.acme.test:9000/");

    assert_eq!(config.bucket(), "acme-media");
    assert_eq!(config.region(), "us-east-1");
    assert_eq!(config.endpoint_url_ref(), Some("http://s3.acme.test:9000"));
    assert_eq!(
        config.public_url_base_ref(),
        Some("http://s3.acme.test:9000/acme-media")
    );
    assert!(config.path_style_enabled());
    assert!(config.public_read_enabled());
    assert_eq!(config.presign_url_base_ref(), None);
}

fn test_s3_config() -> Option<S3Config> {
    let bucket = std::env::var("UNDERLAY_BLOB_S3_TEST_BUCKET").ok()?;
    let region =
        std::env::var("UNDERLAY_BLOB_S3_TEST_REGION").unwrap_or_else(|_| "us-east-1".to_string());
    let endpoint_url = std::env::var("UNDERLAY_BLOB_S3_TEST_ENDPOINT").ok();
    let path_style = std::env::var("UNDERLAY_BLOB_S3_TEST_PATH_STYLE")
        .ok()
        .map(|v| v.eq_ignore_ascii_case("true"))
        .unwrap_or(endpoint_url.is_some());

    let mut config = S3Config::new(bucket, region).path_style(path_style);
    if let Some(endpoint) = endpoint_url {
        config = config.endpoint_url(endpoint);
    }

    Some(config)
}

fn unique_key() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("underlay-blob-integration/{nanos}.txt")
}

#[tokio::test]
async fn s3_adapter_round_trip_put_head_get_delete() {
    let Some(config) = test_s3_config() else {
        return;
    };

    let adapter = S3Adapter::new(config)
        .await
        .expect("failed to create S3 adapter for integration test");

    let key = unique_key();
    let bytes = b"underlay s3 integration test";
    let content_type = "text/plain";

    let stored = adapter
        .put_bytes(&key, bytes, content_type)
        .await
        .expect("put_bytes should upload object");
    assert_eq!(stored.key, key);
    assert_eq!(stored.size, bytes.len() as u64);

    let info = adapter
        .head(&key)
        .await
        .expect("head should find uploaded object");
    assert_eq!(info.size, bytes.len() as u64);
    assert_eq!(info.content_type, content_type);

    let downloaded = adapter
        .get_bytes(&key)
        .await
        .expect("get_bytes should download uploaded object");
    assert_eq!(downloaded, bytes);

    let signed = adapter
        .signed_download_url(DownloadRequest::parse_key(&key).unwrap())
        .await
        .expect("signed_download_url should return URL");
    assert!(!signed.url.is_empty());

    adapter
        .delete(&key)
        .await
        .expect("delete should remove uploaded object");

    let head_after_delete = adapter.head(&key).await;
    assert!(matches!(head_after_delete, Err(BlobError::NotFound(_))));
}

#[tokio::test]
async fn listing_reads_every_page_and_fails_rather_than_stop_short() {
    let page = |uri: &str, status: u16, body: &str| {
        ReplayEvent::new(
            http::Request::builder()
                .uri(uri)
                .body(SdkBody::empty())
                .unwrap(),
            http::Response::builder()
                .status(status)
                .body(SdkBody::from(body))
                .unwrap(),
        )
    };
    let first = "https://fixture-bucket.s3.us-east-1.amazonaws.com/?list-type=2&prefix=log%2F";
    let next = "https://fixture-bucket.s3.us-east-1.amazonaws.com/?list-type=2&prefix=log%2F&continuation-token=more";
    let one = "<ListBucketResult><IsTruncated>true</IsTruncated><NextContinuationToken>more</NextContinuationToken><Contents><Key>log/b</Key></Contents></ListBucketResult>";
    let two = "<ListBucketResult><IsTruncated>false</IsTruncated><Contents><Key>log/a</Key></Contents></ListBucketResult>";

    let (adapter, replay) =
        s3_adapter_with_replay(vec![page(first, 200, one), page(next, 200, two)]);
    assert_eq!(adapter.list_keys("log/").await.unwrap(), ["log/a", "log/b"]);
    replay.assert_requests_match(&[]);

    let (adapter, _) = s3_adapter_with_replay(vec![page(first, 200, one), page(next, 403, "")]);
    adapter.list_keys("log/").await.unwrap_err();
}

fn object_event(method: &str, response: http::Response<SdkBody>) -> ReplayEvent {
    let request = http::Request::builder()
        .method(method)
        .uri("https://fixture-bucket.s3.us-east-1.amazonaws.com/exports/a.zip")
        .body(SdkBody::empty())
        .unwrap();
    ReplayEvent::new(request, response)
}

fn scratch_file(name: &str) -> std::fs::File {
    let path = std::env::temp_dir().join(format!(
        "underlay-s3-{name}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
    ));
    let file = std::fs::File::options()
        .create_new(true)
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    std::fs::remove_file(path).unwrap();
    file
}

#[tokio::test]
async fn a_file_is_sent_from_its_start_in_one_conditional_put() {
    use std::io::Write;
    let ok = http::Response::new(SdkBody::empty());
    let (adapter, replay) = s3_adapter_with_replay(vec![
        object_event("PUT", ok),
        object_event("PUT", json_response(412)),
    ]);
    let mut file = scratch_file("put");
    file.write_all(b"all the words").unwrap();
    let again = file.try_clone().unwrap();

    let stored = adapter
        .put_file_create_only("exports/a.zip", file, "application/zip")
        .await
        .unwrap();
    assert_eq!(stored.size, 13);
    {
        let sent = replay.actual_requests().next().unwrap();
        assert_eq!(sent.headers().get("if-none-match"), Some("*"));
    }
    let taken = adapter
        .put_file_create_only("exports/a.zip", again, "application/zip")
        .await;
    assert!(matches!(taken, Err(BlobError::DestinationExists(_))));
}

#[tokio::test]
async fn an_object_is_read_to_a_file_whole_or_not_at_all() {
    use std::io::{Read, Seek};
    let answer = |length: &str| {
        http::Response::builder()
            .header("Content-Length", length)
            .body(SdkBody::from("words"))
            .unwrap()
    };
    let (adapter, _) = s3_adapter_with_replay(vec![
        object_event("GET", answer("5")),
        object_event("GET", answer("9")),
        object_event("GET", json_response(404)),
    ]);
    let mut file = scratch_file("get");
    let to = || file.try_clone().unwrap();
    assert_eq!(adapter.get_to_file("exports/a.zip", to()).await.unwrap(), 5);
    adapter
        .get_to_file("exports/a.zip", to())
        .await
        .expect_err("it stopped before its end");
    adapter
        .get_to_file("exports/a.zip", to())
        .await
        .expect_err("there is none");
    file.rewind().unwrap();
    let mut read = String::new();
    file.read_to_string(&mut read).unwrap();
    assert!(read.starts_with("words"));
}
