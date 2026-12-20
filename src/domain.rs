use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;

pub const DEFAULT_REPO: &str = "NixOS/nixpkgs";

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum DomainError {
    #[error(
        "invalid item input '{0}': expected a positive number, owner/repo#number, or GitHub PR/issue URL"
    )]
    InvalidInput(String),
    #[error("invalid repository slug '{0}': expected 'owner/repo'")]
    InvalidRepo(String),
    #[error("unknown enum variant '{0}'")]
    UnknownVariant(String),
}

pub fn is_nixpkgs_repo(repo: &str) -> bool {
    repo.trim().eq_ignore_ascii_case(DEFAULT_REPO)
}

fn is_valid_repo_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg != "."
        && seg != ".."
        && seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

pub fn validate_repo_slug(raw: &str) -> Result<String, DomainError> {
    let trimmed = raw.trim();
    let mut parts = trimmed.split('/');
    let Some(owner) = parts.next() else {
        return Err(DomainError::InvalidRepo(raw.to_string()));
    };
    let Some(name) = parts.next() else {
        return Err(DomainError::InvalidRepo(raw.to_string()));
    };
    if parts.next().is_some() || !is_valid_repo_segment(owner) || !is_valid_repo_segment(name) {
        return Err(DomainError::InvalidRepo(raw.to_string()));
    }
    Ok(format!("{owner}/{name}"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    Pr,
    Issue,
}

impl ItemKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pr => "pr",
            Self::Issue => "issue",
        }
    }
}

impl fmt::Display for ItemKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ItemKind {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "pr" => Ok(Self::Pr),
            "issue" => Ok(Self::Issue),
            other => Err(DomainError::UnknownVariant(other.to_string())),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemState {
    Open,
    Closed,
}

impl ItemState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Closed => "closed",
        }
    }
}

impl fmt::Display for ItemState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ItemState {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "open" => Ok(Self::Open),
            "closed" => Ok(Self::Closed),
            other => Err(DomainError::UnknownVariant(other.to_string())),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrackingStatus {
    Active,
    Completed,
}

impl TrackingStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Completed => "completed",
        }
    }
}

impl fmt::Display for TrackingStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for TrackingStatus {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "active" => Ok(Self::Active),
            "completed" => Ok(Self::Completed),
            other => Err(DomainError::UnknownVariant(other.to_string())),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemStatusFilter {
    #[default]
    Active,
    Completed,
    All,
}

impl ItemStatusFilter {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Completed => "completed",
            Self::All => "all",
        }
    }
}

impl FromStr for ItemStatusFilter {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "active" => Ok(Self::Active),
            "completed" => Ok(Self::Completed),
            "all" => Ok(Self::All),
            other => Err(DomainError::UnknownVariant(other.to_string())),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Milestone {
    ItemAdded,
    IssueClosed,
    PrClosed,
    PrMerged,
    PrBranch(String),
}

impl Milestone {
    pub fn branch(name: impl Into<String>) -> Self {
        Self::PrBranch(name.into())
    }

    pub fn nixpkgs_unstable() -> Self {
        Self::PrBranch("nixpkgs-unstable".to_string())
    }

    pub fn nixos_unstable() -> Self {
        Self::PrBranch("nixos-unstable".to_string())
    }

    pub fn as_code(&self) -> String {
        match self {
            Self::ItemAdded => "item_added".to_string(),
            Self::IssueClosed => "issue_closed".to_string(),
            Self::PrClosed => "pr_closed".to_string(),
            Self::PrMerged => "pr_merged".to_string(),
            Self::PrBranch(branch) => format!("branch:{branch}"),
        }
    }

    pub fn label(&self) -> String {
        match self {
            Self::ItemAdded => "Added to watch list".to_string(),
            Self::IssueClosed => "Issue closed".to_string(),
            Self::PrClosed => "Pull request closed without merge".to_string(),
            Self::PrMerged => "Pull request merged".to_string(),
            Self::PrBranch(branch) => format!("Landed in {branch}"),
        }
    }

    pub fn branch_name(&self) -> Option<&str> {
        match self {
            Self::PrBranch(branch) => Some(branch.as_str()),
            _ => None,
        }
    }
}

impl fmt::Display for Milestone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.as_code())
    }
}

impl FromStr for Milestone {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "item_added" => Ok(Self::ItemAdded),
            "issue_closed" => Ok(Self::IssueClosed),
            "pr_closed" => Ok(Self::PrClosed),
            "pr_merged" => Ok(Self::PrMerged),
            "pr_nixpkgs_unstable" => Ok(Self::nixpkgs_unstable()),
            "pr_nixos_unstable" => Ok(Self::nixos_unstable()),
            other => {
                if let Some(branch) = other.strip_prefix("branch:") {
                    let branch = branch.trim();
                    if !branch.is_empty() {
                        return Ok(Self::PrBranch(branch.to_string()));
                    }
                }
                Err(DomainError::UnknownVariant(s.to_string()))
            }
        }
    }
}

impl Serialize for Milestone {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.as_code())
    }
}

impl<'de> Deserialize<'de> for Milestone {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::from_str(&raw).map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryStatus {
    SkippedBaseline,
    SkippedDisabled,
    Pending,
    Delivered,
}

impl DeliveryStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SkippedBaseline => "skipped_baseline",
            Self::SkippedDisabled => "skipped_disabled",
            Self::Pending => "pending",
            Self::Delivered => "delivered",
        }
    }
}

impl fmt::Display for DeliveryStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for DeliveryStatus {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "skipped_baseline" => Ok(Self::SkippedBaseline),
            "skipped_disabled" => Ok(Self::SkippedDisabled),
            "pending" => Ok(Self::Pending),
            "delivered" => Ok(Self::Delivered),
            other => Err(DomainError::UnknownVariant(other.to_string())),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedInput {
    pub repo: String,
    pub number: u64,
    pub url_kind_hint: Option<ItemKind>,
}

fn parse_positive_u64(s: &str, raw: &str) -> Result<u64, DomainError> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(DomainError::InvalidInput(raw.to_string()));
    }
    let number = s
        .parse::<u64>()
        .map_err(|_| DomainError::InvalidInput(raw.to_string()))?;
    if number == 0 {
        return Err(DomainError::InvalidInput(raw.to_string()));
    }
    Ok(number)
}

/// Parse a bare number (`351234`), `#`-prefixed number (`#351234`),
/// `owner/repo#number` shorthand, or GitHub pull request / issue URL.
pub fn parse_item_input_with_repo(
    raw: &str,
    default_repo: &str,
) -> Result<ParsedInput, DomainError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(DomainError::InvalidInput(raw.to_string()));
    }

    let default_repo = validate_repo_slug(default_repo)?;

    // 1. Bare number or `#number`.
    let number_candidate = trimmed.strip_prefix('#').unwrap_or(trimmed);
    if !number_candidate.is_empty() && number_candidate.bytes().all(|b| b.is_ascii_digit()) {
        let number = parse_positive_u64(number_candidate, raw)?;
        return Ok(ParsedInput {
            repo: default_repo,
            number,
            url_kind_hint: None,
        });
    }

    // 2. `owner/repo#number` shorthand (without scheme / github.com prefix).
    if !trimmed.contains("://")
        && !trimmed
            .split('/')
            .next()
            .unwrap_or_default()
            .eq_ignore_ascii_case("github.com")
        && let Some((repo_part, num_part)) = trimmed.split_once('#')
    {
        let repo = validate_repo_slug(repo_part)
            .map_err(|_| DomainError::InvalidInput(raw.to_string()))?;
        let number = parse_positive_u64(num_part, raw)?;
        return Ok(ParsedInput {
            repo,
            number,
            url_kind_hint: None,
        });
    }

    // 3. GitHub pull request or issue URL (`https://github.com/owner/repo/pull/123` or `/issues/123`).
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);

    let path_part = without_scheme
        .split(['?', '#'])
        .next()
        .unwrap_or(without_scheme)
        .trim_end_matches('/');

    let segments: Vec<&str> = path_part.split('/').collect();
    if segments.len() < 5 {
        return Err(DomainError::InvalidInput(raw.to_string()));
    }

    let host = segments[0];
    let owner = segments[1];
    let repo_name = segments[2];
    let kind_seg = segments[3];
    let num_seg = segments[4];

    if !host.eq_ignore_ascii_case("github.com") {
        return Err(DomainError::InvalidInput(raw.to_string()));
    }

    let repo = validate_repo_slug(&format!("{owner}/{repo_name}"))
        .map_err(|_| DomainError::InvalidInput(raw.to_string()))?;

    let url_kind_hint = if kind_seg.eq_ignore_ascii_case("pull") {
        Some(ItemKind::Pr)
    } else if kind_seg.eq_ignore_ascii_case("issues") {
        Some(ItemKind::Issue)
    } else {
        return Err(DomainError::InvalidInput(raw.to_string()));
    };

    let number = parse_positive_u64(num_seg, raw)?;

    Ok(ParsedInput {
        repo,
        number,
        url_kind_hint,
    })
}

pub fn parse_item_input(raw: &str) -> Result<ParsedInput, DomainError> {
    parse_item_input_with_repo(raw, DEFAULT_REPO)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchedItem {
    pub repo: String,
    pub number: u64,
    pub kind: ItemKind,
    pub title: String,
    pub html_url: String,
    pub state: ItemState,
    pub base_ref: Option<String>,
    pub merge_commit_sha: Option<String>,
    pub tracks_branches: bool,
    pub tracking_status: TrackingStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    pub added_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MilestoneEvent {
    pub id: i64,
    pub repo: String,
    pub item_number: u64,
    pub milestone: Milestone,
    pub is_baseline: bool,
    pub reached_at: DateTime<Utc>,
    pub delivery_status: DeliveryStatus,
    pub delivery_attempts: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_attempt_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivered_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchHead {
    pub repo: String,
    pub branch: String,
    pub head_sha: String,
    pub etag: Option<String>,
    pub checked_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchedItemSummary {
    #[serde(flatten)]
    pub item: WatchedItem,
    pub target_branches: Vec<String>,
    pub milestones: Vec<MilestoneEvent>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventLogEntry {
    pub id: i64,
    pub repo: String,
    pub item_number: u64,
    pub item_kind: ItemKind,
    pub item_title: String,
    pub html_url: String,
    pub milestone: Milestone,
    pub is_baseline: bool,
    pub reached_at: DateTime<Utc>,
    pub delivery_status: DeliveryStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivered_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicRepoRule {
    pub branches: Vec<String>,
    pub base_branches: Vec<String>,
    pub events: Vec<String>,
}

fn default_notify_on_add() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicConfigResponse {
    pub default_repo: String,
    pub default_rule: PublicRepoRule,
    pub repos: BTreeMap<String, PublicRepoRule>,
    #[serde(default)]
    pub auth_required: bool,
    #[serde(default = "default_notify_on_add")]
    pub notify_on_add: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddItemRequest {
    pub input: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiErrorBody {
    pub error: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PollCycleReport {
    pub items_checked: usize,
    pub milestones_recorded: usize,
    pub notifications_sent: usize,
    pub notifications_retried: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisterOutcome {
    pub summary: WatchedItemSummary,
    pub created: bool,
}

#[derive(Debug, Error)]
pub enum ServiceError {
    #[error("{0}")]
    InvalidInput(String),
    #[error("{0}")]
    NotFound(String),
    #[error("GitHub upstream error: {0}")]
    Upstream(String),
    #[error("internal error: {0}")]
    Internal(String),
}

#[async_trait]
pub trait ItemService: Send + Sync {
    async fn register_item(&self, input: &str) -> Result<RegisterOutcome, ServiceError>;
    async fn list_items(
        &self,
        filter: ItemStatusFilter,
        repo: Option<&str>,
    ) -> Result<Vec<WatchedItemSummary>, ServiceError>;
    async fn remove_item(&self, repo: Option<&str>, number: u64) -> Result<bool, ServiceError>;
    async fn list_events(&self, limit: usize) -> Result<Vec<EventLogEntry>, ServiceError>;
    async fn trigger_poll(&self) -> Result<PollCycleReport, ServiceError> {
        Ok(PollCycleReport::default())
    }
    fn public_config(&self) -> PublicConfigResponse;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bare_and_hash_prefixed_numbers_with_default_repo() {
        assert_eq!(
            parse_item_input_with_repo("351234", "acme/webapp").unwrap(),
            ParsedInput {
                repo: "acme/webapp".to_string(),
                number: 351234,
                url_kind_hint: None
            }
        );
        assert_eq!(
            parse_item_input("  #351235 ").unwrap(),
            ParsedInput {
                repo: "NixOS/nixpkgs".to_string(),
                number: 351235,
                url_kind_hint: None
            }
        );
    }

    #[test]
    fn parses_repo_shorthand_and_any_github_urls() {
        assert_eq!(
            parse_item_input("nix-community/home-manager#5432").unwrap(),
            ParsedInput {
                repo: "nix-community/home-manager".to_string(),
                number: 5432,
                url_kind_hint: None
            }
        );
        assert_eq!(
            parse_item_input("https://github.com/nix-community/home-manager/pull/5432/files#diff")
                .unwrap(),
            ParsedInput {
                repo: "nix-community/home-manager".to_string(),
                number: 5432,
                url_kind_hint: Some(ItemKind::Pr)
            }
        );
        assert_eq!(
            parse_item_input("github.com/NixOS/nixpkgs/issues/351235?foo=bar").unwrap(),
            ParsedInput {
                repo: "NixOS/nixpkgs".to_string(),
                number: 351235,
                url_kind_hint: Some(ItemKind::Issue)
            }
        );
    }

    #[test]
    fn rejects_invalid_inputs_and_non_github_hosts() {
        assert!(parse_item_input("").is_err());
        assert!(parse_item_input("0").is_err());
        assert!(parse_item_input("#0").is_err());
        assert!(parse_item_input("owner/repo#0").is_err());
        assert!(parse_item_input("badrepo#12").is_err());
        assert!(parse_item_input("-42").is_err());
        assert!(parse_item_input("https://gitlab.com/NixOS/nixpkgs/pull/1234").is_err());
        assert!(parse_item_input("https://github.com/NixOS/nixpkgs/commit/abcdef").is_err());
    }

    #[test]
    fn roundtrips_dynamic_branch_milestones_and_legacy_aliases() {
        let dynamic = Milestone::branch("production");
        assert_eq!(dynamic.as_code(), "branch:production");
        assert_eq!(dynamic.label(), "Landed in production");
        assert_eq!(Milestone::from_str("branch:production").unwrap(), dynamic);

        // Legacy v0/v1 strings parse into canonical branch milestones.
        assert_eq!(
            Milestone::from_str("pr_nixpkgs_unstable").unwrap(),
            Milestone::branch("nixpkgs-unstable")
        );
        assert_eq!(
            Milestone::from_str("pr_nixos_unstable").unwrap(),
            Milestone::branch("nixos-unstable")
        );

        assert_eq!(Milestone::ItemAdded.as_code(), "item_added");
        assert_eq!(Milestone::ItemAdded.label(), "Added to watch list");
        assert_eq!(
            Milestone::from_str("item_added").unwrap(),
            Milestone::ItemAdded
        );

        let json = serde_json::to_string(&Milestone::nixos_unstable()).unwrap();
        assert_eq!(json, "\"branch:nixos-unstable\"");
        let parsed: Milestone = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, Milestone::nixos_unstable());

        assert_eq!(
            DeliveryStatus::from_str("skipped_disabled").unwrap(),
            DeliveryStatus::SkippedDisabled
        );
    }

    #[test]
    fn public_config_response_defaults_auth_required_to_false_when_omitted() {
        let legacy_json = r#"{
            "default_repo": "NixOS/nixpkgs",
            "default_rule": {
                "branches": ["nixpkgs-unstable"],
                "base_branches": ["master"],
                "events": ["pr_merged"]
            },
            "repos": {}
        }"#;
        let decoded: PublicConfigResponse = serde_json::from_str(legacy_json).unwrap();
        assert!(!decoded.auth_required);
        assert!(decoded.notify_on_add);

        let with_auth = PublicConfigResponse {
            auth_required: true,
            notify_on_add: false,
            ..decoded
        };
        let serialized = serde_json::to_value(&with_auth).unwrap();
        assert_eq!(serialized["auth_required"], serde_json::json!(true));
        assert_eq!(serialized["notify_on_add"], serde_json::json!(false));
    }
}
