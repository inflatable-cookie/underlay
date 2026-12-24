//! AWS S3-compatible blob storage adapter.

mod client;
mod config;

use std::collections::HashMap;

use async_trait::async_trait;
use aws_sdk_s3::presigning::PresigningConfig;
use aws_sdk_s3::primitives::{ByteStream, Length};
use aws_sdk_s3::Client;
use chrono::{DateTime, Utc};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use tokio::sync::OnceCell;
use tracing::warn;

use crate::blob::adapter::BlobAdapter;
use crate::blob::error::{BlobError, BlobResult};
use crate::blob::owned::OwnedPublicationFacts;
use crate::blob::types::{
    DownloadRequest, ObjectInfo, SignedUrl, StoredObject, UploadPlan, UploadRequest,
};

pub use config::S3Config;

/// AWS S3-compatible blob storage adapter.
pub struct S3Adapter {
    client: Client,
    presign_client: Client,
    config: S3Config,
    bucket_ready: OnceCell<()>,
}

#[async_trait]
impl BlobAdapter for S3Adapter {
    async fn initiate_upload(&self, request: UploadRequest) -> BlobResult<UploadPlan> {
        self.ensure_bucket_exists().await?;

        let expires_in = request.expires_in;
        let presigning_config = PresigningConfig::builder()
            .expires_in(expires_in)
            .build()
            .map_err(|e| BlobError::PresignError(e.to_string()))?;

        let content_length = i64::try_from(request.content_length)
            .map_err(|_| BlobError::TooLarge(request.content_length, i64::MAX as u64))?;

        let mut put_request = self
            .presign_client
            .put_object()
            .bucket(self.config.bucket())
            .key(request.key.as_str())
            .content_type(&request.content_type)
            .content_length(content_length);

        // Add metadata
        for (k, v) in &request.metadata {
            put_request = put_request.metadata(k, v);
        }

        let presigned = put_request
            .presigned(presigning_config)
            .await
            .map_err(|e| BlobError::PresignError(e.to_string()))?;

        let expires_at = Utc::now()
            + chrono::Duration::from_std(expires_in).unwrap_or_else(|_| chrono::Duration::hours(1));

        // Build required headers from the presigned request, including signed
        // user metadata headers (`x-amz-meta-*`) when metadata is present.
        let mut required_headers = HashMap::new();
        required_headers.insert("Content-Type".to_string(), request.content_type.clone());
        for (header_name, header_value) in presigned.headers() {
            if header_name.to_ascii_lowercase().starts_with("x-amz-meta-") {
                required_headers.insert(header_name.to_string(), header_value.to_string());
            }
        }

        Ok(UploadPlan {
            upload_url: presigned.uri().to_string(),
            method: "PUT".to_string(),
            required_headers,
            max_bytes: request.content_length,
            allowed_content_types: vec![request.content_type],
            expires_at,
            object_key: request.key.into_string(),
        })
    }

    async fn finalise_upload(&self, key: &str) -> BlobResult<StoredObject> {
        // Verify the object exists and get its metadata
        let info = self.head(key).await?;

        Ok(StoredObject {
            provider: "s3".to_string(),
            bucket: self.config.bucket().to_string(),
            key: key.to_string(),
            size: info.size,
            content_type: info.content_type,
            etag: info.etag,
        })
    }

    fn public_url(&self, key: &str) -> String {
        if let Some(base) = self.config.public_url_base_ref() {
            crate::blob::adapter::join_public_url(base, key)
        } else {
            self.default_public_url(key)
        }
    }

    async fn signed_download_url(&self, request: DownloadRequest) -> BlobResult<SignedUrl> {
        let expires_in = request.expires_in;
        let presigning_config = PresigningConfig::builder()
            .expires_in(expires_in)
            .build()
            .map_err(|e| BlobError::PresignError(e.to_string()))?;

        let mut get_request = self
            .presign_client
            .get_object()
            .bucket(self.config.bucket())
            .key(request.key.as_str());

        // Set content disposition if filename provided. The filename is
        // untrusted input; escape per RFC 6266 to prevent header injection.
        if let Some(filename) = &request.filename {
            get_request = get_request.response_content_disposition(
                crate::blob::types::content_disposition_attachment(filename),
            );
        }

        let presigned = get_request
            .presigned(presigning_config)
            .await
            .map_err(|e| BlobError::PresignError(e.to_string()))?;

        let expires_at = Utc::now()
            + chrono::Duration::from_std(expires_in)
                .unwrap_or_else(|_| chrono::Duration::minutes(5));

        Ok(SignedUrl {
            url: presigned.uri().to_string(),
            expires_at,
        })
    }

    async fn delete(&self, key: &str) -> BlobResult<()> {
        self.client
            .delete_object()
            .bucket(self.config.bucket())
            .key(key)
            .send()
            .await
            .map_err(|e| Self::map_s3_error(&e, key, "delete_object"))?;

        Ok(())
    }

    async fn head(&self, key: &str) -> BlobResult<ObjectInfo> {
        let response = self
            .client
            .head_object()
            .bucket(self.config.bucket())
            .key(key)
            .send()
            .await
            .map_err(|e| Self::map_s3_error(&e, key, "head_object"))?;

        let last_modified = response.last_modified().map(|t| {
            DateTime::<Utc>::from_timestamp(t.secs(), t.subsec_nanos()).unwrap_or_else(Utc::now)
        });

        let metadata = response
            .metadata()
            .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
            .unwrap_or_default();

        Ok(ObjectInfo {
            key: key.to_string(),
            size: u64::try_from(response.content_length().unwrap_or(0)).unwrap_or(0),
            content_type: response
                .content_type()
                .unwrap_or("application/octet-stream")
                .to_string(),
            etag: response.e_tag().map(|s| s.trim_matches('"').to_string()),
            last_modified,
            metadata,
        })
    }

    async fn get_bytes(&self, key: &str) -> BlobResult<Vec<u8>> {
        let response = self
            .client
            .get_object()
            .bucket(self.config.bucket())
            .key(key)
            .send()
            .await
            .map_err(|e| Self::map_s3_error(&e, key, "get_object"))?;

        let bytes = response
            .body
            .collect()
            .await
            .map_err(|e| {
                warn!(operation = "get_object.body", error = %e, "S3 response body read failed");
                BlobError::DownloadFailed("failed to read object body".to_string())
            })?
            .into_bytes()
            .to_vec();

        Ok(bytes)
    }

    async fn put_bytes(
        &self,
        key: &str,
        data: &[u8],
        content_type: &str,
    ) -> BlobResult<StoredObject> {
        self.ensure_bucket_exists().await?;

        let content_length = i64::try_from(data.len())
            .map_err(|_| BlobError::UploadFailed("object length exceeds i64::MAX".to_string()))?;
        let size = u64::try_from(data.len())
            .map_err(|_| BlobError::UploadFailed("object length exceeds u64::MAX".to_string()))?;

        let body = aws_sdk_s3::primitives::ByteStream::from(data.to_vec());

        let response = self
            .client
            .put_object()
            .bucket(self.config.bucket())
            .key(key)
            .content_type(content_type)
            .content_length(content_length)
            .body(body)
            .send()
            .await
            .map_err(|e| BlobError::UploadFailed(Self::redacted_error_message(&e, "put_object")))?;

        Ok(StoredObject {
            provider: "s3".to_string(),
            bucket: self.config.bucket().to_string(),
            key: key.to_string(),
            size,
            content_type: content_type.to_string(),
            etag: response.e_tag().map(|s| s.trim_matches('"').to_string()),
        })
    }

    async fn get_bytes_bounded(&self, key: &str, max_bytes: u64) -> BlobResult<Vec<u8>> {
        let mut response = self
            .client
            .get_object()
            .bucket(self.config.bucket())
            .key(key)
            .send()
            .await
            .map_err(|e| Self::redacted_transport_error(&e, key, "get_object"))?;

        // Retain at most `max_bytes + 1` bytes regardless of what the
        // provider's headers claim, so a hostile or misbehaving backend
        // cannot force an unbounded buffer by lying about content length.
        let cap = usize::try_from(max_bytes.saturating_add(1)).unwrap_or(usize::MAX);
        let mut buf: Vec<u8> = Vec::with_capacity(cap.min(8 * 1024 * 1024));

        while buf.len() < cap {
            let chunk = response.body.try_next().await.map_err(|e| {
                // The byte-stream error type carries no `raw_response`;
                // log the detail and return a fixed public message so a
                // hostile/misbehaving body-read failure can't smuggle
                // provider text through here either.
                warn!(operation = "get_object.body", error = %e, "S3 response body read failed");
                BlobError::DownloadFailed("failed to read object body".to_string())
            })?;
            let Some(chunk) = chunk else { break };
            let remaining = cap - buf.len();
            let take = remaining.min(chunk.len());
            buf.extend_from_slice(&chunk[..take]);
        }

        let observed = u64::try_from(buf.len()).unwrap_or(u64::MAX);
        if observed > max_bytes {
            return Err(BlobError::TooLarge(observed, max_bytes));
        }

        Ok(buf)
    }

    async fn put_bytes_create_only(
        &self,
        key: &str,
        data: &[u8],
        content_type: &str,
    ) -> BlobResult<StoredObject> {
        self.put_object_create_only(key, Body::copy(data)?, content_type, None)
            .await
    }

    /// One PUT, which S3 limits to 5 GB.
    async fn put_file_create_only(
        &self,
        key: &str,
        file: std::fs::File,
        content_type: &str,
    ) -> BlobResult<StoredObject> {
        let mut file = tokio::fs::File::from_std(file);
        let size = file.metadata().await?.len();
        file.rewind().await?;
        let bytes = ByteStream::read_from()
            .file(file)
            .length(Length::Exact(size))
            .build()
            .await
            .map_err(|error| BlobError::IoError(error.to_string()))?;
        self.put_object_create_only(key, Body { bytes, size }, content_type, None)
            .await
    }

    async fn get_to_file(&self, key: &str, to: std::fs::File) -> BlobResult<u64> {
        let request = self.client.get_object().bucket(self.config.bucket());
        let response = { request.key(key).send() }
            .await
            .map_err(|e| Self::redacted_transport_error(&e, key, "get_object"))?;
        let expected = response.content_length();
        let mut body = response.body;
        let mut to = tokio::fs::File::from_std(to);
        let mut size = 0;
        while let Some(chunk) = body.try_next().await.map_err(|e| {
            warn!(operation = "get_object.body", error = %e, "S3 response body read failed");
            BlobError::DownloadFailed("failed to read object body".to_string())
        })? {
            to.write_all(&chunk).await?;
            size += chunk.len() as u64;
        }
        to.flush().await?;
        if expected.is_some_and(|expected| u64::try_from(expected) != Ok(size)) {
            return Err(BlobError::DownloadFailed(
                "the object stopped before its end".to_string(),
            ));
        }
        Ok(size)
    }

    async fn put_bytes_create_only_owned(
        &self,
        key: &str,
        data: &[u8],
        content_type: &str,
        facts: &OwnedPublicationFacts,
    ) -> BlobResult<StoredObject> {
        self.put_object_create_only(key, Body::copy(data)?, content_type, Some(facts))
            .await
    }

    async fn list_keys(&self, prefix: &str) -> BlobResult<Vec<String>> {
        let mut keys = Vec::new();
        let mut token = None;
        loop {
            let page = self
                .client
                .list_objects_v2()
                .bucket(self.config.bucket())
                .prefix(prefix)
                .set_continuation_token(token)
                .send()
                .await
                .map_err(|e| Self::redacted_transport_error(&e, prefix, "list_objects_v2"))?;
            let found = page.contents().iter();
            keys.extend(found.filter_map(|object| object.key().map(str::to_owned)));
            if page.is_truncated() != Some(true) {
                keys.sort_unstable();
                return Ok(keys);
            }
            token = page.next_continuation_token().map(str::to_owned);
            if token.is_none() {
                return Err(BlobError::TransportError(
                    "the list stopped before its end".to_string(),
                ));
            }
        }
    }

    fn name(&self) -> &'static str {
        "s3"
    }

    fn bucket(&self) -> &str {
        self.config.bucket()
    }

    async fn health_check(&self) -> BlobResult<()> {
        // Try to list objects with max 1 to verify connectivity and permissions
        self.client
            .list_objects_v2()
            .bucket(self.config.bucket())
            .max_keys(1)
            .send()
            .await
            .map_err(|e| Self::map_s3_error(&e, "", "list_objects_v2"))?;

        Ok(())
    }
}

impl S3Adapter {
    /// One conditional PutObject. Owned facts, when present, ride on that
    /// same request as reserved user metadata; there is no HEAD-then-PUT
    /// and no follow-up metadata write.
    async fn put_object_create_only(
        &self,
        key: &str,
        body: Body,
        content_type: &str,
        owned: Option<&OwnedPublicationFacts>,
    ) -> BlobResult<StoredObject> {
        // Deliberately skip `ensure_bucket_exists`: this path sends exactly
        // one conditional PUT to the destination, never a HEAD or
        // create-bucket call first. Verified promotion only ever targets a
        // bucket that already received the staging upload.
        let Body { bytes, size } = body;
        let content_length = i64::try_from(size)
            .map_err(|_| BlobError::UploadFailed("object length exceeds i64::MAX".to_string()))?;

        let mut request = self
            .client
            .put_object()
            .bucket(self.config.bucket())
            .key(key)
            // One conditional PUT: create only if the destination is
            // absent. Never HEAD-then-PUT and never retry without this
            // condition on collision.
            .if_none_match("*")
            .content_type(content_type)
            .content_length(content_length)
            .body(bytes);

        if let Some(facts) = owned {
            for (meta_key, meta_value) in facts.metadata_pairs() {
                request = request.metadata(meta_key, meta_value);
            }
        }

        let result = request.send().await;

        match result {
            Ok(response) => Ok(StoredObject {
                provider: "s3".to_string(),
                bucket: self.config.bucket().to_string(),
                key: key.to_string(),
                size,
                content_type: content_type.to_string(),
                etag: response.e_tag().map(|s| s.trim_matches('"').to_string()),
            }),
            Err(err) => {
                // S3 reports a precondition-failed create as 412, and a
                // conflicting concurrent write as 409; treat both as the
                // same typed collision rather than a transport failure.
                let status = err.raw_response().map(|r| r.status().as_u16());
                if matches!(status, Some(409) | Some(412)) {
                    Err(BlobError::DestinationExists(key.to_string()))
                } else {
                    Err(Self::redacted_transport_error(&err, key, "put_object"))
                }
            }
        }
    }
}

/// What one PUT sends.
struct Body {
    bytes: ByteStream,
    size: u64,
}

impl Body {
    fn copy(data: &[u8]) -> BlobResult<Self> {
        let size = u64::try_from(data.len())
            .map_err(|_| BlobError::UploadFailed("object length exceeds u64::MAX".to_string()))?;
        Ok(Self {
            bytes: ByteStream::from(data.to_vec()),
            size,
        })
    }
}

impl std::fmt::Debug for S3Adapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("S3Adapter")
            .field("bucket", &self.config.bucket())
            .field("region", &self.config.region())
            .field("endpoint_url", &self.config.endpoint_url_ref())
            .finish()
    }
}

#[cfg(test)]
#[path = "../tests/adapters/s3_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests/adapters/s3_redaction_tests.rs"]
mod redaction_tests;

#[cfg(test)]
#[path = "../tests/adapters/s3_owned_tests.rs"]
mod owned_tests;
