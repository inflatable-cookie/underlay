//! Blob storage and media library for Underlay applications.
//!
//! Enable `blob` for the storage adapter contract, `local` or `s3` for
//! a built-in adapter, and `config` for S3 configuration from Underlay sections.
//! Enable `media` for media types, repositories, and object-key generation.
//! The `renditions` and `nightfire` features add image processing and Nightfire
//! media usage tracking respectively.

#[cfg(feature = "blob")]
pub mod blob;
#[cfg(feature = "media")]
pub mod media;
