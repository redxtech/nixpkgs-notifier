use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use nixpkgs_notifier::api;
use nixpkgs_notifier::cli::{self, Commands};
use nixpkgs_notifier::config::{
    AppConfig, CliServeOverrides, FileConfig, resolve_client_api_url_with_env,
    resolve_client_connection_with_env,
};
use nixpkgs_notifier::db::Database;
use nixpkgs_notifier::domain::{
    DEFAULT_REPO, DeliveryStatus, ItemStatusFilter, Milestone, PublicConfigResponse, TrackingStatus,
};
use nixpkgs_notifier::github::{GitHubApi, GitHubClient};
use nixpkgs_notifier::notifier::{DiscordWebhookNotifier, Notifier};
use nixpkgs_notifier::poller::{PollCycleReport, Poller};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;

const TEST_GITHUB_TOKEN: &str = "ghp_e2e_test_secret_token";

#[derive(Debug, Clone)]
struct MockPull {
    repo: String,
    number: u64,
    title: String,
    state: String,
    merged: bool,
    merged_at: Option<String>,
    base_ref: String,
    merge_commit_sha: Option<String>,
    version: u64,
}

impl MockPull {
    fn open(repo: &str, number: u64, title: &str, base_ref: &str) -> Self {
        Self {
            repo: repo.to_string(),
            number,
            title: title.to_string(),
            state: "open".to_string(),
            merged: false,
            merged_at: None,
            base_ref: base_ref.to_string(),
            merge_commit_sha: None,
            version: 1,
        }
    }

    fn merged(
        repo: &str,
        number: u64,
        title: &str,
        base_ref: &str,
        merge_commit_sha: &str,
    ) -> Self {
        Self {
            repo: repo.to_string(),
            number,
            title: title.to_string(),
            state: "closed".to_string(),
            merged: true,
            merged_at: Some("2026-06-01T10:00:00Z".to_string()),
            base_ref: base_ref.to_string(),
            merge_commit_sha: Some(merge_commit_sha.to_string()),
            version: 1,
        }
    }

    fn html_url(&self) -> String {
        format!("https://github.com/{}/pull/{}", self.repo, self.number)
    }

    fn etag(&self) -> String {
        format!(
            "\"pull-{}-{}-v{}\"",
            self.repo.to_ascii_lowercase(),
            self.number,
            self.version
        )
    }
}

#[derive(Debug, Clone)]
struct MockIssue {
    repo: String,
    number: u64,
    title: String,
    state: String,
    version: u64,
}

impl MockIssue {
    fn open(repo: &str, number: u64, title: &str) -> Self {
        Self {
            repo: repo.to_string(),
            number,
            title: title.to_string(),
            state: "open".to_string(),
            version: 1,
        }
    }

    fn html_url(&self) -> String {
        format!("https://github.com/{}/issues/{}", self.repo, self.number)
    }

    fn etag(&self) -> String {
        format!(
            "\"issue-{}-{}-v{}\"",
            self.repo.to_ascii_lowercase(),
            self.number,
            self.version
        )
    }
}

#[derive(Debug, Clone)]
struct MockBranch {
    head_sha: String,
    version: u64,
}

impl MockBranch {
    fn new(head_sha: &str) -> Self {
        Self {
            head_sha: head_sha.to_string(),
            version: 1,
        }
    }

    fn etag(&self, repo_key: &str, branch: &str) -> String {
        format!("\"branch-{repo_key}-{branch}-v{}\"", self.version)
    }
}

#[derive(Debug)]
struct MockGitHubState {
    expected_token: String,
    pulls: HashMap<(String, u64), MockPull>,
    issues: HashMap<(String, u64), MockIssue>,
    branches: HashMap<(String, String), MockBranch>,
    compare_status: HashMap<(String, String, String), String>,
    not_modified_hits: usize,
    branch_api_calls: HashMap<String, usize>,
}

impl MockGitHubState {
    fn new(expected_token: &str) -> Self {
        let mut state = Self {
            expected_token: expected_token.to_string(),
            pulls: HashMap::new(),
            issues: HashMap::new(),
            branches: HashMap::new(),
            compare_status: HashMap::new(),
            not_modified_hits: 0,
            branch_api_calls: HashMap::new(),
        };
        state.set_branch(DEFAULT_REPO, "nixpkgs-unstable", "head-nixpkgs-unstable-v1");
        state.set_branch(DEFAULT_REPO, "nixos-unstable", "head-nixos-unstable-v1");
        state
    }

    fn insert_pull(&mut self, pull: MockPull) {
        let key = (pull.repo.to_ascii_lowercase(), pull.number);
        self.pulls.insert(key, pull);
    }

    fn insert_issue(&mut self, issue: MockIssue) {
        let key = (issue.repo.to_ascii_lowercase(), issue.number);
        self.issues.insert(key, issue);
    }

    fn set_branch(&mut self, repo: &str, branch: &str, head_sha: &str) {
        self.branches.insert(
            (repo.to_ascii_lowercase(), branch.to_string()),
            MockBranch::new(head_sha),
        );
    }

    fn advance_branch(&mut self, repo: &str, branch: &str, new_head_sha: &str) {
        let entry = self
            .branches
            .entry((repo.to_ascii_lowercase(), branch.to_string()))
            .or_insert_with(|| MockBranch::new(new_head_sha));
        entry.head_sha = new_head_sha.to_string();
        entry.version += 1;
    }

    fn set_compare(&mut self, repo: &str, branch: &str, commit_sha: &str, status: &str) {
        self.compare_status.insert(
            (
                repo.to_ascii_lowercase(),
                branch.to_string(),
                commit_sha.to_string(),
            ),
            status.to_string(),
        );
    }

    fn merge_pull(&mut self, repo: &str, number: u64, merge_commit_sha: &str) {
        let key = (repo.to_ascii_lowercase(), number);
        let pull = self
            .pulls
            .get_mut(&key)
            .unwrap_or_else(|| panic!("mock PR {repo}#{number} does not exist"));
        pull.state = "closed".to_string();
        pull.merged = true;
        pull.merged_at = Some("2026-06-02T14:30:00Z".to_string());
        pull.merge_commit_sha = Some(merge_commit_sha.to_string());
        pull.version += 1;
    }

    fn close_pull_unmerged(&mut self, repo: &str, number: u64) {
        let key = (repo.to_ascii_lowercase(), number);
        let pull = self
            .pulls
            .get_mut(&key)
            .unwrap_or_else(|| panic!("mock PR {repo}#{number} does not exist"));
        pull.state = "closed".to_string();
        pull.merged = false;
        pull.merged_at = None;
        pull.merge_commit_sha = None;
        pull.version += 1;
    }

    fn close_issue(&mut self, repo: &str, number: u64) {
        let key = (repo.to_ascii_lowercase(), number);
        let issue = self
            .issues
            .get_mut(&key)
            .unwrap_or_else(|| panic!("mock issue {repo}#{number} does not exist"));
        issue.state = "closed".to_string();
        issue.version += 1;
    }

    fn branch_api_calls_for_repo(&self, repo: &str) -> usize {
        self.branch_api_calls
            .get(&repo.to_ascii_lowercase())
            .copied()
            .unwrap_or(0)
    }
}

fn verify_github_headers(headers: &HeaderMap, expected_token: &str) -> Result<(), Response> {
    let header_str = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());

    let valid_ua = header_str("user-agent").is_some_and(|ua| ua.starts_with("nixpkgs-notifier/"));
    let valid_accept = header_str("accept") == Some("application/vnd.github+json");
    let valid_version = header_str("x-github-api-version") == Some("2022-11-28");

    if !valid_ua || !valid_accept || !valid_version {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "message": "missing or invalid GitHub API headers" })),
        )
            .into_response());
    }

    let expected_auth = format!("Bearer {expected_token}");
    if header_str("authorization") != Some(expected_auth.as_str()) {
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({ "message": "Bad credentials" })),
        )
            .into_response());
    }

    Ok(())
}

async fn handle_github_issue(
    State(state): State<Arc<Mutex<MockGitHubState>>>,
    AxumPath((owner, repo, number)): AxumPath<(String, String, u64)>,
    headers: HeaderMap,
) -> Response {
    let mut guard = state.lock().unwrap();
    if let Err(resp) = verify_github_headers(&headers, &guard.expected_token) {
        return resp;
    }

    let repo_key = format!("{owner}/{repo}").to_ascii_lowercase();
    let if_none_match = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok());

    if let Some(issue) = guard.issues.get(&(repo_key.clone(), number)).cloned() {
        let etag = issue.etag();
        if if_none_match == Some(etag.as_str()) {
            guard.not_modified_hits += 1;
            return StatusCode::NOT_MODIFIED.into_response();
        }
        return (
            StatusCode::OK,
            [(header::ETAG, etag)],
            Json(json!({
                "number": issue.number,
                "title": issue.title,
                "html_url": issue.html_url(),
                "state": issue.state,
            })),
        )
            .into_response();
    }

    if let Some(pull) = guard.pulls.get(&(repo_key, number)).cloned() {
        let etag = pull.etag();
        if if_none_match == Some(etag.as_str()) {
            guard.not_modified_hits += 1;
            return StatusCode::NOT_MODIFIED.into_response();
        }
        return (
            StatusCode::OK,
            [(header::ETAG, etag)],
            Json(json!({
                "number": pull.number,
                "title": pull.title,
                "html_url": pull.html_url(),
                "state": pull.state,
                "pull_request": {
                    "url": format!("https://api.github.com/repos/{}/pulls/{}", pull.repo, pull.number)
                }
            })),
        )
            .into_response();
    }

    (
        StatusCode::NOT_FOUND,
        Json(json!({ "message": "Not Found" })),
    )
        .into_response()
}

async fn handle_github_pull(
    State(state): State<Arc<Mutex<MockGitHubState>>>,
    AxumPath((owner, repo, number)): AxumPath<(String, String, u64)>,
    headers: HeaderMap,
) -> Response {
    let mut guard = state.lock().unwrap();
    if let Err(resp) = verify_github_headers(&headers, &guard.expected_token) {
        return resp;
    }

    let repo_key = format!("{owner}/{repo}").to_ascii_lowercase();
    let if_none_match = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok());

    if let Some(pull) = guard.pulls.get(&(repo_key, number)).cloned() {
        let etag = pull.etag();
        if if_none_match == Some(etag.as_str()) {
            guard.not_modified_hits += 1;
            return StatusCode::NOT_MODIFIED.into_response();
        }
        return (
            StatusCode::OK,
            [(header::ETAG, etag)],
            Json(json!({
                "number": pull.number,
                "title": pull.title,
                "html_url": pull.html_url(),
                "state": pull.state,
                "merged": pull.merged,
                "merged_at": pull.merged_at,
                "base": { "ref": pull.base_ref },
                "merge_commit_sha": pull.merge_commit_sha,
            })),
        )
            .into_response();
    }

    (
        StatusCode::NOT_FOUND,
        Json(json!({ "message": "Not Found" })),
    )
        .into_response()
}

async fn handle_github_branch_ref(
    State(state): State<Arc<Mutex<MockGitHubState>>>,
    AxumPath((owner, repo, branch)): AxumPath<(String, String, String)>,
    headers: HeaderMap,
) -> Response {
    let mut guard = state.lock().unwrap();
    if let Err(resp) = verify_github_headers(&headers, &guard.expected_token) {
        return resp;
    }

    let repo_key = format!("{owner}/{repo}").to_ascii_lowercase();
    let branch = branch.trim_start_matches('/').to_string();
    *guard.branch_api_calls.entry(repo_key.clone()).or_insert(0) += 1;

    let if_none_match = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok());

    if let Some(branch_state) = guard
        .branches
        .get(&(repo_key.clone(), branch.clone()))
        .cloned()
    {
        let etag = branch_state.etag(&repo_key, &branch);
        if if_none_match == Some(etag.as_str()) {
            guard.not_modified_hits += 1;
            return StatusCode::NOT_MODIFIED.into_response();
        }
        return (
            StatusCode::OK,
            [(header::ETAG, etag)],
            Json(json!({
                "ref": format!("refs/heads/{branch}"),
                "object": {
                    "type": "commit",
                    "sha": branch_state.head_sha,
                }
            })),
        )
            .into_response();
    }

    (
        StatusCode::NOT_FOUND,
        Json(json!({ "message": "Not Found" })),
    )
        .into_response()
}

async fn handle_github_compare(
    State(state): State<Arc<Mutex<MockGitHubState>>>,
    AxumPath((owner, repo, spec)): AxumPath<(String, String, String)>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let mut guard = state.lock().unwrap();
    if let Err(resp) = verify_github_headers(&headers, &guard.expected_token) {
        return resp;
    }

    let repo_key = format!("{owner}/{repo}").to_ascii_lowercase();
    *guard.branch_api_calls.entry(repo_key.clone()).or_insert(0) += 1;

    if query.get("per_page").map(String::as_str) != Some("1")
        || query.get("page").map(String::as_str) != Some("2")
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "message": "expected query per_page=1&page=2" })),
        )
            .into_response();
    }

    let Some((branch, commit_sha)) = spec.split_once("...") else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "message": "invalid compare spec" })),
        )
            .into_response();
    };

    let status = guard
        .compare_status
        .get(&(repo_key, branch.to_string(), commit_sha.to_string()))
        .map(String::as_str)
        .unwrap_or("diverged");

    (StatusCode::OK, Json(json!({ "status": status }))).into_response()
}

#[derive(Debug, Default)]
struct MockDiscordState {
    delivered_payloads: Vec<Value>,
    total_requests: usize,
    remaining_429_responses: usize,
}

async fn handle_discord_webhook(
    State(state): State<Arc<Mutex<MockDiscordState>>>,
    Json(payload): Json<Value>,
) -> Response {
    let mut guard = state.lock().unwrap();
    guard.total_requests += 1;

    if guard.remaining_429_responses > 0 {
        guard.remaining_429_responses -= 1;
        let mut headers = HeaderMap::new();
        headers.insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
        return (
            StatusCode::TOO_MANY_REQUESTS,
            headers,
            Json(json!({
                "message": "You are being rate limited.",
                "retry_after": 1,
                "global": false
            })),
        )
            .into_response();
    }

    guard.delivered_payloads.push(payload);
    StatusCode::NO_CONTENT.into_response()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedEmbed {
    title: String,
    url: String,
    description: String,
    color: u64,
    repository: String,
    kind: String,
    milestone: String,
    tracker: Option<String>,
    raw_json: String,
}

fn extract_embed(payload: &Value) -> ParsedEmbed {
    let raw_json = serde_json::to_string(payload).expect("serialize Discord payload");
    let embeds = payload["embeds"]
        .as_array()
        .expect("Discord payload must contain embeds array");
    assert_eq!(embeds.len(), 1, "expected single embed per notification");
    let embed = &embeds[0];

    let fields = embed["fields"]
        .as_array()
        .expect("embed must contain fields array");

    let mut repository = None;
    let mut kind = None;
    let mut milestone = None;
    let mut tracker = None;
    for field in fields {
        let name = field["name"].as_str().expect("field name must be string");
        let val = field["value"].as_str().expect("field value must be string");
        match name {
            "Repository" => repository = Some(val.to_string()),
            "Kind" => kind = Some(val.to_string()),
            "Milestone" => milestone = Some(val.to_string()),
            "Tracker" => tracker = Some(val.to_string()),
            other => panic!("unexpected Discord embed field '{other}'"),
        }
    }

    ParsedEmbed {
        title: embed["title"]
            .as_str()
            .expect("embed title must be string")
            .to_string(),
        url: embed["url"]
            .as_str()
            .expect("embed url must be string")
            .to_string(),
        description: embed["description"]
            .as_str()
            .expect("embed description must be string")
            .to_string(),
        color: embed["color"].as_u64().expect("embed color must be u64"),
        repository: repository.expect("Repository field required"),
        kind: kind.expect("Kind field required"),
        milestone: milestone.expect("Milestone field required"),
        tracker,
        raw_json,
    }
}

struct E2eHarness {
    _temp_dir: TempDir,
    config_path: Option<PathBuf>,
    github_state: Arc<Mutex<MockGitHubState>>,
    discord_state: Arc<Mutex<MockDiscordState>>,
    poller: Arc<Poller>,
    daemon_url: String,
    github_task: JoinHandle<()>,
    discord_task: JoinHandle<()>,
    daemon_task: JoinHandle<()>,
}

impl Drop for E2eHarness {
    fn drop(&mut self) {
        self.daemon_task.abort();
        self.discord_task.abort();
        self.github_task.abort();
    }
}

impl E2eHarness {
    async fn start(initial_github: MockGitHubState, initial_429s: usize) -> Self {
        Self::start_internal(initial_github, initial_429s, None).await
    }

    async fn start_with_toml(
        initial_github: MockGitHubState,
        initial_429s: usize,
        extra_toml: &str,
    ) -> Self {
        Self::start_internal(initial_github, initial_429s, Some(extra_toml)).await
    }

    async fn start_internal(
        initial_github: MockGitHubState,
        initial_429s: usize,
        extra_toml: Option<&str>,
    ) -> Self {
        let temp_dir = tempfile::tempdir().expect("create temporary test directory");

        // 1. Real local TCP Mock GitHub API server with multi-repo v2 endpoints.
        let github_state = Arc::new(Mutex::new(initial_github));
        let github_router = Router::new()
            .route(
                "/repos/{owner}/{repo}/issues/{number}",
                get(handle_github_issue),
            )
            .route(
                "/repos/{owner}/{repo}/pulls/{number}",
                get(handle_github_pull),
            )
            .route(
                "/repos/{owner}/{repo}/git/ref/heads/{*branch}",
                get(handle_github_branch_ref),
            )
            .route(
                "/repos/{owner}/{repo}/compare/{spec}",
                get(handle_github_compare),
            )
            .with_state(Arc::clone(&github_state));

        let github_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock GitHub listener");
        let github_addr = github_listener.local_addr().expect("GitHub local addr");
        let github_task = tokio::spawn(async move {
            let _ = axum::serve(github_listener, github_router).await;
        });
        let github_base_url = format!("http://{github_addr}");

        // 2. Real local TCP Mock Discord Webhook server.
        let discord_state = Arc::new(Mutex::new(MockDiscordState {
            delivered_payloads: Vec::new(),
            total_requests: 0,
            remaining_429_responses: initial_429s,
        }));
        let discord_router = Router::new()
            .route("/webhook", post(handle_discord_webhook))
            .with_state(Arc::clone(&discord_state));

        let discord_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock Discord listener");
        let discord_addr = discord_listener.local_addr().expect("Discord local addr");
        let discord_task = tokio::spawn(async move {
            let _ = axum::serve(discord_listener, discord_router).await;
        });
        let discord_webhook_url = format!("http://{discord_addr}/webhook");

        // 3. Bind daemon TCP socket up front so TOML `listen` matches the real socket address.
        let daemon_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind daemon HTTP listener");
        let daemon_addr = daemon_listener.local_addr().expect("daemon local addr");
        let daemon_url = format!("http://{daemon_addr}");

        // 4. Write secret files, resolve AppConfig (either zero-config or from real TOML file),
        //    and initialize SQLite DB, GitHubClient, DiscordWebhookNotifier, Poller, and Axum daemon.
        let db_path = temp_dir.path().join("state.db");

        let (app_config, config_path) = if let Some(extra) = extra_toml {
            let toml_path = temp_dir.path().join("config.toml");
            let full_toml = format!(
                "listen = '{daemon_addr}'\n\
                 db_path = '{}'\n\
                 discord_webhook_url = '{discord_webhook_url}'\n\
                 github_token = '{TEST_GITHUB_TOKEN}'\n\
                 {extra}\n",
                db_path.display(),
            );
            fs::write(&toml_path, full_toml).expect("write temporary TOML config file");

            let parsed_file =
                FileConfig::load_from_path(&toml_path).expect("FileConfig::load_from_path");
            assert_eq!(
                parsed_file.listen.as_deref(),
                Some(daemon_addr.to_string().as_str())
            );

            let cfg = AppConfig::resolve_with_env(
                CliServeOverrides {
                    config_file: Some(toml_path.clone()),
                    ..Default::default()
                },
                |_| None,
            )
            .expect("resolve AppConfig from TOML file");
            (cfg, Some(toml_path))
        } else {
            let cfg = AppConfig::resolve_with_env(
                CliServeOverrides {
                    listen: Some(daemon_addr.to_string()),
                    db_path: Some(db_path.clone()),
                    discord_webhook_url: Some(discord_webhook_url),
                    github_token: Some(TEST_GITHUB_TOKEN.to_string()),
                    ..Default::default()
                },
                |_| None,
            )
            .expect("resolve default zero-config AppConfig");
            (cfg, None)
        };

        let db = Database::open(&app_config.db_path).expect("open tempfile SQLite database");
        let github_token = app_config
            .load_github_token()
            .expect("load GitHub token from AppConfig");
        let github_client =
            GitHubClient::new(&github_base_url, github_token).expect("build GitHubClient");
        let resolved_webhook_url = app_config
            .load_discord_webhook_url()
            .expect("load Discord webhook URL from AppConfig");
        let discord_notifier = DiscordWebhookNotifier::new(resolved_webhook_url)
            .expect("build DiscordWebhookNotifier");

        let api_key = app_config
            .load_api_key()
            .expect("load API key from AppConfig");
        let github: Arc<dyn GitHubApi> = Arc::new(github_client);
        let notifier: Arc<dyn Notifier> = Arc::new(discord_notifier);
        let poller = Arc::new(Poller::new(db, github, notifier, Arc::new(app_config)));

        let daemon_router = api::build_router_with_api_key(Arc::<Poller>::clone(&poller), api_key);
        let daemon_task = tokio::spawn(async move {
            let _ = axum::serve(daemon_listener, daemon_router).await;
        });

        Self {
            _temp_dir: temp_dir,
            config_path,
            github_state,
            discord_state,
            poller,
            daemon_url,
            github_task,
            discord_task,
            daemon_task,
        }
    }

    fn config_path(&self) -> &Path {
        self.config_path
            .as_deref()
            .expect("harness was started with a TOML config file")
    }

    async fn run_cli(&self, command: Commands) -> String {
        self.try_run_cli_with_auth(None, command)
            .await
            .unwrap_or_else(|err| panic!("CLI command failed: {err}"))
    }

    async fn try_run_cli_with_auth(
        &self,
        api_key: Option<&str>,
        command: Commands,
    ) -> anyhow::Result<String> {
        let mut out = Vec::new();
        cli::run_client_command_with_auth(&self.daemon_url, api_key, &command, &mut out).await?;
        Ok(String::from_utf8(out).expect("CLI output must be valid UTF-8"))
    }

    fn delivered_embeds(&self) -> Vec<ParsedEmbed> {
        let guard = self.discord_state.lock().unwrap();
        guard.delivered_payloads.iter().map(extract_embed).collect()
    }

    fn discord_request_count(&self) -> usize {
        self.discord_state.lock().unwrap().total_requests
    }
}

#[tokio::test]
async fn e2e_full_lifecycle_seed_cli_poll_dispatch_events_and_remove() {
    let mut initial_github = MockGitHubState::new(TEST_GITHUB_TOKEN);

    // NixOS/nixpkgs#100: already merged into master, already in nixpkgs-unstable, NOT yet in nixos-unstable.
    initial_github.insert_pull(MockPull::merged(
        DEFAULT_REPO,
        100,
        "ripgrep: 14.1.0 -> 14.1.1",
        "master",
        "sha100",
    ));
    initial_github.set_compare(DEFAULT_REPO, "nixpkgs-unstable", "sha100", "behind");
    initial_github.set_compare(DEFAULT_REPO, "nixos-unstable", "sha100", "diverged");

    // NixOS/nixpkgs#101: open PR targeting master.
    initial_github.insert_pull(MockPull::open(
        DEFAULT_REPO,
        101,
        "bat: 0.24.0 -> 0.25.0",
        "master",
    ));
    initial_github.set_compare(DEFAULT_REPO, "nixpkgs-unstable", "sha101", "diverged");
    initial_github.set_compare(DEFAULT_REPO, "nixos-unstable", "sha101", "diverged");

    // NixOS/nixpkgs#102: open issue.
    initial_github.insert_issue(MockIssue::open(
        DEFAULT_REPO,
        102,
        "nixos/systemd: unit ordering regression",
    ));

    let harness = E2eHarness::start(initial_github, 0).await;

    // Verify daemon health and zero-config GET /api/v1/config over TCP.
    let health_resp: Value = reqwest::get(format!("{}/api/v1/health", harness.daemon_url))
        .await
        .expect("call daemon health endpoint")
        .json()
        .await
        .expect("decode daemon health JSON");
    assert_eq!(health_resp, json!({ "status": "ok" }));

    let public_cfg: PublicConfigResponse =
        reqwest::get(format!("{}/api/v1/config", harness.daemon_url))
            .await
            .expect("call GET /api/v1/config")
            .json()
            .await
            .expect("decode PublicConfigResponse");
    assert_eq!(public_cfg.default_repo, "NixOS/nixpkgs");
    assert_eq!(
        public_cfg.default_rule.branches,
        vec!["nixpkgs-unstable", "nixos-unstable"]
    );
    assert!(public_cfg.repos.is_empty());

    // -------------------------------------------------------------------------
    // 1. Seed + CLI Add (sends item_added notifications by default, never baseline milestones)
    // -------------------------------------------------------------------------
    let seeded = api::seed_configured_items(harness.poller.as_ref(), &[String::from("100")]).await;
    assert_eq!(seeded, 1);
    assert_eq!(
        harness.discord_request_count(),
        1,
        "seeding a new item must send only the item_added webhook and no baseline milestones"
    );

    let add_pr_output = harness
        .run_cli(Commands::Add {
            input: "#101".into(),
        })
        .await;
    assert!(
        add_pr_output.contains("Watching NixOS/nixpkgs#101 (pr): bat: 0.24.0 -> 0.25.0"),
        "unexpected add PR output:\n{add_pr_output}"
    );
    assert!(
        add_pr_output.contains("Status: active (state: open, base: master)"),
        "unexpected add PR status line:\n{add_pr_output}"
    );
    assert!(
        add_pr_output.contains("Target branches: nixpkgs-unstable, nixos-unstable"),
        "expected nixpkgs target branches:\n{add_pr_output}"
    );

    let add_issue_output = harness
        .run_cli(Commands::Add {
            input: "https://github.com/NixOS/nixpkgs/issues/102".into(),
        })
        .await;
    assert!(
        add_issue_output.contains(
            "Watching NixOS/nixpkgs#102 (issue): nixos/systemd: unit ordering regression"
        ),
        "unexpected add issue output:\n{add_issue_output}"
    );
    assert!(
        add_issue_output.contains("Status: active (state: open)"),
        "unexpected add issue status line:\n{add_issue_output}"
    );

    assert_eq!(
        harness.discord_request_count(),
        3,
        "adding 3 new items must send 3 item_added webhooks by default"
    );
    let added_embeds = harness.delivered_embeds();
    assert_eq!(added_embeds.len(), 3);
    assert!(added_embeds.iter().all(|e| e.milestone == "item_added"));
    assert!(added_embeds.iter().all(|e| e.color == 0x58A6FF));

    let active_list = harness
        .run_cli(Commands::List {
            status: ItemStatusFilter::Active,
            repo: None,
        })
        .await;
    assert!(
        active_list.contains("NixOS/nixpkgs#100"),
        "missing NixOS/nixpkgs#100:\n{active_list}"
    );
    assert!(
        active_list.contains("NixOS/nixpkgs#101"),
        "missing NixOS/nixpkgs#101:\n{active_list}"
    );
    assert!(
        active_list.contains("NixOS/nixpkgs#102"),
        "missing NixOS/nixpkgs#102:\n{active_list}"
    );
    assert!(
        active_list.contains("pr_merged,branch:nixpkgs-unstable"),
        "expected #100 baseline milestones in active list:\n{active_list}"
    );

    // -------------------------------------------------------------------------
    // 2. Poll Transitions + Discord Webhook Dispatch
    // -------------------------------------------------------------------------
    {
        let mut gh = harness.github_state.lock().unwrap();
        gh.advance_branch(DEFAULT_REPO, "nixos-unstable", "head-nixos-unstable-v2");
        gh.set_compare(DEFAULT_REPO, "nixos-unstable", "sha100", "behind");
        gh.merge_pull(DEFAULT_REPO, 101, "sha101");
        gh.close_issue(DEFAULT_REPO, 102);
    }

    let report = harness
        .poller
        .poll_cycle()
        .await
        .expect("poll_cycle should succeed");
    assert_eq!(report.notifications_sent, 3);
    assert_eq!(report.notifications_retried, 0);

    let embeds = harness.delivered_embeds();
    assert_eq!(
        embeds.len(),
        6,
        "expected 3 item_added + 3 transition Discord webhook embeds, got: {embeds:?}"
    );

    let embed_100 = embeds
        .iter()
        .find(|e| {
            e.url == "https://github.com/NixOS/nixpkgs/pull/100"
                && e.milestone == "branch:nixos-unstable"
        })
        .expect("missing Discord embed for PR #100 branch:nixos-unstable");
    assert_eq!(
        embed_100.title,
        "NixOS/nixpkgs#100: ripgrep: 14.1.0 -> 14.1.1"
    );
    assert_eq!(embed_100.repository, "NixOS/nixpkgs");
    assert_eq!(embed_100.kind, "PR");
    assert_eq!(embed_100.milestone, "branch:nixos-unstable");
    assert_eq!(embed_100.color, 0x238636);
    assert_eq!(
        embed_100.tracker.as_deref(),
        Some("[nixpk.gs PR tracker](https://nixpk.gs/pr-tracker.html?pr=100)")
    );
    assert!(
        embed_100.description.contains("Landed in nixos-unstable"),
        "unexpected #100 description: {}",
        embed_100.description
    );

    let embed_101 = embeds
        .iter()
        .find(|e| {
            e.url == "https://github.com/NixOS/nixpkgs/pull/101" && e.milestone == "pr_merged"
        })
        .expect("missing Discord embed for PR #101 pr_merged");
    assert_eq!(embed_101.title, "NixOS/nixpkgs#101: bat: 0.24.0 -> 0.25.0");
    assert_eq!(embed_101.repository, "NixOS/nixpkgs");
    assert_eq!(embed_101.kind, "PR");
    assert_eq!(embed_101.milestone, "pr_merged");
    assert_eq!(embed_101.color, 0x8957E5);
    assert_eq!(
        embed_101.tracker.as_deref(),
        Some("[nixpk.gs PR tracker](https://nixpk.gs/pr-tracker.html?pr=101)")
    );
    assert!(
        embed_101.description.contains("Pull request merged"),
        "unexpected #101 description: {}",
        embed_101.description
    );

    let embed_102 = embeds
        .iter()
        .find(|e| {
            e.url == "https://github.com/NixOS/nixpkgs/issues/102" && e.milestone == "issue_closed"
        })
        .expect("missing Discord embed for Issue #102 issue_closed");
    assert_eq!(
        embed_102.title,
        "NixOS/nixpkgs#102: nixos/systemd: unit ordering regression"
    );
    assert_eq!(embed_102.repository, "NixOS/nixpkgs");
    assert_eq!(embed_102.kind, "Issue");
    assert_eq!(embed_102.milestone, "issue_closed");
    assert_eq!(embed_102.color, 0x6E7681);
    assert_eq!(embed_102.tracker, None);
    assert!(
        embed_102.description.contains("Issue closed"),
        "unexpected #102 description: {}",
        embed_102.description
    );

    // #100 and #102 moved to completed, while #101 remains active awaiting unstable branches.
    let completed_list = harness
        .run_cli(Commands::List {
            status: ItemStatusFilter::Completed,
            repo: None,
        })
        .await;
    assert!(
        completed_list.contains("NixOS/nixpkgs#100"),
        "expected #100 in completed list:\n{completed_list}"
    );
    assert!(
        completed_list.contains("NixOS/nixpkgs#102"),
        "expected #102 in completed list:\n{completed_list}"
    );
    assert!(
        !completed_list.contains("NixOS/nixpkgs#101"),
        "#101 must not be completed yet:\n{completed_list}"
    );

    let active_after_poll = harness
        .run_cli(Commands::List {
            status: ItemStatusFilter::Active,
            repo: None,
        })
        .await;
    assert!(
        active_after_poll.contains("NixOS/nixpkgs#101"),
        "expected #101 to remain active:\n{active_after_poll}"
    );
    assert!(
        !active_after_poll.contains("NixOS/nixpkgs#100")
            && !active_after_poll.contains("NixOS/nixpkgs#102"),
        "completed items must not appear in active list:\n{active_after_poll}"
    );

    // Verify SQLite state matches as well.
    assert_eq!(
        harness
            .poller
            .database()
            .get_item(DEFAULT_REPO, 100)
            .unwrap()
            .unwrap()
            .tracking_status,
        TrackingStatus::Completed
    );
    assert_eq!(
        harness
            .poller
            .database()
            .get_item(DEFAULT_REPO, 101)
            .unwrap()
            .unwrap()
            .tracking_status,
        TrackingStatus::Active
    );
    assert_eq!(
        harness
            .poller
            .database()
            .get_item(DEFAULT_REPO, 102)
            .unwrap()
            .unwrap()
            .tracking_status,
        TrackingStatus::Completed
    );

    // -------------------------------------------------------------------------
    // 3. CLI Events & Remove (bare number)
    // -------------------------------------------------------------------------
    let events_output = harness.run_cli(Commands::Events { limit: 20 }).await;
    assert!(
        events_output.contains("MILESTONE") && events_output.contains("DELIVERY"),
        "expected events table header:\n{events_output}"
    );

    let has_event_row = |item_tag: &str, milestone: &str, delivery: &str| {
        events_output.lines().any(|line| {
            line.contains(item_tag) && line.contains(milestone) && line.contains(delivery)
        })
    };
    assert!(
        has_event_row("NixOS/nixpkgs#100", "branch:nixos-unstable", "delivered"),
        "missing delivered NixOS/nixpkgs#100 branch:nixos-unstable row:\n{events_output}"
    );
    assert!(
        has_event_row("NixOS/nixpkgs#101", "pr_merged", "delivered"),
        "missing delivered NixOS/nixpkgs#101 pr_merged row:\n{events_output}"
    );
    assert!(
        has_event_row("NixOS/nixpkgs#102", "issue_closed", "delivered"),
        "missing delivered NixOS/nixpkgs#102 issue_closed row:\n{events_output}"
    );
    assert!(
        has_event_row("NixOS/nixpkgs#100", "pr_merged", "skipped_baseline")
            && has_event_row(
                "NixOS/nixpkgs#100",
                "branch:nixpkgs-unstable",
                "skipped_baseline"
            ),
        "missing skipped_baseline rows for NixOS/nixpkgs#100:\n{events_output}"
    );

    let remove_output = harness
        .run_cli(Commands::Remove {
            target: "101".into(),
        })
        .await;
    assert_eq!(remove_output, "Removed item #101.\n");

    let active_after_remove = harness
        .run_cli(Commands::List {
            status: ItemStatusFilter::Active,
            repo: None,
        })
        .await;
    assert_eq!(active_after_remove, "No watched items.\n");
}

#[tokio::test]
async fn e2e_multi_repo_toml_config_custom_branches_selective_muting_and_unconfigured_repo() {
    const ACME_REPO: &str = "acme/webapp";
    const AXUM_REPO: &str = "tokio-rs/axum";

    let mut initial_github = MockGitHubState::new(TEST_GITHUB_TOKEN);
    initial_github.set_branch(ACME_REPO, "staging", "acme-staging-head-v1");
    initial_github.set_branch(ACME_REPO, "production", "acme-production-head-v1");

    // NixOS/nixpkgs#101: open PR targeting master (registered via bare `#101`).
    initial_github.insert_pull(MockPull::open(
        DEFAULT_REPO,
        101,
        "helix: 25.01 -> 25.07",
        "master",
    ));
    initial_github.set_compare(DEFAULT_REPO, "nixpkgs-unstable", "sha-nix-101", "diverged");
    initial_github.set_compare(DEFAULT_REPO, "nixos-unstable", "sha-nix-101", "diverged");

    // acme/webapp#201: open PR targeting `main` (tracks custom branches `["staging", "production"]`).
    initial_github.insert_pull(MockPull::open(
        ACME_REPO,
        201,
        "feat(auth): passkey login flow",
        "main",
    ));
    initial_github.set_compare(ACME_REPO, "staging", "sha-acme-201", "diverged");
    initial_github.set_compare(ACME_REPO, "production", "sha-acme-201", "diverged");

    // acme/webapp#202: seeded via TOML `watch`, targeting `release-1.0` (not in `base_branches = ["main"]`).
    initial_github.insert_pull(MockPull::open(
        ACME_REPO,
        202,
        "fix(legacy): backport cookie flag",
        "release-1.0",
    ));

    // tokio-rs/axum#301: unconfigured third repository (completes immediately upon `pr_merged` with 0 branch queries).
    initial_github.insert_pull(MockPull::open(
        AXUM_REPO,
        301,
        "router: speed up nested fallback matching",
        "main",
    ));

    let toml_config = r#"
default_repo = "NixOS/nixpkgs"
notify_on_add = false
watch = ["acme/webapp#202"]

[repos."NixOS/nixpkgs"]
events = ["branch:nixos-unstable", "pr_closed", "issue_closed"]

[repos."acme/webapp"]
branches = ["staging", "production"]
base_branches = ["main"]
events = ["branch:production"]
"#;

    let harness = E2eHarness::start_with_toml(initial_github, 0, toml_config).await;

    // Verify client API URL resolution from the real TOML config file.
    let resolved_api_url =
        resolve_client_api_url_with_env(None, Some(harness.config_path()), |_| None)
            .expect("resolve client API URL from TOML config");
    assert_eq!(resolved_api_url, harness.daemon_url);

    // -------------------------------------------------------------------------
    // 1. Verify GET /api/v1/config returns public rules without leaking secrets
    // -------------------------------------------------------------------------
    let raw_cfg_json: Value = reqwest::get(format!("{}/api/v1/config", harness.daemon_url))
        .await
        .expect("call GET /api/v1/config")
        .json()
        .await
        .expect("decode raw config JSON");
    assert!(raw_cfg_json.get("discord_webhook_url").is_none());
    assert!(raw_cfg_json.get("discord_webhook_url_file").is_none());
    assert!(raw_cfg_json.get("github_token").is_none());
    assert!(raw_cfg_json.get("github_token_file").is_none());
    assert!(raw_cfg_json.get("db_path").is_none());

    let public_cfg: PublicConfigResponse =
        serde_json::from_value(raw_cfg_json).expect("decode PublicConfigResponse");
    assert_eq!(public_cfg.default_repo, "NixOS/nixpkgs");
    assert_eq!(
        public_cfg.default_rule.branches,
        vec!["nixpkgs-unstable", "nixos-unstable"]
    );
    assert_eq!(
        public_cfg.default_rule.base_branches,
        vec!["master", "staging", "staging-next"]
    );
    assert_eq!(
        public_cfg.default_rule.events,
        vec!["branch:nixos-unstable", "pr_closed", "issue_closed"]
    );

    let acme_rule = public_cfg
        .repos
        .get(ACME_REPO)
        .expect("expected acme/webapp in public_cfg.repos");
    assert_eq!(acme_rule.branches, vec!["staging", "production"]);
    assert_eq!(acme_rule.base_branches, vec!["main"]);
    assert_eq!(acme_rule.events, vec!["branch:production"]);
    assert!(!public_cfg.repos.contains_key(AXUM_REPO));

    // -------------------------------------------------------------------------
    // 2. Seed TOML `watch` + CLI Add (`#101`, `acme/webapp#201`, and axum URL)
    // -------------------------------------------------------------------------
    let seeded =
        api::seed_configured_items(harness.poller.as_ref(), &harness.poller.config().watch).await;
    assert_eq!(seeded, 1);

    let add_nix_out = harness
        .run_cli(Commands::Add {
            input: "#101".into(),
        })
        .await;
    assert!(
        add_nix_out.contains("Watching NixOS/nixpkgs#101 (pr): helix: 25.01 -> 25.07"),
        "unexpected #101 add output:\n{add_nix_out}"
    );
    assert!(
        add_nix_out.contains("Target branches: nixpkgs-unstable, nixos-unstable"),
        "expected nixpkgs target branches:\n{add_nix_out}"
    );

    let add_acme_out = harness
        .run_cli(Commands::Add {
            input: "acme/webapp#201".into(),
        })
        .await;
    assert!(
        add_acme_out.contains("Watching acme/webapp#201 (pr): feat(auth): passkey login flow"),
        "unexpected acme/webapp#201 add output:\n{add_acme_out}"
    );
    assert!(
        add_acme_out.contains("Target branches: staging, production"),
        "expected custom target branches staging, production:\n{add_acme_out}"
    );

    let add_axum_out = harness
        .run_cli(Commands::Add {
            input: "https://github.com/tokio-rs/axum/pull/301".into(),
        })
        .await;
    assert!(
        add_axum_out
            .contains("Watching tokio-rs/axum#301 (pr): router: speed up nested fallback matching"),
        "unexpected tokio-rs/axum#301 add output:\n{add_axum_out}"
    );
    assert!(
        !add_axum_out.contains("Target branches:"),
        "unconfigured repo PR must not report target branches:\n{add_axum_out}"
    );

    // CLI List with `--repo acme/webapp` filtering.
    let acme_list = harness
        .run_cli(Commands::List {
            status: ItemStatusFilter::Active,
            repo: Some(ACME_REPO.into()),
        })
        .await;
    assert!(
        acme_list.contains("acme/webapp#201") && acme_list.contains("acme/webapp#202"),
        "expected both acme/webapp items in filtered list:\n{acme_list}"
    );
    assert!(
        !acme_list.contains("NixOS/nixpkgs#101") && !acme_list.contains("tokio-rs/axum#301"),
        "--repo acme/webapp filter must exclude other repositories:\n{acme_list}"
    );

    // -------------------------------------------------------------------------
    // 3. Phase A Poll: muted milestones (`skipped_disabled`) + unconfigured repo immediate completion
    // -------------------------------------------------------------------------
    {
        let mut gh = harness.github_state.lock().unwrap();
        // Merge acme/webapp#201 into `main` and land in `staging` (both muted when `events = ["branch:production"]`).
        gh.merge_pull(ACME_REPO, 201, "sha-acme-201");
        gh.advance_branch(ACME_REPO, "staging", "acme-staging-head-v2");
        gh.set_compare(ACME_REPO, "staging", "sha-acme-201", "behind");

        // Merge NixOS/nixpkgs#101 into `master` and land in `nixpkgs-unstable` (both muted when `events = ["branch:nixos-unstable", ...]`).
        gh.merge_pull(DEFAULT_REPO, 101, "sha-nix-101");
        gh.advance_branch(DEFAULT_REPO, "nixpkgs-unstable", "head-nixpkgs-unstable-v2");
        gh.set_compare(DEFAULT_REPO, "nixpkgs-unstable", "sha-nix-101", "behind");

        // Merge unconfigured tokio-rs/axum#301: should fire `pr_merged`, complete immediately, and never query branches.
        gh.merge_pull(AXUM_REPO, 301, "sha-axum-301");
    }

    let phase_a_cli = harness.run_cli(Commands::Poll).await;
    assert_eq!(
        phase_a_cli,
        "Poll complete: checked 4 item(s), recorded 5 milestone(s), sent 1 notification(s), retried 0 notification(s).\n"
    );

    // Verify 0 webhooks were sent for acme/webapp#201 or NixOS/nixpkgs#101; only tokio-rs/axum#301 fired!
    assert_eq!(harness.discord_request_count(), 1);
    let phase_a_embeds = harness.delivered_embeds();
    assert_eq!(phase_a_embeds.len(), 1);
    let axum_embed = &phase_a_embeds[0];
    assert_eq!(
        axum_embed.title,
        "tokio-rs/axum#301: router: speed up nested fallback matching"
    );
    assert_eq!(axum_embed.repository, AXUM_REPO);
    assert_eq!(axum_embed.kind, "PR");
    assert_eq!(axum_embed.milestone, "pr_merged");
    assert_eq!(axum_embed.tracker, None);
    assert!(
        !axum_embed.raw_json.contains("nixpk.gs"),
        "external repository embed must not contain nixpk.gs: {}",
        axum_embed.raw_json
    );

    // Verify unconfigured tokio-rs/axum completed immediately without querying downstream branches.
    {
        let gh = harness.github_state.lock().unwrap();
        assert_eq!(
            gh.branch_api_calls_for_repo(AXUM_REPO),
            0,
            "unconfigured repo tokio-rs/axum must not query git/ref/heads or compare endpoints"
        );
        assert!(gh.branch_api_calls_for_repo(ACME_REPO) > 0);
        assert!(gh.branch_api_calls_for_repo(DEFAULT_REPO) > 0);
    }
    assert_eq!(
        harness
            .poller
            .database()
            .get_item(AXUM_REPO, 301)
            .unwrap()
            .unwrap()
            .tracking_status,
        TrackingStatus::Completed
    );

    // Verify muted milestones for acme/webapp#201 and NixOS/nixpkgs#101 were recorded as `skipped_disabled`.
    let acme_milestones_phase_a = harness
        .poller
        .database()
        .get_item_milestones(ACME_REPO, 201)
        .unwrap();
    assert_eq!(acme_milestones_phase_a.len(), 2);
    assert_eq!(acme_milestones_phase_a[0].milestone, Milestone::PrMerged);
    assert_eq!(
        acme_milestones_phase_a[0].delivery_status,
        DeliveryStatus::SkippedDisabled
    );
    assert_eq!(
        acme_milestones_phase_a[1].milestone,
        Milestone::branch("staging")
    );
    assert_eq!(
        acme_milestones_phase_a[1].delivery_status,
        DeliveryStatus::SkippedDisabled
    );

    // -------------------------------------------------------------------------
    // 4. Phase B Poll: landing in `production` and `nixos-unstable` dispatches embeds
    // -------------------------------------------------------------------------
    {
        let mut gh = harness.github_state.lock().unwrap();
        gh.advance_branch(ACME_REPO, "production", "acme-production-head-v2");
        gh.set_compare(ACME_REPO, "production", "sha-acme-201", "behind");

        gh.advance_branch(DEFAULT_REPO, "nixos-unstable", "head-nixos-unstable-v2");
        gh.set_compare(DEFAULT_REPO, "nixos-unstable", "sha-nix-101", "identical");

        // Also merge `acme/webapp#202` targeting `release-1.0` (non-tracked base branch; `pr_merged` is muted).
        gh.merge_pull(ACME_REPO, 202, "sha-acme-202");
    }

    let phase_b_cli = harness.run_cli(Commands::Poll).await;
    assert_eq!(
        phase_b_cli,
        "Poll complete: checked 3 item(s), recorded 3 milestone(s), sent 2 notification(s), retried 0 notification(s).\n"
    );
    assert_eq!(harness.discord_request_count(), 3);

    let all_embeds = harness.delivered_embeds();
    assert_eq!(all_embeds.len(), 3);

    let acme_embed = all_embeds
        .iter()
        .find(|e| e.url == "https://github.com/acme/webapp/pull/201")
        .expect("expected Discord embed when acme/webapp#201 landed in production");
    assert_eq!(
        acme_embed.title,
        "acme/webapp#201: feat(auth): passkey login flow"
    );
    assert_eq!(acme_embed.repository, ACME_REPO);
    assert_eq!(acme_embed.kind, "PR");
    assert_eq!(acme_embed.milestone, "branch:production");
    assert_eq!(acme_embed.color, 0x0D9488);
    assert_eq!(acme_embed.tracker, None);
    assert!(
        !acme_embed.raw_json.contains("nixpk.gs"),
        "acme/webapp embed must not contain nixpk.gs: {}",
        acme_embed.raw_json
    );
    assert!(
        acme_embed.description.contains("Landed in production")
            && acme_embed.description.contains("acme/webapp#201"),
        "unexpected acme/webapp#201 description: {}",
        acme_embed.description
    );

    let nix_embed = all_embeds
        .iter()
        .find(|e| e.url == "https://github.com/NixOS/nixpkgs/pull/101")
        .expect("expected Discord embed when NixOS/nixpkgs#101 landed in nixos-unstable");
    assert_eq!(nix_embed.title, "NixOS/nixpkgs#101: helix: 25.01 -> 25.07");
    assert_eq!(nix_embed.repository, DEFAULT_REPO);
    assert_eq!(nix_embed.milestone, "branch:nixos-unstable");
    assert_eq!(
        nix_embed.tracker.as_deref(),
        Some("[nixpk.gs PR tracker](https://nixpk.gs/pr-tracker.html?pr=101)")
    );
    assert!(nix_embed.raw_json.contains("nixpk.gs"));

    // Verify Events table contains both `skipped_disabled` and `delivered` rows across repos.
    let events_out = harness.run_cli(Commands::Events { limit: 20 }).await;
    let has_event_row = |item_tag: &str, milestone: &str, delivery: &str| {
        events_out.lines().any(|line| {
            line.contains(item_tag) && line.contains(milestone) && line.contains(delivery)
        })
    };
    assert!(
        has_event_row("acme/webapp#201", "pr_merged", "skipped_disabled")
            && has_event_row("acme/webapp#201", "branch:staging", "skipped_disabled")
            && has_event_row("acme/webapp#201", "branch:production", "delivered"),
        "expected skipped_disabled + delivered lifecycle for acme/webapp#201:\n{events_out}"
    );
    assert!(
        has_event_row("NixOS/nixpkgs#101", "pr_merged", "skipped_disabled")
            && has_event_row(
                "NixOS/nixpkgs#101",
                "branch:nixpkgs-unstable",
                "skipped_disabled"
            )
            && has_event_row("NixOS/nixpkgs#101", "branch:nixos-unstable", "delivered"),
        "expected skipped_disabled + delivered lifecycle for NixOS/nixpkgs#101:\n{events_out}"
    );
    assert!(
        has_event_row("tokio-rs/axum#301", "pr_merged", "delivered"),
        "expected delivered pr_merged for tokio-rs/axum#301:\n{events_out}"
    );

    // Verify completed list filtered by `--repo acme/webapp`.
    let acme_completed = harness
        .run_cli(Commands::List {
            status: ItemStatusFilter::Completed,
            repo: Some(ACME_REPO.into()),
        })
        .await;
    assert!(
        acme_completed.contains("acme/webapp#201")
            && acme_completed.contains("pr_merged,branch:staging,branch:production"),
        "expected completed acme/webapp#201 with all 3 milestones:\n{acme_completed}"
    );

    // -------------------------------------------------------------------------
    // 5. CLI Remove: both bare number (`101`) and `owner/repo#number` (`acme/webapp#201`)
    // -------------------------------------------------------------------------
    let rm_bare = harness
        .run_cli(Commands::Remove {
            target: "101".into(),
        })
        .await;
    assert_eq!(rm_bare, "Removed item #101.\n");

    let rm_acme = harness
        .run_cli(Commands::Remove {
            target: "acme/webapp#201".into(),
        })
        .await;
    assert_eq!(rm_acme, "Removed item acme/webapp#201.\n");

    let rm_acme_202 = harness
        .run_cli(Commands::Remove {
            target: "acme/webapp#202".into(),
        })
        .await;
    assert_eq!(rm_acme_202, "Removed item acme/webapp#202.\n");

    let acme_after_remove = harness
        .run_cli(Commands::List {
            status: ItemStatusFilter::All,
            repo: Some(ACME_REPO.into()),
        })
        .await;
    assert_eq!(acme_after_remove, "No watched items.\n");
}

#[tokio::test]
async fn e2e_discord_429_retry_after_recovers_via_outbox_and_conditional_etags() {
    let mut initial_github = MockGitHubState::new(TEST_GITHUB_TOKEN);
    initial_github.insert_pull(MockPull::open(
        DEFAULT_REPO,
        201,
        "jq: 1.7 -> 1.7.1",
        "release-26.05",
    ));
    initial_github.insert_pull(MockPull::open(
        DEFAULT_REPO,
        202,
        "experimental: wip",
        "master",
    ));

    // Configure Mock Discord Webhook server to fail the first delivery with HTTP 429 + Retry-After: 1.
    // Disable notify_on_add here so the 429 targets the pr_merged poll transition.
    let harness = E2eHarness::start_with_toml(initial_github, 1, "notify_on_add = false\n").await;

    harness
        .run_cli(Commands::Add {
            input: "https://github.com/NixOS/nixpkgs/pull/201".into(),
        })
        .await;
    harness
        .run_cli(Commands::Add {
            input: "202".into(),
        })
        .await;

    // Poll once with no upstream changes to verify conditional ETag 304 Not Modified handling.
    let unchanged_report = harness
        .poller
        .poll_cycle()
        .await
        .expect("unchanged poll_cycle should succeed");
    assert_eq!(unchanged_report.milestones_recorded, 0);
    assert_eq!(unchanged_report.notifications_sent, 0);
    assert!(
        harness.github_state.lock().unwrap().not_modified_hits >= 2,
        "expected conditional If-None-Match 304 Not Modified hits on unchanged items"
    );

    // Merge release-branch PR #201 (completes immediately without waiting on unstable branches).
    harness
        .github_state
        .lock()
        .unwrap()
        .merge_pull(DEFAULT_REPO, 201, "sha201");

    let rate_limited_report = harness
        .poller
        .poll_cycle()
        .await
        .expect("poll_cycle should record retry on HTTP 429 without failing");
    assert_eq!(rate_limited_report.notifications_sent, 0);
    assert_eq!(rate_limited_report.notifications_retried, 1);
    assert_eq!(harness.discord_request_count(), 1);
    assert!(harness.delivered_embeds().is_empty());

    // Event remains pending in the SQLite outbox while waiting on Retry-After: 1.
    let pending_events = harness.run_cli(Commands::Events { limit: 10 }).await;
    assert!(
        pending_events.lines().any(|l| {
            l.contains("NixOS/nixpkgs#201") && l.contains("pr_merged") && l.contains("pending")
        }),
        "expected pending outbox event after HTTP 429:\n{pending_events}"
    );

    // Wait past Retry-After: 1s window, then flush outbox directly.
    tokio::time::sleep(Duration::from_millis(1150)).await;
    let (flushed_sent, flushed_retried) = harness
        .poller
        .flush_outbox()
        .await
        .expect("flush_outbox should succeed after Retry-After backoff");
    assert_eq!(flushed_sent, 1);
    assert_eq!(flushed_retried, 0);
    assert_eq!(harness.discord_request_count(), 2);
    assert_eq!(harness.delivered_embeds().len(), 1);

    // Close PR #202 without merge, then run background loop until it polls and shuts down cleanly.
    harness
        .github_state
        .lock()
        .unwrap()
        .close_pull_unmerged(DEFAULT_REPO, 202);

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let bg_poller = Arc::clone(&harness.poller);
    let bg_handle = tokio::spawn(async move {
        bg_poller
            .run_until_shutdown(Duration::from_millis(100), shutdown_rx)
            .await;
    });

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        if harness.delivered_embeds().len() == 2 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for background poller to deliver closed #202 embed (got {:?})",
            harness.delivered_embeds()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    shutdown_tx.send(true).expect("send shutdown signal");
    tokio::time::timeout(Duration::from_secs(2), bg_handle)
        .await
        .expect("background poller did not exit promptly on shutdown")
        .expect("background poller task panicked");

    let embeds = harness.delivered_embeds();
    assert_eq!(embeds.len(), 2);
    assert!(
        embeds
            .iter()
            .any(|e| e.url.ends_with("/pull/201") && e.milestone == "pr_merged")
    );
    assert!(
        embeds
            .iter()
            .any(|e| e.url.ends_with("/pull/202") && e.milestone == "pr_closed")
    );

    // Both #201 (release branch merged) and #202 (closed without merge) are now completed,
    // and both events are marked delivered.
    let active_end = harness
        .run_cli(Commands::List {
            status: ItemStatusFilter::Active,
            repo: None,
        })
        .await;
    assert_eq!(active_end, "No watched items.\n");

    let delivered_events = harness.run_cli(Commands::Events { limit: 10 }).await;
    assert!(
        delivered_events.lines().any(|l| {
            l.contains("NixOS/nixpkgs#201") && l.contains("pr_merged") && l.contains("delivered")
        }),
        "expected NixOS/nixpkgs#201 delivered after retry:\n{delivered_events}"
    );
    assert!(
        delivered_events.lines().any(|l| {
            l.contains("NixOS/nixpkgs#202") && l.contains("pr_closed") && l.contains("delivered")
        }),
        "expected NixOS/nixpkgs#202 pr_closed delivered:\n{delivered_events}"
    );
}

#[tokio::test]
async fn e2e_manual_poll_endpoint_web_assets_and_cli_subcommand_triggers_cycle_and_outbox_flush() {
    let mut initial_github = MockGitHubState::new(TEST_GITHUB_TOKEN);
    initial_github.insert_issue(MockIssue::open(
        DEFAULT_REPO,
        301,
        "nixos/openssh: race on socket activation",
    ));
    initial_github.insert_pull(MockPull::open(
        DEFAULT_REPO,
        302,
        "curl: backport CVE fix",
        "release-26.05",
    ));

    // Configure Mock Discord to rate-limit the first webhook attempt with HTTP 429 + Retry-After: 1.
    // Disable notify_on_add here so the 429 targets the manual poll cycle.
    let harness = E2eHarness::start_with_toml(initial_github, 1, "notify_on_add = false\n").await;

    harness
        .run_cli(Commands::Add {
            input: "#301".into(),
        })
        .await;
    harness
        .run_cli(Commands::Add {
            input: "https://github.com/NixOS/nixpkgs/pull/302".into(),
        })
        .await;

    // 1. CLI `poll` when upstream items are unchanged.
    let unchanged_cli = harness.run_cli(Commands::Poll).await;
    assert_eq!(
        unchanged_cli,
        "Poll complete: checked 2 item(s), recorded 0 milestone(s), sent 0 notification(s), retried 0 notification(s).\n"
    );
    assert!(
        harness.github_state.lock().unwrap().not_modified_hits >= 2,
        "expected conditional ETag 304 hits during manual CLI poll"
    );

    // 2. Upstream transitions: issue #301 closes and release PR #302 merges.
    // Direct HTTP `POST /api/v1/poll` runs a serialized cycle: one notification hits 429 (retried),
    // the other succeeds immediately (sent).
    {
        let mut gh = harness.github_state.lock().unwrap();
        gh.close_issue(DEFAULT_REPO, 301);
        gh.merge_pull(DEFAULT_REPO, 302, "sha302");
    }

    let http_client = reqwest::Client::new();
    let index_resp = http_client
        .get(format!("{}/", harness.daemon_url))
        .send()
        .await
        .expect("GET / web dashboard");
    assert_eq!(index_resp.status(), reqwest::StatusCode::OK);
    assert_eq!(
        index_resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("text/html; charset=utf-8")
    );
    let index_html = index_resp.text().await.expect("read index.html body");
    assert!(index_html.contains("nixpkgs-notifier"));
    assert!(index_html.contains("/assets/app.js"));

    for (asset_path, expected_ct) in [
        ("/assets/styles.css", "text/css; charset=utf-8"),
        ("/assets/app.js", "text/javascript; charset=utf-8"),
        ("/assets/icon.svg", "image/svg+xml"),
    ] {
        let asset_resp = http_client
            .get(format!("{}{asset_path}", harness.daemon_url))
            .send()
            .await
            .expect("GET embedded web asset");
        assert_eq!(asset_resp.status(), reqwest::StatusCode::OK);
        assert_eq!(
            asset_resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some(expected_ct)
        );
    }

    let poll_resp = http_client
        .post(format!("{}/api/v1/poll", harness.daemon_url))
        .send()
        .await
        .expect("send POST /api/v1/poll");
    assert_eq!(poll_resp.status(), reqwest::StatusCode::OK);
    let report: PollCycleReport = poll_resp
        .json()
        .await
        .expect("decode PollCycleReport JSON from POST /api/v1/poll");
    assert_eq!(
        report,
        PollCycleReport {
            items_checked: 2,
            milestones_recorded: 2,
            notifications_sent: 1,
            notifications_retried: 1,
        }
    );
    assert_eq!(harness.discord_request_count(), 2);
    assert_eq!(harness.delivered_embeds().len(), 1);

    // 3. Wait past Retry-After: 1s, then run `nixpkgs-notifier poll` CLI subcommand to flush the outbox.
    tokio::time::sleep(Duration::from_millis(1150)).await;
    let flush_cli = harness.run_cli(Commands::Poll).await;
    assert_eq!(
        flush_cli,
        "Poll complete: checked 0 item(s), recorded 0 milestone(s), sent 1 notification(s), retried 0 notification(s).\n"
    );

    let embeds = harness.delivered_embeds();
    assert_eq!(embeds.len(), 2);
    assert!(
        embeds
            .iter()
            .any(|e| e.url.ends_with("/issues/301") && e.milestone == "issue_closed")
    );
    assert!(
        embeds
            .iter()
            .any(|e| e.url.ends_with("/pull/302") && e.milestone == "pr_merged")
    );

    let events_out = harness.run_cli(Commands::Events { limit: 10 }).await;
    assert!(
        events_out.lines().any(|l| {
            l.contains("NixOS/nixpkgs#301") && l.contains("issue_closed") && l.contains("delivered")
        }),
        "expected delivered NixOS/nixpkgs#301 row:\n{events_out}"
    );
    assert!(
        events_out.lines().any(|l| {
            l.contains("NixOS/nixpkgs#302") && l.contains("pr_merged") && l.contains("delivered")
        }),
        "expected delivered NixOS/nixpkgs#302 row:\n{events_out}"
    );
}

#[tokio::test]
async fn e2e_api_key_file_protects_mutations_while_reads_stay_open_and_authenticated_cli_succeeds()
{
    let mut initial_github = MockGitHubState::new(TEST_GITHUB_TOKEN);
    initial_github.insert_issue(MockIssue::open(
        DEFAULT_REPO,
        401,
        "nixos/nginx: reload unit hardening",
    ));
    initial_github.insert_pull(MockPull::open(
        "acme/webapp",
        402,
        "feat(api): bearer token middleware",
        "main",
    ));

    let secret_dir = tempfile::tempdir().expect("create secret temp dir");
    let key_file = secret_dir.path().join("api-key.secret");
    fs::write(&key_file, "  e2e-remote-bearer-secret-42 \n").expect("write temporary API key file");

    let extra_toml = format!("api_key_file = '{}'\n", key_file.display());
    let harness = E2eHarness::start_with_toml(initial_github, 0, &extra_toml).await;

    // 1. GET /api/v1/config is open without auth, reports auth_required == true, and hides secrets.
    let raw_cfg: Value = reqwest::get(format!("{}/api/v1/config", harness.daemon_url))
        .await
        .expect("GET /api/v1/config without auth")
        .json()
        .await
        .expect("decode raw config JSON");
    assert!(raw_cfg.get("api_key").is_none());
    assert!(raw_cfg.get("api_key_file").is_none());

    let public_cfg: PublicConfigResponse =
        serde_json::from_value(raw_cfg).expect("decode PublicConfigResponse");
    assert!(public_cfg.auth_required);

    // 2. Unauthenticated CLI `list` and `events` succeed against the protected daemon.
    let initial_list = harness
        .try_run_cli_with_auth(
            None,
            Commands::List {
                status: ItemStatusFilter::Active,
                repo: None,
            },
        )
        .await
        .expect("unauthenticated list should succeed");
    assert_eq!(initial_list, "No watched items.\n");

    let initial_events = harness
        .try_run_cli_with_auth(None, Commands::Events { limit: 10 })
        .await
        .expect("unauthenticated events should succeed");
    assert_eq!(initial_events, "No recorded events.\n");

    // 3. Unauthenticated (and wrong-key) CLI `add`, `poll`, and `remove` fail with HTTP 401.
    for bad_key in [None, Some("wrong-secret-key")] {
        let add_err = harness
            .try_run_cli_with_auth(
                bad_key,
                Commands::Add {
                    input: "#401".into(),
                },
            )
            .await
            .expect_err("unauthenticated add must fail");
        assert_eq!(
            add_err.to_string(),
            "Daemon error (HTTP 401): missing or invalid API key"
        );

        let poll_err = harness
            .try_run_cli_with_auth(bad_key, Commands::Poll)
            .await
            .expect_err("unauthenticated poll must fail");
        assert_eq!(
            poll_err.to_string(),
            "Daemon error (HTTP 401): missing or invalid API key"
        );

        let rm_default_err = harness
            .try_run_cli_with_auth(
                bad_key,
                Commands::Remove {
                    target: "401".into(),
                },
            )
            .await
            .expect_err("unauthenticated default-repo remove must fail");
        assert_eq!(
            rm_default_err.to_string(),
            "Daemon error (HTTP 401): missing or invalid API key"
        );

        let rm_repo_err = harness
            .try_run_cli_with_auth(
                bad_key,
                Commands::Remove {
                    target: "acme/webapp#402".into(),
                },
            )
            .await
            .expect_err("unauthenticated explicit-repo remove must fail");
        assert_eq!(
            rm_repo_err.to_string(),
            "Daemon error (HTTP 401): missing or invalid API key"
        );
    }

    // Direct HTTP POST with malformed JSON and no auth also returns 401 + WWW-Authenticate: Bearer.
    let raw_unauth_resp = reqwest::Client::new()
        .post(format!("{}/api/v1/items", harness.daemon_url))
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body("{malformed-json")
        .send()
        .await
        .expect("send raw unauthenticated POST");
    assert_eq!(raw_unauth_resp.status(), reqwest::StatusCode::UNAUTHORIZED);
    assert_eq!(
        raw_unauth_resp
            .headers()
            .get(reqwest::header::WWW_AUTHENTICATE)
            .and_then(|v| v.to_str().ok()),
        Some("Bearer")
    );

    // 4. Resolve client connection (api_url + trimmed api_key from api_key_file) from TOML config,
    //    and run authenticated CLI `add`, `poll`, and `remove` end to end.
    let client_conn =
        resolve_client_connection_with_env(None, None, None, Some(harness.config_path()), |_| None)
            .expect("resolve client connection from TOML");
    assert_eq!(client_conn.api_url, harness.daemon_url);
    assert_eq!(
        client_conn.api_key.as_deref(),
        Some("e2e-remote-bearer-secret-42")
    );
    let auth_key = client_conn.api_key.as_deref();

    let add_401 = harness
        .try_run_cli_with_auth(
            auth_key,
            Commands::Add {
                input: "#401".into(),
            },
        )
        .await
        .expect("authenticated add #401 should succeed");
    assert!(add_401.contains("Watching NixOS/nixpkgs#401 (issue):"));

    let add_402 = harness
        .try_run_cli_with_auth(
            auth_key,
            Commands::Add {
                input: "acme/webapp#402".into(),
            },
        )
        .await
        .expect("authenticated add acme/webapp#402 should succeed");
    assert!(add_402.contains("Watching acme/webapp#402 (pr):"));

    // Transition upstream items and trigger an authenticated CLI poll.
    {
        let mut gh = harness.github_state.lock().unwrap();
        gh.close_issue(DEFAULT_REPO, 401);
        gh.merge_pull("acme/webapp", 402, "sha-acme-402");
    }

    let poll_out = harness
        .try_run_cli_with_auth(auth_key, Commands::Poll)
        .await
        .expect("authenticated poll should succeed");
    assert_eq!(
        poll_out,
        "Poll complete: checked 2 item(s), recorded 2 milestone(s), sent 2 notification(s), retried 0 notification(s).\n"
    );
    // 2 item_added webhooks (delivered on add) + 2 milestone transition webhooks = 4 total.
    assert_eq!(harness.delivered_embeds().len(), 4);

    // Unauthenticated list and events reflect the completed items and delivered webhooks.
    let completed_list = harness
        .try_run_cli_with_auth(
            None,
            Commands::List {
                status: ItemStatusFilter::Completed,
                repo: None,
            },
        )
        .await
        .expect("unauthenticated list completed should succeed");
    assert!(completed_list.contains("NixOS/nixpkgs#401"));
    assert!(completed_list.contains("acme/webapp#402"));

    let events_after_poll = harness
        .try_run_cli_with_auth(None, Commands::Events { limit: 10 })
        .await
        .expect("unauthenticated events after poll should succeed");
    assert!(events_after_poll.contains("NixOS/nixpkgs#401"));
    assert!(events_after_poll.contains("acme/webapp#402"));

    // Authenticated remove succeeds for both bare number and explicit owner/repo#number.
    let rm_401 = harness
        .try_run_cli_with_auth(
            auth_key,
            Commands::Remove {
                target: "401".into(),
            },
        )
        .await
        .expect("authenticated remove 401 should succeed");
    assert_eq!(rm_401, "Removed item #401.\n");

    let rm_402 = harness
        .try_run_cli_with_auth(
            auth_key,
            Commands::Remove {
                target: "acme/webapp#402".into(),
            },
        )
        .await
        .expect("authenticated remove acme/webapp#402 should succeed");
    assert_eq!(rm_402, "Removed item acme/webapp#402.\n");

    let final_list = harness
        .try_run_cli_with_auth(
            None,
            Commands::List {
                status: ItemStatusFilter::All,
                repo: None,
            },
        )
        .await
        .expect("unauthenticated final list should succeed");
    assert_eq!(final_list, "No watched items.\n");
}

#[tokio::test]
async fn e2e_notify_on_add_sends_by_default_recovers_from_429_and_respects_disable_option() {
    // 1. Default enabled (`notify_on_add = true`): first add hits HTTP 429 and recovers via outbox,
    //    second add delivers immediately, duplicate add sends nothing.
    let mut github_enabled = MockGitHubState::new(TEST_GITHUB_TOKEN);
    github_enabled.insert_pull(MockPull::open(
        DEFAULT_REPO,
        501,
        "fd: 10.1.0 -> 10.2.0",
        "master",
    ));
    github_enabled.insert_issue(MockIssue::open(
        "acme/webapp",
        502,
        "docs: clarify webhook config",
    ));

    let enabled = E2eHarness::start(github_enabled, 1).await;

    let cfg: PublicConfigResponse = reqwest::get(format!("{}/api/v1/config", enabled.daemon_url))
        .await
        .expect("GET /api/v1/config")
        .json()
        .await
        .expect("decode PublicConfigResponse");
    assert!(cfg.notify_on_add);

    // First add succeeds even when Discord returns HTTP 429; item_added stays pending in outbox.
    let add_501 = enabled
        .run_cli(Commands::Add {
            input: "501".into(),
        })
        .await;
    assert!(add_501.contains("Watching NixOS/nixpkgs#501 (pr): fd: 10.1.0 -> 10.2.0"));
    assert_eq!(enabled.discord_request_count(), 1);
    assert!(enabled.delivered_embeds().is_empty());

    // Second add delivers immediately (mock Discord only fails the first request).
    let add_502 = enabled
        .run_cli(Commands::Add {
            input: "acme/webapp#502".into(),
        })
        .await;
    assert!(add_502.contains("Watching acme/webapp#502 (issue): docs: clarify webhook config"));
    assert_eq!(enabled.discord_request_count(), 2);
    assert_eq!(enabled.delivered_embeds().len(), 1);

    // Duplicate add sends no extra Discord request.
    enabled
        .run_cli(Commands::Add {
            input: "acme/webapp#502".into(),
        })
        .await;
    assert_eq!(enabled.discord_request_count(), 2);

    // Wait past Retry-After: 1s and flush outbox to deliver #501 item_added.
    tokio::time::sleep(Duration::from_millis(1150)).await;
    let (sent, retried) = enabled
        .poller
        .flush_outbox()
        .await
        .expect("flush_outbox should deliver retried item_added");
    assert_eq!((sent, retried), (1, 0));

    let embeds = enabled.delivered_embeds();
    assert_eq!(embeds.len(), 2);
    let pr_embed = embeds
        .iter()
        .find(|e| e.url == "https://github.com/NixOS/nixpkgs/pull/501")
        .expect("expected item_added embed for PR #501");
    assert_eq!(pr_embed.milestone, "item_added");
    assert_eq!(pr_embed.color, 0x58A6FF);
    assert!(pr_embed.description.contains("Added to watch list"));
    assert!(pr_embed.description.contains("master"));
    assert_eq!(
        pr_embed.tracker.as_deref(),
        Some("[nixpk.gs PR tracker](https://nixpk.gs/pr-tracker.html?pr=501)")
    );

    let issue_embed = embeds
        .iter()
        .find(|e| e.url == "https://github.com/acme/webapp/issues/502")
        .expect("expected item_added embed for acme/webapp#502");
    assert_eq!(issue_embed.milestone, "item_added");
    assert_eq!(issue_embed.kind, "Issue");
    assert_eq!(issue_embed.tracker, None);
    assert!(issue_embed.description.contains("Added to watch list"));

    // 2. Disabled (`notify_on_add = false`): reports false in /api/v1/config and sends zero webhooks on add.
    let mut github_disabled = MockGitHubState::new(TEST_GITHUB_TOKEN);
    github_disabled.insert_issue(MockIssue::open(
        DEFAULT_REPO,
        503,
        "silent issue registration",
    ));
    let disabled = E2eHarness::start_with_toml(github_disabled, 0, "notify_on_add = false\n").await;

    let disabled_cfg: PublicConfigResponse =
        reqwest::get(format!("{}/api/v1/config", disabled.daemon_url))
            .await
            .expect("GET /api/v1/config")
            .json()
            .await
            .expect("decode PublicConfigResponse");
    assert!(!disabled_cfg.notify_on_add);

    disabled
        .run_cli(Commands::Add {
            input: "#503".into(),
        })
        .await;
    assert_eq!(disabled.discord_request_count(), 0);
    assert!(disabled.delivered_embeds().is_empty());
    assert_eq!(
        disabled.run_cli(Commands::Events { limit: 10 }).await,
        "No recorded events.\n"
    );
}
