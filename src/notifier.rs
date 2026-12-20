use std::fmt;
use std::fs;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, bail};
use async_trait::async_trait;
use reqwest::StatusCode;
use reqwest::header::{HeaderMap, RETRY_AFTER};
use serde_json::{Value, json};
use thiserror::Error;

use crate::domain::{ItemKind, Milestone, MilestoneEvent, WatchedItem, is_nixpkgs_repo};

const MIN_RETRY_DELAY: Duration = Duration::from_secs(1);
const MAX_RETRY_DELAY: Duration = Duration::from_secs(3600);
const BASE_BACKOFF_SECS: u64 = 30;
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_EMBED_TITLE_CHARS: usize = 256;
const MAX_ERROR_BODY_CHARS: usize = 256;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum NotifyError {
    #[error("retryable webhook error: {message}")]
    Retryable {
        message: String,
        retry_after: Option<Duration>,
    },
    #[error("permanent webhook error: {0}")]
    Permanent(String),
}

#[async_trait]
pub trait Notifier: Send + Sync {
    async fn send_milestone(
        &self,
        item: &WatchedItem,
        event: &MilestoneEvent,
    ) -> Result<(), NotifyError>;
}

pub fn compute_retry_delay(attempts: u32, retry_after: Option<Duration>) -> Duration {
    if let Some(delay) = retry_after {
        return delay.clamp(MIN_RETRY_DELAY, MAX_RETRY_DELAY);
    }

    let exponent = attempts.saturating_sub(1);
    let multiplier = 1_u64.checked_shl(exponent).unwrap_or(u64::MAX);
    let delay_secs = BASE_BACKOFF_SECS
        .saturating_mul(multiplier)
        .min(MAX_RETRY_DELAY.as_secs());
    Duration::from_secs(delay_secs)
}

#[derive(Clone)]
pub struct DiscordWebhookNotifier {
    client: reqwest::Client,
    webhook_url: String,
}

impl fmt::Debug for DiscordWebhookNotifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DiscordWebhookNotifier")
            .field("webhook_url", &"<redacted>")
            .finish_non_exhaustive()
    }
}

impl DiscordWebhookNotifier {
    pub fn new(webhook_url: impl Into<String>) -> anyhow::Result<Self> {
        let webhook_url = validate_webhook_url(&webhook_url.into())?;
        let client = reqwest::Client::builder()
            .user_agent(concat!("nixpkgs-notifier/", env!("CARGO_PKG_VERSION")))
            .timeout(DEFAULT_REQUEST_TIMEOUT)
            .build()
            .context("failed to build Discord webhook HTTP client")?;

        Ok(Self {
            client,
            webhook_url,
        })
    }

    pub fn from_webhook_file(path: &Path) -> anyhow::Result<Self> {
        let raw = fs::read_to_string(path).with_context(|| {
            format!(
                "failed to read Discord webhook URL file '{}'",
                path.display()
            )
        })?;
        Self::new(raw.trim())
    }

    pub fn build_webhook_payload(item: &WatchedItem, event: &MilestoneEvent) -> Value {
        let raw_title = format!("{}#{}: {}", item.repo, item.number, item.title);
        let title = truncate_chars(&raw_title, MAX_EMBED_TITLE_CHARS);
        let description = milestone_description(item, event);
        let color = milestone_embed_color(&event.milestone);

        let kind_value = match item.kind {
            ItemKind::Pr => "PR",
            ItemKind::Issue => "Issue",
        };

        let mut fields = vec![
            json!({
                "name": "Repository",
                "value": item.repo,
                "inline": true,
            }),
            json!({
                "name": "Kind",
                "value": kind_value,
                "inline": true,
            }),
            json!({
                "name": "Milestone",
                "value": event.milestone.as_code(),
                "inline": true,
            }),
        ];

        if item.kind == ItemKind::Pr && is_nixpkgs_repo(&item.repo) {
            fields.push(json!({
                "name": "Tracker",
                "value": format!(
                    "[nixpk.gs PR tracker](https://nixpk.gs/pr-tracker.html?pr={})",
                    item.number
                ),
                "inline": true,
            }));
        }

        json!({
            "embeds": [
                {
                    "title": title,
                    "url": item.html_url,
                    "description": description,
                    "color": color,
                    "timestamp": event.reached_at.to_rfc3339(),
                    "fields": fields,
                }
            ]
        })
    }
}

pub fn build_webhook_payload(item: &WatchedItem, event: &MilestoneEvent) -> Value {
    DiscordWebhookNotifier::build_webhook_payload(item, event)
}

#[async_trait]
impl Notifier for DiscordWebhookNotifier {
    async fn send_milestone(
        &self,
        item: &WatchedItem,
        event: &MilestoneEvent,
    ) -> Result<(), NotifyError> {
        let payload = Self::build_webhook_payload(item, event);
        let response = self
            .client
            .post(&self.webhook_url)
            .json(&payload)
            .send()
            .await
            .map_err(|err| NotifyError::Retryable {
                message: format!("Discord webhook transport error: {}", err.without_url()),
                retry_after: None,
            })?;

        let status = response.status();
        if status.is_success() {
            return Ok(());
        }

        if status == StatusCode::TOO_MANY_REQUESTS {
            let header_retry = parse_retry_after_header(response.headers());
            let body = response.text().await.unwrap_or_default();
            let retry_after = header_retry.or_else(|| parse_retry_after_body(&body));
            return Err(NotifyError::Retryable {
                message: format_status_error("Discord webhook rate limited", status, &body),
                retry_after,
            });
        }

        let body = response.text().await.unwrap_or_default();
        if status.is_server_error() {
            return Err(NotifyError::Retryable {
                message: format_status_error("Discord webhook server error", status, &body),
                retry_after: None,
            });
        }

        Err(NotifyError::Permanent(format_status_error(
            "Discord webhook rejected request",
            status,
            &body,
        )))
    }
}

fn validate_webhook_url(raw: &str) -> anyhow::Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("Discord webhook URL must not be empty");
    }
    if trimmed.chars().any(char::is_whitespace) {
        bail!("Discord webhook URL must not contain whitespace");
    }

    let parsed = reqwest::Url::parse(trimmed).map_err(|_| {
        anyhow::anyhow!("Discord webhook URL is not a valid http:// or https:// URL")
    })?;

    match parsed.scheme() {
        "http" | "https" => {}
        _ => bail!("Discord webhook URL must start with http:// or https://"),
    }

    if parsed.host_str().unwrap_or_default().is_empty() {
        bail!("Discord webhook URL must include a host");
    }

    Ok(trimmed.to_string())
}

fn milestone_embed_color(milestone: &Milestone) -> u32 {
    match milestone {
        Milestone::ItemAdded => 0x58A6FF, // sky blue
        Milestone::PrMerged => 0x8957E5,  // purple
        Milestone::PrBranch(branch) => match branch.as_str() {
            "nixos-unstable" => 0x238636,   // green
            "nixpkgs-unstable" => 0x1F6FEB, // blue
            _ => 0x0D9488,                  // teal
        },
        Milestone::PrClosed => 0xDA3633,    // red
        Milestone::IssueClosed => 0x6E7681, // gray
    }
}

fn milestone_description(item: &WatchedItem, event: &MilestoneEvent) -> String {
    let item_ref = format!("{}#{}", item.repo, item.number);
    let label = event.milestone.label();
    match (&event.milestone, item.base_ref.as_deref()) {
        (Milestone::ItemAdded, Some(base_ref)) => {
            format!("{label} for `{item_ref}` (target branch `{base_ref}`).")
        }
        (Milestone::ItemAdded, None) => format!("{label} for `{item_ref}`."),
        (Milestone::IssueClosed, _) => format!("{label} for `{item_ref}`."),
        (Milestone::PrClosed, Some(base_ref)) => {
            format!("{label} for `{item_ref}` (target branch `{base_ref}`).")
        }
        (Milestone::PrClosed, None) => format!("{label} for `{item_ref}`."),
        (Milestone::PrMerged, Some(base_ref)) => {
            format!("{label} into `{base_ref}` for `{item_ref}`.")
        }
        (Milestone::PrMerged, None) => format!("{label} for `{item_ref}`."),
        (Milestone::PrBranch(_), Some(base_ref)) => {
            format!("{label} for `{item_ref}` (from base branch `{base_ref}`).")
        }
        (Milestone::PrBranch(_), None) => format!("{label} for `{item_ref}`."),
    }
}

fn truncate_chars(input: &str, max_chars: usize) -> String {
    if input.chars().count() <= max_chars {
        return input.to_string();
    }
    let keep = max_chars.saturating_sub(1);
    let mut truncated: String = input.chars().take(keep).collect();
    truncated.push('…');
    truncated
}

fn parse_retry_after_header(headers: &HeaderMap) -> Option<Duration> {
    let raw = headers.get(RETRY_AFTER)?.to_str().ok()?;
    parse_seconds_str(raw)
}

fn parse_retry_after_body(body: &str) -> Option<Duration> {
    let parsed: Value = serde_json::from_str(body).ok()?;
    let field = parsed.get("retry_after")?;
    if let Some(whole_secs) = field.as_u64() {
        return Some(Duration::from_secs(whole_secs));
    }
    if let Some(float_secs) = field.as_f64() {
        return duration_from_non_negative_secs(float_secs);
    }
    if let Some(str_secs) = field.as_str() {
        return parse_seconds_str(str_secs);
    }
    None
}

fn parse_seconds_str(raw: &str) -> Option<Duration> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(whole_secs) = trimmed.parse::<u64>() {
        return Some(Duration::from_secs(whole_secs));
    }
    let float_secs = trimmed.parse::<f64>().ok()?;
    duration_from_non_negative_secs(float_secs)
}

fn duration_from_non_negative_secs(secs: f64) -> Option<Duration> {
    if !secs.is_finite() || secs < 0.0 {
        return None;
    }
    let capped = secs.min(f64::from(u32::MAX));
    Duration::try_from_secs_f64(capped).ok()
}

fn format_status_error(prefix: &str, status: StatusCode, body: &str) -> String {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        format!("{prefix} (HTTP {})", status.as_u16())
    } else {
        let snippet = truncate_chars(trimmed, MAX_ERROR_BODY_CHARS);
        format!("{prefix} (HTTP {}): {snippet}", status.as_u16())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{DEFAULT_REPO, DeliveryStatus, ItemState, TrackingStatus};
    use axum::Router;
    use axum::extract::State;
    use axum::http::{HeaderMap as AxumHeaderMap, HeaderValue, StatusCode as AxumStatusCode};
    use axum::response::IntoResponse;
    use axum::routing::post;
    use chrono::{TimeZone, Utc};
    use std::collections::HashSet;
    use std::io::Write;
    use std::sync::{Arc, Mutex};
    use tempfile::NamedTempFile;
    use tokio::net::TcpListener;

    const WEBHOOK_PATH: &str = "/api/webhooks/123456/super-secret-token";

    fn sample_nixpkgs_pr_item() -> WatchedItem {
        let ts = Utc.with_ymd_and_hms(2026, 5, 1, 12, 0, 0).unwrap();
        WatchedItem {
            repo: DEFAULT_REPO.to_string(),
            number: 351_234,
            kind: ItemKind::Pr,
            title: "hello: 2.12.1 -> 2.12.2".to_string(),
            html_url: "https://github.com/NixOS/nixpkgs/pull/351234".to_string(),
            state: ItemState::Closed,
            base_ref: Some("master".to_string()),
            merge_commit_sha: Some("deadbeefcafebabe".to_string()),
            tracks_branches: true,
            tracking_status: TrackingStatus::Active,
            etag: None,
            added_at: ts,
            updated_at: ts,
        }
    }

    fn sample_external_pr_item() -> WatchedItem {
        let ts = Utc.with_ymd_and_hms(2026, 5, 1, 12, 0, 0).unwrap();
        WatchedItem {
            repo: "nix-community/home-manager".to_string(),
            number: 5432,
            kind: ItemKind::Pr,
            title: "zsh: add historySubstringSearch option".to_string(),
            html_url: "https://github.com/nix-community/home-manager/pull/5432".to_string(),
            state: ItemState::Closed,
            base_ref: Some("master".to_string()),
            merge_commit_sha: Some("1122334455667788".to_string()),
            tracks_branches: true,
            tracking_status: TrackingStatus::Active,
            etag: None,
            added_at: ts,
            updated_at: ts,
        }
    }

    fn sample_issue_item() -> WatchedItem {
        let ts = Utc.with_ymd_and_hms(2026, 5, 1, 12, 0, 0).unwrap();
        WatchedItem {
            repo: DEFAULT_REPO.to_string(),
            number: 351_235,
            kind: ItemKind::Issue,
            title: "nixos/nginx: reload unit fails on missing runtime dir".to_string(),
            html_url: "https://github.com/NixOS/nixpkgs/issues/351235".to_string(),
            state: ItemState::Closed,
            base_ref: None,
            merge_commit_sha: None,
            tracks_branches: false,
            tracking_status: TrackingStatus::Completed,
            etag: None,
            added_at: ts,
            updated_at: ts,
        }
    }

    fn sample_event(repo: &str, item_number: u64, milestone: Milestone) -> MilestoneEvent {
        MilestoneEvent {
            id: 42,
            repo: repo.to_string(),
            item_number,
            milestone,
            is_baseline: false,
            reached_at: Utc.with_ymd_and_hms(2026, 5, 2, 18, 30, 0).unwrap(),
            delivery_status: DeliveryStatus::Pending,
            delivery_attempts: 0,
            next_attempt_at: None,
            last_error: None,
            delivered_at: None,
        }
    }

    async fn spawn_mock_webhook(app: Router) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("http://{addr}{WEBHOOK_PATH}")
    }

    #[test]
    fn compute_retry_delay_clamps_explicit_retry_after_and_computes_backoff() {
        // Explicit Retry-After is clamped to [1s, 3600s].
        assert_eq!(
            compute_retry_delay(1, Some(Duration::ZERO)),
            Duration::from_secs(1)
        );
        assert_eq!(
            compute_retry_delay(1, Some(Duration::from_millis(250))),
            Duration::from_secs(1)
        );
        assert_eq!(
            compute_retry_delay(1, Some(Duration::from_millis(2500))),
            Duration::from_millis(2500)
        );
        assert_eq!(
            compute_retry_delay(5, Some(Duration::from_secs(45))),
            Duration::from_secs(45)
        );
        assert_eq!(
            compute_retry_delay(2, Some(Duration::from_secs(7200))),
            Duration::from_secs(3600)
        );

        // Exponential backoff: 30 * 2^(attempts.saturating_sub(1)) capped at 3600s.
        assert_eq!(compute_retry_delay(0, None), Duration::from_secs(30));
        assert_eq!(compute_retry_delay(1, None), Duration::from_secs(30));
        assert_eq!(compute_retry_delay(2, None), Duration::from_secs(60));
        assert_eq!(compute_retry_delay(3, None), Duration::from_secs(120));
        assert_eq!(compute_retry_delay(4, None), Duration::from_secs(240));
        assert_eq!(compute_retry_delay(5, None), Duration::from_secs(480));
        assert_eq!(compute_retry_delay(6, None), Duration::from_secs(960));
        assert_eq!(compute_retry_delay(7, None), Duration::from_secs(1920));
        assert_eq!(compute_retry_delay(8, None), Duration::from_secs(3600));
        assert_eq!(compute_retry_delay(20, None), Duration::from_secs(3600));
        assert_eq!(
            compute_retry_delay(u32::MAX, None),
            Duration::from_secs(3600)
        );
    }

    #[test]
    fn builds_nixpkgs_pr_and_issue_embeds_with_tracker_only_for_nixpkgs_pr() {
        let mut pr_item = sample_nixpkgs_pr_item();
        let event = sample_event(&pr_item.repo, pr_item.number, Milestone::nixos_unstable());
        let payload = build_webhook_payload(&pr_item, &event);
        let embed = &payload["embeds"][0];

        assert_eq!(
            embed["title"],
            "NixOS/nixpkgs#351234: hello: 2.12.1 -> 2.12.2"
        );
        assert_eq!(embed["url"], "https://github.com/NixOS/nixpkgs/pull/351234");
        assert_eq!(embed["color"], 0x238636_u64);
        assert_eq!(embed["timestamp"], event.reached_at.to_rfc3339());

        let pr_desc = embed["description"].as_str().unwrap();
        assert!(pr_desc.contains("NixOS/nixpkgs#351234"));
        assert!(pr_desc.contains("Landed in nixos-unstable"));
        assert!(pr_desc.contains("master"));

        let pr_fields = embed["fields"].as_array().unwrap();
        assert_eq!(pr_fields.len(), 4);
        assert_eq!(pr_fields[0]["name"], "Repository");
        assert_eq!(pr_fields[0]["value"], "NixOS/nixpkgs");
        assert_eq!(pr_fields[1]["name"], "Kind");
        assert_eq!(pr_fields[1]["value"], "PR");
        assert_eq!(pr_fields[2]["name"], "Milestone");
        assert_eq!(pr_fields[2]["value"], "branch:nixos-unstable");
        assert_eq!(pr_fields[3]["name"], "Tracker");
        assert_eq!(
            pr_fields[3]["value"],
            "[nixpk.gs PR tracker](https://nixpk.gs/pr-tracker.html?pr=351234)"
        );

        // Case-insensitive `nixos/nixpkgs` also receives the nixpk.gs tracker link.
        pr_item.repo = "nixos/nixpkgs".to_string();
        let lowercase_payload = build_webhook_payload(&pr_item, &event);
        let lowercase_fields = lowercase_payload["embeds"][0]["fields"].as_array().unwrap();
        assert_eq!(lowercase_fields.len(), 4);
        assert_eq!(lowercase_fields[3]["name"], "Tracker");

        // Long embed titles truncate cleanly to 256 characters.
        pr_item.title = "x".repeat(300);
        let truncated_payload = build_webhook_payload(&pr_item, &event);
        let truncated_title = truncated_payload["embeds"][0]["title"].as_str().unwrap();
        assert_eq!(truncated_title.chars().count(), MAX_EMBED_TITLE_CHARS);
        assert!(truncated_title.ends_with('…'));

        // NixOS/nixpkgs issues omit the PR tracker field.
        let issue_item = sample_issue_item();
        let issue_event = sample_event(&issue_item.repo, issue_item.number, Milestone::IssueClosed);
        let issue_payload =
            DiscordWebhookNotifier::build_webhook_payload(&issue_item, &issue_event);
        let issue_embed = &issue_payload["embeds"][0];
        assert_eq!(
            issue_embed["title"],
            "NixOS/nixpkgs#351235: nixos/nginx: reload unit fails on missing runtime dir"
        );
        assert_eq!(
            issue_embed["url"],
            "https://github.com/NixOS/nixpkgs/issues/351235"
        );
        assert_eq!(issue_embed["color"], 0x6E7681_u64);
        assert_eq!(
            issue_embed["timestamp"],
            issue_event.reached_at.to_rfc3339()
        );
        let issue_desc = issue_embed["description"].as_str().unwrap();
        assert!(issue_desc.contains("Issue closed"));
        assert!(issue_desc.contains("NixOS/nixpkgs#351235"));

        let issue_fields = issue_embed["fields"].as_array().unwrap();
        assert_eq!(issue_fields.len(), 3);
        assert_eq!(issue_fields[0]["name"], "Repository");
        assert_eq!(issue_fields[0]["value"], "NixOS/nixpkgs");
        assert_eq!(issue_fields[1]["name"], "Kind");
        assert_eq!(issue_fields[1]["value"], "Issue");
        assert_eq!(issue_fields[2]["name"], "Milestone");
        assert_eq!(issue_fields[2]["value"], "issue_closed");
    }

    #[test]
    fn builds_external_repo_pr_embed_without_nixpkgs_tracker_and_supports_custom_branches() {
        let external_item = sample_external_pr_item();
        let merged_event = sample_event(
            &external_item.repo,
            external_item.number,
            Milestone::PrMerged,
        );
        let merged_payload =
            DiscordWebhookNotifier::build_webhook_payload(&external_item, &merged_event);
        let merged_json = serde_json::to_string(&merged_payload).unwrap();
        assert!(
            !merged_json.contains("nixpk.gs"),
            "external repository payload must never attach nixpk.gs: {merged_json}"
        );

        let embed = &merged_payload["embeds"][0];
        assert_eq!(
            embed["title"],
            "nix-community/home-manager#5432: zsh: add historySubstringSearch option"
        );
        assert_eq!(
            embed["url"],
            "https://github.com/nix-community/home-manager/pull/5432"
        );
        assert_eq!(embed["color"], 0x8957E5_u64);
        let desc = embed["description"].as_str().unwrap();
        assert!(desc.contains("Pull request merged"));
        assert!(desc.contains("nix-community/home-manager#5432"));
        assert!(desc.contains("master"));

        let fields = embed["fields"].as_array().unwrap();
        assert_eq!(fields.len(), 3);
        assert_eq!(fields[0]["name"], "Repository");
        assert_eq!(fields[0]["value"], "nix-community/home-manager");
        assert_eq!(fields[1]["name"], "Kind");
        assert_eq!(fields[1]["value"], "PR");
        assert_eq!(fields[2]["name"], "Milestone");
        assert_eq!(fields[2]["value"], "pr_merged");

        // Verify all 7 milestone color categories and custom branch descriptions.
        let expected_colors = [
            (Milestone::ItemAdded, 0x58A6FF_u64),
            (Milestone::PrMerged, 0x8957E5_u64),
            (Milestone::nixos_unstable(), 0x238636_u64),
            (Milestone::nixpkgs_unstable(), 0x1F6FEB_u64),
            (Milestone::branch("production"), 0x0D9488_u64),
            (Milestone::PrClosed, 0xDA3633_u64),
            (Milestone::IssueClosed, 0x6E7681_u64),
        ];

        let mut distinct_colors = HashSet::new();
        for (milestone, expected_color) in expected_colors {
            let label = milestone.label();
            let ev = sample_event(&external_item.repo, external_item.number, milestone);
            let payload = DiscordWebhookNotifier::build_webhook_payload(&external_item, &ev);
            let em = &payload["embeds"][0];
            let color = em["color"].as_u64().expect("color must be integer");
            assert_eq!(color, expected_color);
            distinct_colors.insert(color);

            let description = em["description"].as_str().unwrap();
            assert!(description.contains(&label));
            assert!(description.contains("nix-community/home-manager#5432"));
        }
        assert_eq!(distinct_colors.len(), 7);

        // Additional custom branch (e.g. release-25.05) also uses teal (0x0D9488).
        let release_event = sample_event(
            &external_item.repo,
            external_item.number,
            Milestone::branch("release-25.05"),
        );
        let release_payload =
            DiscordWebhookNotifier::build_webhook_payload(&external_item, &release_event);
        let release_embed = &release_payload["embeds"][0];
        assert_eq!(release_embed["color"], 0x0D9488_u64);
        let release_desc = release_embed["description"].as_str().unwrap();
        assert!(release_desc.contains("Landed in release-25.05"));
        assert!(release_desc.contains("nix-community/home-manager#5432"));
        assert!(release_desc.contains("master"));
        assert_eq!(release_embed["fields"][2]["value"], "branch:release-25.05");
    }

    #[test]
    fn loads_and_validates_webhook_url_from_secret_file() {
        let mut secret_file = NamedTempFile::new().unwrap();
        writeln!(
            secret_file,
            "  https://discord.com/api/webhooks/999/secret-value  \n"
        )
        .unwrap();

        let notifier = DiscordWebhookNotifier::from_webhook_file(secret_file.path()).unwrap();
        assert_eq!(
            notifier.webhook_url,
            "https://discord.com/api/webhooks/999/secret-value"
        );
        // Debug representation must redact the secret webhook URL.
        let debug_repr = format!("{notifier:?}");
        assert!(!debug_repr.contains("secret-value"));

        let mut empty_file = NamedTempFile::new().unwrap();
        writeln!(empty_file, "   ").unwrap();
        assert!(DiscordWebhookNotifier::from_webhook_file(empty_file.path()).is_err());

        let mut bad_scheme_file = NamedTempFile::new().unwrap();
        writeln!(bad_scheme_file, "ftp://discord.com/api/webhooks/1/2").unwrap();
        assert!(DiscordWebhookNotifier::from_webhook_file(bad_scheme_file.path()).is_err());

        assert!(DiscordWebhookNotifier::new("").is_err());
        assert!(DiscordWebhookNotifier::new("not-a-url").is_err());
        assert!(DiscordWebhookNotifier::new("https://discord.com/api/webhooks/1/2 extra").is_err());
        assert!(
            DiscordWebhookNotifier::from_webhook_file(Path::new(
                "/nonexistent/discord-webhook-secret"
            ))
            .is_err()
        );
    }

    #[tokio::test]
    async fn sends_204_webhook_and_delivers_expected_embed_payload() {
        let captured: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
        let captured_state = Arc::clone(&captured);

        let app = Router::new()
            .route(
                WEBHOOK_PATH,
                post(
                    |State(store): State<Arc<Mutex<Option<Value>>>>,
                     axum::Json(payload): axum::Json<Value>| async move {
                        *store.lock().unwrap() = Some(payload);
                        AxumStatusCode::NO_CONTENT
                    },
                ),
            )
            .with_state(captured_state);

        let url = spawn_mock_webhook(app).await;
        let notifier = DiscordWebhookNotifier::new(url).unwrap();
        let item = sample_nixpkgs_pr_item();
        let event = sample_event(&item.repo, item.number, Milestone::nixos_unstable());

        notifier.send_milestone(&item, &event).await.unwrap();

        let received = captured
            .lock()
            .unwrap()
            .clone()
            .expect("webhook server should receive JSON payload");
        let embed = &received["embeds"][0];
        assert_eq!(
            embed["title"],
            "NixOS/nixpkgs#351234: hello: 2.12.1 -> 2.12.2"
        );
        assert_eq!(embed["url"], "https://github.com/NixOS/nixpkgs/pull/351234");
        let desc = embed["description"].as_str().unwrap();
        assert!(desc.contains("NixOS/nixpkgs#351234"));
        assert!(desc.contains("Landed in nixos-unstable"));
        assert!(desc.contains("master"));
        assert_eq!(embed["timestamp"], event.reached_at.to_rfc3339());

        let fields = embed["fields"].as_array().unwrap();
        assert_eq!(fields.len(), 4);
        assert_eq!(fields[0]["name"], "Repository");
        assert_eq!(fields[0]["value"], "NixOS/nixpkgs");
        assert_eq!(fields[1]["name"], "Kind");
        assert_eq!(fields[1]["value"], "PR");
        assert_eq!(fields[2]["name"], "Milestone");
        assert_eq!(fields[2]["value"], "branch:nixos-unstable");
        assert_eq!(fields[3]["name"], "Tracker");
        assert_eq!(
            fields[3]["value"],
            "[nixpk.gs PR tracker](https://nixpk.gs/pr-tracker.html?pr=351234)"
        );
    }

    #[tokio::test]
    async fn handles_429_with_retry_after_header_and_json_body() {
        // Case 1: Retry-After header (integer seconds).
        let header_app = Router::new().route(
            WEBHOOK_PATH,
            post(|| async {
                let mut headers = AxumHeaderMap::new();
                headers.insert(RETRY_AFTER, HeaderValue::from_static("7"));
                (
                    AxumStatusCode::TOO_MANY_REQUESTS,
                    headers,
                    r#"{"message":"rate limited"}"#,
                )
                    .into_response()
            }),
        );
        let header_url = spawn_mock_webhook(header_app).await;
        let header_notifier = DiscordWebhookNotifier::new(header_url).unwrap();
        let item = sample_nixpkgs_pr_item();
        let event = sample_event(&item.repo, item.number, Milestone::PrMerged);

        let err = header_notifier
            .send_milestone(&item, &event)
            .await
            .expect_err("429 should be retryable");
        assert!(matches!(
            err,
            NotifyError::Retryable {
                retry_after: Some(d),
                ..
            } if d == Duration::from_secs(7)
        ));

        // Case 2: Retry-After float header.
        let float_header_app = Router::new().route(
            WEBHOOK_PATH,
            post(|| async {
                let mut headers = AxumHeaderMap::new();
                headers.insert(RETRY_AFTER, HeaderValue::from_static("2.25"));
                (AxumStatusCode::TOO_MANY_REQUESTS, headers, "").into_response()
            }),
        );
        let float_header_url = spawn_mock_webhook(float_header_app).await;
        let float_header_notifier = DiscordWebhookNotifier::new(float_header_url).unwrap();
        let err = float_header_notifier
            .send_milestone(&item, &event)
            .await
            .expect_err("429 with float Retry-After header should be retryable");
        assert!(matches!(
            err,
            NotifyError::Retryable {
                retry_after: Some(d),
                ..
            } if d == Duration::from_millis(2250)
        ));

        // Case 3: JSON body {"retry_after": <seconds_float>} without Retry-After header.
        let body_app = Router::new().route(
            WEBHOOK_PATH,
            post(|| async {
                (
                    AxumStatusCode::TOO_MANY_REQUESTS,
                    r#"{"message":"You are being rate limited.","retry_after":1.5,"global":false}"#,
                )
            }),
        );
        let body_url = spawn_mock_webhook(body_app).await;
        let body_notifier = DiscordWebhookNotifier::new(body_url).unwrap();

        let err = body_notifier
            .send_milestone(&item, &event)
            .await
            .expect_err("429 with JSON retry_after should be retryable");
        assert!(matches!(
            err,
            NotifyError::Retryable {
                retry_after: Some(d),
                ..
            } if d == Duration::from_millis(1500)
        ));
    }

    #[tokio::test]
    async fn classifies_503_and_network_errors_as_retryable_and_400_as_permanent() {
        let item = sample_external_pr_item();
        let event = sample_event(&item.repo, item.number, Milestone::branch("production"));

        // HTTP 503 -> Retryable with retry_after: None.
        let app_503 = Router::new().route(
            WEBHOOK_PATH,
            post(|| async { (AxumStatusCode::SERVICE_UNAVAILABLE, "upstream unavailable") }),
        );
        let url_503 = spawn_mock_webhook(app_503).await;
        let notifier_503 = DiscordWebhookNotifier::new(url_503).unwrap();
        let err_503 = notifier_503
            .send_milestone(&item, &event)
            .await
            .expect_err("503 should be retryable");
        assert!(matches!(
            err_503,
            NotifyError::Retryable {
                retry_after: None,
                ref message,
            } if message.contains("503")
        ));

        // HTTP 400 -> Permanent.
        let app_400 = Router::new().route(
            WEBHOOK_PATH,
            post(|| async {
                (
                    AxumStatusCode::BAD_REQUEST,
                    r#"{"message":"Invalid Form Body"}"#,
                )
            }),
        );
        let url_400 = spawn_mock_webhook(app_400).await;
        let notifier_400 = DiscordWebhookNotifier::new(url_400).unwrap();
        let err_400 = notifier_400
            .send_milestone(&item, &event)
            .await
            .expect_err("400 should be permanent");
        assert!(matches!(
            err_400,
            NotifyError::Permanent(ref message) if message.contains("400")
        ));

        // Transport failure (closed local port) -> Retryable without leaking secret token.
        let closed_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed_addr = closed_listener.local_addr().unwrap();
        drop(closed_listener);

        let closed_url = format!("http://{closed_addr}{WEBHOOK_PATH}");
        let notifier_closed = DiscordWebhookNotifier::new(closed_url).unwrap();
        let err_closed = notifier_closed
            .send_milestone(&item, &event)
            .await
            .expect_err("connection refused should be retryable");
        match err_closed {
            NotifyError::Retryable {
                message,
                retry_after,
            } => {
                assert_eq!(retry_after, None);
                assert!(
                    !message.contains("super-secret-token"),
                    "transport error leaked webhook secret: {message}"
                );
            }
            other @ NotifyError::Permanent(_) => {
                panic!("expected Retryable, got {other:?}");
            }
        }
    }
}
