use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;
use thiserror::Error;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum DomainError {
    #[error(
        "invalid item input '{0}': expected a positive PR/issue number or NixOS/nixpkgs GitHub URL"
    )]
    InvalidInput(String),
    #[error("unknown enum variant '{0}'")]
    UnknownVariant(String),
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Milestone {
    IssueClosed,
    PrClosed,
    PrMerged,
    PrNixpkgsUnstable,
    PrNixosUnstable,
}

impl Milestone {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::IssueClosed => "issue_closed",
            Self::PrClosed => "pr_closed",
            Self::PrMerged => "pr_merged",
            Self::PrNixpkgsUnstable => "pr_nixpkgs_unstable",
            Self::PrNixosUnstable => "pr_nixos_unstable",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::IssueClosed => "Issue closed",
            Self::PrClosed => "Pull request closed without merge",
            Self::PrMerged => "Pull request merged",
            Self::PrNixpkgsUnstable => "Landed in nixpkgs-unstable",
            Self::PrNixosUnstable => "Landed in nixos-unstable",
        }
    }
}

impl fmt::Display for Milestone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Milestone {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "issue_closed" => Ok(Self::IssueClosed),
            "pr_closed" => Ok(Self::PrClosed),
            "pr_merged" => Ok(Self::PrMerged),
            "pr_nixpkgs_unstable" => Ok(Self::PrNixpkgsUnstable),
            "pr_nixos_unstable" => Ok(Self::PrNixosUnstable),
            other => Err(DomainError::UnknownVariant(other.to_string())),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryStatus {
    SkippedBaseline,
    Pending,
    Delivered,
}

impl DeliveryStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SkippedBaseline => "skipped_baseline",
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
            "pending" => Ok(Self::Pending),
            "delivered" => Ok(Self::Delivered),
            other => Err(DomainError::UnknownVariant(other.to_string())),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UnstableBranch {
    NixpkgsUnstable,
    NixosUnstable,
}

impl UnstableBranch {
    pub const ALL: [Self; 2] = [Self::NixpkgsUnstable, Self::NixosUnstable];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::NixpkgsUnstable => "nixpkgs-unstable",
            Self::NixosUnstable => "nixos-unstable",
        }
    }

    pub fn milestone(self) -> Milestone {
        match self {
            Self::NixpkgsUnstable => Milestone::PrNixpkgsUnstable,
            Self::NixosUnstable => Milestone::PrNixosUnstable,
        }
    }
}

impl fmt::Display for UnstableBranch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

pub fn base_branch_tracks_unstable(base_ref: &str) -> bool {
    matches!(base_ref, "master" | "staging" | "staging-next")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsedInput {
    pub number: u64,
    pub url_kind_hint: Option<ItemKind>,
}

/// Parse a bare number (`351234`), `#`-prefixed number (`#351234`), or
/// `NixOS/nixpkgs` GitHub pull request / issue URL.
pub fn parse_item_input(raw: &str) -> Result<ParsedInput, DomainError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(DomainError::InvalidInput(raw.to_string()));
    }

    let number_candidate = trimmed.strip_prefix('#').unwrap_or(trimmed);
    if number_candidate.bytes().all(|b| b.is_ascii_digit()) {
        let number = number_candidate
            .parse::<u64>()
            .map_err(|_| DomainError::InvalidInput(raw.to_string()))?;
        if number == 0 {
            return Err(DomainError::InvalidInput(raw.to_string()));
        }
        return Ok(ParsedInput {
            number,
            url_kind_hint: None,
        });
    }

    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);

    // Strip query string or fragment before inspecting path segments.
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
    let repo = segments[2];
    let kind_seg = segments[3];
    let num_seg = segments[4];

    if !host.eq_ignore_ascii_case("github.com")
        || !owner.eq_ignore_ascii_case("NixOS")
        || !repo.eq_ignore_ascii_case("nixpkgs")
    {
        return Err(DomainError::InvalidInput(raw.to_string()));
    }

    let url_kind_hint = if kind_seg.eq_ignore_ascii_case("pull") {
        Some(ItemKind::Pr)
    } else if kind_seg.eq_ignore_ascii_case("issues") {
        Some(ItemKind::Issue)
    } else {
        return Err(DomainError::InvalidInput(raw.to_string()));
    };

    if !num_seg.bytes().all(|b| b.is_ascii_digit()) {
        return Err(DomainError::InvalidInput(raw.to_string()));
    }

    let number = num_seg
        .parse::<u64>()
        .map_err(|_| DomainError::InvalidInput(raw.to_string()))?;
    if number == 0 {
        return Err(DomainError::InvalidInput(raw.to_string()));
    }

    Ok(ParsedInput {
        number,
        url_kind_hint,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchedItem {
    pub number: u64,
    pub kind: ItemKind,
    pub title: String,
    pub html_url: String,
    pub state: ItemState,
    pub base_ref: Option<String>,
    pub merge_commit_sha: Option<String>,
    pub tracks_unstable: bool,
    pub tracking_status: TrackingStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    pub added_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MilestoneEvent {
    pub id: i64,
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
    pub branch: String,
    pub head_sha: String,
    pub etag: Option<String>,
    pub checked_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchedItemSummary {
    #[serde(flatten)]
    pub item: WatchedItem,
    pub milestones: Vec<MilestoneEvent>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventLogEntry {
    pub id: i64,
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
    ) -> Result<Vec<WatchedItemSummary>, ServiceError>;
    async fn remove_item(&self, number: u64) -> Result<bool, ServiceError>;
    async fn list_events(&self, limit: usize) -> Result<Vec<EventLogEntry>, ServiceError>;
    async fn trigger_poll(&self) -> Result<PollCycleReport, ServiceError> {
        Ok(PollCycleReport::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bare_and_hash_prefixed_numbers() {
        assert_eq!(
            parse_item_input("351234").unwrap(),
            ParsedInput {
                number: 351234,
                url_kind_hint: None
            }
        );
        assert_eq!(
            parse_item_input("  #351235 ").unwrap(),
            ParsedInput {
                number: 351235,
                url_kind_hint: None
            }
        );
    }

    #[test]
    fn parses_nixpkgs_pr_and_issue_urls() {
        assert_eq!(
            parse_item_input("https://github.com/NixOS/nixpkgs/pull/351234").unwrap(),
            ParsedInput {
                number: 351234,
                url_kind_hint: Some(ItemKind::Pr)
            }
        );
        assert_eq!(
            parse_item_input("https://github.com/nixos/nixpkgs/pull/351234/files#diff-123")
                .unwrap(),
            ParsedInput {
                number: 351234,
                url_kind_hint: Some(ItemKind::Pr)
            }
        );
        assert_eq!(
            parse_item_input("github.com/NixOS/nixpkgs/issues/351235?foo=bar").unwrap(),
            ParsedInput {
                number: 351235,
                url_kind_hint: Some(ItemKind::Issue)
            }
        );
    }

    #[test]
    fn rejects_invalid_and_non_nixpkgs_inputs() {
        assert!(parse_item_input("").is_err());
        assert!(parse_item_input("0").is_err());
        assert!(parse_item_input("#0").is_err());
        assert!(parse_item_input("-42").is_err());
        assert!(parse_item_input("abc").is_err());
        assert!(parse_item_input("https://github.com/NixOS/nix/pull/1234").is_err());
        assert!(parse_item_input("https://gitlab.com/NixOS/nixpkgs/pull/1234").is_err());
        assert!(parse_item_input("https://github.com/NixOS/nixpkgs/commit/abcdef").is_err());
    }

    #[test]
    fn classifies_unstable_tracking_branches() {
        assert!(base_branch_tracks_unstable("master"));
        assert!(base_branch_tracks_unstable("staging"));
        assert!(base_branch_tracks_unstable("staging-next"));
        assert!(!base_branch_tracks_unstable("release-26.05"));
        assert!(!base_branch_tracks_unstable("staging-26.05"));
        assert!(!base_branch_tracks_unstable("staging-next-26.05"));
    }

    #[test]
    fn roundtrips_enum_strings() {
        for kind in [ItemKind::Pr, ItemKind::Issue] {
            assert_eq!(ItemKind::from_str(kind.as_str()).unwrap(), kind);
        }
        for milestone in [
            Milestone::IssueClosed,
            Milestone::PrClosed,
            Milestone::PrMerged,
            Milestone::PrNixpkgsUnstable,
            Milestone::PrNixosUnstable,
        ] {
            assert_eq!(Milestone::from_str(milestone.as_str()).unwrap(), milestone);
        }
        for status in [
            DeliveryStatus::SkippedBaseline,
            DeliveryStatus::Pending,
            DeliveryStatus::Delivered,
        ] {
            assert_eq!(DeliveryStatus::from_str(status.as_str()).unwrap(), status);
        }
    }
}
