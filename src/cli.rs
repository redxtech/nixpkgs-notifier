use std::io::Write;
use std::path::PathBuf;

use anyhow::Context;
use clap::{Args, Parser, Subcommand};

use crate::config::CliServeOverrides;
pub use crate::config::{DEFAULT_API_URL, DEFAULT_LISTEN_ADDR};
use crate::domain::{
    AddItemRequest, ApiErrorBody, DomainError, EventLogEntry, ItemStatusFilter, MilestoneEvent,
    PollCycleReport, WatchedItemSummary, parse_item_input, validate_repo_slug,
};

#[derive(Debug, Clone, Parser)]
#[command(
    name = "nixpkgs-notifier",
    version,
    about = "Track GitHub pull requests and issues and send Discord webhook notifications"
)]
pub struct Cli {
    /// Base HTTP URL of the nixpkgs-notifier daemon [env: NIXPKGS_NOTIFIER_API_URL] [default: http://127.0.0.1:8787].
    #[arg(long, global = true)]
    pub api_url: Option<String>,

    /// Path to a TOML configuration file [env: NIXPKGS_NOTIFIER_CONFIG] [default: $XDG_CONFIG_HOME/nixpkgs-notifier/config.toml].
    #[arg(long, global = true)]
    pub config: Option<PathBuf>,

    /// Bearer API key for protected daemon endpoints [env: NIXPKGS_NOTIFIER_API_KEY].
    #[arg(long, global = true, conflicts_with = "api_key_file")]
    pub api_key: Option<String>,

    /// Path to a file containing the Bearer API key [env: NIXPKGS_NOTIFIER_API_KEY_FILE].
    #[arg(long, global = true)]
    pub api_key_file: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Debug, Clone, Default, Args)]
pub struct ServeArgs {
    /// TCP socket address for the local HTTP server [env: NIXPKGS_NOTIFIER_LISTEN] [default: 127.0.0.1:8787].
    #[arg(long)]
    pub listen: Option<String>,

    /// Path to the SQLite database file [env: NIXPKGS_NOTIFIER_DB_PATH] [default: state.db].
    #[arg(long)]
    pub db_path: Option<PathBuf>,

    /// Poll interval in seconds for GitHub checks [env: NIXPKGS_NOTIFIER_POLL_INTERVAL_SECS] [default: 300].
    #[arg(long)]
    pub poll_interval_secs: Option<u64>,

    /// Discord webhook URL string [env: NIXPKGS_NOTIFIER_DISCORD_WEBHOOK_URL].
    #[arg(long, conflicts_with = "discord_webhook_url_file")]
    pub discord_webhook_url: Option<String>,

    /// Path to a file containing the Discord webhook URL [env: NIXPKGS_NOTIFIER_DISCORD_WEBHOOK_URL_FILE].
    #[arg(long)]
    pub discord_webhook_url_file: Option<PathBuf>,

    /// Optional GitHub personal access token string [env: NIXPKGS_NOTIFIER_GITHUB_TOKEN].
    #[arg(long, conflicts_with = "github_token_file")]
    pub github_token: Option<String>,

    /// Optional path to a file containing a GitHub personal access token [env: NIXPKGS_NOTIFIER_GITHUB_TOKEN_FILE].
    #[arg(long)]
    pub github_token_file: Option<PathBuf>,

    /// Default GitHub repository slug (owner/repo) for bare numbers [env: NIXPKGS_NOTIFIER_DEFAULT_REPO] [default: NixOS/nixpkgs].
    #[arg(long)]
    pub default_repo: Option<String>,

    /// Comma-separated downstream target branches for the default repository [env: NIXPKGS_NOTIFIER_BRANCHES].
    #[arg(long, value_delimiter = ',')]
    pub branches: Option<Vec<String>>,

    /// Disable downstream branch tracking for the default repository (`branches = []`).
    #[arg(long, conflicts_with = "branches")]
    pub no_branches: bool,

    /// Comma-separated base branches eligible for downstream branch tracking [env: NIXPKGS_NOTIFIER_BASE_BRANCHES].
    #[arg(long, value_delimiter = ',')]
    pub base_branches: Option<Vec<String>>,

    /// Comma-separated notification event triggers (`pr_merged`, `pr_branch`, `branch:<name>`, `pr_closed`, `issue_closed`, `all`, `none`) [env: NIXPKGS_NOTIFIER_EVENTS].
    #[arg(long, value_delimiter = ',')]
    pub events: Option<Vec<String>>,

    /// Send a Discord webhook notification when adding a new item [env: NIXPKGS_NOTIFIER_NOTIFY_ON_ADD] [default: true].
    #[arg(long, conflicts_with = "no_notify_on_add")]
    pub notify_on_add: bool,

    /// Disable Discord webhook notifications when adding a new item.
    #[arg(long, conflicts_with = "notify_on_add")]
    pub no_notify_on_add: bool,

    /// Seed items (number, #number, owner/repo#number, or GitHub URL) to register at startup [env: NIXPKGS_NOTIFIER_WATCH].
    #[arg(long = "watch")]
    pub watch: Vec<String>,
}

impl ServeArgs {
    pub fn to_overrides(&self, global_config: Option<PathBuf>) -> CliServeOverrides {
        let notify_on_add = if self.notify_on_add {
            Some(true)
        } else if self.no_notify_on_add {
            Some(false)
        } else {
            None
        };
        CliServeOverrides {
            config_file: global_config,
            listen: self.listen.clone(),
            db_path: self.db_path.clone(),
            poll_interval_secs: self.poll_interval_secs,
            discord_webhook_url: self.discord_webhook_url.clone(),
            discord_webhook_url_file: self.discord_webhook_url_file.clone(),
            github_token: self.github_token.clone(),
            github_token_file: self.github_token_file.clone(),
            api_key: None,
            api_key_file: None,
            default_repo: self.default_repo.clone(),
            branches: self.branches.clone(),
            no_branches: self.no_branches,
            base_branches: self.base_branches.clone(),
            events: self.events.clone(),
            notify_on_add,
            watch: self.watch.clone(),
        }
    }

    pub fn to_overrides_with_auth(
        &self,
        global_config: Option<PathBuf>,
        api_key: Option<String>,
        api_key_file: Option<PathBuf>,
    ) -> CliServeOverrides {
        let mut overrides = self.to_overrides(global_config);
        overrides.api_key = api_key;
        overrides.api_key_file = api_key_file;
        overrides
    }
}

#[derive(Debug, Clone, Subcommand)]
#[allow(clippy::large_enum_variant)]
pub enum Commands {
    /// Run the polling daemon and local HTTP API server.
    Serve(ServeArgs),
    /// Register a GitHub pull request or issue for tracking.
    Add {
        /// Item number, #number, owner/repo#number, or GitHub PR/issue URL.
        input: String,
    },
    /// List watched items filtered by tracking status and optional repository.
    List {
        /// Filter items by tracking status (active, completed, or all).
        #[arg(long, default_value = "active")]
        status: ItemStatusFilter,

        /// Optional repository filter (`owner/repo`).
        #[arg(long)]
        repo: Option<String>,
    },
    /// Stop watching an item and remove it from monitoring.
    Remove {
        /// Item number, #number, owner/repo#number, or GitHub PR/issue URL to remove.
        target: String,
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

#[derive(Debug, Clone, PartialEq, Eq)]
enum RemoveTarget {
    DefaultRepo {
        number: u64,
    },
    ExplicitRepo {
        owner: String,
        repo: String,
        number: u64,
    },
}

fn parse_remove_target(raw: &str) -> Result<RemoveTarget, DomainError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(DomainError::InvalidInput(raw.to_string()));
    }

    let number_candidate = trimmed.strip_prefix('#').unwrap_or(trimmed);
    if !number_candidate.is_empty() && number_candidate.bytes().all(|b| b.is_ascii_digit()) {
        let number = number_candidate
            .parse::<u64>()
            .map_err(|_| DomainError::InvalidInput(raw.to_string()))?;
        if number == 0 {
            return Err(DomainError::InvalidInput(raw.to_string()));
        }
        return Ok(RemoveTarget::DefaultRepo { number });
    }

    let parsed = parse_item_input(trimmed)?;
    let (owner, repo) = parsed
        .repo
        .split_once('/')
        .ok_or_else(|| DomainError::InvalidRepo(parsed.repo.clone()))?;

    Ok(RemoveTarget::ExplicitRepo {
        owner: owner.to_string(),
        repo: repo.to_string(),
        number: parsed.number,
    })
}

pub async fn run_client_command(
    api_url: &str,
    command: &Commands,
    out: &mut dyn Write,
) -> anyhow::Result<()> {
    run_client_command_with_auth(api_url, None, command, out).await
}

pub async fn run_client_command_with_auth(
    api_url: &str,
    api_key: Option<&str>,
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
            let response = send_request(request, api_url, api_key).await?;
            let summary: WatchedItemSummary = response
                .json()
                .await
                .context("Failed to decode watched item response from daemon")?;
            write_added_item(out, &summary)?;
        }
        Commands::List { status, repo } => {
            let url = format!("{base_url}/api/v1/items");
            let mut query_params = vec![("status", status.as_str().to_string())];
            if let Some(raw_repo) = repo.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                let slug = validate_repo_slug(raw_repo)?;
                query_params.push(("repo", slug));
            }
            let request = client.get(&url).query(&query_params);
            let response = send_request(request, api_url, api_key).await?;
            let items: Vec<WatchedItemSummary> = response
                .json()
                .await
                .context("Failed to decode item list response from daemon")?;
            write_item_list(out, &items)?;
        }
        Commands::Remove { target } => match parse_remove_target(target)? {
            RemoveTarget::DefaultRepo { number } => {
                let url = format!("{base_url}/api/v1/items/{number}");
                let request = client.delete(&url);
                let _response = send_request(request, api_url, api_key).await?;
                writeln!(out, "Removed item #{number}.")?;
            }
            RemoveTarget::ExplicitRepo {
                owner,
                repo,
                number,
            } => {
                let url = format!("{base_url}/api/v1/items/{owner}/{repo}/{number}");
                let request = client.delete(&url);
                let _response = send_request(request, api_url, api_key).await?;
                writeln!(out, "Removed item {owner}/{repo}#{number}.")?;
            }
        },
        Commands::Events { limit } => {
            let url = format!("{base_url}/api/v1/events");
            let request = client.get(&url).query(&[("limit", *limit)]);
            let response = send_request(request, api_url, api_key).await?;
            let events: Vec<EventLogEntry> = response
                .json()
                .await
                .context("Failed to decode event log response from daemon")?;
            write_event_list(out, &events)?;
        }
        Commands::Poll => {
            let url = format!("{base_url}/api/v1/poll");
            let request = client.post(&url);
            let response = send_request(request, api_url, api_key).await?;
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
    mut request: reqwest::RequestBuilder,
    api_url: &str,
    api_key: Option<&str>,
) -> anyhow::Result<reqwest::Response> {
    if let Some(key) = api_key.map(str::trim).filter(|k| !k.is_empty()) {
        request = request.bearer_auth(key);
    }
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
            let code = event.milestone.as_code();
            if event.is_baseline {
                format!("{code} (baseline)")
            } else {
                code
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
        .map(|event| event.milestone.as_code())
        .collect::<Vec<_>>()
        .join(",")
}

fn write_added_item(out: &mut dyn Write, summary: &WatchedItemSummary) -> std::io::Result<()> {
    let item = &summary.item;
    writeln!(
        out,
        "Watching {}#{} ({}): {}",
        item.repo, item.number, item.kind, item.title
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
    if !summary.target_branches.is_empty() {
        writeln!(
            out,
            "  Target branches: {}",
            summary.target_branches.join(", ")
        )?;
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
                format!("{}#{}", item.repo, item.number),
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
                format!("{}#{}", entry.repo, entry.item_number),
                entry.milestone.as_code(),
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
    use std::fs;
    use std::sync::{Arc, Mutex};

    use axum::extract::{Path, Query, State};
    use axum::http::{HeaderMap, StatusCode, header};
    use axum::response::IntoResponse;
    use axum::routing::{delete, get, post};
    use axum::{Json, Router};
    use chrono::{TimeZone, Utc};
    use clap::CommandFactory;
    use tempfile::NamedTempFile;

    use crate::config::{AppConfig, resolve_client_api_url_with_env};
    use crate::domain::{
        DEFAULT_REPO, DeliveryStatus, ItemKind, ItemState, Milestone, TrackingStatus, WatchedItem,
        parse_item_input_with_repo,
    };

    fn sample_summary(repo: &str, number: u64, title: &str) -> WatchedItemSummary {
        let ts = Utc.with_ymd_and_hms(2026, 5, 1, 10, 0, 0).unwrap();
        WatchedItemSummary {
            item: WatchedItem {
                repo: repo.to_string(),
                number,
                kind: ItemKind::Pr,
                title: title.to_string(),
                html_url: format!("https://github.com/{repo}/pull/{number}"),
                state: ItemState::Closed,
                base_ref: Some("master".to_string()),
                merge_commit_sha: Some("deadbeef".to_string()),
                tracks_branches: true,
                tracking_status: TrackingStatus::Active,
                etag: None,
                added_at: ts,
                updated_at: ts,
            },
            target_branches: vec!["nixpkgs-unstable".to_string(), "nixos-unstable".to_string()],
            milestones: vec![MilestoneEvent {
                id: 1,
                repo: repo.to_string(),
                item_number: number,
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
            repo: "nix-community/home-manager".to_string(),
            item_number: 5432,
            item_kind: ItemKind::Pr,
            item_title: "zsh: add plugin option".to_string(),
            html_url: "https://github.com/nix-community/home-manager/pull/5432".to_string(),
            milestone: Milestone::branch("release-25.05"),
            is_baseline: false,
            reached_at: reached,
            delivery_status: DeliveryStatus::Delivered,
            delivered_at: Some(reached),
            last_error: None,
        }
    }

    #[test]
    fn clap_command_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn parses_cli_subcommands_global_flags_and_multi_repo_options() {
        // Global --config and --api-url work both before and after subcommands.
        let cli_before = Cli::try_parse_from([
            "nixpkgs-notifier",
            "--config",
            "/etc/nixpkgs-notifier/config.toml",
            "serve",
            "--discord-webhook-url-file",
            "/run/secrets/discord",
            "--default-repo",
            "acme/webapp",
            "--branches",
            "staging,production",
            "--base-branches",
            "main,develop",
            "--events",
            "pr_merged,branch:production",
            "--watch",
            "42",
            "--watch",
            "NixOS/nixpkgs#351234",
        ])
        .unwrap();

        assert!(cli_before.api_url.is_none());
        assert_eq!(
            cli_before.config,
            Some(PathBuf::from("/etc/nixpkgs-notifier/config.toml"))
        );
        match cli_before.command {
            Commands::Serve(args) => {
                assert!(args.listen.is_none());
                assert!(args.db_path.is_none());
                assert!(args.poll_interval_secs.is_none());
                assert_eq!(
                    args.discord_webhook_url_file,
                    Some(PathBuf::from("/run/secrets/discord"))
                );
                assert!(args.github_token_file.is_none());
                assert_eq!(args.default_repo.as_deref(), Some("acme/webapp"));
                assert_eq!(
                    args.branches,
                    Some(vec!["staging".to_string(), "production".to_string()])
                );
                assert!(!args.no_branches);
                assert_eq!(
                    args.base_branches,
                    Some(vec!["main".to_string(), "develop".to_string()])
                );
                assert_eq!(
                    args.events,
                    Some(vec![
                        "pr_merged".to_string(),
                        "branch:production".to_string()
                    ])
                );
                assert_eq!(args.watch, vec!["42", "NixOS/nixpkgs#351234"]);
            }
            other => panic!("expected Serve, got {other:?}"),
        }

        // --config placed after `serve` and `--no-branches`.
        let cli_after = Cli::try_parse_from([
            "nixpkgs-notifier",
            "serve",
            "--config",
            "/tmp/daemon.toml",
            "--no-branches",
        ])
        .unwrap();
        assert_eq!(cli_after.config, Some(PathBuf::from("/tmp/daemon.toml")));
        match cli_after.command {
            Commands::Serve(args) => {
                assert!(args.no_branches);
                assert!(args.branches.is_none());
            }
            other => panic!("expected Serve, got {other:?}"),
        }

        // --branches and --no-branches conflict.
        assert!(
            Cli::try_parse_from([
                "nixpkgs-notifier",
                "serve",
                "--branches",
                "staging",
                "--no-branches"
            ])
            .is_err()
        );

        // --notify-on-add and --no-notify-on-add map to Option<bool> and conflict with each other.
        let no_notify =
            Cli::try_parse_from(["nixpkgs-notifier", "serve", "--no-notify-on-add"]).unwrap();
        match no_notify.command {
            Commands::Serve(args) => {
                assert_eq!(args.to_overrides(None).notify_on_add, Some(false));
            }
            other => panic!("expected Serve, got {other:?}"),
        }
        let yes_notify =
            Cli::try_parse_from(["nixpkgs-notifier", "serve", "--notify-on-add"]).unwrap();
        match yes_notify.command {
            Commands::Serve(args) => {
                assert_eq!(args.to_overrides(None).notify_on_add, Some(true));
            }
            other => panic!("expected Serve, got {other:?}"),
        }
        let default_notify = Cli::try_parse_from(["nixpkgs-notifier", "serve"]).unwrap();
        match default_notify.command {
            Commands::Serve(args) => {
                assert_eq!(args.to_overrides(None).notify_on_add, None);
            }
            other => panic!("expected Serve, got {other:?}"),
        }
        assert!(
            Cli::try_parse_from([
                "nixpkgs-notifier",
                "serve",
                "--notify-on-add",
                "--no-notify-on-add"
            ])
            .is_err()
        );

        // List with default status, explicit repo, and global flags after subcommand.
        let list_default = Cli::try_parse_from(["nixpkgs-notifier", "list"]).unwrap();
        match list_default.command {
            Commands::List { status, repo } => {
                assert_eq!(status, ItemStatusFilter::Active);
                assert!(repo.is_none());
            }
            other => panic!("expected List, got {other:?}"),
        }

        let list_filtered = Cli::try_parse_from([
            "nixpkgs-notifier",
            "list",
            "--status",
            "completed",
            "--repo",
            "nix-community/home-manager",
            "--api-url",
            "http://127.0.0.1:9999",
            "--config",
            "/tmp/client.toml",
        ])
        .unwrap();
        assert_eq!(
            list_filtered.api_url.as_deref(),
            Some("http://127.0.0.1:9999")
        );
        assert_eq!(
            list_filtered.config,
            Some(PathBuf::from("/tmp/client.toml"))
        );
        match list_filtered.command {
            Commands::List { status, repo } => {
                assert_eq!(status, ItemStatusFilter::Completed);
                assert_eq!(repo.as_deref(), Some("nix-community/home-manager"));
            }
            other => panic!("expected List, got {other:?}"),
        }

        // Remove accepts bare number, #number, owner/repo#number, and GitHub URL.
        for target_str in [
            "351234",
            "#351234",
            "nix-community/home-manager#5432",
            "https://github.com/nix-community/home-manager/pull/5432",
        ] {
            let rm = Cli::try_parse_from(["nixpkgs-notifier", "remove", target_str]).unwrap();
            match rm.command {
                Commands::Remove { target } => assert_eq!(target, target_str),
                other => panic!("expected Remove, got {other:?}"),
            }
        }

        let events_default = Cli::try_parse_from(["nixpkgs-notifier", "events"]).unwrap();
        match events_default.command {
            Commands::Events { limit } => assert_eq!(limit, 20),
            other => panic!("expected Events, got {other:?}"),
        }

        let poll_cmd = Cli::try_parse_from(["nixpkgs-notifier", "poll"]).unwrap();
        assert!(matches!(poll_cmd.command, Commands::Poll));
    }

    #[test]
    fn resolves_cli_over_env_over_toml_for_daemon_and_client() {
        let toml_file = NamedTempFile::new().unwrap();
        fs::write(
            toml_file.path(),
            r#"
listen = "127.0.0.1:9444"
poll_interval_secs = 600
discord_webhook_url_file = "/tmp/toml-webhook"
default_repo = "org/from-toml"
branches = ["staging", "production"]
events = ["pr_merged"]
"#,
        )
        .unwrap();

        // Parse `serve --config <file>` with NO explicit `--listen` or `--poll-interval-secs`:
        // clap must NOT inject defaults that clobber TOML or env values!
        let parsed = Cli::try_parse_from([
            "nixpkgs-notifier",
            "serve",
            "--config",
            toml_file.path().to_str().unwrap(),
            "--default-repo",
            "org/from-cli",
        ])
        .unwrap();
        let Commands::Serve(serve_args) = parsed.command else {
            panic!("expected Serve");
        };

        let mut env_map = HashMap::new();
        env_map.insert("NIXPKGS_NOTIFIER_POLL_INTERVAL_SECS", "90");
        env_map.insert("NIXPKGS_NOTIFIER_DEFAULT_REPO", "org/from-env");

        let resolved = AppConfig::resolve_with_env(serve_args.to_overrides(parsed.config), |k| {
            env_map.get(k).map(|v| (*v).to_string())
        })
        .unwrap();

        assert_eq!(resolved.default_repo, "org/from-cli");
        assert_eq!(resolved.poll_interval_secs, 90);
        assert_eq!(resolved.listen, "127.0.0.1:9444");
        assert_eq!(
            resolved.discord_webhook,
            crate::config::SecretSource::File(PathBuf::from("/tmp/toml-webhook"))
        );
        assert_eq!(
            resolved.default_rule.branches,
            vec!["staging", "production"]
        );

        // Client api_url precedence: CLI > NIXPKGS_NOTIFIER_API_URL > TOML listen/api_url > DEFAULT_API_URL.
        let list_with_toml = Cli::try_parse_from([
            "nixpkgs-notifier",
            "--config",
            toml_file.path().to_str().unwrap(),
            "list",
        ])
        .unwrap();
        assert_eq!(
            resolve_client_api_url_with_env(
                list_with_toml.api_url.clone(),
                list_with_toml.config.as_deref(),
                |_| None
            )
            .unwrap(),
            "http://127.0.0.1:9444"
        );
        assert_eq!(
            resolve_client_api_url_with_env(
                list_with_toml.api_url.clone(),
                list_with_toml.config.as_deref(),
                |k| (k == "NIXPKGS_NOTIFIER_API_URL").then(|| "http://127.0.0.1:9555".to_string())
            )
            .unwrap(),
            "http://127.0.0.1:9555"
        );
        assert_eq!(
            resolve_client_api_url_with_env(
                Some("http://127.0.0.1:9666".to_string()),
                list_with_toml.config.as_deref(),
                |k| (k == "NIXPKGS_NOTIFIER_API_URL").then(|| "http://127.0.0.1:9555".to_string())
            )
            .unwrap(),
            "http://127.0.0.1:9666"
        );
    }

    #[test]
    fn parses_remove_targets_across_all_supported_formats() {
        assert_eq!(
            parse_remove_target("351234").unwrap(),
            RemoveTarget::DefaultRepo { number: 351234 }
        );
        assert_eq!(
            parse_remove_target(" #351234 ").unwrap(),
            RemoveTarget::DefaultRepo { number: 351234 }
        );
        assert_eq!(
            parse_remove_target("nix-community/home-manager#5432").unwrap(),
            RemoveTarget::ExplicitRepo {
                owner: "nix-community".to_string(),
                repo: "home-manager".to_string(),
                number: 5432,
            }
        );
        assert_eq!(
            parse_remove_target("https://github.com/NixOS/nixpkgs/issues/351235").unwrap(),
            RemoveTarget::ExplicitRepo {
                owner: "NixOS".to_string(),
                repo: "nixpkgs".to_string(),
                number: 351235,
            }
        );

        assert!(parse_remove_target("").is_err());
        assert!(parse_remove_target("0").is_err());
        assert!(parse_remove_target("#0").is_err());
        assert!(parse_remove_target("not-valid").is_err());
        assert!(parse_remove_target("https://gitlab.com/foo/bar/pull/1").is_err());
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
                repo: None,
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
        last_repo_query: Option<String>,
        last_events_limit: Option<usize>,
        poll_report: PollCycleReport,
        fail_poll: bool,
        poll_calls: usize,
        expected_bearer: Option<String>,
        seen_auth_headers: Vec<Option<String>>,
    }

    fn check_mock_auth(
        state: &mut MockDaemonState,
        headers: &HeaderMap,
        require_auth: bool,
    ) -> Result<(), axum::response::Response> {
        let provided = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .map(ToString::to_string);
        state.seen_auth_headers.push(provided.clone());

        if require_auth && let Some(expected) = state.expected_bearer.as_deref() {
            let expected_header = format!("Bearer {expected}");
            if provided.as_deref() != Some(expected_header.as_str()) {
                return Err((
                    StatusCode::UNAUTHORIZED,
                    [(header::WWW_AUTHENTICATE, "Bearer")],
                    Json(ApiErrorBody {
                        error: "missing or invalid API key".to_string(),
                    }),
                )
                    .into_response());
            }
        }
        Ok(())
    }

    async fn spawn_mock_daemon(state: Arc<Mutex<MockDaemonState>>) -> String {
        async fn add_item(
            State(state): State<Arc<Mutex<MockDaemonState>>>,
            headers: HeaderMap,
            Json(req): Json<AddItemRequest>,
        ) -> axum::response::Response {
            {
                let mut guard = state.lock().unwrap();
                if let Err(resp) = check_mock_auth(&mut guard, &headers, true) {
                    return resp;
                }
            }
            let Ok(parsed) = parse_item_input_with_repo(&req.input, DEFAULT_REPO) else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(
                        serde_json::to_value(ApiErrorBody {
                            error: format!("invalid item input '{}'", req.input),
                        })
                        .unwrap(),
                    ),
                )
                    .into_response();
            };
            let title = if parsed.repo == DEFAULT_REPO {
                "hello: 2.12.1 -> 2.12.2"
            } else {
                "zsh: add plugin option"
            };
            let summary = sample_summary(&parsed.repo, parsed.number, title);
            state.lock().unwrap().items.push(summary.clone());
            (
                StatusCode::CREATED,
                Json(serde_json::to_value(summary).unwrap()),
            )
                .into_response()
        }

        async fn list_items(
            State(state): State<Arc<Mutex<MockDaemonState>>>,
            headers: HeaderMap,
            Query(params): Query<HashMap<String, String>>,
        ) -> impl IntoResponse {
            let mut guard = state.lock().unwrap();
            let _ = check_mock_auth(&mut guard, &headers, false);
            guard.last_status_query = params.get("status").cloned();
            guard.last_repo_query = params.get("repo").cloned();
            let filtered: Vec<WatchedItemSummary> = guard
                .items
                .iter()
                .filter(|s| match params.get("repo") {
                    Some(r) => s.item.repo.eq_ignore_ascii_case(r),
                    None => true,
                })
                .cloned()
                .collect();
            Json(filtered)
        }

        async fn remove_default_item(
            State(state): State<Arc<Mutex<MockDaemonState>>>,
            headers: HeaderMap,
            Path(number): Path<u64>,
        ) -> impl IntoResponse {
            let mut guard = state.lock().unwrap();
            if let Err(resp) = check_mock_auth(&mut guard, &headers, true) {
                return resp;
            }
            let before = guard.items.len();
            guard.items.retain(|s| {
                !(s.item.repo.eq_ignore_ascii_case(DEFAULT_REPO) && s.item.number == number)
            });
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

        async fn remove_repo_item(
            State(state): State<Arc<Mutex<MockDaemonState>>>,
            headers: HeaderMap,
            Path((owner, repo, number)): Path<(String, String, u64)>,
        ) -> impl IntoResponse {
            let slug = format!("{owner}/{repo}");
            let mut guard = state.lock().unwrap();
            if let Err(resp) = check_mock_auth(&mut guard, &headers, true) {
                return resp;
            }
            let before = guard.items.len();
            guard
                .items
                .retain(|s| !(s.item.repo.eq_ignore_ascii_case(&slug) && s.item.number == number));
            if guard.items.len() == before {
                return (
                    StatusCode::NOT_FOUND,
                    Json(ApiErrorBody {
                        error: format!("item {slug}#{number} is not watched"),
                    }),
                )
                    .into_response();
            }
            StatusCode::NO_CONTENT.into_response()
        }

        async fn list_events(
            State(state): State<Arc<Mutex<MockDaemonState>>>,
            headers: HeaderMap,
            Query(params): Query<HashMap<String, String>>,
        ) -> impl IntoResponse {
            let mut guard = state.lock().unwrap();
            let _ = check_mock_auth(&mut guard, &headers, false);
            guard.last_events_limit = params.get("limit").and_then(|v| v.parse().ok());
            let limit = guard.last_events_limit.unwrap_or(20);
            let slice: Vec<EventLogEntry> = guard.events.iter().take(limit).cloned().collect();
            Json(slice)
        }

        async fn trigger_poll(
            State(state): State<Arc<Mutex<MockDaemonState>>>,
            headers: HeaderMap,
        ) -> impl IntoResponse {
            let mut guard = state.lock().unwrap();
            if let Err(resp) = check_mock_auth(&mut guard, &headers, true) {
                return resp;
            }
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
            .route("/api/v1/items/{number}", delete(remove_default_item))
            .route(
                "/api/v1/items/{owner}/{repo}/{number}",
                delete(remove_repo_item),
            )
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
    async fn formats_multi_repo_add_list_events_remove_and_api_errors() {
        let state = Arc::new(Mutex::new(MockDaemonState::default()));
        let base_url = spawn_mock_daemon(Arc::clone(&state)).await;
        let base_url_with_slash = format!("{base_url}/");

        // Empty list and empty events before adding items.
        let mut out = Vec::new();
        run_client_command(
            &base_url_with_slash,
            &Commands::List {
                status: ItemStatusFilter::Active,
                repo: None,
            },
            &mut out,
        )
        .await
        .unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "No watched items.\n");

        let mut out = Vec::new();
        run_client_command(&base_url, &Commands::Events { limit: 15 }, &mut out)
            .await
            .unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "No recorded events.\n");
        assert_eq!(state.lock().unwrap().last_events_limit, Some(15));

        // Add default-repo item and external-repo item.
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
        assert!(
            add_text.contains("Watching NixOS/nixpkgs#351234 (pr): hello: 2.12.1 -> 2.12.2"),
            "got: {add_text}"
        );
        assert!(add_text.contains("Status: active"), "got: {add_text}");
        assert!(
            add_text.contains("Target branches: nixpkgs-unstable, nixos-unstable"),
            "got: {add_text}"
        );
        assert!(add_text.contains("pr_merged (baseline)"), "got: {add_text}");

        let mut out = Vec::new();
        run_client_command(
            &base_url,
            &Commands::Add {
                input: "nix-community/home-manager#5432".to_string(),
            },
            &mut out,
        )
        .await
        .unwrap();
        let add_hm_text = String::from_utf8(out).unwrap();
        assert!(
            add_hm_text.contains("Watching nix-community/home-manager#5432 (pr):"),
            "got: {add_hm_text}"
        );

        // List all items and verify `{repo}#{number}` formatting.
        let mut out = Vec::new();
        run_client_command(
            &base_url,
            &Commands::List {
                status: ItemStatusFilter::All,
                repo: None,
            },
            &mut out,
        )
        .await
        .unwrap();
        let list_text = String::from_utf8(out).unwrap();
        assert!(
            list_text.contains("NixOS/nixpkgs#351234"),
            "got: {list_text}"
        );
        assert!(
            list_text.contains("nix-community/home-manager#5432"),
            "got: {list_text}"
        );
        assert_eq!(
            state.lock().unwrap().last_status_query.as_deref(),
            Some("all")
        );
        assert!(state.lock().unwrap().last_repo_query.is_none());

        // List filtered by `--repo nix-community/home-manager`.
        let mut out = Vec::new();
        run_client_command(
            &base_url,
            &Commands::List {
                status: ItemStatusFilter::Active,
                repo: Some("nix-community/home-manager".to_string()),
            },
            &mut out,
        )
        .await
        .unwrap();
        let hm_list_text = String::from_utf8(out).unwrap();
        assert!(!hm_list_text.contains("NixOS/nixpkgs#351234"));
        assert!(hm_list_text.contains("nix-community/home-manager#5432"));
        assert_eq!(
            state.lock().unwrap().last_repo_query.as_deref(),
            Some("nix-community/home-manager")
        );

        // Events table displays `{repo}#{number}` and dynamic `branch:...` milestone code.
        state.lock().unwrap().events.push(sample_event_entry());
        let mut out = Vec::new();
        run_client_command(&base_url, &Commands::Events { limit: 5 }, &mut out)
            .await
            .unwrap();
        let events_text = String::from_utf8(out).unwrap();
        assert!(events_text.contains("2026-05-01T12:30:00Z"));
        assert!(events_text.contains("nix-community/home-manager#5432"));
        assert!(events_text.contains("branch:release-25.05"));
        assert!(events_text.contains("delivered"));

        // Remove default-repo item by bare number -> hits DELETE /api/v1/items/351234.
        let mut out = Vec::new();
        run_client_command(
            &base_url,
            &Commands::Remove {
                target: "351234".to_string(),
            },
            &mut out,
        )
        .await
        .unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "Removed item #351234.\n");

        // Remove explicit-repo item by GitHub URL -> hits DELETE /api/v1/items/nix-community/home-manager/5432.
        let mut out = Vec::new();
        run_client_command(
            &base_url,
            &Commands::Remove {
                target: "https://github.com/nix-community/home-manager/pull/5432".to_string(),
            },
            &mut out,
        )
        .await
        .unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "Removed item nix-community/home-manager#5432.\n"
        );

        // Removing again surfaces HTTP 404 ApiErrorBody cleanly.
        let mut out = Vec::new();
        let err = run_client_command(
            &base_url,
            &Commands::Remove {
                target: "nix-community/home-manager#5432".to_string(),
            },
            &mut out,
        )
        .await
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            "Daemon error (HTTP 404): item nix-community/home-manager#5432 is not watched"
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

    #[test]
    fn parses_global_api_key_flags_before_and_after_subcommands_and_rejects_conflict() {
        let before_add = Cli::try_parse_from([
            "nixpkgs-notifier",
            "--api-key",
            "inline-secret",
            "add",
            "351234",
        ])
        .unwrap();
        assert_eq!(before_add.api_key.as_deref(), Some("inline-secret"));
        assert!(before_add.api_key_file.is_none());

        let after_poll = Cli::try_parse_from([
            "nixpkgs-notifier",
            "poll",
            "--api-key-file",
            "/run/secrets/api-key",
        ])
        .unwrap();
        assert!(after_poll.api_key.is_none());
        assert_eq!(
            after_poll.api_key_file,
            Some(PathBuf::from("/run/secrets/api-key"))
        );

        let after_serve = Cli::try_parse_from([
            "nixpkgs-notifier",
            "serve",
            "--api-key-file",
            "/run/secrets/daemon-key",
            "--discord-webhook-url-file",
            "/run/secrets/discord",
        ])
        .unwrap();
        let Commands::Serve(serve_args) = after_serve.command else {
            panic!("expected Serve");
        };
        let overrides = serve_args.to_overrides_with_auth(
            after_serve.config,
            after_serve.api_key,
            after_serve.api_key_file,
        );
        assert!(overrides.api_key.is_none());
        assert_eq!(
            overrides.api_key_file,
            Some(PathBuf::from("/run/secrets/daemon-key"))
        );

        // Passing both --api-key and --api-key-file fails clap validation.
        assert!(
            Cli::try_parse_from([
                "nixpkgs-notifier",
                "--api-key",
                "inline",
                "--api-key-file",
                "/run/secrets/api-key",
                "poll",
            ])
            .is_err()
        );
    }

    #[tokio::test]
    async fn run_client_command_with_auth_sends_bearer_header_and_surfaces_401() {
        let state = Arc::new(Mutex::new(MockDaemonState {
            expected_bearer: Some("client-bearer-token".to_string()),
            ..Default::default()
        }));
        let base_url = spawn_mock_daemon(Arc::clone(&state)).await;

        // Unauthenticated add/poll/remove fail with HTTP 401.
        let mut out = Vec::new();
        let unauth_add = run_client_command(
            &base_url,
            &Commands::Add {
                input: "351234".to_string(),
            },
            &mut out,
        )
        .await
        .unwrap_err();
        assert_eq!(
            unauth_add.to_string(),
            "Daemon error (HTTP 401): missing or invalid API key"
        );

        let mut out = Vec::new();
        let wrong_poll =
            run_client_command_with_auth(&base_url, Some("wrong-token"), &Commands::Poll, &mut out)
                .await
                .unwrap_err();
        assert_eq!(
            wrong_poll.to_string(),
            "Daemon error (HTTP 401): missing or invalid API key"
        );

        // Unauthenticated list and events still succeed.
        let mut out = Vec::new();
        run_client_command(
            &base_url,
            &Commands::List {
                status: ItemStatusFilter::Active,
                repo: None,
            },
            &mut out,
        )
        .await
        .unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "No watched items.\n");

        // Authenticated add, poll, list, and remove attach Bearer header and succeed.
        state.lock().unwrap().seen_auth_headers.clear();
        let mut out = Vec::new();
        run_client_command_with_auth(
            &base_url,
            Some("  client-bearer-token \n"),
            &Commands::Add {
                input: "351234".to_string(),
            },
            &mut out,
        )
        .await
        .unwrap();
        assert!(
            String::from_utf8(out)
                .unwrap()
                .contains("NixOS/nixpkgs#351234")
        );

        let mut out = Vec::new();
        run_client_command_with_auth(
            &base_url,
            Some("client-bearer-token"),
            &Commands::Poll,
            &mut out,
        )
        .await
        .unwrap();
        assert!(String::from_utf8(out).unwrap().contains("Poll complete:"));

        let mut out = Vec::new();
        run_client_command_with_auth(
            &base_url,
            Some("client-bearer-token"),
            &Commands::Remove {
                target: "351234".to_string(),
            },
            &mut out,
        )
        .await
        .unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "Removed item #351234.\n");

        let headers = state.lock().unwrap().seen_auth_headers.clone();
        assert_eq!(
            headers,
            vec![
                Some("Bearer client-bearer-token".to_string()),
                Some("Bearer client-bearer-token".to_string()),
                Some("Bearer client-bearer-token".to_string()),
            ]
        );
    }
}
