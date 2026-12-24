//! An app's own OpenAPI document, with the shared requests and replies in it.

#![allow(dead_code)] // Only what they say about themselves is used.

use serde_json::{json, Value};
use underlay_http::{ApiErrorEnvelope, ApiSingleResponse};
use utoipa::OpenApi;

use super::http::*;

#[derive(serde::Serialize, utoipa::ToSchema)]
struct AcmeFields {
    shop: Option<String>,
}

#[derive(serde::Deserialize, utoipa::ToSchema)]
struct Answers {
    age_confirmed: bool,
}

#[utoipa::path(post, path = "/v1/auth/entry/finish",
    request_body = EmailEntryFinish<Answers>,
    responses(
        (status = 200, body = ApiSingleResponse<SignedInReply<AcmeFields>>),
        (status = 400, body = ApiErrorEnvelope)
    ))]
fn entry_finish() {}

#[utoipa::path(post, path = "/v1/auth/login",
    request_body = PasswordSignIn,
    responses((status = 200, body = ApiSingleResponse<SignInReply<AcmeFields>>)))]
fn login() {}

#[utoipa::path(post, path = "/v1/auth/passkeys/finish",
    request_body = PasskeyCreated,
    responses((status = 200, body = ApiSingleResponse<PasskeyAddedReply<NoFields>>)))]
fn passkey_add_finish() {}

#[utoipa::path(get, path = "/v1/auth/methods",
    responses((status = 200, body = ApiSingleResponse<MethodsReply>)))]
fn methods() {}

#[derive(OpenApi)]
#[openapi(paths(entry_finish, login, passkey_add_finish, methods))]
struct Doc;

#[test]
fn an_app_publishes_them_in_its_own_document() {
    let doc = serde_json::to_value(Doc::openapi()).unwrap();
    let schemas = &doc["components"]["schemas"];
    let named = |part: &str| -> String {
        let found = schemas.as_object().unwrap().keys();
        let found: Vec<_> = found.filter(|name| name.starts_with(part)).collect();
        assert!(!found.is_empty(), "no {part} in {schemas:#}");
        schemas[found[0]].to_string()
    };
    let reply = named("SignedInReply");
    for part in [
        "access_token",
        "shop",
        "second_factor",
        "refresh_token",
    ] {
        assert!(reply.contains(part), "{part} in {reply}");
    }
    let sign_in = named("ApiSingleResponse_SignInReply");
    for status in ["signed_in", "second_factor", "factor_setup", "email_code"] {
        assert!(sign_in.contains(status), "{status} in {sign_in}");
    }
    assert!(named("EmailEntryFinish").contains("Answers"));
    assert_eq!(schemas["AttemptStarted"]["required"], json!(["attempt_id"]));
    let kinds = &schemas["SignInMethodKind"]["enum"];
    assert!(kinds.as_array().unwrap().contains(&json!("email_totp")));
    // Every reference leads somewhere.
    fn check(value: &Value, schemas: &Value) {
        match value {
            Value::Object(fields) => {
                if let Some(to) = fields.get("$ref").and_then(Value::as_str) {
                    let name = to.rsplit('/').next().unwrap();
                    assert!(schemas.get(name).is_some(), "{to} is missing");
                }
                fields.values().for_each(|value| check(value, schemas));
            }
            Value::Array(items) => items.iter().for_each(|value| check(value, schemas)),
            _ => {}
        }
    }
    check(&doc, schemas);
}
