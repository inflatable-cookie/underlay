use super::{trace_layer, UnderlayMakeSpan};
use crate::observability::RequestId;
use http::Request;
use std::sync::{Arc, Mutex};
use tower_http::trace::MakeSpan;
use tracing::field::{Field, Visit};
use tracing::Subscriber;
use tracing_subscriber::{
    layer::{Context, Layer},
    prelude::*,
    registry,
};

struct SpanFieldCapture(Arc<Mutex<Vec<String>>>);

impl<S> Layer<S> for SpanFieldCapture
where
    S: Subscriber,
{
    fn on_new_span(
        &self,
        attrs: &tracing::span::Attributes<'_>,
        _id: &tracing::span::Id,
        _ctx: Context<'_, S>,
    ) {
        attrs.record(&mut SpanFieldVisitor(Arc::clone(&self.0)));
    }
}

struct SpanFieldVisitor(Arc<Mutex<Vec<String>>>);

impl Visit for SpanFieldVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0
            .lock()
            .expect("capture lock should not be poisoned")
            .push(format!("{}={value:?}", field.name()));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.0
            .lock()
            .expect("capture lock should not be poisoned")
            .push(format!("{}={value}", field.name()));
    }
}

fn span_name_for_request(req: &Request<()>) -> Option<&'static str> {
    let subscriber = registry();
    let _guard = tracing::subscriber::set_default(subscriber);
    let mut make_span = UnderlayMakeSpan;
    let span = make_span.make_span(req);
    span.metadata().map(|meta| meta.name())
}

#[test]
fn make_span_includes_expected_span_name() {
    let mut req = Request::builder()
        .method("POST")
        .uri("/v1/example")
        .body(())
        .expect("request should build");
    req.extensions_mut().insert(RequestId::new());

    assert_eq!(span_name_for_request(&req), Some("http.request"));
}

#[test]
fn make_span_handles_missing_request_id_extension() {
    let req = Request::builder()
        .method("GET")
        .uri("/health")
        .body(())
        .expect("request should build");

    assert_eq!(span_name_for_request(&req), Some("http.request"));
}

#[test]
fn make_span_records_path_without_query_string() {
    let req = Request::builder()
        .method("GET")
        .uri("/reset?token=secret&email=a@b.c")
        .body(())
        .expect("request should build");
    let captured = Arc::new(Mutex::new(Vec::new()));
    let subscriber = registry().with(SpanFieldCapture(Arc::clone(&captured)));

    tracing::subscriber::with_default(subscriber, || {
        let mut make_span = UnderlayMakeSpan;
        drop(make_span.make_span(&req));
    });

    let output = captured
        .lock()
        .expect("capture lock should not be poisoned")
        .join(" ");
    assert!(
        output.contains("path="),
        "expected path field, got: {output}"
    );
    assert!(
        output.contains("/reset"),
        "expected request path, got: {output}"
    );
    assert!(!output.contains("secret"), "query token leaked: {output}");
    assert!(!output.contains("a@b.c"), "query email leaked: {output}");
}

#[test]
fn trace_layer_constructs_successfully() {
    let _layer = trace_layer();
}

#[cfg(feature = "opentelemetry")]
#[test]
fn make_span_accepts_traceparent_headers() {
    let req = Request::builder()
        .method("GET")
        .uri("/health")
        .header(
            crate::observability::TRACEPARENT_HEADER,
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
        )
        .header(crate::observability::TRACESTATE_HEADER, "vendor=value")
        .body(())
        .expect("request should build");

    assert_eq!(span_name_for_request(&req), Some("http.request"));
}
