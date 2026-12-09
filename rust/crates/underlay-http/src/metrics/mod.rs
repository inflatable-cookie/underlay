//! Prometheus registry and Axum metrics handler.

mod registry;
mod serve;

pub use crate::metrics::registry::{
    default_registry, register_build_info, register_default_metrics,
    register_default_metrics_with_build_info, BuildInfo, DefaultRegistry,
};
pub use crate::metrics::serve::metrics_handler;

#[cfg(test)]
#[path = "tests/metrics_tests.rs"]
mod tests;
