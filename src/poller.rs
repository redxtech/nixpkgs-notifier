use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use tokio::sync::watch;
use tokio::time::MissedTickBehavior;

use crate::db::{Database, DbError};
use crate::domain::{
    BranchHead, EventLogEntry, ItemKind, ItemService, ItemState, ItemStatusFilter, Milestone,
    RegisterOutcome, ServiceError, TrackingStatus, UnstableBranch, WatchedItem, WatchedItemSummary,
    base_branch_tracks_unstable, parse_item_input,
};
use crate::github::{ConditionalResponse, GitHubApi, GitHubError};
use crate::notifier::{Notifier, NotifyError, compute_retry_delay};

const MIN_POLL_INTERVAL: Duration = Duration::from_millis(50);
const MAX_OUTBOX_TICK_INTERVAL: Duration = Duration::from_secs(15);
const PERMANENT_ERROR_BACKOFF_SECS: i64 = 3600;

pub use crate::domain::PollCycleReport;

pub struct Poller {
    db: Database,
    github: Arc<dyn GitHubApi>,
    notifier: Arc<dyn Notifier>,
    last_checked: Mutex<HashMap<(u64, UnstableBranch), String>>,
    poll_lock: tokio::sync::Mutex<()>,
}

impl fmt::Debug for Poller {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Poller")
            .field("db", &self.db)
            .finish_non_exhaustive()
    }
}

impl Poller {
    pub fn new(db: Database, github: Arc<dyn GitHubApi>, notifier: Arc<dyn Notifier>) -> Self {
        Self {
            db,
            github,
            notifier,
            last_checked: Mutex::new(HashMap::new()),
            poll_lock: tokio::sync::Mutex::new(()),
        }
    }

    pub fn database(&self) -> &Database {
        &self.db
    }

    pub async fn poll_cycle(&self) -> Result<PollCycleReport, ServiceError> {
        let _guard = self.poll_lock.lock().await;
        let active_items = self.db.list_active_items().map_err(map_db_error)?;
        let mut checked_items: HashSet<u64> = HashSet::new();
        let mut newly_merged_prs: HashSet<u64> = HashSet::new();
        let mut milestones_recorded = 0usize;

        // Step A: Poll open issues and unmerged active pull requests.
        for summary in &active_items {
            let item = &summary.item;
            match item.kind {
                ItemKind::Issue => {
                    checked_items.insert(item.number);
                    match self
                        .github
                        .fetch_issue(item.number, item.etag.as_deref())
                        .await
                        .map_err(map_github_error)?
                    {
                        ConditionalResponse::NotModified => {}
                        ConditionalResponse::Modified { data, etag } => {
                            let now = Utc::now();
                            let is_closed = data.state == ItemState::Closed;
                            let mut updated = item.clone();
                            updated.title = data.title;
                            updated.html_url = data.html_url;
                            updated.state = data.state;
                            updated.etag = etag;
                            updated.updated_at = now;
                            if is_closed {
                                updated.tracking_status = TrackingStatus::Completed;
                            }

                            self.db.upsert_item(&updated).map_err(map_db_error)?;
                            if is_closed
                                && self
                                    .db
                                    .record_milestone(
                                        item.number,
                                        Milestone::IssueClosed,
                                        false,
                                        now,
                                    )
                                    .map_err(map_db_error)?
                                    .is_some()
                            {
                                milestones_recorded += 1;
                            }
                        }
                    }
                }
                ItemKind::Pr if item.merge_commit_sha.is_none() => {
                    checked_items.insert(item.number);
                    match self
                        .github
                        .fetch_pull(item.number, item.etag.as_deref())
                        .await
                        .map_err(map_github_error)?
                    {
                        ConditionalResponse::NotModified => {}
                        ConditionalResponse::Modified { data, etag } => {
                            let now = Utc::now();
                            let tracks_unstable = base_branch_tracks_unstable(&data.base_ref);
                            let mut updated = item.clone();
                            updated.title = data.title;
                            updated.html_url = data.html_url;
                            updated.base_ref = Some(data.base_ref);
                            updated.tracks_unstable = tracks_unstable;
                            updated.etag = etag;
                            updated.updated_at = now;

                            if data.merged {
                                updated.state = ItemState::Closed;
                                updated.merge_commit_sha = data.merge_commit_sha.clone();

                                if !tracks_unstable || data.merge_commit_sha.is_none() {
                                    updated.tracking_status = TrackingStatus::Completed;
                                    self.db.upsert_item(&updated).map_err(map_db_error)?;
                                    if self
                                        .db
                                        .record_milestone(
                                            item.number,
                                            Milestone::PrMerged,
                                            false,
                                            now,
                                        )
                                        .map_err(map_db_error)?
                                        .is_some()
                                    {
                                        milestones_recorded += 1;
                                    }
                                } else {
                                    updated.tracking_status = TrackingStatus::Active;
                                    self.db.upsert_item(&updated).map_err(map_db_error)?;
                                    if self
                                        .db
                                        .record_milestone(
                                            item.number,
                                            Milestone::PrMerged,
                                            false,
                                            now,
                                        )
                                        .map_err(map_db_error)?
                                        .is_some()
                                    {
                                        milestones_recorded += 1;
                                    }
                                    newly_merged_prs.insert(item.number);
                                }
                            } else if data.state == ItemState::Closed {
                                updated.state = ItemState::Closed;
                                updated.merge_commit_sha = None;
                                updated.tracking_status = TrackingStatus::Completed;
                                self.db.upsert_item(&updated).map_err(map_db_error)?;
                                if self
                                    .db
                                    .record_milestone(item.number, Milestone::PrClosed, false, now)
                                    .map_err(map_db_error)?
                                    .is_some()
                                {
                                    milestones_recorded += 1;
                                }
                            } else {
                                updated.state = data.state;
                                self.db.upsert_item(&updated).map_err(map_db_error)?;
                            }
                        }
                    }
                }
                ItemKind::Pr => {}
            }
        }

        // Step B: Check unstable channel propagation for active merged pull requests.
        let active_after_step_a = self.db.list_active_items().map_err(map_db_error)?;
        let active_merged_prs: Vec<WatchedItemSummary> = active_after_step_a
            .into_iter()
            .filter(|summary| {
                summary.item.kind == ItemKind::Pr
                    && summary.item.tracks_unstable
                    && summary.item.merge_commit_sha.is_some()
            })
            .collect();

        if !active_merged_prs.is_empty() {
            let mut reached: HashSet<(u64, Milestone)> = HashSet::new();
            for summary in &active_merged_prs {
                checked_items.insert(summary.item.number);
                for ev in &summary.milestones {
                    reached.insert((summary.item.number, ev.milestone));
                }
            }

            for branch in UnstableBranch::ALL {
                let target_milestone = branch.milestone();
                let prs_missing_branch: Vec<&WatchedItemSummary> = active_merged_prs
                    .iter()
                    .filter(|s| !reached.contains(&(s.item.number, target_milestone)))
                    .collect();

                if prs_missing_branch.is_empty() {
                    continue;
                }

                let prev_head = self
                    .db
                    .get_branch_head(branch.as_str())
                    .map_err(map_db_error)?;
                let prev_etag = prev_head.as_ref().and_then(|h| h.etag.as_deref());

                let (current_sha, branch_advanced) = match self
                    .github
                    .fetch_branch_head(branch.as_str(), prev_etag)
                    .await
                    .map_err(map_github_error)?
                {
                    ConditionalResponse::NotModified => {
                        let Some(prev) = prev_head.as_ref() else {
                            return Err(ServiceError::Upstream(format!(
                                "unexpected HTTP 304 Not Modified without cached head for branch '{}'",
                                branch.as_str()
                            )));
                        };
                        (prev.head_sha.clone(), false)
                    }
                    ConditionalResponse::Modified {
                        data: new_sha,
                        etag,
                    } => {
                        let advanced = prev_head
                            .as_ref()
                            .map(|h| h.head_sha != new_sha)
                            .unwrap_or(true);
                        let effective_etag = etag.or_else(|| {
                            prev_head
                                .as_ref()
                                .filter(|h| h.head_sha == new_sha)
                                .and_then(|h| h.etag.clone())
                        });
                        self.db
                            .upsert_branch_head(&BranchHead {
                                branch: branch.as_str().to_string(),
                                head_sha: new_sha.clone(),
                                etag: effective_etag,
                                checked_at: Utc::now(),
                            })
                            .map_err(map_db_error)?;
                        (new_sha, advanced)
                    }
                };

                for pr in prs_missing_branch {
                    let Some(merge_sha) = pr.item.merge_commit_sha.as_deref() else {
                        continue;
                    };

                    let already_checked_at_current_head = self
                        .last_checked_branch_sha(pr.item.number, branch)
                        .as_deref()
                        == Some(current_sha.as_str());

                    let should_check = branch_advanced
                        || newly_merged_prs.contains(&pr.item.number)
                        || !already_checked_at_current_head;

                    if should_check {
                        let landed = self
                            .github
                            .is_commit_in_branch(branch.as_str(), merge_sha)
                            .await
                            .map_err(map_github_error)?;
                        self.set_last_checked_branch_sha(
                            pr.item.number,
                            branch,
                            current_sha.clone(),
                        );

                        if landed {
                            let now = Utc::now();
                            if self
                                .db
                                .record_milestone(pr.item.number, target_milestone, false, now)
                                .map_err(map_db_error)?
                                .is_some()
                            {
                                milestones_recorded += 1;
                            }
                            reached.insert((pr.item.number, target_milestone));
                        }
                    }
                }
            }

            for pr in &active_merged_prs {
                if reached.contains(&(pr.item.number, Milestone::PrNixpkgsUnstable))
                    && reached.contains(&(pr.item.number, Milestone::PrNixosUnstable))
                {
                    let mut completed = pr.item.clone();
                    completed.tracking_status = TrackingStatus::Completed;
                    completed.updated_at = Utc::now();
                    self.db.upsert_item(&completed).map_err(map_db_error)?;
                    self.clear_last_checked(pr.item.number);
                }
            }
        }

        // Step C: Deliver due pending notifications from the durable SQLite outbox.
        let (notifications_sent, notifications_retried) = self.flush_outbox().await?;

        Ok(PollCycleReport {
            items_checked: checked_items.len(),
            milestones_recorded,
            notifications_sent,
            notifications_retried,
        })
    }

    pub async fn flush_outbox(&self) -> Result<(usize, usize), ServiceError> {
        let due_events = self
            .db
            .list_due_pending_events(Utc::now())
            .map_err(map_db_error)?;

        let mut sent = 0usize;
        let mut retried = 0usize;

        for (item, event) in due_events {
            match self.notifier.send_milestone(&item, &event).await {
                Ok(()) => {
                    self.db
                        .mark_event_delivered(event.id, Utc::now())
                        .map_err(map_db_error)?;
                    sent += 1;
                    tracing::info!(
                        item_number = item.number,
                        milestone = %event.milestone,
                        event_id = event.id,
                        "delivered milestone webhook notification"
                    );
                }
                Err(NotifyError::Retryable {
                    message,
                    retry_after,
                }) => {
                    let attempt_num = event.delivery_attempts.saturating_add(1);
                    let delay = compute_retry_delay(attempt_num, retry_after);
                    let chrono_delay = chrono::Duration::from_std(delay).unwrap_or_else(|_| {
                        chrono::Duration::seconds(PERMANENT_ERROR_BACKOFF_SECS)
                    });
                    let next_attempt_at = Utc::now() + chrono_delay;
                    self.db
                        .mark_event_retry(event.id, next_attempt_at, &message)
                        .map_err(map_db_error)?;
                    retried += 1;
                    tracing::warn!(
                        item_number = item.number,
                        milestone = %event.milestone,
                        event_id = event.id,
                        attempt = attempt_num,
                        retry_in_secs = delay.as_secs_f64(),
                        error = %message,
                        "webhook delivery failed; scheduled retry"
                    );
                }
                Err(NotifyError::Permanent(message)) => {
                    let attempt_num = event.delivery_attempts.saturating_add(1);
                    let next_attempt_at =
                        Utc::now() + chrono::Duration::seconds(PERMANENT_ERROR_BACKOFF_SECS);
                    self.db
                        .mark_event_retry(event.id, next_attempt_at, &message)
                        .map_err(map_db_error)?;
                    retried += 1;
                    tracing::error!(
                        item_number = item.number,
                        milestone = %event.milestone,
                        event_id = event.id,
                        attempt = attempt_num,
                        retry_in_secs = PERMANENT_ERROR_BACKOFF_SECS,
                        error = %message,
                        "permanent webhook delivery error; scheduled 1h backoff without dropping event"
                    );
                }
            }
        }

        Ok((sent, retried))
    }

    pub async fn run_until_shutdown(
        self: Arc<Self>,
        poll_interval: Duration,
        mut shutdown_rx: watch::Receiver<bool>,
    ) {
        if *shutdown_rx.borrow_and_update() {
            return;
        }

        let effective_poll = poll_interval.max(MIN_POLL_INTERVAL);
        let outbox_period = effective_poll.min(MAX_OUTBOX_TICK_INTERVAL);

        let mut poll_ticker = tokio::time::interval(effective_poll);
        poll_ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);

        let mut outbox_ticker = tokio::time::interval(outbox_period);
        outbox_ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        outbox_ticker.reset();

        loop {
            tokio::select! {
                biased;

                () = wait_for_shutdown(&mut shutdown_rx) => {
                    tracing::info!("poller shutting down");
                    break;
                }
                _ = poll_ticker.tick() => {
                    match self.poll_cycle().await {
                        Ok(report) => {
                            tracing::debug!(
                                items_checked = report.items_checked,
                                milestones_recorded = report.milestones_recorded,
                                notifications_sent = report.notifications_sent,
                                notifications_retried = report.notifications_retried,
                                "completed poll cycle"
                            );
                            outbox_ticker.reset();
                        }
                        Err(err) => {
                            tracing::warn!(error = %err, "poll cycle failed");
                            if let Err(flush_err) = self.flush_outbox().await {
                                tracing::warn!(error = %flush_err, "outbox flush after failed poll cycle failed");
                            }
                        }
                    }
                }
                _ = outbox_ticker.tick() => {
                    if let Err(err) = self.flush_outbox().await {
                        tracing::warn!(error = %err, "periodic outbox flush failed");
                    }
                }
            }
        }
    }

    fn last_checked_branch_sha(&self, number: u64, branch: UnstableBranch) -> Option<String> {
        let guard = self
            .last_checked
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.get(&(number, branch)).cloned()
    }

    fn set_last_checked_branch_sha(&self, number: u64, branch: UnstableBranch, sha: String) {
        let mut guard = self
            .last_checked
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.insert((number, branch), sha);
    }

    fn clear_last_checked(&self, number: u64) {
        let mut guard = self
            .last_checked
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for branch in UnstableBranch::ALL {
            guard.remove(&(number, branch));
        }
    }
}

#[async_trait]
impl ItemService for Poller {
    async fn register_item(&self, input: &str) -> Result<RegisterOutcome, ServiceError> {
        let parsed =
            parse_item_input(input).map_err(|err| ServiceError::InvalidInput(err.to_string()))?;

        if let Some(existing) = self
            .db
            .get_item_summary(parsed.number)
            .map_err(map_db_error)?
        {
            return Ok(RegisterOutcome {
                summary: existing,
                created: false,
            });
        }

        let (issue, issue_etag) = match self
            .github
            .fetch_issue(parsed.number, None)
            .await
            .map_err(|err| map_github_error_for_item(parsed.number, err))?
        {
            ConditionalResponse::Modified { data, etag } => (data, etag),
            ConditionalResponse::NotModified => {
                return Err(ServiceError::Upstream(format!(
                    "unexpected HTTP 304 Not Modified without ETag for item #{}",
                    parsed.number
                )));
            }
        };

        let now = Utc::now();

        if !issue.is_pull_request {
            let is_closed = issue.state == ItemState::Closed;
            let tracking_status = if is_closed {
                TrackingStatus::Completed
            } else {
                TrackingStatus::Active
            };

            let item = WatchedItem {
                number: parsed.number,
                kind: ItemKind::Issue,
                title: issue.title,
                html_url: issue.html_url,
                state: issue.state,
                base_ref: None,
                merge_commit_sha: None,
                tracks_unstable: false,
                tracking_status,
                etag: issue_etag,
                added_at: now,
                updated_at: now,
            };

            self.db.upsert_item(&item).map_err(map_db_error)?;
            if is_closed {
                self.db
                    .record_milestone(parsed.number, Milestone::IssueClosed, true, now)
                    .map_err(map_db_error)?;
            }
        } else {
            let (pull, pull_etag) = match self
                .github
                .fetch_pull(parsed.number, None)
                .await
                .map_err(|err| map_github_error_for_item(parsed.number, err))?
            {
                ConditionalResponse::Modified { data, etag } => (data, etag),
                ConditionalResponse::NotModified => {
                    return Err(ServiceError::Upstream(format!(
                        "unexpected HTTP 304 Not Modified without ETag for pull request #{}",
                        parsed.number
                    )));
                }
            };

            let tracks_unstable = base_branch_tracks_unstable(&pull.base_ref);

            if pull.merged {
                if !tracks_unstable || pull.merge_commit_sha.is_none() {
                    let item = WatchedItem {
                        number: parsed.number,
                        kind: ItemKind::Pr,
                        title: pull.title,
                        html_url: pull.html_url,
                        state: ItemState::Closed,
                        base_ref: Some(pull.base_ref),
                        merge_commit_sha: pull.merge_commit_sha,
                        tracks_unstable,
                        tracking_status: TrackingStatus::Completed,
                        etag: pull_etag,
                        added_at: now,
                        updated_at: now,
                    };
                    self.db.upsert_item(&item).map_err(map_db_error)?;
                    self.db
                        .record_milestone(parsed.number, Milestone::PrMerged, true, now)
                        .map_err(map_db_error)?;
                } else {
                    let sha = pull.merge_commit_sha.as_deref().unwrap_or_default();
                    let in_nixpkgs = self
                        .github
                        .is_commit_in_branch(UnstableBranch::NixpkgsUnstable.as_str(), sha)
                        .await
                        .map_err(map_github_error)?;
                    let in_nixos = self
                        .github
                        .is_commit_in_branch(UnstableBranch::NixosUnstable.as_str(), sha)
                        .await
                        .map_err(map_github_error)?;

                    let tracking_status = if in_nixpkgs && in_nixos {
                        TrackingStatus::Completed
                    } else {
                        TrackingStatus::Active
                    };

                    let item = WatchedItem {
                        number: parsed.number,
                        kind: ItemKind::Pr,
                        title: pull.title,
                        html_url: pull.html_url,
                        state: ItemState::Closed,
                        base_ref: Some(pull.base_ref),
                        merge_commit_sha: pull.merge_commit_sha,
                        tracks_unstable: true,
                        tracking_status,
                        etag: pull_etag,
                        added_at: now,
                        updated_at: now,
                    };

                    self.db.upsert_item(&item).map_err(map_db_error)?;
                    self.db
                        .record_milestone(parsed.number, Milestone::PrMerged, true, now)
                        .map_err(map_db_error)?;
                    if in_nixpkgs {
                        self.db
                            .record_milestone(
                                parsed.number,
                                Milestone::PrNixpkgsUnstable,
                                true,
                                now,
                            )
                            .map_err(map_db_error)?;
                    }
                    if in_nixos {
                        self.db
                            .record_milestone(parsed.number, Milestone::PrNixosUnstable, true, now)
                            .map_err(map_db_error)?;
                    }
                }
            } else if pull.state == ItemState::Closed {
                let item = WatchedItem {
                    number: parsed.number,
                    kind: ItemKind::Pr,
                    title: pull.title,
                    html_url: pull.html_url,
                    state: ItemState::Closed,
                    base_ref: Some(pull.base_ref),
                    merge_commit_sha: None,
                    tracks_unstable,
                    tracking_status: TrackingStatus::Completed,
                    etag: pull_etag,
                    added_at: now,
                    updated_at: now,
                };
                self.db.upsert_item(&item).map_err(map_db_error)?;
                self.db
                    .record_milestone(parsed.number, Milestone::PrClosed, true, now)
                    .map_err(map_db_error)?;
            } else {
                let item = WatchedItem {
                    number: parsed.number,
                    kind: ItemKind::Pr,
                    title: pull.title,
                    html_url: pull.html_url,
                    state: ItemState::Open,
                    base_ref: Some(pull.base_ref),
                    merge_commit_sha: None,
                    tracks_unstable,
                    tracking_status: TrackingStatus::Active,
                    etag: pull_etag,
                    added_at: now,
                    updated_at: now,
                };
                self.db.upsert_item(&item).map_err(map_db_error)?;
            }
        }

        let summary = self
            .db
            .get_item_summary(parsed.number)
            .map_err(map_db_error)?
            .ok_or_else(|| {
                ServiceError::Internal(format!(
                    "watched item #{} missing immediately after upsert",
                    parsed.number
                ))
            })?;

        Ok(RegisterOutcome {
            summary,
            created: true,
        })
    }

    async fn list_items(
        &self,
        filter: ItemStatusFilter,
    ) -> Result<Vec<WatchedItemSummary>, ServiceError> {
        self.db.list_items(filter).map_err(map_db_error)
    }

    async fn remove_item(&self, number: u64) -> Result<bool, ServiceError> {
        let removed = self.db.remove_item(number).map_err(map_db_error)?;
        self.clear_last_checked(number);
        Ok(removed)
    }

    async fn list_events(&self, limit: usize) -> Result<Vec<EventLogEntry>, ServiceError> {
        self.db.list_events(limit).map_err(map_db_error)
    }

    async fn trigger_poll(&self) -> Result<PollCycleReport, ServiceError> {
        self.poll_cycle().await
    }
}

async fn wait_for_shutdown(shutdown_rx: &mut watch::Receiver<bool>) {
    if *shutdown_rx.borrow_and_update() {
        return;
    }
    while shutdown_rx.changed().await.is_ok() {
        if *shutdown_rx.borrow_and_update() {
            return;
        }
    }
}

fn map_db_error(err: DbError) -> ServiceError {
    ServiceError::Internal(err.to_string())
}

fn map_github_error_for_item(number: u64, err: GitHubError) -> ServiceError {
    match err {
        GitHubError::NotFound(_) => {
            ServiceError::NotFound(format!("NixOS/nixpkgs item #{number} was not found"))
        }
        other => ServiceError::Upstream(other.to_string()),
    }
}

fn map_github_error(err: GitHubError) -> ServiceError {
    ServiceError::Upstream(err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{DeliveryStatus, MilestoneEvent};
    use crate::github::{GitHubIssueData, GitHubPullData};
    use std::collections::VecDeque;

    #[derive(Debug, Clone)]
    struct MockIssueEntry {
        data: GitHubIssueData,
        etag: Option<String>,
    }

    #[derive(Debug, Clone)]
    struct MockPullEntry {
        data: GitHubPullData,
        etag: Option<String>,
    }

    #[derive(Debug, Clone)]
    struct MockBranchEntry {
        head_sha: String,
        etag: Option<String>,
        contained_commits: HashSet<String>,
    }

    #[derive(Debug, Default)]
    struct MockGitHubState {
        issues: HashMap<u64, Result<MockIssueEntry, GitHubError>>,
        pulls: HashMap<u64, Result<MockPullEntry, GitHubError>>,
        branches: HashMap<String, MockBranchEntry>,
        fetch_issue_calls: usize,
        fetch_pull_calls: usize,
        fetch_branch_head_calls: HashMap<String, usize>,
        compare_calls: HashMap<(String, String), usize>,
    }

    #[derive(Debug, Default)]
    struct MockGitHub {
        state: Mutex<MockGitHubState>,
    }

    impl MockGitHub {
        fn new() -> Self {
            Self::default()
        }

        fn set_open_issue(&self, number: u64, title: &str, etag: Option<&str>) {
            let mut guard = self.state.lock().unwrap();
            guard.issues.insert(
                number,
                Ok(MockIssueEntry {
                    data: GitHubIssueData {
                        number,
                        title: title.to_string(),
                        html_url: format!("https://github.com/NixOS/nixpkgs/issues/{number}"),
                        state: ItemState::Open,
                        is_pull_request: false,
                    },
                    etag: etag.map(ToOwned::to_owned),
                }),
            );
        }

        fn set_closed_issue(&self, number: u64, title: &str, etag: Option<&str>) {
            let mut guard = self.state.lock().unwrap();
            guard.issues.insert(
                number,
                Ok(MockIssueEntry {
                    data: GitHubIssueData {
                        number,
                        title: title.to_string(),
                        html_url: format!("https://github.com/NixOS/nixpkgs/issues/{number}"),
                        state: ItemState::Closed,
                        is_pull_request: false,
                    },
                    etag: etag.map(ToOwned::to_owned),
                }),
            );
        }

        fn set_issue_error(&self, number: u64, err: GitHubError) {
            self.state.lock().unwrap().issues.insert(number, Err(err));
        }

        #[allow(clippy::too_many_arguments)]
        fn set_pull(
            &self,
            number: u64,
            title: &str,
            state: ItemState,
            merged: bool,
            base_ref: &str,
            merge_commit_sha: Option<&str>,
            etag: Option<&str>,
        ) {
            let mut guard = self.state.lock().unwrap();
            let html_url = format!("https://github.com/NixOS/nixpkgs/pull/{number}");
            guard.issues.insert(
                number,
                Ok(MockIssueEntry {
                    data: GitHubIssueData {
                        number,
                        title: title.to_string(),
                        html_url: html_url.clone(),
                        state,
                        is_pull_request: true,
                    },
                    etag: etag.map(|e| format!("issue-{e}")),
                }),
            );
            guard.pulls.insert(
                number,
                Ok(MockPullEntry {
                    data: GitHubPullData {
                        number,
                        title: title.to_string(),
                        html_url,
                        state,
                        merged,
                        base_ref: base_ref.to_string(),
                        merge_commit_sha: merge_commit_sha.map(ToOwned::to_owned),
                    },
                    etag: etag.map(ToOwned::to_owned),
                }),
            );
        }

        fn set_branch(&self, branch: &str, head_sha: &str, etag: Option<&str>, commits: &[&str]) {
            let mut guard = self.state.lock().unwrap();
            guard.branches.insert(
                branch.to_string(),
                MockBranchEntry {
                    head_sha: head_sha.to_string(),
                    etag: etag.map(ToOwned::to_owned),
                    contained_commits: commits.iter().map(|s| (*s).to_string()).collect(),
                },
            );
        }

        fn fetch_issue_calls(&self) -> usize {
            self.state.lock().unwrap().fetch_issue_calls
        }

        fn fetch_pull_calls(&self) -> usize {
            self.state.lock().unwrap().fetch_pull_calls
        }

        fn total_branch_head_calls(&self) -> usize {
            self.state
                .lock()
                .unwrap()
                .fetch_branch_head_calls
                .values()
                .sum()
        }

        fn compare_count(&self, branch: &str, commit_sha: &str) -> usize {
            self.state
                .lock()
                .unwrap()
                .compare_calls
                .get(&(branch.to_string(), commit_sha.to_string()))
                .copied()
                .unwrap_or(0)
        }

        fn total_compare_calls(&self) -> usize {
            self.state.lock().unwrap().compare_calls.values().sum()
        }
    }

    #[async_trait]
    impl GitHubApi for MockGitHub {
        async fn fetch_issue(
            &self,
            number: u64,
            etag: Option<&str>,
        ) -> Result<ConditionalResponse<GitHubIssueData>, GitHubError> {
            let mut guard = self.state.lock().unwrap();
            guard.fetch_issue_calls += 1;
            let entry = guard
                .issues
                .get(&number)
                .cloned()
                .unwrap_or_else(|| Err(GitHubError::NotFound(format!("issue #{number}"))))?;

            if let (Some(req_etag), Some(cur_etag)) = (etag, entry.etag.as_deref())
                && req_etag == cur_etag
            {
                return Ok(ConditionalResponse::NotModified);
            }

            Ok(ConditionalResponse::Modified {
                data: entry.data,
                etag: entry.etag,
            })
        }

        async fn fetch_pull(
            &self,
            number: u64,
            etag: Option<&str>,
        ) -> Result<ConditionalResponse<GitHubPullData>, GitHubError> {
            let mut guard = self.state.lock().unwrap();
            guard.fetch_pull_calls += 1;
            let entry = guard
                .pulls
                .get(&number)
                .cloned()
                .unwrap_or_else(|| Err(GitHubError::NotFound(format!("pull #{number}"))))?;

            if let (Some(req_etag), Some(cur_etag)) = (etag, entry.etag.as_deref())
                && req_etag == cur_etag
            {
                return Ok(ConditionalResponse::NotModified);
            }

            Ok(ConditionalResponse::Modified {
                data: entry.data,
                etag: entry.etag,
            })
        }

        async fn fetch_branch_head(
            &self,
            branch: &str,
            etag: Option<&str>,
        ) -> Result<ConditionalResponse<String>, GitHubError> {
            let mut guard = self.state.lock().unwrap();
            *guard
                .fetch_branch_head_calls
                .entry(branch.to_string())
                .or_insert(0) += 1;

            let entry = guard
                .branches
                .get(branch)
                .cloned()
                .ok_or_else(|| GitHubError::NotFound(format!("branch {branch}")))?;

            if let (Some(req_etag), Some(cur_etag)) = (etag, entry.etag.as_deref())
                && req_etag == cur_etag
            {
                return Ok(ConditionalResponse::NotModified);
            }

            Ok(ConditionalResponse::Modified {
                data: entry.head_sha,
                etag: entry.etag,
            })
        }

        async fn is_commit_in_branch(
            &self,
            branch: &str,
            commit_sha: &str,
        ) -> Result<bool, GitHubError> {
            let mut guard = self.state.lock().unwrap();
            *guard
                .compare_calls
                .entry((branch.to_string(), commit_sha.to_string()))
                .or_insert(0) += 1;

            let entry = guard
                .branches
                .get(branch)
                .ok_or_else(|| GitHubError::NotFound(format!("branch {branch}")))?;
            Ok(entry.contained_commits.contains(commit_sha))
        }
    }

    #[derive(Debug, Default)]
    struct MockNotifierState {
        delivered: Vec<(u64, Milestone, i64)>,
        scripted_responses: VecDeque<Result<(), NotifyError>>,
        attempts: usize,
    }

    #[derive(Debug, Default)]
    struct MockNotifier {
        state: Mutex<MockNotifierState>,
    }

    impl MockNotifier {
        fn new() -> Self {
            Self::default()
        }

        fn push_response(&self, res: Result<(), NotifyError>) {
            self.state.lock().unwrap().scripted_responses.push_back(res);
        }

        fn delivered_milestones(&self) -> Vec<(u64, Milestone)> {
            self.state
                .lock()
                .unwrap()
                .delivered
                .iter()
                .map(|(num, ms, _)| (*num, *ms))
                .collect()
        }

        fn total_attempts(&self) -> usize {
            self.state.lock().unwrap().attempts
        }
    }

    #[async_trait]
    impl Notifier for MockNotifier {
        async fn send_milestone(
            &self,
            item: &WatchedItem,
            event: &MilestoneEvent,
        ) -> Result<(), NotifyError> {
            let mut guard = self.state.lock().unwrap();
            guard.attempts += 1;
            let outcome = guard.scripted_responses.pop_front().unwrap_or(Ok(()));
            if outcome.is_ok() {
                guard
                    .delivered
                    .push((item.number, event.milestone, event.id));
            }
            outcome
        }
    }

    fn setup_poller() -> (Arc<Poller>, Arc<MockGitHub>, Arc<MockNotifier>) {
        let db = Database::open_in_memory().expect("in-memory sqlite db");
        let github = Arc::new(MockGitHub::new());
        let notifier = Arc::new(MockNotifier::new());
        let poller = Arc::new(Poller::new(db, github.clone(), notifier.clone()));
        (poller, github, notifier)
    }

    #[tokio::test]
    async fn open_issue_registers_is_idempotent_and_delivers_webhook_on_close() {
        let (poller, github, notifier) = setup_poller();
        github.set_open_issue(351_235, "nixos/nginx: reload fails", Some("\"etag-v1\""));

        // Initial registration creates active issue with 0 baseline events.
        let outcome = poller.register_item("#351235").await.unwrap();
        assert!(outcome.created);
        assert_eq!(outcome.summary.item.number, 351_235);
        assert_eq!(outcome.summary.item.kind, ItemKind::Issue);
        assert_eq!(outcome.summary.item.state, ItemState::Open);
        assert_eq!(outcome.summary.item.tracking_status, TrackingStatus::Active);
        assert!(outcome.summary.milestones.is_empty());
        assert_eq!(github.fetch_issue_calls(), 1);

        // Re-registering via full URL is idempotent and does not hit GitHub or duplicate rows.
        let duplicate = poller
            .register_item("https://github.com/NixOS/nixpkgs/issues/351235")
            .await
            .unwrap();
        assert!(!duplicate.created);
        assert_eq!(duplicate.summary, outcome.summary);
        assert_eq!(github.fetch_issue_calls(), 1);

        // Poll cycle while unchanged (HTTP 304 NotModified via ETag).
        let report_unchanged = poller.poll_cycle().await.unwrap();
        assert_eq!(
            report_unchanged,
            PollCycleReport {
                items_checked: 1,
                milestones_recorded: 0,
                notifications_sent: 0,
                notifications_retried: 0,
            }
        );
        assert!(notifier.delivered_milestones().is_empty());

        // Issue transitions to closed on GitHub.
        github.set_closed_issue(351_235, "nixos/nginx: reload fails", Some("\"etag-v2\""));
        let report_closed = poller.poll_cycle().await.unwrap();
        assert_eq!(
            report_closed,
            PollCycleReport {
                items_checked: 1,
                milestones_recorded: 1,
                notifications_sent: 1,
                notifications_retried: 0,
            }
        );
        assert_eq!(
            notifier.delivered_milestones(),
            vec![(351_235, Milestone::IssueClosed)]
        );

        let completed = poller
            .database()
            .get_item_summary(351_235)
            .unwrap()
            .unwrap();
        assert_eq!(completed.item.state, ItemState::Closed);
        assert_eq!(completed.item.tracking_status, TrackingStatus::Completed);
        assert_eq!(completed.milestones.len(), 1);
        assert_eq!(completed.milestones[0].milestone, Milestone::IssueClosed);
        assert!(!completed.milestones[0].is_baseline);
        assert_eq!(
            completed.milestones[0].delivery_status,
            DeliveryStatus::Delivered
        );

        // Subsequent poll cycle skips completed issue completely.
        let calls_before = github.fetch_issue_calls();
        let report_after = poller.poll_cycle().await.unwrap();
        assert_eq!(report_after.items_checked, 0);
        assert_eq!(github.fetch_issue_calls(), calls_before);
        assert_eq!(notifier.delivered_milestones().len(), 1);
    }

    #[tokio::test]
    async fn already_merged_pr_records_baseline_without_webhooks_then_notifies_on_remaining_channel()
     {
        let (poller, github, notifier) = setup_poller();
        let merge_sha = "abc123mergedsha";

        github.set_pull(
            351_234,
            "hello: 2.12.1 -> 2.12.2",
            ItemState::Closed,
            true,
            "master",
            Some(merge_sha),
            Some("\"pr-etag-1\""),
        );
        // Already in nixpkgs-unstable, NOT yet in nixos-unstable.
        github.set_branch(
            "nixpkgs-unstable",
            "nixpkgs-head-1",
            Some("\"nixpkgs-etag-1\""),
            &[merge_sha],
        );
        github.set_branch(
            "nixos-unstable",
            "nixos-head-1",
            Some("\"nixos-etag-1\""),
            &[],
        );

        let outcome = poller
            .register_item("https://github.com/NixOS/nixpkgs/pull/351234")
            .await
            .unwrap();
        assert!(outcome.created);
        assert_eq!(outcome.summary.item.kind, ItemKind::Pr);
        assert_eq!(outcome.summary.item.state, ItemState::Closed);
        assert!(outcome.summary.item.tracks_unstable);
        assert_eq!(outcome.summary.item.tracking_status, TrackingStatus::Active);
        assert_eq!(outcome.summary.milestones.len(), 2);

        for ev in &outcome.summary.milestones {
            assert!(ev.is_baseline);
            assert_eq!(ev.delivery_status, DeliveryStatus::SkippedBaseline);
        }
        let baseline_kinds: Vec<Milestone> = outcome
            .summary
            .milestones
            .iter()
            .map(|m| m.milestone)
            .collect();
        assert_eq!(
            baseline_kinds,
            vec![Milestone::PrMerged, Milestone::PrNixpkgsUnstable]
        );

        // Flushing outbox and polling before nixos-unstable advances sends 0 webhooks!
        assert_eq!(poller.flush_outbox().await.unwrap(), (0, 0));
        let cycle_still_waiting = poller.poll_cycle().await.unwrap();
        assert_eq!(cycle_still_waiting.milestones_recorded, 0);
        assert_eq!(cycle_still_waiting.notifications_sent, 0);
        assert!(notifier.delivered_milestones().is_empty());

        // Next poll: nixos-unstable advances to include merge_sha.
        github.set_branch(
            "nixos-unstable",
            "nixos-head-2",
            Some("\"nixos-etag-2\""),
            &[merge_sha],
        );
        let cycle_landed = poller.poll_cycle().await.unwrap();
        assert_eq!(
            cycle_landed,
            PollCycleReport {
                items_checked: 1,
                milestones_recorded: 1,
                notifications_sent: 1,
                notifications_retried: 0,
            }
        );

        // Only pr_nixos_unstable was delivered via webhook!
        assert_eq!(
            notifier.delivered_milestones(),
            vec![(351_234, Milestone::PrNixosUnstable)]
        );

        let final_summary = poller
            .database()
            .get_item_summary(351_234)
            .unwrap()
            .unwrap();
        assert_eq!(
            final_summary.item.tracking_status,
            TrackingStatus::Completed
        );
        assert_eq!(final_summary.milestones.len(), 3);
        assert_eq!(
            final_summary.milestones[2].milestone,
            Milestone::PrNixosUnstable
        );
        assert!(!final_summary.milestones[2].is_baseline);
        assert_eq!(
            final_summary.milestones[2].delivery_status,
            DeliveryStatus::Delivered
        );
    }

    #[tokio::test]
    async fn open_pr_targeting_release_branch_completes_on_merge_without_unstable_queries() {
        let (poller, github, notifier) = setup_poller();

        github.set_pull(
            360_100,
            "openssl: backport security fix",
            ItemState::Open,
            false,
            "release-26.05",
            None,
            Some("\"rel-etag-1\""),
        );

        let outcome = poller.register_item("360100").await.unwrap();
        assert!(outcome.created);
        assert!(!outcome.summary.item.tracks_unstable);
        assert_eq!(outcome.summary.item.tracking_status, TrackingStatus::Active);
        assert_eq!(
            outcome.summary.item.base_ref.as_deref(),
            Some("release-26.05")
        );

        // PR merges into release-26.05.
        github.set_pull(
            360_100,
            "openssl: backport security fix",
            ItemState::Closed,
            true,
            "release-26.05",
            Some("rel2605mergesha"),
            Some("\"rel-etag-2\""),
        );

        let report = poller.poll_cycle().await.unwrap();
        assert_eq!(
            report,
            PollCycleReport {
                items_checked: 1,
                milestones_recorded: 1,
                notifications_sent: 1,
                notifications_retried: 0,
            }
        );
        assert_eq!(
            notifier.delivered_milestones(),
            vec![(360_100, Milestone::PrMerged)]
        );

        // Must NOT have queried unstable branch heads or compare endpoints!
        assert_eq!(github.total_branch_head_calls(), 0);
        assert_eq!(github.total_compare_calls(), 0);

        let stored = poller
            .database()
            .get_item_summary(360_100)
            .unwrap()
            .unwrap();
        assert_eq!(stored.item.tracking_status, TrackingStatus::Completed);
        assert_eq!(
            stored.item.merge_commit_sha.as_deref(),
            Some("rel2605mergesha")
        );

        // Next poll cycle does not touch GitHub at all.
        let pulls_before = github.fetch_pull_calls();
        let next_report = poller.poll_cycle().await.unwrap();
        assert_eq!(next_report.items_checked, 0);
        assert_eq!(github.fetch_pull_calls(), pulls_before);
    }

    #[tokio::test]
    async fn open_pr_closing_without_merge_sends_pr_closed_and_completes() {
        let (poller, github, notifier) = setup_poller();

        github.set_pull(
            360_200,
            "wip: experimental refactor",
            ItemState::Open,
            false,
            "staging",
            None,
            Some("\"wip-etag-1\""),
        );

        let outcome = poller.register_item("#360200").await.unwrap();
        assert!(outcome.created);
        assert!(outcome.summary.item.tracks_unstable);
        assert_eq!(outcome.summary.item.tracking_status, TrackingStatus::Active);

        // Closes unmerged (even if GitHub payload happened to carry a test merge SHA).
        github.set_pull(
            360_200,
            "wip: experimental refactor",
            ItemState::Closed,
            false,
            "staging",
            Some("unmerged-test-sha"),
            Some("\"wip-etag-2\""),
        );

        let report = poller.poll_cycle().await.unwrap();
        assert_eq!(
            report,
            PollCycleReport {
                items_checked: 1,
                milestones_recorded: 1,
                notifications_sent: 1,
                notifications_retried: 0,
            }
        );
        assert_eq!(
            notifier.delivered_milestones(),
            vec![(360_200, Milestone::PrClosed)]
        );
        assert_eq!(github.total_branch_head_calls(), 0);
        assert_eq!(github.total_compare_calls(), 0);

        let stored = poller
            .database()
            .get_item_summary(360_200)
            .unwrap()
            .unwrap();
        assert_eq!(stored.item.state, ItemState::Closed);
        assert_eq!(stored.item.merge_commit_sha, None);
        assert_eq!(stored.item.tracking_status, TrackingStatus::Completed);
    }

    #[tokio::test]
    async fn unchanged_branch_head_skips_redundant_compare_calls_across_poll_cycles() {
        let (poller, github, notifier) = setup_poller();
        let sha_first = "merge-sha-pr-1";
        let sha_second = "merge-sha-pr-2";

        // Start with open PR #1 targeting master.
        github.set_pull(
            361_001,
            "pkg1: init at 1.0",
            ItemState::Open,
            false,
            "master",
            None,
            Some("\"pr1-open\""),
        );
        github.set_branch(
            "nixpkgs-unstable",
            "nixpkgs-sha-v1",
            Some("\"nixpkgs-etag-v1\""),
            &[sha_first],
        );
        github.set_branch(
            "nixos-unstable",
            "nixos-sha-v1",
            Some("\"nixos-etag-v1\""),
            &[],
        );

        poller.register_item("361001").await.unwrap();

        // PR #1 merges on Cycle 1: immediately checks both unstable branches in the same cycle!
        github.set_pull(
            361_001,
            "pkg1: init at 1.0",
            ItemState::Closed,
            true,
            "master",
            Some(sha_first),
            Some("\"pr1-merged\""),
        );

        let cycle1 = poller.poll_cycle().await.unwrap();
        assert_eq!(cycle1.items_checked, 1);
        // Recorded pr_merged + pr_nixpkgs_unstable in the same cycle!
        assert_eq!(cycle1.milestones_recorded, 2);
        assert_eq!(cycle1.notifications_sent, 2);
        assert_eq!(
            notifier.delivered_milestones(),
            vec![
                (361_001, Milestone::PrMerged),
                (361_001, Milestone::PrNixpkgsUnstable),
            ]
        );
        assert_eq!(github.compare_count("nixpkgs-unstable", sha_first), 1);
        assert_eq!(github.compare_count("nixos-unstable", sha_first), 1);

        // Cycles 2 & 3: nixos-unstable returns NotModified (same ETag & HEAD SHA).
        // Compare call count for (nixos-unstable, sha_first) MUST remain 1!
        let cycle2 = poller.poll_cycle().await.unwrap();
        assert_eq!(cycle2.milestones_recorded, 0);
        assert_eq!(github.compare_count("nixos-unstable", sha_first), 1);

        let cycle3 = poller.poll_cycle().await.unwrap();
        assert_eq!(cycle3.milestones_recorded, 0);
        assert_eq!(github.compare_count("nixos-unstable", sha_first), 1);

        // Now register a second already-merged PR AFTER branch_heads was already cached!
        github.set_pull(
            361_002,
            "pkg2: init at 2.0",
            ItemState::Closed,
            true,
            "master",
            Some(sha_second),
            Some("\"pr2-merged\""),
        );
        poller.register_item("361002").await.unwrap();
        // Baseline check ran 1 compare against nixos-unstable during register_item.
        assert_eq!(github.compare_count("nixos-unstable", sha_second), 1);

        // Cycle 4 (still NotModified at nixos-sha-v1): PR #1 is still skipped, PR #2 is checked once
        // against cached nixos-sha-v1 and then cached in last_checked.
        poller.poll_cycle().await.unwrap();
        assert_eq!(github.compare_count("nixos-unstable", sha_first), 1);
        assert_eq!(github.compare_count("nixos-unstable", sha_second), 2);

        // Cycle 5 (still NotModified at nixos-sha-v1): BOTH PR #1 and PR #2 skip compare calls!
        poller.poll_cycle().await.unwrap();
        assert_eq!(github.compare_count("nixos-unstable", sha_first), 1);
        assert_eq!(github.compare_count("nixos-unstable", sha_second), 2);

        // Even if GitHub returns HTTP 200 Modified with a new/missing ETag but the SAME head_sha,
        // branch_advanced is false and last_checked matches head_sha, so compare calls are still skipped!
        github.set_branch(
            "nixos-unstable",
            "nixos-sha-v1",
            Some("\"nixos-etag-v1-revalidated\""),
            &[],
        );
        poller.poll_cycle().await.unwrap();
        assert_eq!(github.compare_count("nixos-unstable", sha_first), 1);
        assert_eq!(github.compare_count("nixos-unstable", sha_second), 2);

        // Cycle 6: nixos-unstable advances to v2 containing sha_first (and nixpkgs-unstable advances for PR #2).
        github.set_branch(
            "nixpkgs-unstable",
            "nixpkgs-sha-v2",
            Some("\"nixpkgs-etag-v2\""),
            &[sha_first, sha_second],
        );
        github.set_branch(
            "nixos-unstable",
            "nixos-sha-v2",
            Some("\"nixos-etag-v2\""),
            &[sha_first, sha_second],
        );

        let cycle6 = poller.poll_cycle().await.unwrap();
        assert_eq!(cycle6.items_checked, 2);
        // PR #1 gets pr_nixos_unstable; PR #2 gets pr_nixpkgs_unstable + pr_nixos_unstable.
        assert_eq!(cycle6.milestones_recorded, 3);
        assert_eq!(cycle6.notifications_sent, 3);

        assert_eq!(
            poller
                .database()
                .get_item(361_001)
                .unwrap()
                .unwrap()
                .tracking_status,
            TrackingStatus::Completed
        );
        assert_eq!(
            poller
                .database()
                .get_item(361_002)
                .unwrap()
                .unwrap()
                .tracking_status,
            TrackingStatus::Completed
        );
    }

    #[tokio::test]
    async fn webhook_429_retry_backs_off_in_outbox_and_delivers_once_without_duplicates() {
        let (poller, github, notifier) = setup_poller();
        github.set_open_issue(370_001, "fix flaky hydra test", Some("\"e1\""));
        poller.register_item("370001").await.unwrap();

        // Script a 429 rate-limit failure with Retry-After = 1s on first delivery attempt.
        notifier.push_response(Err(NotifyError::Retryable {
            message: "Discord webhook rate limited (HTTP 429)".to_string(),
            retry_after: Some(Duration::from_secs(1)),
        }));

        // Close issue and run poll cycle.
        github.set_closed_issue(370_001, "fix flaky hydra test", Some("\"e2\""));
        let report = poller.poll_cycle().await.unwrap();
        assert_eq!(
            report,
            PollCycleReport {
                items_checked: 1,
                milestones_recorded: 1,
                notifications_sent: 0,
                notifications_retried: 1,
            }
        );
        assert!(notifier.delivered_milestones().is_empty());
        assert_eq!(notifier.total_attempts(), 1);

        // Verify event stays Pending in SQLite outbox with attempt=1, last_error, and future next_attempt_at.
        let pending_summary = poller
            .database()
            .get_item_summary(370_001)
            .unwrap()
            .unwrap();
        assert_eq!(pending_summary.milestones.len(), 1);
        let pending_ev = &pending_summary.milestones[0];
        assert_eq!(pending_ev.delivery_status, DeliveryStatus::Pending);
        assert_eq!(pending_ev.delivery_attempts, 1);
        assert!(pending_ev.next_attempt_at.is_some());
        assert!(
            pending_ev
                .last_error
                .as_deref()
                .unwrap_or_default()
                .contains("429")
        );

        // Immediate flush_outbox before backoff elapses must NOT retry yet!
        assert_eq!(poller.flush_outbox().await.unwrap(), (0, 0));
        assert_eq!(notifier.total_attempts(), 1);

        // Wait for the 1-second Retry-After window to elapse, then flush_outbox succeeds!
        tokio::time::sleep(Duration::from_millis(1100)).await;
        assert_eq!(poller.flush_outbox().await.unwrap(), (1, 0));
        assert_eq!(notifier.total_attempts(), 2);
        assert_eq!(
            notifier.delivered_milestones(),
            vec![(370_001, Milestone::IssueClosed)]
        );

        let delivered_summary = poller
            .database()
            .get_item_summary(370_001)
            .unwrap()
            .unwrap();
        let delivered_ev = &delivered_summary.milestones[0];
        assert_eq!(delivered_ev.delivery_status, DeliveryStatus::Delivered);
        assert_eq!(delivered_ev.delivery_attempts, 2);
        assert_eq!(delivered_ev.next_attempt_at, None);
        assert_eq!(delivered_ev.last_error, None);
        assert!(delivered_ev.delivered_at.is_some());

        // Subsequent outbox flushes must NOT re-deliver!
        assert_eq!(poller.flush_outbox().await.unwrap(), (0, 0));
        assert_eq!(notifier.total_attempts(), 2);
        assert_eq!(notifier.delivered_milestones().len(), 1);

        // Permanent 4xx webhook failure backs off for 1h without dropping the event.
        github.set_open_issue(370_002, "permanent webhook error case", Some("\"p1\""));
        poller.register_item("370002").await.unwrap();
        notifier.push_response(Err(NotifyError::Permanent(
            "Discord webhook rejected request (HTTP 400)".to_string(),
        )));
        github.set_closed_issue(370_002, "permanent webhook error case", Some("\"p2\""));

        let perm_report = poller.poll_cycle().await.unwrap();
        assert_eq!(perm_report.milestones_recorded, 1);
        assert_eq!(perm_report.notifications_sent, 0);
        assert_eq!(perm_report.notifications_retried, 1);

        let perm_ev = &poller
            .database()
            .get_item_summary(370_002)
            .unwrap()
            .unwrap()
            .milestones[0];
        assert_eq!(perm_ev.delivery_status, DeliveryStatus::Pending);
        assert_eq!(perm_ev.delivery_attempts, 1);
        assert!(
            perm_ev
                .last_error
                .as_deref()
                .unwrap_or_default()
                .contains("400")
        );
        // Backed off for ~1h so immediate flush does not hammer the webhook.
        assert_eq!(poller.flush_outbox().await.unwrap(), (0, 0));
    }

    #[tokio::test]
    async fn item_service_crud_error_mapping_baseline_terminals_and_shutdown_loop() {
        let (poller, github, notifier) = setup_poller();

        // Invalid input -> ServiceError::InvalidInput
        assert!(matches!(
            poller
                .register_item("https://github.com/NixOS/nix/pull/10")
                .await,
            Err(ServiceError::InvalidInput(_))
        ));

        // Missing item -> ServiceError::NotFound
        assert!(matches!(
            poller.register_item("999999").await,
            Err(ServiceError::NotFound(_))
        ));

        // Upstream rate limit -> ServiceError::Upstream
        github.set_issue_error(500_001, GitHubError::RateLimited("rate limit".to_string()));
        assert!(matches!(
            poller.register_item("500001").await,
            Err(ServiceError::Upstream(_))
        ));

        // Already-closed issue at registration -> Completed at baseline, 0 webhooks.
        github.set_closed_issue(380_001, "already closed issue", Some("\"ic-1\""));
        let closed_issue = poller.register_item("380001").await.unwrap();
        assert!(closed_issue.created);
        assert_eq!(
            closed_issue.summary.item.tracking_status,
            TrackingStatus::Completed
        );
        assert_eq!(closed_issue.summary.milestones.len(), 1);
        assert_eq!(
            closed_issue.summary.milestones[0].delivery_status,
            DeliveryStatus::SkippedBaseline
        );

        // Already-closed unmerged PR at registration -> Completed at baseline, 0 webhooks.
        github.set_pull(
            380_002,
            "already abandoned pr",
            ItemState::Closed,
            false,
            "master",
            None,
            Some("\"pc-1\""),
        );
        let closed_pr = poller.register_item("380002").await.unwrap();
        assert!(closed_pr.created);
        assert_eq!(
            closed_pr.summary.item.tracking_status,
            TrackingStatus::Completed
        );
        assert_eq!(
            closed_pr.summary.milestones[0].milestone,
            Milestone::PrClosed
        );
        assert!(closed_pr.summary.milestones[0].is_baseline);

        // Already-merged PR already present in both unstable channels -> Completed at baseline, 0 webhooks.
        github.set_branch(
            "nixpkgs-unstable",
            "h-nixpkgs",
            Some("\"b1\""),
            &["done-sha"],
        );
        github.set_branch("nixos-unstable", "h-nixos", Some("\"b2\""), &["done-sha"]);
        github.set_pull(
            380_004,
            "already propagated pr",
            ItemState::Closed,
            true,
            "staging-next",
            Some("done-sha"),
            Some("\"pm-1\""),
        );
        let terminal_pr = poller.register_item("380004").await.unwrap();
        assert!(terminal_pr.created);
        assert_eq!(
            terminal_pr.summary.item.tracking_status,
            TrackingStatus::Completed
        );
        assert_eq!(terminal_pr.summary.milestones.len(), 3);
        assert!(
            terminal_pr
                .summary
                .milestones
                .iter()
                .all(|m| m.is_baseline && m.delivery_status == DeliveryStatus::SkippedBaseline)
        );

        // Open issue registered, then closed while run_until_shutdown loop is running.
        github.set_open_issue(380_003, "live watched issue", Some("\"live-1\""));
        poller.register_item("380003").await.unwrap();

        assert_eq!(
            poller
                .list_items(ItemStatusFilter::Active)
                .await
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            poller
                .list_items(ItemStatusFilter::Completed)
                .await
                .unwrap()
                .len(),
            3
        );
        assert_eq!(
            poller
                .list_items(ItemStatusFilter::All)
                .await
                .unwrap()
                .len(),
            4
        );

        github.set_closed_issue(380_003, "live watched issue", Some("\"live-2\""));
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let runner = Arc::clone(&poller);
        let handle = tokio::spawn(async move {
            runner
                .run_until_shutdown(Duration::from_millis(50), shutdown_rx)
                .await;
        });

        tokio::time::sleep(Duration::from_millis(120)).await;
        shutdown_tx.send(true).unwrap();
        tokio::time::timeout(Duration::from_secs(2), handle)
            .await
            .expect("poller loop should shut down promptly")
            .expect("poller task should not panic");

        assert_eq!(
            notifier.delivered_milestones(),
            vec![(380_003, Milestone::IssueClosed)]
        );

        // Events log lists baseline + delivered events (1 + 1 + 3 + 1 = 6).
        let events = poller.list_events(10).await.unwrap();
        assert_eq!(events.len(), 6);

        // Remove item cleans up DB and returns false on second removal.
        assert!(poller.remove_item(380_003).await.unwrap());
        assert!(!poller.remove_item(380_003).await.unwrap());
        assert_eq!(poller.list_events(10).await.unwrap().len(), 5);
    }

    #[tokio::test]
    async fn item_service_trigger_poll_runs_serialized_cycle_and_returns_report() {
        let (poller, github, notifier) = setup_poller();
        github.set_open_issue(390_001, "issue awaiting manual poll", Some("\"mp-1\""));
        github.set_pull(
            390_002,
            "pr awaiting manual poll",
            ItemState::Open,
            false,
            "release-26.05",
            None,
            Some("\"mp-pr-1\""),
        );

        let service: Arc<dyn ItemService> = poller.clone();
        service.register_item("390001").await.unwrap();
        service.register_item("390002").await.unwrap();

        // Close the issue and merge the release PR, then trigger two concurrent manual polls
        // to verify poll_lock serializes cycles cleanly without duplicating milestones or webhooks.
        github.set_closed_issue(390_001, "issue awaiting manual poll", Some("\"mp-2\""));
        github.set_pull(
            390_002,
            "pr awaiting manual poll",
            ItemState::Closed,
            true,
            "release-26.05",
            Some("rel-mp-sha"),
            Some("\"mp-pr-2\""),
        );

        let (first, second) = tokio::join!(service.trigger_poll(), service.trigger_poll());
        let first = first.unwrap();
        let second = second.unwrap();

        assert_eq!(
            first.items_checked + second.items_checked,
            2,
            "first serialized cycle should check both active items and complete them, leaving 0 for the second: first={first:?}, second={second:?}"
        );
        assert_eq!(first.milestones_recorded + second.milestones_recorded, 2);
        assert_eq!(first.notifications_sent + second.notifications_sent, 2);
        assert_eq!(
            first.notifications_retried + second.notifications_retried,
            0
        );
        assert_eq!(notifier.delivered_milestones().len(), 2);
    }
}
