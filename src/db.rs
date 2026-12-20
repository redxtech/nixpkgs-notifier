use std::collections::HashMap;
use std::fmt;
use std::path::Path;
use std::str::FromStr;
use std::sync::{Arc, Mutex, MutexGuard};

use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};

use crate::domain::{
    BranchHead, DEFAULT_REPO, DeliveryStatus, EventLogEntry, ItemKind, ItemState, ItemStatusFilter,
    Milestone, MilestoneEvent, TrackingStatus, WatchedItem,
};

const SCHEMA_TABLES_SQL: &str = "
CREATE TABLE IF NOT EXISTS watched_items (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    repo TEXT NOT NULL COLLATE NOCASE,
    number INTEGER NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('pr', 'issue')),
    title TEXT NOT NULL,
    html_url TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('open', 'closed')),
    base_ref TEXT,
    merge_commit_sha TEXT,
    tracks_branches INTEGER NOT NULL DEFAULT 0 CHECK (tracks_branches IN (0, 1)),
    tracking_status TEXT NOT NULL CHECK (tracking_status IN ('active', 'completed')),
    etag TEXT,
    added_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE(repo, number)
);

CREATE TABLE IF NOT EXISTS milestone_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    item_id INTEGER NOT NULL REFERENCES watched_items(id) ON DELETE CASCADE,
    milestone TEXT NOT NULL,
    is_baseline INTEGER NOT NULL DEFAULT 0 CHECK (is_baseline IN (0, 1)),
    reached_at TEXT NOT NULL,
    delivery_status TEXT NOT NULL CHECK (delivery_status IN (
        'skipped_baseline',
        'skipped_disabled',
        'pending',
        'delivered'
    )),
    delivery_attempts INTEGER NOT NULL DEFAULT 0,
    next_attempt_at TEXT,
    last_error TEXT,
    delivered_at TEXT,
    UNIQUE(item_id, milestone)
);

CREATE TABLE IF NOT EXISTS branch_heads (
    repo TEXT NOT NULL COLLATE NOCASE,
    branch TEXT NOT NULL,
    head_sha TEXT NOT NULL,
    etag TEXT,
    checked_at TEXT NOT NULL,
    PRIMARY KEY (repo, branch)
);
";

const SCHEMA_INDEXES_SQL: &str = "
CREATE INDEX IF NOT EXISTS idx_watched_items_status_added
    ON watched_items(tracking_status, added_at DESC, id DESC);

CREATE INDEX IF NOT EXISTS idx_watched_items_repo_added
    ON watched_items(repo, added_at DESC, id DESC);

CREATE INDEX IF NOT EXISTS idx_milestone_events_item_order
    ON milestone_events(item_id, reached_at ASC, id ASC);

CREATE INDEX IF NOT EXISTS idx_milestone_events_outbox
    ON milestone_events(delivery_status, next_attempt_at, id ASC);

CREATE INDEX IF NOT EXISTS idx_milestone_events_log_order
    ON milestone_events(reached_at DESC, id DESC);
";

const ITEM_COLUMNS: &str = "
    repo, number, kind, title, html_url, state, base_ref, merge_commit_sha,
    tracks_branches, tracking_status, etag, added_at, updated_at
";

const JOINED_MILESTONE_COLUMNS: &str = "
    e.id, w.repo, w.number, e.milestone, e.is_baseline, e.reached_at,
    e.delivery_status, e.delivery_attempts, e.next_attempt_at, e.last_error, e.delivered_at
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

    fn init_connection(mut conn: Connection) -> Result<Self, DbError> {
        conn.execute_batch(
            "PRAGMA busy_timeout = 5000;
             PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;",
        )?;
        Self::migrate_and_init_schema(&mut conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn migrate_and_init_schema(conn: &mut Connection) -> Result<(), DbError> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if watched_items_needs_v1_migration(&tx)? {
            migrate_v1_to_v2(&tx)?;
        } else {
            tx.execute_batch(SCHEMA_TABLES_SQL)?;
        }
        tx.execute_batch(SCHEMA_INDEXES_SQL)?;
        tx.commit()?;
        Ok(())
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>, DbError> {
        self.conn.lock().map_err(|_| DbError::LockPoisoned)
    }

    pub fn get_item(&self, repo: &str, number: u64) -> Result<Option<WatchedItem>, DbError> {
        let conn = self.lock()?;
        Ok(Self::fetch_item_with_id(&conn, repo, number)?.map(|(_, item)| item))
    }

    pub fn get_item_records(
        &self,
        repo: &str,
        number: u64,
    ) -> Result<Option<(WatchedItem, Vec<MilestoneEvent>)>, DbError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let Some((item_id, item)) = Self::fetch_item_with_id(&tx, repo, number)? else {
            return Ok(None);
        };
        let milestones = Self::fetch_milestones_by_item_id(&tx, item_id)?;
        Ok(Some((item, milestones)))
    }

    pub fn upsert_item(&self, item: &WatchedItem) -> Result<bool, DbError> {
        let number_sql = u64_to_sql(item.number)?;
        let mut conn = self.lock()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let existed: bool = tx.query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM watched_items
                 WHERE repo = ?1 COLLATE NOCASE AND number = ?2
             )",
            params![item.repo, number_sql],
            |row| row.get(0),
        )?;

        tx.execute(
            "INSERT INTO watched_items (
                 repo, number, kind, title, html_url, state, base_ref, merge_commit_sha,
                 tracks_branches, tracking_status, etag, added_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
             ON CONFLICT(repo, number) DO UPDATE SET
                 kind = excluded.kind,
                 title = excluded.title,
                 html_url = excluded.html_url,
                 state = excluded.state,
                 base_ref = excluded.base_ref,
                 merge_commit_sha = excluded.merge_commit_sha,
                 tracks_branches = excluded.tracks_branches,
                 tracking_status = excluded.tracking_status,
                 etag = excluded.etag,
                 updated_at = excluded.updated_at",
            params![
                item.repo,
                number_sql,
                item.kind.as_str(),
                item.title,
                item.html_url,
                item.state.as_str(),
                item.base_ref,
                item.merge_commit_sha,
                bool_to_sql(item.tracks_branches),
                item.tracking_status.as_str(),
                item.etag,
                format_ts(item.added_at),
                format_ts(item.updated_at),
            ],
        )?;

        tx.commit()?;
        Ok(!existed)
    }

    pub fn list_item_records(
        &self,
        filter: ItemStatusFilter,
        repo: Option<&str>,
    ) -> Result<Vec<(WatchedItem, Vec<MilestoneEvent>)>, DbError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;

        let status_filter = match filter {
            ItemStatusFilter::Active => Some(TrackingStatus::Active.as_str()),
            ItemStatusFilter::Completed => Some(TrackingStatus::Completed.as_str()),
            ItemStatusFilter::All => None,
        };

        let mut items: Vec<(i64, WatchedItem)> = Vec::new();
        match (status_filter, repo) {
            (None, None) => {
                let sql = format!(
                    "SELECT id, {ITEM_COLUMNS}
                     FROM watched_items
                     ORDER BY added_at DESC, id DESC"
                );
                let mut stmt = tx.prepare(&sql)?;
                let mut rows = stmt.query([])?;
                while let Some(row) = rows.next()? {
                    let id: i64 = row.get(0)?;
                    items.push((id, parse_watched_item(row, 1)?));
                }
            }
            (Some(status), None) => {
                let sql = format!(
                    "SELECT id, {ITEM_COLUMNS}
                     FROM watched_items
                     WHERE tracking_status = ?1
                     ORDER BY added_at DESC, id DESC"
                );
                let mut stmt = tx.prepare(&sql)?;
                let mut rows = stmt.query(params![status])?;
                while let Some(row) = rows.next()? {
                    let id: i64 = row.get(0)?;
                    items.push((id, parse_watched_item(row, 1)?));
                }
            }
            (None, Some(repo_filter)) => {
                let sql = format!(
                    "SELECT id, {ITEM_COLUMNS}
                     FROM watched_items
                     WHERE repo = ?1 COLLATE NOCASE
                     ORDER BY added_at DESC, id DESC"
                );
                let mut stmt = tx.prepare(&sql)?;
                let mut rows = stmt.query(params![repo_filter])?;
                while let Some(row) = rows.next()? {
                    let id: i64 = row.get(0)?;
                    items.push((id, parse_watched_item(row, 1)?));
                }
            }
            (Some(status), Some(repo_filter)) => {
                let sql = format!(
                    "SELECT id, {ITEM_COLUMNS}
                     FROM watched_items
                     WHERE tracking_status = ?1 AND repo = ?2 COLLATE NOCASE
                     ORDER BY added_at DESC, id DESC"
                );
                let mut stmt = tx.prepare(&sql)?;
                let mut rows = stmt.query(params![status, repo_filter])?;
                while let Some(row) = rows.next()? {
                    let id: i64 = row.get(0)?;
                    items.push((id, parse_watched_item(row, 1)?));
                }
            }
        }

        if items.is_empty() {
            return Ok(Vec::new());
        }

        let mut milestones_by_item: HashMap<i64, Vec<MilestoneEvent>> =
            HashMap::with_capacity(items.len());

        match (status_filter, repo) {
            (None, None) => {
                let sql = format!(
                    "SELECT e.item_id, {JOINED_MILESTONE_COLUMNS}
                     FROM milestone_events e
                     INNER JOIN watched_items w ON w.id = e.item_id
                     ORDER BY e.reached_at ASC, e.id ASC"
                );
                let mut stmt = tx.prepare(&sql)?;
                let mut rows = stmt.query([])?;
                while let Some(row) = rows.next()? {
                    let item_id: i64 = row.get(0)?;
                    let ev = parse_milestone_event(row, 1)?;
                    milestones_by_item.entry(item_id).or_default().push(ev);
                }
            }
            (Some(status), None) => {
                let sql = format!(
                    "SELECT e.item_id, {JOINED_MILESTONE_COLUMNS}
                     FROM milestone_events e
                     INNER JOIN watched_items w ON w.id = e.item_id
                     WHERE w.tracking_status = ?1
                     ORDER BY e.reached_at ASC, e.id ASC"
                );
                let mut stmt = tx.prepare(&sql)?;
                let mut rows = stmt.query(params![status])?;
                while let Some(row) = rows.next()? {
                    let item_id: i64 = row.get(0)?;
                    let ev = parse_milestone_event(row, 1)?;
                    milestones_by_item.entry(item_id).or_default().push(ev);
                }
            }
            (None, Some(repo_filter)) => {
                let sql = format!(
                    "SELECT e.item_id, {JOINED_MILESTONE_COLUMNS}
                     FROM milestone_events e
                     INNER JOIN watched_items w ON w.id = e.item_id
                     WHERE w.repo = ?1 COLLATE NOCASE
                     ORDER BY e.reached_at ASC, e.id ASC"
                );
                let mut stmt = tx.prepare(&sql)?;
                let mut rows = stmt.query(params![repo_filter])?;
                while let Some(row) = rows.next()? {
                    let item_id: i64 = row.get(0)?;
                    let ev = parse_milestone_event(row, 1)?;
                    milestones_by_item.entry(item_id).or_default().push(ev);
                }
            }
            (Some(status), Some(repo_filter)) => {
                let sql = format!(
                    "SELECT e.item_id, {JOINED_MILESTONE_COLUMNS}
                     FROM milestone_events e
                     INNER JOIN watched_items w ON w.id = e.item_id
                     WHERE w.tracking_status = ?1 AND w.repo = ?2 COLLATE NOCASE
                     ORDER BY e.reached_at ASC, e.id ASC"
                );
                let mut stmt = tx.prepare(&sql)?;
                let mut rows = stmt.query(params![status, repo_filter])?;
                while let Some(row) = rows.next()? {
                    let item_id: i64 = row.get(0)?;
                    let ev = parse_milestone_event(row, 1)?;
                    milestones_by_item.entry(item_id).or_default().push(ev);
                }
            }
        }

        let records = items
            .into_iter()
            .map(|(item_id, item)| {
                let milestones = milestones_by_item.remove(&item_id).unwrap_or_default();
                (item, milestones)
            })
            .collect();

        Ok(records)
    }

    pub fn list_active_item_records(
        &self,
    ) -> Result<Vec<(WatchedItem, Vec<MilestoneEvent>)>, DbError> {
        self.list_item_records(ItemStatusFilter::Active, None)
    }

    pub fn remove_item(&self, repo: &str, number: u64) -> Result<bool, DbError> {
        let number_sql = u64_to_sql(number)?;
        let conn = self.lock()?;
        let deleted = conn.execute(
            "DELETE FROM watched_items WHERE repo = ?1 COLLATE NOCASE AND number = ?2",
            params![repo, number_sql],
        )?;
        Ok(deleted > 0)
    }

    pub fn record_milestone(
        &self,
        repo: &str,
        item_number: u64,
        milestone: &Milestone,
        is_baseline: bool,
        notify_enabled: bool,
        reached_at: DateTime<Utc>,
    ) -> Result<Option<MilestoneEvent>, DbError> {
        let item_number_sql = u64_to_sql(item_number)?;
        let delivery_status = if is_baseline {
            DeliveryStatus::SkippedBaseline
        } else if !notify_enabled {
            DeliveryStatus::SkippedDisabled
        } else {
            DeliveryStatus::Pending
        };
        let milestone_code = milestone.as_code();

        let mut conn = self.lock()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let item_id: i64 = tx.query_row(
            "SELECT id FROM watched_items WHERE repo = ?1 COLLATE NOCASE AND number = ?2",
            params![repo, item_number_sql],
            |row| row.get(0),
        )?;

        let inserted = tx.execute(
            "INSERT OR IGNORE INTO milestone_events (
                 item_id, milestone, is_baseline, reached_at,
                 delivery_status, delivery_attempts, next_attempt_at, last_error, delivered_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, 0, NULL, NULL, NULL)",
            params![
                item_id,
                milestone_code,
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
        let sql = format!(
            "SELECT {JOINED_MILESTONE_COLUMNS}
             FROM milestone_events e
             INNER JOIN watched_items w ON w.id = e.item_id
             WHERE e.id = ?1"
        );
        let event = {
            let mut stmt = tx.prepare(&sql)?;
            let mut rows = stmt.query(params![row_id])?;
            let row = rows.next()?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
            parse_milestone_event(row, 0)?
        };

        tx.commit()?;
        Ok(Some(event))
    }

    pub fn get_item_milestones(
        &self,
        repo: &str,
        item_number: u64,
    ) -> Result<Vec<MilestoneEvent>, DbError> {
        let item_number_sql = u64_to_sql(item_number)?;
        let conn = self.lock()?;
        let sql = format!(
            "SELECT {JOINED_MILESTONE_COLUMNS}
             FROM milestone_events e
             INNER JOIN watched_items w ON w.id = e.item_id
             WHERE w.repo = ?1 COLLATE NOCASE AND w.number = ?2
             ORDER BY e.reached_at ASC, e.id ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut rows = stmt.query(params![repo, item_number_sql])?;
        let mut events = Vec::new();
        while let Some(row) = rows.next()? {
            events.push(parse_milestone_event(row, 0)?);
        }
        Ok(events)
    }

    pub fn list_due_pending_events(
        &self,
        now: DateTime<Utc>,
    ) -> Result<Vec<(WatchedItem, MilestoneEvent)>, DbError> {
        let conn = self.lock()?;
        let sql = format!(
            "SELECT
                 w.repo, w.number, w.kind, w.title, w.html_url, w.state, w.base_ref,
                 w.merge_commit_sha, w.tracks_branches, w.tracking_status, w.etag,
                 w.added_at, w.updated_at,
                 {JOINED_MILESTONE_COLUMNS}
             FROM milestone_events e
             INNER JOIN watched_items w ON w.id = e.item_id
             WHERE e.delivery_status = 'pending'
               AND (e.next_attempt_at IS NULL OR e.next_attempt_at <= ?1)
             ORDER BY e.id ASC"
        );
        let mut stmt = conn.prepare(&sql)?;

        let now_sql = format_ts(now);
        let mut rows = stmt.query(params![now_sql])?;
        let mut due = Vec::new();
        while let Some(row) = rows.next()? {
            let item = parse_watched_item(row, 0)?;
            let event = parse_milestone_event(row, 13)?;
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

    pub fn get_branch_head(&self, repo: &str, branch: &str) -> Result<Option<BranchHead>, DbError> {
        let conn = self.lock()?;
        let raw: Option<(String, String, String, Option<String>, String)> = conn
            .query_row(
                "SELECT repo, branch, head_sha, etag, checked_at
                 FROM branch_heads
                 WHERE repo = ?1 COLLATE NOCASE AND branch = ?2",
                params![repo, branch],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .optional()?;

        match raw {
            Some((stored_repo, branch, head_sha, etag, checked_at_raw)) => {
                let checked_at = parse_ts(&checked_at_raw, "branch_heads.checked_at")?;
                Ok(Some(BranchHead {
                    repo: stored_repo,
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
            "INSERT INTO branch_heads (repo, branch, head_sha, etag, checked_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(repo, branch) DO UPDATE SET
                 head_sha = excluded.head_sha,
                 etag = excluded.etag,
                 checked_at = excluded.checked_at",
            params![
                head.repo,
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
                 w.repo,
                 w.number,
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
             INNER JOIN watched_items w ON w.id = e.item_id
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

    fn fetch_item_with_id(
        conn: &Connection,
        repo: &str,
        number: u64,
    ) -> Result<Option<(i64, WatchedItem)>, DbError> {
        let number_sql = u64_to_sql(number)?;
        let sql = format!(
            "SELECT id, {ITEM_COLUMNS}
             FROM watched_items
             WHERE repo = ?1 COLLATE NOCASE AND number = ?2"
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut rows = stmt.query(params![repo, number_sql])?;
        match rows.next()? {
            Some(row) => {
                let id: i64 = row.get(0)?;
                let item = parse_watched_item(row, 1)?;
                Ok(Some((id, item)))
            }
            None => Ok(None),
        }
    }

    fn fetch_milestones_by_item_id(
        conn: &Connection,
        item_id: i64,
    ) -> Result<Vec<MilestoneEvent>, DbError> {
        let sql = format!(
            "SELECT {JOINED_MILESTONE_COLUMNS}
             FROM milestone_events e
             INNER JOIN watched_items w ON w.id = e.item_id
             WHERE e.item_id = ?1
             ORDER BY e.reached_at ASC, e.id ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut rows = stmt.query(params![item_id])?;
        let mut events = Vec::new();
        while let Some(row) = rows.next()? {
            events.push(parse_milestone_event(row, 0)?);
        }
        Ok(events)
    }
}

fn watched_items_needs_v1_migration(tx: &Transaction<'_>) -> Result<bool, DbError> {
    let mut stmt = tx.prepare("PRAGMA table_info(watched_items)")?;
    let mut rows = stmt.query([])?;
    let mut saw_any_column = false;
    let mut has_repo_column = false;
    while let Some(row) = rows.next()? {
        saw_any_column = true;
        let col_name: String = row.get(1)?;
        if col_name.eq_ignore_ascii_case("repo") {
            has_repo_column = true;
        }
    }
    Ok(saw_any_column && !has_repo_column)
}

fn table_exists(tx: &Transaction<'_>, table_name: &str) -> Result<bool, DbError> {
    let exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
        params![table_name],
        |row| row.get(0),
    )?;
    Ok(exists)
}

struct V1MilestoneRow {
    id: i64,
    item_id: i64,
    milestone_code: String,
    is_baseline: i64,
    reached_at: String,
    delivery_status: String,
    delivery_attempts: i64,
    next_attempt_at: Option<String>,
    last_error: Option<String>,
    delivered_at: Option<String>,
}

fn migrate_v1_to_v2(tx: &Transaction<'_>) -> Result<(), DbError> {
    let has_milestone_events = table_exists(tx, "milestone_events")?;
    let has_branch_heads = table_exists(tx, "branch_heads")?;

    tx.execute_batch("ALTER TABLE watched_items RENAME TO watched_items_v1;")?;
    if has_milestone_events {
        tx.execute_batch("ALTER TABLE milestone_events RENAME TO milestone_events_v1;")?;
    }
    if has_branch_heads {
        tx.execute_batch("ALTER TABLE branch_heads RENAME TO branch_heads_v1;")?;
    }

    tx.execute_batch(SCHEMA_TABLES_SQL)?;

    tx.execute(
        "INSERT INTO watched_items (
             repo, number, kind, title, html_url, state, base_ref, merge_commit_sha,
             tracks_branches, tracking_status, etag, added_at, updated_at
         )
         SELECT
             ?1, number, kind, title, html_url, state, base_ref, merge_commit_sha,
             tracks_unstable, tracking_status, etag, added_at, updated_at
         FROM watched_items_v1
         ORDER BY added_at ASC, number ASC",
        params![DEFAULT_REPO],
    )?;

    if has_milestone_events {
        let v1_events = {
            let mut stmt = tx.prepare(
                "SELECT
                     e.id,
                     w.id,
                     e.milestone,
                     e.is_baseline,
                     e.reached_at,
                     e.delivery_status,
                     e.delivery_attempts,
                     e.next_attempt_at,
                     e.last_error,
                     e.delivered_at
                 FROM milestone_events_v1 e
                 INNER JOIN watched_items w
                     ON w.repo = ?1 COLLATE NOCASE AND w.number = e.item_number
                 ORDER BY e.id ASC",
            )?;
            let mut rows = stmt.query(params![DEFAULT_REPO])?;
            let mut out = Vec::new();
            while let Some(row) = rows.next()? {
                let raw_milestone: String = row.get(2)?;
                let parsed = Milestone::from_str(&raw_milestone)
                    .map_err(|e| DbError::Parse(e.to_string()))?;
                out.push(V1MilestoneRow {
                    id: row.get(0)?,
                    item_id: row.get(1)?,
                    milestone_code: parsed.as_code(),
                    is_baseline: row.get(3)?,
                    reached_at: row.get(4)?,
                    delivery_status: row.get(5)?,
                    delivery_attempts: row.get(6)?,
                    next_attempt_at: row.get(7)?,
                    last_error: row.get(8)?,
                    delivered_at: row.get(9)?,
                });
            }
            out
        };

        let mut insert_stmt = tx.prepare(
            "INSERT INTO milestone_events (
                 id, item_id, milestone, is_baseline, reached_at,
                 delivery_status, delivery_attempts, next_attempt_at, last_error, delivered_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        )?;
        for ev in v1_events {
            insert_stmt.execute(params![
                ev.id,
                ev.item_id,
                ev.milestone_code,
                ev.is_baseline,
                ev.reached_at,
                ev.delivery_status,
                ev.delivery_attempts,
                ev.next_attempt_at,
                ev.last_error,
                ev.delivered_at,
            ])?;
        }
    }

    if has_branch_heads {
        tx.execute(
            "INSERT INTO branch_heads (repo, branch, head_sha, etag, checked_at)
             SELECT ?1, branch, head_sha, etag, checked_at
             FROM branch_heads_v1",
            params![DEFAULT_REPO],
        )?;
    }

    if has_milestone_events {
        tx.execute_batch("DROP TABLE milestone_events_v1;")?;
    }
    tx.execute_batch("DROP TABLE watched_items_v1;")?;
    if has_branch_heads {
        tx.execute_batch("DROP TABLE branch_heads_v1;")?;
    }

    Ok(())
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
    let repo: String = row.get(offset)?;
    let number = i64_to_u64(row.get(offset + 1)?, "watched_items.number")?;
    let kind_raw: String = row.get(offset + 2)?;
    let title: String = row.get(offset + 3)?;
    let html_url: String = row.get(offset + 4)?;
    let state_raw: String = row.get(offset + 5)?;
    let base_ref: Option<String> = row.get(offset + 6)?;
    let merge_commit_sha: Option<String> = row.get(offset + 7)?;
    let tracks_branches_raw: i64 = row.get(offset + 8)?;
    let tracking_status_raw: String = row.get(offset + 9)?;
    let etag: Option<String> = row.get(offset + 10)?;
    let added_at_raw: String = row.get(offset + 11)?;
    let updated_at_raw: String = row.get(offset + 12)?;

    let kind = ItemKind::from_str(&kind_raw).map_err(|e| DbError::Parse(e.to_string()))?;
    let state = ItemState::from_str(&state_raw).map_err(|e| DbError::Parse(e.to_string()))?;
    let tracks_branches = sql_to_bool(tracks_branches_raw, "watched_items.tracks_branches")?;
    let tracking_status = TrackingStatus::from_str(&tracking_status_raw)
        .map_err(|e| DbError::Parse(e.to_string()))?;
    let added_at = parse_ts(&added_at_raw, "watched_items.added_at")?;
    let updated_at = parse_ts(&updated_at_raw, "watched_items.updated_at")?;

    Ok(WatchedItem {
        repo,
        number,
        kind,
        title,
        html_url,
        state,
        base_ref,
        merge_commit_sha,
        tracks_branches,
        tracking_status,
        etag,
        added_at,
        updated_at,
    })
}

fn parse_milestone_event(row: &Row<'_>, offset: usize) -> Result<MilestoneEvent, DbError> {
    let id: i64 = row.get(offset)?;
    let repo: String = row.get(offset + 1)?;
    let item_number = i64_to_u64(row.get(offset + 2)?, "watched_items.number")?;
    let milestone_raw: String = row.get(offset + 3)?;
    let is_baseline_raw: i64 = row.get(offset + 4)?;
    let reached_at_raw: String = row.get(offset + 5)?;
    let delivery_status_raw: String = row.get(offset + 6)?;
    let delivery_attempts_raw: i64 = row.get(offset + 7)?;
    let next_attempt_at_raw: Option<String> = row.get(offset + 8)?;
    let last_error: Option<String> = row.get(offset + 9)?;
    let delivered_at_raw: Option<String> = row.get(offset + 10)?;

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
        repo,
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
    let repo: String = row.get(1)?;
    let item_number = i64_to_u64(row.get(2)?, "watched_items.number")?;
    let kind_raw: String = row.get(3)?;
    let item_title: String = row.get(4)?;
    let html_url: String = row.get(5)?;
    let milestone_raw: String = row.get(6)?;
    let is_baseline_raw: i64 = row.get(7)?;
    let reached_at_raw: String = row.get(8)?;
    let delivery_status_raw: String = row.get(9)?;
    let delivered_at_raw: Option<String> = row.get(10)?;
    let last_error: Option<String> = row.get(11)?;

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
        repo,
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

    const HOME_MANAGER_REPO: &str = "nix-community/home-manager";
    const ACME_REPO: &str = "acme/webapp";

    fn ts(rfc3339: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(rfc3339)
            .expect("valid RFC3339 fixture")
            .with_timezone(&Utc)
    }

    fn sample_pr_in(
        repo: &str,
        number: u64,
        status: TrackingStatus,
        added_at: DateTime<Utc>,
    ) -> WatchedItem {
        WatchedItem {
            repo: repo.to_string(),
            number,
            kind: ItemKind::Pr,
            title: format!("{repo}: init at 1.0 (#{number})"),
            html_url: format!("https://github.com/{repo}/pull/{number}"),
            state: ItemState::Open,
            base_ref: Some("master".to_string()),
            merge_commit_sha: None,
            tracks_branches: true,
            tracking_status: status,
            etag: Some(format!("W/\"etag-{repo}-{number}\"")),
            added_at,
            updated_at: added_at,
        }
    }

    fn sample_issue_in(
        repo: &str,
        number: u64,
        status: TrackingStatus,
        added_at: DateTime<Utc>,
    ) -> WatchedItem {
        WatchedItem {
            repo: repo.to_string(),
            number,
            kind: ItemKind::Issue,
            title: format!("{repo}: broken build (#{number})"),
            html_url: format!("https://github.com/{repo}/issues/{number}"),
            state: ItemState::Open,
            base_ref: None,
            merge_commit_sha: None,
            tracks_branches: false,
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
        let item = sample_pr_in(DEFAULT_REPO, 351234, TrackingStatus::Active, t0);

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

        let reopened = Database::open(&db_path).unwrap();
        assert_eq!(reopened.get_item(DEFAULT_REPO, 351234).unwrap(), Some(item));
    }

    #[test]
    fn item_crud_and_upsert_preserves_original_added_at() {
        let db = Database::open_in_memory().unwrap();
        assert_eq!(db.get_item(DEFAULT_REPO, 351234).unwrap(), None);
        assert_eq!(db.get_item_records(DEFAULT_REPO, 351234).unwrap(), None);

        let original_added = ts("2026-05-01T12:00:00.987654321Z");
        let initial = sample_pr_in(DEFAULT_REPO, 351234, TrackingStatus::Active, original_added);

        assert!(db.upsert_item(&initial).unwrap());
        assert_eq!(
            db.get_item(DEFAULT_REPO, 351234).unwrap(),
            Some(initial.clone())
        );

        let later = original_added + Duration::minutes(15);
        let updated_input = WatchedItem {
            repo: DEFAULT_REPO.to_string(),
            number: 351234,
            kind: ItemKind::Pr,
            title: "foo: init at 1.0.1".to_string(),
            html_url: "https://github.com/NixOS/nixpkgs/pull/351234".to_string(),
            state: ItemState::Closed,
            base_ref: Some("release-26.05".to_string()),
            merge_commit_sha: Some("deadbeefcafebabe".to_string()),
            tracks_branches: false,
            tracking_status: TrackingStatus::Completed,
            etag: Some("W/\"etag-updated\"".to_string()),
            added_at: later + Duration::hours(5),
            updated_at: later,
        };

        assert!(!db.upsert_item(&updated_input).unwrap());

        let stored = db.get_item(DEFAULT_REPO, 351234).unwrap().unwrap();
        assert_eq!(stored.added_at, original_added);
        assert_eq!(stored.updated_at, later);
        assert_eq!(stored.title, "foo: init at 1.0.1");
        assert_eq!(stored.state, ItemState::Closed);
        assert_eq!(stored.base_ref.as_deref(), Some("release-26.05"));
        assert_eq!(stored.merge_commit_sha.as_deref(), Some("deadbeefcafebabe"));
        assert!(!stored.tracks_branches);
        assert_eq!(stored.tracking_status, TrackingStatus::Completed);
        assert_eq!(stored.etag.as_deref(), Some("W/\"etag-updated\""));
    }

    #[test]
    fn multi_repo_coexistence_case_insensitive_collation_and_scoped_cascade() {
        let db = Database::open_in_memory().unwrap();
        let t0 = ts("2026-05-01T10:00:00Z");

        // Same item number (#100) across two distinct repositories!
        let nixpkgs_100 = sample_pr_in("NixOS/nixpkgs", 100, TrackingStatus::Active, t0);
        let hm_100 = sample_pr_in(
            HOME_MANAGER_REPO,
            100,
            TrackingStatus::Active,
            t0 + Duration::seconds(1),
        );

        assert!(db.upsert_item(&nixpkgs_100).unwrap());
        assert!(db.upsert_item(&hm_100).unwrap());

        // Case-insensitive repo lookups via COLLATE NOCASE.
        assert_eq!(
            db.get_item("nixos/nixpkgs", 100).unwrap(),
            Some(nixpkgs_100.clone())
        );
        assert_eq!(
            db.get_item("NIX-COMMUNITY/HOME-MANAGER", 100).unwrap(),
            Some(hm_100.clone())
        );

        // Case-variant upsert updates existing row (returns false) and preserves stored repo casing.
        let mut case_variant_update = nixpkgs_100.clone();
        case_variant_update.repo = "nixos/nixpkgs".to_string();
        case_variant_update.title = "updated via lowercase repo".to_string();
        case_variant_update.updated_at = t0 + Duration::minutes(5);
        assert!(!db.upsert_item(&case_variant_update).unwrap());

        let fetched_nixpkgs = db.get_item("NIXOS/NIXPKGS", 100).unwrap().unwrap();
        assert_eq!(fetched_nixpkgs.repo, "NixOS/nixpkgs");
        assert_eq!(fetched_nixpkgs.title, "updated via lowercase repo");

        // Record milestones using mixed-case repo names; joined MilestoneEvent.repo uses stored canonical repo.
        let ev_nixpkgs = db
            .record_milestone(
                "nixos/nixpkgs",
                100,
                &Milestone::nixos_unstable(),
                false,
                true,
                t0 + Duration::minutes(10),
            )
            .unwrap()
            .unwrap();
        assert_eq!(ev_nixpkgs.repo, "NixOS/nixpkgs");
        assert_eq!(ev_nixpkgs.item_number, 100);

        let ev_hm = db
            .record_milestone(
                "NIX-COMMUNITY/HOME-MANAGER",
                100,
                &Milestone::PrMerged,
                false,
                true,
                t0 + Duration::minutes(11),
            )
            .unwrap()
            .unwrap();
        assert_eq!(ev_hm.repo, HOME_MANAGER_REPO);
        assert_eq!(ev_hm.item_number, 100);

        assert_eq!(
            db.get_item_milestones("nixos/nixpkgs", 100).unwrap(),
            vec![ev_nixpkgs.clone()]
        );
        assert_eq!(
            db.get_item_milestones(HOME_MANAGER_REPO, 100).unwrap(),
            vec![ev_hm.clone()]
        );

        // Removing nixos/nixpkgs#100 cascades ONLY nixpkgs#100 milestones, leaving home-manager#100 intact.
        assert!(db.remove_item("nixos/nixpkgs", 100).unwrap());
        assert!(!db.remove_item("NixOS/nixpkgs", 100).unwrap());
        assert_eq!(db.get_item("NixOS/nixpkgs", 100).unwrap(), None);
        assert!(
            db.get_item_milestones("NixOS/nixpkgs", 100)
                .unwrap()
                .is_empty()
        );

        let remaining_hm = db.get_item_records(HOME_MANAGER_REPO, 100).unwrap();
        assert_eq!(remaining_hm, Some((hm_100, vec![ev_hm.clone()])));

        let log_entries = db.list_events(10).unwrap();
        assert_eq!(log_entries.len(), 1);
        assert_eq!(log_entries[0].id, ev_hm.id);
        assert_eq!(log_entries[0].repo, HOME_MANAGER_REPO);
    }

    #[test]
    fn list_item_records_filters_by_status_and_repo_and_orders_by_added_at_desc_id_desc() {
        let db = Database::open_in_memory().unwrap();
        let t1 = ts("2026-05-01T08:00:00Z");
        let t2 = ts("2026-05-01T09:00:00Z");
        let t3 = ts("2026-05-01T10:00:00Z");

        // Insert in known id order:
        // id 1: nixpkgs#50 (Active, t1)
        // id 2: nixpkgs#100 (Active, t2)
        // id 3: home-manager#100 (Active, t2) -> shares added_at t2 AND number 100 with id 2, higher id sorts first!
        // id 4: acme/webapp#7 (Completed, t3)
        let item_1 = sample_issue_in(DEFAULT_REPO, 50, TrackingStatus::Active, t1);
        let item_2 = sample_pr_in(DEFAULT_REPO, 100, TrackingStatus::Active, t2);
        let item_3 = sample_pr_in(HOME_MANAGER_REPO, 100, TrackingStatus::Active, t2);
        let item_4 = sample_pr_in(ACME_REPO, 7, TrackingStatus::Completed, t3);

        for item in [&item_1, &item_2, &item_3, &item_4] {
            assert!(db.upsert_item(item).unwrap());
        }

        // Insert milestones out of chronological order on home-manager#100, plus a timestamp tie to test id ASC.
        let m_late = ts("2026-05-02T12:00:00Z");
        let m_early = ts("2026-05-02T10:00:00Z");

        let ev_late_first = db
            .record_milestone(
                HOME_MANAGER_REPO,
                100,
                &Milestone::branch("release-26.05"),
                false,
                true,
                m_late,
            )
            .unwrap()
            .unwrap();
        let ev_early = db
            .record_milestone(
                HOME_MANAGER_REPO,
                100,
                &Milestone::PrMerged,
                true,
                true,
                m_early,
            )
            .unwrap()
            .unwrap();
        let ev_late_second = db
            .record_milestone(
                HOME_MANAGER_REPO,
                100,
                &Milestone::branch("master"),
                false,
                false,
                m_late,
            )
            .unwrap()
            .unwrap();
        let ev_completed = db
            .record_milestone(
                ACME_REPO,
                7,
                &Milestone::branch("production"),
                false,
                true,
                m_late,
            )
            .unwrap()
            .unwrap();

        let active = db.list_active_item_records().unwrap();
        assert_eq!(
            active,
            db.list_item_records(ItemStatusFilter::Active, None)
                .unwrap()
        );
        let active_keys: Vec<(&str, u64)> = active
            .iter()
            .map(|(it, _)| (it.repo.as_str(), it.number))
            .collect();
        assert_eq!(
            active_keys,
            vec![
                (HOME_MANAGER_REPO, 100),
                (DEFAULT_REPO, 100),
                (DEFAULT_REPO, 50),
            ]
        );
        assert_eq!(active[0].1, vec![ev_early, ev_late_first, ev_late_second]);
        assert!(active[1].1.is_empty());
        assert_eq!(
            db.get_item_records(HOME_MANAGER_REPO, 100)
                .unwrap()
                .unwrap(),
            active[0]
        );

        // Filter by repo (case-insensitive) + status.
        let nixpkgs_active = db
            .list_item_records(ItemStatusFilter::Active, Some("nixos/nixpkgs"))
            .unwrap();
        let nixpkgs_numbers: Vec<u64> = nixpkgs_active.iter().map(|(it, _)| it.number).collect();
        assert_eq!(nixpkgs_numbers, vec![100, 50]);

        let acme_all = db
            .list_item_records(ItemStatusFilter::All, Some("ACME/WEBAPP"))
            .unwrap();
        assert_eq!(acme_all, vec![(item_4.clone(), vec![ev_completed.clone()])]);

        let acme_active = db
            .list_item_records(ItemStatusFilter::Active, Some(ACME_REPO))
            .unwrap();
        assert!(acme_active.is_empty());

        let completed = db
            .list_item_records(ItemStatusFilter::Completed, None)
            .unwrap();
        assert_eq!(completed, vec![(item_4, vec![ev_completed])]);

        let all = db.list_item_records(ItemStatusFilter::All, None).unwrap();
        let all_keys: Vec<(&str, u64)> = all
            .iter()
            .map(|(it, _)| (it.repo.as_str(), it.number))
            .collect();
        assert_eq!(
            all_keys,
            vec![
                (ACME_REPO, 7),
                (HOME_MANAGER_REPO, 100),
                (DEFAULT_REPO, 100),
                (DEFAULT_REPO, 50),
            ]
        );
    }

    #[test]
    fn dynamic_branch_milestones_deduplication_and_delivery_status_precedence() {
        let db = Database::open_in_memory().unwrap();
        let t0 = ts("2026-05-01T10:00:00Z");

        assert!(
            db.upsert_item(&sample_pr_in(ACME_REPO, 42, TrackingStatus::Active, t0))
                .unwrap()
        );

        // 1. is_baseline = true, notify_enabled = true -> SkippedBaseline
        let baseline_enabled = db
            .record_milestone(ACME_REPO, 42, &Milestone::PrMerged, true, true, t0)
            .unwrap()
            .unwrap();
        assert!(baseline_enabled.is_baseline);
        assert_eq!(
            baseline_enabled.delivery_status,
            DeliveryStatus::SkippedBaseline
        );

        // 2. is_baseline = true, notify_enabled = false -> SkippedBaseline (baseline takes precedence)
        let baseline_disabled = db
            .record_milestone(
                ACME_REPO,
                42,
                &Milestone::branch("staging"),
                true,
                false,
                t0 + Duration::minutes(1),
            )
            .unwrap()
            .unwrap();
        assert!(baseline_disabled.is_baseline);
        assert_eq!(
            baseline_disabled.delivery_status,
            DeliveryStatus::SkippedBaseline
        );

        // 3. is_baseline = false, notify_enabled = false -> SkippedDisabled
        let muted = db
            .record_milestone(
                ACME_REPO,
                42,
                &Milestone::branch("canary"),
                false,
                false,
                t0 + Duration::minutes(2),
            )
            .unwrap()
            .unwrap();
        assert!(!muted.is_baseline);
        assert_eq!(muted.delivery_status, DeliveryStatus::SkippedDisabled);

        // 4. is_baseline = false, notify_enabled = true -> Pending (including slash branch names)
        let active_branch = db
            .record_milestone(
                ACME_REPO,
                42,
                &Milestone::branch("release/2.0"),
                false,
                true,
                t0 + Duration::minutes(3),
            )
            .unwrap()
            .unwrap();
        assert!(!active_branch.is_baseline);
        assert_eq!(active_branch.delivery_status, DeliveryStatus::Pending);
        assert_eq!(active_branch.milestone, Milestone::branch("release/2.0"));

        // Duplicate milestone on same item is ignored via INSERT OR IGNORE.
        let dup = db
            .record_milestone(
                "ACME/WEBAPP",
                42,
                &Milestone::branch("release/2.0"),
                false,
                false,
                t0 + Duration::minutes(10),
            )
            .unwrap();
        assert_eq!(dup, None);

        let all_milestones = db.get_item_milestones(ACME_REPO, 42).unwrap();
        assert_eq!(
            all_milestones,
            vec![baseline_enabled, baseline_disabled, muted, active_branch]
        );

        // Recording a milestone for an unknown (repo, number) returns DbError::Sqlite.
        let missing_err = db
            .record_milestone(ACME_REPO, 999_999, &Milestone::IssueClosed, false, true, t0)
            .unwrap_err();
        assert!(matches!(missing_err, DbError::Sqlite(_)));
    }

    #[test]
    fn outbox_excludes_skipped_baseline_and_skipped_disabled_and_handles_retries() {
        let db = Database::open_in_memory().unwrap();
        let t0 = ts("2026-05-01T10:00:00.000000500Z");
        let item = sample_pr_in(DEFAULT_REPO, 4242, TrackingStatus::Active, t0);
        assert!(db.upsert_item(&item).unwrap());

        // Baseline event -> SkippedBaseline (must not enter pending outbox).
        db.record_milestone(DEFAULT_REPO, 4242, &Milestone::PrMerged, true, true, t0)
            .unwrap();

        // Disabled event -> SkippedDisabled (must not enter pending outbox).
        db.record_milestone(
            DEFAULT_REPO,
            4242,
            &Milestone::nixpkgs_unstable(),
            false,
            false,
            t0 + Duration::seconds(5),
        )
        .unwrap();

        // Two enabled non-baseline events -> Pending.
        let ev1 = db
            .record_milestone(
                DEFAULT_REPO,
                4242,
                &Milestone::nixos_unstable(),
                false,
                true,
                t0 + Duration::seconds(10),
            )
            .unwrap()
            .unwrap();
        let ev2 = db
            .record_milestone(
                DEFAULT_REPO,
                4242,
                &Milestone::branch("production"),
                false,
                true,
                t0 + Duration::seconds(20),
            )
            .unwrap()
            .unwrap();

        let due_initial = db.list_due_pending_events(t0).unwrap();
        assert_eq!(
            due_initial,
            vec![(item.clone(), ev1.clone()), (item.clone(), ev2.clone())]
        );

        let retry_at_1 = t0 + Duration::seconds(60);
        let attempts_1 = db
            .mark_event_retry(ev1.id, retry_at_1, "Discord HTTP 429")
            .unwrap();
        assert_eq!(attempts_1, 1);

        let just_before = retry_at_1 - Duration::nanoseconds(1);
        let due_before = db.list_due_pending_events(just_before).unwrap();
        assert_eq!(due_before.len(), 1);
        assert_eq!(due_before[0].1.id, ev2.id);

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

        let retry_at_2 = t0 + Duration::seconds(180);
        let attempts_2 = db
            .mark_event_retry(ev1.id, retry_at_2, "Discord HTTP 503")
            .unwrap();
        assert_eq!(attempts_2, 2);

        let delivered_at = retry_at_2 + Duration::seconds(5);
        db.mark_event_delivered(ev1.id, delivered_at).unwrap();
        db.mark_event_delivered(ev2.id, delivered_at).unwrap();

        assert!(
            db.list_due_pending_events(delivered_at + Duration::hours(1))
                .unwrap()
                .is_empty()
        );

        let milestones = db.get_item_milestones(DEFAULT_REPO, 4242).unwrap();
        assert_eq!(milestones.len(), 4);
        assert_eq!(
            milestones[0].delivery_status,
            DeliveryStatus::SkippedBaseline
        );
        assert_eq!(
            milestones[1].delivery_status,
            DeliveryStatus::SkippedDisabled
        );
        let delivered_ev1 = milestones.iter().find(|m| m.id == ev1.id).unwrap();
        assert_eq!(delivered_ev1.delivery_status, DeliveryStatus::Delivered);
        assert_eq!(delivered_ev1.delivered_at, Some(delivered_at));
        assert_eq!(delivered_ev1.next_attempt_at, None);
        assert_eq!(delivered_ev1.last_error, None);
        assert_eq!(delivered_ev1.delivery_attempts, 3);
    }

    #[test]
    fn branch_head_multi_repo_crud_and_case_insensitive_repo() {
        let db = Database::open_in_memory().unwrap();
        assert_eq!(
            db.get_branch_head(DEFAULT_REPO, "nixpkgs-unstable")
                .unwrap(),
            None
        );

        let t0 = ts("2026-05-01T10:00:00Z");
        let nixpkgs_main = BranchHead {
            repo: DEFAULT_REPO.to_string(),
            branch: "main".to_string(),
            head_sha: "1111111111111111111111111111111111111111".to_string(),
            etag: Some("W/\"ref-1\"".to_string()),
            checked_at: t0,
        };
        let acme_main = BranchHead {
            repo: ACME_REPO.to_string(),
            branch: "main".to_string(),
            head_sha: "2222222222222222222222222222222222222222".to_string(),
            etag: None,
            checked_at: t0 + Duration::seconds(5),
        };
        let acme_slash = BranchHead {
            repo: ACME_REPO.to_string(),
            branch: "release/2.0".to_string(),
            head_sha: "3333333333333333333333333333333333333333".to_string(),
            etag: Some("W/\"ref-slash\"".to_string()),
            checked_at: t0 + Duration::seconds(10),
        };

        db.upsert_branch_head(&nixpkgs_main).unwrap();
        db.upsert_branch_head(&acme_main).unwrap();
        db.upsert_branch_head(&acme_slash).unwrap();

        // Same branch name "main" across two repos coexists cleanly.
        assert_eq!(
            db.get_branch_head("nixos/nixpkgs", "main").unwrap(),
            Some(nixpkgs_main.clone())
        );
        assert_eq!(
            db.get_branch_head("ACME/WEBAPP", "main").unwrap(),
            Some(acme_main)
        );
        assert_eq!(
            db.get_branch_head(ACME_REPO, "release/2.0").unwrap(),
            Some(acme_slash)
        );
        // Branch names remain case-sensitive even though repo is case-insensitive.
        assert_eq!(db.get_branch_head(ACME_REPO, "MAIN").unwrap(), None);

        // Case-variant upsert updates existing (repo, branch) row in place.
        let acme_main_v2 = BranchHead {
            repo: "ACME/WEBAPP".to_string(),
            branch: "main".to_string(),
            head_sha: "4444444444444444444444444444444444444444".to_string(),
            etag: Some("W/\"ref-2\"".to_string()),
            checked_at: t0 + Duration::minutes(5),
        };
        db.upsert_branch_head(&acme_main_v2).unwrap();

        let fetched = db.get_branch_head(ACME_REPO, "main").unwrap().unwrap();
        assert_eq!(fetched.repo, ACME_REPO);
        assert_eq!(fetched.head_sha, "4444444444444444444444444444444444444444");
        assert_eq!(fetched.etag.as_deref(), Some("W/\"ref-2\""));
        assert_eq!(
            db.get_branch_head(DEFAULT_REPO, "main").unwrap(),
            Some(nixpkgs_main)
        );
    }

    #[test]
    fn list_events_orders_by_reached_at_desc_then_id_desc_and_honors_limit() {
        let db = Database::open_in_memory().unwrap();
        let t0 = ts("2026-05-01T10:00:00.000000001Z");
        let t1 = ts("2026-05-01T10:00:00.000000002Z");
        let t2 = ts("2026-05-01T11:00:00.000000000Z");

        let pr = sample_pr_in(DEFAULT_REPO, 500, TrackingStatus::Active, t0);
        let issue = sample_issue_in(HOME_MANAGER_REPO, 500, TrackingStatus::Completed, t0);
        assert!(db.upsert_item(&pr).unwrap());
        assert!(db.upsert_item(&issue).unwrap());

        let ev_oldest = db
            .record_milestone(DEFAULT_REPO, 500, &Milestone::PrMerged, true, true, t0)
            .unwrap()
            .unwrap();
        let ev_mid_1 = db
            .record_milestone(
                DEFAULT_REPO,
                500,
                &Milestone::nixpkgs_unstable(),
                false,
                false,
                t1,
            )
            .unwrap()
            .unwrap();
        let ev_mid_2 = db
            .record_milestone(
                HOME_MANAGER_REPO,
                500,
                &Milestone::IssueClosed,
                false,
                true,
                t1,
            )
            .unwrap()
            .unwrap();
        let ev_newest = db
            .record_milestone(
                DEFAULT_REPO,
                500,
                &Milestone::nixos_unstable(),
                false,
                true,
                t2,
            )
            .unwrap()
            .unwrap();

        let delivered_at = t2 + Duration::seconds(30);
        db.mark_event_delivered(ev_newest.id, delivered_at).unwrap();

        assert!(db.list_events(0).unwrap().is_empty());

        let top_two = db.list_events(2).unwrap();
        assert_eq!(top_two.len(), 2);
        assert_eq!(top_two[0].id, ev_newest.id);
        assert_eq!(top_two[0].repo, DEFAULT_REPO);
        assert_eq!(top_two[0].item_kind, ItemKind::Pr);
        assert_eq!(top_two[0].item_title, pr.title);
        assert_eq!(top_two[0].delivery_status, DeliveryStatus::Delivered);
        assert_eq!(top_two[0].delivered_at, Some(delivered_at));

        assert_eq!(top_two[1].id, ev_mid_2.id);
        assert_eq!(top_two[1].repo, HOME_MANAGER_REPO);
        assert_eq!(top_two[1].item_kind, ItemKind::Issue);
        assert_eq!(top_two[1].item_title, issue.title);

        let all = db.list_events(10).unwrap();
        let ids: Vec<i64> = all.iter().map(|e| e.id).collect();
        assert_eq!(
            ids,
            vec![ev_newest.id, ev_mid_2.id, ev_mid_1.id, ev_oldest.id]
        );
        assert_eq!(all[2].delivery_status, DeliveryStatus::SkippedDisabled);
    }

    #[test]
    fn migrates_v1_database_in_place_to_v2_atomically() {
        const V1_SCHEMA_SQL: &str = "
        CREATE TABLE watched_items (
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
        CREATE INDEX idx_watched_items_status_added
            ON watched_items(tracking_status, added_at DESC, number DESC);

        CREATE TABLE milestone_events (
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
        CREATE INDEX idx_milestone_events_item_order
            ON milestone_events(item_number, reached_at ASC, id ASC);
        CREATE INDEX idx_milestone_events_outbox
            ON milestone_events(delivery_status, next_attempt_at, id ASC);
        CREATE INDEX idx_milestone_events_log_order
            ON milestone_events(reached_at DESC, id DESC);

        CREATE TABLE branch_heads (
            branch TEXT PRIMARY KEY,
            head_sha TEXT NOT NULL,
            etag TEXT,
            checked_at TEXT NOT NULL
        );
        ";

        let dir = tempdir().unwrap();
        let db_path = dir.path().join("legacy_v1.db");

        let t0 = ts("2026-04-01T10:00:00.000000000Z");
        let t1 = ts("2026-04-01T11:00:00.000000000Z");
        let t2 = ts("2026-04-01T12:00:00.000000000Z");

        {
            let raw = Connection::open(&db_path).unwrap();
            raw.execute_batch("PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON;")
                .unwrap();
            raw.execute_batch(V1_SCHEMA_SQL).unwrap();

            raw.execute(
                "INSERT INTO watched_items (
                     number, kind, title, html_url, state, base_ref, merge_commit_sha,
                     tracks_unstable, tracking_status, etag, added_at, updated_at
                 ) VALUES (
                     351234, 'pr', 'hello: 2.12 -> 2.12.1',
                     'https://github.com/NixOS/nixpkgs/pull/351234', 'closed', 'master',
                     'deadbeef1234', 1, 'active', 'W/\"v1-pr\"', ?1, ?2
                 )",
                params![format_ts(t0), format_ts(t1)],
            )
            .unwrap();

            raw.execute(
                "INSERT INTO watched_items (
                     number, kind, title, html_url, state, base_ref, merge_commit_sha,
                     tracks_unstable, tracking_status, etag, added_at, updated_at
                 ) VALUES (
                     351235, 'issue', 'broken build on aarch64',
                     'https://github.com/NixOS/nixpkgs/issues/351235', 'closed', NULL,
                     NULL, 0, 'completed', NULL, ?1, ?2
                 )",
                params![format_ts(t0), format_ts(t2)],
            )
            .unwrap();

            raw.execute(
                "INSERT INTO milestone_events (
                     id, item_number, milestone, is_baseline, reached_at,
                     delivery_status, delivery_attempts, next_attempt_at, last_error, delivered_at
                 ) VALUES
                 (10, 351234, 'pr_merged', 1, ?1, 'skipped_baseline', 0, NULL, NULL, NULL),
                 (11, 351234, 'pr_nixpkgs_unstable', 0, ?2, 'delivered', 1, NULL, NULL, ?2),
                 (12, 351234, 'pr_nixos_unstable', 0, ?3, 'pending', 2, ?3, 'HTTP 502', NULL),
                 (13, 351235, 'issue_closed', 0, ?3, 'delivered', 1, NULL, NULL, ?3)",
                params![format_ts(t0), format_ts(t1), format_ts(t2)],
            )
            .unwrap();

            raw.execute(
                "INSERT INTO branch_heads (branch, head_sha, etag, checked_at)
                 VALUES ('nixpkgs-unstable', 'aaaa1111', 'W/\"bh1\"', ?1),
                        ('nixos-unstable', 'bbbb2222', NULL, ?2)",
                params![format_ts(t1), format_ts(t2)],
            )
            .unwrap();
        }

        // Open with v2 Database: should migrate v1 -> v2 automatically!
        let db = Database::open(&db_path).unwrap();

        // Verify no _v1 tables remain and v2 indexes are attached.
        {
            let conn = db.lock().unwrap();
            let leftover_v1: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE name LIKE '%_v1'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(leftover_v1, 0);

            let v2_index_count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name IN (
                         'idx_watched_items_status_added',
                         'idx_watched_items_repo_added',
                         'idx_milestone_events_item_order',
                         'idx_milestone_events_outbox',
                         'idx_milestone_events_log_order'
                     )",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(v2_index_count, 5);
        }

        // Verify migrated PR and its canonicalized branch:* milestones.
        let (pr, pr_milestones) = db
            .get_item_records("nixos/nixpkgs", 351234)
            .unwrap()
            .expect("migrated PR exists");
        assert_eq!(pr.repo, DEFAULT_REPO);
        assert!(pr.tracks_branches);
        assert_eq!(pr.merge_commit_sha.as_deref(), Some("deadbeef1234"));
        assert_eq!(pr_milestones.len(), 3);

        assert_eq!(pr_milestones[0].id, 10);
        assert_eq!(pr_milestones[0].repo, DEFAULT_REPO);
        assert_eq!(pr_milestones[0].milestone, Milestone::PrMerged);
        assert_eq!(
            pr_milestones[0].delivery_status,
            DeliveryStatus::SkippedBaseline
        );

        assert_eq!(pr_milestones[1].id, 11);
        assert_eq!(pr_milestones[1].milestone, Milestone::nixpkgs_unstable());
        assert_eq!(
            pr_milestones[1].milestone.as_code(),
            "branch:nixpkgs-unstable"
        );
        assert_eq!(pr_milestones[1].delivery_status, DeliveryStatus::Delivered);
        assert_eq!(pr_milestones[1].delivered_at, Some(t1));

        assert_eq!(pr_milestones[2].id, 12);
        assert_eq!(pr_milestones[2].milestone, Milestone::nixos_unstable());
        assert_eq!(
            pr_milestones[2].milestone.as_code(),
            "branch:nixos-unstable"
        );
        assert_eq!(pr_milestones[2].delivery_status, DeliveryStatus::Pending);
        assert_eq!(pr_milestones[2].delivery_attempts, 2);
        assert_eq!(pr_milestones[2].last_error.as_deref(), Some("HTTP 502"));

        // Verify migrated issue.
        let issue = db.get_item(DEFAULT_REPO, 351235).unwrap().unwrap();
        assert!(!issue.tracks_branches);
        assert_eq!(issue.tracking_status, TrackingStatus::Completed);

        // Verify migrated branch_heads.
        let bh = db
            .get_branch_head("nixos/nixpkgs", "nixpkgs-unstable")
            .unwrap()
            .unwrap();
        assert_eq!(bh.repo, DEFAULT_REPO);
        assert_eq!(bh.head_sha, "aaaa1111");

        // Verify new multi-repo item with colliding number 351234 and skipped_disabled works!
        let hm_same_num = sample_pr_in(HOME_MANAGER_REPO, 351234, TrackingStatus::Active, t2);
        assert!(db.upsert_item(&hm_same_num).unwrap());
        let hm_muted = db
            .record_milestone(
                HOME_MANAGER_REPO,
                351234,
                &Milestone::branch("release-26.05"),
                false,
                false,
                t2,
            )
            .unwrap()
            .unwrap();
        assert_eq!(hm_muted.delivery_status, DeliveryStatus::SkippedDisabled);

        // Verify foreign-key cascade works on migrated rows.
        assert!(db.remove_item(DEFAULT_REPO, 351235).unwrap());
        assert!(
            db.get_item_milestones(DEFAULT_REPO, 351235)
                .unwrap()
                .is_empty()
        );

        // Re-opening migrated database is a clean no-op.
        drop(db);
        let reopened = Database::open(&db_path).unwrap();
        assert_eq!(
            reopened.get_item(HOME_MANAGER_REPO, 351234).unwrap(),
            Some(hm_same_num)
        );
        assert!(reopened.get_item(DEFAULT_REPO, 351234).unwrap().is_some());
    }

    #[test]
    fn reports_parse_and_lock_poisoned_errors() {
        let db = Database::open_in_memory().unwrap();
        let bad_head = BranchHead {
            repo: DEFAULT_REPO.to_string(),
            branch: "nixos-unstable".to_string(),
            head_sha: "abc".to_string(),
            etag: None,
            checked_at: ts("2026-05-01T10:00:00Z"),
        };
        db.upsert_branch_head(&bad_head).unwrap();

        {
            let conn = db.lock().unwrap();
            conn.execute(
                "UPDATE branch_heads SET checked_at = 'not-a-timestamp' WHERE branch = 'nixos-unstable'",
                [],
            )
            .unwrap();
        }
        let err = db
            .get_branch_head(DEFAULT_REPO, "nixos-unstable")
            .unwrap_err();
        assert!(matches!(err, DbError::Parse(_)));

        let poisoned_clone = db.clone();
        let _ = std::thread::spawn(move || {
            let _guard = poisoned_clone.conn.lock().unwrap();
            panic!("intentional poison");
        })
        .join();

        let lock_err = db.get_item(DEFAULT_REPO, 1).unwrap_err();
        assert!(matches!(lock_err, DbError::LockPoisoned));
    }
}
