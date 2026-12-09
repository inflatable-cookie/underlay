/// Configuration that can supply AWS settings without linking the SDK.
pub trait AwsConfigSource {
    /// The signing region.
    fn aws_region(&self) -> &str;

    /// The custom service endpoint, if configured.
    fn aws_endpoint_url(&self) -> Option<&str>;

    /// The access key ID, secret access key and optional session token.
    fn aws_static_credentials(&self) -> Option<(&str, &str, Option<&str>)>;
}
