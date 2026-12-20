use std::str::FromStr;
use std::sync::Arc;

use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::extract::{FromRef, FromRequestParts, Path, Query, State};
use axum::http::request::Parts;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use crate::domain::{
    AddItemRequest, ApiErrorBody, EventLogEntry, ItemService, ItemStatusFilter, PollCycleReport,
    PublicConfigResponse, ServiceError, WatchedItemSummary, validate_repo_slug,
};

const DEFAULT_EVENTS_LIMIT: usize = 50;
const MIN_EVENTS_LIMIT: usize = 1;
const MAX_EVENTS_LIMIT: usize = 500;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthResponse {
    pub status: String,
}

#[derive(Debug, Default, Deserialize)]
struct ListItemsQuery {
    status: Option<String>,
    repo: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct ListEventsQuery {
    limit: Option<usize>,
}

#[derive(Debug)]
struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn bad_request(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: message.into(),
        }
    }

    fn not_found(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            message: message.into(),
        }
    }
}

impl From<ServiceError> for ApiError {
    fn from(err: ServiceError) -> Self {
        let status = match &err {
            ServiceError::InvalidInput(_) => StatusCode::BAD_REQUEST,
            ServiceError::NotFound(_) => StatusCode::NOT_FOUND,
            ServiceError::Upstream(_) => StatusCode::BAD_GATEWAY,
            ServiceError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        Self {
            status,
            message: err.to_string(),
        }
    }
}

impl From<JsonRejection> for ApiError {
    fn from(rejection: JsonRejection) -> Self {
        let status = match rejection {
            JsonRejection::JsonDataError(_) | JsonRejection::JsonSyntaxError(_) => {
                StatusCode::BAD_REQUEST
            }
            _ => rejection.status(),
        };
        Self {
            status,
            message: rejection.body_text(),
        }
    }
}

impl From<PathRejection> for ApiError {
    fn from(rejection: PathRejection) -> Self {
        Self::bad_request(rejection.body_text())
    }
}

impl From<QueryRejection> for ApiError {
    fn from(rejection: QueryRejection) -> Self {
        Self::bad_request(rejection.body_text())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(ApiErrorBody {
                error: self.message,
            }),
        )
            .into_response()
    }
}

#[derive(Clone)]
struct ApiState {
    service: Arc<dyn ItemService>,
    api_key: Option<Arc<str>>,
}

impl FromRef<ApiState> for Arc<dyn ItemService> {
    fn from_ref(state: &ApiState) -> Self {
        Arc::clone(&state.service)
    }
}

fn constant_time_eq(expected: &[u8], provided: &[u8]) -> bool {
    let mut diff = expected.len() ^ provided.len();
    let max_len = expected.len().max(provided.len());
    for idx in 0..max_len {
        let a = std::hint::black_box(expected.get(idx).copied().unwrap_or(0));
        let b = std::hint::black_box(provided.get(idx).copied().unwrap_or(0));
        diff |= usize::from(a ^ b);
    }
    std::hint::black_box(diff) == 0
}

struct AuthRejection;

impl IntoResponse for AuthRejection {
    fn into_response(self) -> Response {
        (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
            Json(ApiErrorBody {
                error: "missing or invalid API key".to_string(),
            }),
        )
            .into_response()
    }
}

struct RequireApiKey;

impl FromRequestParts<ApiState> for RequireApiKey {
    type Rejection = AuthRejection;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &ApiState,
    ) -> Result<Self, Self::Rejection> {
        let Some(expected) = state.api_key.as_deref() else {
            return Ok(Self);
        };

        let mut auth_headers = parts.headers.get_all(header::AUTHORIZATION).iter();
        let Some(raw_header) = auth_headers.next() else {
            return Err(AuthRejection);
        };
        if auth_headers.next().is_some() {
            return Err(AuthRejection);
        }

        let raw = raw_header.to_str().map_err(|_| AuthRejection)?.trim();
        let provided_token = match raw.get(..7) {
            Some(prefix) if prefix.eq_ignore_ascii_case("bearer ") => raw[7..].trim(),
            _ => return Err(AuthRejection),
        };

        if !constant_time_eq(expected.as_bytes(), provided_token.as_bytes()) {
            return Err(AuthRejection);
        }

        Ok(Self)
    }
}

pub fn build_router(service: Arc<dyn ItemService>) -> Router {
    build_router_with_api_key(service, None)
}

pub fn build_router_with_api_key(service: Arc<dyn ItemService>, api_key: Option<String>) -> Router {
    let normalized_api_key = api_key
        .map(|k| k.trim().to_string())
        .filter(|k| !k.is_empty())
        .map(Arc::<str>::from);
    let state = ApiState {
        service,
        api_key: normalized_api_key,
    };

    Router::new()
        .route("/api/v1/health", get(health))
        .route("/api/v1/config", get(get_config))
        .route("/api/v1/items", post(add_item).get(list_items))
        .route("/api/v1/items/{number}", delete(remove_default_item))
        .route(
            "/api/v1/items/{owner}/{repo}/{number}",
            delete(remove_repo_item),
        )
        .route("/api/v1/events", get(list_events))
        .route("/api/v1/poll", post(trigger_poll))
        .with_state(state)
        .merge(crate::web::build_web_router())
}

pub async fn seed_configured_items(service: &dyn ItemService, watch_inputs: &[String]) -> usize {
    let mut seeded = 0usize;

    for raw in watch_inputs {
        let input = raw.trim();
        if input.is_empty() {
            continue;
        }

        match service.register_item(input).await {
            Ok(outcome) => {
                seeded += 1;
                tracing::info!(
                    input = %input,
                    repo = %outcome.summary.item.repo,
                    number = outcome.summary.item.number,
                    kind = %outcome.summary.item.kind,
                    created = outcome.created,
                    tracking_status = %outcome.summary.item.tracking_status,
                    "seeded configured watch item"
                );
            }
            Err(err) => {
                tracing::warn!(
                    input = %input,
                    error = %err,
                    "failed to seed configured watch item; continuing startup"
                );
            }
        }
    }

    seeded
}

async fn health() -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok".to_string(),
    })
}

async fn get_config(State(service): State<Arc<dyn ItemService>>) -> Json<PublicConfigResponse> {
    Json(service.public_config())
}

async fn add_item(
    _auth: RequireApiKey,
    State(service): State<Arc<dyn ItemService>>,
    payload: Result<Json<AddItemRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<WatchedItemSummary>), ApiError> {
    let Json(req) = payload?;
    let outcome = service.register_item(&req.input).await?;
    let status = if outcome.created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((status, Json(outcome.summary)))
}

async fn list_items(
    State(service): State<Arc<dyn ItemService>>,
    query: Result<Query<ListItemsQuery>, QueryRejection>,
) -> Result<Json<Vec<WatchedItemSummary>>, ApiError> {
    let Query(query) = query?;
    let filter = match query.status {
        None => ItemStatusFilter::Active,
        Some(raw) => ItemStatusFilter::from_str(&raw).map_err(|_| {
            ApiError::bad_request(format!(
                "invalid status filter '{raw}': expected 'active', 'completed', or 'all'"
            ))
        })?,
    };
    let repo = match query.repo {
        None => None,
        Some(raw) if raw.trim().is_empty() => None,
        Some(raw) => {
            Some(validate_repo_slug(&raw).map_err(|err| ApiError::bad_request(err.to_string()))?)
        }
    };
    let items = service.list_items(filter, repo.as_deref()).await?;
    Ok(Json(items))
}

async fn remove_default_item(
    _auth: RequireApiKey,
    State(service): State<Arc<dyn ItemService>>,
    number: Result<Path<u64>, PathRejection>,
) -> Result<StatusCode, ApiError> {
    let Path(number) = number?;
    let removed = service.remove_item(None, number).await?;
    if removed {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found(format!(
            "item #{number} is not watched"
        )))
    }
}

async fn remove_repo_item(
    _auth: RequireApiKey,
    State(service): State<Arc<dyn ItemService>>,
    path: Result<Path<(String, String, u64)>, PathRejection>,
) -> Result<StatusCode, ApiError> {
    let Path((owner, repo_name, number)) = path?;
    let slug = validate_repo_slug(&format!("{owner}/{repo_name}"))
        .map_err(|err| ApiError::bad_request(err.to_string()))?;
    let removed = service.remove_item(Some(&slug), number).await?;
    if removed {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found(format!(
            "item {slug}#{number} is not watched"
        )))
    }
}

async fn list_events(
    State(service): State<Arc<dyn ItemService>>,
    query: Result<Query<ListEventsQuery>, QueryRejection>,
) -> Result<Json<Vec<EventLogEntry>>, ApiError> {
    let Query(query) = query?;
    let limit = query
        .limit
        .unwrap_or(DEFAULT_EVENTS_LIMIT)
        .clamp(MIN_EVENTS_LIMIT, MAX_EVENTS_LIMIT);
    let events = service.list_events(limit).await?;
    Ok(Json(events))
}

async fn trigger_poll(
    _auth: RequireApiKey,
    State(service): State<Arc<dyn ItemService>>,
) -> Result<Json<PollCycleReport>, ApiError> {
    let report = service.trigger_poll().await?;
    Ok(Json(report))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, HashMap};
    use std::sync::Mutex;

    use async_trait::async_trait;
    use axum::body::{Body, Bytes};
    use axum::http::{Method, Request, header};
    use chrono::{TimeZone, Utc};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    use crate::domain::{
        DEFAULT_REPO, DeliveryStatus, ItemKind, ItemState, Milestone, MilestoneEvent,
        PublicRepoRule, RegisterOutcome, TrackingStatus, WatchedItem, is_nixpkgs_repo,
        parse_item_input_with_repo,
    };

    #[derive(Debug, Clone)]
    enum SimulatedError {
        NotFound,
        Upstream,
        Internal,
    }

    #[derive(Debug)]
    struct MockState {
        default_repo: String,
        public_config: PublicConfigResponse,
        items: Vec<WatchedItemSummary>,
        events: Vec<EventLogEntry>,
        simulated_errors: HashMap<u64, SimulatedError>,
        last_events_limit: Option<usize>,
        last_list_repo: Option<Option<String>>,
        poll_report: PollCycleReport,
        simulated_poll_error: Option<SimulatedError>,
        poll_calls: usize,
    }

    impl Default for MockState {
        fn default() -> Self {
            let mut repos = BTreeMap::new();
            repos.insert(
                "nix-community/home-manager".to_string(),
                PublicRepoRule {
                    branches: vec!["release-25.05".to_string()],
                    base_branches: vec!["master".to_string()],
                    events: vec!["pr_merged".to_string(), "pr_branch".to_string()],
                },
            );
            Self {
                default_repo: DEFAULT_REPO.to_string(),
                public_config: PublicConfigResponse {
                    default_repo: DEFAULT_REPO.to_string(),
                    default_rule: PublicRepoRule {
                        branches: vec![
                            "nixpkgs-unstable".to_string(),
                            "nixos-unstable".to_string(),
                        ],
                        base_branches: vec![
                            "master".to_string(),
                            "staging".to_string(),
                            "staging-next".to_string(),
                        ],
                        events: vec![
                            "pr_merged".to_string(),
                            "pr_branch".to_string(),
                            "pr_closed".to_string(),
                            "issue_closed".to_string(),
                        ],
                    },
                    repos,
                    auth_required: false,
                    notify_on_add: true,
                },
                items: Vec::new(),
                events: Vec::new(),
                simulated_errors: HashMap::new(),
                last_events_limit: None,
                last_list_repo: None,
                poll_report: PollCycleReport::default(),
                simulated_poll_error: None,
                poll_calls: 0,
            }
        }
    }

    #[derive(Debug, Default)]
    struct MockItemService {
        state: Mutex<MockState>,
    }

    impl MockItemService {
        fn new() -> Self {
            Self::default()
        }

        fn set_simulated_error(&self, number: u64, err: SimulatedError) {
            self.state
                .lock()
                .unwrap()
                .simulated_errors
                .insert(number, err);
        }

        fn insert_item(&self, summary: WatchedItemSummary) {
            self.state.lock().unwrap().items.push(summary);
        }

        fn set_events(&self, events: Vec<EventLogEntry>) {
            self.state.lock().unwrap().events = events;
        }

        fn last_events_limit(&self) -> Option<usize> {
            self.state.lock().unwrap().last_events_limit
        }

        fn last_list_repo(&self) -> Option<Option<String>> {
            self.state.lock().unwrap().last_list_repo.clone()
        }

        fn set_poll_report(&self, report: PollCycleReport) {
            self.state.lock().unwrap().poll_report = report;
        }

        fn set_simulated_poll_error(&self, err: Option<SimulatedError>) {
            self.state.lock().unwrap().simulated_poll_error = err;
        }

        fn poll_calls(&self) -> usize {
            self.state.lock().unwrap().poll_calls
        }

        fn set_auth_required(&self, auth_required: bool) {
            self.state.lock().unwrap().public_config.auth_required = auth_required;
        }
    }

    fn fixed_timestamp() -> chrono::DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 5, 1, 12, 0, 0).unwrap()
    }

    fn make_repo_summary(
        repo: &str,
        number: u64,
        kind: ItemKind,
        tracking_status: TrackingStatus,
    ) -> WatchedItemSummary {
        let now = fixed_timestamp();
        let html_url = match kind {
            ItemKind::Pr => format!("https://github.com/{repo}/pull/{number}"),
            ItemKind::Issue => format!("https://github.com/{repo}/issues/{number}"),
        };
        let state = match tracking_status {
            TrackingStatus::Active => ItemState::Open,
            TrackingStatus::Completed => ItemState::Closed,
        };
        let tracks_branches = kind == ItemKind::Pr && is_nixpkgs_repo(repo);
        let target_branches = if tracks_branches {
            vec!["nixpkgs-unstable".to_string(), "nixos-unstable".to_string()]
        } else {
            Vec::new()
        };
        let milestones = if tracking_status == TrackingStatus::Completed {
            vec![MilestoneEvent {
                id: 1,
                repo: repo.to_string(),
                item_number: number,
                milestone: Milestone::IssueClosed,
                is_baseline: true,
                reached_at: now,
                delivery_status: DeliveryStatus::SkippedBaseline,
                delivery_attempts: 0,
                next_attempt_at: None,
                last_error: None,
                delivered_at: None,
            }]
        } else {
            Vec::new()
        };

        WatchedItemSummary {
            item: WatchedItem {
                repo: repo.to_string(),
                number,
                kind,
                title: format!("{repo} item #{number}"),
                html_url,
                state,
                base_ref: (kind == ItemKind::Pr).then(|| "master".to_string()),
                merge_commit_sha: None,
                tracks_branches,
                tracking_status,
                etag: Some(format!("\"etag-{number}\"")),
                added_at: now,
                updated_at: now,
            },
            target_branches,
            milestones,
        }
    }

    fn make_summary(
        number: u64,
        kind: ItemKind,
        tracking_status: TrackingStatus,
    ) -> WatchedItemSummary {
        make_repo_summary(DEFAULT_REPO, number, kind, tracking_status)
    }

    fn make_event(id: i64, repo: &str, item_number: u64, milestone: Milestone) -> EventLogEntry {
        let now = fixed_timestamp();
        EventLogEntry {
            id,
            repo: repo.to_string(),
            item_number,
            item_kind: ItemKind::Pr,
            item_title: format!("{repo} item #{item_number}"),
            html_url: format!("https://github.com/{repo}/pull/{item_number}"),
            milestone,
            is_baseline: false,
            reached_at: now,
            delivery_status: DeliveryStatus::Delivered,
            delivered_at: Some(now),
            last_error: None,
        }
    }

    #[async_trait]
    impl ItemService for MockItemService {
        async fn register_item(&self, input: &str) -> Result<RegisterOutcome, ServiceError> {
            let mut guard = self.state.lock().unwrap();
            let parsed = parse_item_input_with_repo(input, &guard.default_repo)
                .map_err(|e| ServiceError::InvalidInput(e.to_string()))?;

            if let Some(sim) = guard.simulated_errors.get(&parsed.number) {
                return match sim {
                    SimulatedError::NotFound => Err(ServiceError::NotFound(format!(
                        "{} item #{} was not found",
                        parsed.repo, parsed.number
                    ))),
                    SimulatedError::Upstream => {
                        Err(ServiceError::Upstream("HTTP 503 from GitHub".to_string()))
                    }
                    SimulatedError::Internal => {
                        Err(ServiceError::Internal("database failure".to_string()))
                    }
                };
            }

            if let Some(existing) = guard
                .items
                .iter()
                .find(|s| {
                    s.item.repo.eq_ignore_ascii_case(&parsed.repo) && s.item.number == parsed.number
                })
                .cloned()
            {
                return Ok(RegisterOutcome {
                    summary: existing,
                    created: false,
                });
            }

            let kind = parsed.url_kind_hint.unwrap_or(ItemKind::Pr);
            let summary =
                make_repo_summary(&parsed.repo, parsed.number, kind, TrackingStatus::Active);
            guard.items.push(summary.clone());
            Ok(RegisterOutcome {
                summary,
                created: true,
            })
        }

        async fn list_items(
            &self,
            filter: ItemStatusFilter,
            repo: Option<&str>,
        ) -> Result<Vec<WatchedItemSummary>, ServiceError> {
            let mut guard = self.state.lock().unwrap();
            guard.last_list_repo = Some(repo.map(ToString::to_string));
            let filtered = guard
                .items
                .iter()
                .filter(|s| match filter {
                    ItemStatusFilter::Active => s.item.tracking_status == TrackingStatus::Active,
                    ItemStatusFilter::Completed => {
                        s.item.tracking_status == TrackingStatus::Completed
                    }
                    ItemStatusFilter::All => true,
                })
                .filter(|s| match repo {
                    Some(slug) => s.item.repo.eq_ignore_ascii_case(slug),
                    None => true,
                })
                .cloned()
                .collect();
            Ok(filtered)
        }

        async fn remove_item(&self, repo: Option<&str>, number: u64) -> Result<bool, ServiceError> {
            let mut guard = self.state.lock().unwrap();
            if let Some(SimulatedError::Internal) = guard.simulated_errors.get(&number) {
                return Err(ServiceError::Internal("database failure".to_string()));
            }
            let target_repo = repo.unwrap_or(&guard.default_repo).to_string();
            let before = guard.items.len();
            guard.items.retain(|s| {
                !(s.item.repo.eq_ignore_ascii_case(&target_repo) && s.item.number == number)
            });
            Ok(guard.items.len() != before)
        }

        async fn list_events(&self, limit: usize) -> Result<Vec<EventLogEntry>, ServiceError> {
            let mut guard = self.state.lock().unwrap();
            guard.last_events_limit = Some(limit);
            Ok(guard.events.iter().take(limit).cloned().collect())
        }

        async fn trigger_poll(&self) -> Result<PollCycleReport, ServiceError> {
            let mut guard = self.state.lock().unwrap();
            guard.poll_calls += 1;
            if let Some(sim) = &guard.simulated_poll_error {
                return match sim {
                    SimulatedError::NotFound => {
                        Err(ServiceError::NotFound("resource missing".to_string()))
                    }
                    SimulatedError::Upstream => Err(ServiceError::Upstream(
                        "HTTP 503 from GitHub during poll".to_string(),
                    )),
                    SimulatedError::Internal => {
                        Err(ServiceError::Internal("sqlite poll failure".to_string()))
                    }
                };
            }
            Ok(guard.poll_report.clone())
        }

        fn public_config(&self) -> PublicConfigResponse {
            self.state.lock().unwrap().public_config.clone()
        }
    }

    async fn send_request(
        router: &Router,
        method: Method,
        uri: &str,
        json_body: Option<&str>,
    ) -> (StatusCode, Bytes) {
        let (status, _headers, bytes) =
            send_request_with_auth(router, method, uri, None, json_body).await;
        (status, bytes)
    }

    async fn send_request_with_auth(
        router: &Router,
        method: Method,
        uri: &str,
        authorization: Option<&str>,
        json_body: Option<&str>,
    ) -> (StatusCode, axum::http::HeaderMap, Bytes) {
        let mut builder = Request::builder().method(method).uri(uri);
        if let Some(auth_val) = authorization {
            builder = builder.header(header::AUTHORIZATION, auth_val);
        }
        let body = match json_body {
            Some(raw) => {
                builder = builder.header(header::CONTENT_TYPE, "application/json");
                Body::from(raw.to_owned())
            }
            None => Body::empty(),
        };
        let request = builder.body(body).unwrap();
        let response = router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, headers, bytes)
    }

    #[tokio::test]
    async fn health_and_web_endpoints_are_served() {
        let service = Arc::new(MockItemService::new());
        let router = build_router(service);

        let (status, body) = send_request(&router, Method::GET, "/api/v1/health", None).await;
        assert_eq!(status, StatusCode::OK);
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value, serde_json::json!({ "status": "ok" }));

        let (web_status, web_body) = send_request(&router, Method::GET, "/", None).await;
        assert_eq!(web_status, StatusCode::OK);
        assert!(String::from_utf8_lossy(&web_body).contains("<!DOCTYPE html>"));
    }

    #[tokio::test]
    async fn config_endpoint_returns_public_config_without_secret_fields() {
        let service = Arc::new(MockItemService::new());
        let router = build_router(service);

        let (status, body) = send_request(&router, Method::GET, "/api/v1/config", None).await;
        assert_eq!(status, StatusCode::OK);

        let raw_json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(raw_json.get("discord_webhook_url").is_none());
        assert!(raw_json.get("discord_webhook_url_file").is_none());
        assert!(raw_json.get("github_token").is_none());
        assert!(raw_json.get("github_token_file").is_none());
        assert!(raw_json.get("api_key").is_none());
        assert!(raw_json.get("api_key_file").is_none());
        assert!(raw_json.get("db_path").is_none());

        let decoded: PublicConfigResponse = serde_json::from_slice(&body).unwrap();
        assert!(!decoded.auth_required);
        assert_eq!(decoded.default_repo, "NixOS/nixpkgs");
        assert_eq!(
            decoded.default_rule.branches,
            vec!["nixpkgs-unstable", "nixos-unstable"]
        );
        assert_eq!(
            decoded.default_rule.events,
            vec!["pr_merged", "pr_branch", "pr_closed", "issue_closed"]
        );
        let hm = decoded.repos.get("nix-community/home-manager").unwrap();
        assert_eq!(hm.branches, vec!["release-25.05"]);
    }

    #[tokio::test]
    async fn post_items_supports_multi_repo_inputs_and_idempotency() {
        let service = Arc::new(MockItemService::new());
        let router = build_router(service);

        let (status_first, body_first) = send_request(
            &router,
            Method::POST,
            "/api/v1/items",
            Some(r#"{"input":"https://github.com/NixOS/nixpkgs/pull/351234"}"#),
        )
        .await;
        assert_eq!(status_first, StatusCode::CREATED);
        let created: WatchedItemSummary = serde_json::from_slice(&body_first).unwrap();
        assert_eq!(created.item.repo, "NixOS/nixpkgs");
        assert_eq!(created.item.number, 351234);
        assert_eq!(created.item.kind, ItemKind::Pr);
        assert_eq!(created.item.tracking_status, TrackingStatus::Active);

        // Re-registering via `#number` hits default_repo and returns 200 OK.
        let (status_second, body_second) = send_request(
            &router,
            Method::POST,
            "/api/v1/items",
            Some(r##"{"input":"#351234"}"##),
        )
        .await;
        assert_eq!(status_second, StatusCode::OK);
        let existing: WatchedItemSummary = serde_json::from_slice(&body_second).unwrap();
        assert_eq!(existing, created);

        // Registering the same number in a different repo creates a separate item (201 Created).
        let (status_other_repo, body_other_repo) = send_request(
            &router,
            Method::POST,
            "/api/v1/items",
            Some(r#"{"input":"nix-community/home-manager#351234"}"#),
        )
        .await;
        assert_eq!(status_other_repo, StatusCode::CREATED);
        let other: WatchedItemSummary = serde_json::from_slice(&body_other_repo).unwrap();
        assert_eq!(other.item.repo, "nix-community/home-manager");
        assert_eq!(other.item.number, 351234);

        let (list_status, list_body) =
            send_request(&router, Method::GET, "/api/v1/items", None).await;
        assert_eq!(list_status, StatusCode::OK);
        let listed: Vec<WatchedItemSummary> = serde_json::from_slice(&list_body).unwrap();
        assert_eq!(listed.len(), 2);
    }

    #[tokio::test]
    async fn post_items_maps_service_and_payload_errors_to_json_status_codes() {
        let service = Arc::new(MockItemService::new());
        service.set_simulated_error(99_999_999, SimulatedError::NotFound);
        service.set_simulated_error(500_002, SimulatedError::Upstream);
        service.set_simulated_error(500_000, SimulatedError::Internal);
        let router = build_router(service);

        let (status_invalid, body_invalid) = send_request(
            &router,
            Method::POST,
            "/api/v1/items",
            Some(r#"{"input":"https://gitlab.com/NixOS/nix/pull/42"}"#),
        )
        .await;
        assert_eq!(status_invalid, StatusCode::BAD_REQUEST);
        let err_invalid: ApiErrorBody = serde_json::from_slice(&body_invalid).unwrap();
        assert!(err_invalid.error.contains("invalid item input"));

        let (status_malformed, body_malformed) =
            send_request(&router, Method::POST, "/api/v1/items", Some("{not-json")).await;
        assert_eq!(status_malformed, StatusCode::BAD_REQUEST);
        let err_malformed: ApiErrorBody = serde_json::from_slice(&body_malformed).unwrap();
        assert!(!err_malformed.error.is_empty());

        let (status_not_found, body_not_found) = send_request(
            &router,
            Method::POST,
            "/api/v1/items",
            Some(r#"{"input":"99999999"}"#),
        )
        .await;
        assert_eq!(status_not_found, StatusCode::NOT_FOUND);
        let err_not_found: ApiErrorBody = serde_json::from_slice(&body_not_found).unwrap();
        assert!(err_not_found.error.contains("99999999"));

        let (status_upstream, body_upstream) = send_request(
            &router,
            Method::POST,
            "/api/v1/items",
            Some(r#"{"input":"500002"}"#),
        )
        .await;
        assert_eq!(status_upstream, StatusCode::BAD_GATEWAY);
        let err_upstream: ApiErrorBody = serde_json::from_slice(&body_upstream).unwrap();
        assert!(err_upstream.error.contains("GitHub upstream error"));

        let (status_internal, body_internal) = send_request(
            &router,
            Method::POST,
            "/api/v1/items",
            Some(r#"{"input":"500000"}"#),
        )
        .await;
        assert_eq!(status_internal, StatusCode::INTERNAL_SERVER_ERROR);
        let err_internal: ApiErrorBody = serde_json::from_slice(&body_internal).unwrap();
        assert!(err_internal.error.contains("internal error"));
    }

    #[tokio::test]
    async fn get_items_filters_by_status_and_repo_and_rejects_invalid_queries() {
        let service = Arc::new(MockItemService::new());
        service.insert_item(make_summary(351234, ItemKind::Pr, TrackingStatus::Active));
        service.insert_item(make_summary(
            351235,
            ItemKind::Issue,
            TrackingStatus::Completed,
        ));
        service.insert_item(make_repo_summary(
            "nix-community/home-manager",
            5432,
            ItemKind::Pr,
            TrackingStatus::Active,
        ));
        let router = build_router(service.clone());

        // Default status is active across all repositories.
        let (status_default, body_default) =
            send_request(&router, Method::GET, "/api/v1/items", None).await;
        assert_eq!(status_default, StatusCode::OK);
        let default_items: Vec<WatchedItemSummary> = serde_json::from_slice(&body_default).unwrap();
        assert_eq!(default_items.len(), 2);
        assert_eq!(service.last_list_repo(), Some(None));

        // Empty repo parameter behaves like omitted repo filter.
        let (status_empty_repo, body_empty_repo) =
            send_request(&router, Method::GET, "/api/v1/items?repo=", None).await;
        assert_eq!(status_empty_repo, StatusCode::OK);
        let empty_repo_items: Vec<WatchedItemSummary> =
            serde_json::from_slice(&body_empty_repo).unwrap();
        assert_eq!(empty_repo_items.len(), 2);
        assert_eq!(service.last_list_repo(), Some(None));

        // Filter by explicit repo.
        let (status_hm, body_hm) = send_request(
            &router,
            Method::GET,
            "/api/v1/items?repo=nix-community/home-manager",
            None,
        )
        .await;
        assert_eq!(status_hm, StatusCode::OK);
        let hm_items: Vec<WatchedItemSummary> = serde_json::from_slice(&body_hm).unwrap();
        assert_eq!(hm_items.len(), 1);
        assert_eq!(hm_items[0].item.repo, "nix-community/home-manager");
        assert_eq!(hm_items[0].item.number, 5432);
        assert_eq!(
            service.last_list_repo(),
            Some(Some("nix-community/home-manager".to_string()))
        );

        // Combine status=all and repo=NixOS/nixpkgs.
        let (status_nx, body_nx) = send_request(
            &router,
            Method::GET,
            "/api/v1/items?status=all&repo=NixOS/nixpkgs",
            None,
        )
        .await;
        assert_eq!(status_nx, StatusCode::OK);
        let nx_items: Vec<WatchedItemSummary> = serde_json::from_slice(&body_nx).unwrap();
        assert_eq!(nx_items.len(), 2);

        // Completed filter.
        let (status_completed, body_completed) =
            send_request(&router, Method::GET, "/api/v1/items?status=completed", None).await;
        assert_eq!(status_completed, StatusCode::OK);
        let completed_items: Vec<WatchedItemSummary> =
            serde_json::from_slice(&body_completed).unwrap();
        assert_eq!(completed_items.len(), 1);
        assert_eq!(completed_items[0].item.number, 351235);

        // Invalid status filter returns HTTP 400 JSON error.
        let (status_bad, body_bad) =
            send_request(&router, Method::GET, "/api/v1/items?status=archived", None).await;
        assert_eq!(status_bad, StatusCode::BAD_REQUEST);
        let err_bad: ApiErrorBody = serde_json::from_slice(&body_bad).unwrap();
        assert!(err_bad.error.contains("archived"));

        // Invalid repo slug returns HTTP 400 JSON error.
        let (status_bad_repo, body_bad_repo) =
            send_request(&router, Method::GET, "/api/v1/items?repo=not-a-slug", None).await;
        assert_eq!(status_bad_repo, StatusCode::BAD_REQUEST);
        let err_bad_repo: ApiErrorBody = serde_json::from_slice(&body_bad_repo).unwrap();
        assert!(err_bad_repo.error.contains("invalid repository slug"));
    }

    #[tokio::test]
    async fn delete_item_supports_default_repo_and_explicit_repo_routes() {
        let service = Arc::new(MockItemService::new());
        service.insert_item(make_summary(351234, ItemKind::Pr, TrackingStatus::Active));
        service.insert_item(make_repo_summary(
            "nix-community/home-manager",
            351234,
            ItemKind::Pr,
            TrackingStatus::Active,
        ));
        service.insert_item(make_repo_summary(
            "nix-community/home-manager",
            5432,
            ItemKind::Issue,
            TrackingStatus::Active,
        ));
        let router = build_router(service);

        // Bare number route deletes ONLY the default_repo item.
        let (status_del, body_del) =
            send_request(&router, Method::DELETE, "/api/v1/items/351234", None).await;
        assert_eq!(status_del, StatusCode::NO_CONTENT);
        assert!(body_del.is_empty());

        let (status_missing, body_missing) =
            send_request(&router, Method::DELETE, "/api/v1/items/351234", None).await;
        assert_eq!(status_missing, StatusCode::NOT_FOUND);
        let err_missing: ApiErrorBody = serde_json::from_slice(&body_missing).unwrap();
        assert_eq!(err_missing.error, "item #351234 is not watched");

        // Explicit owner/repo/number deletes the item in nix-community/home-manager.
        let (status_del_hm, body_del_hm) = send_request(
            &router,
            Method::DELETE,
            "/api/v1/items/nix-community/home-manager/351234",
            None,
        )
        .await;
        assert_eq!(status_del_hm, StatusCode::NO_CONTENT);
        assert!(body_del_hm.is_empty());

        let (status_del_hm2, _) = send_request(
            &router,
            Method::DELETE,
            "/api/v1/items/nix-community/home-manager/5432",
            None,
        )
        .await;
        assert_eq!(status_del_hm2, StatusCode::NO_CONTENT);

        let (status_unknown_repo_item, body_unknown_repo_item) = send_request(
            &router,
            Method::DELETE,
            "/api/v1/items/nix-community/home-manager/5432",
            None,
        )
        .await;
        assert_eq!(status_unknown_repo_item, StatusCode::NOT_FOUND);
        let err_unknown_repo: ApiErrorBody =
            serde_json::from_slice(&body_unknown_repo_item).unwrap();
        assert_eq!(
            err_unknown_repo.error,
            "item nix-community/home-manager#5432 is not watched"
        );

        let (status_bad_path, body_bad_path) =
            send_request(&router, Method::DELETE, "/api/v1/items/notanumber", None).await;
        assert_eq!(status_bad_path, StatusCode::BAD_REQUEST);
        let err_bad_path: ApiErrorBody = serde_json::from_slice(&body_bad_path).unwrap();
        assert!(!err_bad_path.error.is_empty());

        let (status_bad_repo_num, _) = send_request(
            &router,
            Method::DELETE,
            "/api/v1/items/nix-community/home-manager/notanumber",
            None,
        )
        .await;
        assert_eq!(status_bad_repo_num, StatusCode::BAD_REQUEST);

        let (status_bad_slug, body_bad_slug) = send_request(
            &router,
            Method::DELETE,
            "/api/v1/items/bad!owner/repo/123",
            None,
        )
        .await;
        assert_eq!(status_bad_slug, StatusCode::BAD_REQUEST);
        let err_bad_slug: ApiErrorBody = serde_json::from_slice(&body_bad_slug).unwrap();
        assert!(err_bad_slug.error.contains("invalid repository slug"));
    }

    #[tokio::test]
    async fn get_events_applies_default_explicit_and_clamped_limits() {
        let service = Arc::new(MockItemService::new());
        let events: Vec<EventLogEntry> = (1..=30)
            .rev()
            .map(|i| {
                make_event(
                    i,
                    DEFAULT_REPO,
                    351000 + i as u64,
                    Milestone::branch("nixos-unstable"),
                )
            })
            .collect();
        service.set_events(events);
        let router = build_router(service.clone());

        let (status_20, body_20) =
            send_request(&router, Method::GET, "/api/v1/events?limit=20", None).await;
        assert_eq!(status_20, StatusCode::OK);
        let list_20: Vec<EventLogEntry> = serde_json::from_slice(&body_20).unwrap();
        assert_eq!(list_20.len(), 20);
        assert_eq!(list_20[0].id, 30);
        assert_eq!(list_20[0].milestone, Milestone::branch("nixos-unstable"));
        assert_eq!(service.last_events_limit(), Some(20));

        // Default limit is 50.
        let (status_def, body_def) =
            send_request(&router, Method::GET, "/api/v1/events", None).await;
        assert_eq!(status_def, StatusCode::OK);
        let list_def: Vec<EventLogEntry> = serde_json::from_slice(&body_def).unwrap();
        assert_eq!(list_def.len(), 30);
        assert_eq!(service.last_events_limit(), Some(50));

        // Clamp lower bound 0 -> 1.
        let (status_min, body_min) =
            send_request(&router, Method::GET, "/api/v1/events?limit=0", None).await;
        assert_eq!(status_min, StatusCode::OK);
        let list_min: Vec<EventLogEntry> = serde_json::from_slice(&body_min).unwrap();
        assert_eq!(list_min.len(), 1);
        assert_eq!(service.last_events_limit(), Some(1));

        // Clamp upper bound 9999 -> 500.
        let (status_max, _) =
            send_request(&router, Method::GET, "/api/v1/events?limit=9999", None).await;
        assert_eq!(status_max, StatusCode::OK);
        assert_eq!(service.last_events_limit(), Some(500));

        // Non-numeric limit returns HTTP 400 JSON error.
        let (status_bad, body_bad) =
            send_request(&router, Method::GET, "/api/v1/events?limit=invalid", None).await;
        assert_eq!(status_bad, StatusCode::BAD_REQUEST);
        let err_bad: ApiErrorBody = serde_json::from_slice(&body_bad).unwrap();
        assert!(!err_bad.error.is_empty());
    }

    #[tokio::test]
    async fn seed_configured_items_skips_empty_and_survives_transient_errors() {
        let service = MockItemService::new();
        service.insert_item(make_summary(351000, ItemKind::Pr, TrackingStatus::Active));
        service.set_simulated_error(503000, SimulatedError::Upstream);

        let inputs = vec![
            "".to_string(),
            "   ".to_string(),
            "351000".to_string(),
            "#351234".to_string(),
            "503000".to_string(),
            "not-a-valid-item".to_string(),
            "nix-community/home-manager#5432".to_string(),
            "https://github.com/NixOS/nixpkgs/issues/351235".to_string(),
        ];

        let count = seed_configured_items(&service, &inputs).await;
        assert_eq!(count, 4);

        let stored = service
            .list_items(ItemStatusFilter::All, None)
            .await
            .unwrap();
        let pairs: Vec<(String, u64)> = stored
            .into_iter()
            .map(|s| (s.item.repo, s.item.number))
            .collect();
        assert_eq!(
            pairs,
            vec![
                ("NixOS/nixpkgs".to_string(), 351000),
                ("NixOS/nixpkgs".to_string(), 351234),
                ("nix-community/home-manager".to_string(), 5432),
                ("NixOS/nixpkgs".to_string(), 351235),
            ]
        );
    }

    #[tokio::test]
    async fn post_poll_returns_200_report_and_maps_service_errors() {
        let service = Arc::new(MockItemService::new());
        let expected_report = PollCycleReport {
            items_checked: 4,
            milestones_recorded: 2,
            notifications_sent: 1,
            notifications_retried: 1,
        };
        service.set_poll_report(expected_report.clone());
        let router = build_router(service.clone());

        let (status_ok, body_ok) = send_request(&router, Method::POST, "/api/v1/poll", None).await;
        assert_eq!(status_ok, StatusCode::OK);
        let decoded: PollCycleReport = serde_json::from_slice(&body_ok).unwrap();
        assert_eq!(decoded, expected_report);
        assert_eq!(service.poll_calls(), 1);

        service.set_simulated_poll_error(Some(SimulatedError::Upstream));
        let (status_upstream, body_upstream) =
            send_request(&router, Method::POST, "/api/v1/poll", None).await;
        assert_eq!(status_upstream, StatusCode::BAD_GATEWAY);
        let err_upstream: ApiErrorBody = serde_json::from_slice(&body_upstream).unwrap();
        assert!(err_upstream.error.contains("GitHub upstream error"));

        service.set_simulated_poll_error(Some(SimulatedError::Internal));
        let (status_internal, body_internal) =
            send_request(&router, Method::POST, "/api/v1/poll", None).await;
        assert_eq!(status_internal, StatusCode::INTERNAL_SERVER_ERROR);
        let err_internal: ApiErrorBody = serde_json::from_slice(&body_internal).unwrap();
        assert!(err_internal.error.contains("internal error"));
        assert_eq!(service.poll_calls(), 3);
    }

    #[test]
    fn constant_time_eq_compares_bytes_accurately_across_lengths_and_null_bytes() {
        assert!(constant_time_eq(b"", b""));
        assert!(constant_time_eq(b"secret-key-123", b"secret-key-123"));
        assert!(!constant_time_eq(b"secret-key-123", b"Xecret-key-123"));
        assert!(!constant_time_eq(b"secret-key-123", b"secret-Xey-123"));
        assert!(!constant_time_eq(b"secret-key-123", b"secret-key-12X"));
        assert!(!constant_time_eq(b"secret-key-123", b"secret-key-12"));
        assert!(!constant_time_eq(b"secret-key-12", b"secret-key-123"));
        assert!(!constant_time_eq(b"\0", b""));
        assert!(!constant_time_eq(b"abc\0", b"abc"));
    }

    #[tokio::test]
    async fn build_router_with_api_key_protects_mutations_and_poll_while_keeping_reads_open() {
        let service = Arc::new(MockItemService::new());
        service.set_auth_required(true);
        service.insert_item(make_summary(351234, ItemKind::Pr, TrackingStatus::Active));
        service.insert_item(make_repo_summary(
            "nix-community/home-manager",
            5432,
            ItemKind::Pr,
            TrackingStatus::Active,
        ));
        service.set_events(vec![make_event(
            1,
            DEFAULT_REPO,
            351234,
            Milestone::PrMerged,
        )]);

        let router =
            build_router_with_api_key(service.clone(), Some("  s3cr3t-api-key \n".to_string()));

        // 1. Read endpoints and embedded web assets remain open without Authorization.
        for open_uri in [
            "/api/v1/health",
            "/api/v1/config",
            "/api/v1/items",
            "/api/v1/events",
            "/",
            "/assets/app.js",
        ] {
            let (status, _headers, body) =
                send_request_with_auth(&router, Method::GET, open_uri, None, None).await;
            assert_eq!(
                status,
                StatusCode::OK,
                "expected 200 OK on open route {open_uri}"
            );
            if open_uri == "/api/v1/config" {
                let cfg: PublicConfigResponse = serde_json::from_slice(&body).unwrap();
                assert!(cfg.auth_required);
            }
        }

        // 2. Protected routes reject missing, wrong, non-Bearer, and empty tokens with 401 + WWW-Authenticate: Bearer,
        //    EVEN BEFORE JSON body or path parameter validation!
        let bad_headers: [Option<&str>; 6] = [
            None,
            Some("Bearer wrong-key"),
            Some("Basic dXNlcjpwYXNz"),
            Some("Token s3cr3t-api-key"),
            Some("Bearer    "),
            Some("Bearer"),
        ];

        for bad_auth in bad_headers {
            // Malformed JSON on POST /api/v1/items must still get 401 (not 400).
            let (post_status, post_headers, post_body) = send_request_with_auth(
                &router,
                Method::POST,
                "/api/v1/items",
                bad_auth,
                Some("{malformed-json"),
            )
            .await;
            assert_eq!(post_status, StatusCode::UNAUTHORIZED);
            assert_eq!(
                post_headers
                    .get(header::WWW_AUTHENTICATE)
                    .and_then(|v| v.to_str().ok()),
                Some("Bearer")
            );
            let err: ApiErrorBody = serde_json::from_slice(&post_body).unwrap();
            assert_eq!(err.error, "missing or invalid API key");

            // Invalid path param on DELETE /api/v1/items/{number} must also get 401 (not 400).
            let (del_status, del_headers, del_body) = send_request_with_auth(
                &router,
                Method::DELETE,
                "/api/v1/items/notanumber",
                bad_auth,
                None,
            )
            .await;
            assert_eq!(del_status, StatusCode::UNAUTHORIZED);
            assert_eq!(
                del_headers
                    .get(header::WWW_AUTHENTICATE)
                    .and_then(|v| v.to_str().ok()),
                Some("Bearer")
            );
            let del_err: ApiErrorBody = serde_json::from_slice(&del_body).unwrap();
            assert_eq!(del_err.error, "missing or invalid API key");

            let (del_repo_status, del_repo_headers, _) = send_request_with_auth(
                &router,
                Method::DELETE,
                "/api/v1/items/nix-community/home-manager/5432",
                bad_auth,
                None,
            )
            .await;
            assert_eq!(del_repo_status, StatusCode::UNAUTHORIZED);
            assert_eq!(
                del_repo_headers
                    .get(header::WWW_AUTHENTICATE)
                    .and_then(|v| v.to_str().ok()),
                Some("Bearer")
            );

            let (poll_status, poll_headers, _) =
                send_request_with_auth(&router, Method::POST, "/api/v1/poll", bad_auth, None).await;
            assert_eq!(poll_status, StatusCode::UNAUTHORIZED);
            assert_eq!(
                poll_headers
                    .get(header::WWW_AUTHENTICATE)
                    .and_then(|v| v.to_str().ok()),
                Some("Bearer")
            );
        }
        assert_eq!(
            service.poll_calls(),
            0,
            "unauthorized poll attempts must not invoke ItemService::trigger_poll"
        );

        // 3. Valid Bearer token (including case-insensitive scheme and trimmed token) succeeds.
        let (add_status, _, _) = send_request_with_auth(
            &router,
            Method::POST,
            "/api/v1/items",
            Some("Bearer s3cr3t-api-key"),
            Some(r#"{"input":"999111"}"#),
        )
        .await;
        assert_eq!(add_status, StatusCode::CREATED);

        // With valid Bearer token, malformed JSON now reaches payload validation (400 Bad Request).
        let (malformed_authed, _, _) = send_request_with_auth(
            &router,
            Method::POST,
            "/api/v1/items",
            Some("bearer   s3cr3t-api-key  "),
            Some("{malformed-json"),
        )
        .await;
        assert_eq!(malformed_authed, StatusCode::BAD_REQUEST);

        let (poll_ok, _, _) = send_request_with_auth(
            &router,
            Method::POST,
            "/api/v1/poll",
            Some("BEARER s3cr3t-api-key"),
            None,
        )
        .await;
        assert_eq!(poll_ok, StatusCode::OK);
        assert_eq!(service.poll_calls(), 1);

        let (del_default_ok, _, _) = send_request_with_auth(
            &router,
            Method::DELETE,
            "/api/v1/items/351234",
            Some("Bearer s3cr3t-api-key"),
            None,
        )
        .await;
        assert_eq!(del_default_ok, StatusCode::NO_CONTENT);

        let (del_repo_ok, _, _) = send_request_with_auth(
            &router,
            Method::DELETE,
            "/api/v1/items/nix-community/home-manager/5432",
            Some("bearer s3cr3t-api-key"),
            None,
        )
        .await;
        assert_eq!(del_repo_ok, StatusCode::NO_CONTENT);
    }
}
