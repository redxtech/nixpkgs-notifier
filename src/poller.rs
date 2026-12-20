use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use tokio::sync::watch;
use tokio::time::MissedTickBehavior;

use crate::config::AppConfig;
use crate::db::{Database, DbError};
use crate::domain::{
    BranchHead, EventLogEntry, ItemKind, ItemService, ItemState, ItemStatusFilter, Milestone,
    MilestoneEvent, PublicConfigResponse, RegisterOutcome, ServiceError, TrackingStatus,
    WatchedItem, WatchedItemSummary, parse_item_input_with_repo,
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
    config: Arc<AppConfig>,
    last_checked: Mutex<HashMap<(String, u64, String), String>>,
    poll_lock: tokio::sync::Mutex<()>,
    outbox_lock: tokio::sync::Mutex<()>,
}

impl fmt::Debug for Poller {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Poller")
            .field("db", &self.db)
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl Poller {
    pub fn new(
        db: Database,
        github: Arc<dyn GitHubApi>,
        notifier: Arc<dyn Notifier>,
        config: Arc<AppConfig>,
    ) -> Self {
        Self {
            db,
            github,
            notifier,
            config,
            last_checked: Mutex::new(HashMap::new()),
            poll_lock: tokio::sync::Mutex::new(()),
            outbox_lock: tokio::sync::Mutex::new(()),
        }
    }

    pub fn with_default_config(
        db: Database,
        github: Arc<dyn GitHubApi>,
        notifier: Arc<dyn Notifier>,
    ) -> Self {
        Self::new(
            db,
            github,
            notifier,
            Arc::new(AppConfig::default_nixpkgs(PathBuf::from("/dev/null"))),
        )
    }

    pub fn database(&self) -> &Database {
        &self.db
    }

    pub fn config(&self) -> &AppConfig {
        &self.config
    }

    pub async fn poll_cycle(&self) -> Result<PollCycleReport, ServiceError> {
        let _guard = self.poll_lock.lock().await;
        let active_records = self.db.list_active_item_records().map_err(map_db_error)?;
        let mut checked_items: HashSet<(String, u64)> = HashSet::new();
        let mut newly_merged_prs: HashSet<(String, u64)> = HashSet::new();
        let mut milestones_recorded = 0usize;

        // Step A: Poll open issues and unmerged active pull requests.
        for (item, _) in &active_records {
            let item_key = (item.repo.to_ascii_lowercase(), item.number);
            match item.kind {
                ItemKind::Issue => {
                    checked_items.insert(item_key);
                    match self
                        .github
                        .fetch_issue(&item.repo, item.number, item.etag.as_deref())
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
                            if is_closed {
                                let rule = self.config.rule_for_repo(&item.repo);
                                let notify = rule.should_notify(&Milestone::IssueClosed);
                                if self
                                    .db
                                    .record_milestone(
                                        &item.repo,
                                        item.number,
                                        &Milestone::IssueClosed,
                                        false,
                                        notify,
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
                }
                ItemKind::Pr if item.merge_commit_sha.is_none() => {
                    checked_items.insert(item_key.clone());
                    match self
                        .github
                        .fetch_pull(&item.repo, item.number, item.etag.as_deref())
                        .await
                        .map_err(map_github_error)?
                    {
                        ConditionalResponse::NotModified => {}
                        ConditionalResponse::Modified { data, etag } => {
                            let now = Utc::now();
                            let rule = self.config.rule_for_repo(&item.repo);
                            let tracks_branches =
                                rule.base_branch_tracks_downstream(&data.base_ref);
                            let mut updated = item.clone();
                            updated.title = data.title;
                            updated.html_url = data.html_url;
                            updated.base_ref = Some(data.base_ref);
                            updated.tracks_branches = tracks_branches;
                            updated.etag = etag;
                            updated.updated_at = now;

                            if data.merged {
                                let notify = rule.should_notify(&Milestone::PrMerged);
                                updated.state = ItemState::Closed;
                                updated.merge_commit_sha = data.merge_commit_sha.clone();

                                if !tracks_branches
                                    || rule.branches.is_empty()
                                    || data.merge_commit_sha.is_none()
                                {
                                    updated.tracking_status = TrackingStatus::Completed;
                                    self.db.upsert_item(&updated).map_err(map_db_error)?;
                                    if self
                                        .db
                                        .record_milestone(
                                            &item.repo,
                                            item.number,
                                            &Milestone::PrMerged,
                                            false,
                                            notify,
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
                                            &item.repo,
                                            item.number,
                                            &Milestone::PrMerged,
                                            false,
                                            notify,
                                            now,
                                        )
                                        .map_err(map_db_error)?
                                        .is_some()
                                    {
                                        milestones_recorded += 1;
                                    }
                                    newly_merged_prs.insert(item_key);
                                }
                            } else if data.state == ItemState::Closed {
                                let notify = rule.should_notify(&Milestone::PrClosed);
                                updated.state = ItemState::Closed;
                                updated.merge_commit_sha = None;
                                updated.tracking_status = TrackingStatus::Completed;
                                self.db.upsert_item(&updated).map_err(map_db_error)?;
                                if self
                                    .db
                                    .record_milestone(
                                        &item.repo,
                                        item.number,
                                        &Milestone::PrClosed,
                                        false,
                                        notify,
                                        now,
                                    )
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

        // Step B: Check configured downstream branch propagation for active merged pull requests.
        let active_after_step_a = self.db.list_active_item_records().map_err(map_db_error)?;
        let mut merged_by_repo: BTreeMap<String, Vec<(WatchedItem, Vec<MilestoneEvent>)>> =
            BTreeMap::new();
        for (item, milestones) in active_after_step_a {
            if item.kind == ItemKind::Pr && item.tracks_branches && item.merge_commit_sha.is_some()
            {
                let repo_lower = item.repo.to_ascii_lowercase();
                checked_items.insert((repo_lower.clone(), item.number));
                merged_by_repo
                    .entry(repo_lower)
                    .or_default()
                    .push((item, milestones));
            }
        }

        for (repo_lower, group_prs) in merged_by_repo {
            let repo = self.config.canonical_repo(&group_prs[0].0.repo);
            let rule = self.config.rule_for_repo(&repo);

            if rule.branches.is_empty() {
                for (pr, _) in &group_prs {
                    let mut completed = pr.clone();
                    completed.tracking_status = TrackingStatus::Completed;
                    completed.updated_at = Utc::now();
                    self.db.upsert_item(&completed).map_err(map_db_error)?;
                    self.clear_last_checked(&pr.repo, pr.number);
                }
                continue;
            }

            let mut reached: HashSet<(u64, Milestone)> = HashSet::new();
            for (pr, milestones) in &group_prs {
                for ev in milestones {
                    reached.insert((pr.number, ev.milestone.clone()));
                }
            }

            for branch in &rule.branches {
                let target_milestone = Milestone::branch(branch);
                let prs_missing_branch: Vec<&WatchedItem> = group_prs
                    .iter()
                    .map(|(pr, _)| pr)
                    .filter(|pr| !reached.contains(&(pr.number, target_milestone.clone())))
                    .collect();

                if prs_missing_branch.is_empty() {
                    continue;
                }

                let prev_head = self
                    .db
                    .get_branch_head(&repo, branch)
                    .map_err(map_db_error)?;
                let prev_etag = prev_head.as_ref().and_then(|h| h.etag.as_deref());

                let (current_sha, branch_advanced) = match self
                    .github
                    .fetch_branch_head(&repo, branch, prev_etag)
                    .await
                    .map_err(map_github_error)?
                {
                    ConditionalResponse::NotModified => {
                        let Some(prev) = prev_head.as_ref() else {
                            return Err(ServiceError::Upstream(format!(
                                "unexpected HTTP 304 Not Modified without cached head for {repo} branch '{branch}'"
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
                                repo: repo.clone(),
                                branch: branch.clone(),
                                head_sha: new_sha.clone(),
                                etag: effective_etag,
                                checked_at: Utc::now(),
                            })
                            .map_err(map_db_error)?;
                        (new_sha, advanced)
                    }
                };

                for pr in prs_missing_branch {
                    let Some(merge_sha) = pr.merge_commit_sha.as_deref() else {
                        continue;
                    };

                    let newly_merged = newly_merged_prs.contains(&(repo_lower.clone(), pr.number));
                    let already_checked_at_current_head = self
                        .last_checked_branch_sha(&pr.repo, pr.number, branch)
                        .as_deref()
                        == Some(current_sha.as_str());

                    let should_check =
                        branch_advanced || newly_merged || !already_checked_at_current_head;

                    if should_check {
                        let landed = self
                            .github
                            .is_commit_in_branch(&repo, branch, merge_sha)
                            .await
                            .map_err(map_github_error)?;
                        self.set_last_checked_branch_sha(
                            &pr.repo,
                            pr.number,
                            branch,
                            current_sha.clone(),
                        );

                        if landed {
                            let now = Utc::now();
                            let notify = rule.should_notify(&target_milestone);
                            if self
                                .db
                                .record_milestone(
                                    &pr.repo,
                                    pr.number,
                                    &target_milestone,
                                    false,
                                    notify,
                                    now,
                                )
                                .map_err(map_db_error)?
                                .is_some()
                            {
                                milestones_recorded += 1;
                            }
                            reached.insert((pr.number, target_milestone.clone()));
                        }
                    }
                }
            }

            for (pr, _) in &group_prs {
                let all_landed = rule
                    .branches
                    .iter()
                    .all(|branch| reached.contains(&(pr.number, Milestone::branch(branch))));
                if all_landed {
                    let mut completed = pr.clone();
                    completed.tracking_status = TrackingStatus::Completed;
                    completed.updated_at = Utc::now();
                    self.db.upsert_item(&completed).map_err(map_db_error)?;
                    self.clear_last_checked(&pr.repo, pr.number);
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
        let _guard = self.outbox_lock.lock().await;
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
                        repo = %item.repo,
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
                        repo = %item.repo,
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
                        repo = %item.repo,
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

    fn build_summary(
        &self,
        item: WatchedItem,
        milestones: Vec<MilestoneEvent>,
    ) -> WatchedItemSummary {
        let target_branches = self
            .config
            .rule_for_repo(&item.repo)
            .target_branches_for_item(item.tracks_branches);
        WatchedItemSummary {
            item,
            target_branches,
            milestones,
        }
    }

    fn last_checked_branch_sha(&self, repo: &str, number: u64, branch: &str) -> Option<String> {
        let key = (repo.to_ascii_lowercase(), number, branch.to_string());
        let guard = self
            .last_checked
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.get(&key).cloned()
    }

    fn set_last_checked_branch_sha(&self, repo: &str, number: u64, branch: &str, sha: String) {
        let key = (repo.to_ascii_lowercase(), number, branch.to_string());
        let mut guard = self
            .last_checked
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.insert(key, sha);
    }

    fn clear_last_checked(&self, repo: &str, number: u64) {
        let repo_lower = repo.to_ascii_lowercase();
        let mut guard = self
            .last_checked
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.retain(|(r, n, _), _| !(r == &repo_lower && *n == number));
    }
}

#[async_trait]
impl ItemService for Poller {
    async fn register_item(&self, input: &str) -> Result<RegisterOutcome, ServiceError> {
        let parsed = parse_item_input_with_repo(input, &self.config.default_repo)
            .map_err(|err| ServiceError::InvalidInput(err.to_string()))?;
        let repo = self.config.canonical_repo(&parsed.repo);
        let rule = self.config.rule_for_repo(&repo);

        if let Some((existing_item, milestones)) = self
            .db
            .get_item_records(&repo, parsed.number)
            .map_err(map_db_error)?
        {
            return Ok(RegisterOutcome {
                summary: self.build_summary(existing_item, milestones),
                created: false,
            });
        }

        let (issue, issue_etag) = match self
            .github
            .fetch_issue(&repo, parsed.number, None)
            .await
            .map_err(|err| map_github_error_for_item(&repo, parsed.number, err))?
        {
            ConditionalResponse::Modified { data, etag } => (data, etag),
            ConditionalResponse::NotModified => {
                return Err(ServiceError::Upstream(format!(
                    "unexpected HTTP 304 Not Modified without ETag for {repo}#{}",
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
                repo: repo.clone(),
                number: parsed.number,
                kind: ItemKind::Issue,
                title: issue.title,
                html_url: issue.html_url,
                state: issue.state,
                base_ref: None,
                merge_commit_sha: None,
                tracks_branches: false,
                tracking_status,
                etag: issue_etag,
                added_at: now,
                updated_at: now,
            };

            self.db.upsert_item(&item).map_err(map_db_error)?;
            if is_closed {
                self.db
                    .record_milestone(
                        &repo,
                        parsed.number,
                        &Milestone::IssueClosed,
                        true,
                        true,
                        now,
                    )
                    .map_err(map_db_error)?;
            }
        } else {
            let (pull, pull_etag) = match self
                .github
                .fetch_pull(&repo, parsed.number, None)
                .await
                .map_err(|err| {
                map_github_error_for_item(&repo, parsed.number, err)
            })? {
                ConditionalResponse::Modified { data, etag } => (data, etag),
                ConditionalResponse::NotModified => {
                    return Err(ServiceError::Upstream(format!(
                        "unexpected HTTP 304 Not Modified without ETag for pull request {repo}#{}",
                        parsed.number
                    )));
                }
            };

            let tracks_branches = rule.base_branch_tracks_downstream(&pull.base_ref);

            if pull.merged {
                if !tracks_branches || rule.branches.is_empty() || pull.merge_commit_sha.is_none() {
                    let item = WatchedItem {
                        repo: repo.clone(),
                        number: parsed.number,
                        kind: ItemKind::Pr,
                        title: pull.title,
                        html_url: pull.html_url,
                        state: ItemState::Closed,
                        base_ref: Some(pull.base_ref),
                        merge_commit_sha: pull.merge_commit_sha,
                        tracks_branches,
                        tracking_status: TrackingStatus::Completed,
                        etag: pull_etag,
                        added_at: now,
                        updated_at: now,
                    };
                    self.db.upsert_item(&item).map_err(map_db_error)?;
                    self.db
                        .record_milestone(
                            &repo,
                            parsed.number,
                            &Milestone::PrMerged,
                            true,
                            true,
                            now,
                        )
                        .map_err(map_db_error)?;
                } else {
                    let sha = pull.merge_commit_sha.as_deref().unwrap_or_default();
                    let mut reached_branches = Vec::new();
                    for branch in &rule.branches {
                        if self
                            .github
                            .is_commit_in_branch(&repo, branch, sha)
                            .await
                            .map_err(map_github_error)?
                        {
                            reached_branches.push(branch.clone());
                        }
                    }

                    let all_landed = reached_branches.len() == rule.branches.len();
                    let tracking_status = if all_landed {
                        TrackingStatus::Completed
                    } else {
                        TrackingStatus::Active
                    };

                    let item = WatchedItem {
                        repo: repo.clone(),
                        number: parsed.number,
                        kind: ItemKind::Pr,
                        title: pull.title,
                        html_url: pull.html_url,
                        state: ItemState::Closed,
                        base_ref: Some(pull.base_ref),
                        merge_commit_sha: pull.merge_commit_sha,
                        tracks_branches: true,
                        tracking_status,
                        etag: pull_etag,
                        added_at: now,
                        updated_at: now,
                    };

                    self.db.upsert_item(&item).map_err(map_db_error)?;
                    self.db
                        .record_milestone(
                            &repo,
                            parsed.number,
                            &Milestone::PrMerged,
                            true,
                            true,
                            now,
                        )
                        .map_err(map_db_error)?;
                    for branch in &reached_branches {
                        self.db
                            .record_milestone(
                                &repo,
                                parsed.number,
                                &Milestone::branch(branch),
                                true,
                                true,
                                now,
                            )
                            .map_err(map_db_error)?;
                    }
                }
            } else if pull.state == ItemState::Closed {
                let item = WatchedItem {
                    repo: repo.clone(),
                    number: parsed.number,
                    kind: ItemKind::Pr,
                    title: pull.title,
                    html_url: pull.html_url,
                    state: ItemState::Closed,
                    base_ref: Some(pull.base_ref),
                    merge_commit_sha: None,
                    tracks_branches,
                    tracking_status: TrackingStatus::Completed,
                    etag: pull_etag,
                    added_at: now,
                    updated_at: now,
                };
                self.db.upsert_item(&item).map_err(map_db_error)?;
                self.db
                    .record_milestone(&repo, parsed.number, &Milestone::PrClosed, true, true, now)
                    .map_err(map_db_error)?;
            } else {
                let item = WatchedItem {
                    repo: repo.clone(),
                    number: parsed.number,
                    kind: ItemKind::Pr,
                    title: pull.title,
                    html_url: pull.html_url,
                    state: ItemState::Open,
                    base_ref: Some(pull.base_ref),
                    merge_commit_sha: None,
                    tracks_branches,
                    tracking_status: TrackingStatus::Active,
                    etag: pull_etag,
                    added_at: now,
                    updated_at: now,
                };
                self.db.upsert_item(&item).map_err(map_db_error)?;
            }
        }

        if self.config.notify_on_add {
            let recorded = self
                .db
                .record_milestone(
                    &repo,
                    parsed.number,
                    &Milestone::ItemAdded,
                    false,
                    true,
                    now,
                )
                .map_err(map_db_error)?;
            if recorded.is_some()
                && let Err(err) = self.flush_outbox().await
            {
                tracing::warn!(
                    repo = %repo,
                    item_number = parsed.number,
                    error = %err,
                    "failed to flush outbox after recording item_added notification"
                );
            }
        }

        let (stored_item, milestones) = self
            .db
            .get_item_records(&repo, parsed.number)
            .map_err(map_db_error)?
            .ok_or_else(|| {
                ServiceError::Internal(format!(
                    "watched item {repo}#{} missing immediately after upsert",
                    parsed.number
                ))
            })?;

        Ok(RegisterOutcome {
            summary: self.build_summary(stored_item, milestones),
            created: true,
        })
    }

    async fn list_items(
        &self,
        filter: ItemStatusFilter,
        repo: Option<&str>,
    ) -> Result<Vec<WatchedItemSummary>, ServiceError> {
        let canonical = repo.map(|r| self.config.canonical_repo(r));
        let records = self
            .db
            .list_item_records(filter, canonical.as_deref())
            .map_err(map_db_error)?;
        Ok(records
            .into_iter()
            .map(|(item, milestones)| self.build_summary(item, milestones))
            .collect())
    }

    async fn remove_item(&self, repo: Option<&str>, number: u64) -> Result<bool, ServiceError> {
        let target_repo = repo
            .map(|r| self.config.canonical_repo(r))
            .unwrap_or_else(|| self.config.default_repo.clone());
        let removed = self
            .db
            .remove_item(&target_repo, number)
            .map_err(map_db_error)?;
        self.clear_last_checked(&target_repo, number);
        Ok(removed)
    }

    async fn list_events(&self, limit: usize) -> Result<Vec<EventLogEntry>, ServiceError> {
        self.db.list_events(limit).map_err(map_db_error)
    }

    async fn trigger_poll(&self) -> Result<PollCycleReport, ServiceError> {
        self.poll_cycle().await
    }

    fn public_config(&self) -> PublicConfigResponse {
        self.config.to_public_config()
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

fn map_github_error_for_item(repo: &str, number: u64, err: GitHubError) -> ServiceError {
    match err {
        GitHubError::NotFound(_) => {
            ServiceError::NotFound(format!("{repo} item #{number} was not found"))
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
    use crate::config::{CliServeOverrides, EventFilter, RepoRule};
    use crate::domain::{DEFAULT_REPO, DeliveryStatus};
    use crate::github::{GitHubIssueData, GitHubPullData};
    use std::collections::VecDeque;
    use tempfile::NamedTempFile;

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
        issues: HashMap<(String, u64), Result<MockIssueEntry, GitHubError>>,
        pulls: HashMap<(String, u64), Result<MockPullEntry, GitHubError>>,
        branches: HashMap<(String, String), MockBranchEntry>,
        fetch_issue_calls: usize,
        fetch_pull_calls: usize,
        fetch_branch_head_calls: HashMap<(String, String), usize>,
        compare_calls: HashMap<(String, String, String), usize>,
    }

    #[derive(Debug, Default)]
    struct MockGitHub {
        state: Mutex<MockGitHubState>,
    }

    impl MockGitHub {
        fn new() -> Self {
            Self::default()
        }

        fn set_open_issue(&self, repo: &str, number: u64, title: &str, etag: Option<&str>) {
            let mut guard = self.state.lock().unwrap();
            guard.issues.insert(
                (repo.to_ascii_lowercase(), number),
                Ok(MockIssueEntry {
                    data: GitHubIssueData {
                        number,
                        title: title.to_string(),
                        html_url: format!("https://github.com/{repo}/issues/{number}"),
                        state: ItemState::Open,
                        is_pull_request: false,
                    },
                    etag: etag.map(ToOwned::to_owned),
                }),
            );
        }

        fn set_closed_issue(&self, repo: &str, number: u64, title: &str, etag: Option<&str>) {
            let mut guard = self.state.lock().unwrap();
            guard.issues.insert(
                (repo.to_ascii_lowercase(), number),
                Ok(MockIssueEntry {
                    data: GitHubIssueData {
                        number,
                        title: title.to_string(),
                        html_url: format!("https://github.com/{repo}/issues/{number}"),
                        state: ItemState::Closed,
                        is_pull_request: false,
                    },
                    etag: etag.map(ToOwned::to_owned),
                }),
            );
        }

        fn set_issue_error(&self, repo: &str, number: u64, err: GitHubError) {
            self.state
                .lock()
                .unwrap()
                .issues
                .insert((repo.to_ascii_lowercase(), number), Err(err));
        }

        #[allow(clippy::too_many_arguments)]
        fn set_pull(
            &self,
            repo: &str,
            number: u64,
            title: &str,
            state: ItemState,
            merged: bool,
            base_ref: &str,
            merge_commit_sha: Option<&str>,
            etag: Option<&str>,
        ) {
            let mut guard = self.state.lock().unwrap();
            let key = (repo.to_ascii_lowercase(), number);
            let html_url = format!("https://github.com/{repo}/pull/{number}");
            guard.issues.insert(
                key.clone(),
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
                key,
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

        fn set_branch(
            &self,
            repo: &str,
            branch: &str,
            head_sha: &str,
            etag: Option<&str>,
            commits: &[&str],
        ) {
            let mut guard = self.state.lock().unwrap();
            guard.branches.insert(
                (repo.to_ascii_lowercase(), branch.to_string()),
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

        fn branch_head_calls(&self, repo: &str, branch: &str) -> usize {
            self.state
                .lock()
                .unwrap()
                .fetch_branch_head_calls
                .get(&(repo.to_ascii_lowercase(), branch.to_string()))
                .copied()
                .unwrap_or(0)
        }

        fn total_branch_head_calls(&self) -> usize {
            self.state
                .lock()
                .unwrap()
                .fetch_branch_head_calls
                .values()
                .sum()
        }

        fn compare_count(&self, repo: &str, branch: &str, commit_sha: &str) -> usize {
            self.state
                .lock()
                .unwrap()
                .compare_calls
                .get(&(
                    repo.to_ascii_lowercase(),
                    branch.to_string(),
                    commit_sha.to_string(),
                ))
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
            repo: &str,
            number: u64,
            etag: Option<&str>,
        ) -> Result<ConditionalResponse<GitHubIssueData>, GitHubError> {
            let mut guard = self.state.lock().unwrap();
            guard.fetch_issue_calls += 1;
            let entry = guard
                .issues
                .get(&(repo.to_ascii_lowercase(), number))
                .cloned()
                .unwrap_or_else(|| Err(GitHubError::NotFound(format!("{repo}#{number}"))))?;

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
            repo: &str,
            number: u64,
            etag: Option<&str>,
        ) -> Result<ConditionalResponse<GitHubPullData>, GitHubError> {
            let mut guard = self.state.lock().unwrap();
            guard.fetch_pull_calls += 1;
            let entry = guard
                .pulls
                .get(&(repo.to_ascii_lowercase(), number))
                .cloned()
                .unwrap_or_else(|| Err(GitHubError::NotFound(format!("{repo}#{number}"))))?;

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
            repo: &str,
            branch: &str,
            etag: Option<&str>,
        ) -> Result<ConditionalResponse<String>, GitHubError> {
            let mut guard = self.state.lock().unwrap();
            let key = (repo.to_ascii_lowercase(), branch.to_string());
            *guard
                .fetch_branch_head_calls
                .entry(key.clone())
                .or_insert(0) += 1;

            let entry = guard
                .branches
                .get(&key)
                .cloned()
                .ok_or_else(|| GitHubError::NotFound(format!("{repo} branch {branch}")))?;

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
            repo: &str,
            branch: &str,
            commit_sha: &str,
        ) -> Result<bool, GitHubError> {
            let mut guard = self.state.lock().unwrap();
            let repo_lower = repo.to_ascii_lowercase();
            *guard
                .compare_calls
                .entry((
                    repo_lower.clone(),
                    branch.to_string(),
                    commit_sha.to_string(),
                ))
                .or_insert(0) += 1;

            let entry = guard
                .branches
                .get(&(repo_lower, branch.to_string()))
                .ok_or_else(|| GitHubError::NotFound(format!("{repo} branch {branch}")))?;
            Ok(entry.contained_commits.contains(commit_sha))
        }
    }

    #[derive(Debug, Default)]
    struct MockNotifierState {
        delivered: Vec<(String, u64, Milestone, i64)>,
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

        fn delivered_milestones(&self) -> Vec<(String, u64, Milestone)> {
            self.state
                .lock()
                .unwrap()
                .delivered
                .iter()
                .map(|(repo, num, ms, _)| (repo.clone(), *num, ms.clone()))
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
                guard.delivered.push((
                    item.repo.clone(),
                    item.number,
                    event.milestone.clone(),
                    event.id,
                ));
            }
            outcome
        }
    }

    fn setup_default_poller() -> (Arc<Poller>, Arc<MockGitHub>, Arc<MockNotifier>) {
        let db = Database::open_in_memory().expect("in-memory sqlite db");
        let github = Arc::new(MockGitHub::new());
        let notifier = Arc::new(MockNotifier::new());
        let poller = Arc::new(Poller::with_default_config(
            db,
            github.clone(),
            notifier.clone(),
        ));
        (poller, github, notifier)
    }

    fn setup_poller_with_config(
        config: AppConfig,
    ) -> (Arc<Poller>, Arc<MockGitHub>, Arc<MockNotifier>) {
        let db = Database::open_in_memory().expect("in-memory sqlite db");
        let github = Arc::new(MockGitHub::new());
        let notifier = Arc::new(MockNotifier::new());
        let poller = Arc::new(Poller::new(
            db,
            github.clone(),
            notifier.clone(),
            Arc::new(config),
        ));
        (poller, github, notifier)
    }

    #[tokio::test]
    async fn multi_repo_coexistence_tracks_per_repo_branches_and_adhoc_repos() {
        let toml_file = NamedTempFile::new().unwrap();
        std::fs::write(
            toml_file.path(),
            r#"
discord_webhook_url_file = "/dev/null"
default_repo = "NixOS/nixpkgs"

[repos."acme/webapp"]
branches = ["staging", "production"]
base_branches = ["main"]
"#,
        )
        .unwrap();

        let cfg = AppConfig::resolve_with_env(
            CliServeOverrides {
                config_file: Some(toml_file.path().to_path_buf()),
                ..Default::default()
            },
            |_| None,
        )
        .unwrap();
        let (poller, github, notifier) = setup_poller_with_config(cfg);

        // Verify public_config reflects default_repo and configured repos.
        let pub_cfg = poller.public_config();
        assert_eq!(pub_cfg.default_repo, "NixOS/nixpkgs");
        assert!(pub_cfg.repos.contains_key("acme/webapp"));

        // Register #101 in NixOS/nixpkgs (bare number), #42 in acme/webapp (case-variant shorthand),
        // and #101 in unconfigured ad-hoc tokio-rs/axum (full URL, colliding number #101!).
        github.set_pull(
            "NixOS/nixpkgs",
            101,
            "ripgrep: 14.1.0 -> 14.1.1",
            ItemState::Open,
            false,
            "master",
            None,
            Some("\"nx-1\""),
        );
        github.set_pull(
            "acme/webapp",
            42,
            "feat: add OAuth login",
            ItemState::Open,
            false,
            "main",
            None,
            Some("\"aw-1\""),
        );
        github.set_pull(
            "tokio-rs/axum",
            101,
            "router: optimize matchit lookup",
            ItemState::Open,
            false,
            "main",
            None,
            Some("\"ax-1\""),
        );

        let nx = poller.register_item("#101").await.unwrap();
        assert!(nx.created);
        assert_eq!(nx.summary.item.repo, "NixOS/nixpkgs");
        assert!(nx.summary.item.tracks_branches);
        assert_eq!(
            nx.summary.target_branches,
            vec!["nixpkgs-unstable", "nixos-unstable"]
        );

        let aw = poller.register_item("Acme/WebApp#42").await.unwrap();
        assert!(aw.created);
        assert_eq!(aw.summary.item.repo, "acme/webapp");
        assert!(aw.summary.item.tracks_branches);
        assert_eq!(aw.summary.target_branches, vec!["staging", "production"]);

        let ax = poller
            .register_item("https://github.com/tokio-rs/axum/pull/101")
            .await
            .unwrap();
        assert!(ax.created);
        assert_eq!(ax.summary.item.repo, "tokio-rs/axum");
        assert!(!ax.summary.item.tracks_branches);
        assert!(ax.summary.target_branches.is_empty());

        // Cycle 1: all three PRs merge!
        // - tokio-rs/axum#101 completes immediately on pr_merged (0 branch queries).
        // - NixOS/nixpkgs#101 lands in nixpkgs-unstable, awaits nixos-unstable.
        // - acme/webapp#42 lands in staging, awaits production.
        github.set_pull(
            "NixOS/nixpkgs",
            101,
            "ripgrep: 14.1.0 -> 14.1.1",
            ItemState::Closed,
            true,
            "master",
            Some("nx-sha-101"),
            Some("\"nx-2\""),
        );
        github.set_branch(
            "NixOS/nixpkgs",
            "nixpkgs-unstable",
            "nx-pkgs-h1",
            Some("\"nx-b1\""),
            &["nx-sha-101"],
        );
        github.set_branch(
            "NixOS/nixpkgs",
            "nixos-unstable",
            "nx-os-h1",
            Some("\"nx-b2\""),
            &[],
        );

        github.set_pull(
            "acme/webapp",
            42,
            "feat: add OAuth login",
            ItemState::Closed,
            true,
            "main",
            Some("aw-sha-42"),
            Some("\"aw-2\""),
        );
        github.set_branch(
            "acme/webapp",
            "staging",
            "aw-stg-h1",
            Some("\"aw-b1\""),
            &["aw-sha-42"],
        );
        github.set_branch(
            "acme/webapp",
            "production",
            "aw-prod-h1",
            Some("\"aw-b2\""),
            &[],
        );

        github.set_pull(
            "tokio-rs/axum",
            101,
            "router: optimize matchit lookup",
            ItemState::Closed,
            true,
            "main",
            Some("ax-sha-101"),
            Some("\"ax-2\""),
        );

        let cycle1 = poller.poll_cycle().await.unwrap();
        assert_eq!(cycle1.items_checked, 3);
        // 3 pr_merged + branch:nixpkgs-unstable + branch:staging = 5 milestones
        assert_eq!(cycle1.milestones_recorded, 5);
        assert_eq!(cycle1.notifications_sent, 5);
        assert_eq!(github.branch_head_calls("tokio-rs/axum", "main"), 0);

        // Verify per-repo and status filtering via list_items.
        let active_all = poller
            .list_items(ItemStatusFilter::Active, None)
            .await
            .unwrap();
        assert_eq!(active_all.len(), 2);
        let completed_axum = poller
            .list_items(ItemStatusFilter::Completed, Some("tokio-rs/axum"))
            .await
            .unwrap();
        assert_eq!(completed_axum.len(), 1);
        assert_eq!(completed_axum[0].item.repo, "tokio-rs/axum");
        assert_eq!(completed_axum[0].item.number, 101);

        let acme_only = poller
            .list_items(ItemStatusFilter::All, Some("Acme/WebApp"))
            .await
            .unwrap();
        assert_eq!(acme_only.len(), 1);
        assert_eq!(acme_only[0].item.repo, "acme/webapp");
        assert_eq!(acme_only[0].target_branches, vec!["staging", "production"]);

        // Cycle 2: nixos-unstable and production advance with their respective merge commits.
        github.set_branch(
            "NixOS/nixpkgs",
            "nixos-unstable",
            "nx-os-h2",
            Some("\"nx-b2-v2\""),
            &["nx-sha-101"],
        );
        github.set_branch(
            "acme/webapp",
            "production",
            "aw-prod-h2",
            Some("\"aw-b2-v2\""),
            &["aw-sha-42"],
        );

        let cycle2 = poller.poll_cycle().await.unwrap();
        assert_eq!(cycle2.items_checked, 2);
        assert_eq!(cycle2.milestones_recorded, 2);
        assert_eq!(cycle2.notifications_sent, 2);

        let delivered = notifier.delivered_milestones();
        assert_eq!(delivered.len(), 10);
        assert!(delivered.contains(&("NixOS/nixpkgs".to_string(), 101, Milestone::ItemAdded)));
        assert!(delivered.contains(&("acme/webapp".to_string(), 42, Milestone::ItemAdded)));
        assert!(delivered.contains(&("tokio-rs/axum".to_string(), 101, Milestone::ItemAdded)));
        assert!(delivered.contains(&(
            "NixOS/nixpkgs".to_string(),
            101,
            Milestone::branch("nixos-unstable")
        )));
        assert!(delivered.contains(&(
            "acme/webapp".to_string(),
            42,
            Milestone::branch("production")
        )));
        assert!(delivered.contains(&("tokio-rs/axum".to_string(), 101, Milestone::PrMerged)));

        // All 3 items are now Completed.
        assert!(
            poller
                .list_items(ItemStatusFilter::Active, None)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            poller
                .list_items(ItemStatusFilter::Completed, None)
                .await
                .unwrap()
                .len(),
            3
        );

        // Removing acme/webapp#42 leaves NixOS/nixpkgs#101 and tokio-rs/axum#101 untouched.
        assert!(poller.remove_item(Some("Acme/WebApp"), 42).await.unwrap());
        assert!(!poller.remove_item(Some("acme/webapp"), 42).await.unwrap());
        assert_eq!(
            poller
                .list_items(ItemStatusFilter::All, None)
                .await
                .unwrap()
                .len(),
            2
        );
    }

    #[tokio::test]
    async fn event_filter_marks_disabled_milestones_skipped_without_webhooks_and_notifies_enabled()
    {
        let mut cfg = AppConfig::default_nixpkgs(PathBuf::from("/dev/null"));
        cfg.notify_on_add = false;
        let filter = EventFilter::parse_tokens(["branch:nixos-unstable"]).unwrap();
        cfg.global_events = filter.clone();
        cfg.default_rule = RepoRule {
            events: filter,
            ..RepoRule::nixpkgs_default()
        };

        let (poller, github, notifier) = setup_poller_with_config(cfg);

        // Register an open PR (#500), an open issue (#501), and an open PR that will close unmerged (#502).
        github.set_pull(
            DEFAULT_REPO,
            500,
            "linux_6_12: 6.12.1 -> 6.12.2",
            ItemState::Open,
            false,
            "master",
            None,
            Some("\"p500-1\""),
        );
        github.set_open_issue(
            DEFAULT_REPO,
            501,
            "issue with notifications disabled",
            Some("\"i501-1\""),
        );
        github.set_pull(
            DEFAULT_REPO,
            502,
            "draft pr closed without merge",
            ItemState::Open,
            false,
            "master",
            None,
            Some("\"p502-1\""),
        );

        poller.register_item("500").await.unwrap();
        poller.register_item("501").await.unwrap();
        poller.register_item("502").await.unwrap();

        // Cycle 1:
        // - PR #500 merges and lands in nixpkgs-unstable (both disabled by events = ["branch:nixos-unstable"]).
        // - Issue #501 closes (issue_closed disabled).
        // - PR #502 closes unmerged (pr_closed disabled).
        github.set_pull(
            DEFAULT_REPO,
            500,
            "linux_6_12: 6.12.1 -> 6.12.2",
            ItemState::Closed,
            true,
            "master",
            Some("sha-500"),
            Some("\"p500-2\""),
        );
        github.set_branch(
            DEFAULT_REPO,
            "nixpkgs-unstable",
            "h-pkgs-1",
            Some("\"e-pkgs-1\""),
            &["sha-500"],
        );
        github.set_branch(
            DEFAULT_REPO,
            "nixos-unstable",
            "h-nixos-1",
            Some("\"e-nixos-1\""),
            &[],
        );
        github.set_closed_issue(
            DEFAULT_REPO,
            501,
            "issue with notifications disabled",
            Some("\"i501-2\""),
        );
        github.set_pull(
            DEFAULT_REPO,
            502,
            "draft pr closed without merge",
            ItemState::Closed,
            false,
            "master",
            None,
            Some("\"p502-2\""),
        );

        let cycle1 = poller.poll_cycle().await.unwrap();
        assert_eq!(cycle1.items_checked, 3);
        // Recorded: pr_merged (#500), branch:nixpkgs-unstable (#500), issue_closed (#501), pr_closed (#502)
        assert_eq!(cycle1.milestones_recorded, 4);
        // ZERO webhooks dispatched!
        assert_eq!(cycle1.notifications_sent, 0);
        assert_eq!(cycle1.notifications_retried, 0);
        assert_eq!(notifier.total_attempts(), 0);
        assert_eq!(poller.flush_outbox().await.unwrap(), (0, 0));

        let (_, pr500_milestones) = poller
            .database()
            .get_item_records(DEFAULT_REPO, 500)
            .unwrap()
            .unwrap();
        assert_eq!(pr500_milestones.len(), 2);
        assert!(
            pr500_milestones
                .iter()
                .all(|m| !m.is_baseline && m.delivery_status == DeliveryStatus::SkippedDisabled)
        );

        // Cycle 2: nixos-unstable advances to contain sha-500 -> triggers the ONLY webhook!
        github.set_branch(
            DEFAULT_REPO,
            "nixos-unstable",
            "h-nixos-2",
            Some("\"e-nixos-2\""),
            &["sha-500"],
        );
        let cycle2 = poller.poll_cycle().await.unwrap();
        assert_eq!(cycle2.items_checked, 1);
        assert_eq!(cycle2.milestones_recorded, 1);
        assert_eq!(cycle2.notifications_sent, 1);
        assert_eq!(notifier.total_attempts(), 1);
        assert_eq!(
            notifier.delivered_milestones(),
            vec![(
                DEFAULT_REPO.to_string(),
                500,
                Milestone::branch("nixos-unstable")
            )]
        );

        let (final_item, final_milestones) = poller
            .database()
            .get_item_records(DEFAULT_REPO, 500)
            .unwrap()
            .unwrap();
        assert_eq!(final_item.tracking_status, TrackingStatus::Completed);
        assert_eq!(
            final_milestones
                .iter()
                .map(|m| (&m.milestone, m.delivery_status))
                .collect::<Vec<_>>(),
            vec![
                (&Milestone::PrMerged, DeliveryStatus::SkippedDisabled),
                (
                    &Milestone::branch("nixpkgs-unstable"),
                    DeliveryStatus::SkippedDisabled
                ),
                (
                    &Milestone::branch("nixos-unstable"),
                    DeliveryStatus::Delivered
                ),
            ]
        );
    }

    #[tokio::test]
    async fn per_repo_branch_head_caching_skips_redundant_compare_queries() {
        let mut cfg = AppConfig::default_nixpkgs(PathBuf::from("/dev/null"));
        cfg.repos.insert(
            "acme/webapp".to_string(),
            RepoRule {
                repo: "acme/webapp".to_string(),
                branches: vec!["production".to_string()],
                base_branches: vec!["main".to_string()],
                events: EventFilter::default_all(),
            },
        );
        let (poller, github, notifier) = setup_poller_with_config(cfg);

        let nx_sha_1 = "nx-merge-sha-1";
        let nx_sha_2 = "nx-merge-sha-2";
        let aw_sha_1 = "aw-merge-sha-1";

        github.set_pull(
            DEFAULT_REPO,
            361_001,
            "pkg1: init at 1.0",
            ItemState::Open,
            false,
            "master",
            None,
            Some("\"pr1-open\""),
        );
        github.set_pull(
            "acme/webapp",
            10,
            "deploy pipeline",
            ItemState::Open,
            false,
            "main",
            None,
            Some("\"aw10-open\""),
        );
        github.set_branch(
            DEFAULT_REPO,
            "nixpkgs-unstable",
            "nixpkgs-sha-v1",
            Some("\"nixpkgs-etag-v1\""),
            &[nx_sha_1],
        );
        github.set_branch(
            DEFAULT_REPO,
            "nixos-unstable",
            "nixos-sha-v1",
            Some("\"nixos-etag-v1\""),
            &[],
        );
        github.set_branch(
            "acme/webapp",
            "production",
            "aw-prod-v1",
            Some("\"aw-prod-etag-v1\""),
            &[],
        );

        poller.register_item("361001").await.unwrap();
        poller.register_item("acme/webapp#10").await.unwrap();

        // Cycle 1: both PRs merge.
        github.set_pull(
            DEFAULT_REPO,
            361_001,
            "pkg1: init at 1.0",
            ItemState::Closed,
            true,
            "master",
            Some(nx_sha_1),
            Some("\"pr1-merged\""),
        );
        github.set_pull(
            "acme/webapp",
            10,
            "deploy pipeline",
            ItemState::Closed,
            true,
            "main",
            Some(aw_sha_1),
            Some("\"aw10-merged\""),
        );

        let cycle1 = poller.poll_cycle().await.unwrap();
        assert_eq!(cycle1.items_checked, 2);
        assert_eq!(cycle1.milestones_recorded, 3);
        assert_eq!(cycle1.notifications_sent, 3);
        assert_eq!(
            github.compare_count(DEFAULT_REPO, "nixpkgs-unstable", nx_sha_1),
            1
        );
        assert_eq!(
            github.compare_count(DEFAULT_REPO, "nixos-unstable", nx_sha_1),
            1
        );
        assert_eq!(
            github.compare_count("acme/webapp", "production", aw_sha_1),
            1
        );

        // Cycles 2 & 3: all branches return 304 NotModified -> 0 additional compare calls!
        poller.poll_cycle().await.unwrap();
        poller.poll_cycle().await.unwrap();
        assert_eq!(
            github.compare_count(DEFAULT_REPO, "nixos-unstable", nx_sha_1),
            1
        );
        assert_eq!(
            github.compare_count("acme/webapp", "production", aw_sha_1),
            1
        );

        // Register a second already-merged Nixpkgs PR AFTER branch_heads was cached.
        github.set_pull(
            DEFAULT_REPO,
            361_002,
            "pkg2: init at 2.0",
            ItemState::Closed,
            true,
            "master",
            Some(nx_sha_2),
            Some("\"pr2-merged\""),
        );
        poller.register_item("361002").await.unwrap();
        assert_eq!(
            github.compare_count(DEFAULT_REPO, "nixos-unstable", nx_sha_2),
            1
        );

        // Cycle 4 (still at nixos-sha-v1): PR #1 skips, PR #2 checks once and caches head SHA.
        poller.poll_cycle().await.unwrap();
        assert_eq!(
            github.compare_count(DEFAULT_REPO, "nixos-unstable", nx_sha_1),
            1
        );
        assert_eq!(
            github.compare_count(DEFAULT_REPO, "nixos-unstable", nx_sha_2),
            2
        );

        // Cycle 5 & HTTP 200 revalidation with identical head_sha: BOTH PRs skip compare calls!
        github.set_branch(
            DEFAULT_REPO,
            "nixos-unstable",
            "nixos-sha-v1",
            Some("\"nixos-etag-v1-revalidated\""),
            &[],
        );
        poller.poll_cycle().await.unwrap();
        assert_eq!(
            github.compare_count(DEFAULT_REPO, "nixos-unstable", nx_sha_1),
            1
        );
        assert_eq!(
            github.compare_count(DEFAULT_REPO, "nixos-unstable", nx_sha_2),
            2
        );

        // Cycle 6: ONLY acme/webapp production advances -> Nixpkgs compare counts stay unchanged!
        github.set_branch(
            "acme/webapp",
            "production",
            "aw-prod-v2",
            Some("\"aw-prod-etag-v2\""),
            &[aw_sha_1],
        );
        let cycle6 = poller.poll_cycle().await.unwrap();
        assert_eq!(cycle6.milestones_recorded, 1);
        assert_eq!(
            github.compare_count("acme/webapp", "production", aw_sha_1),
            2
        );
        assert_eq!(
            github.compare_count(DEFAULT_REPO, "nixos-unstable", nx_sha_1),
            1
        );
        assert_eq!(
            github.compare_count(DEFAULT_REPO, "nixos-unstable", nx_sha_2),
            2
        );

        // Cycle 7: Nixpkgs branches advance to include both nx_sha_1 and nx_sha_2 -> all complete!
        github.set_branch(
            DEFAULT_REPO,
            "nixpkgs-unstable",
            "nixpkgs-sha-v2",
            Some("\"nixpkgs-etag-v2\""),
            &[nx_sha_1, nx_sha_2],
        );
        github.set_branch(
            DEFAULT_REPO,
            "nixos-unstable",
            "nixos-sha-v2",
            Some("\"nixos-etag-v2\""),
            &[nx_sha_1, nx_sha_2],
        );
        let cycle7 = poller.poll_cycle().await.unwrap();
        assert_eq!(cycle7.milestones_recorded, 3);
        assert_eq!(cycle7.notifications_sent, 3);
        assert_eq!(notifier.delivered_milestones().len(), 10);
    }

    #[tokio::test]
    async fn baseline_registration_release_branch_completion_and_unmerged_closure() {
        let (poller, github, notifier) = setup_default_poller();
        let merge_sha = "abc123mergedsha";

        // 1. Already-merged PR in nixpkgs-unstable but NOT nixos-unstable -> Active with baseline events.
        github.set_pull(
            DEFAULT_REPO,
            351_234,
            "hello: 2.12.1 -> 2.12.2",
            ItemState::Closed,
            true,
            "master",
            Some(merge_sha),
            Some("\"pr-etag-1\""),
        );
        github.set_branch(
            DEFAULT_REPO,
            "nixpkgs-unstable",
            "nixpkgs-head-1",
            Some("\"nixpkgs-etag-1\""),
            &[merge_sha],
        );
        github.set_branch(
            DEFAULT_REPO,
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
        assert!(outcome.summary.item.tracks_branches);
        assert_eq!(outcome.summary.item.tracking_status, TrackingStatus::Active);
        assert_eq!(outcome.summary.milestones.len(), 3);
        let baseline_milestones: Vec<&MilestoneEvent> = outcome
            .summary
            .milestones
            .iter()
            .filter(|m| m.milestone != Milestone::ItemAdded)
            .collect();
        assert_eq!(baseline_milestones.len(), 2);
        assert!(
            baseline_milestones
                .iter()
                .all(|m| m.is_baseline && m.delivery_status == DeliveryStatus::SkippedBaseline)
        );
        let added_event = outcome
            .summary
            .milestones
            .iter()
            .find(|m| m.milestone == Milestone::ItemAdded)
            .expect("expected item_added event on registration");
        assert!(!added_event.is_baseline);
        assert_eq!(added_event.delivery_status, DeliveryStatus::Delivered);
        assert_eq!(poller.flush_outbox().await.unwrap(), (0, 0));

        // Re-registering via bare number is idempotent and makes no extra GitHub or webhook calls.
        let calls_before = github.fetch_issue_calls();
        let attempts_before = notifier.total_attempts();
        let dup = poller.register_item("351234").await.unwrap();
        assert!(!dup.created);
        assert_eq!(dup.summary, outcome.summary);
        assert_eq!(github.fetch_issue_calls(), calls_before);
        assert_eq!(notifier.total_attempts(), attempts_before);

        // Advance nixos-unstable -> delivers only branch:nixos-unstable and completes.
        github.set_branch(
            DEFAULT_REPO,
            "nixos-unstable",
            "nixos-head-2",
            Some("\"nixos-etag-2\""),
            &[merge_sha],
        );
        let landed = poller.poll_cycle().await.unwrap();
        assert_eq!(landed.milestones_recorded, 1);
        assert_eq!(landed.notifications_sent, 1);
        assert_eq!(
            notifier.delivered_milestones(),
            vec![
                (DEFAULT_REPO.to_string(), 351_234, Milestone::ItemAdded),
                (
                    DEFAULT_REPO.to_string(),
                    351_234,
                    Milestone::branch("nixos-unstable")
                ),
            ]
        );

        // 2. Open PR targeting release-26.05 -> tracks_branches = false, completes immediately on merge.
        let branch_calls_before = github.total_branch_head_calls();
        let compare_calls_before = github.total_compare_calls();

        github.set_pull(
            DEFAULT_REPO,
            360_100,
            "openssl: backport security fix",
            ItemState::Open,
            false,
            "release-26.05",
            None,
            Some("\"rel-1\""),
        );
        let rel_reg = poller.register_item("360100").await.unwrap();
        assert!(!rel_reg.summary.item.tracks_branches);
        assert!(rel_reg.summary.target_branches.is_empty());

        github.set_pull(
            DEFAULT_REPO,
            360_100,
            "openssl: backport security fix",
            ItemState::Closed,
            true,
            "release-26.05",
            Some("rel2605mergesha"),
            Some("\"rel-2\""),
        );
        let rel_report = poller.poll_cycle().await.unwrap();
        assert_eq!(rel_report.milestones_recorded, 1);
        assert_eq!(rel_report.notifications_sent, 1);
        assert_eq!(github.total_branch_head_calls(), branch_calls_before);
        assert_eq!(github.total_compare_calls(), compare_calls_before);
        assert_eq!(
            poller
                .database()
                .get_item(DEFAULT_REPO, 360_100)
                .unwrap()
                .unwrap()
                .tracking_status,
            TrackingStatus::Completed
        );

        // 3. Open PR targeting staging closes unmerged -> sends PrClosed, clears merge_commit_sha, completes.
        github.set_pull(
            DEFAULT_REPO,
            360_200,
            "wip: experimental refactor",
            ItemState::Open,
            false,
            "staging",
            None,
            Some("\"wip-1\""),
        );
        poller.register_item("#360200").await.unwrap();

        github.set_pull(
            DEFAULT_REPO,
            360_200,
            "wip: experimental refactor",
            ItemState::Closed,
            false,
            "staging",
            Some("stray-unmerged-sha"),
            Some("\"wip-2\""),
        );
        let closed_report = poller.poll_cycle().await.unwrap();
        assert_eq!(closed_report.milestones_recorded, 1);
        assert_eq!(closed_report.notifications_sent, 1);
        let closed_item = poller
            .database()
            .get_item(DEFAULT_REPO, 360_200)
            .unwrap()
            .unwrap();
        assert_eq!(closed_item.merge_commit_sha, None);
        assert_eq!(closed_item.tracking_status, TrackingStatus::Completed);
        assert_eq!(github.total_branch_head_calls(), branch_calls_before);
        assert_eq!(github.total_compare_calls(), compare_calls_before);

        // Subsequent poll cycle skips all completed PRs without fetching pull endpoints.
        let pull_calls_before = github.fetch_pull_calls();
        let idle_report = poller.poll_cycle().await.unwrap();
        assert_eq!(idle_report.items_checked, 0);
        assert_eq!(github.fetch_pull_calls(), pull_calls_before);
    }

    #[tokio::test]
    async fn active_merged_pr_completes_immediately_when_repo_rule_has_empty_branches() {
        let (poller, github, _notifier) = setup_default_poller();
        github.set_pull(
            DEFAULT_REPO,
            401_000,
            "pkg: awaiting branch propagation before config change",
            ItemState::Closed,
            true,
            "master",
            Some("sha-401000"),
            Some("\"p401\""),
        );
        github.set_branch(DEFAULT_REPO, "nixpkgs-unstable", "h1", Some("\"e1\""), &[]);
        github.set_branch(DEFAULT_REPO, "nixos-unstable", "h2", Some("\"e2\""), &[]);

        let reg = poller.register_item("401000").await.unwrap();
        assert_eq!(reg.summary.item.tracking_status, TrackingStatus::Active);

        // Re-open Poller on the same DB after user disables branch tracking (`branches = []`).
        let mut no_branch_cfg = AppConfig::default_nixpkgs(PathBuf::from("/dev/null"));
        no_branch_cfg.default_rule.branches.clear();
        let reconfigured_poller = Poller::new(
            poller.database().clone(),
            github.clone(),
            Arc::new(MockNotifier::new()),
            Arc::new(no_branch_cfg),
        );

        let branch_calls_before = github.total_branch_head_calls();
        let report = reconfigured_poller.poll_cycle().await.unwrap();
        assert_eq!(report.items_checked, 1);
        assert_eq!(report.milestones_recorded, 0);
        assert_eq!(github.total_branch_head_calls(), branch_calls_before);
        assert_eq!(
            reconfigured_poller
                .database()
                .get_item(DEFAULT_REPO, 401_000)
                .unwrap()
                .unwrap()
                .tracking_status,
            TrackingStatus::Completed
        );
    }

    #[tokio::test]
    async fn webhook_429_retry_and_permanent_backoff_in_outbox() {
        let mut cfg = AppConfig::default_nixpkgs(PathBuf::from("/dev/null"));
        cfg.notify_on_add = false;
        let (poller, github, notifier) = setup_poller_with_config(cfg);
        github.set_open_issue(
            DEFAULT_REPO,
            370_001,
            "fix flaky hydra test",
            Some("\"e1\""),
        );
        poller.register_item("370001").await.unwrap();

        notifier.push_response(Err(NotifyError::Retryable {
            message: "Discord webhook rate limited (HTTP 429)".to_string(),
            retry_after: Some(Duration::from_secs(1)),
        }));

        github.set_closed_issue(
            DEFAULT_REPO,
            370_001,
            "fix flaky hydra test",
            Some("\"e2\""),
        );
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

        let (_, milestones) = poller
            .database()
            .get_item_records(DEFAULT_REPO, 370_001)
            .unwrap()
            .unwrap();
        assert_eq!(milestones[0].delivery_status, DeliveryStatus::Pending);
        assert_eq!(milestones[0].delivery_attempts, 1);
        assert!(milestones[0].next_attempt_at.is_some());
        assert!(
            milestones[0]
                .last_error
                .as_deref()
                .unwrap_or_default()
                .contains("429")
        );

        // Immediate flush before Retry-After elapses must not retry early.
        assert_eq!(poller.flush_outbox().await.unwrap(), (0, 0));
        assert_eq!(notifier.total_attempts(), 1);

        tokio::time::sleep(Duration::from_millis(1100)).await;
        assert_eq!(poller.flush_outbox().await.unwrap(), (1, 0));
        assert_eq!(notifier.total_attempts(), 2);
        assert_eq!(
            notifier.delivered_milestones(),
            vec![(DEFAULT_REPO.to_string(), 370_001, Milestone::IssueClosed)]
        );

        // Permanent 4xx webhook failure schedules 1h backoff without dropping the event.
        github.set_open_issue(
            DEFAULT_REPO,
            370_002,
            "permanent webhook error",
            Some("\"p1\""),
        );
        poller.register_item("370002").await.unwrap();
        notifier.push_response(Err(NotifyError::Permanent(
            "Discord webhook rejected request (HTTP 400)".to_string(),
        )));
        github.set_closed_issue(
            DEFAULT_REPO,
            370_002,
            "permanent webhook error",
            Some("\"p2\""),
        );

        let perm_report = poller.poll_cycle().await.unwrap();
        assert_eq!(perm_report.milestones_recorded, 1);
        assert_eq!(perm_report.notifications_sent, 0);
        assert_eq!(perm_report.notifications_retried, 1);
        assert_eq!(poller.flush_outbox().await.unwrap(), (0, 0));
    }

    #[tokio::test]
    async fn error_mapping_baseline_terminals_serialized_trigger_poll_and_shutdown_loop() {
        let (poller, github, notifier) = setup_default_poller();

        // Invalid input -> ServiceError::InvalidInput
        assert!(matches!(
            poller
                .register_item("https://gitlab.com/NixOS/nixpkgs/merge_requests/10")
                .await,
            Err(ServiceError::InvalidInput(_))
        ));

        // Missing item -> ServiceError::NotFound
        assert!(matches!(
            poller.register_item("999999").await,
            Err(ServiceError::NotFound(_))
        ));

        // Upstream rate limit -> ServiceError::Upstream
        github.set_issue_error(
            DEFAULT_REPO,
            500_001,
            GitHubError::RateLimited("rate limit".to_string()),
        );
        assert!(matches!(
            poller.register_item("500001").await,
            Err(ServiceError::Upstream(_))
        ));

        // Already-closed issue, closed unmerged PR, and fully-propagated PR all register Completed at baseline.
        github.set_closed_issue(
            DEFAULT_REPO,
            380_001,
            "already closed issue",
            Some("\"ic-1\""),
        );
        let closed_issue = poller.register_item("380001").await.unwrap();
        assert_eq!(
            closed_issue.summary.item.tracking_status,
            TrackingStatus::Completed
        );
        assert_eq!(
            closed_issue.summary.milestones[0].delivery_status,
            DeliveryStatus::SkippedBaseline
        );

        github.set_pull(
            DEFAULT_REPO,
            380_002,
            "already abandoned pr",
            ItemState::Closed,
            false,
            "master",
            None,
            Some("\"pc-1\""),
        );
        let closed_pr = poller.register_item("380002").await.unwrap();
        assert_eq!(
            closed_pr.summary.item.tracking_status,
            TrackingStatus::Completed
        );
        assert_eq!(
            closed_pr.summary.milestones[0].milestone,
            Milestone::PrClosed
        );

        github.set_branch(
            DEFAULT_REPO,
            "nixpkgs-unstable",
            "h-nixpkgs",
            Some("\"b1\""),
            &["done-sha"],
        );
        github.set_branch(
            DEFAULT_REPO,
            "nixos-unstable",
            "h-nixos",
            Some("\"b2\""),
            &["done-sha"],
        );
        github.set_pull(
            DEFAULT_REPO,
            380_004,
            "already propagated pr",
            ItemState::Closed,
            true,
            "staging-next",
            Some("done-sha"),
            Some("\"pm-1\""),
        );
        let terminal_pr = poller.register_item("380004").await.unwrap();
        assert_eq!(
            terminal_pr.summary.item.tracking_status,
            TrackingStatus::Completed
        );
        assert_eq!(terminal_pr.summary.milestones.len(), 4);

        // Serialized concurrent trigger_poll via poll_lock + run_until_shutdown background loop.
        github.set_open_issue(DEFAULT_REPO, 390_001, "live issue", Some("\"lv-1\""));
        let service: Arc<dyn ItemService> = poller.clone();
        service.register_item("390001").await.unwrap();
        github.set_closed_issue(DEFAULT_REPO, 390_001, "live issue", Some("\"lv-2\""));

        let (r1, r2) = tokio::join!(service.trigger_poll(), service.trigger_poll());
        let r1 = r1.unwrap();
        let r2 = r2.unwrap();
        assert_eq!(r1.items_checked + r2.items_checked, 1);
        assert_eq!(r1.milestones_recorded + r2.milestones_recorded, 1);
        assert_eq!(r1.notifications_sent + r2.notifications_sent, 1);

        // Background run_until_shutdown loop delivers newly closed issue and exits cleanly on shutdown.
        github.set_open_issue(DEFAULT_REPO, 390_002, "loop issue", Some("\"lp-1\""));
        poller.register_item("390002").await.unwrap();
        github.set_closed_issue(DEFAULT_REPO, 390_002, "loop issue", Some("\"lp-2\""));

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

        // 5 registered items (item_added) + 2 live issue closures = 7 delivered notifications.
        assert_eq!(notifier.delivered_milestones().len(), 7);
        // 5 baseline + 5 item_added + 2 live issue closures = 12 total events.
        assert_eq!(poller.list_events(20).await.unwrap().len(), 12);
        assert!(poller.remove_item(None, 390_002).await.unwrap());
        // Removing 390_002 cascades its item_added and issue_closed rows.
        assert_eq!(poller.list_events(20).await.unwrap().len(), 10);
    }

    #[tokio::test]
    async fn notify_on_add_sends_by_default_retries_via_outbox_and_can_be_disabled() {
        // 1. Default enabled (`notify_on_add = true`) sends even when milestone `events = ["none"]`,
        //    and retries via outbox when Discord rate-limits the initial delivery.
        let mut enabled_cfg = AppConfig::default_nixpkgs(PathBuf::from("/dev/null"));
        enabled_cfg.global_events = EventFilter::parse_tokens(["none"]).unwrap();
        enabled_cfg.default_rule.events = EventFilter::parse_tokens(["none"]).unwrap();
        let (poller, github, notifier) = setup_poller_with_config(enabled_cfg);

        github.set_open_issue(
            DEFAULT_REPO,
            410_001,
            "issue add notification",
            Some("\"a1\""),
        );
        notifier.push_response(Err(NotifyError::Retryable {
            message: "Discord webhook rate limited (HTTP 429)".to_string(),
            retry_after: Some(Duration::from_secs(1)),
        }));

        let reg = poller.register_item("410001").await.unwrap();
        assert!(reg.created);
        assert_eq!(reg.summary.milestones.len(), 1);
        assert_eq!(reg.summary.milestones[0].milestone, Milestone::ItemAdded);
        assert_eq!(
            reg.summary.milestones[0].delivery_status,
            DeliveryStatus::Pending
        );
        assert_eq!(reg.summary.milestones[0].delivery_attempts, 1);
        assert_eq!(notifier.total_attempts(), 1);
        assert!(notifier.delivered_milestones().is_empty());

        tokio::time::sleep(Duration::from_millis(1100)).await;
        assert_eq!(poller.flush_outbox().await.unwrap(), (1, 0));
        assert_eq!(
            notifier.delivered_milestones(),
            vec![(DEFAULT_REPO.to_string(), 410_001, Milestone::ItemAdded)]
        );

        // Re-registering does not emit another notification.
        let dup = poller.register_item("#410001").await.unwrap();
        assert!(!dup.created);
        assert_eq!(notifier.total_attempts(), 2);

        // 2. Disabled (`notify_on_add = false`) records no item_added event and sends zero webhooks.
        let mut disabled_cfg = AppConfig::default_nixpkgs(PathBuf::from("/dev/null"));
        disabled_cfg.notify_on_add = false;
        let (quiet_poller, quiet_github, quiet_notifier) = setup_poller_with_config(disabled_cfg);

        quiet_github.set_pull(
            DEFAULT_REPO,
            410_002,
            "silent add pr",
            ItemState::Open,
            false,
            "master",
            None,
            Some("\"s1\""),
        );
        let quiet_reg = quiet_poller.register_item("410002").await.unwrap();
        assert!(quiet_reg.created);
        assert!(quiet_reg.summary.milestones.is_empty());
        assert_eq!(quiet_notifier.total_attempts(), 0);
        assert!(quiet_poller.list_events(10).await.unwrap().is_empty());
    }
}
