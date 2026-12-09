use std::sync::Arc;

use crate::blob::{BlobAdapter, BlobAdapterObjectKeyExt, BlobObjectKey};

use super::keys::parse_rendition_result_key;
use super::result::RenditionResult;
use crate::media::error::{MediaError, MediaResult};
use crate::media::image::{generate_square_thumbnail, generate_thumbnail, ThumbnailConfig};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RenditionCropMode {
    Fit,
    Square,
}

pub(crate) async fn read_source_bytes<B: BlobAdapter>(
    blob_adapter: &B,
    source_key: &BlobObjectKey,
    max_source_bytes: u64,
) -> MediaResult<Vec<u8>> {
    blob_adapter
        .get_bytes_bounded(source_key.as_str(), max_source_bytes)
        .await
        .map_err(|e| MediaError::storage(format!("Failed to read source: {}", e)))
}

/// Parameters for reading a source object, generating a rendition, and storing it.
pub(crate) struct ReadGenerateRequest<'a> {
    pub(crate) source_key: &'a BlobObjectKey,
    pub(crate) target_key: &'a BlobObjectKey,
    pub(crate) max_dimension: u32,
    pub(crate) jpeg_quality: u8,
    pub(crate) max_source_bytes: u64,
    pub(crate) crop_mode: RenditionCropMode,
    pub(crate) store_label: &'a str,
}

pub(crate) async fn read_generate_and_store<B: BlobAdapter>(
    blob_adapter: &B,
    request: ReadGenerateRequest<'_>,
) -> MediaResult<RenditionResult> {
    let source_bytes = Arc::new(
        read_source_bytes(blob_adapter, request.source_key, request.max_source_bytes).await?,
    );

    generate_and_store(
        blob_adapter,
        source_bytes,
        request.target_key,
        request.max_dimension,
        request.jpeg_quality,
        request.crop_mode,
        request.store_label,
    )
    .await
}

pub(crate) async fn generate_and_store<B: BlobAdapter>(
    blob_adapter: &B,
    source_bytes: Arc<Vec<u8>>,
    target_key: &BlobObjectKey,
    max_dimension: u32,
    jpeg_quality: u8,
    crop_mode: RenditionCropMode,
    store_label: &str,
) -> MediaResult<RenditionResult> {
    let generated = tokio::task::spawn_blocking(move || match crop_mode {
        RenditionCropMode::Fit => {
            let config =
                ThumbnailConfig::new(max_dimension, max_dimension).with_quality(jpeg_quality);
            generate_thumbnail(&source_bytes, &config)
        }
        RenditionCropMode::Square => {
            generate_square_thumbnail(&source_bytes, max_dimension.max(1), jpeg_quality)
        }
    })
    .await
    .map_err(|e| MediaError::image_processing(format!("Thumbnail task failed: {e}")))?
    .map_err(|e| MediaError::image_processing(e.to_string()))?;

    let stored = blob_adapter
        .put_object_bytes(target_key, &generated.data, generated.mime_type)
        .await
        .map_err(|e| MediaError::storage(format!("Failed to store {store_label}: {e}")))?;

    Ok(RenditionResult {
        object_key: parse_rendition_result_key(&stored.key)?,
        mime_type: generated.mime_type.to_string(),
        byte_size: stored.size as i64,
        width: generated.width as i32,
        height: generated.height as i32,
    })
}
