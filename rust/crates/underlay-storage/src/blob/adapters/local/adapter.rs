use std::collections::HashMap;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
#[cfg(not(unix))]
use chrono::DateTime;
use chrono::Utc;
use tokio::fs;
use tokio::io::AsyncWriteExt;

#[cfg(unix)]
use super::bounded::copy_to_file;
use super::bounded::{create_only, read_bounded};
use super::config::LocalConfig;
use super::mime::guess_content_type;
#[cfg(test)]
use super::path::path_within_base;
use super::path::{cleanup_empty_parents, joined_path_within_base, validate_local_object_key};
use crate::blob::adapter::BlobAdapter;
use crate::blob::error::{BlobError, BlobResult};
use crate::blob::owned::OwnedPublicationFacts;
use crate::blob::types::{
    DownloadRequest, ObjectInfo, SignedUrl, StoredObject, UploadPlan, UploadRequest,
};

/// Local filesystem blob storage adapter.
///
/// **WARNING**: This adapter is for development only. It stores files on the local
/// filesystem and serves them via a configurable URL. The serving endpoint must be
/// removed or disabled in production builds.
///
/// # File Storage
///
/// Files are stored at `{base_path}/{key}`. The directory structure is created
/// automatically based on the key path.
///
/// # Upload Flow
///
/// Unlike S3, which uses pre-signed URLs, the local adapter returns a URL that
/// the client can POST to directly. The actual file writing is handled by this
/// adapter's `write_file` method, which should be called from a development-only
/// HTTP endpoint.
pub struct LocalAdapter {
    config: LocalConfig,
    /// Canonicalized base path for secure path comparisons.
    canonical_base: PathBuf,
    /// Owned descriptor pinned to the base directory at construction.
    ///
    /// Bounded/exclusive-create operations descend from a duplicate of
    /// this descriptor rather than re-opening the base directory by its
    /// pathname on every call, so renaming the base directory after
    /// construction and replacing its old pathname with a symlink cannot
    /// redirect a later operation outside it.
    #[cfg(unix)]
    base_dir: std::fs::File,
}

impl LocalAdapter {
    /// Create a new local adapter with the given configuration.
    ///
    /// This will create the base directory if it doesn't exist.
    pub async fn new(config: LocalConfig) -> BlobResult<Self> {
        fs::create_dir_all(config.base_path()).await.map_err(|e| {
            BlobError::ConfigError(format!("Failed to create base directory: {}", e))
        })?;

        let canonical_base = config.base_path().canonicalize().map_err(|e| {
            BlobError::ConfigError(format!("Failed to canonicalize base path: {}", e))
        })?;

        #[cfg(unix)]
        let base_dir = super::bounded::open_pinned_base_dir(&canonical_base)?;

        Ok(Self {
            config,
            canonical_base,
            #[cfg(unix)]
            base_dir,
        })
    }

    /// Get the full filesystem path for a key.
    pub fn path_for_key(&self, key: &str) -> BlobResult<PathBuf> {
        validate_local_object_key(key)?;
        joined_path_within_base(self.config.base_path(), &self.canonical_base, key)
    }

    /// Write a file to the local filesystem.
    ///
    /// This is called from a development-only HTTP endpoint after receiving
    /// the upload request. It should NOT be exposed in production.
    pub async fn write_file(
        &self,
        key: &str,
        data: &[u8],
        content_type: &str,
    ) -> BlobResult<StoredObject> {
        let path = self.path_for_key(key)?;

        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .await
                .map_err(|e| BlobError::IoError(format!("Failed to create directories: {}", e)))?;
        }

        let mut file = fs::File::create(&path)
            .await
            .map_err(|e| BlobError::IoError(format!("Failed to create file: {}", e)))?;

        file.write_all(data)
            .await
            .map_err(|e| BlobError::IoError(format!("Failed to write file: {}", e)))?;

        file.flush()
            .await
            .map_err(|e| BlobError::IoError(format!("Failed to flush file: {}", e)))?;

        Ok(StoredObject {
            provider: "local".to_string(),
            bucket: self.config.bucket_name().to_string(),
            key: key.to_string(),
            size: data.len() as u64,
            content_type: content_type.to_string(),
            etag: None,
        })
    }

    /// Read a file from the local filesystem.
    ///
    /// This is used by a development-only HTTP endpoint to serve files.
    /// It should NOT be exposed in production.
    pub async fn read_file(&self, key: &str) -> BlobResult<Vec<u8>> {
        let path = self.path_for_key(key)?;

        fs::read(&path).await.map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                BlobError::NotFound(key.to_string())
            } else {
                BlobError::IoError(e.to_string())
            }
        })
    }

    async fn cleanup_empty_parents(&self, deleted_path: &Path) {
        cleanup_empty_parents(deleted_path, &self.canonical_base).await
    }

    async fn create_only_destination(
        &self,
        key: &str,
        data: impl std::io::Read + Send + 'static,
        content_type: &str,
        owned: Option<OwnedPublicationFacts>,
    ) -> BlobResult<StoredObject> {
        validate_local_object_key(key)?;
        #[cfg(unix)]
        let size = create_only(&self.base_dir, key, data, owned).await?;
        #[cfg(not(unix))]
        let size = create_only(key, data, owned).await?;

        Ok(StoredObject {
            provider: "local".to_string(),
            bucket: self.config.bucket_name().to_string(),
            key: key.to_string(),
            size,
            content_type: content_type.to_string(),
            etag: None,
        })
    }
}

#[cfg(test)]
impl LocalAdapter {
    pub(super) fn is_path_within_base(&self, path: &Path) -> Option<PathBuf> {
        path_within_base(path, &self.canonical_base)
    }
}

#[async_trait]
impl BlobAdapter for LocalAdapter {
    async fn initiate_upload(&self, request: UploadRequest) -> BlobResult<UploadPlan> {
        let upload_base = self
            .config
            .upload_url_base_ref()
            .unwrap_or(self.config.serve_url_base());

        let upload_url = crate::blob::adapter::join_public_url(upload_base, request.key.as_str());

        let expires_at = Utc::now()
            + chrono::Duration::from_std(request.expires_in)
                .unwrap_or_else(|_| chrono::Duration::hours(1));

        Ok(UploadPlan {
            upload_url,
            method: "PUT".to_string(),
            required_headers: HashMap::new(),
            max_bytes: request.content_length,
            allowed_content_types: vec![request.content_type],
            expires_at,
            object_key: request.key.into_string(),
        })
    }

    async fn finalise_upload(&self, key: &str) -> BlobResult<StoredObject> {
        let info = self.head(key).await?;

        Ok(StoredObject {
            provider: "local".to_string(),
            bucket: self.config.bucket_name().to_string(),
            key: key.to_string(),
            size: info.size,
            content_type: info.content_type,
            etag: info.etag,
        })
    }

    fn public_url(&self, key: &str) -> String {
        crate::blob::adapter::join_public_url(self.config.serve_url_base(), key)
    }

    async fn signed_download_url(&self, request: DownloadRequest) -> BlobResult<SignedUrl> {
        let url = self.public_url(request.key.as_str());

        let expires_at = Utc::now()
            + chrono::Duration::from_std(request.expires_in)
                .unwrap_or_else(|_| chrono::Duration::minutes(5));

        Ok(SignedUrl { url, expires_at })
    }

    async fn delete(&self, key: &str) -> BlobResult<()> {
        let path = self.path_for_key(key)?;

        match fs::remove_file(&path).await {
            Ok(()) => {
                self.cleanup_empty_parents(&path).await;
                Ok(())
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(BlobError::IoError(e.to_string())),
        }
    }

    async fn head(&self, key: &str) -> BlobResult<ObjectInfo> {
        #[cfg(unix)]
        {
            validate_local_object_key(key)?;
            let stat = super::bounded::head_pinned(&self.base_dir, key).await?;
            Ok(ObjectInfo {
                key: key.to_string(),
                size: stat.size,
                content_type: guess_content_type(key),
                etag: None,
                last_modified: stat.last_modified,
                metadata: stat.metadata,
            })
        }
        #[cfg(not(unix))]
        {
            let path = self.path_for_key(key)?;

            let metadata = fs::metadata(&path).await.map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    BlobError::NotFound(key.to_string())
                } else {
                    BlobError::IoError(e.to_string())
                }
            })?;

            let last_modified = metadata.modified().ok().map(DateTime::<Utc>::from);
            let content_type = guess_content_type(key);

            Ok(ObjectInfo {
                key: key.to_string(),
                size: metadata.len(),
                content_type,
                etag: None,
                last_modified,
                metadata: HashMap::new(),
            })
        }
    }

    async fn get_bytes(&self, key: &str) -> BlobResult<Vec<u8>> {
        let path = self.path_for_key(key)?;

        fs::read(&path).await.map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                BlobError::NotFound(key.to_string())
            } else {
                BlobError::DownloadFailed(format!("Failed to read file: {}", e))
            }
        })
    }

    async fn put_bytes(
        &self,
        key: &str,
        data: &[u8],
        content_type: &str,
    ) -> BlobResult<StoredObject> {
        self.write_file(key, data, content_type).await
    }

    async fn get_bytes_bounded(&self, key: &str, max_bytes: u64) -> BlobResult<Vec<u8>> {
        validate_local_object_key(key)?;
        #[cfg(unix)]
        {
            read_bounded(&self.base_dir, key, max_bytes).await
        }
        #[cfg(not(unix))]
        {
            read_bounded(key, max_bytes).await
        }
    }

    async fn put_bytes_create_only(
        &self,
        key: &str,
        data: &[u8],
        content_type: &str,
    ) -> BlobResult<StoredObject> {
        let data = std::io::Cursor::new(data.to_vec());
        self.create_only_destination(key, data, content_type, None)
            .await
    }

    async fn put_file_create_only(
        &self,
        key: &str,
        mut file: std::fs::File,
        content_type: &str,
    ) -> BlobResult<StoredObject> {
        std::io::Seek::rewind(&mut file)?;
        self.create_only_destination(key, file, content_type, None)
            .await
    }

    #[cfg(unix)]
    async fn get_to_file(&self, key: &str, to: std::fs::File) -> BlobResult<u64> {
        validate_local_object_key(key)?;
        copy_to_file(&self.base_dir, key, to).await
    }

    async fn put_bytes_create_only_owned(
        &self,
        key: &str,
        data: &[u8],
        content_type: &str,
        facts: &OwnedPublicationFacts,
    ) -> BlobResult<StoredObject> {
        let data = std::io::Cursor::new(data.to_vec());
        self.create_only_destination(key, data, content_type, Some(facts.clone()))
            .await
    }

    async fn list_keys(&self, prefix: &str) -> BlobResult<Vec<String>> {
        let folder = prefix.rsplit_once('/').map(|(folder, _)| folder);
        let start = match folder {
            Some(folder) => self.path_for_key(folder)?,
            None => self.canonical_base.clone(),
        };
        let mut keys = Vec::new();
        let mut folders = vec![(folder.map(str::to_owned), start)];
        while let Some((under, path)) = folders.pop() {
            let mut entries = match fs::read_dir(&path).await {
                Ok(entries) => entries,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            while let Some(entry) = entries.next_entry().await? {
                let name = entry.file_name().to_string_lossy().into_owned();
                let key = match &under {
                    Some(under) => format!("{under}/{name}"),
                    None => name.clone(),
                };
                // A symlink is neither, so nothing outside the base is listed.
                let kind = entry.file_type().await?;
                if kind.is_dir() {
                    folders.push((Some(key), entry.path()));
                } else if kind.is_file() {
                    // A leftover of a crashed write too: its name is a valid key, so to
                    // skip it could hide a real file.
                    keys.push(key);
                }
            }
        }
        keys.retain(|key| key.starts_with(prefix));
        keys.sort_unstable();
        Ok(keys)
    }

    fn name(&self) -> &'static str {
        "local"
    }

    fn bucket(&self) -> &str {
        self.config.bucket_name()
    }

    async fn health_check(&self) -> BlobResult<()> {
        fs::metadata(self.config.base_path())
            .await
            .map_err(|e| BlobError::ConfigError(format!("Base path not accessible: {}", e)))?;

        Ok(())
    }
}

impl std::fmt::Debug for LocalAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalAdapter")
            .field("base_path", &self.config.base_path())
            .field("serve_url_base", &self.config.serve_url_base())
            .finish()
    }
}
