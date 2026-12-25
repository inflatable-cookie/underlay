#[cfg(test)]
mod tests {
    use http::header::HeaderName;

    use underlay_core::Environment;

    use crate::cors::{try_cors_layer_for_env, CorsConfig, DEFAULT_CORS_MAX_AGE_SECS};

    // ========================================================================
    // Default Configuration
    // ========================================================================

    #[test]
    fn default_config_allows_no_cross_origin() {
        let config = CorsConfig::default();
        assert!(!config.allow_any_origin());
        assert!(!config.mirror_origin());
        assert!(config.allowed_origins().is_empty());
    }

    #[test]
    fn wildcard_is_an_explicit_opt_in() {
        let config = CorsConfig::default().with_any_origin();
        assert!(config.allow_any_origin());
    }

    #[test]
    fn default_config_has_no_credentials() {
        let config = CorsConfig::default();
        assert!(!config.allow_credentials());
    }

    #[test]
    fn default_config_has_standard_headers() {
        let config = CorsConfig::default();
        let header_names: Vec<&str> = config
            .allowed_headers()
            .iter()
            .map(|h| h.as_str())
            .collect();

        assert!(header_names.contains(&"authorization"));
        assert!(header_names.contains(&"content-type"));
        assert!(header_names.contains(&"x-request-id"));
    }

    #[test]
    fn default_config_exposes_cache_and_diagnostic_headers() {
        let config = CorsConfig::default();
        let header_names: Vec<&str> = config
            .exposed_headers()
            .iter()
            .map(|header| header.as_str())
            .collect();

        assert!(header_names.contains(&"etag"));
        assert!(header_names.contains(&"retry-after"));
        assert!(header_names.contains(&"x-request-id"));
        assert!(header_names.contains(&"x-error-code"));
    }

    #[test]
    fn default_config_has_one_hour_max_age() {
        let config = CorsConfig::default();
        assert_eq!(config.max_age_secs(), DEFAULT_CORS_MAX_AGE_SECS);
        assert_eq!(config.max_age_secs(), 3600);
    }

    #[test]
    fn new_returns_default_config() {
        let config = CorsConfig::new();
        let default = CorsConfig::default();

        assert_eq!(config.allow_any_origin(), default.allow_any_origin());
        assert_eq!(config.mirror_origin(), default.mirror_origin());
        assert_eq!(config.allow_credentials(), default.allow_credentials());
        assert_eq!(config.max_age_secs(), default.max_age_secs());
    }

    // ========================================================================
    // Origin Configuration
    // ========================================================================

    #[test]
    fn with_any_origin_sets_flags_correctly() {
        let config = CorsConfig::new()
            .with_mirror_origin() // Set mirror first
            .with_any_origin(); // Then override with any

        assert!(config.allow_any_origin());
        assert!(!config.mirror_origin());
    }

    #[test]
    fn with_mirror_origin_sets_flags_correctly() {
        let config = CorsConfig::new()
            .with_any_origin() // Set any first
            .with_mirror_origin(); // Then override with mirror

        assert!(!config.allow_any_origin());
        assert!(config.mirror_origin());
    }

    #[test]
    fn with_origins_sets_explicit_origins() {
        let config =
            CorsConfig::new().with_origins(["https://example.com", "https://app.example.com"]);

        assert!(!config.allow_any_origin());
        assert!(!config.mirror_origin());
        assert_eq!(config.allowed_origins().len(), 2);
    }

    #[test]
    fn with_origins_clears_any_and_mirror() {
        let config = CorsConfig::new()
            .with_mirror_origin()
            .with_origins(["https://example.com"]);

        assert!(!config.allow_any_origin());
        assert!(!config.mirror_origin());
    }

    #[test]
    fn with_origins_filters_invalid_values() {
        // Invalid header values should be filtered out
        let config = CorsConfig::new().with_origins([
            "https://valid.com",
            "invalid\nheader", // Newlines are invalid in header values
            "https://also-valid.com",
        ]);

        // Should only have the valid origins
        assert_eq!(config.allowed_origins().len(), 2);
    }

    #[test]
    fn try_with_origins_rejects_invalid_values() {
        let error = CorsConfig::new()
            .try_with_origins(["https://valid.com", "invalid\nheader"])
            .expect_err("invalid origin should fail");

        assert!(error.to_string().contains("invalid CORS origin"));
    }

    #[test]
    fn with_origin_values_accepts_parsed_origins() {
        let origins = vec![
            http::header::HeaderValue::from_static("https://a.com"),
            http::header::HeaderValue::from_static("https://b.com"),
        ];

        let config = CorsConfig::new().with_origin_values(origins);

        assert!(!config.allow_any_origin());
        assert_eq!(config.allowed_origins().len(), 2);
    }

    #[test]
    fn with_origins_accepts_various_iterators() {
        // Vec
        let config1 = CorsConfig::new().with_origins(vec!["https://a.com", "https://b.com"]);
        assert_eq!(config1.allowed_origins().len(), 2);

        // Array
        let config2 = CorsConfig::new().with_origins(["https://c.com"]);
        assert_eq!(config2.allowed_origins().len(), 1);

        // Slice via iter
        let origins = ["https://d.com", "https://e.com"];
        let config3 = CorsConfig::new().with_origins(origins);
        assert_eq!(config3.allowed_origins().len(), 2);
    }

    // ========================================================================
    // Header Configuration
    // ========================================================================

    #[test]
    fn with_header_adds_to_existing() {
        let config = CorsConfig::new().with_header(HeaderName::from_static("x-custom-header"));

        let header_names: Vec<&str> = config
            .allowed_headers()
            .iter()
            .map(|h| h.as_str())
            .collect();

        // Should have defaults plus custom
        assert!(header_names.contains(&"authorization"));
        assert!(header_names.contains(&"content-type"));
        assert!(header_names.contains(&"x-custom-header"));
    }

    #[test]
    fn with_headers_replaces_defaults() {
        let config = CorsConfig::new().with_headers(vec![HeaderName::from_static("x-only-this")]);

        assert_eq!(config.allowed_headers().len(), 1);
        assert_eq!(config.allowed_headers()[0].as_str(), "x-only-this");
    }

    #[test]
    fn with_header_can_be_chained() {
        let config = CorsConfig::new()
            .with_header(HeaderName::from_static("x-first"))
            .with_header(HeaderName::from_static("x-second"));

        let header_names: Vec<&str> = config
            .allowed_headers()
            .iter()
            .map(|h| h.as_str())
            .collect();

        assert!(header_names.contains(&"x-first"));
        assert!(header_names.contains(&"x-second"));
    }

    #[test]
    fn exposed_headers_can_be_extended_or_replaced() {
        let extended =
            CorsConfig::new().with_exposed_header(HeaderName::from_static("x-custom-response"));
        assert!(extended
            .exposed_headers()
            .iter()
            .any(|header| header == "x-custom-response"));

        let replaced = CorsConfig::new()
            .with_exposed_headers(vec![HeaderName::from_static("x-only-response")]);
        assert_eq!(replaced.exposed_headers().len(), 1);
        assert_eq!(replaced.exposed_headers()[0], "x-only-response");
    }

    // ========================================================================
    // Credentials Configuration
    // ========================================================================

    #[test]
    fn with_credentials_true_enables_credentials() {
        let config = CorsConfig::new().with_credentials(true);
        assert!(config.allow_credentials());
    }

    #[test]
    fn with_credentials_false_disables_credentials() {
        let config = CorsConfig::new()
            .with_credentials(true)
            .with_credentials(false);

        assert!(!config.allow_credentials());
    }

    // ========================================================================
    // Max Age Configuration
    // ========================================================================

    #[test]
    fn with_max_age_sets_custom_value() {
        let config = CorsConfig::new().with_max_age(7200);
        assert_eq!(config.max_age_secs(), 7200);
    }

    #[test]
    fn with_max_age_can_be_zero() {
        let config = CorsConfig::new().with_max_age(0);
        assert_eq!(config.max_age_secs(), 0);
    }

    // ========================================================================
    // Builder Chaining
    // ========================================================================

    #[test]
    fn full_production_config() {
        let config = CorsConfig::new()
            .with_origins(["https://app.example.com", "https://admin.example.com"])
            .with_credentials(true)
            .with_max_age(86400) // 24 hours
            .with_header(HeaderName::from_static("x-csrf-token"));

        assert!(!config.allow_any_origin());
        assert!(!config.mirror_origin());
        assert!(config.allow_credentials());
        assert_eq!(config.max_age_secs(), 86400);
        assert_eq!(config.allowed_origins().len(), 2);

        let header_names: Vec<&str> = config
            .allowed_headers()
            .iter()
            .map(|h| h.as_str())
            .collect();
        assert!(header_names.contains(&"x-csrf-token"));
    }

    #[test]
    fn local_dev_config_with_mirror() {
        let config = CorsConfig::new()
            .with_mirror_origin()
            .with_credentials(true);

        assert!(!config.allow_any_origin());
        assert!(config.mirror_origin());
        assert!(config.allow_credentials());
    }

    // ========================================================================
    // Environment Gating
    // ========================================================================

    #[test]
    fn mirror_with_credentials_builds_in_local_and_test() {
        for env in [Environment::Local, Environment::Effigy, Environment::Test] {
            let config = CorsConfig::new()
                .with_mirror_origin()
                .with_credentials(true);
            assert!(try_cors_layer_for_env(config, env).is_ok());
        }
    }

    #[test]
    fn mirror_with_credentials_rejected_outside_local_and_test() {
        for env in [Environment::Dev, Environment::Staging, Environment::Prod] {
            let config = CorsConfig::new()
                .with_mirror_origin()
                .with_credentials(true);
            let error = try_cors_layer_for_env(config, env)
                .expect_err("mirror + credentials must be rejected outside Local/Test");
            assert!(error.to_string().contains("only"));
        }
    }

    #[test]
    fn mirror_without_credentials_builds_in_any_environment() {
        let config = CorsConfig::new().with_mirror_origin();
        assert!(try_cors_layer_for_env(config, Environment::Prod).is_ok());
    }

    #[tokio::test]
    async fn mirror_without_credentials_echoes_request_origin() {
        use axum::{body::Body, routing::get, Router};
        use http::{header, Request};
        use tower::ServiceExt;

        let layer = try_cors_layer_for_env(
            CorsConfig::new()
                .with_mirror_origin()
                .with_credentials(false),
            Environment::Prod,
        )
        .expect("mirror without credentials should build");

        let app = Router::new()
            .route("/ping", get(|| async { "ok" }))
            .layer(layer);

        let request = Request::builder()
            .uri("/ping")
            .header(header::ORIGIN, "https://client.example.com")
            .body(Body::empty())
            .expect("request should build");

        let response = app.oneshot(request).await.expect("request should succeed");
        assert_eq!(
            response
                .headers()
                .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                .and_then(|v| v.to_str().ok()),
            Some("https://client.example.com"),
            "mirror_origin without credentials must echo the requesting origin"
        );
        assert!(
            response
                .headers()
                .get(header::ACCESS_CONTROL_ALLOW_CREDENTIALS)
                .is_none(),
            "credentials header must not be emitted when allow_credentials is false"
        );
    }

    #[test]
    #[should_panic(expected = "explicit environment gate")]
    fn cors_layer_panics_on_mirror_with_credentials() {
        let config = CorsConfig::new()
            .with_mirror_origin()
            .with_credentials(true);
        let _ = crate::cors::cors_layer(config);
    }

    // ========================================================================
    // Canonical admin CORS config
    // ========================================================================

    #[test]
    fn admin_cors_config_mirrors_origin_in_local_dev() {
        for env in [Environment::Local, Environment::Effigy, Environment::Test] {
            let config = crate::cors::admin_cors_config(env, vec![]);
            assert!(config.mirror_origin());
            assert!(config.allow_credentials());
        }
    }

    #[test]
    fn admin_cors_config_adds_preflight_trigger_headers() {
        let config = crate::cors::admin_cors_config(Environment::Effigy, vec![]);
        let header_names: Vec<&str> = config
            .allowed_headers()
            .iter()
            .map(|h| h.as_str())
            .collect();

        assert!(header_names.contains(&"x-api-version"));
        assert!(header_names.contains(&"x-csrf-token"));
        assert!(header_names.contains(&"x-auth-token-mode"));
        assert!(header_names.contains(&"if-match"));
        assert!(header_names.contains(&"if-none-match"));
    }

    #[tokio::test]
    async fn admin_cors_layer_appends_request_headers_to_the_canonical_policy() {
        use axum::{body::Body, routing::post, Router};
        use http::{header, Method, Request};
        use tower::ServiceExt;

        let origin = "https://admin.example.test";
        let preflight = |origin| {
            Request::builder()
                .method(Method::OPTIONS)
                .uri("/write")
                .header(header::ORIGIN, origin)
                .header(header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
                .header(
                    header::ACCESS_CONTROL_REQUEST_HEADERS,
                    "content-type,x-csrf-token,idempotency-key",
                )
                .body(Body::empty())
                .expect("preflight request should build")
        };
        let app = Router::new().route("/write", post(|| async { "ok" }));
        let canonical = app
            .clone()
            .layer(crate::admin_cors_layer(
                Environment::Prod,
                vec![origin.into()],
            ))
            .oneshot(preflight(origin))
            .await
            .expect("canonical preflight should succeed");
        let app = app.layer(crate::admin_cors_layer_with_headers(
            Environment::Prod,
            vec![origin.into()],
            [HeaderName::from_static("idempotency-key")],
        ));
        let extended = app
            .clone()
            .oneshot(preflight(origin))
            .await
            .expect("extended preflight should succeed");

        let headers = extended.headers();
        assert_eq!(headers[header::ACCESS_CONTROL_ALLOW_ORIGIN], origin);
        assert_eq!(headers[header::ACCESS_CONTROL_ALLOW_CREDENTIALS], "true");
        assert_eq!(
            headers[header::ACCESS_CONTROL_ALLOW_METHODS],
            canonical.headers()[header::ACCESS_CONTROL_ALLOW_METHODS]
        );
        let canonical_headers = canonical.headers()[header::ACCESS_CONTROL_ALLOW_HEADERS]
            .to_str()
            .expect("canonical allowed headers should be valid");
        assert_eq!(
            headers[header::ACCESS_CONTROL_ALLOW_HEADERS],
            format!("{canonical_headers},idempotency-key")
        );

        let denied = app
            .oneshot(preflight("https://other.example.test"))
            .await
            .expect("disallowed origin preflight should produce a response");
        assert!(denied
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .is_none());
    }

    #[test]
    fn admin_cors_config_uses_explicit_origins_when_present() {
        let config = crate::cors::admin_cors_config(
            Environment::Effigy,
            vec!["https://admin.example.test".to_string()],
        );
        assert!(!config.mirror_origin());
        assert_eq!(config.allowed_origins().len(), 1);
    }

    #[test]
    fn admin_cors_config_without_origins_does_not_mirror_outside_local_dev() {
        let config = crate::cors::admin_cors_config(Environment::Prod, vec![]);
        assert!(!config.mirror_origin());
        assert!(config.allowed_origins().is_empty());
    }

    #[test]
    #[should_panic(expected = "invalid CORS origin")]
    fn admin_cors_config_panics_on_invalid_origin() {
        let _ = crate::cors::admin_cors_config(
            Environment::Prod,
            vec!["not a valid origin value\n".to_string()],
        );
    }

    #[test]
    fn admin_cors_empty_origins_warning_only_fires_outside_local_dev() {
        use crate::cors::admin_cors_empty_origins_warning as warning;

        assert!(warning(&Environment::Prod, &[]).is_some());
        assert!(warning(&Environment::Staging, &[]).is_some());
        assert!(warning(&Environment::Local, &[]).is_none());
        assert!(warning(&Environment::Effigy, &[]).is_none());
        assert!(warning(&Environment::Test, &[]).is_none());
        assert!(warning(
            &Environment::Prod,
            &["https://admin.example.test".to_string()]
        )
        .is_none());
    }

    #[test]
    fn cors_origins_from_env_parses_comma_list() {
        const VAR: &str = "UNDERLAY_TEST_CORS_ORIGINS_PARSE";

        std::env::remove_var(VAR);
        assert!(crate::cors::cors_origins_from_env(VAR).is_empty());

        std::env::set_var(VAR, " https://a.example.test ,, https://b.example.test, ");
        assert_eq!(
            crate::cors::cors_origins_from_env(VAR),
            vec![
                "https://a.example.test".to_string(),
                "https://b.example.test".to_string()
            ]
        );

        std::env::remove_var(VAR);
    }

    #[test]
    fn internal_service_config() {
        let config = CorsConfig::new().with_any_origin().with_credentials(false);

        assert!(config.allow_any_origin());
        assert!(!config.allow_credentials());
    }
}
