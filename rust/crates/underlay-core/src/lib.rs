//! Shared identifiers, envelopes, query types and opt-in runtime utilities.

#[cfg(feature = "aws")]
pub mod aws;
mod aws_config_source;
#[cfg(feature = "client")]
pub mod client;
pub mod contracts;
mod dto;
mod environment;
mod error;
mod id;
pub mod query;
#[cfg(feature = "secret")]
pub mod secret;
#[cfg(feature = "telemetry")]
pub mod telemetry;
#[cfg(feature = "validation")]
pub mod validation;

pub use crate::aws_config_source::AwsConfigSource;
pub use crate::dto::{ErrorBody, ErrorEnvelope, ListResponse, SingleResponse};
pub use crate::environment::{Environment, LogFormat};
pub use crate::error::{AppError, AppResult, ErrorCode};
pub use crate::id::{IdGenerator, RawUuid, SystemIdGenerator, Uuid};

#[cfg(test)]
#[path = "tests/core_tests.rs"]
mod tests;
