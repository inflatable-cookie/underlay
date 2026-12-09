//! Blob storage infrastructure for Underlay applications.
//!
//! This crate provides a flexible, adapter-based blob storage system that supports
//! multiple backends (AWS S3, MinIO, local filesystem, etc.) for storing and retrieving
//! binary objects like images and PDFs.
//!
//! # Quick Start
//!
//! ```rust,ignore
//! use std::sync::Arc;
//! use underlay_storage::blob::{BlobAdapter, BlobObjectKey, DownloadRequest, NoopAdapter, UploadRequest};
//!
//! // Create an adapter (using noop for testing)
//! let adapter = Arc::new(NoopAdapter::new());
//! let object_key = BlobObjectKey::parse("media/123/photo.jpg")?;
//!
//! // Initiate an upload
//! let request = UploadRequest::from_object_key(object_key.clone(), "image/jpeg", 1024);
//! let plan = adapter.initiate_upload(request).await?;
//!
//! // Client uploads to plan.upload_url...
//!
//! // Finalise the upload
//! let stored = adapter.finalise_upload("media/123/photo.jpg").await?;
//!
//! // Get URLs
//! let public = adapter.public_url("media/123/photo.jpg");
//! let signed = adapter.signed_download_url(DownloadRequest::from_object_key(object_key)).await?;
//! ```
//!
//! # Adapter Pattern
//!
//! The crate uses the adapter pattern to support different storage backends:
//!
//! - `NoopAdapter` - Does nothing (for testing)
//! - `S3Adapter` - AWS S3 or S3-compatible storage such as MinIO (requires `s3` feature)
//! - `LocalAdapter` - Local filesystem (legacy/utility seam, requires `local` feature)
//!
//! All adapters implement the `BlobAdapter` trait.
//!
//! # Verified Promotion
//!
//! [`BlobAdapterPromotionExt::promote_verified`] binds one server-side byte
//! capture to a distinct, exclusively-created destination for immutable
//! media publication; see its doc comment for the full contract.
//! [`BlobAdapterPromotionExt::promote_verified_owned`] adds token-bound
//! destination ownership, and
//! [`BlobAdapterPromotionExt::recover_owned_publication`] recovers those
//! facts from destination head after process loss.
//!
//! # Features
//!
//! - `s3` - Enable the AWS S3 adapter (adds `aws-sdk-s3` dependency)
//! - `local` - Enable the local filesystem adapter
//!
//! # Security Note
//!
//! Underlay's preferred local-development blob path is the S3 adapter pointed at
//! a bundled MinIO instance. The `LocalAdapter` remains available as a narrow
//! filesystem seam, but browser-facing `dev-uploads` style flows should not be
//! the default consumer pattern anymore.

mod adapter;
pub mod adapters;
mod config;
mod error;
mod owned;
mod promotion;
#[cfg(feature = "config")]
mod section;
mod sniff;
mod types;

// Re-export main types
pub use adapter::{BlobAdapter, BlobAdapterObjectKeyExt, BlobAdapterUploadExt, NoopAdapter};
pub use config::{BlobUploadConfig, DEFAULT_ALLOWED_CONTENT_TYPES};
pub use error::{BlobError, BlobResult};
pub use owned::{OwnedDestinationAuthority, OwnedPublicationFacts, OwnershipToken};
pub use promotion::{BlobAdapterPromotionExt, VerifiedPromotionResult};
pub use sniff::{content_matches_declared, sniff_content_type};
pub use types::{
    content_disposition_attachment, validate_blob_object_key, BlobObjectKey, BlobObjectKeyError,
    DownloadRequest, ObjectInfo, SignedUrl, StoredObject, UploadPlan, UploadRequest,
};

// Re-export adapters based on features
#[cfg(feature = "s3")]
pub use adapters::{S3Adapter, S3Config};

#[cfg(feature = "local")]
pub use adapters::{LocalAdapter, LocalConfig};
