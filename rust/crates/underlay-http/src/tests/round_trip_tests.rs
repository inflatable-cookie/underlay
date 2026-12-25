use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{Arc, Mutex},
};

use axum::{
    extract::{Path, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use underlay_core::{Environment, Uuid};

use crate::{
    admin_cors_layer, created, etag_header_value, if_match_matches, if_none_match_matches, list_ok,
    no_content,
    observability::{RequestIdLayer, REQUEST_ID_HEADER},
    ok,
    query::ListQueryParams,
    strong_etag_for_version, ApiError, PageList, CACHE_CONTROL_ADMIN_REVALIDATE,
};

const APP_ORIGIN: &str = "https://app.example.test";
const REQUIRED_EXPOSED_HEADERS: [&str; 4] = ["etag", "retry-after", "x-request-id", "x-error-code"];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Project {
    id: String,
    title: String,
    status: String,
    version: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Task {
    id: String,
    project_id: String,
    title: String,
    completed: bool,
}

#[derive(Debug, Deserialize)]
struct CreateProjectRequest {
    title: String,
    status: String,
}

#[derive(Debug, Deserialize)]
struct UpdateProjectRequest {
    title: Option<String>,
    status: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CreateTaskRequest {
    title: String,
    #[serde(default)]
    completed: bool,
}

#[derive(Clone)]
struct AppState {
    projects: Arc<Mutex<Vec<Project>>>,
    tasks: Arc<Mutex<Vec<Task>>>,
}

fn project_etag(project: &Project) -> String {
    strong_etag_for_version("project", &project.id, project.version)
}

fn attach_cache_headers(mut res: Response, etag: &str) -> Response {
    if let Some(value) = etag_header_value(etag) {
        res.headers_mut().insert(header::ETAG, value);
    }
    res.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(CACHE_CONTROL_ADMIN_REVALIDATE),
    );
    res
}

async fn list_public_projects(State(state): State<AppState>) -> Response {
    let projects = state.projects.lock().unwrap().clone();
    list_ok(projects)
}

async fn browse_projects(
    State(state): State<AppState>,
    Query(query): Query<ListQueryParams>,
) -> Response {
    if query.pagination.page == 99 {
        let mut res = ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limit.exceeded",
            "Too many requests",
        )
        .into_response();
        res.headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("12"));
        return res;
    }

    assert_eq!(query.variant.as_deref(), Some("open"));
    assert_eq!(query.search_term(), Some("alpha"));
    assert_eq!(query.query.get_filter("status"), Some("active"));
    assert_eq!(query.sort_fields().len(), 1);
    assert_eq!(query.sort_fields()[0].field, "title");
    assert_eq!(query.pagination.page, 2);
    assert_eq!(query.pagination.limit, 1);

    let items = state.projects.lock().unwrap().clone();
    let page: PageList<Project> = query.params().wrap_page_list(vec![items[0].clone()], 3);
    (StatusCode::OK, Json(page)).into_response()
}

async fn create_project(
    State(state): State<AppState>,
    Json(body): Json<CreateProjectRequest>,
) -> Response {
    let project = Project {
        id: "proj-new".to_string(),
        title: body.title,
        status: body.status,
        version: 1,
    };
    let etag = project_etag(&project);
    state.projects.lock().unwrap().push(project.clone());
    attach_cache_headers(created(project), &etag)
}

async fn get_project(
    State(state): State<AppState>,
    Path(project_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let Some(project) = state
        .projects
        .lock()
        .unwrap()
        .iter()
        .find(|p| p.id == project_id)
        .cloned()
    else {
        return ApiError::not_found("project.not_found", "Project not found").into_response();
    };
    let etag = project_etag(&project);
    if if_none_match_matches(&headers, &etag) {
        return attach_cache_headers(StatusCode::NOT_MODIFIED.into_response(), &etag);
    }
    attach_cache_headers(ok(project), &etag)
}

async fn update_project(
    State(state): State<AppState>,
    Path(project_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<UpdateProjectRequest>,
) -> Response {
    let mut projects = state.projects.lock().unwrap();
    let Some(project) = projects.iter_mut().find(|p| p.id == project_id) else {
        return ApiError::not_found("project.not_found", "Project not found").into_response();
    };
    let current_etag = project_etag(project);
    if !if_match_matches(&headers, &current_etag) {
        return ApiError::new(
            StatusCode::PRECONDITION_FAILED,
            "conflict.precondition_failed",
            "ETag mismatch",
        )
        .into_response();
    }
    if let Some(title) = body.title {
        project.title = title;
    }
    if let Some(status) = body.status {
        project.status = status;
    }
    project.version += 1;
    let updated = project.clone();
    let next_etag = project_etag(&updated);
    attach_cache_headers(ok(updated), &next_etag)
}

async fn delete_project(State(state): State<AppState>, Path(project_id): Path<String>) -> Response {
    let mut projects = state.projects.lock().unwrap();
    projects.retain(|p| p.id != project_id);
    no_content()
}

async fn list_tasks(State(state): State<AppState>, Path(project_id): Path<String>) -> Response {
    let tasks: Vec<Task> = state
        .tasks
        .lock()
        .unwrap()
        .iter()
        .filter(|t| t.project_id == project_id)
        .cloned()
        .collect();
    list_ok(tasks)
}

async fn create_task(
    State(state): State<AppState>,
    Path(project_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<CreateTaskRequest>,
) -> Response {
    if headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        == Some("Bearer expired")
    {
        return ApiError::new(
            StatusCode::UNAUTHORIZED,
            "auth.token_expired",
            "Token expired",
        )
        .into_response();
    }
    if headers.get("x-csrf-token").and_then(|v| v.to_str().ok()) != Some("csrf-fresh") {
        return ApiError::new(
            StatusCode::FORBIDDEN,
            "auth.csrf.invalid",
            "Invalid CSRF token",
        )
        .into_response();
    }
    let task = Task {
        id: "task-new".to_string(),
        project_id,
        title: body.title,
        completed: body.completed,
    };
    state.tasks.lock().unwrap().push(task.clone());
    created(task)
}

fn test_router() -> Router {
    let state = AppState {
        projects: Arc::new(Mutex::new(vec![Project {
            id: "proj-1".to_string(),
            title: "Alpha".to_string(),
            status: "active".to_string(),
            version: 1,
        }])),
        tasks: Arc::new(Mutex::new(vec![Task {
            id: "task-1".to_string(),
            project_id: "proj-1".to_string(),
            title: "Wire API".to_string(),
            completed: false,
        }])),
    };

    Router::new()
        .route("/public/projects", get(list_public_projects))
        .route("/projects", get(browse_projects).post(create_project))
        .route(
            "/projects/{project_id}",
            get(get_project)
                .patch(update_project)
                .delete(delete_project),
        )
        .route(
            "/projects/{project_id}/tasks",
            get(list_tasks).post(create_task),
        )
        .with_state(state)
        .layer(RequestIdLayer::default())
        .layer(admin_cors_layer(
            Environment::Prod,
            vec![APP_ORIGIN.to_string()],
        ))
}

struct HttpReply {
    status: u16,
    headers: HashMap<String, String>,
    body: String,
}

async fn send_http(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> HttpReply {
    let mut stream = TcpStream::connect(addr).await.expect("connect test server");
    let mut raw = format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n");
    for (name, value) in headers {
        raw.push_str(&format!("{name}: {value}\r\n"));
    }
    if !body.is_empty() {
        raw.push_str("Content-Type: application/json\r\n");
        raw.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    raw.push_str("\r\n");
    raw.push_str(body);

    stream
        .write_all(raw.as_bytes())
        .await
        .expect("write request");
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.expect("read response");
    let response = String::from_utf8(buf).expect("utf-8 HTTP response");
    let (head, body) = response
        .split_once("\r\n\r\n")
        .expect("HTTP head/body split");
    let mut lines = head.split("\r\n");
    let status_line = lines.next().expect("status line");
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .expect("status code")
        .parse()
        .expect("numeric status");
    let mut parsed_headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            parsed_headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    HttpReply {
        status,
        headers: parsed_headers,
        body: body.to_string(),
    }
}

fn assert_exposed_headers(reply: &HttpReply) {
    assert_eq!(
        reply
            .headers
            .get("access-control-allow-origin")
            .map(String::as_str),
        Some(APP_ORIGIN)
    );
    let exposed: Vec<&str> = reply
        .headers
        .get("access-control-expose-headers")
        .expect("access-control-expose-headers must be present")
        .split(',')
        .map(str::trim)
        .collect();
    for required in REQUIRED_EXPOSED_HEADERS {
        assert!(
            exposed.contains(&required),
            "expected `{required}` in access-control-expose-headers, got: {exposed:?}"
        );
    }
}

#[tokio::test]
async fn projects_tasks_router_round_trip_verifies_cors_headers_and_envelopes() {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral port");
    let addr = listener.local_addr().expect("local addr");
    let server = tokio::spawn(async move {
        axum::serve(listener, test_router())
            .await
            .expect("serve test router");
    });

    // 1. Preflight exposes allowed headers and origin/credentials policy.
    let preflight = send_http(
        addr,
        "OPTIONS",
        "/projects/proj-1",
        &[
            ("Origin", APP_ORIGIN),
            ("Access-Control-Request-Method", "PATCH"),
            (
                "Access-Control-Request-Headers",
                "authorization,content-type,x-csrf-token,if-match,if-none-match",
            ),
        ],
        "",
    )
    .await;
    assert_eq!(preflight.status, 200);
    assert_eq!(
        preflight
            .headers
            .get("access-control-allow-credentials")
            .map(String::as_str),
        Some("true")
    );
    assert_eq!(
        preflight
            .headers
            .get("access-control-allow-origin")
            .map(String::as_str),
        Some(APP_ORIGIN)
    );

    // 2. Public ListResponse round-trip + CORS exposed headers.
    let pub_res = send_http(
        addr,
        "GET",
        "/public/projects",
        &[("Origin", APP_ORIGIN)],
        "",
    )
    .await;
    assert_eq!(pub_res.status, 200);
    assert_exposed_headers(&pub_res);
    let pub_json: serde_json::Value = serde_json::from_str(&pub_res.body).unwrap();
    assert_eq!(pub_json["data"][0]["id"], "proj-1");

    // 3. PageList + ListQueryParams preserves snake_case has_more.
    let req_id = Uuid::new_v7().to_string();
    let page_res = send_http(
        addr,
        "GET",
        "/projects?filter%5Bstatus%5D=active&limit=1&page=2&search=alpha&sort=title%3Aasc&variant=open",
        &[("Origin", APP_ORIGIN), (REQUEST_ID_HEADER, &req_id)],
        "",
    )
    .await;
    assert_eq!(page_res.status, 200);
    assert_exposed_headers(&page_res);
    assert_eq!(
        page_res.headers.get(REQUEST_ID_HEADER).map(String::as_str),
        Some(req_id.as_str())
    );
    let page_json: serde_json::Value = serde_json::from_str(&page_res.body).unwrap();
    assert_eq!(page_json["total"], 3);
    assert_eq!(page_json["has_more"], true);
    assert!(page_json.get("hasMore").is_none());
    assert_eq!(page_json["data"][0]["id"], "proj-1");

    // 4. SingleResponse + strong ETag + 304 If-None-Match.
    let get_res = send_http(
        addr,
        "GET",
        "/projects/proj-1",
        &[("Origin", APP_ORIGIN)],
        "",
    )
    .await;
    assert_eq!(get_res.status, 200);
    assert_exposed_headers(&get_res);
    let etag_v1 = get_res.headers.get("etag").expect("etag header").clone();
    assert!(!etag_v1.starts_with("W/"));
    let get_json: serde_json::Value = serde_json::from_str(&get_res.body).unwrap();
    assert_eq!(get_json["data"]["version"], 1);

    let not_mod = send_http(
        addr,
        "GET",
        "/projects/proj-1",
        &[("Origin", APP_ORIGIN), ("If-None-Match", &etag_v1)],
        "",
    )
    .await;
    assert_eq!(not_mod.status, 304);
    assert_exposed_headers(&not_mod);
    assert_eq!(not_mod.headers.get("etag"), Some(&etag_v1));
    assert!(not_mod.body.is_empty());

    // 5. If-Match 412 conflict surfaces x-error-code and ErrorEnvelope.
    let conflict = send_http(
        addr,
        "PATCH",
        "/projects/proj-1",
        &[("Origin", APP_ORIGIN), ("If-Match", "\"stale\"")],
        r#"{"title":"Stale"}"#,
    )
    .await;
    assert_eq!(conflict.status, 412);
    assert_exposed_headers(&conflict);
    assert_eq!(
        conflict.headers.get("x-error-code").map(String::as_str),
        Some("conflict.precondition_failed")
    );
    let conflict_json: serde_json::Value = serde_json::from_str(&conflict.body).unwrap();
    assert_eq!(
        conflict_json["error"]["code"],
        "conflict.precondition_failed"
    );

    // 6. Matching If-Match updates resource and bumps strong ETag.
    let patched = send_http(
        addr,
        "PATCH",
        "/projects/proj-1",
        &[("Origin", APP_ORIGIN), ("If-Match", &etag_v1)],
        r#"{"title":"Alpha v2"}"#,
    )
    .await;
    assert_eq!(patched.status, 200);
    assert_exposed_headers(&patched);
    let etag_v2 = patched.headers.get("etag").expect("updated etag").clone();
    assert_ne!(etag_v2, etag_v1);
    let patched_json: serde_json::Value = serde_json::from_str(&patched.body).unwrap();
    assert_eq!(patched_json["data"]["version"], 2);
    assert_eq!(patched_json["data"]["title"], "Alpha v2");

    // 7. POST /projects returns 201 SingleResponse.
    let created_res = send_http(
        addr,
        "POST",
        "/projects",
        &[("Origin", APP_ORIGIN)],
        r#"{"title":"Beta","status":"active"}"#,
    )
    .await;
    assert_eq!(created_res.status, 201);
    assert_exposed_headers(&created_res);
    let created_json: serde_json::Value = serde_json::from_str(&created_res.body).unwrap();
    assert_eq!(created_json["data"]["id"], "proj-new");

    // 8. Tasks ListResponse + 403 CSRF + 401 expired + 201 success.
    let tasks_res = send_http(
        addr,
        "GET",
        "/projects/proj-1/tasks",
        &[("Origin", APP_ORIGIN)],
        "",
    )
    .await;
    assert_eq!(tasks_res.status, 200);
    let tasks_json: serde_json::Value = serde_json::from_str(&tasks_res.body).unwrap();
    assert_eq!(tasks_json["data"][0]["id"], "task-1");

    let csrf_err = send_http(
        addr,
        "POST",
        "/projects/proj-1/tasks",
        &[("Origin", APP_ORIGIN), ("X-Csrf-Token", "csrf-stale")],
        r#"{"title":"Ship"}"#,
    )
    .await;
    assert_eq!(csrf_err.status, 403);
    assert_exposed_headers(&csrf_err);
    assert_eq!(
        csrf_err.headers.get("x-error-code").map(String::as_str),
        Some("auth.csrf.invalid")
    );
    let csrf_json: serde_json::Value = serde_json::from_str(&csrf_err.body).unwrap();
    assert_eq!(csrf_json["error"]["code"], "auth.csrf.invalid");

    let auth_err = send_http(
        addr,
        "POST",
        "/projects/proj-1/tasks",
        &[
            ("Origin", APP_ORIGIN),
            ("Authorization", "Bearer expired"),
            ("X-Csrf-Token", "csrf-fresh"),
        ],
        r#"{"title":"Ship"}"#,
    )
    .await;
    assert_eq!(auth_err.status, 401);
    assert_exposed_headers(&auth_err);
    assert_eq!(
        auth_err.headers.get("x-error-code").map(String::as_str),
        Some("auth.token_expired")
    );

    let task_ok = send_http(
        addr,
        "POST",
        "/projects/proj-1/tasks",
        &[("Origin", APP_ORIGIN), ("X-Csrf-Token", "csrf-fresh")],
        r#"{"title":"Ship"}"#,
    )
    .await;
    assert_eq!(task_ok.status, 201);
    let task_ok_json: serde_json::Value = serde_json::from_str(&task_ok.body).unwrap();
    assert_eq!(task_ok_json["data"]["id"], "task-new");

    // 9. 429 rate limit exposes Retry-After and x-error-code.
    let rate_res = send_http(
        addr,
        "GET",
        "/projects?page=99",
        &[("Origin", APP_ORIGIN)],
        "",
    )
    .await;
    assert_eq!(rate_res.status, 429);
    assert_exposed_headers(&rate_res);
    assert_eq!(
        rate_res.headers.get("retry-after").map(String::as_str),
        Some("12")
    );
    assert_eq!(
        rate_res.headers.get("x-error-code").map(String::as_str),
        Some("rate_limit.exceeded")
    );

    // 10. 204 DELETE returns empty body.
    let deleted = send_http(
        addr,
        "DELETE",
        "/projects/proj-1",
        &[("Origin", APP_ORIGIN)],
        "",
    )
    .await;
    assert_eq!(deleted.status, 204);
    assert_exposed_headers(&deleted);
    assert!(deleted.body.is_empty());

    server.abort();
}
