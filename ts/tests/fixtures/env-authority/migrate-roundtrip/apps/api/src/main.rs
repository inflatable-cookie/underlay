pub fn boot() {
    let _ = std::env::var("ACME_API_SECRET");
    let _ = std::env::var("ACME_FEATURE_FLAG");
}
