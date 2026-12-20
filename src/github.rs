use std::fmt;
use std::path::Path;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::StatusCode;
use reqwest::header::{ACCEPT, ETAG, HeaderMap, HeaderValue, IF_NONE_MATCH};
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::domain::ItemState;

pub const DEFAULT_GITHUB_REPO_API_BASE: &str = "https://api.github.com/repos/NixOS/nixpkgs";

const USER_AGENT_VALUE: &str = "nixpkgs-notifier/0.1.0";
const ACCEPT_VALUE: &str = "application/vnd.github+json";
const GITHUB_API_VERSION_HEADER: &str = "X-GitHub-Api-Version";
const GITHUB_API_VERSION_VALUE: &str = "2022-11-28";

#[derive(Debug, thiserror::Error, Clone, PartialEq, Eq)]
pub enum GitHubError {
    #[error("GitHub item not found: {0}")]
    NotFound(String),
    #[error("GitHub API rate limit exceeded: {0}")]
    RateLimited(String),
    #[error("GitHub authentication failed: {0}")]
    Unauthorized(String),
    #[error("GitHub request error: {0}")]
    Http(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConditionalResponse<T> {
    NotModified,
    Modified { data: T, etag: Option<String> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubIssueData {
    pub number: u64,
    pub title: String,
    pub html_url: String,
    pub state: ItemState,
    pub is_pull_request: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubPullData {
    pub number: u64,
    pub title: String,
    pub html_url: String,
    pub state: ItemState,
    pub merged: bool,
    pub base_ref: String,
    pub merge_commit_sha: Option<String>,
}

#[async_trait]
pub trait GitHubApi: Send + Sync {
    async fn fetch_issue(
        &self,
        number: u64,
        etag: Option<&str>,
    ) -> Result<ConditionalResponse<GitHubIssueData>, GitHubError>;

    async fn fetch_pull(
        &self,
        number: u64,
        etag: Option<&str>,
    ) -> Result<ConditionalResponse<GitHubPullData>, GitHubError>;

    async fn fetch_branch_head(
        &self,
        branch: &str,
        etag: Option<&str>,
    ) -> Result<ConditionalResponse<String>, GitHubError>;

    async fn is_commit_in_branch(
        &self,
        branch: &str,
        commit_sha: &str,
    ) -> Result<bool, GitHubError>;
}

#[derive(Clone)]
pub struct GitHubClient {
    http: reqwest::Client,
    base_url: String,
    token: Option<String>,
}

impl fmt::Debug for GitHubClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GitHubClient")
            .field("base_url", &self.base_url)
            .field("has_token", &self.token.is_some())
            .finish_non_exhaustive()
    }
}

impl GitHubClient {
    pub fn new(base_url: impl Into<String>, token: Option<String>) -> Result<Self, GitHubError> {
        let base_url = base_url.into().trim().trim_end_matches('/').to_string();
        if base_url.is_empty() {
            return Err(GitHubError::Http(
                "GitHub API base URL must not be empty".to_string(),
            ));
        }

        let token = match token {
            Some(raw) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    return Err(GitHubError::Http(
                        "GitHub token must not be empty".to_string(),
                    ));
                }
                HeaderValue::from_str(&format!("Bearer {trimmed}")).map_err(|err| {
                    GitHubError::Http(format!("invalid GitHub token header value: {err}"))
                })?;
                Some(trimmed.to_string())
            }
            None => None,
        };

        let http = reqwest::Client::builder()
            .user_agent(USER_AGENT_VALUE)
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|err| GitHubError::Http(format!("failed to build HTTP client: {err}")))?;

        Ok(Self {
            http,
            base_url,
            token,
        })
    }

    pub fn from_token_file(
        base_url: impl Into<String>,
        token_file: Option<&Path>,
    ) -> Result<Self, GitHubError> {
        let token = match token_file {
            Some(path) => {
                let contents = std::fs::read_to_string(path).map_err(|err| {
                    GitHubError::Http(format!(
                        "failed to read GitHub token file '{}': {err}",
                        path.display()
                    ))
                })?;
                let trimmed = contents.trim();
                if trimmed.is_empty() {
                    return Err(GitHubError::Http(format!(
                        "GitHub token file '{}' is empty",
                        path.display()
                    )));
                }
                Some(trimmed.to_string())
            }
            None => None,
        };

        Self::new(base_url, token)
    }

    fn build_get(&self, url: &str, etag: Option<&str>) -> reqwest::RequestBuilder {
        let mut req = self
            .http
            .get(url)
            .header(ACCEPT, ACCEPT_VALUE)
            .header(GITHUB_API_VERSION_HEADER, GITHUB_API_VERSION_VALUE);

        if let Some(token) = &self.token {
            req = req.bearer_auth(token);
        }

        if let Some(etag) = etag {
            req = req.header(IF_NONE_MATCH, etag);
        }

        req
    }

    async fn get_conditional_json<T: DeserializeOwned>(
        &self,
        url: &str,
        etag: Option<&str>,
    ) -> Result<ConditionalResponse<T>, GitHubError> {
        let response = self
            .build_get(url, etag)
            .send()
            .await
            .map_err(|err| GitHubError::Http(format!("request to {url} failed: {err}")))?;

        let status = response.status();
        if status == StatusCode::NOT_MODIFIED {
            return Ok(ConditionalResponse::NotModified);
        }

        if !status.is_success() {
            return Err(map_error_response(response).await);
        }

        let response_etag = extract_etag(response.headers());
        let data = response.json::<T>().await.map_err(|err| {
            GitHubError::Http(format!("failed to decode response from {url}: {err}"))
        })?;

        Ok(ConditionalResponse::Modified {
            data,
            etag: response_etag,
        })
    }

    async fn get_json<T: DeserializeOwned>(&self, url: &str) -> Result<T, GitHubError> {
        let response = self
            .build_get(url, None)
            .send()
            .await
            .map_err(|err| GitHubError::Http(format!("request to {url} failed: {err}")))?;

        if !response.status().is_success() {
            return Err(map_error_response(response).await);
        }

        response.json::<T>().await.map_err(|err| {
            GitHubError::Http(format!("failed to decode response from {url}: {err}"))
        })
    }
}

#[derive(Debug, Deserialize)]
struct IssueWire {
    number: u64,
    title: String,
    html_url: String,
    state: String,
    #[serde(default)]
    pull_request: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct PullWire {
    number: u64,
    title: String,
    html_url: String,
    state: String,
    #[serde(default)]
    merged: Option<bool>,
    #[serde(default)]
    merged_at: Option<String>,
    base: PullBaseWire,
    #[serde(default)]
    merge_commit_sha: Option<String>,
}

#[derive(Debug, Deserialize)]
struct PullBaseWire {
    #[serde(rename = "ref")]
    ref_name: String,
}

#[derive(Debug, Deserialize)]
struct GitRefWire {
    object: GitRefObjectWire,
}

#[derive(Debug, Deserialize)]
struct GitRefObjectWire {
    sha: String,
}

#[derive(Debug, Deserialize)]
struct CompareWire {
    status: String,
}

#[derive(Debug, Deserialize)]
struct ErrorMessagePayload {
    message: String,
}

fn parse_item_state(raw: &str) -> ItemState {
    if raw == "open" {
        ItemState::Open
    } else {
        ItemState::Closed
    }
}

fn extract_etag(headers: &HeaderMap) -> Option<String> {
    headers
        .get(ETAG)
        .and_then(|val| val.to_str().ok())
        .filter(|val| !val.is_empty())
        .map(ToOwned::to_owned)
}

async fn map_error_response(response: reqwest::Response) -> GitHubError {
    let status = response.status();
    let ratelimit_remaining = response
        .headers()
        .get("x-ratelimit-remaining")
        .and_then(|val| val.to_str().ok())
        .map(str::trim)
        .map(ToOwned::to_owned);

    let body = response.text().await.unwrap_or_default();
    let trimmed_body = body.trim();

    let detail = serde_json::from_str::<ErrorMessagePayload>(trimmed_body)
        .ok()
        .map(|payload| payload.message.trim().to_string())
        .filter(|msg| !msg.is_empty())
        .unwrap_or_else(|| {
            if trimmed_body.is_empty() {
                format!("HTTP {}", status.as_u16())
            } else {
                trimmed_body.to_string()
            }
        });

    match status {
        StatusCode::NOT_FOUND => GitHubError::NotFound(detail),
        StatusCode::UNAUTHORIZED => GitHubError::Unauthorized(detail),
        StatusCode::TOO_MANY_REQUESTS => GitHubError::RateLimited(detail),
        StatusCode::FORBIDDEN => {
            let remaining_zero = ratelimit_remaining.as_deref() == Some("0");
            let mentions_rate_limit = detail.to_ascii_lowercase().contains("rate limit")
                || trimmed_body.to_ascii_lowercase().contains("rate limit");
            if remaining_zero || mentions_rate_limit {
                GitHubError::RateLimited(detail)
            } else {
                GitHubError::Http(format!("HTTP 403: {detail}"))
            }
        }
        _ => GitHubError::Http(format!("HTTP {}: {detail}", status.as_u16())),
    }
}

#[async_trait]
impl GitHubApi for GitHubClient {
    async fn fetch_issue(
        &self,
        number: u64,
        etag: Option<&str>,
    ) -> Result<ConditionalResponse<GitHubIssueData>, GitHubError> {
        let url = format!("{}/issues/{number}", self.base_url);
        match self.get_conditional_json::<IssueWire>(&url, etag).await? {
            ConditionalResponse::NotModified => Ok(ConditionalResponse::NotModified),
            ConditionalResponse::Modified { data, etag } => Ok(ConditionalResponse::Modified {
                data: GitHubIssueData {
                    number: data.number,
                    title: data.title,
                    html_url: data.html_url,
                    state: parse_item_state(&data.state),
                    is_pull_request: data.pull_request.is_some(),
                },
                etag,
            }),
        }
    }

    async fn fetch_pull(
        &self,
        number: u64,
        etag: Option<&str>,
    ) -> Result<ConditionalResponse<GitHubPullData>, GitHubError> {
        let url = format!("{}/pulls/{number}", self.base_url);
        match self.get_conditional_json::<PullWire>(&url, etag).await? {
            ConditionalResponse::NotModified => Ok(ConditionalResponse::NotModified),
            ConditionalResponse::Modified { data, etag } => {
                let merged = data
                    .merged_at
                    .as_deref()
                    .is_some_and(|ts| !ts.trim().is_empty())
                    || data.merged == Some(true);
                let merge_commit_sha = data
                    .merge_commit_sha
                    .map(|sha| sha.trim().to_string())
                    .filter(|sha| !sha.is_empty());

                Ok(ConditionalResponse::Modified {
                    data: GitHubPullData {
                        number: data.number,
                        title: data.title,
                        html_url: data.html_url,
                        state: parse_item_state(&data.state),
                        merged,
                        base_ref: data.base.ref_name,
                        merge_commit_sha,
                    },
                    etag,
                })
            }
        }
    }

    async fn fetch_branch_head(
        &self,
        branch: &str,
        etag: Option<&str>,
    ) -> Result<ConditionalResponse<String>, GitHubError> {
        let url = format!("{}/git/ref/heads/{branch}", self.base_url);
        match self.get_conditional_json::<GitRefWire>(&url, etag).await? {
            ConditionalResponse::NotModified => Ok(ConditionalResponse::NotModified),
            ConditionalResponse::Modified { data, etag } => Ok(ConditionalResponse::Modified {
                data: data.object.sha,
                etag,
            }),
        }
    }

    async fn is_commit_in_branch(
        &self,
        branch: &str,
        commit_sha: &str,
    ) -> Result<bool, GitHubError> {
        let url = format!(
            "{}/compare/{branch}...{commit_sha}?per_page=1&page=2",
            self.base_url
        );
        let compare = self.get_json::<CompareWire>(&url).await?;
        match compare.status.as_str() {
            "behind" | "identical" => Ok(true),
            "ahead" | "diverged" => Ok(false),
            other => Err(GitHubError::Http(format!(
                "unexpected GitHub compare status '{other}'"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::io::Write;
    use std::sync::{Arc, Mutex};

    use axum::extract::{Path, Query, State};
    use axum::http::{HeaderMap as AxumHeaderMap, StatusCode as AxumStatusCode, header};
    use axum::response::{IntoResponse, Response};
    use axum::routing::get;
    use axum::{Json, Router};
    use serde_json::json;
    use tempfile::NamedTempFile;
    use tokio::net::TcpListener;

    use super::*;

    #[derive(Debug, Clone)]
    struct RecordedRequest {
        path: String,
        query: HashMap<String, String>,
        user_agent: Option<String>,
        accept: Option<String>,
        api_version: Option<String>,
        authorization: Option<String>,
        if_none_match: Option<String>,
    }

    #[derive(Default)]
    struct MockServerState {
        requests: Mutex<Vec<RecordedRequest>>,
        expected_token: Option<String>,
    }

    impl MockServerState {
        fn record(
            &self,
            path: String,
            query: HashMap<String, String>,
            headers: &AxumHeaderMap,
        ) -> Result<(), Response> {
            let get_str = |name: &str| {
                headers
                    .get(name)
                    .and_then(|v| v.to_str().ok())
                    .map(ToOwned::to_owned)
            };

            let user_agent = get_str("user-agent");
            let accept = get_str("accept");
            let api_version = get_str("x-github-api-version");
            let authorization = get_str("authorization");
            let if_none_match = get_str("if-none-match");

            self.requests.lock().unwrap().push(RecordedRequest {
                path,
                query,
                user_agent: user_agent.clone(),
                accept: accept.clone(),
                api_version: api_version.clone(),
                authorization: authorization.clone(),
                if_none_match,
            });

            if user_agent.as_deref() != Some("nixpkgs-notifier/0.1.0")
                || accept.as_deref() != Some("application/vnd.github+json")
                || api_version.as_deref() != Some("2022-11-28")
            {
                return Err((
                    AxumStatusCode::BAD_REQUEST,
                    Json(json!({ "message": "missing required GitHub headers" })),
                )
                    .into_response());
            }

            if let Some(expected) = &self.expected_token {
                let expected_header = format!("Bearer {expected}");
                if authorization.as_deref() != Some(expected_header.as_str()) {
                    return Err((
                        AxumStatusCode::UNAUTHORIZED,
                        Json(json!({ "message": "Bad credentials" })),
                    )
                        .into_response());
                }
            }

            Ok(())
        }
    }

    async fn spawn_mock_github(state: Arc<MockServerState>) -> String {
        let app = Router::new()
            .route("/repos/NixOS/nixpkgs/issues/{number}", get(handle_issue))
            .route("/repos/NixOS/nixpkgs/pulls/{number}", get(handle_pull))
            .route(
                "/repos/NixOS/nixpkgs/git/ref/heads/{branch}",
                get(handle_branch_ref),
            )
            .route("/repos/NixOS/nixpkgs/compare/{spec}", get(handle_compare))
            .with_state(state);

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test listener");
        let addr = listener.local_addr().expect("local addr");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        format!("http://{addr}/repos/NixOS/nixpkgs/")
    }

    async fn handle_issue(
        State(state): State<Arc<MockServerState>>,
        Path(number): Path<u64>,
        headers: AxumHeaderMap,
    ) -> Response {
        if let Err(resp) = state.record(
            format!("/repos/NixOS/nixpkgs/issues/{number}"),
            HashMap::new(),
            &headers,
        ) {
            return resp;
        }

        let if_none_match = headers
            .get(header::IF_NONE_MATCH)
            .and_then(|v| v.to_str().ok());

        match number {
            101 => {
                let etag = "W/\"issue-101-etag\"";
                if if_none_match == Some(etag) {
                    return AxumStatusCode::NOT_MODIFIED.into_response();
                }
                (
                    AxumStatusCode::OK,
                    [(header::ETAG, etag)],
                    Json(json!({
                        "number": 101,
                        "title": "Build failure in foo",
                        "html_url": "https://github.com/NixOS/nixpkgs/issues/101",
                        "state": "open"
                    })),
                )
                    .into_response()
            }
            102 => (
                AxumStatusCode::OK,
                [(header::ETAG, "\"pr-as-issue-102\"")],
                Json(json!({
                    "number": 102,
                    "title": "foo: 1.0 -> 1.1",
                    "html_url": "https://github.com/NixOS/nixpkgs/pull/102",
                    "state": "closed",
                    "pull_request": {
                        "url": "https://api.github.com/repos/NixOS/nixpkgs/pulls/102"
                    }
                })),
            )
                .into_response(),
            401 => (
                AxumStatusCode::UNAUTHORIZED,
                Json(json!({ "message": "Bad credentials" })),
            )
                .into_response(),
            403 => (
                AxumStatusCode::FORBIDDEN,
                [("x-ratelimit-remaining", "0")],
                Json(json!({ "message": "Forbidden" })),
            )
                .into_response(),
            4030 => (
                AxumStatusCode::FORBIDDEN,
                [("x-ratelimit-remaining", "42")],
                Json(json!({ "message": "API rate limit exceeded for 127.0.0.1." })),
            )
                .into_response(),
            4031 => (
                AxumStatusCode::FORBIDDEN,
                [("x-ratelimit-remaining", "42")],
                Json(json!({ "message": "Resource not accessible by integration" })),
            )
                .into_response(),
            404 => (
                AxumStatusCode::NOT_FOUND,
                Json(json!({ "message": "Not Found" })),
            )
                .into_response(),
            429 => (
                AxumStatusCode::TOO_MANY_REQUESTS,
                Json(json!({ "message": "You have exceeded a secondary rate limit" })),
            )
                .into_response(),
            500 => (
                AxumStatusCode::INTERNAL_SERVER_ERROR,
                "upstream gateway failure",
            )
                .into_response(),
            _ => (
                AxumStatusCode::NOT_FOUND,
                Json(json!({ "message": "Not Found" })),
            )
                .into_response(),
        }
    }

    async fn handle_pull(
        State(state): State<Arc<MockServerState>>,
        Path(number): Path<u64>,
        headers: AxumHeaderMap,
    ) -> Response {
        if let Err(resp) = state.record(
            format!("/repos/NixOS/nixpkgs/pulls/{number}"),
            HashMap::new(),
            &headers,
        ) {
            return resp;
        }

        let if_none_match = headers
            .get(header::IF_NONE_MATCH)
            .and_then(|v| v.to_str().ok());

        match number {
            201 => (
                AxumStatusCode::OK,
                Json(json!({
                    "number": 201,
                    "title": "bar: init at 2.0",
                    "html_url": "https://github.com/NixOS/nixpkgs/pull/201",
                    "state": "open",
                    "merged": false,
                    "merged_at": null,
                    "base": { "ref": "master" },
                    "merge_commit_sha": null
                })),
            )
                .into_response(),
            202 => (
                AxumStatusCode::OK,
                Json(json!({
                    "number": 202,
                    "title": "bar: abandoned attempt",
                    "html_url": "https://github.com/NixOS/nixpkgs/pull/202",
                    "state": "closed",
                    "merged": false,
                    "merged_at": null,
                    "base": { "ref": "staging" },
                    "merge_commit_sha": "deadbeef"
                })),
            )
                .into_response(),
            203 => {
                let etag = "\"pull-203-etag\"";
                if if_none_match == Some(etag) {
                    return AxumStatusCode::NOT_MODIFIED.into_response();
                }
                (
                    AxumStatusCode::OK,
                    [(header::ETAG, etag)],
                    Json(json!({
                        "number": 203,
                        "title": "baz: 3.1 -> 3.2",
                        "html_url": "https://github.com/NixOS/nixpkgs/pull/203",
                        "state": "closed",
                        "merged_at": "2026-06-01T12:00:00Z",
                        "base": { "ref": "master" },
                        "merge_commit_sha": "abc123def456"
                    })),
                )
                    .into_response()
            }
            _ => (
                AxumStatusCode::NOT_FOUND,
                Json(json!({ "message": "Not Found" })),
            )
                .into_response(),
        }
    }

    async fn handle_branch_ref(
        State(state): State<Arc<MockServerState>>,
        Path(branch): Path<String>,
        headers: AxumHeaderMap,
    ) -> Response {
        if let Err(resp) = state.record(
            format!("/repos/NixOS/nixpkgs/git/ref/heads/{branch}"),
            HashMap::new(),
            &headers,
        ) {
            return resp;
        }

        let if_none_match = headers
            .get(header::IF_NONE_MATCH)
            .and_then(|v| v.to_str().ok());

        match branch.as_str() {
            "nixpkgs-unstable" => {
                let etag = "\"branch-nixpkgs-unstable-v1\"";
                if if_none_match == Some(etag) {
                    return AxumStatusCode::NOT_MODIFIED.into_response();
                }
                (
                    AxumStatusCode::OK,
                    [(header::ETAG, etag)],
                    Json(json!({
                        "ref": "refs/heads/nixpkgs-unstable",
                        "object": {
                            "type": "commit",
                            "sha": "1111222233334444555566667777888899990000"
                        }
                    })),
                )
                    .into_response()
            }
            _ => (
                AxumStatusCode::NOT_FOUND,
                Json(json!({ "message": "Not Found" })),
            )
                .into_response(),
        }
    }

    async fn handle_compare(
        State(state): State<Arc<MockServerState>>,
        Path(spec): Path<String>,
        Query(query): Query<HashMap<String, String>>,
        headers: AxumHeaderMap,
    ) -> Response {
        if let Err(resp) = state.record(
            format!("/repos/NixOS/nixpkgs/compare/{spec}"),
            query.clone(),
            &headers,
        ) {
            return resp;
        }

        if query.get("per_page").map(String::as_str) != Some("1")
            || query.get("page").map(String::as_str) != Some("2")
        {
            return (
                AxumStatusCode::BAD_REQUEST,
                Json(json!({ "message": "expected per_page=1&page=2" })),
            )
                .into_response();
        }

        let status = match spec.as_str() {
            "nixpkgs-unstable...sha-behind" => "behind",
            "nixpkgs-unstable...sha-identical" => "identical",
            "nixpkgs-unstable...sha-ahead" => "ahead",
            "nixpkgs-unstable...sha-diverged" => "diverged",
            "nixpkgs-unstable...sha-unknown" => "mystery",
            _ => {
                return (
                    AxumStatusCode::NOT_FOUND,
                    Json(json!({ "message": "Not Found" })),
                )
                    .into_response();
            }
        };

        (AxumStatusCode::OK, Json(json!({ "status": status }))).into_response()
    }

    #[tokio::test]
    async fn detects_issue_vs_pr_and_handles_conditional_304() {
        let state = Arc::new(MockServerState::default());
        let base_url = spawn_mock_github(Arc::clone(&state)).await;
        let client = GitHubClient::new(base_url, None).unwrap();

        let issue = client.fetch_issue(101, None).await.unwrap();
        assert_eq!(
            issue,
            ConditionalResponse::Modified {
                data: GitHubIssueData {
                    number: 101,
                    title: "Build failure in foo".to_string(),
                    html_url: "https://github.com/NixOS/nixpkgs/issues/101".to_string(),
                    state: ItemState::Open,
                    is_pull_request: false,
                },
                etag: Some("W/\"issue-101-etag\"".to_string()),
            }
        );

        let not_modified = client
            .fetch_issue(101, Some("W/\"issue-101-etag\""))
            .await
            .unwrap();
        assert_eq!(not_modified, ConditionalResponse::NotModified);

        let pr_item = client.fetch_issue(102, None).await.unwrap();
        assert_eq!(
            pr_item,
            ConditionalResponse::Modified {
                data: GitHubIssueData {
                    number: 102,
                    title: "foo: 1.0 -> 1.1".to_string(),
                    html_url: "https://github.com/NixOS/nixpkgs/pull/102".to_string(),
                    state: ItemState::Closed,
                    is_pull_request: true,
                },
                etag: Some("\"pr-as-issue-102\"".to_string()),
            }
        );

        let requests = state.requests.lock().unwrap();
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[0].authorization, None);
        assert_eq!(requests[0].if_none_match, None);
        assert_eq!(
            requests[1].if_none_match.as_deref(),
            Some("W/\"issue-101-etag\"")
        );
    }

    #[tokio::test]
    async fn fetches_pull_details_and_conditional_304() {
        let state = Arc::new(MockServerState::default());
        let base_url = spawn_mock_github(Arc::clone(&state)).await;
        let client = GitHubClient::new(base_url, None).unwrap();

        let open_pr = client.fetch_pull(201, None).await.unwrap();
        assert_eq!(
            open_pr,
            ConditionalResponse::Modified {
                data: GitHubPullData {
                    number: 201,
                    title: "bar: init at 2.0".to_string(),
                    html_url: "https://github.com/NixOS/nixpkgs/pull/201".to_string(),
                    state: ItemState::Open,
                    merged: false,
                    base_ref: "master".to_string(),
                    merge_commit_sha: None,
                },
                etag: None,
            }
        );

        let closed_unmerged = client.fetch_pull(202, None).await.unwrap();
        assert_eq!(
            closed_unmerged,
            ConditionalResponse::Modified {
                data: GitHubPullData {
                    number: 202,
                    title: "bar: abandoned attempt".to_string(),
                    html_url: "https://github.com/NixOS/nixpkgs/pull/202".to_string(),
                    state: ItemState::Closed,
                    merged: false,
                    base_ref: "staging".to_string(),
                    merge_commit_sha: Some("deadbeef".to_string()),
                },
                etag: None,
            }
        );

        let merged_pr = client.fetch_pull(203, None).await.unwrap();
        assert_eq!(
            merged_pr,
            ConditionalResponse::Modified {
                data: GitHubPullData {
                    number: 203,
                    title: "baz: 3.1 -> 3.2".to_string(),
                    html_url: "https://github.com/NixOS/nixpkgs/pull/203".to_string(),
                    state: ItemState::Closed,
                    merged: true,
                    base_ref: "master".to_string(),
                    merge_commit_sha: Some("abc123def456".to_string()),
                },
                etag: Some("\"pull-203-etag\"".to_string()),
            }
        );

        let cached = client
            .fetch_pull(203, Some("\"pull-203-etag\""))
            .await
            .unwrap();
        assert_eq!(cached, ConditionalResponse::NotModified);
    }

    #[tokio::test]
    async fn loads_bearer_token_from_tempfile_and_validates_errors() {
        let mut token_file = NamedTempFile::new().unwrap();
        writeln!(token_file, "  ghp_test_token_98765  ").unwrap();

        let state = Arc::new(MockServerState {
            requests: Mutex::new(Vec::new()),
            expected_token: Some("ghp_test_token_98765".to_string()),
        });
        let base_url = spawn_mock_github(Arc::clone(&state)).await;

        let client =
            GitHubClient::from_token_file(&base_url, Some(token_file.path())).expect("client");
        let resp = client.fetch_issue(101, None).await.unwrap();
        assert!(matches!(resp, ConditionalResponse::Modified { .. }));

        {
            let requests = state.requests.lock().unwrap();
            assert_eq!(requests.len(), 1);
            assert_eq!(
                requests[0].authorization.as_deref(),
                Some("Bearer ghp_test_token_98765")
            );
            assert_eq!(
                requests[0].user_agent.as_deref(),
                Some("nixpkgs-notifier/0.1.0")
            );
            assert_eq!(
                requests[0].accept.as_deref(),
                Some("application/vnd.github+json")
            );
            assert_eq!(requests[0].api_version.as_deref(), Some("2022-11-28"));
            assert_eq!(requests[0].path, "/repos/NixOS/nixpkgs/issues/101");
        }

        // Empty token file returns GitHubError::Http.
        let mut empty_file = NamedTempFile::new().unwrap();
        writeln!(empty_file, "   ").unwrap();
        let empty_err = GitHubClient::from_token_file(&base_url, Some(empty_file.path()));
        assert!(matches!(empty_err, Err(GitHubError::Http(_))));

        // Missing token file returns GitHubError::Http.
        let missing_path = empty_file.path().with_file_name("nonexistent-token-file");
        let missing_err = GitHubClient::from_token_file(&base_url, Some(&missing_path));
        assert!(matches!(missing_err, Err(GitHubError::Http(_))));
    }

    #[tokio::test]
    async fn fetches_branch_head_and_respects_etag() {
        let state = Arc::new(MockServerState::default());
        let base_url = spawn_mock_github(Arc::clone(&state)).await;
        let client = GitHubClient::from_token_file(base_url, None).unwrap();

        let head = client
            .fetch_branch_head("nixpkgs-unstable", None)
            .await
            .unwrap();
        assert_eq!(
            head,
            ConditionalResponse::Modified {
                data: "1111222233334444555566667777888899990000".to_string(),
                etag: Some("\"branch-nixpkgs-unstable-v1\"".to_string()),
            }
        );

        let unchanged = client
            .fetch_branch_head("nixpkgs-unstable", Some("\"branch-nixpkgs-unstable-v1\""))
            .await
            .unwrap();
        assert_eq!(unchanged, ConditionalResponse::NotModified);
    }

    #[tokio::test]
    async fn checks_commit_in_branch_with_lightweight_compare_query() {
        let state = Arc::new(MockServerState::default());
        let base_url = spawn_mock_github(Arc::clone(&state)).await;
        let client = GitHubClient::new(base_url, None).unwrap();

        assert!(
            client
                .is_commit_in_branch("nixpkgs-unstable", "sha-behind")
                .await
                .unwrap()
        );
        assert!(
            client
                .is_commit_in_branch("nixpkgs-unstable", "sha-identical")
                .await
                .unwrap()
        );
        assert!(
            !client
                .is_commit_in_branch("nixpkgs-unstable", "sha-ahead")
                .await
                .unwrap()
        );
        assert!(
            !client
                .is_commit_in_branch("nixpkgs-unstable", "sha-diverged")
                .await
                .unwrap()
        );

        let unexpected = client
            .is_commit_in_branch("nixpkgs-unstable", "sha-unknown")
            .await;
        assert!(matches!(unexpected, Err(GitHubError::Http(_))));

        let requests = state.requests.lock().unwrap();
        assert_eq!(requests.len(), 5);
        for req in requests.iter() {
            assert_eq!(req.query.get("per_page").map(String::as_str), Some("1"));
            assert_eq!(req.query.get("page").map(String::as_str), Some("2"));
        }
    }

    #[tokio::test]
    async fn maps_http_error_statuses_to_github_error_variants() {
        let state = Arc::new(MockServerState::default());
        let base_url = spawn_mock_github(Arc::clone(&state)).await;
        let client = GitHubClient::new(base_url, None).unwrap();

        assert!(matches!(
            client.fetch_issue(404, None).await,
            Err(GitHubError::NotFound(msg)) if msg.contains("Not Found")
        ));
        assert!(matches!(
            client.fetch_issue(401, None).await,
            Err(GitHubError::Unauthorized(msg)) if msg.contains("Bad credentials")
        ));
        assert!(matches!(
            client.fetch_issue(429, None).await,
            Err(GitHubError::RateLimited(msg)) if msg.contains("rate limit")
        ));
        assert!(matches!(
            client.fetch_issue(403, None).await,
            Err(GitHubError::RateLimited(_))
        ));
        assert!(matches!(
            client.fetch_issue(4030, None).await,
            Err(GitHubError::RateLimited(_))
        ));
        assert!(matches!(
            client.fetch_issue(4031, None).await,
            Err(GitHubError::Http(msg)) if msg.contains("HTTP 403")
        ));
        assert!(matches!(
            client.fetch_issue(500, None).await,
            Err(GitHubError::Http(msg)) if msg.contains("HTTP 500")
        ));
    }
}
