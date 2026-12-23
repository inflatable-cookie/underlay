/// Default maximum source object size (25 MiB) read into memory when generating renditions.
pub const DEFAULT_MAX_SOURCE_BYTES: u64 = 25 * 1024 * 1024;

/// Configuration for rendition generation.
#[derive(Clone, Debug)]
pub struct RenditionConfig {
    /// Maximum dimension for thumbnail renditions.
    thumbnail_max_dimension: u32,
    /// Maximum dimension for preview renditions.
    preview_max_dimension: u32,
    /// JPEG quality for rendered images (1-100).
    jpeg_quality: u8,
    /// Whether to generate square (cropped) thumbnails.
    square_thumbnails: bool,
    /// Whether to generate thumbnails for images.
    generate_thumbnails: bool,
    /// Whether to generate previews for images.
    generate_previews: bool,
    /// Custom thumbnail rendition name (e.g., "thumb_128" for compatibility with an existing app).
    thumbnail_name: String,
    /// Custom preview rendition name.
    preview_name: String,
    /// Maximum source object size in bytes fetched from blob storage.
    max_source_bytes: u64,
}

impl Default for RenditionConfig {
    fn default() -> Self {
        Self {
            thumbnail_max_dimension: 400,
            preview_max_dimension: 1200,
            jpeg_quality: 85,
            square_thumbnails: false,
            generate_thumbnails: true,
            generate_previews: false,
            thumbnail_name: "thumb".to_string(),
            preview_name: "preview".to_string(),
            max_source_bytes: DEFAULT_MAX_SOURCE_BYTES,
        }
    }
}

impl RenditionConfig {
    /// Create a config with only thumbnails enabled.
    pub fn thumbnails_only() -> Self {
        Self {
            generate_thumbnails: true,
            generate_previews: false,
            ..Default::default()
        }
    }

    /// Create a config with both thumbnails and previews enabled.
    pub fn with_previews() -> Self {
        Self {
            generate_thumbnails: true,
            generate_previews: true,
            ..Default::default()
        }
    }

    /// Create a config matching an existing app's defaults with 128x128 square thumbnails.
    ///
    /// This matches that app's default configuration:
    /// - 128px square thumbnails
    /// - Quality 80
    /// - Rendition name "thumb_128"
    pub fn farmyard_compat() -> Self {
        Self {
            thumbnail_max_dimension: 128,
            jpeg_quality: 80,
            square_thumbnails: true,
            generate_thumbnails: true,
            generate_previews: false,
            thumbnail_name: "thumb_128".to_string(),
            ..Default::default()
        }
    }

    /// Set the thumbnail maximum dimension.
    pub fn thumbnail_size(mut self, max_dim: u32) -> Self {
        self.thumbnail_max_dimension = max_dim;
        self
    }

    /// Set the preview maximum dimension.
    pub fn preview_size(mut self, max_dim: u32) -> Self {
        self.preview_max_dimension = max_dim;
        self
    }

    /// Set the JPEG quality.
    pub fn quality(mut self, quality: u8) -> Self {
        self.jpeg_quality = quality.clamp(1, 100);
        self
    }

    /// Enable square (center-cropped) thumbnails.
    pub fn square(mut self) -> Self {
        self.square_thumbnails = true;
        self
    }

    /// Set custom thumbnail rendition name.
    pub fn thumbnail_name(mut self, name: impl Into<String>) -> Self {
        self.thumbnail_name = name.into();
        self
    }

    /// Set custom preview rendition name.
    pub fn preview_name(mut self, name: impl Into<String>) -> Self {
        self.preview_name = name.into();
        self
    }

    /// Return the maximum thumbnail rendition dimension.
    pub fn thumbnail_max_dimension(&self) -> u32 {
        self.thumbnail_max_dimension
    }

    /// Return the maximum preview rendition dimension.
    pub fn preview_max_dimension(&self) -> u32 {
        self.preview_max_dimension
    }

    /// Return the JPEG quality for generated renditions.
    pub fn jpeg_quality(&self) -> u8 {
        self.jpeg_quality
    }

    /// Return whether generated thumbnails should be square-cropped.
    pub fn square_thumbnails(&self) -> bool {
        self.square_thumbnails
    }

    /// Return whether thumbnail renditions should be generated.
    pub fn generate_thumbnails(&self) -> bool {
        self.generate_thumbnails
    }

    /// Return whether preview renditions should be generated.
    pub fn generate_previews(&self) -> bool {
        self.generate_previews
    }

    /// Return the thumbnail rendition name.
    pub fn thumbnail_name_ref(&self) -> &str {
        &self.thumbnail_name
    }

    /// Return the preview rendition name.
    pub fn preview_name_ref(&self) -> &str {
        &self.preview_name
    }

    /// Set the maximum source object size in bytes fetched for rendition generation.
    ///
    /// Rendition generation reads sources via `BlobAdapter::get_bytes_bounded`.
    /// Custom `BlobAdapter` implementations must override `get_bytes_bounded`
    /// because the default trait implementation fails closed with
    /// `BlobError::Unsupported`.
    pub fn with_max_source_bytes(mut self, max_bytes: u64) -> Self {
        self.max_source_bytes = max_bytes.max(1);
        self
    }

    /// Return the maximum source object size in bytes fetched for rendition generation.
    pub fn max_source_bytes(&self) -> u64 {
        self.max_source_bytes
    }
}
