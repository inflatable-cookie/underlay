//! [`AwsConfig`] from `[services.s3]` (feature `config`).

use underlay_config::S3Section;

use crate::{AwsConfig, AwsStaticCredentials};

impl AwsConfig {
    /// Region, endpoint and static credentials for the default bucket. Without
    /// a full credential pair the SDK's ambient chain applies.
    pub fn from_section(section: &S3Section) -> Self {
        let mut config = Self::new(&section.region);
        if let Some(url) = &section.endpoint_url {
            config = config.with_endpoint(url);
        }
        if let (Some(id), Some(key)) = (&section.access_key_id, &section.secret_access_key) {
            config.static_credentials = Some(AwsStaticCredentials {
                access_key_id: id.expose().to_owned(),
                secret_access_key: key.expose().to_owned(),
                session_token: section
                    .session_token
                    .as_ref()
                    .map(|token| token.expose().to_owned()),
            });
        }
        config
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
