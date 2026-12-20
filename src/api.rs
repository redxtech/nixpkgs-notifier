use crate::domain::{
    AddItemRequest, ApiErrorBody, EventLogEntry, ItemService, ItemStatusFilter, PollCycleReport,
    ServiceError, WatchedItemSummary,
};
use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use std::str::FromStr;
use std::sync::Arc;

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

pub fn build_router(service: Arc<dyn ItemService>) -> Router {
    Router::new()
        .route("/api/v1/health", get(health))
        .route("/api/v1/items", post(add_item).get(list_items))
        .route("/api/v1/items/{number}", delete(remove_item))
        .route("/api/v1/events", get(list_events))
        .route("/api/v1/poll", post(trigger_poll))
        .with_state(service)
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

async fn add_item(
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
    let items = service.list_items(filter).await?;
    Ok(Json(items))
}

async fn remove_item(
    State(service): State<Arc<dyn ItemService>>,
    number: Result<Path<u64>, PathRejection>,
) -> Result<StatusCode, ApiError> {
    let Path(number) = number?;
    let removed = service.remove_item(number).await?;
    if removed {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found(format!(
            "item #{number} is not watched"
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
    State(service): State<Arc<dyn ItemService>>,
) -> Result<Json<PollCycleReport>, ApiError> {
    let report = service.trigger_poll().await?;
    Ok(Json(report))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{
        DeliveryStatus, ItemKind, ItemState, Milestone, MilestoneEvent, RegisterOutcome,
        TrackingStatus, WatchedItem, parse_item_input,
    };
    use async_trait::async_trait;
    use axum::body::{Body, Bytes};
    use axum::http::{Method, Request, header};
    use chrono::{TimeZone, Utc};
    use http_body_util::BodyExt;
    use std::collections::HashMap;
    use std::sync::Mutex;
    use tower::ServiceExt;

    #[derive(Debug, Clone)]
    enum SimulatedError {
        NotFound,
        Upstream,
        Internal,
    }

    #[derive(Debug, Default)]
    struct MockState {
        items: Vec<WatchedItemSummary>,
        events: Vec<EventLogEntry>,
        simulated_errors: HashMap<u64, SimulatedError>,
        last_events_limit: Option<usize>,
        poll_report: PollCycleReport,
        simulated_poll_error: Option<SimulatedError>,
        poll_calls: usize,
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

        fn set_poll_report(&self, report: PollCycleReport) {
            self.state.lock().unwrap().poll_report = report;
        }

        fn set_simulated_poll_error(&self, err: Option<SimulatedError>) {
            self.state.lock().unwrap().simulated_poll_error = err;
        }

        fn poll_calls(&self) -> usize {
            self.state.lock().unwrap().poll_calls
        }
    }

    fn fixed_timestamp() -> chrono::DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 5, 1, 12, 0, 0).unwrap()
    }

    fn make_summary(
        number: u64,
        kind: ItemKind,
        tracking_status: TrackingStatus,
    ) -> WatchedItemSummary {
        let now = fixed_timestamp();
        let html_url = match kind {
            ItemKind::Pr => format!("https://github.com/NixOS/nixpkgs/pull/{number}"),
            ItemKind::Issue => format!("https://github.com/NixOS/nixpkgs/issues/{number}"),
        };
        let state = match tracking_status {
            TrackingStatus::Active => ItemState::Open,
            TrackingStatus::Completed => ItemState::Closed,
        };
        let milestones = if tracking_status == TrackingStatus::Completed {
            vec![MilestoneEvent {
                id: 1,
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
                number,
                kind,
                title: format!("nixpkgs item #{number}"),
                html_url,
                state,
                base_ref: (kind == ItemKind::Pr).then(|| "master".to_string()),
                merge_commit_sha: None,
                tracks_unstable: kind == ItemKind::Pr,
                tracking_status,
                etag: Some(format!("\"etag-{number}\"")),
                added_at: now,
                updated_at: now,
            },
            milestones,
        }
    }

    fn make_event(id: i64, item_number: u64, milestone: Milestone) -> EventLogEntry {
        let now = fixed_timestamp();
        EventLogEntry {
            id,
            item_number,
            item_kind: ItemKind::Pr,
            item_title: format!("nixpkgs item #{item_number}"),
            html_url: format!("https://github.com/NixOS/nixpkgs/pull/{item_number}"),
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
            let parsed =
                parse_item_input(input).map_err(|e| ServiceError::InvalidInput(e.to_string()))?;

            let mut guard = self.state.lock().unwrap();
            if let Some(sim) = guard.simulated_errors.get(&parsed.number) {
                return match sim {
                    SimulatedError::NotFound => Err(ServiceError::NotFound(format!(
                        "NixOS/nixpkgs item #{} was not found",
                        parsed.number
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
                .find(|s| s.item.number == parsed.number)
                .cloned()
            {
                return Ok(RegisterOutcome {
                    summary: existing,
                    created: false,
                });
            }

            let kind = parsed.url_kind_hint.unwrap_or(ItemKind::Pr);
            let summary = make_summary(parsed.number, kind, TrackingStatus::Active);
            guard.items.push(summary.clone());
            Ok(RegisterOutcome {
                summary,
                created: true,
            })
        }

        async fn list_items(
            &self,
            filter: ItemStatusFilter,
        ) -> Result<Vec<WatchedItemSummary>, ServiceError> {
            let guard = self.state.lock().unwrap();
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
                .cloned()
                .collect();
            Ok(filtered)
        }

        async fn remove_item(&self, number: u64) -> Result<bool, ServiceError> {
            let mut guard = self.state.lock().unwrap();
            if let Some(SimulatedError::Internal) = guard.simulated_errors.get(&number) {
                return Err(ServiceError::Internal("database failure".to_string()));
            }
            let before = guard.items.len();
            guard.items.retain(|s| s.item.number != number);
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
    }

    async fn send_request(
        router: &Router,
        method: Method,
        uri: &str,
        json_body: Option<&str>,
    ) -> (StatusCode, Bytes) {
        let mut builder = Request::builder().method(method).uri(uri);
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
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, bytes)
    }

    #[tokio::test]
    async fn health_endpoint_returns_ok_json() {
        let service = Arc::new(MockItemService::new());
        let router = build_router(service);

        let (status, body) = send_request(&router, Method::GET, "/api/v1/health", None).await;
        assert_eq!(status, StatusCode::OK);
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value, serde_json::json!({ "status": "ok" }));
    }

    #[tokio::test]
    async fn post_items_returns_201_on_create_and_200_when_already_watched() {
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
        assert_eq!(created.item.number, 351234);
        assert_eq!(created.item.kind, ItemKind::Pr);
        assert_eq!(created.item.tracking_status, TrackingStatus::Active);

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

        let (list_status, list_body) =
            send_request(&router, Method::GET, "/api/v1/items", None).await;
        assert_eq!(list_status, StatusCode::OK);
        let listed: Vec<WatchedItemSummary> = serde_json::from_slice(&list_body).unwrap();
        assert_eq!(listed.len(), 1);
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
            Some(r#"{"input":"https://github.com/NixOS/nix/pull/42"}"#),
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
    async fn get_items_filters_by_status_and_rejects_invalid_filter() {
        let service = Arc::new(MockItemService::new());
        service.insert_item(make_summary(351234, ItemKind::Pr, TrackingStatus::Active));
        service.insert_item(make_summary(
            351235,
            ItemKind::Issue,
            TrackingStatus::Completed,
        ));
        let router = build_router(service);

        // Default status is active.
        let (status_default, body_default) =
            send_request(&router, Method::GET, "/api/v1/items", None).await;
        assert_eq!(status_default, StatusCode::OK);
        let default_items: Vec<WatchedItemSummary> = serde_json::from_slice(&body_default).unwrap();
        assert_eq!(default_items.len(), 1);
        assert_eq!(default_items[0].item.number, 351234);

        // Explicit active filter.
        let (status_active, body_active) =
            send_request(&router, Method::GET, "/api/v1/items?status=active", None).await;
        assert_eq!(status_active, StatusCode::OK);
        let active_items: Vec<WatchedItemSummary> = serde_json::from_slice(&body_active).unwrap();
        assert_eq!(active_items, default_items);

        // Completed filter.
        let (status_completed, body_completed) =
            send_request(&router, Method::GET, "/api/v1/items?status=completed", None).await;
        assert_eq!(status_completed, StatusCode::OK);
        let completed_items: Vec<WatchedItemSummary> =
            serde_json::from_slice(&body_completed).unwrap();
        assert_eq!(completed_items.len(), 1);
        assert_eq!(completed_items[0].item.number, 351235);

        // All filter.
        let (status_all, body_all) =
            send_request(&router, Method::GET, "/api/v1/items?status=all", None).await;
        assert_eq!(status_all, StatusCode::OK);
        let all_items: Vec<WatchedItemSummary> = serde_json::from_slice(&body_all).unwrap();
        assert_eq!(all_items.len(), 2);

        // Invalid filter returns HTTP 400 JSON error.
        let (status_bad, body_bad) =
            send_request(&router, Method::GET, "/api/v1/items?status=archived", None).await;
        assert_eq!(status_bad, StatusCode::BAD_REQUEST);
        let err_bad: ApiErrorBody = serde_json::from_slice(&body_bad).unwrap();
        assert!(err_bad.error.contains("archived"));
    }

    #[tokio::test]
    async fn delete_item_returns_204_when_present_and_404_when_missing() {
        let service = Arc::new(MockItemService::new());
        service.insert_item(make_summary(351234, ItemKind::Pr, TrackingStatus::Active));
        let router = build_router(service);

        let (status_del, body_del) =
            send_request(&router, Method::DELETE, "/api/v1/items/351234", None).await;
        assert_eq!(status_del, StatusCode::NO_CONTENT);
        assert!(body_del.is_empty());

        let (status_missing, body_missing) =
            send_request(&router, Method::DELETE, "/api/v1/items/351234", None).await;
        assert_eq!(status_missing, StatusCode::NOT_FOUND);
        let err_missing: ApiErrorBody = serde_json::from_slice(&body_missing).unwrap();
        assert_eq!(err_missing.error, "item #351234 is not watched");

        let (status_unknown, body_unknown) =
            send_request(&router, Method::DELETE, "/api/v1/items/99999999", None).await;
        assert_eq!(status_unknown, StatusCode::NOT_FOUND);
        let err_unknown: ApiErrorBody = serde_json::from_slice(&body_unknown).unwrap();
        assert_eq!(err_unknown.error, "item #99999999 is not watched");

        let (status_bad_path, body_bad_path) =
            send_request(&router, Method::DELETE, "/api/v1/items/notanumber", None).await;
        assert_eq!(status_bad_path, StatusCode::BAD_REQUEST);
        let err_bad_path: ApiErrorBody = serde_json::from_slice(&body_bad_path).unwrap();
        assert!(!err_bad_path.error.is_empty());
    }

    #[tokio::test]
    async fn get_events_applies_default_explicit_and_clamped_limits() {
        let service = Arc::new(MockItemService::new());
        let events: Vec<EventLogEntry> = (1..=30)
            .rev()
            .map(|i| make_event(i, 351000 + i as u64, Milestone::PrMerged))
            .collect();
        service.set_events(events);
        let router = build_router(service.clone());

        let (status_20, body_20) =
            send_request(&router, Method::GET, "/api/v1/events?limit=20", None).await;
        assert_eq!(status_20, StatusCode::OK);
        let list_20: Vec<EventLogEntry> = serde_json::from_slice(&body_20).unwrap();
        assert_eq!(list_20.len(), 20);
        assert_eq!(list_20[0].id, 30);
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
            "https://github.com/NixOS/nixpkgs/issues/351235".to_string(),
        ];

        let count = seed_configured_items(&service, &inputs).await;
        assert_eq!(count, 3);

        let stored = service.list_items(ItemStatusFilter::All).await.unwrap();
        let numbers: Vec<u64> = stored.into_iter().map(|s| s.item.number).collect();
        assert_eq!(numbers, vec![351000, 351234, 351235]);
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
}
