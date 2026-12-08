pub fn bad_rust() {
    let _ = std::env::var("UNDECLARED_RUST");
}
