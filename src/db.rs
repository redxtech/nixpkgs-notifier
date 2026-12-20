use crate::domain::{
    BranchHead, DeliveryStatus, EventLogEntry, ItemKind, ItemState, ItemStatusFilter, Milestone,
    MilestoneEvent, TrackingStatus, WatchedItem, WatchedItemSummary,
};
use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use std::collections::HashMap;
use std::fmt;
use std::path::Path;
use std::str::FromStr;
use std::sync::{Arc, Mutex, MutexGuard};

const SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS watched_items (
    number INTEGER PRIMARY KEY,
    kind TEXT NOT NULL CHECK (kind IN ('pr', 'issue')),
    title TEXT NOT NULL,
    html_url TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('open', 'closed')),
    base_ref TEXT,
    merge_commit_sha TEXT,
    tracks_unstable INTEGER NOT NULL DEFAULT 0 CHECK (tracks_unstable IN (0, 1)),
    tracking_status TEXT NOT NULL CHECK (tracking_status IN ('active', 'completed')),
    etag TEXT,
    added_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_watched_items_status_added
    ON watched_items(tracking_status, added_at DESC, number DESC);

CREATE TABLE IF NOT EXISTS milestone_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    item_number INTEGER NOT NULL,
    milestone TEXT NOT NULL CHECK (milestone IN (
        'issue_closed',
        'pr_closed',
        'pr_merged',
        'pr_nixpkgs_unstable',
        'pr_nixos_unstable'
    )),
    is_baseline INTEGER NOT NULL DEFAULT 0 CHECK (is_baseline IN (0, 1)),
    reached_at TEXT NOT NULL,
    delivery_status TEXT NOT NULL CHECK (delivery_status IN (
        'skipped_baseline',
        'pending',
        'delivered'
    )),
    delivery_attempts INTEGER NOT NULL DEFAULT 0,
    next_attempt_at TEXT,
    last_error TEXT,
    delivered_at TEXT,
    FOREIGN KEY(item_number) REFERENCES watched_items(number) ON DELETE CASCADE,
    UNIQUE(item_number, milestone)
);

CREATE INDEX IF NOT EXISTS idx_milestone_events_item_order
    ON milestone_events(item_number, reached_at ASC, id ASC);

CREATE INDEX IF NOT EXISTS idx_milestone_events_outbox
    ON milestone_events(delivery_status, next_attempt_at, id ASC);

CREATE INDEX IF NOT EXISTS idx_milestone_events_log_order
    ON milestone_events(reached_at DESC, id DESC);

CREATE TABLE IF NOT EXISTS branch_heads (
    branch TEXT PRIMARY KEY,
    head_sha TEXT NOT NULL,
    etag TEXT,
    checked_at TEXT NOT NULL
);
";

const ITEM_COLUMNS: &str = "
    number, kind, title, html_url, state, base_ref, merge_commit_sha,
    tracks_unstable, tracking_status, etag, added_at, updated_at
";

const MILESTONE_COLUMNS: &str = "
    id, item_number, milestone, is_baseline, reached_at,
    delivery_status, delivery_attempts, next_attempt_at, last_error, delivered_at
";

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("database parse error: {0}")]
    Parse(String),
    #[error("database mutex lock poisoned")]
    LockPoisoned,
}

#[derive(Clone)]
pub struct Database {
    conn: Arc<Mutex<Connection>>,
}

impl fmt::Debug for Database {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Database").finish_non_exhaustive()
    }
}

impl Database {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, DbError> {
        let path = path.as_ref();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            let _ = std::fs::create_dir_all(parent);
        }
        let conn = Connection::open(path)?;
        Self::init_connection(conn)
    }

    pub fn open_in_memory() -> Result<Self, DbError> {
        let conn = Connection::open_in_memory()?;
        Self::init_connection(conn)
    }

    fn init_connection(conn: Connection) -> Result<Self, DbError> {
        conn.execute_batch(
            "PRAGMA busy_timeout = 5000;
             PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;",
        )?;
        conn.execute_batch(SCHEMA_SQL)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>, DbError> {
        self.conn.lock().map_err(|_| DbError::LockPoisoned)
    }

    pub fn get_item(&self, number: u64) -> Result<Option<WatchedItem>, DbError> {
        let conn = self.lock()?;
        Self::fetch_item(&conn, number)
    }

    pub fn get_item_summary(&self, number: u64) -> Result<Option<WatchedItemSummary>, DbError> {
        let conn = self.lock()?;
        let Some(item) = Self::fetch_item(&conn, number)? else {
            return Ok(None);
        };
        let milestones = Self::fetch_item_milestones(&conn, number)?;
        Ok(Some(WatchedItemSummary { item, milestones }))
    }

    pub fn upsert_item(&self, item: &WatchedItem) -> Result<bool, DbError> {
        let number_sql = u64_to_sql(item.number)?;
        let mut conn = self.lock()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let existed: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM watched_items WHERE number = ?1)",
            params![number_sql],
            |row| row.get(0),
        )?;

        tx.execute(
            "INSERT INTO watched_items (
                 number, kind, title, html_url, state, base_ref, merge_commit_sha,
                 tracks_unstable, tracking_status, etag, added_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
             ON CONFLICT(number) DO UPDATE SET
                 kind = excluded.kind,
                 title = excluded.title,
                 html_url = excluded.html_url,
                 state = excluded.state,
                 base_ref = excluded.base_ref,
                 merge_commit_sha = excluded.merge_commit_sha,
                 tracks_unstable = excluded.tracks_unstable,
                 tracking_status = excluded.tracking_status,
                 etag = excluded.etag,
                 updated_at = excluded.updated_at",
            params![
                number_sql,
                item.kind.as_str(),
                item.title,
                item.html_url,
                item.state.as_str(),
                item.base_ref,
                item.merge_commit_sha,
                bool_to_sql(item.tracks_unstable),
                item.tracking_status.as_str(),
                item.etag,
                format_ts(item.added_at),
                format_ts(item.updated_at),
            ],
        )?;

        tx.commit()?;
        Ok(!existed)
    }

    pub fn list_items(&self, filter: ItemStatusFilter) -> Result<Vec<WatchedItemSummary>, DbError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;

        let status_filter = match filter {
            ItemStatusFilter::Active => Some(TrackingStatus::Active.as_str()),
            ItemStatusFilter::Completed => Some(TrackingStatus::Completed.as_str()),
            ItemStatusFilter::All => None,
        };

        let mut items = Vec::new();
        if let Some(status) = status_filter {
            let sql = format!(
                "SELECT {ITEM_COLUMNS}
                 FROM watched_items
                 WHERE tracking_status = ?1
                 ORDER BY added_at DESC, number DESC"
            );
            let mut stmt = tx.prepare(&sql)?;
            let mut rows = stmt.query(params![status])?;
            while let Some(row) = rows.next()? {
                items.push(parse_watched_item(row, 0)?);
            }
        } else {
            let sql = format!(
                "SELECT {ITEM_COLUMNS}
                 FROM watched_items
                 ORDER BY added_at DESC, number DESC"
            );
            let mut stmt = tx.prepare(&sql)?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                items.push(parse_watched_item(row, 0)?);
            }
        }

        if items.is_empty() {
            return Ok(Vec::new());
        }

        let mut milestones_by_item: HashMap<u64, Vec<MilestoneEvent>> =
            HashMap::with_capacity(items.len());

        if let Some(status) = status_filter {
            let mut stmt = tx.prepare(
                "SELECT
                     e.id, e.item_number, e.milestone, e.is_baseline, e.reached_at,
                     e.delivery_status, e.delivery_attempts, e.next_attempt_at,
                     e.last_error, e.delivered_at
                 FROM milestone_events e
                 INNER JOIN watched_items w ON w.number = e.item_number
                 WHERE w.tracking_status = ?1
                 ORDER BY e.reached_at ASC, e.id ASC",
            )?;
            let mut rows = stmt.query(params![status])?;
            while let Some(row) = rows.next()? {
                let ev = parse_milestone_event(row, 0)?;
                milestones_by_item
                    .entry(ev.item_number)
                    .or_default()
                    .push(ev);
            }
        } else {
            let sql = format!(
                "SELECT {MILESTONE_COLUMNS}
                 FROM milestone_events
                 ORDER BY reached_at ASC, id ASC"
            );
            let mut stmt = tx.prepare(&sql)?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let ev = parse_milestone_event(row, 0)?;
                milestones_by_item
                    .entry(ev.item_number)
                    .or_default()
                    .push(ev);
            }
        }

        let summaries = items
            .into_iter()
            .map(|item| {
                let milestones = milestones_by_item.remove(&item.number).unwrap_or_default();
                WatchedItemSummary { item, milestones }
            })
            .collect();

        Ok(summaries)
    }

    pub fn list_active_items(&self) -> Result<Vec<WatchedItemSummary>, DbError> {
        self.list_items(ItemStatusFilter::Active)
    }

    pub fn remove_item(&self, number: u64) -> Result<bool, DbError> {
        let number_sql = u64_to_sql(number)?;
        let conn = self.lock()?;
        let deleted = conn.execute(
            "DELETE FROM watched_items WHERE number = ?1",
            params![number_sql],
        )?;
        Ok(deleted > 0)
    }

    pub fn record_milestone(
        &self,
        item_number: u64,
        milestone: Milestone,
        is_baseline: bool,
        reached_at: DateTime<Utc>,
    ) -> Result<Option<MilestoneEvent>, DbError> {
        let item_number_sql = u64_to_sql(item_number)?;
        let delivery_status = if is_baseline {
            DeliveryStatus::SkippedBaseline
        } else {
            DeliveryStatus::Pending
        };

        let mut conn = self.lock()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let inserted = tx.execute(
            "INSERT OR IGNORE INTO milestone_events (
                 item_number, milestone, is_baseline, reached_at,
                 delivery_status, delivery_attempts, next_attempt_at, last_error, delivered_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, 0, NULL, NULL, NULL)",
            params![
                item_number_sql,
                milestone.as_str(),
                bool_to_sql(is_baseline),
                format_ts(reached_at),
                delivery_status.as_str(),
            ],
        )?;

        if inserted == 0 {
            tx.commit()?;
            return Ok(None);
        }

        let row_id = tx.last_insert_rowid();
        let sql = format!("SELECT {MILESTONE_COLUMNS} FROM milestone_events WHERE id = ?1");
        let event = {
            let mut stmt = tx.prepare(&sql)?;
            let mut rows = stmt.query(params![row_id])?;
            let row = rows.next()?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
            parse_milestone_event(row, 0)?
        };

        tx.commit()?;
        Ok(Some(event))
    }

    pub fn get_item_milestones(&self, item_number: u64) -> Result<Vec<MilestoneEvent>, DbError> {
        let conn = self.lock()?;
        Self::fetch_item_milestones(&conn, item_number)
    }

    pub fn list_due_pending_events(
        &self,
        now: DateTime<Utc>,
    ) -> Result<Vec<(WatchedItem, MilestoneEvent)>, DbError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT
                 w.number, w.kind, w.title, w.html_url, w.state, w.base_ref, w.merge_commit_sha,
                 w.tracks_unstable, w.tracking_status, w.etag, w.added_at, w.updated_at,
                 e.id, e.item_number, e.milestone, e.is_baseline, e.reached_at,
                 e.delivery_status, e.delivery_attempts, e.next_attempt_at,
                 e.last_error, e.delivered_at
             FROM milestone_events e
             INNER JOIN watched_items w ON w.number = e.item_number
             WHERE e.delivery_status = 'pending'
               AND (e.next_attempt_at IS NULL OR e.next_attempt_at <= ?1)
             ORDER BY e.id ASC",
        )?;

        let now_sql = format_ts(now);
        let mut rows = stmt.query(params![now_sql])?;
        let mut due = Vec::new();
        while let Some(row) = rows.next()? {
            let item = parse_watched_item(row, 0)?;
            let event = parse_milestone_event(row, 12)?;
            due.push((item, event));
        }
        Ok(due)
    }

    pub fn mark_event_delivered(
        &self,
        event_id: i64,
        delivered_at: DateTime<Utc>,
    ) -> Result<(), DbError> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE milestone_events
             SET delivery_status = 'delivered',
                 delivery_attempts = delivery_attempts + 1,
                 next_attempt_at = NULL,
                 last_error = NULL,
                 delivered_at = ?2
             WHERE id = ?1",
            params![event_id, format_ts(delivered_at)],
        )?;
        Ok(())
    }

    pub fn mark_event_retry(
        &self,
        event_id: i64,
        next_attempt_at: DateTime<Utc>,
        error_msg: &str,
    ) -> Result<u32, DbError> {
        let conn = self.lock()?;
        let attempts_i64: i64 = conn.query_row(
            "UPDATE milestone_events
             SET delivery_attempts = delivery_attempts + 1,
                 next_attempt_at = ?2,
                 last_error = ?3
             WHERE id = ?1
             RETURNING delivery_attempts",
            params![event_id, format_ts(next_attempt_at), error_msg],
            |row| row.get(0),
        )?;
        i64_to_u32(attempts_i64, "milestone_events.delivery_attempts")
    }

    pub fn get_branch_head(&self, branch: &str) -> Result<Option<BranchHead>, DbError> {
        let conn = self.lock()?;
        let raw: Option<(String, String, Option<String>, String)> = conn
            .query_row(
                "SELECT branch, head_sha, etag, checked_at
                 FROM branch_heads
                 WHERE branch = ?1",
                params![branch],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;

        match raw {
            Some((branch, head_sha, etag, checked_at_raw)) => {
                let checked_at = parse_ts(&checked_at_raw, "branch_heads.checked_at")?;
                Ok(Some(BranchHead {
                    branch,
                    head_sha,
                    etag,
                    checked_at,
                }))
            }
            None => Ok(None),
        }
    }

    pub fn upsert_branch_head(&self, head: &BranchHead) -> Result<(), DbError> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO branch_heads (branch, head_sha, etag, checked_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(branch) DO UPDATE SET
                 head_sha = excluded.head_sha,
                 etag = excluded.etag,
                 checked_at = excluded.checked_at",
            params![
                head.branch,
                head.head_sha,
                head.etag,
                format_ts(head.checked_at),
            ],
        )?;
        Ok(())
    }

    pub fn list_events(&self, limit: usize) -> Result<Vec<EventLogEntry>, DbError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let limit_sql = i64::try_from(limit).unwrap_or(i64::MAX);
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT
                 e.id,
                 e.item_number,
                 w.kind,
                 w.title,
                 w.html_url,
                 e.milestone,
                 e.is_baseline,
                 e.reached_at,
                 e.delivery_status,
                 e.delivered_at,
                 e.last_error
             FROM milestone_events e
             INNER JOIN watched_items w ON w.number = e.item_number
             ORDER BY e.reached_at DESC, e.id DESC
             LIMIT ?1",
        )?;

        let mut rows = stmt.query(params![limit_sql])?;
        let mut entries = Vec::new();
        while let Some(row) = rows.next()? {
            entries.push(parse_event_log_entry(row)?);
        }
        Ok(entries)
    }

    fn fetch_item(conn: &Connection, number: u64) -> Result<Option<WatchedItem>, DbError> {
        let number_sql = u64_to_sql(number)?;
        let sql = format!("SELECT {ITEM_COLUMNS} FROM watched_items WHERE number = ?1");
        let mut stmt = conn.prepare(&sql)?;
        let mut rows = stmt.query(params![number_sql])?;
        match rows.next()? {
            Some(row) => Ok(Some(parse_watched_item(row, 0)?)),
            None => Ok(None),
        }
    }

    fn fetch_item_milestones(
        conn: &Connection,
        item_number: u64,
    ) -> Result<Vec<MilestoneEvent>, DbError> {
        let item_number_sql = u64_to_sql(item_number)?;
        let sql = format!(
            "SELECT {MILESTONE_COLUMNS}
             FROM milestone_events
             WHERE item_number = ?1
             ORDER BY reached_at ASC, id ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut rows = stmt.query(params![item_number_sql])?;
        let mut events = Vec::new();
        while let Some(row) = rows.next()? {
            events.push(parse_milestone_event(row, 0)?);
        }
        Ok(events)
    }
}

fn format_ts(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Nanos, true)
}

fn parse_ts(raw: &str, field: &str) -> Result<DateTime<Utc>, DbError> {
    DateTime::parse_from_rfc3339(raw)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|e| {
            DbError::Parse(format!(
                "invalid RFC3339 timestamp in {field} ('{raw}'): {e}"
            ))
        })
}

fn parse_opt_ts(raw: Option<String>, field: &str) -> Result<Option<DateTime<Utc>>, DbError> {
    match raw {
        Some(s) => parse_ts(&s, field).map(Some),
        None => Ok(None),
    }
}

fn bool_to_sql(val: bool) -> i64 {
    i64::from(val)
}

fn sql_to_bool(val: i64, field: &str) -> Result<bool, DbError> {
    match val {
        0 => Ok(false),
        1 => Ok(true),
        other => Err(DbError::Parse(format!(
            "invalid boolean integer {other} in {field}"
        ))),
    }
}

fn u64_to_sql(val: u64) -> Result<i64, DbError> {
    i64::try_from(val)
        .map_err(|e| DbError::Parse(format!("u64 {val} exceeds SQLite INTEGER range: {e}")))
}

fn i64_to_u64(val: i64, field: &str) -> Result<u64, DbError> {
    u64::try_from(val).map_err(|e| DbError::Parse(format!("invalid u64 {val} in {field}: {e}")))
}

fn i64_to_u32(val: i64, field: &str) -> Result<u32, DbError> {
    u32::try_from(val).map_err(|e| DbError::Parse(format!("invalid u32 {val} in {field}: {e}")))
}

fn parse_watched_item(row: &Row<'_>, offset: usize) -> Result<WatchedItem, DbError> {
    let number = i64_to_u64(row.get(offset)?, "watched_items.number")?;
    let kind_raw: String = row.get(offset + 1)?;
    let title: String = row.get(offset + 2)?;
    let html_url: String = row.get(offset + 3)?;
    let state_raw: String = row.get(offset + 4)?;
    let base_ref: Option<String> = row.get(offset + 5)?;
    let merge_commit_sha: Option<String> = row.get(offset + 6)?;
    let tracks_unstable_raw: i64 = row.get(offset + 7)?;
    let tracking_status_raw: String = row.get(offset + 8)?;
    let etag: Option<String> = row.get(offset + 9)?;
    let added_at_raw: String = row.get(offset + 10)?;
    let updated_at_raw: String = row.get(offset + 11)?;

    let kind = ItemKind::from_str(&kind_raw).map_err(|e| DbError::Parse(e.to_string()))?;
    let state = ItemState::from_str(&state_raw).map_err(|e| DbError::Parse(e.to_string()))?;
    let tracks_unstable = sql_to_bool(tracks_unstable_raw, "watched_items.tracks_unstable")?;
    let tracking_status = TrackingStatus::from_str(&tracking_status_raw)
        .map_err(|e| DbError::Parse(e.to_string()))?;
    let added_at = parse_ts(&added_at_raw, "watched_items.added_at")?;
    let updated_at = parse_ts(&updated_at_raw, "watched_items.updated_at")?;

    Ok(WatchedItem {
        number,
        kind,
        title,
        html_url,
        state,
        base_ref,
        merge_commit_sha,
        tracks_unstable,
        tracking_status,
        etag,
        added_at,
        updated_at,
    })
}

fn parse_milestone_event(row: &Row<'_>, offset: usize) -> Result<MilestoneEvent, DbError> {
    let id: i64 = row.get(offset)?;
    let item_number = i64_to_u64(row.get(offset + 1)?, "milestone_events.item_number")?;
    let milestone_raw: String = row.get(offset + 2)?;
    let is_baseline_raw: i64 = row.get(offset + 3)?;
    let reached_at_raw: String = row.get(offset + 4)?;
    let delivery_status_raw: String = row.get(offset + 5)?;
    let delivery_attempts_raw: i64 = row.get(offset + 6)?;
    let next_attempt_at_raw: Option<String> = row.get(offset + 7)?;
    let last_error: Option<String> = row.get(offset + 8)?;
    let delivered_at_raw: Option<String> = row.get(offset + 9)?;

    let milestone =
        Milestone::from_str(&milestone_raw).map_err(|e| DbError::Parse(e.to_string()))?;
    let is_baseline = sql_to_bool(is_baseline_raw, "milestone_events.is_baseline")?;
    let reached_at = parse_ts(&reached_at_raw, "milestone_events.reached_at")?;
    let delivery_status = DeliveryStatus::from_str(&delivery_status_raw)
        .map_err(|e| DbError::Parse(e.to_string()))?;
    let delivery_attempts =
        i64_to_u32(delivery_attempts_raw, "milestone_events.delivery_attempts")?;
    let next_attempt_at = parse_opt_ts(next_attempt_at_raw, "milestone_events.next_attempt_at")?;
    let delivered_at = parse_opt_ts(delivered_at_raw, "milestone_events.delivered_at")?;

    Ok(MilestoneEvent {
        id,
        item_number,
        milestone,
        is_baseline,
        reached_at,
        delivery_status,
        delivery_attempts,
        next_attempt_at,
        last_error,
        delivered_at,
    })
}

fn parse_event_log_entry(row: &Row<'_>) -> Result<EventLogEntry, DbError> {
    let id: i64 = row.get(0)?;
    let item_number = i64_to_u64(row.get(1)?, "milestone_events.item_number")?;
    let kind_raw: String = row.get(2)?;
    let item_title: String = row.get(3)?;
    let html_url: String = row.get(4)?;
    let milestone_raw: String = row.get(5)?;
    let is_baseline_raw: i64 = row.get(6)?;
    let reached_at_raw: String = row.get(7)?;
    let delivery_status_raw: String = row.get(8)?;
    let delivered_at_raw: Option<String> = row.get(9)?;
    let last_error: Option<String> = row.get(10)?;

    let item_kind = ItemKind::from_str(&kind_raw).map_err(|e| DbError::Parse(e.to_string()))?;
    let milestone =
        Milestone::from_str(&milestone_raw).map_err(|e| DbError::Parse(e.to_string()))?;
    let is_baseline = sql_to_bool(is_baseline_raw, "milestone_events.is_baseline")?;
    let reached_at = parse_ts(&reached_at_raw, "milestone_events.reached_at")?;
    let delivery_status = DeliveryStatus::from_str(&delivery_status_raw)
        .map_err(|e| DbError::Parse(e.to_string()))?;
    let delivered_at = parse_opt_ts(delivered_at_raw, "milestone_events.delivered_at")?;

    Ok(EventLogEntry {
        id,
        item_number,
        item_kind,
        item_title,
        html_url,
        milestone,
        is_baseline,
        reached_at,
        delivery_status,
        delivered_at,
        last_error,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;
    use tempfile::tempdir;

    fn ts(rfc3339: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(rfc3339)
            .expect("valid RFC3339 fixture")
            .with_timezone(&Utc)
    }

    fn sample_pr(number: u64, status: TrackingStatus, added_at: DateTime<Utc>) -> WatchedItem {
        WatchedItem {
            number,
            kind: ItemKind::Pr,
            title: format!("foo: init at 1.0 (#{number})"),
            html_url: format!("https://github.com/NixOS/nixpkgs/pull/{number}"),
            state: ItemState::Open,
            base_ref: Some("master".to_string()),
            merge_commit_sha: None,
            tracks_unstable: true,
            tracking_status: status,
            etag: Some(format!("W/\"etag-{number}\"")),
            added_at,
            updated_at: added_at,
        }
    }

    fn sample_issue(number: u64, status: TrackingStatus, added_at: DateTime<Utc>) -> WatchedItem {
        WatchedItem {
            number,
            kind: ItemKind::Issue,
            title: format!("bar: broken build (#{number})"),
            html_url: format!("https://github.com/NixOS/nixpkgs/issues/{number}"),
            state: ItemState::Open,
            base_ref: None,
            merge_commit_sha: None,
            tracks_unstable: false,
            tracking_status: status,
            etag: None,
            added_at,
            updated_at: added_at,
        }
    }

    #[test]
    fn database_is_send_sync_and_clone() {
        fn assert_traits<T: Send + Sync + Clone + fmt::Debug>() {}
        assert_traits::<Database>();
    }

    #[test]
    fn opens_wal_file_creates_parent_dirs_and_runs_idempotent_migrations() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("nested").join("state").join("state.db");
        assert!(!db_path.parent().unwrap().exists());

        let t0 = ts("2026-05-01T10:00:00.123456789Z");
        let item = sample_pr(351234, TrackingStatus::Active, t0);

        {
            let db = Database::open(&db_path).unwrap();
            assert!(db_path.exists());

            let conn = db.lock().unwrap();
            let journal_mode: String = conn
                .query_row("PRAGMA journal_mode;", [], |row| row.get(0))
                .unwrap();
            let foreign_keys: i64 = conn
                .query_row("PRAGMA foreign_keys;", [], |row| row.get(0))
                .unwrap();
            let busy_timeout: i64 = conn
                .query_row("PRAGMA busy_timeout;", [], |row| row.get(0))
                .unwrap();
            drop(conn);

            assert_eq!(journal_mode.to_ascii_lowercase(), "wal");
            assert_eq!(foreign_keys, 1);
            assert_eq!(busy_timeout, 5000);

            assert!(db.upsert_item(&item).unwrap());
        }

        // Re-open the existing WAL database file to verify idempotent migrations and durability.
        let reopened = Database::open(&db_path).unwrap();
        assert_eq!(reopened.get_item(351234).unwrap(), Some(item));
    }

    #[test]
    fn item_crud_and_upsert_preserves_original_added_at() {
        let db = Database::open_in_memory().unwrap();
        assert_eq!(db.get_item(351234).unwrap(), None);
        assert_eq!(db.get_item_summary(351234).unwrap(), None);

        let original_added = ts("2026-05-01T12:00:00.987654321Z");
        let initial = sample_pr(351234, TrackingStatus::Active, original_added);

        // First upsert inserts and returns true.
        assert!(db.upsert_item(&initial).unwrap());
        assert_eq!(db.get_item(351234).unwrap(), Some(initial.clone()));

        // Second upsert updates mutable fields, preserves original added_at, and returns false.
        let later = original_added + Duration::minutes(15);
        let updated_input = WatchedItem {
            number: 351234,
            kind: ItemKind::Pr,
            title: "foo: init at 1.0.1".to_string(),
            html_url: "https://github.com/NixOS/nixpkgs/pull/351234".to_string(),
            state: ItemState::Closed,
            base_ref: Some("release-26.05".to_string()),
            merge_commit_sha: Some("deadbeefcafebabe".to_string()),
            tracks_unstable: false,
            tracking_status: TrackingStatus::Completed,
            etag: Some("W/\"etag-updated\"".to_string()),
            added_at: later + Duration::hours(5), // should be ignored in favor of original_added
            updated_at: later,
        };

        assert!(!db.upsert_item(&updated_input).unwrap());

        let stored = db.get_item(351234).unwrap().unwrap();
        assert_eq!(stored.added_at, original_added);
        assert_eq!(stored.updated_at, later);
        assert_eq!(stored.title, "foo: init at 1.0.1");
        assert_eq!(stored.state, ItemState::Closed);
        assert_eq!(stored.base_ref.as_deref(), Some("release-26.05"));
        assert_eq!(stored.merge_commit_sha.as_deref(), Some("deadbeefcafebabe"));
        assert!(!stored.tracks_unstable);
        assert_eq!(stored.tracking_status, TrackingStatus::Completed);
        assert_eq!(stored.etag.as_deref(), Some("W/\"etag-updated\""));
    }

    #[test]
    fn list_items_filters_by_status_and_orders_items_and_milestones() {
        let db = Database::open_in_memory().unwrap();
        let t1 = ts("2026-05-01T08:00:00Z");
        let t2 = ts("2026-05-01T09:00:00Z");

        // Item 100 and 200 share t2 (tests number DESC tie-breaker), item 50 has earlier t1,
        // item 300 is completed at t2 + 1h.
        let item_50 = sample_issue(50, TrackingStatus::Active, t1);
        let item_100 = sample_pr(100, TrackingStatus::Active, t2);
        let item_200 = sample_pr(200, TrackingStatus::Active, t2);
        let item_300 = sample_issue(300, TrackingStatus::Completed, t2 + Duration::hours(1));

        for item in [&item_50, &item_100, &item_200, &item_300] {
            assert!(db.upsert_item(item).unwrap());
        }

        // Insert milestones out of chronological order on item 200, plus a timestamp tie to test id ASC.
        let m_time_late = ts("2026-05-02T12:00:00Z");
        let m_time_early = ts("2026-05-02T10:00:00Z");

        let ev_late_first_id = db
            .record_milestone(200, Milestone::PrNixpkgsUnstable, false, m_time_late)
            .unwrap()
            .unwrap();
        let ev_early = db
            .record_milestone(200, Milestone::PrMerged, true, m_time_early)
            .unwrap()
            .unwrap();
        let ev_late_second_id = db
            .record_milestone(200, Milestone::PrNixosUnstable, false, m_time_late)
            .unwrap()
            .unwrap();
        let ev_completed = db
            .record_milestone(300, Milestone::IssueClosed, false, m_time_late)
            .unwrap()
            .unwrap();

        let active = db.list_active_items().unwrap();
        assert_eq!(active, db.list_items(ItemStatusFilter::Active).unwrap());
        let active_numbers: Vec<u64> = active.iter().map(|s| s.item.number).collect();
        assert_eq!(active_numbers, vec![200, 100, 50]);

        // Verify milestones on item 200 are ordered by reached_at ASC, id ASC.
        assert_eq!(
            active[0].milestones,
            vec![ev_early, ev_late_first_id, ev_late_second_id]
        );
        assert!(active[1].milestones.is_empty());
        assert_eq!(db.get_item_summary(200).unwrap().unwrap(), active[0]);

        let completed = db.list_items(ItemStatusFilter::Completed).unwrap();
        assert_eq!(completed.len(), 1);
        assert_eq!(completed[0].item.number, 300);
        assert_eq!(completed[0].milestones, vec![ev_completed]);

        let all = db.list_items(ItemStatusFilter::All).unwrap();
        let all_numbers: Vec<u64> = all.iter().map(|s| s.item.number).collect();
        assert_eq!(all_numbers, vec![300, 200, 100, 50]);
    }

    #[test]
    fn milestone_deduplication_baseline_status_and_fk_constraint() {
        let db = Database::open_in_memory().unwrap();
        let t0 = ts("2026-05-01T10:00:00Z");

        assert!(
            db.upsert_item(&sample_pr(101, TrackingStatus::Active, t0))
                .unwrap()
        );
        assert!(
            db.upsert_item(&sample_pr(102, TrackingStatus::Active, t0))
                .unwrap()
        );

        let first = db
            .record_milestone(101, Milestone::PrMerged, true, t0)
            .unwrap()
            .expect("newly inserted baseline milestone");
        assert!(first.is_baseline);
        assert_eq!(first.delivery_status, DeliveryStatus::SkippedBaseline);
        assert_eq!(first.delivery_attempts, 0);
        assert_eq!(first.next_attempt_at, None);
        assert_eq!(first.last_error, None);
        assert_eq!(first.delivered_at, None);

        // Duplicate (item_number, milestone) must be ignored and leave original untouched.
        let duplicate = db
            .record_milestone(101, Milestone::PrMerged, false, t0 + Duration::minutes(10))
            .unwrap();
        assert_eq!(duplicate, None);

        // Different milestone on same item succeeds as Pending.
        let pending = db
            .record_milestone(
                101,
                Milestone::PrNixpkgsUnstable,
                false,
                t0 + Duration::minutes(20),
            )
            .unwrap()
            .expect("new milestone on item 101");
        assert!(!pending.is_baseline);
        assert_eq!(pending.delivery_status, DeliveryStatus::Pending);

        // Same milestone on different item succeeds independently.
        let other_item_ev = db
            .record_milestone(102, Milestone::PrMerged, false, t0 + Duration::minutes(5))
            .unwrap();
        assert!(other_item_ev.is_some());

        let item_101_milestones = db.get_item_milestones(101).unwrap();
        assert_eq!(item_101_milestones, vec![first, pending]);

        // Recording a milestone for an unknown item violates FOREIGN KEY.
        let fk_err = db
            .record_milestone(999_999, Milestone::IssueClosed, false, t0)
            .unwrap_err();
        assert!(matches!(fk_err, DbError::Sqlite(_)));
    }

    #[test]
    fn remove_item_cascades_milestone_events() {
        let db = Database::open_in_memory().unwrap();
        let t0 = ts("2026-05-01T10:00:00Z");

        assert!(
            db.upsert_item(&sample_pr(10, TrackingStatus::Active, t0))
                .unwrap()
        );
        assert!(
            db.upsert_item(&sample_pr(20, TrackingStatus::Active, t0))
                .unwrap()
        );

        db.record_milestone(10, Milestone::PrMerged, true, t0)
            .unwrap();
        db.record_milestone(
            10,
            Milestone::PrNixpkgsUnstable,
            false,
            t0 + Duration::minutes(1),
        )
        .unwrap();
        db.record_milestone(20, Milestone::PrMerged, false, t0 + Duration::minutes(2))
            .unwrap();

        assert!(db.remove_item(10).unwrap());
        assert!(!db.remove_item(10).unwrap());

        assert_eq!(db.get_item(10).unwrap(), None);
        assert!(db.get_item_milestones(10).unwrap().is_empty());

        let remaining_events = db.list_events(50).unwrap();
        assert_eq!(remaining_events.len(), 1);
        assert_eq!(remaining_events[0].item_number, 20);
    }

    #[test]
    fn outbox_pending_retry_and_delivered_transitions() {
        let db = Database::open_in_memory().unwrap();
        let t0 = ts("2026-05-01T10:00:00.000000500Z");
        let item = sample_pr(4242, TrackingStatus::Active, t0);
        assert!(db.upsert_item(&item).unwrap());

        // Baseline event must never appear in due pending outbox.
        db.record_milestone(4242, Milestone::PrMerged, true, t0)
            .unwrap();
        let ev1 = db
            .record_milestone(
                4242,
                Milestone::PrNixpkgsUnstable,
                false,
                t0 + Duration::seconds(10),
            )
            .unwrap()
            .unwrap();
        let ev2 = db
            .record_milestone(
                4242,
                Milestone::PrNixosUnstable,
                false,
                t0 + Duration::seconds(20),
            )
            .unwrap()
            .unwrap();

        let due_initial = db.list_due_pending_events(t0).unwrap();
        assert_eq!(
            due_initial,
            vec![(item.clone(), ev1.clone()), (item.clone(), ev2.clone())]
        );

        // Retry ev1 with a 60s backoff.
        let retry_at_1 = t0 + Duration::seconds(60);
        let attempts_1 = db
            .mark_event_retry(ev1.id, retry_at_1, "Discord HTTP 429")
            .unwrap();
        assert_eq!(attempts_1, 1);

        // Before retry_at_1 (even by 1 nanosecond), only ev2 is due.
        let just_before = retry_at_1 - Duration::nanoseconds(1);
        let due_before = db.list_due_pending_events(just_before).unwrap();
        assert_eq!(due_before.len(), 1);
        assert_eq!(due_before[0].1.id, ev2.id);

        // Exactly at retry_at_1, ev1 is due again alongside ev2, ordered by id ASC.
        let due_at_retry = db.list_due_pending_events(retry_at_1).unwrap();
        assert_eq!(due_at_retry.len(), 2);
        assert_eq!(due_at_retry[0].1.id, ev1.id);
        assert_eq!(due_at_retry[0].1.delivery_attempts, 1);
        assert_eq!(due_at_retry[0].1.next_attempt_at, Some(retry_at_1));
        assert_eq!(
            due_at_retry[0].1.last_error.as_deref(),
            Some("Discord HTTP 429")
        );
        assert_eq!(due_at_retry[1].1.id, ev2.id);

        // Second retry increments attempts to 2.
        let retry_at_2 = t0 + Duration::seconds(180);
        let attempts_2 = db
            .mark_event_retry(ev1.id, retry_at_2, "Discord HTTP 503")
            .unwrap();
        assert_eq!(attempts_2, 2);

        // Deliver ev1 and ev2.
        let delivered_at = retry_at_2 + Duration::seconds(5);
        db.mark_event_delivered(ev1.id, delivered_at).unwrap();
        db.mark_event_delivered(ev2.id, delivered_at).unwrap();

        assert!(
            db.list_due_pending_events(delivered_at + Duration::hours(1))
                .unwrap()
                .is_empty()
        );

        let milestones = db.get_item_milestones(4242).unwrap();
        let delivered_ev1 = milestones.iter().find(|m| m.id == ev1.id).unwrap();
        assert_eq!(delivered_ev1.delivery_status, DeliveryStatus::Delivered);
        assert_eq!(delivered_ev1.delivered_at, Some(delivered_at));
        assert_eq!(delivered_ev1.next_attempt_at, None);
        assert_eq!(delivered_ev1.last_error, None);
        assert_eq!(delivered_ev1.delivery_attempts, 3);
    }

    #[test]
    fn branch_head_crud_and_upsert() {
        let db = Database::open_in_memory().unwrap();
        assert_eq!(db.get_branch_head("nixpkgs-unstable").unwrap(), None);

        let t0 = ts("2026-05-01T10:00:00Z");
        let nixpkgs_v1 = BranchHead {
            branch: "nixpkgs-unstable".to_string(),
            head_sha: "1111111111111111111111111111111111111111".to_string(),
            etag: Some("W/\"ref-1\"".to_string()),
            checked_at: t0,
        };
        let nixos_v1 = BranchHead {
            branch: "nixos-unstable".to_string(),
            head_sha: "2222222222222222222222222222222222222222".to_string(),
            etag: None,
            checked_at: t0 + Duration::seconds(5),
        };

        db.upsert_branch_head(&nixpkgs_v1).unwrap();
        db.upsert_branch_head(&nixos_v1).unwrap();

        assert_eq!(
            db.get_branch_head("nixpkgs-unstable").unwrap(),
            Some(nixpkgs_v1)
        );
        assert_eq!(
            db.get_branch_head("nixos-unstable").unwrap(),
            Some(nixos_v1.clone())
        );

        let nixpkgs_v2 = BranchHead {
            branch: "nixpkgs-unstable".to_string(),
            head_sha: "3333333333333333333333333333333333333333".to_string(),
            etag: Some("W/\"ref-2\"".to_string()),
            checked_at: t0 + Duration::minutes(5),
        };
        db.upsert_branch_head(&nixpkgs_v2).unwrap();

        assert_eq!(
            db.get_branch_head("nixpkgs-unstable").unwrap(),
            Some(nixpkgs_v2)
        );
        assert_eq!(
            db.get_branch_head("nixos-unstable").unwrap(),
            Some(nixos_v1)
        );
    }

    #[test]
    fn list_events_orders_by_reached_at_desc_then_id_desc_and_honors_limit() {
        let db = Database::open_in_memory().unwrap();
        let t0 = ts("2026-05-01T10:00:00.000000001Z");
        let t1 = ts("2026-05-01T10:00:00.000000002Z");
        let t2 = ts("2026-05-01T11:00:00.000000000Z");

        let pr = sample_pr(500, TrackingStatus::Active, t0);
        let issue = sample_issue(501, TrackingStatus::Completed, t0);
        assert!(db.upsert_item(&pr).unwrap());
        assert!(db.upsert_item(&issue).unwrap());

        let ev_oldest = db
            .record_milestone(500, Milestone::PrMerged, true, t0)
            .unwrap()
            .unwrap();
        let ev_mid_1 = db
            .record_milestone(500, Milestone::PrNixpkgsUnstable, false, t1)
            .unwrap()
            .unwrap();
        // Same timestamp t1 as ev_mid_1 -> higher id should sort ahead in DESC order.
        let ev_mid_2 = db
            .record_milestone(501, Milestone::IssueClosed, false, t1)
            .unwrap()
            .unwrap();
        let ev_newest = db
            .record_milestone(500, Milestone::PrNixosUnstable, false, t2)
            .unwrap()
            .unwrap();

        db.mark_event_retry(ev_mid_1.id, t2 + Duration::minutes(1), "timeout")
            .unwrap();
        let delivered_at = t2 + Duration::seconds(30);
        db.mark_event_delivered(ev_newest.id, delivered_at).unwrap();

        assert!(db.list_events(0).unwrap().is_empty());

        let top_two = db.list_events(2).unwrap();
        assert_eq!(top_two.len(), 2);
        assert_eq!(top_two[0].id, ev_newest.id);
        assert_eq!(top_two[0].item_kind, ItemKind::Pr);
        assert_eq!(top_two[0].item_title, pr.title);
        assert_eq!(top_two[0].delivery_status, DeliveryStatus::Delivered);
        assert_eq!(top_two[0].delivered_at, Some(delivered_at));
        assert_eq!(top_two[1].id, ev_mid_2.id);
        assert_eq!(top_two[1].item_kind, ItemKind::Issue);
        assert_eq!(top_two[1].item_title, issue.title);

        let all = db.list_events(10).unwrap();
        let ids: Vec<i64> = all.iter().map(|e| e.id).collect();
        assert_eq!(
            ids,
            vec![ev_newest.id, ev_mid_2.id, ev_mid_1.id, ev_oldest.id]
        );
        assert_eq!(all[2].last_error.as_deref(), Some("timeout"));
    }

    #[test]
    fn reports_parse_and_lock_poisoned_errors() {
        let db = Database::open_in_memory().unwrap();
        let bad_head = BranchHead {
            branch: "nixos-unstable".to_string(),
            head_sha: "abc".to_string(),
            etag: None,
            checked_at: ts("2026-05-01T10:00:00Z"),
        };
        db.upsert_branch_head(&bad_head).unwrap();

        // Corrupt checked_at directly to exercise DbError::Parse.
        {
            let conn = db.lock().unwrap();
            conn.execute(
                "UPDATE branch_heads SET checked_at = 'not-a-timestamp' WHERE branch = 'nixos-unstable'",
                [],
            )
            .unwrap();
        }
        let err = db.get_branch_head("nixos-unstable").unwrap_err();
        assert!(matches!(err, DbError::Parse(_)));

        // Poison the mutex on a cloned handle and verify DbError::LockPoisoned.
        let poisoned_clone = db.clone();
        let _ = std::thread::spawn(move || {
            let _guard = poisoned_clone.conn.lock().unwrap();
            panic!("intentional poison");
        })
        .join();

        let lock_err = db.get_item(1).unwrap_err();
        assert!(matches!(lock_err, DbError::LockPoisoned));
    }
}
