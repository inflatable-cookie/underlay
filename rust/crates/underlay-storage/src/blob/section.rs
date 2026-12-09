//! [`S3Config`] from `[services.s3]` (feature `config`).

use underlay_config::{S3Section, SectionError};

use crate::blob::S3Config;

impl S3Config {
    /// Fails when no bucket is set; check `allow_noop` first if the app may run
    /// without storage.
    ///
    /// Credentials are not part of [`S3Config`]. To honour the section's static
    /// credentials, load an SDK config with `AwsConfig::from_section`
    /// (`underlay-core`, feature `aws`) and pass it to
    /// `S3Adapter::from_aws_config`; `S3Adapter::new` uses the ambient chain.
    pub fn from_section(section: &S3Section) -> Result<Self, SectionError> {
        let bucket = section
            .bucket
            .as_deref()
            .ok_or(SectionError::new("services.s3.bucket", "required"))?;
        let mut config = Self::new(bucket, &section.region)
            .path_style(section.path_style)
            .public_read(section.public_read);
        if let Some(url) = &section.endpoint_url {
            config = config.endpoint_url(url);
        }
        if let Some(url) = &section.public_base_url {
            config = config.public_url_base(url);
        }
        if let Some(url) = &section.presign_url_base {
            config = config.presign_url_base(url);
        }
        Ok(config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use underlay_core::aws::AwsConfig;

    #[test]
    fn maps_every_field() {
        let mut section = S3Section::default();
        section.bucket = Some("media".to_owned());
        section.region = "eu-west-2".to_owned();
        section.endpoint_url = Some("http://silo:9000".to_owned());
        section.public_base_url = Some("https://s3.acme.test/media".to_owned());
        section.presign_url_base = Some("https://s3.acme.test".to_owned());
        section.path_style = true;
        section.public_read = true;

        let config = S3Config::from_section(&section).expect("config");
        assert_eq!(config.bucket(), "media");
        assert_eq!(config.region(), "eu-west-2");
        assert_eq!(config.endpoint_url_ref(), Some("http://silo:9000"));
        assert_eq!(
            config.public_url_base_ref(),
            Some("https://s3.acme.test/media")
        );
        assert_eq!(config.presign_url_base_ref(), Some("https://s3.acme.test"));
        assert!(config.path_style_enabled());
        assert!(config.public_read_enabled());
    }

    #[test]
    fn a_missing_bucket_is_an_error() {
        let error = S3Config::from_section(&S3Section::default()).expect_err("no bucket");
        assert_eq!(error.key(), "services.s3.bucket");
    }

    #[test]
    fn maps_region_endpoint_and_credentials() {
        let mut section = S3Section::default();
        section.region = "eu-west-2".to_owned();
        section.endpoint_url = Some("http://silo:9000".to_owned());
        section.access_key_id = Some("id".into());
        section.secret_access_key = Some("key".into());
        section.session_token = Some("token".into());

        let config = AwsConfig::from_section(&section);
        assert_eq!(config.region(), "eu-west-2");
        assert_eq!(config.endpoint_url(), Some("http://silo:9000"));
        let credentials = config.static_credentials().expect("credentials");
        assert_eq!(credentials.access_key_id, "id");
        assert_eq!(credentials.secret_access_key, "key");
        assert_eq!(credentials.session_token.as_deref(), Some("token"));
    }

    #[test]
    fn no_credentials_leaves_the_ambient_chain() {
        let mut section = S3Section::default();
        section.session_token = Some("token".into());

        let config = AwsConfig::from_section(&section);
        assert!(config.static_credentials().is_none());
        assert!(config.endpoint_url().is_none());
    }
}
