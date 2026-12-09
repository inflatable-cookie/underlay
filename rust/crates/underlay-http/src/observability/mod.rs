//! Request IDs, request spans, and distributed trace context.

#[cfg(feature = "tracing")]
mod http_trace;
mod request_id;
#[cfg(feature = "opentelemetry")]
mod trace_context;

#[cfg(test)]
#[path = "tests/request_id_tests.rs"]
mod request_id_tests;

pub use crate::observability::request_id::{RequestId, RequestIdLayer, REQUEST_ID_HEADER};
#[cfg(feature = "opentelemetry")]
pub use crate::observability::trace_context::{
    TraceContext, TRACEPARENT_HEADER, TRACESTATE_HEADER,
};
#[cfg(feature = "tracing")]
pub use http_trace::trace_layer;
pub use underlay_core::{Environment, LogFormat};

pub fn request_id_layer() -> RequestIdLayer {
    RequestIdLayer::default()
}

#[cfg(test)]
#[path = "tests/lib_tests.rs"]
mod tests;
