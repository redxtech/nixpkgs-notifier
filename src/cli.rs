use std::io::Write;
use std::path::PathBuf;

use anyhow::Context;
use clap::{Args, Parser, Subcommand};

use crate::domain::{
    AddItemRequest, ApiErrorBody, EventLogEntry, ItemStatusFilter, MilestoneEvent, PollCycleReport,
    WatchedItemSummary,
};

pub const DEFAULT_API_URL: &str = "http://127.0.0.1:8787";
pub const DEFAULT_LISTEN_ADDR: &str = "127.0.0.1:8787";

#[derive(Debug, Clone, Parser)]
#[command(
    name = "nixpkgs-notifier",
    version,
    about = "Track NixOS/nixpkgs pull requests and issues and send Discord webhook notifications"
)]
pub struct Cli {
    /// Base HTTP URL of the local nixpkgs-notifier daemon.
    #[arg(
        long,
        env = "NIXPKGS_NOTIFIER_API_URL",
        default_value = DEFAULT_API_URL,
        global = true
    )]
    pub api_url: String,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Debug, Clone, Args)]
pub struct ServeArgs {
    /// TCP socket address for the local HTTP server.
    #[arg(long, env = "NIXPKGS_NOTIFIER_LISTEN", default_value = DEFAULT_LISTEN_ADDR)]
    pub listen: String,

    /// Path to the SQLite database file.
    #[arg(long, env = "NIXPKGS_NOTIFIER_DB_PATH", default_value = "state.db")]
    pub db_path: PathBuf,

    /// Poll interval in seconds for GitHub checks.
    #[arg(
        long,
        env = "NIXPKGS_NOTIFIER_POLL_INTERVAL_SECS",
        default_value_t = 300
    )]
    pub poll_interval_secs: u64,

    /// Path to a file containing the Discord webhook URL.
    #[arg(long, env = "NIXPKGS_NOTIFIER_DISCORD_WEBHOOK_URL_FILE")]
    pub discord_webhook_url_file: PathBuf,

    /// Optional path to a file containing a GitHub personal access token.
    #[arg(long, env = "NIXPKGS_NOTIFIER_GITHUB_TOKEN_FILE")]
    pub github_token_file: Option<PathBuf>,

    /// Seed items (number, #number, or GitHub URL) to register at daemon startup.
    #[arg(long = "watch")]
    pub watch: Vec<String>,
}

#[derive(Debug, Clone, Subcommand)]
pub enum Commands {
    /// Run the polling daemon and local HTTP API server.
    Serve(ServeArgs),
    /// Register a NixOS/nixpkgs pull request or issue for tracking.
    Add {
        /// Item number, #number, or NixOS/nixpkgs GitHub URL.
        input: String,
    },
    /// List watched items filtered by tracking status.
    List {
        /// Filter items by tracking status (active, completed, or all).
        #[arg(long, default_value = "active")]
        status: ItemStatusFilter,
    },
    /// Stop watching an item and remove it from monitoring.
    Remove {
        /// Pull request or issue number to remove.
        number: u64,
    },
    /// Show recent milestone events and notification delivery status.
    Events {
        /// Maximum number of recent events to return.
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Trigger an immediate GitHub poll cycle and webhook outbox flush.
    Poll,
}

pub async fn run_client_command(
    api_url: &str,
    command: &Commands,
    out: &mut dyn Write,
) -> anyhow::Result<()> {
    let base_url = api_url.trim_end_matches('/');
    let client = reqwest::Client::builder()
        .user_agent(concat!(
            env!("CARGO_PKG_NAME"),
            "/",
            env!("CARGO_PKG_VERSION")
        ))
        .build()
        .context("Failed to initialize HTTP client")?;

    match command {
        Commands::Serve(_) => {
            anyhow::bail!("serve subcommand must run through the daemon entrypoint");
        }
        Commands::Add { input } => {
            let url = format!("{base_url}/api/v1/items");
            let request = client.post(&url).json(&AddItemRequest {
                input: input.clone(),
            });
            let response = send_request(request, api_url).await?;
            let summary: WatchedItemSummary = response
                .json()
                .await
                .context("Failed to decode watched item response from daemon")?;
            write_added_item(out, &summary)?;
        }
        Commands::List { status } => {
            let url = format!("{base_url}/api/v1/items");
            let request = client.get(&url).query(&[("status", status.as_str())]);
            let response = send_request(request, api_url).await?;
            let items: Vec<WatchedItemSummary> = response
                .json()
                .await
                .context("Failed to decode item list response from daemon")?;
            write_item_list(out, &items)?;
        }
        Commands::Remove { number } => {
            let url = format!("{base_url}/api/v1/items/{number}");
            let request = client.delete(&url);
            let _response = send_request(request, api_url).await?;
            writeln!(out, "Removed item #{number}.")?;
        }
        Commands::Events { limit } => {
            let url = format!("{base_url}/api/v1/events");
            let request = client.get(&url).query(&[("limit", *limit)]);
            let response = send_request(request, api_url).await?;
            let events: Vec<EventLogEntry> = response
                .json()
                .await
                .context("Failed to decode event log response from daemon")?;
            write_event_list(out, &events)?;
        }
        Commands::Poll => {
            let url = format!("{base_url}/api/v1/poll");
            let request = client.post(&url);
            let response = send_request(request, api_url).await?;
            let report: PollCycleReport = response
                .json()
                .await
                .context("Failed to decode poll report response from daemon")?;
            write_poll_report(out, &report)?;
        }
    }

    Ok(())
}

async fn send_request(
    request: reqwest::RequestBuilder,
    api_url: &str,
) -> anyhow::Result<reqwest::Response> {
    let response = request.send().await.map_err(|err| {
        anyhow::anyhow!("Cannot reach nixpkgs-notifier daemon at {api_url}: {err}")
    })?;
    ensure_success(response).await
}

async fn ensure_success(response: reqwest::Response) -> anyhow::Result<reqwest::Response> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }

    let code = status.as_u16();
    let bytes = response.bytes().await.unwrap_or_default();
    if let Ok(body) = serde_json::from_slice::<ApiErrorBody>(&bytes) {
        anyhow::bail!("Daemon error (HTTP {code}): {}", body.error);
    }

    let fallback = String::from_utf8_lossy(&bytes).trim().to_string();
    if fallback.is_empty() {
        anyhow::bail!("Daemon error (HTTP {code})");
    }
    anyhow::bail!("Daemon error (HTTP {code}): {fallback}");
}

fn format_milestones_detail(milestones: &[MilestoneEvent]) -> String {
    if milestones.is_empty() {
        return "none".to_string();
    }

    milestones
        .iter()
        .map(|event| {
            if event.is_baseline {
                format!("{} (baseline)", event.milestone.as_str())
            } else {
                event.milestone.as_str().to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn format_milestones_compact(milestones: &[MilestoneEvent]) -> String {
    if milestones.is_empty() {
        return "none".to_string();
    }

    milestones
        .iter()
        .map(|event| event.milestone.as_str())
        .collect::<Vec<_>>()
        .join(",")
}

fn write_added_item(out: &mut dyn Write, summary: &WatchedItemSummary) -> std::io::Result<()> {
    let item = &summary.item;
    writeln!(
        out,
        "Watching #{} ({}): {}",
        item.number, item.kind, item.title
    )?;
    match item.base_ref.as_deref() {
        Some(base) => writeln!(
            out,
            "  Status: {} (state: {}, base: {base})",
            item.tracking_status, item.state
        )?,
        None => writeln!(
            out,
            "  Status: {} (state: {})",
            item.tracking_status, item.state
        )?,
    }
    writeln!(
        out,
        "  Milestones: {}",
        format_milestones_detail(&summary.milestones)
    )?;
    writeln!(out, "  URL: {}", item.html_url)?;
    Ok(())
}

fn write_item_list(out: &mut dyn Write, items: &[WatchedItemSummary]) -> std::io::Result<()> {
    if items.is_empty() {
        return writeln!(out, "No watched items.");
    }

    let rows: Vec<[String; 6]> = items
        .iter()
        .map(|summary| {
            let item = &summary.item;
            [
                format!("#{}", item.number),
                item.kind.as_str().to_string(),
                item.state.as_str().to_string(),
                item.tracking_status.as_str().to_string(),
                format_milestones_compact(&summary.milestones),
                item.title.clone(),
            ]
        })
        .collect();

    let headers = ["ITEM", "KIND", "STATE", "STATUS", "MILESTONES", "TITLE"];
    write_table(out, &headers, &rows)
}

fn write_event_list(out: &mut dyn Write, events: &[EventLogEntry]) -> std::io::Result<()> {
    if events.is_empty() {
        return writeln!(out, "No recorded events.");
    }

    let rows: Vec<[String; 5]> = events
        .iter()
        .map(|entry| {
            [
                entry
                    .reached_at
                    .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                format!("#{}", entry.item_number),
                entry.milestone.as_str().to_string(),
                entry.delivery_status.as_str().to_string(),
                entry.item_title.clone(),
            ]
        })
        .collect();

    let headers = ["TIMESTAMP", "ITEM", "MILESTONE", "DELIVERY", "TITLE"];
    write_table(out, &headers, &rows)
}

fn write_poll_report(out: &mut dyn Write, report: &PollCycleReport) -> std::io::Result<()> {
    writeln!(
        out,
        "Poll complete: checked {} item(s), recorded {} milestone(s), sent {} notification(s), retried {} notification(s).",
        report.items_checked,
        report.milestones_recorded,
        report.notifications_sent,
        report.notifications_retried,
    )
}

fn write_table<const N: usize>(
    out: &mut dyn Write,
    headers: &[&str; N],
    rows: &[[String; N]],
) -> std::io::Result<()> {
    let mut widths = [0usize; N];
    for (idx, header) in headers.iter().enumerate() {
        widths[idx] = header.len();
    }
    for row in rows {
        for (idx, cell) in row.iter().enumerate() {
            widths[idx] = widths[idx].max(cell.len());
        }
    }

    for (idx, header) in headers.iter().enumerate() {
        if idx + 1 == N {
            writeln!(out, "{header}")?;
        } else {
            write!(out, "{header:<width$}  ", width = widths[idx])?;
        }
    }

    for row in rows {
        for (idx, cell) in row.iter().enumerate() {
            if idx + 1 == N {
                writeln!(out, "{cell}")?;
            } else {
                write!(out, "{cell:<width$}  ", width = widths[idx])?;
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use axum::extract::{Path, Query, State};
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    use axum::routing::{delete, get, post};
    use axum::{Json, Router};
    use chrono::{TimeZone, Utc};

    use crate::domain::{
        DeliveryStatus, ItemKind, ItemState, Milestone, TrackingStatus, WatchedItem,
    };

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    struct EnvReset {
        keys: Vec<&'static str>,
    }

    impl Drop for EnvReset {
        fn drop(&mut self) {
            for key in &self.keys {
                // SAFETY: Protected by ENV_LOCK across tests in this module.
                unsafe {
                    std::env::remove_var(key);
                }
            }
        }
    }

    fn sample_pr_summary() -> WatchedItemSummary {
        let ts = Utc.with_ymd_and_hms(2026, 5, 1, 10, 0, 0).unwrap();
        WatchedItemSummary {
            item: WatchedItem {
                number: 351234,
                kind: ItemKind::Pr,
                title: "hello: 2.12.1 -> 2.12.2".to_string(),
                html_url: "https://github.com/NixOS/nixpkgs/pull/351234".to_string(),
                state: ItemState::Closed,
                base_ref: Some("master".to_string()),
                merge_commit_sha: Some("deadbeef".to_string()),
                tracks_unstable: true,
                tracking_status: TrackingStatus::Active,
                etag: None,
                added_at: ts,
                updated_at: ts,
            },
            milestones: vec![MilestoneEvent {
                id: 1,
                item_number: 351234,
                milestone: Milestone::PrMerged,
                is_baseline: true,
                reached_at: ts,
                delivery_status: DeliveryStatus::SkippedBaseline,
                delivery_attempts: 0,
                next_attempt_at: None,
                last_error: None,
                delivered_at: None,
            }],
        }
    }

    fn sample_event_entry() -> EventLogEntry {
        let reached = Utc.with_ymd_and_hms(2026, 5, 1, 12, 30, 0).unwrap();
        EventLogEntry {
            id: 2,
            item_number: 351234,
            item_kind: ItemKind::Pr,
            item_title: "hello: 2.12.1 -> 2.12.2".to_string(),
            html_url: "https://github.com/NixOS/nixpkgs/pull/351234".to_string(),
            milestone: Milestone::PrNixosUnstable,
            is_baseline: false,
            reached_at: reached,
            delivery_status: DeliveryStatus::Delivered,
            delivered_at: Some(reached),
            last_error: None,
        }
    }

    #[test]
    fn parses_cli_subcommands_and_defaults() {
        let _guard = ENV_LOCK.lock().unwrap();

        let cli = Cli::try_parse_from([
            "nixpkgs-notifier",
            "serve",
            "--discord-webhook-url-file",
            "/run/secrets/discord",
            "--watch",
            "351234",
            "--watch",
            "#351235",
        ])
        .unwrap();

        assert_eq!(cli.api_url, DEFAULT_API_URL);
        match cli.command {
            Commands::Serve(args) => {
                assert_eq!(args.listen, DEFAULT_LISTEN_ADDR);
                assert_eq!(args.db_path, PathBuf::from("state.db"));
                assert_eq!(args.poll_interval_secs, 300);
                assert_eq!(
                    args.discord_webhook_url_file,
                    PathBuf::from("/run/secrets/discord")
                );
                assert!(args.github_token_file.is_none());
                assert_eq!(args.watch, vec!["351234", "#351235"]);
            }
            other => panic!("expected Serve, got {other:?}"),
        }

        let list_default = Cli::try_parse_from(["nixpkgs-notifier", "list"]).unwrap();
        match list_default.command {
            Commands::List { status } => assert_eq!(status, ItemStatusFilter::Active),
            other => panic!("expected List, got {other:?}"),
        }

        let list_global_after = Cli::try_parse_from([
            "nixpkgs-notifier",
            "list",
            "--status",
            "completed",
            "--api-url",
            "http://127.0.0.1:9999",
        ])
        .unwrap();
        assert_eq!(list_global_after.api_url, "http://127.0.0.1:9999");
        match list_global_after.command {
            Commands::List { status } => assert_eq!(status, ItemStatusFilter::Completed),
            other => panic!("expected List, got {other:?}"),
        }

        let add_hash = Cli::try_parse_from(["nixpkgs-notifier", "add", "#351234"]).unwrap();
        match add_hash.command {
            Commands::Add { input } => assert_eq!(input, "#351234"),
            other => panic!("expected Add, got {other:?}"),
        }

        let remove_cmd = Cli::try_parse_from(["nixpkgs-notifier", "remove", "351234"]).unwrap();
        match remove_cmd.command {
            Commands::Remove { number } => assert_eq!(number, 351234),
            other => panic!("expected Remove, got {other:?}"),
        }

        let events_default = Cli::try_parse_from(["nixpkgs-notifier", "events"]).unwrap();
        match events_default.command {
            Commands::Events { limit } => assert_eq!(limit, 20),
            other => panic!("expected Events, got {other:?}"),
        }

        let poll_default = Cli::try_parse_from(["nixpkgs-notifier", "poll"]).unwrap();
        assert_eq!(poll_default.api_url, DEFAULT_API_URL);
        assert!(matches!(poll_default.command, Commands::Poll));

        let poll_with_url = Cli::try_parse_from([
            "nixpkgs-notifier",
            "poll",
            "--api-url",
            "http://127.0.0.1:7777",
        ])
        .unwrap();
        assert_eq!(poll_with_url.api_url, "http://127.0.0.1:7777");
        assert!(matches!(poll_with_url.command, Commands::Poll));

        assert!(Cli::try_parse_from(["nixpkgs-notifier", "poll", "unexpected-arg"]).is_err());
        assert!(Cli::try_parse_from(["nixpkgs-notifier", "list", "--status", "invalid"]).is_err());
    }

    #[test]
    fn parses_cli_options_from_environment_variables() {
        let _guard = ENV_LOCK.lock().unwrap();
        let vars = [
            ("NIXPKGS_NOTIFIER_API_URL", "http://127.0.0.1:9876"),
            ("NIXPKGS_NOTIFIER_LISTEN", "127.0.0.1:9876"),
            (
                "NIXPKGS_NOTIFIER_DB_PATH",
                "/var/lib/nixpkgs-notifier/db.sqlite",
            ),
            ("NIXPKGS_NOTIFIER_POLL_INTERVAL_SECS", "120"),
            (
                "NIXPKGS_NOTIFIER_DISCORD_WEBHOOK_URL_FILE",
                "/run/credentials/discord",
            ),
            (
                "NIXPKGS_NOTIFIER_GITHUB_TOKEN_FILE",
                "/run/credentials/github",
            ),
        ];
        let _reset = EnvReset {
            keys: vars.iter().map(|(k, _)| *k).collect(),
        };
        for (key, value) in vars {
            // SAFETY: Protected by ENV_LOCK across tests in this module.
            unsafe {
                std::env::set_var(key, value);
            }
        }

        let cli = Cli::try_parse_from(["nixpkgs-notifier", "serve"]).unwrap();
        assert_eq!(cli.api_url, "http://127.0.0.1:9876");
        match cli.command {
            Commands::Serve(args) => {
                assert_eq!(args.listen, "127.0.0.1:9876");
                assert_eq!(
                    args.db_path,
                    PathBuf::from("/var/lib/nixpkgs-notifier/db.sqlite")
                );
                assert_eq!(args.poll_interval_secs, 120);
                assert_eq!(
                    args.discord_webhook_url_file,
                    PathBuf::from("/run/credentials/discord")
                );
                assert_eq!(
                    args.github_token_file,
                    Some(PathBuf::from("/run/credentials/github"))
                );
            }
            other => panic!("expected Serve, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn reports_unreachable_daemon_with_target_url() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);

        let api_url = format!("http://{addr}");
        let mut out = Vec::new();
        let err = run_client_command(
            &api_url,
            &Commands::List {
                status: ItemStatusFilter::Active,
            },
            &mut out,
        )
        .await
        .unwrap_err();

        let msg = err.to_string();
        assert!(
            msg.contains("Cannot reach nixpkgs-notifier daemon"),
            "unexpected error: {msg}"
        );
        assert!(
            msg.contains(&api_url),
            "error did not contain {api_url}: {msg}"
        );
    }

    #[derive(Default)]
    struct MockDaemonState {
        items: Vec<WatchedItemSummary>,
        events: Vec<EventLogEntry>,
        last_status_query: Option<String>,
        last_events_limit: Option<usize>,
        poll_report: PollCycleReport,
        fail_poll: bool,
        poll_calls: usize,
    }

    async fn spawn_mock_daemon(state: Arc<Mutex<MockDaemonState>>) -> String {
        async fn add_item(
            State(state): State<Arc<Mutex<MockDaemonState>>>,
            Json(req): Json<AddItemRequest>,
        ) -> impl IntoResponse {
            if req.input == "bad" {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(
                        serde_json::to_value(ApiErrorBody {
                            error: "invalid item input 'bad'".to_string(),
                        })
                        .unwrap(),
                    ),
                );
            }
            let summary = sample_pr_summary();
            state.lock().unwrap().items.push(summary.clone());
            (
                StatusCode::CREATED,
                Json(serde_json::to_value(summary).unwrap()),
            )
        }

        async fn list_items(
            State(state): State<Arc<Mutex<MockDaemonState>>>,
            Query(params): Query<HashMap<String, String>>,
        ) -> impl IntoResponse {
            let mut guard = state.lock().unwrap();
            guard.last_status_query = params.get("status").cloned();
            Json(guard.items.clone())
        }

        async fn remove_item(
            State(state): State<Arc<Mutex<MockDaemonState>>>,
            Path(number): Path<u64>,
        ) -> impl IntoResponse {
            let mut guard = state.lock().unwrap();
            let before = guard.items.len();
            guard.items.retain(|s| s.item.number != number);
            if guard.items.len() == before {
                return (
                    StatusCode::NOT_FOUND,
                    Json(ApiErrorBody {
                        error: format!("item #{number} is not watched"),
                    }),
                )
                    .into_response();
            }
            StatusCode::NO_CONTENT.into_response()
        }

        async fn list_events(
            State(state): State<Arc<Mutex<MockDaemonState>>>,
            Query(params): Query<HashMap<String, String>>,
        ) -> impl IntoResponse {
            let mut guard = state.lock().unwrap();
            guard.last_events_limit = params.get("limit").and_then(|v| v.parse().ok());
            let limit = guard.last_events_limit.unwrap_or(20);
            let slice: Vec<EventLogEntry> = guard.events.iter().take(limit).cloned().collect();
            Json(slice)
        }

        async fn trigger_poll(
            State(state): State<Arc<Mutex<MockDaemonState>>>,
        ) -> impl IntoResponse {
            let mut guard = state.lock().unwrap();
            guard.poll_calls += 1;
            if guard.fail_poll {
                return (
                    StatusCode::BAD_GATEWAY,
                    Json(ApiErrorBody {
                        error: "GitHub upstream error: HTTP 503".to_string(),
                    }),
                )
                    .into_response();
            }
            (StatusCode::OK, Json(guard.poll_report.clone())).into_response()
        }

        let app = Router::new()
            .route("/api/v1/items", get(list_items).post(add_item))
            .route("/api/v1/items/{number}", delete(remove_item))
            .route("/api/v1/events", get(list_events))
            .route("/api/v1/poll", post(trigger_poll))
            .with_state(state);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn formats_add_list_events_remove_and_api_errors() {
        let state = Arc::new(Mutex::new(MockDaemonState::default()));
        let base_url = spawn_mock_daemon(Arc::clone(&state)).await;
        // Include a trailing slash to verify base URL normalization.
        let base_url_with_slash = format!("{base_url}/");

        // Empty list and empty events before adding items.
        let mut out = Vec::new();
        run_client_command(
            &base_url_with_slash,
            &Commands::List {
                status: ItemStatusFilter::Active,
            },
            &mut out,
        )
        .await
        .unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "No watched items.\n");
        assert_eq!(
            state.lock().unwrap().last_status_query.as_deref(),
            Some("active")
        );

        let mut out = Vec::new();
        run_client_command(&base_url, &Commands::Events { limit: 15 }, &mut out)
            .await
            .unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "No recorded events.\n");
        assert_eq!(state.lock().unwrap().last_events_limit, Some(15));

        // Add item and inspect baseline formatting.
        let mut out = Vec::new();
        run_client_command(
            &base_url_with_slash,
            &Commands::Add {
                input: "351234".to_string(),
            },
            &mut out,
        )
        .await
        .unwrap();
        let add_text = String::from_utf8(out).unwrap();
        assert!(add_text.contains("#351234"), "got: {add_text}");
        assert!(add_text.contains("(pr)"), "got: {add_text}");
        assert!(
            add_text.contains("hello: 2.12.1 -> 2.12.2"),
            "got: {add_text}"
        );
        assert!(add_text.contains("Status: active"), "got: {add_text}");
        assert!(add_text.contains("pr_merged (baseline)"), "got: {add_text}");

        // List items with populated entry.
        let mut out = Vec::new();
        run_client_command(
            &base_url,
            &Commands::List {
                status: ItemStatusFilter::All,
            },
            &mut out,
        )
        .await
        .unwrap();
        let list_text = String::from_utf8(out).unwrap();
        assert!(list_text.contains("ITEM"), "got: {list_text}");
        assert!(list_text.contains("#351234"), "got: {list_text}");
        assert!(list_text.contains("pr"), "got: {list_text}");
        assert!(list_text.contains("closed"), "got: {list_text}");
        assert!(list_text.contains("active"), "got: {list_text}");
        assert!(list_text.contains("pr_merged"), "got: {list_text}");
        assert!(
            list_text.contains("hello: 2.12.1 -> 2.12.2"),
            "got: {list_text}"
        );
        assert_eq!(
            state.lock().unwrap().last_status_query.as_deref(),
            Some("all")
        );

        // Populate an event and verify Events table output.
        state.lock().unwrap().events.push(sample_event_entry());
        let mut out = Vec::new();
        run_client_command(&base_url, &Commands::Events { limit: 5 }, &mut out)
            .await
            .unwrap();
        let events_text = String::from_utf8(out).unwrap();
        assert!(
            events_text.contains("2026-05-01T12:30:00Z"),
            "got: {events_text}"
        );
        assert!(events_text.contains("#351234"), "got: {events_text}");
        assert!(
            events_text.contains("pr_nixos_unstable"),
            "got: {events_text}"
        );
        assert!(events_text.contains("delivered"), "got: {events_text}");
        assert!(
            events_text.contains("hello: 2.12.1 -> 2.12.2"),
            "got: {events_text}"
        );

        // Remove existing item.
        let mut out = Vec::new();
        run_client_command(&base_url, &Commands::Remove { number: 351234 }, &mut out)
            .await
            .unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "Removed item #351234.\n");

        // Removing again surfaces HTTP 404 ApiErrorBody cleanly.
        let mut out = Vec::new();
        let err = run_client_command(&base_url, &Commands::Remove { number: 351234 }, &mut out)
            .await
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            "Daemon error (HTTP 404): item #351234 is not watched"
        );

        // Trigger manual poll and verify summary line formatting.
        state.lock().unwrap().poll_report = PollCycleReport {
            items_checked: 3,
            milestones_recorded: 2,
            notifications_sent: 1,
            notifications_retried: 1,
        };
        let mut out = Vec::new();
        run_client_command(&base_url_with_slash, &Commands::Poll, &mut out)
            .await
            .unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "Poll complete: checked 3 item(s), recorded 2 milestone(s), sent 1 notification(s), retried 1 notification(s).\n"
        );
        assert_eq!(state.lock().unwrap().poll_calls, 1);

        // Poll error surfaces daemon ApiErrorBody cleanly.
        state.lock().unwrap().fail_poll = true;
        let mut out = Vec::new();
        let poll_err = run_client_command(&base_url, &Commands::Poll, &mut out)
            .await
            .unwrap_err();
        assert_eq!(
            poll_err.to_string(),
            "Daemon error (HTTP 502): GitHub upstream error: HTTP 503"
        );
    }
}
