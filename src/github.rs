use std::fmt;
use std::path::Path;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::StatusCode;
use reqwest::header::{ACCEPT, ETAG, HeaderMap, HeaderValue, IF_NONE_MATCH};
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::domain::{ItemState, validate_repo_slug};

pub const DEFAULT_GITHUB_API_ROOT: &str = "https://api.github.com";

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
        repo: &str,
        number: u64,
        etag: Option<&str>,
    ) -> Result<ConditionalResponse<GitHubIssueData>, GitHubError>;

    async fn fetch_pull(
        &self,
        repo: &str,
        number: u64,
        etag: Option<&str>,
    ) -> Result<ConditionalResponse<GitHubPullData>, GitHubError>;

    async fn fetch_branch_head(
        &self,
        repo: &str,
        branch: &str,
        etag: Option<&str>,
    ) -> Result<ConditionalResponse<String>, GitHubError>;

    async fn is_commit_in_branch(
        &self,
        repo: &str,
        branch: &str,
        commit_sha: &str,
    ) -> Result<bool, GitHubError>;
}

#[derive(Clone)]
pub struct GitHubClient {
    http: reqwest::Client,
    api_root: String,
    token: Option<String>,
}

impl fmt::Debug for GitHubClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GitHubClient")
            .field("api_root", &self.api_root)
            .field("has_token", &self.token.is_some())
            .finish_non_exhaustive()
    }
}

impl GitHubClient {
    pub fn new(api_root: impl Into<String>, token: Option<String>) -> Result<Self, GitHubError> {
        let api_root = normalize_api_root(&api_root.into())?;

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
            api_root,
            token,
        })
    }

    pub fn from_token_file(
        api_root: impl Into<String>,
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

        Self::new(api_root, token)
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

fn normalize_api_root(raw: &str) -> Result<String, GitHubError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(GitHubError::Http(
            "GitHub API root URL must not be empty".to_string(),
        ));
    }

    let normalized = if let Some((scheme, rest)) = trimmed.split_once("://") {
        if scheme.is_empty() {
            return Err(GitHubError::Http(format!(
                "invalid GitHub API root URL '{raw}'"
            )));
        }
        let (authority, path) = match rest.find('/') {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, ""),
        };
        if authority.is_empty() {
            return Err(GitHubError::Http(format!(
                "invalid GitHub API root URL '{raw}'"
            )));
        }
        let clean_path = strip_legacy_repo_suffix(path);
        format!("{scheme}://{authority}{clean_path}")
    } else {
        let without_slashes = trimmed.trim_end_matches('/');
        let stripped = strip_legacy_repo_suffix(without_slashes);
        if stripped.is_empty() || stripped.ends_with(':') {
            return Err(GitHubError::Http(format!(
                "invalid GitHub API root URL '{raw}'"
            )));
        }
        stripped.to_string()
    };

    Ok(normalized)
}

fn strip_legacy_repo_suffix(path: &str) -> &str {
    let path = path.trim_end_matches('/');
    if let Some((prefix, repo_slug)) = path.rsplit_once("/repos/")
        && !repo_slug.chars().any(char::is_whitespace)
        && validate_repo_slug(repo_slug).is_ok()
    {
        return prefix.trim_end_matches('/');
    }
    path
}

fn validate_repo(repo: &str) -> Result<String, GitHubError> {
    validate_repo_slug(repo).map_err(|err| GitHubError::Http(err.to_string()))
}

fn validate_branch_name(raw: &str) -> Result<&str, GitHubError> {
    let branch = raw.trim();
    if branch.is_empty()
        || branch.contains("..")
        || branch
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return Err(GitHubError::Http(format!("invalid branch name '{raw}'")));
    }
    Ok(branch)
}

fn validate_commit_ref(raw: &str) -> Result<&str, GitHubError> {
    let sha = raw.trim();
    if sha.is_empty() || sha.contains("..") {
        return Err(GitHubError::Http(format!("invalid commit SHA '{raw}'")));
    }
    Ok(sha)
}

/// Percent-encode all bytes outside RFC 3986 unreserved characters (`ALPHA / DIGIT / "-" / "." / "_" / "~"`).
/// Notably encodes `/` as `%2F`, `?` as `%3F`, `#` as `%23`, and `%` as `%25`.
fn percent_encode_component(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
    out
}

fn encode_branch_ref_segments(branch: &str) -> Result<String, GitHubError> {
    let branch = validate_branch_name(branch)?;
    let encoded = branch
        .split('/')
        .map(percent_encode_component)
        .collect::<Vec<_>>()
        .join("/");
    Ok(encoded)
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
        repo: &str,
        number: u64,
        etag: Option<&str>,
    ) -> Result<ConditionalResponse<GitHubIssueData>, GitHubError> {
        let repo = validate_repo(repo)?;
        let url = format!("{}/repos/{repo}/issues/{number}", self.api_root);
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
        repo: &str,
        number: u64,
        etag: Option<&str>,
    ) -> Result<ConditionalResponse<GitHubPullData>, GitHubError> {
        let repo = validate_repo(repo)?;
        let url = format!("{}/repos/{repo}/pulls/{number}", self.api_root);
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
        repo: &str,
        branch: &str,
        etag: Option<&str>,
    ) -> Result<ConditionalResponse<String>, GitHubError> {
        let repo = validate_repo(repo)?;
        let encoded_branch = encode_branch_ref_segments(branch)?;
        let url = format!(
            "{}/repos/{repo}/git/ref/heads/{encoded_branch}",
            self.api_root
        );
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
        repo: &str,
        branch: &str,
        commit_sha: &str,
    ) -> Result<bool, GitHubError> {
        let repo = validate_repo(repo)?;
        let branch = validate_branch_name(branch)?;
        let commit_sha = validate_commit_ref(commit_sha)?;
        let encoded_branch = percent_encode_component(branch);
        let encoded_sha = percent_encode_component(commit_sha);
        let url = format!(
            "{}/repos/{repo}/compare/{encoded_branch}...{encoded_sha}?per_page=1&page=2",
            self.api_root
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

    use axum::extract::{OriginalUri, Path, Query, State};
    use axum::http::{HeaderMap as AxumHeaderMap, StatusCode as AxumStatusCode, header};
    use axum::response::{IntoResponse, Response};
    use axum::routing::get;
    use axum::{Json, Router};
    use serde_json::json;
    use tempfile::NamedTempFile;
    use tokio::net::TcpListener;

    use super::*;

    const NIXPKGS_REPO: &str = "NixOS/nixpkgs";
    const HOME_MANAGER_REPO: &str = "nix-community/home-manager";

    #[derive(Debug, Clone)]
    struct RecordedRequest {
        raw_path: String,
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
            raw_path: String,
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
                raw_path,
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
            .route("/repos/{owner}/{repo}/issues/{number}", get(handle_issue))
            .route("/repos/{owner}/{repo}/pulls/{number}", get(handle_pull))
            .route(
                "/repos/{owner}/{repo}/git/ref/heads/{*branch}",
                get(handle_branch_ref),
            )
            .route("/repos/{owner}/{repo}/compare/{spec}", get(handle_compare))
            .with_state(state);

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test listener");
        let addr = listener.local_addr().expect("local addr");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        format!("http://{addr}")
    }

    async fn handle_issue(
        State(state): State<Arc<MockServerState>>,
        OriginalUri(uri): OriginalUri,
        Path((owner, repo, number)): Path<(String, String, u64)>,
        headers: AxumHeaderMap,
    ) -> Response {
        if let Err(resp) = state.record(uri.path().to_string(), HashMap::new(), &headers) {
            return resp;
        }

        let slug = format!("{owner}/{repo}");
        let if_none_match = headers
            .get(header::IF_NONE_MATCH)
            .and_then(|v| v.to_str().ok());

        match (slug.as_str(), number) {
            (NIXPKGS_REPO, 101) => {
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
            (NIXPKGS_REPO, 102) => (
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
            (HOME_MANAGER_REPO, 501) => {
                let etag = "\"hm-issue-501\"";
                if if_none_match == Some(etag) {
                    return AxumStatusCode::NOT_MODIFIED.into_response();
                }
                (
                    AxumStatusCode::OK,
                    [(header::ETAG, etag)],
                    Json(json!({
                        "number": 501,
                        "title": "waybar: systemd integration broken",
                        "html_url": "https://github.com/nix-community/home-manager/issues/501",
                        "state": "open"
                    })),
                )
                    .into_response()
            }
            (_, 401) => (
                AxumStatusCode::UNAUTHORIZED,
                Json(json!({ "message": "Bad credentials" })),
            )
                .into_response(),
            (_, 403) => (
                AxumStatusCode::FORBIDDEN,
                [("x-ratelimit-remaining", "0")],
                Json(json!({ "message": "Forbidden" })),
            )
                .into_response(),
            (_, 4030) => (
                AxumStatusCode::FORBIDDEN,
                [("x-ratelimit-remaining", "42")],
                Json(json!({ "message": "API rate limit exceeded for 127.0.0.1." })),
            )
                .into_response(),
            (_, 4031) => (
                AxumStatusCode::FORBIDDEN,
                [("x-ratelimit-remaining", "42")],
                Json(json!({ "message": "Resource not accessible by integration" })),
            )
                .into_response(),
            (_, 404) => (
                AxumStatusCode::NOT_FOUND,
                Json(json!({ "message": "Not Found" })),
            )
                .into_response(),
            (_, 429) => (
                AxumStatusCode::TOO_MANY_REQUESTS,
                Json(json!({ "message": "You have exceeded a secondary rate limit" })),
            )
                .into_response(),
            (_, 500) => (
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
        OriginalUri(uri): OriginalUri,
        Path((owner, repo, number)): Path<(String, String, u64)>,
        headers: AxumHeaderMap,
    ) -> Response {
        if let Err(resp) = state.record(uri.path().to_string(), HashMap::new(), &headers) {
            return resp;
        }

        let slug = format!("{owner}/{repo}");
        let if_none_match = headers
            .get(header::IF_NONE_MATCH)
            .and_then(|v| v.to_str().ok());

        match (slug.as_str(), number) {
            (NIXPKGS_REPO, 201) => (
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
            (NIXPKGS_REPO, 202) => (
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
            (NIXPKGS_REPO, 203) => {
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
            (HOME_MANAGER_REPO, 5432) => {
                let etag = "\"hm-pull-5432-etag\"";
                if if_none_match == Some(etag) {
                    return AxumStatusCode::NOT_MODIFIED.into_response();
                }
                (
                    AxumStatusCode::OK,
                    [(header::ETAG, etag)],
                    Json(json!({
                        "number": 5432,
                        "title": "neovim: add lua plugin option",
                        "html_url": "https://github.com/nix-community/home-manager/pull/5432",
                        "state": "closed",
                        "merged": true,
                        "merged_at": "2026-07-10T09:00:00Z",
                        "base": { "ref": "release/2.0" },
                        "merge_commit_sha": "feedfacecafebeef"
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
        OriginalUri(uri): OriginalUri,
        Path((owner, repo, branch)): Path<(String, String, String)>,
        headers: AxumHeaderMap,
    ) -> Response {
        if let Err(resp) = state.record(uri.path().to_string(), HashMap::new(), &headers) {
            return resp;
        }

        let slug = format!("{owner}/{repo}");
        let branch = branch.trim_start_matches('/');
        let if_none_match = headers
            .get(header::IF_NONE_MATCH)
            .and_then(|v| v.to_str().ok());

        match (slug.as_str(), branch) {
            (NIXPKGS_REPO, "nixpkgs-unstable") => {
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
            (HOME_MANAGER_REPO, "release/2.0") => {
                let etag = "\"hm-release-2.0-v1\"";
                if if_none_match == Some(etag) {
                    return AxumStatusCode::NOT_MODIFIED.into_response();
                }
                (
                    AxumStatusCode::OK,
                    [(header::ETAG, etag)],
                    Json(json!({
                        "ref": "refs/heads/release/2.0",
                        "object": {
                            "type": "commit",
                            "sha": "aaaa2222bbbb3333cccc4444dddd5555eeee6666"
                        }
                    })),
                )
                    .into_response()
            }
            (HOME_MANAGER_REPO, "feat/c++#1") => (
                AxumStatusCode::OK,
                [(header::ETAG, "\"hm-feat-cpp-v1\"")],
                Json(json!({
                    "ref": "refs/heads/feat/c++#1",
                    "object": {
                        "type": "commit",
                        "sha": "9999888877776666555544443333222211110000"
                    }
                })),
            )
                .into_response(),
            _ => (
                AxumStatusCode::NOT_FOUND,
                Json(json!({ "message": "Not Found" })),
            )
                .into_response(),
        }
    }

    async fn handle_compare(
        State(state): State<Arc<MockServerState>>,
        OriginalUri(uri): OriginalUri,
        Path((owner, repo, spec)): Path<(String, String, String)>,
        Query(query): Query<HashMap<String, String>>,
        headers: AxumHeaderMap,
    ) -> Response {
        if let Err(resp) = state.record(uri.path().to_string(), query.clone(), &headers) {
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

        let slug = format!("{owner}/{repo}");
        let status = match (slug.as_str(), spec.as_str()) {
            (NIXPKGS_REPO, "nixpkgs-unstable...sha-behind") => "behind",
            (NIXPKGS_REPO, "nixpkgs-unstable...sha-identical") => "identical",
            (NIXPKGS_REPO, "nixpkgs-unstable...sha-ahead") => "ahead",
            (NIXPKGS_REPO, "nixpkgs-unstable...sha-diverged") => "diverged",
            (NIXPKGS_REPO, "nixpkgs-unstable...sha-unknown") => "mystery",
            (HOME_MANAGER_REPO, "release/2.0...sha-behind") => "behind",
            (HOME_MANAGER_REPO, "release/2.0...sha-ahead") => "ahead",
            (HOME_MANAGER_REPO, "feat/c++#1...sha-identical") => "identical",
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

    #[test]
    fn normalizes_api_root_and_strips_legacy_repo_suffixes() {
        let c1 = GitHubClient::new("https://api.github.com/", None).unwrap();
        assert_eq!(c1.api_root, "https://api.github.com");

        let c2 = GitHubClient::new("https://api.github.com/repos/NixOS/nixpkgs", None).unwrap();
        assert_eq!(c2.api_root, "https://api.github.com");

        let c3 =
            GitHubClient::new("  http://127.0.0.1:12345/repos/NixOS/nixpkgs/  ", None).unwrap();
        assert_eq!(c3.api_root, "http://127.0.0.1:12345");

        let c4 = GitHubClient::new(
            "https://ghe.example.com/api/v3/repos/nix-community/home-manager/",
            None,
        )
        .unwrap();
        assert_eq!(c4.api_root, "https://ghe.example.com/api/v3");

        let c5 = GitHubClient::new("https://ghe.example.com/api/v3/", None).unwrap();
        assert_eq!(c5.api_root, "https://ghe.example.com/api/v3");

        assert!(matches!(
            GitHubClient::new("   ", None),
            Err(GitHubError::Http(_))
        ));
        assert!(matches!(
            GitHubClient::new("https://", None),
            Err(GitHubError::Http(_))
        ));
        assert!(matches!(
            GitHubClient::new("https:///", None),
            Err(GitHubError::Http(_))
        ));
        assert!(matches!(
            GitHubClient::new("://api.github.com", None),
            Err(GitHubError::Http(_))
        ));
    }

    #[tokio::test]
    async fn queries_multiple_repositories_and_supports_legacy_repo_scoped_api_root() {
        let state = Arc::new(MockServerState::default());
        let server_root = spawn_mock_github(Arc::clone(&state)).await;

        // Pass a legacy `/repos/NixOS/nixpkgs/` URL and verify the client strips it
        // and successfully queries both `NixOS/nixpkgs` and `nix-community/home-manager`.
        let legacy_url = format!("{server_root}/repos/NixOS/nixpkgs/");
        let client = GitHubClient::new(legacy_url, None).unwrap();
        assert_eq!(client.api_root, server_root);

        let nixpkgs_issue = client.fetch_issue(NIXPKGS_REPO, 101, None).await.unwrap();
        assert_eq!(
            nixpkgs_issue,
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

        let hm_issue = client
            .fetch_issue(HOME_MANAGER_REPO, 501, None)
            .await
            .unwrap();
        assert_eq!(
            hm_issue,
            ConditionalResponse::Modified {
                data: GitHubIssueData {
                    number: 501,
                    title: "waybar: systemd integration broken".to_string(),
                    html_url: "https://github.com/nix-community/home-manager/issues/501"
                        .to_string(),
                    state: ItemState::Open,
                    is_pull_request: false,
                },
                etag: Some("\"hm-issue-501\"".to_string()),
            }
        );

        let hm_pull = client
            .fetch_pull(HOME_MANAGER_REPO, 5432, None)
            .await
            .unwrap();
        assert_eq!(
            hm_pull,
            ConditionalResponse::Modified {
                data: GitHubPullData {
                    number: 5432,
                    title: "neovim: add lua plugin option".to_string(),
                    html_url: "https://github.com/nix-community/home-manager/pull/5432".to_string(),
                    state: ItemState::Closed,
                    merged: true,
                    base_ref: "release/2.0".to_string(),
                    merge_commit_sha: Some("feedfacecafebeef".to_string()),
                },
                etag: Some("\"hm-pull-5432-etag\"".to_string()),
            }
        );

        let requests = state.requests.lock().unwrap();
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[0].raw_path, "/repos/NixOS/nixpkgs/issues/101");
        assert_eq!(
            requests[1].raw_path,
            "/repos/nix-community/home-manager/issues/501"
        );
        assert_eq!(
            requests[2].raw_path,
            "/repos/nix-community/home-manager/pulls/5432"
        );
    }

    #[tokio::test]
    async fn supports_slash_and_special_char_branches_in_ref_and_compare_endpoints() {
        let state = Arc::new(MockServerState::default());
        let server_root = spawn_mock_github(Arc::clone(&state)).await;
        let client = GitHubClient::new(server_root, None).unwrap();

        let head = client
            .fetch_branch_head(HOME_MANAGER_REPO, "release/2.0", None)
            .await
            .unwrap();
        assert_eq!(
            head,
            ConditionalResponse::Modified {
                data: "aaaa2222bbbb3333cccc4444dddd5555eeee6666".to_string(),
                etag: Some("\"hm-release-2.0-v1\"".to_string()),
            }
        );

        let cached_head = client
            .fetch_branch_head(
                HOME_MANAGER_REPO,
                "release/2.0",
                Some("\"hm-release-2.0-v1\""),
            )
            .await
            .unwrap();
        assert_eq!(cached_head, ConditionalResponse::NotModified);

        let special_head = client
            .fetch_branch_head(HOME_MANAGER_REPO, "feat/c++#1", None)
            .await
            .unwrap();
        assert_eq!(
            special_head,
            ConditionalResponse::Modified {
                data: "9999888877776666555544443333222211110000".to_string(),
                etag: Some("\"hm-feat-cpp-v1\"".to_string()),
            }
        );

        assert!(
            client
                .is_commit_in_branch(HOME_MANAGER_REPO, "release/2.0", "sha-behind")
                .await
                .unwrap()
        );
        assert!(
            !client
                .is_commit_in_branch(HOME_MANAGER_REPO, "release/2.0", "sha-ahead")
                .await
                .unwrap()
        );
        assert!(
            client
                .is_commit_in_branch(HOME_MANAGER_REPO, "feat/c++#1", "sha-identical")
                .await
                .unwrap()
        );

        let requests = state.requests.lock().unwrap();
        assert_eq!(requests.len(), 6);
        // `fetch_branch_head` keeps `/` segment separators while percent-encoding special chars per segment.
        assert_eq!(
            requests[0].raw_path,
            "/repos/nix-community/home-manager/git/ref/heads/release/2.0"
        );
        assert_eq!(
            requests[1].raw_path,
            "/repos/nix-community/home-manager/git/ref/heads/release/2.0"
        );
        assert_eq!(
            requests[2].raw_path,
            "/repos/nix-community/home-manager/git/ref/heads/feat/c%2B%2B%231"
        );
        // `is_commit_in_branch` encodes `/` as `%2F` inside `/compare/{basehead}`.
        assert_eq!(
            requests[3].raw_path,
            "/repos/nix-community/home-manager/compare/release%2F2.0...sha-behind"
        );
        assert_eq!(
            requests[4].raw_path,
            "/repos/nix-community/home-manager/compare/release%2F2.0...sha-ahead"
        );
        assert_eq!(
            requests[5].raw_path,
            "/repos/nix-community/home-manager/compare/feat%2Fc%2B%2B%231...sha-identical"
        );
    }

    #[tokio::test]
    async fn validates_repo_slugs_and_branch_names_before_sending_requests() {
        let state = Arc::new(MockServerState::default());
        let server_root = spawn_mock_github(Arc::clone(&state)).await;
        let client = GitHubClient::new(server_root, None).unwrap();

        assert!(matches!(
            client.fetch_issue("not-a-repo", 1, None).await,
            Err(GitHubError::Http(_))
        ));
        assert!(matches!(
            client.fetch_pull("owner/repo/extra", 1, None).await,
            Err(GitHubError::Http(_))
        ));
        assert!(matches!(
            client.fetch_branch_head("../escape", "main", None).await,
            Err(GitHubError::Http(_))
        ));
        assert!(matches!(
            client.fetch_branch_head(NIXPKGS_REPO, "", None).await,
            Err(GitHubError::Http(_))
        ));
        assert!(matches!(
            client
                .fetch_branch_head(NIXPKGS_REPO, "release//2.0", None)
                .await,
            Err(GitHubError::Http(_))
        ));
        assert!(matches!(
            client
                .fetch_branch_head(NIXPKGS_REPO, "release/../main", None)
                .await,
            Err(GitHubError::Http(_))
        ));
        assert!(matches!(
            client.is_commit_in_branch(NIXPKGS_REPO, "main", "").await,
            Err(GitHubError::Http(_))
        ));

        assert!(state.requests.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn detects_issue_vs_pr_and_handles_conditional_304() {
        let state = Arc::new(MockServerState::default());
        let server_root = spawn_mock_github(Arc::clone(&state)).await;
        let client = GitHubClient::new(server_root, None).unwrap();

        let issue = client.fetch_issue(NIXPKGS_REPO, 101, None).await.unwrap();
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
            .fetch_issue(NIXPKGS_REPO, 101, Some("W/\"issue-101-etag\""))
            .await
            .unwrap();
        assert_eq!(not_modified, ConditionalResponse::NotModified);

        let pr_item = client.fetch_issue(NIXPKGS_REPO, 102, None).await.unwrap();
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
        let server_root = spawn_mock_github(Arc::clone(&state)).await;
        let client = GitHubClient::new(server_root, None).unwrap();

        let open_pr = client.fetch_pull(NIXPKGS_REPO, 201, None).await.unwrap();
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

        let closed_unmerged = client.fetch_pull(NIXPKGS_REPO, 202, None).await.unwrap();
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

        let merged_pr = client.fetch_pull(NIXPKGS_REPO, 203, None).await.unwrap();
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
            .fetch_pull(NIXPKGS_REPO, 203, Some("\"pull-203-etag\""))
            .await
            .unwrap();
        assert_eq!(cached, ConditionalResponse::NotModified);
    }

    #[tokio::test]
    async fn loads_bearer_token_from_tempfile_redacts_debug_and_validates_errors() {
        let mut token_file = NamedTempFile::new().unwrap();
        writeln!(token_file, "  ghp_test_token_98765  ").unwrap();

        let state = Arc::new(MockServerState {
            requests: Mutex::new(Vec::new()),
            expected_token: Some("ghp_test_token_98765".to_string()),
        });
        let server_root = spawn_mock_github(Arc::clone(&state)).await;

        let client =
            GitHubClient::from_token_file(&server_root, Some(token_file.path())).expect("client");
        let debug_repr = format!("{client:?}");
        assert!(!debug_repr.contains("ghp_test_token_98765"));
        assert!(debug_repr.contains("has_token: true"));

        let resp = client.fetch_issue(NIXPKGS_REPO, 101, None).await.unwrap();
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
            assert_eq!(requests[0].raw_path, "/repos/NixOS/nixpkgs/issues/101");
        }

        // Empty token string returns GitHubError::Http.
        assert!(matches!(
            GitHubClient::new(&server_root, Some("   ".to_string())),
            Err(GitHubError::Http(_))
        ));

        // Empty token file returns GitHubError::Http.
        let mut empty_file = NamedTempFile::new().unwrap();
        writeln!(empty_file, "   ").unwrap();
        let empty_err = GitHubClient::from_token_file(&server_root, Some(empty_file.path()));
        assert!(matches!(empty_err, Err(GitHubError::Http(_))));

        // Missing token file returns GitHubError::Http.
        let missing_path = empty_file.path().with_file_name("nonexistent-token-file");
        let missing_err = GitHubClient::from_token_file(&server_root, Some(&missing_path));
        assert!(matches!(missing_err, Err(GitHubError::Http(_))));
    }

    #[tokio::test]
    async fn fetches_branch_head_and_respects_etag() {
        let state = Arc::new(MockServerState::default());
        let server_root = spawn_mock_github(Arc::clone(&state)).await;
        let client = GitHubClient::from_token_file(server_root, None).unwrap();

        let head = client
            .fetch_branch_head(NIXPKGS_REPO, "nixpkgs-unstable", None)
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
            .fetch_branch_head(
                NIXPKGS_REPO,
                "nixpkgs-unstable",
                Some("\"branch-nixpkgs-unstable-v1\""),
            )
            .await
            .unwrap();
        assert_eq!(unchanged, ConditionalResponse::NotModified);
    }

    #[tokio::test]
    async fn checks_commit_in_branch_with_lightweight_compare_query() {
        let state = Arc::new(MockServerState::default());
        let server_root = spawn_mock_github(Arc::clone(&state)).await;
        let client = GitHubClient::new(server_root, None).unwrap();

        assert!(
            client
                .is_commit_in_branch(NIXPKGS_REPO, "nixpkgs-unstable", "sha-behind")
                .await
                .unwrap()
        );
        assert!(
            client
                .is_commit_in_branch(NIXPKGS_REPO, "nixpkgs-unstable", "sha-identical")
                .await
                .unwrap()
        );
        assert!(
            !client
                .is_commit_in_branch(NIXPKGS_REPO, "nixpkgs-unstable", "sha-ahead")
                .await
                .unwrap()
        );
        assert!(
            !client
                .is_commit_in_branch(NIXPKGS_REPO, "nixpkgs-unstable", "sha-diverged")
                .await
                .unwrap()
        );

        let unexpected = client
            .is_commit_in_branch(NIXPKGS_REPO, "nixpkgs-unstable", "sha-unknown")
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
        let server_root = spawn_mock_github(Arc::clone(&state)).await;
        let client = GitHubClient::new(server_root, None).unwrap();

        assert!(matches!(
            client.fetch_issue(NIXPKGS_REPO, 404, None).await,
            Err(GitHubError::NotFound(msg)) if msg.contains("Not Found")
        ));
        assert!(matches!(
            client.fetch_issue(NIXPKGS_REPO, 401, None).await,
            Err(GitHubError::Unauthorized(msg)) if msg.contains("Bad credentials")
        ));
        assert!(matches!(
            client.fetch_issue(NIXPKGS_REPO, 429, None).await,
            Err(GitHubError::RateLimited(msg)) if msg.contains("rate limit")
        ));
        assert!(matches!(
            client.fetch_issue(NIXPKGS_REPO, 403, None).await,
            Err(GitHubError::RateLimited(_))
        ));
        assert!(matches!(
            client.fetch_issue(NIXPKGS_REPO, 4030, None).await,
            Err(GitHubError::RateLimited(_))
        ));
        assert!(matches!(
            client.fetch_issue(NIXPKGS_REPO, 4031, None).await,
            Err(GitHubError::Http(msg)) if msg.contains("HTTP 403")
        ));
        assert!(matches!(
            client.fetch_issue(NIXPKGS_REPO, 500, None).await,
            Err(GitHubError::Http(msg)) if msg.contains("HTTP 500")
        ));
    }
}
