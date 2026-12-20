#[cfg(test)]
mod tests {
    use std::time::Duration;

    use axum::{
        body::Body,
        extract::State,
        http::{Request, StatusCode},
        middleware,
        response::IntoResponse,
        routing::get,
        Router,
    };
    use serde_json::json;
    use tower::ServiceExt;
    use underlay_testing::TestDb;

    use crate::observability::{request_id_layer, trace_layer, REQUEST_ID_HEADER};
    use crate::{
        cors_layer, error_logging_middleware, list_error_logs, ApiError, CorsConfig,
        ErrorLogFilters, ErrorLoggingConfig,
    };

    async fn failing_handler(State(_): State<()>) -> impl IntoResponse {
        ApiError::internal("test.internal_failure", "Integration test failure")
            .with_context(json!({
                "operation": "integration.error_logging",
                "entity_id": "abc-123",
            }))
            .into_response()
    }

    #[tokio::test]
    #[ignore = "requires a Postgres test database"]
    // The log lock serialises this test's first `trace_layer` span-callsite hit
    // against scoped capture tests. `#[tokio::test]` runs on a current-thread
    // runtime, so the guard cannot block another task that needs it.
    #[allow(clippy::await_holding_lock)]
    async fn middleware_persists_response_request_id_and_handler_context() {
        let _log_lock = crate::log_capture::lock();
        let db = TestDb::new().await;
        db.run_migrations("./migrations")
            .await
            .expect("migrations should run");

        let config = ErrorLoggingConfig::new(db.pool().clone()).with_source("underlay-http-test");

        let app = Router::new()
            .route("/reset", get(failing_handler))
            .with_state(())
            .layer(middleware::from_fn_with_state(
                config,
                error_logging_middleware,
            ))
            .layer(trace_layer())
            .layer(request_id_layer())
            .layer(cors_layer(CorsConfig::default()));

        let response = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/reset?token=secret&email=a@b.c")
                    .header("user-agent", "underlay-http-integration-test")
                    .body(Body::empty())
                    .expect("request should build"),
            )
            .await
            .expect("request should succeed");

        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let response_id = response.headers()[REQUEST_ID_HEADER]
            .to_str()
            .expect("response should carry a request ID");

        let mut row = None;
        for _ in 0..20 {
            let entries = list_error_logs(
                db.pool(),
                ErrorLogFilters {
                    endpoint: Some("/reset".to_string()),
                    limit: 1,
                    ..Default::default()
                },
            )
            .await
            .expect("should list logs");

            if let Some(found) = entries.into_iter().next() {
                row = Some(found);
                break;
            }

            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        let row = row.expect("expected middleware to persist one error log row");
        assert_eq!(row.endpoint, "/reset");
        let output = serde_json::json!({
            "endpoint": &row.endpoint,
            "context": &row.context,
        })
        .to_string();
        assert!(
            output.contains("/reset"),
            "expected request path, got: {output}"
        );
        assert!(!output.contains("secret"), "query token leaked: {output}");
        assert!(!output.contains("a@b.c"), "query email leaked: {output}");
        assert_eq!(row.correlation_id, response_id);
        assert_eq!(row.status_code, 500);
        assert_eq!(row.error_code, "test.internal_failure");
        assert_eq!(row.message, "Integration test failure");

        let source = row.context.get("source").and_then(|v| v.as_str());
        assert_eq!(source, Some("underlay-http-test"));

        assert!(
            row.context.get("query").is_none(),
            "request query must not be persisted"
        );

        let user_agent = row.context.get("user_agent").and_then(|v| v.as_str());
        assert_eq!(user_agent, Some("underlay-http-integration-test"));

        let operation = row
            .context
            .get("handler_context")
            .and_then(|v| v.get("operation"))
            .and_then(|v| v.as_str());
        assert_eq!(operation, Some("integration.error_logging"));
    }
}
