//! SQLite persistence layer (docs/07 §3).
//!
//! [`Storage`] owns a single `rusqlite::Connection`. `Connection` is `Send` but
//! not `Sync`, so [`Storage`] is `Send` and must be moved to (or wrapped in a
//! mutex shared by) the storage worker thread rather than shared by reference
//! across threads.
//!
//! Every query uses bound parameters. Schema migrations are tracked with
//! `PRAGMA user_version`.

use browser_common::MemoryUsage;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;

/// Current schema version stored in `PRAGMA user_version`.
pub const SCHEMA_VERSION: i32 = 1;

/// Schema v1: bookmarks, history + FTS5, downloads, cookies, site settings,
/// session tabs. Kept in one migration batch so it is applied atomically.
const SCHEMA_V1: &str = r#"
CREATE TABLE IF NOT EXISTS bookmarks (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    url         TEXT NOT NULL UNIQUE,
    title       TEXT NOT NULL,
    folder      TEXT NOT NULL DEFAULT '',
    tags        TEXT NOT NULL DEFAULT '',
    created_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_bookmarks_folder ON bookmarks(folder);

CREATE TABLE IF NOT EXISTS history (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    url             TEXT NOT NULL UNIQUE,
    title           TEXT NOT NULL DEFAULT '',
    visit_count     INTEGER NOT NULL DEFAULT 1,
    last_visited_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_history_last_visited ON history(last_visited_at DESC);

CREATE VIRTUAL TABLE IF NOT EXISTS history_fts USING fts5(
    url,
    title,
    content='history',
    content_rowid='id',
    tokenize='unicode61'
);

CREATE TRIGGER IF NOT EXISTS history_ai AFTER INSERT ON history BEGIN
    INSERT INTO history_fts(rowid, url, title) VALUES (new.id, new.url, new.title);
END;
CREATE TRIGGER IF NOT EXISTS history_ad AFTER DELETE ON history BEGIN
    INSERT INTO history_fts(history_fts, rowid, url, title)
    VALUES ('delete', old.id, old.url, old.title);
END;
CREATE TRIGGER IF NOT EXISTS history_au AFTER UPDATE ON history BEGIN
    INSERT INTO history_fts(history_fts, rowid, url, title)
    VALUES ('delete', old.id, old.url, old.title);
    INSERT INTO history_fts(rowid, url, title) VALUES (new.id, new.url, new.title);
END;

CREATE TABLE IF NOT EXISTS downloads (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    url             TEXT NOT NULL,
    file_path       TEXT NOT NULL,
    mime_type       TEXT NOT NULL DEFAULT '',
    total_bytes     INTEGER,
    received_bytes  INTEGER NOT NULL DEFAULT 0,
    status          TEXT NOT NULL,
    error_message   TEXT,
    started_at      INTEGER NOT NULL,
    finished_at     INTEGER
);
CREATE INDEX IF NOT EXISTS idx_downloads_started ON downloads(started_at DESC);

CREATE TABLE IF NOT EXISTS cookies (
    host        TEXT NOT NULL,
    path        TEXT NOT NULL,
    name        TEXT NOT NULL,
    value       TEXT NOT NULL,
    expires_at  INTEGER,
    secure      INTEGER NOT NULL DEFAULT 0,
    http_only   INTEGER NOT NULL DEFAULT 0,
    same_site   TEXT NOT NULL DEFAULT 'Lax',
    PRIMARY KEY (host, path, name)
);

CREATE TABLE IF NOT EXISTS site_settings (
    host                TEXT PRIMARY KEY,
    blocker_enabled     INTEGER,
    js_enabled          INTEGER,
    zoom_level          REAL NOT NULL DEFAULT 1.0,
    updated_at          INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS session_tabs (
    position            INTEGER PRIMARY KEY,
    url                 TEXT NOT NULL,
    title               TEXT NOT NULL DEFAULT '',
    pinned              INTEGER NOT NULL DEFAULT 0,
    is_active           INTEGER NOT NULL DEFAULT 0,
    scroll_x            REAL NOT NULL DEFAULT 0.0,
    scroll_y            REAL NOT NULL DEFAULT 0.0,
    zoom_level          REAL NOT NULL DEFAULT 1.0,
    history_json        TEXT NOT NULL DEFAULT '[]',
    form_drafts_json    TEXT NOT NULL DEFAULT '[]',
    updated_at          INTEGER NOT NULL
);
"#;

/// Storage / configuration persistence failure.
#[derive(Debug, Error)]
pub enum StorageError {
    /// SQLite failure.
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    /// Filesystem failure (directory creation, permissions).
    #[error("storage i/o error: {0}")]
    Io(#[from] std::io::Error),
    /// Database schema was created by a newer version of the browser.
    #[error("unsupported schema version {found} (this build supports up to {supported})")]
    UnsupportedSchema {
        /// Version found in `PRAGMA user_version`.
        found: i32,
        /// Highest version understood by this build.
        supported: i32,
    },
}

/// Current Unix time in whole seconds (0 if the clock is before the epoch).
pub(crate) fn unix_now() -> i64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(duration) => i64::try_from(duration.as_secs()).unwrap_or(i64::MAX),
        Err(_) => 0,
    }
}

fn sql_limit(limit: usize) -> i64 {
    i64::try_from(limit).unwrap_or(i64::MAX)
}

fn escape_like(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    for ch in input.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn contains_pattern(query: &str) -> String {
    format!("%{}%", escape_like(query))
}

fn prefix_pattern(query: &str) -> String {
    format!("{}%", escape_like(query))
}

/// Split a user query into alphanumeric tokens and build a safe FTS5 query
/// where each token is quoted and joined with `AND`. Returns `None` when the
/// query contains no tokens.
fn fts_query(query: &str) -> Option<String> {
    let tokens: Vec<String> = query
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|token| !token.is_empty())
        .map(|token| format!("\"{token}\""))
        .collect();
    if tokens.is_empty() {
        None
    } else {
        Some(tokens.join(" AND "))
    }
}

fn parse_tags(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|tag| !tag.is_empty())
        .map(str::to_string)
        .collect()
}

fn format_tags(tags: &[String]) -> String {
    tags.iter()
        .map(|tag| tag.trim())
        .filter(|tag| !tag.is_empty())
        .collect::<Vec<_>>()
        .join(",")
}

fn cookie_domain_matches(cookie_host: &str, request_host: &str) -> bool {
    let domain = cookie_host
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase();
    if domain.is_empty() {
        return false;
    }
    let request = request_host
        .trim()
        .trim_end_matches('.')
        .to_ascii_lowercase();
    request == domain || request.ends_with(&format!(".{domain}"))
}

/// SQLite-backed browser storage.
pub struct Storage {
    conn: Connection,
    path: Option<PathBuf>,
}

impl Storage {
    /// Open (or create) the database at `path`, creating parent directories,
    /// tightening permissions to `0600` on Unix, applying pragmas and running
    /// migrations.
    pub fn open(path: &Path) -> Result<Self, StorageError> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        let mut conn = Connection::open(path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        }
        Self::initialize(&mut conn)?;
        Ok(Self {
            conn,
            path: Some(path.to_path_buf()),
        })
    }

    /// Open an ephemeral in-memory database (intended for tests).
    pub fn open_in_memory() -> Result<Self, StorageError> {
        let mut conn = Connection::open_in_memory()?;
        Self::initialize(&mut conn)?;
        Ok(Self { conn, path: None })
    }

    fn initialize(conn: &mut Connection) -> Result<(), StorageError> {
        // `PRAGMA journal_mode` returns a row, so query it instead of using
        // `execute_batch`; in-memory databases answer "memory" harmlessly.
        let _mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))?;
        conn.execute_batch(
            "PRAGMA foreign_keys = ON; PRAGMA synchronous = NORMAL; PRAGMA busy_timeout = 5000;",
        )?;
        Self::migrate(conn)
    }

    fn migrate(conn: &mut Connection) -> Result<(), StorageError> {
        let version: i32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if version > SCHEMA_VERSION {
            return Err(StorageError::UnsupportedSchema {
                found: version,
                supported: SCHEMA_VERSION,
            });
        }
        if version < SCHEMA_VERSION {
            let tx = conn.transaction()?;
            if version < 1 {
                tx.execute_batch(SCHEMA_V1)?;
            }
            tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            tx.commit()?;
        }
        Ok(())
    }

    /// Path of the database file, or `None` for in-memory storage.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Current schema version (`PRAGMA user_version`).
    pub fn schema_version(&self) -> Result<i32, StorageError> {
        Ok(self
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))?)
    }

    /// On-disk size of the database (main file plus WAL), or 0 in memory.
    pub fn estimated_bytes(&self) -> u64 {
        let Some(path) = &self.path else {
            return 0;
        };
        let main_size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        let mut wal = path.as_os_str().to_os_string();
        wal.push("-wal");
        let wal_size = std::fs::metadata(PathBuf::from(wal))
            .map(|m| m.len())
            .unwrap_or(0);
        main_size.saturating_add(wal_size)
    }

    // ---------------------------------------------------------------------
    // Bookmarks
    // ---------------------------------------------------------------------

    /// Insert a bookmark, or update the existing entry with the same URL.
    pub fn add_bookmark(
        &self,
        url: &str,
        title: &str,
        folder: &str,
        tags: &[String],
    ) -> Result<Bookmark, StorageError> {
        let now = unix_now();
        let tags = format_tags(tags);
        let mut stmt = self.conn.prepare_cached(
            "INSERT INTO bookmarks (url, title, folder, tags, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5)
             ON CONFLICT(url) DO UPDATE SET
                 title = excluded.title,
                 folder = excluded.folder,
                 tags = excluded.tags,
                 updated_at = excluded.updated_at",
        )?;
        stmt.execute(params![url, title, folder, tags, now])?;
        self.get_bookmark(url)?
            .ok_or(StorageError::Sqlite(rusqlite::Error::QueryReturnedNoRows))
    }

    /// Update an existing bookmark; `None` fields are left unchanged.
    /// Returns `false` when `url` is not bookmarked.
    pub fn update_bookmark(
        &self,
        url: &str,
        title: Option<&str>,
        folder: Option<&str>,
        tags: Option<&[String]>,
    ) -> Result<bool, StorageError> {
        let Some(existing) = self.get_bookmark(url)? else {
            return Ok(false);
        };
        let title = title.unwrap_or(&existing.title);
        let folder = folder.unwrap_or(&existing.folder);
        let tags = tags
            .map(format_tags)
            .unwrap_or_else(|| format_tags(&existing.tags));
        let mut stmt = self.conn.prepare_cached(
            "UPDATE bookmarks
             SET title = ?2, folder = ?3, tags = ?4, updated_at = ?5
             WHERE url = ?1",
        )?;
        let changed = stmt.execute(params![url, title, folder, tags, unix_now()])?;
        Ok(changed > 0)
    }

    /// Remove a bookmark by URL; returns whether a row was deleted.
    pub fn remove_bookmark(&self, url: &str) -> Result<bool, StorageError> {
        let mut stmt = self
            .conn
            .prepare_cached("DELETE FROM bookmarks WHERE url = ?1")?;
        let changed = stmt.execute(params![url])?;
        Ok(changed > 0)
    }

    /// Fetch a bookmark by URL.
    pub fn get_bookmark(&self, url: &str) -> Result<Option<Bookmark>, StorageError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, url, title, folder, tags, created_at, updated_at
             FROM bookmarks WHERE url = ?1",
        )?;
        Ok(stmt.query_row(params![url], row_to_bookmark).optional()?)
    }

    /// Whether `url` is bookmarked.
    pub fn is_bookmarked(&self, url: &str) -> Result<bool, StorageError> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT 1 FROM bookmarks WHERE url = ?1 LIMIT 1")?;
        let found: Option<i32> = stmt.query_row(params![url], |row| row.get(0)).optional()?;
        Ok(found.is_some())
    }

    /// List all bookmarks, most recently updated first.
    pub fn list_bookmarks(&self) -> Result<Vec<Bookmark>, StorageError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, url, title, folder, tags, created_at, updated_at
             FROM bookmarks
             ORDER BY updated_at DESC, id DESC",
        )?;
        let rows = stmt.query_map([], row_to_bookmark)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// List bookmarks in `folder`, most recently updated first.
    pub fn list_bookmarks_in_folder(&self, folder: &str) -> Result<Vec<Bookmark>, StorageError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, url, title, folder, tags, created_at, updated_at
             FROM bookmarks
             WHERE folder = ?1
             ORDER BY updated_at DESC, id DESC",
        )?;
        let rows = stmt.query_map(params![folder], row_to_bookmark)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Search bookmarks by URL/title/folder/tags substring, most recently
    /// updated first. An empty query lists all bookmarks.
    pub fn search_bookmarks(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<Bookmark>, StorageError> {
        let query = query.trim();
        if query.is_empty() {
            let mut bookmarks = self.list_bookmarks()?;
            bookmarks.truncate(limit);
            return Ok(bookmarks);
        }
        let pattern = contains_pattern(query);
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, url, title, folder, tags, created_at, updated_at
             FROM bookmarks
             WHERE url LIKE ?1 ESCAPE '\\'
                OR title LIKE ?1 ESCAPE '\\'
                OR folder LIKE ?1 ESCAPE '\\'
                OR tags LIKE ?1 ESCAPE '\\'
             ORDER BY
                CASE WHEN url LIKE ?1 ESCAPE '\\' THEN 0 ELSE 1 END,
                updated_at DESC, id DESC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![pattern, sql_limit(limit)], row_to_bookmark)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// All distinct tags across bookmarks, sorted.
    pub fn all_tags(&self) -> Result<Vec<String>, StorageError> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT tags FROM bookmarks WHERE tags <> ''")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        let mut tags = BTreeSet::new();
        for raw in rows {
            for tag in parse_tags(&raw?) {
                tags.insert(tag);
            }
        }
        Ok(tags.into_iter().collect())
    }

    // ---------------------------------------------------------------------
    // History
    // ---------------------------------------------------------------------

    /// Record a visit: increment `visit_count` and update the title when
    /// `title` is non-empty.
    pub fn record_visit(&self, url: &str, title: &str) -> Result<(), StorageError> {
        let now = unix_now();
        let mut stmt = self.conn.prepare_cached(
            "INSERT INTO history (url, title, visit_count, last_visited_at)
             VALUES (?1, ?2, 1, ?3)
             ON CONFLICT(url) DO UPDATE SET
                 title = CASE WHEN excluded.title <> '' THEN excluded.title ELSE history.title END,
                 visit_count = history.visit_count + 1,
                 last_visited_at = excluded.last_visited_at",
        )?;
        stmt.execute(params![url, title, now])?;
        Ok(())
    }

    /// Search history with FTS5. User input is tokenized into alphanumeric
    /// tokens and quoted; punctuation/FTS operators never reach MATCH syntax.
    /// An empty (or punctuation-only) query returns recent history.
    pub fn search_history(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<HistoryEntry>, StorageError> {
        let Some(fts) = fts_query(query) else {
            return self.list_recent_history(limit);
        };
        let mut stmt = self.conn.prepare_cached(
            "SELECT h.id, h.url, h.title, h.visit_count, h.last_visited_at
             FROM history_fts
             JOIN history h ON h.id = history_fts.rowid
             WHERE history_fts MATCH ?1
             ORDER BY h.last_visited_at DESC, h.id DESC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![fts, sql_limit(limit)], row_to_history)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Most recently visited history entries first.
    pub fn list_recent_history(&self, limit: usize) -> Result<Vec<HistoryEntry>, StorageError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, url, title, visit_count, last_visited_at
             FROM history
             ORDER BY last_visited_at DESC, id DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![sql_limit(limit)], row_to_history)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Delete a history entry by URL (the FTS trigger removes its index row).
    pub fn delete_history(&self, url: &str) -> Result<bool, StorageError> {
        let mut stmt = self
            .conn
            .prepare_cached("DELETE FROM history WHERE url = ?1")?;
        let changed = stmt.execute(params![url])?;
        Ok(changed > 0)
    }

    /// Remove all history entries.
    pub fn clear_history(&self) -> Result<(), StorageError> {
        let mut stmt = self.conn.prepare_cached("DELETE FROM history")?;
        stmt.execute([])?;
        Ok(())
    }

    /// Number of distinct URLs in history.
    pub fn history_count(&self) -> Result<i64, StorageError> {
        let mut stmt = self.conn.prepare_cached("SELECT COUNT(*) FROM history")?;
        Ok(stmt.query_row([], |row| row.get(0))?)
    }

    // ---------------------------------------------------------------------
    // Omnibox suggestions
    // ---------------------------------------------------------------------

    /// Merge bookmark and history suggestions, bookmarks first, deduplicated by
    /// URL, with prefix matches boosted over substring/FTS matches.
    pub fn suggest(&self, query: &str, limit: usize) -> Result<Vec<Suggestion>, StorageError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let query = query.trim();
        let mut suggestions = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();

        let bookmarks = if query.is_empty() {
            self.list_bookmarks()?
        } else {
            self.suggest_bookmarks(query, limit)?
        };
        for bookmark in bookmarks {
            if seen.insert(bookmark.url.clone()) {
                suggestions.push(Suggestion {
                    url: bookmark.url,
                    title: bookmark.title,
                    kind: SuggestionKind::Bookmark,
                });
                if suggestions.len() >= limit {
                    return Ok(suggestions);
                }
            }
        }

        let history = if query.is_empty() {
            self.list_recent_history(limit)?
        } else {
            self.suggest_history(query, limit)?
        };
        for entry in history {
            if suggestions.len() >= limit {
                break;
            }
            if seen.insert(entry.url.clone()) {
                suggestions.push(Suggestion {
                    url: entry.url,
                    title: entry.title,
                    kind: SuggestionKind::History,
                });
            }
        }
        Ok(suggestions)
    }

    fn suggest_bookmarks(&self, query: &str, limit: usize) -> Result<Vec<Bookmark>, StorageError> {
        let prefix = prefix_pattern(query);
        let contains = contains_pattern(query);
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, url, title, folder, tags, created_at, updated_at
             FROM bookmarks
             WHERE url LIKE ?1 ESCAPE '\\' OR title LIKE ?1 ESCAPE '\\'
                OR url LIKE ?2 ESCAPE '\\' OR title LIKE ?2 ESCAPE '\\'
             ORDER BY
                CASE WHEN url LIKE ?1 ESCAPE '\\' THEN 0
                     WHEN title LIKE ?1 ESCAPE '\\' THEN 1
                     WHEN url LIKE ?2 ESCAPE '\\' THEN 2
                     ELSE 3 END,
                updated_at DESC, id DESC
             LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![prefix, contains, sql_limit(limit)], row_to_bookmark)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    fn suggest_history(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<HistoryEntry>, StorageError> {
        let prefix = prefix_pattern(query);
        let mut results = Vec::new();
        let mut seen = HashSet::new();

        {
            let mut stmt = self.conn.prepare_cached(
                "SELECT id, url, title, visit_count, last_visited_at
                 FROM history
                 WHERE url LIKE ?1 ESCAPE '\\' OR title LIKE ?1 ESCAPE '\\'
                 ORDER BY
                    CASE WHEN url LIKE ?1 ESCAPE '\\' THEN 0 ELSE 1 END,
                    last_visited_at DESC, id DESC
                 LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![prefix, sql_limit(limit)], row_to_history)?;
            for entry in rows {
                let entry = entry?;
                if seen.insert(entry.url.clone()) {
                    results.push(entry);
                }
            }
        }

        if results.len() < limit && fts_query(query).is_some() {
            for entry in self.search_history(query, limit)? {
                if results.len() >= limit {
                    break;
                }
                if seen.insert(entry.url.clone()) {
                    results.push(entry);
                }
            }
        }
        results.truncate(limit);
        Ok(results)
    }

    // ---------------------------------------------------------------------
    // Downloads
    // ---------------------------------------------------------------------

    /// Insert a new in-progress download record and return its id.
    pub fn insert_download(
        &self,
        url: &str,
        file_path: &str,
        mime_type: &str,
        total_bytes: Option<u64>,
    ) -> Result<i64, StorageError> {
        let total = total_bytes.map(|value| i64::try_from(value).unwrap_or(i64::MAX));
        let mut stmt = self.conn.prepare_cached(
            "INSERT INTO downloads
                (url, file_path, mime_type, total_bytes, received_bytes, status, error_message, started_at, finished_at)
             VALUES (?1, ?2, ?3, ?4, 0, ?5, NULL, ?6, NULL)",
        )?;
        stmt.execute(params![
            url,
            file_path,
            mime_type,
            total,
            DownloadStatus::InProgress.as_str(),
            unix_now()
        ])?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Update received bytes and, when provided, total bytes. Returns whether
    /// the record exists.
    pub fn update_download_progress(
        &self,
        id: i64,
        received: u64,
        total: Option<u64>,
    ) -> Result<bool, StorageError> {
        let received = i64::try_from(received).unwrap_or(i64::MAX);
        let total = total.map(|value| i64::try_from(value).unwrap_or(i64::MAX));
        let mut stmt = self.conn.prepare_cached(
            "UPDATE downloads
             SET received_bytes = ?2, total_bytes = COALESCE(?3, total_bytes)
             WHERE id = ?1",
        )?;
        let changed = stmt.execute(params![id, received, total])?;
        Ok(changed > 0)
    }

    /// Mark a download finished with `status` and optional error message.
    pub fn finish_download(
        &self,
        id: i64,
        status: DownloadStatus,
        error: Option<&str>,
    ) -> Result<bool, StorageError> {
        let mut stmt = self.conn.prepare_cached(
            "UPDATE downloads
             SET status = ?2, error_message = ?3, finished_at = ?4
             WHERE id = ?1",
        )?;
        let changed = stmt.execute(params![id, status.as_str(), error, unix_now()])?;
        Ok(changed > 0)
    }

    /// Fetch a download by id.
    pub fn get_download(&self, id: i64) -> Result<Option<DownloadRecord>, StorageError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, url, file_path, mime_type, total_bytes, received_bytes,
                    status, error_message, started_at, finished_at
             FROM downloads WHERE id = ?1",
        )?;
        Ok(stmt.query_row(params![id], row_to_download).optional()?)
    }

    /// List downloads, newest first.
    pub fn list_downloads(&self, limit: usize) -> Result<Vec<DownloadRecord>, StorageError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, url, file_path, mime_type, total_bytes, received_bytes,
                    status, error_message, started_at, finished_at
             FROM downloads
             ORDER BY started_at DESC, id DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![sql_limit(limit)], row_to_download)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Delete a download record.
    pub fn delete_download(&self, id: i64) -> Result<bool, StorageError> {
        let mut stmt = self
            .conn
            .prepare_cached("DELETE FROM downloads WHERE id = ?1")?;
        let changed = stmt.execute(params![id])?;
        Ok(changed > 0)
    }

    // ---------------------------------------------------------------------
    // Cookies
    // ---------------------------------------------------------------------

    /// Insert or replace a persistent cookie keyed by `(host, path, name)`.
    pub fn upsert_cookie(&self, cookie: &CookieRecord) -> Result<(), StorageError> {
        let mut stmt = self.conn.prepare_cached(
            "INSERT INTO cookies (host, path, name, value, expires_at, secure, http_only, same_site)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(host, path, name) DO UPDATE SET
                 value = excluded.value,
                 expires_at = excluded.expires_at,
                 secure = excluded.secure,
                 http_only = excluded.http_only,
                 same_site = excluded.same_site",
        )?;
        stmt.execute(params![
            cookie.host,
            cookie.path,
            cookie.name,
            cookie.value,
            cookie.expires_at,
            cookie.secure,
            cookie.http_only,
            cookie.same_site
        ])?;
        Ok(())
    }

    /// Persist a batch of cookie upserts/deletions in a single SQLite transaction.
    ///
    /// Each item is `(record, is_delete)`.
    pub fn persist_cookies_batch(&self, ops: &[(CookieRecord, bool)]) -> Result<(), StorageError> {
        if ops.is_empty() {
            return Ok(());
        }
        let tx = self.conn.unchecked_transaction()?;
        {
            let mut upsert = tx.prepare_cached(
                "INSERT INTO cookies (host, path, name, value, expires_at, secure, http_only, same_site)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(host, path, name) DO UPDATE SET
                     value = excluded.value,
                     expires_at = excluded.expires_at,
                     secure = excluded.secure,
                     http_only = excluded.http_only,
                     same_site = excluded.same_site",
            )?;
            let mut del = tx.prepare_cached(
                "DELETE FROM cookies WHERE host = ?1 AND path = ?2 AND name = ?3",
            )?;
            for (cookie, is_delete) in ops {
                if *is_delete {
                    del.execute(params![cookie.host, cookie.path, cookie.name])?;
                } else {
                    upsert.execute(params![
                        cookie.host,
                        cookie.path,
                        cookie.name,
                        cookie.value,
                        cookie.expires_at,
                        cookie.secure,
                        cookie.http_only,
                        cookie.same_site
                    ])?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Cookies whose domain matches `host` (exact or subdomain suffix).
    /// Path matching is left to the network layer.
    pub fn cookies_for_host(&self, host: &str) -> Result<Vec<CookieRecord>, StorageError> {
        let normalized = host
            .trim()
            .trim_start_matches('.')
            .trim_end_matches('.')
            .to_ascii_lowercase();
        if normalized.is_empty() {
            return Ok(Vec::new());
        }
        let mut stmt = self.conn.prepare_cached(
            "SELECT host, path, name, value, expires_at, secure, http_only, same_site
             FROM cookies
             WHERE host = ?1",
        )?;
        let mut cookies: Vec<CookieRecord> = Vec::new();
        let mut seen: HashSet<(String, String, String)> = HashSet::new();
        let mut suffix = normalized.as_str();
        let mut steps = 0usize;
        while !suffix.is_empty() && steps < 16 {
            steps += 1;
            let dotted = format!(".{suffix}");
            for candidate in [suffix, dotted.as_str()] {
                let rows = stmt.query_map(params![candidate], row_to_cookie)?;
                for cookie in rows {
                    let cookie = cookie?;
                    if cookie_domain_matches(&cookie.host, &normalized)
                        && seen.insert((
                            cookie.host.clone(),
                            cookie.path.clone(),
                            cookie.name.clone(),
                        ))
                    {
                        cookies.push(cookie);
                    }
                }
            }
            match suffix.find('.') {
                Some(idx) => suffix = &suffix[idx + 1..],
                None => break,
            }
        }
        cookies.sort_by(|a, b| {
            b.host
                .trim_start_matches('.')
                .len()
                .cmp(&a.host.trim_start_matches('.').len())
                .then_with(|| b.path.len().cmp(&a.path.len()))
                .then_with(|| a.name.cmp(&b.name))
        });
        Ok(cookies)
    }

    /// Delete a single cookie; returns whether a row was removed.
    pub fn delete_cookie(&self, host: &str, path: &str, name: &str) -> Result<bool, StorageError> {
        let mut stmt = self
            .conn
            .prepare_cached("DELETE FROM cookies WHERE host = ?1 AND path = ?2 AND name = ?3")?;
        let changed = stmt.execute(params![host, path, name])?;
        Ok(changed > 0)
    }

    /// Remove all stored cookies.
    pub fn clear_cookies(&self) -> Result<(), StorageError> {
        let mut stmt = self.conn.prepare_cached("DELETE FROM cookies")?;
        stmt.execute([])?;
        Ok(())
    }

    /// Delete cookies whose expiry is at or before `now`; returns the count.
    pub fn purge_expired_cookies(&self, now: i64) -> Result<usize, StorageError> {
        let mut stmt = self.conn.prepare_cached(
            "DELETE FROM cookies WHERE expires_at IS NOT NULL AND expires_at <= ?1",
        )?;
        let changed = stmt.execute(params![now])?;
        Ok(changed)
    }

    // ---------------------------------------------------------------------
    // Site settings
    // ---------------------------------------------------------------------

    /// Fetch per-host settings.
    pub fn site_settings(&self, host: &str) -> Result<Option<SiteSettings>, StorageError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT host, blocker_enabled, js_enabled, zoom_level, updated_at
             FROM site_settings WHERE host = ?1",
        )?;
        Ok(stmt
            .query_row(params![host], row_to_site_settings)
            .optional()?)
    }

    /// Insert or replace per-host settings.
    pub fn upsert_site_settings(&self, settings: &SiteSettings) -> Result<(), StorageError> {
        let mut stmt = self.conn.prepare_cached(
            "INSERT INTO site_settings (host, blocker_enabled, js_enabled, zoom_level, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(host) DO UPDATE SET
                 blocker_enabled = excluded.blocker_enabled,
                 js_enabled = excluded.js_enabled,
                 zoom_level = excluded.zoom_level,
                 updated_at = excluded.updated_at",
        )?;
        stmt.execute(params![
            settings.host,
            settings.blocker_enabled,
            settings.js_enabled,
            settings.zoom_level,
            settings.updated_at
        ])?;
        Ok(())
    }

    /// Get existing settings or a default row (`zoom_level = 1.0`, overrides
    /// `None`) without writing it.
    pub fn get_or_default_site_settings(&self, host: &str) -> Result<SiteSettings, StorageError> {
        Ok(self.site_settings(host)?.unwrap_or_else(|| SiteSettings {
            host: host.to_string(),
            blocker_enabled: None,
            js_enabled: None,
            zoom_level: 1.0,
            updated_at: 0,
        }))
    }

    /// Set the blocker override for `host`, preserving other fields.
    pub fn set_blocker_enabled(
        &self,
        host: &str,
        enabled: Option<bool>,
    ) -> Result<SiteSettings, StorageError> {
        let mut settings = self.get_or_default_site_settings(host)?;
        settings.blocker_enabled = enabled;
        settings.updated_at = unix_now();
        self.upsert_site_settings(&settings)?;
        Ok(settings)
    }

    /// Set the JavaScript override for `host`, preserving other fields.
    pub fn set_js_enabled(
        &self,
        host: &str,
        enabled: Option<bool>,
    ) -> Result<SiteSettings, StorageError> {
        let mut settings = self.get_or_default_site_settings(host)?;
        settings.js_enabled = enabled;
        settings.updated_at = unix_now();
        self.upsert_site_settings(&settings)?;
        Ok(settings)
    }

    /// Set the zoom level for `host`, preserving other fields.
    pub fn set_zoom(&self, host: &str, zoom_level: f64) -> Result<SiteSettings, StorageError> {
        let mut settings = self.get_or_default_site_settings(host)?;
        settings.zoom_level = zoom_level;
        settings.updated_at = unix_now();
        self.upsert_site_settings(&settings)?;
        Ok(settings)
    }

    // ---------------------------------------------------------------------
    // Session tabs (Lazy Session Restore)
    // ---------------------------------------------------------------------

    /// Atomically replace the stored session with `tabs`.
    pub fn save_session(&self, tabs: &[SessionTabRecord]) -> Result<(), StorageError> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("DELETE FROM session_tabs", [])?;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO session_tabs
                    (position, url, title, pinned, is_active, scroll_x, scroll_y,
                     zoom_level, history_json, form_drafts_json, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            )?;
            for tab in tabs {
                let history_json = if tab.history_json.is_empty() {
                    "[]"
                } else {
                    tab.history_json.as_str()
                };
                let form_drafts_json = if tab.form_drafts_json.is_empty() {
                    "[]"
                } else {
                    tab.form_drafts_json.as_str()
                };
                stmt.execute(params![
                    tab.position,
                    tab.url,
                    tab.title,
                    tab.pinned,
                    tab.is_active,
                    tab.scroll_x,
                    tab.scroll_y,
                    tab.zoom_level,
                    history_json,
                    form_drafts_json,
                    tab.updated_at
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Load stored session tabs ordered by position.
    pub fn load_session(&self) -> Result<Vec<SessionTabRecord>, StorageError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT position, url, title, pinned, is_active, scroll_x, scroll_y,
                    zoom_level, history_json, form_drafts_json, updated_at
             FROM session_tabs
             ORDER BY position ASC",
        )?;
        let rows = stmt.query_map([], row_to_session_tab)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Delete all stored session tabs.
    pub fn clear_session(&self) -> Result<(), StorageError> {
        let mut stmt = self.conn.prepare_cached("DELETE FROM session_tabs")?;
        stmt.execute([])?;
        Ok(())
    }

    /// Delete every row from every user-data table in a single transaction.
    pub fn clear_all_data(&self) -> Result<(), StorageError> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute_batch(
            "DELETE FROM session_tabs;
             DELETE FROM site_settings;
             DELETE FROM cookies;
             DELETE FROM downloads;
             DELETE FROM history;
             DELETE FROM bookmarks;",
        )?;
        tx.commit()?;
        Ok(())
    }
}

impl MemoryUsage for Storage {
    fn estimated_bytes(&self) -> usize {
        usize::try_from(Storage::estimated_bytes(self)).unwrap_or(usize::MAX)
    }
}

// -------------------------------------------------------------------------
// Data types
// -------------------------------------------------------------------------

/// Bookmark entry; `tags` is stored as a comma-separated string.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bookmark {
    /// Row id.
    pub id: i64,
    /// Bookmarked URL (unique).
    pub url: String,
    /// Display title.
    pub title: String,
    /// Folder name (empty for the root folder).
    pub folder: String,
    /// Tags parsed from/to a comma-separated column.
    pub tags: Vec<String>,
    /// Creation time (Unix epoch seconds).
    pub created_at: i64,
    /// Last update time (Unix epoch seconds).
    pub updated_at: i64,
}

/// Browsing history entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    /// Row id.
    pub id: i64,
    /// Visited URL (unique).
    pub url: String,
    /// Most recent non-empty title.
    pub title: String,
    /// Number of visits.
    pub visit_count: i64,
    /// Last visit time (Unix epoch seconds).
    pub last_visited_at: i64,
}

/// Source of an omnibox suggestion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SuggestionKind {
    /// Matching bookmark.
    Bookmark,
    /// Matching history entry.
    History,
}

/// Omnibox completion candidate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Suggestion {
    /// Target URL.
    pub url: String,
    /// Display title.
    pub title: String,
    /// Whether this came from bookmarks or history.
    pub kind: SuggestionKind,
}

/// Lifecycle state of a download record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadStatus {
    /// Currently downloading.
    InProgress,
    /// Finished successfully.
    Completed,
    /// Cancelled by the user.
    Cancelled,
    /// Finished with an error.
    Failed,
}

impl DownloadStatus {
    /// Database string value.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InProgress => "in_progress",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
        }
    }

    /// Parse a database string value.
    pub fn from_db_str(value: &str) -> Option<Self> {
        match value {
            "in_progress" => Some(Self::InProgress),
            "completed" => Some(Self::Completed),
            "cancelled" => Some(Self::Cancelled),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

/// Persistent download record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadRecord {
    /// Row id.
    pub id: i64,
    /// Source URL.
    pub url: String,
    /// Destination path on disk.
    pub file_path: String,
    /// MIME type (empty when unknown).
    pub mime_type: String,
    /// Total expected bytes, if known.
    pub total_bytes: Option<i64>,
    /// Bytes received so far.
    pub received_bytes: i64,
    /// Current status.
    pub status: DownloadStatus,
    /// Failure/cancel reason, if any.
    pub error_message: Option<String>,
    /// Start time (Unix epoch seconds).
    pub started_at: i64,
    /// Completion time (Unix epoch seconds), if finished.
    pub finished_at: Option<i64>,
}

/// Persistent cookie keyed by `(host, path, name)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CookieRecord {
    /// Cookie domain/host.
    pub host: String,
    /// Cookie path.
    pub path: String,
    /// Cookie name.
    pub name: String,
    /// Cookie value.
    pub value: String,
    /// Expiry time (Unix epoch seconds), or `None` for a session cookie.
    pub expires_at: Option<i64>,
    /// Whether the cookie is HTTPS-only.
    pub secure: bool,
    /// Whether the cookie is hidden from scripts.
    pub http_only: bool,
    /// SameSite policy (`Strict`, `Lax`, `None`).
    pub same_site: String,
}

/// Per-host overrides and zoom level.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SiteSettings {
    /// Host/origin key.
    pub host: String,
    /// Blocker override; `None` follows the global configuration.
    pub blocker_enabled: Option<bool>,
    /// JavaScript override; `None` follows the global configuration.
    pub js_enabled: Option<bool>,
    /// Page zoom factor (default 1.0).
    pub zoom_level: f64,
    /// Last update time (Unix epoch seconds).
    pub updated_at: i64,
}

/// Persisted tab snapshot for lazy session restore.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionTabRecord {
    /// Tab-bar position (`0..N-1`).
    pub position: i32,
    /// Current URL.
    pub url: String,
    /// Page title.
    pub title: String,
    /// Whether the tab is pinned.
    pub pinned: bool,
    /// Whether this was the active tab.
    pub is_active: bool,
    /// Horizontal scroll offset.
    pub scroll_x: f64,
    /// Vertical scroll offset.
    pub scroll_y: f64,
    /// Zoom factor.
    pub zoom_level: f64,
    /// Serialized session history stack and index (default `"[]"`).
    pub history_json: String,
    /// Serialized non-password form drafts (default `"[]"`).
    pub form_drafts_json: String,
    /// Last update time (Unix epoch seconds).
    pub updated_at: i64,
}

// -------------------------------------------------------------------------
// Row mappers
// -------------------------------------------------------------------------

fn row_to_bookmark(row: &Row<'_>) -> rusqlite::Result<Bookmark> {
    let raw_tags: String = row.get(4)?;
    Ok(Bookmark {
        id: row.get(0)?,
        url: row.get(1)?,
        title: row.get(2)?,
        folder: row.get(3)?,
        tags: parse_tags(&raw_tags),
        created_at: row.get(5)?,
        updated_at: row.get(6)?,
    })
}

fn row_to_history(row: &Row<'_>) -> rusqlite::Result<HistoryEntry> {
    Ok(HistoryEntry {
        id: row.get(0)?,
        url: row.get(1)?,
        title: row.get(2)?,
        visit_count: row.get(3)?,
        last_visited_at: row.get(4)?,
    })
}

fn row_to_download(row: &Row<'_>) -> rusqlite::Result<DownloadRecord> {
    let status_text: String = row.get(6)?;
    let status = DownloadStatus::from_db_str(&status_text).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            6,
            rusqlite::types::Type::Text,
            format!("unknown download status: {status_text}").into(),
        )
    })?;
    Ok(DownloadRecord {
        id: row.get(0)?,
        url: row.get(1)?,
        file_path: row.get(2)?,
        mime_type: row.get(3)?,
        total_bytes: row.get(4)?,
        received_bytes: row.get(5)?,
        status,
        error_message: row.get(7)?,
        started_at: row.get(8)?,
        finished_at: row.get(9)?,
    })
}

fn row_to_cookie(row: &Row<'_>) -> rusqlite::Result<CookieRecord> {
    Ok(CookieRecord {
        host: row.get(0)?,
        path: row.get(1)?,
        name: row.get(2)?,
        value: row.get(3)?,
        expires_at: row.get(4)?,
        secure: row.get(5)?,
        http_only: row.get(6)?,
        same_site: row.get(7)?,
    })
}

fn row_to_site_settings(row: &Row<'_>) -> rusqlite::Result<SiteSettings> {
    Ok(SiteSettings {
        host: row.get(0)?,
        blocker_enabled: row.get(1)?,
        js_enabled: row.get(2)?,
        zoom_level: row.get(3)?,
        updated_at: row.get(4)?,
    })
}

fn row_to_session_tab(row: &Row<'_>) -> rusqlite::Result<SessionTabRecord> {
    Ok(SessionTabRecord {
        position: row.get(0)?,
        url: row.get(1)?,
        title: row.get(2)?,
        pinned: row.get(3)?,
        is_active: row.get(4)?,
        scroll_x: row.get(5)?,
        scroll_y: row.get(6)?,
        zoom_level: row.get(7)?,
        history_json: row.get(8)?,
        form_drafts_json: row.get(9)?,
        updated_at: row.get(10)?,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let dir = std::env::temp_dir().join(format!(
                "browser-storage-db-test-{label}-{}-{nanos}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn memory() -> Storage {
        Storage::open_in_memory().unwrap()
    }

    fn cookie(host: &str, path: &str, name: &str, value: &str) -> CookieRecord {
        CookieRecord {
            host: host.to_string(),
            path: path.to_string(),
            name: name.to_string(),
            value: value.to_string(),
            expires_at: None,
            secure: false,
            http_only: false,
            same_site: "Lax".to_string(),
        }
    }

    fn session_tab(position: i32, url: &str, title: &str) -> SessionTabRecord {
        SessionTabRecord {
            position,
            url: url.to_string(),
            title: title.to_string(),
            pinned: false,
            is_active: false,
            scroll_x: 0.0,
            scroll_y: 0.0,
            zoom_level: 1.0,
            history_json: "[]".to_string(),
            form_drafts_json: "[]".to_string(),
            updated_at: 1_700_000_000,
        }
    }

    #[test]
    fn schema_is_created_and_versioned() {
        let storage = memory();
        assert_eq!(storage.schema_version().unwrap(), SCHEMA_VERSION);
        let conn = Connection::open_in_memory().unwrap();
        drop(conn);
        assert!(storage.list_bookmarks().unwrap().is_empty());
        assert_eq!(storage.history_count().unwrap(), 0);
        assert!(storage.load_session().unwrap().is_empty());
        assert!(storage.estimated_bytes() == 0);
    }

    #[test]
    fn storage_is_send() {
        fn assert_send<T: Send>() {}
        assert_send::<Storage>();
    }

    #[test]
    fn reopen_existing_database_is_idempotent() {
        let dir = TempDir::new("reopen");
        let path = dir.path().join("nested").join("browser.sqlite3");
        {
            let storage = Storage::open(&path).unwrap();
            storage
                .add_bookmark("https://example.com/", "Example", "", &[])
                .unwrap();
            assert_eq!(storage.schema_version().unwrap(), SCHEMA_VERSION);
        }
        {
            let storage = Storage::open(&path).unwrap();
            assert_eq!(storage.schema_version().unwrap(), SCHEMA_VERSION);
            assert!(storage.is_bookmarked("https://example.com/").unwrap());
            assert_eq!(storage.list_bookmarks().unwrap().len(), 1);
        }
    }

    #[cfg(unix)]
    #[test]
    fn file_permissions_are_0600() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new("perms");
        let path = dir.path().join("browser.sqlite3");
        let storage = Storage::open(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(storage.path(), Some(path.as_path()));
        assert!(storage.estimated_bytes() > 0);
        assert!(MemoryUsage::estimated_bytes(&storage) > 0);
    }

    #[test]
    fn future_schema_version_is_rejected() {
        let dir = TempDir::new("future");
        let path = dir.path().join("browser.sqlite3");
        {
            let conn = Connection::open(&path).unwrap();
            conn.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
                .unwrap();
        }
        let result = Storage::open(&path);
        assert!(matches!(
            result,
            Err(StorageError::UnsupportedSchema { found, .. }) if found == SCHEMA_VERSION + 1
        ));
    }

    #[test]
    fn bookmarks_crud_and_search() {
        let storage = memory();
        assert!(!storage.is_bookmarked("https://rust-lang.org/").unwrap());

        let first = storage
            .add_bookmark(
                "https://rust-lang.org/",
                "Rust Programming Language",
                "dev",
                &["rust".to_string(), "lang".to_string()],
            )
            .unwrap();
        assert!(first.id > 0);
        assert_eq!(first.tags, vec!["rust", "lang"]);
        assert!(storage.is_bookmarked("https://rust-lang.org/").unwrap());

        // Upsert on URL updates title/folder/tags but keeps id/created_at.
        let updated = storage
            .add_bookmark(
                "https://rust-lang.org/",
                "Rust",
                "favorites",
                &["systems".to_string()],
            )
            .unwrap();
        assert_eq!(updated.id, first.id);
        assert_eq!(updated.created_at, first.created_at);
        assert_eq!(updated.title, "Rust");
        assert_eq!(updated.folder, "favorites");
        assert_eq!(updated.tags, vec!["systems"]);

        storage
            .add_bookmark("https://example.com/", "Example", "dev", &[])
            .unwrap();
        storage
            .add_bookmark("https://docs.rs/", "Docs", "dev", &["rust".to_string()])
            .unwrap();

        assert_eq!(storage.list_bookmarks().unwrap().len(), 3);
        assert_eq!(storage.list_bookmarks_in_folder("dev").unwrap().len(), 2);
        assert_eq!(storage.all_tags().unwrap(), vec!["rust", "systems"]);

        let found = storage.search_bookmarks("rust", 10).unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].url, "https://rust-lang.org/");
        assert_eq!(storage.search_bookmarks("favorites", 10).unwrap().len(), 1);
        let by_url = storage.search_bookmarks("example", 10).unwrap();
        assert_eq!(by_url[0].url, "https://example.com/");
        let special = storage.search_bookmarks("%_\\", 10).unwrap();
        assert!(special.is_empty());
        assert_eq!(storage.search_bookmarks("", 2).unwrap().len(), 2);

        // Partial update preserves unspecified fields.
        assert!(
            storage
                .update_bookmark("https://example.com/", Some("Example 2"), None, None)
                .unwrap()
        );
        let example = storage
            .get_bookmark("https://example.com/")
            .unwrap()
            .unwrap();
        assert_eq!(example.title, "Example 2");
        assert_eq!(example.folder, "dev");
        assert!(
            !storage
                .update_bookmark("https://missing/", Some("x"), None, None)
                .unwrap()
        );

        assert!(storage.remove_bookmark("https://example.com/").unwrap());
        assert!(!storage.remove_bookmark("https://example.com/").unwrap());
        assert!(
            storage
                .get_bookmark("https://example.com/")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn history_upsert_and_fts_search() {
        let storage = memory();
        storage
            .record_visit("https://example.com/rust", "The Rust Programming Language")
            .unwrap();
        storage
            .record_visit("https://example.com/rust", "The Rust Programming Language")
            .unwrap();
        storage
            .record_visit("https://example.com/rust", "")
            .unwrap();
        storage
            .record_visit("https://example.com/jp", "日本語 テスト ページ")
            .unwrap();
        storage
            .record_visit("https://example.com/special", "C++ & 100% \"quoted\"")
            .unwrap();

        let rust = storage.get_history_for_test("https://example.com/rust");
        assert_eq!(rust.visit_count, 3);
        assert_eq!(rust.title, "The Rust Programming Language");

        let found = storage.search_history("rust programming", 10).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].visit_count, 3);

        let jp = storage.search_history("日本語 テスト", 10).unwrap();
        assert_eq!(jp.len(), 1);
        assert_eq!(jp[0].url, "https://example.com/jp");

        // FTS operator/punctuation characters are treated as token separators.
        let special = storage.search_history("C++ 100% \"quoted\"", 10).unwrap();
        assert_eq!(special.len(), 1);
        assert_eq!(special[0].url, "https://example.com/special");
        // Raw FTS syntax is tokenized/neutralized instead of reaching MATCH.
        assert!(
            storage
                .search_history("AND OR* NEAR/2 (\"unbalanced", 10)
                .unwrap()
                .is_empty()
        );
        assert!(storage.search_history("***!!!***", 10).unwrap().len() == 3);
        assert_eq!(storage.search_history("", 2).unwrap().len(), 2);
        assert_eq!(storage.history_count().unwrap(), 3);

        // Updates are reflected in FTS (AFTER UPDATE trigger).
        storage
            .record_visit("https://example.com/rust", "Rust Language Updated")
            .unwrap();
        assert_eq!(storage.search_history("updated", 10).unwrap().len(), 1);

        assert!(storage.delete_history("https://example.com/jp").unwrap());
        assert!(storage.search_history("日本語", 10).unwrap().is_empty());
        assert_eq!(storage.history_count().unwrap(), 2);

        storage.clear_history().unwrap();
        assert_eq!(storage.history_count().unwrap(), 0);
        assert!(storage.search_history("rust", 10).unwrap().is_empty());
        assert!(storage.list_recent_history(10).unwrap().is_empty());
    }

    impl Storage {
        fn get_history_for_test(&self, url: &str) -> HistoryEntry {
            self.conn
                .query_row(
                    "SELECT id, url, title, visit_count, last_visited_at
                     FROM history WHERE url = ?1",
                    params![url],
                    row_to_history,
                )
                .unwrap()
        }
    }

    #[test]
    fn omnibox_suggest_merges_dedupes_and_boosts_prefix() {
        let storage = memory();
        storage
            .add_bookmark("https://rust-lang.org/", "Rust", "", &[])
            .unwrap();
        storage
            .add_bookmark("https://example.com/rust-book", "The Rust Book", "", &[])
            .unwrap();
        storage
            .record_visit("https://rust-lang.org/", "Rust Programming Language")
            .unwrap();
        storage
            .record_visit("https://doc.rust-lang.org/", "Rust Documentation")
            .unwrap();

        let suggestions = storage.suggest("rust", 8).unwrap();
        assert_eq!(suggestions[0].url, "https://rust-lang.org/");
        assert_eq!(suggestions[0].kind, SuggestionKind::Bookmark);
        assert_eq!(suggestions.len(), 3);
        assert!(
            suggestions
                .iter()
                .filter(|s| s.url == "https://rust-lang.org/")
                .count()
                == 1
        );
        let kinds: Vec<_> = suggestions.iter().map(|s| s.kind).collect();
        assert_eq!(kinds[0], SuggestionKind::Bookmark);
        assert_eq!(kinds[1], SuggestionKind::Bookmark);
        assert_eq!(kinds[2], SuggestionKind::History);

        // Exact URL prefix beats title contains.
        let prefix = storage.suggest("rust-lang", 8).unwrap();
        assert_eq!(prefix[0].url, "https://rust-lang.org/");

        // Limit is respected.
        assert_eq!(storage.suggest("rust", 1).unwrap().len(), 1);
        assert!(storage.suggest("rust", 0).unwrap().is_empty());

        // Empty query lists bookmarks then recent history, deduped.
        let all = storage.suggest("", 10).unwrap();
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].kind, SuggestionKind::Bookmark);

        // FTS-only history match (title word not a substring? still LIKE here)
        assert_eq!(
            storage
                .suggest("documentation", 8)
                .unwrap()
                .first()
                .unwrap()
                .url,
            "https://doc.rust-lang.org/"
        );
        assert!(storage.suggest("zzzz-no-match", 8).unwrap().is_empty());
    }

    #[test]
    fn downloads_lifecycle() {
        let storage = memory();
        let id = storage
            .insert_download(
                "https://example.com/file.zip",
                "/tmp/file.zip",
                "application/zip",
                Some(1024),
            )
            .unwrap();
        let record = storage.get_download(id).unwrap().unwrap();
        assert_eq!(record.status, DownloadStatus::InProgress);
        assert_eq!(record.total_bytes, Some(1024));
        assert_eq!(record.received_bytes, 0);
        assert!(record.finished_at.is_none());
        assert!(record.error_message.is_none());

        assert!(storage.update_download_progress(id, 512, None).unwrap());
        let record = storage.get_download(id).unwrap().unwrap();
        assert_eq!(record.received_bytes, 512);
        assert_eq!(record.total_bytes, Some(1024));

        assert!(
            storage
                .finish_download(id, DownloadStatus::Completed, None)
                .unwrap()
        );
        let record = storage.get_download(id).unwrap().unwrap();
        assert_eq!(record.status, DownloadStatus::Completed);
        assert!(record.finished_at.is_some());

        let failed_id = storage
            .insert_download("https://example.com/bad", "/tmp/bad", "", None)
            .unwrap();
        storage
            .finish_download(failed_id, DownloadStatus::Failed, Some("connection reset"))
            .unwrap();
        let failed = storage.get_download(failed_id).unwrap().unwrap();
        assert_eq!(failed.status, DownloadStatus::Failed);
        assert_eq!(failed.error_message.as_deref(), Some("connection reset"));
        assert!(failed.total_bytes.is_none());

        assert_eq!(storage.list_downloads(10).unwrap().len(), 2);
        assert_eq!(storage.list_downloads(1).unwrap().len(), 1);
        assert!(!storage.update_download_progress(9999, 1, None).unwrap());
        assert!(
            !storage
                .finish_download(9999, DownloadStatus::Cancelled, None)
                .unwrap()
        );
        assert!(storage.delete_download(id).unwrap());
        assert!(!storage.delete_download(id).unwrap());
        assert!(storage.get_download(id).unwrap().is_none());
    }

    #[test]
    fn download_status_roundtrip() {
        for status in [
            DownloadStatus::InProgress,
            DownloadStatus::Completed,
            DownloadStatus::Cancelled,
            DownloadStatus::Failed,
        ] {
            assert_eq!(DownloadStatus::from_db_str(status.as_str()), Some(status));
        }
        assert_eq!(DownloadStatus::from_db_str("unknown"), None);
        assert_eq!(DownloadStatus::InProgress.as_str(), "in_progress");
    }

    #[test]
    fn cookies_upsert_host_match_and_purge() {
        let storage = memory();
        let mut session_cookie = cookie("example.com", "/", "sid", "abc");
        session_cookie.http_only = true;
        session_cookie.secure = true;
        session_cookie.same_site = "Strict".to_string();
        storage.upsert_cookie(&session_cookie).unwrap();

        let mut expiring = cookie(".example.com", "/app", "theme", "dark");
        expiring.expires_at = Some(100);
        storage.upsert_cookie(&expiring).unwrap();
        storage
            .upsert_cookie(&cookie("other.org", "/", "x", "y"))
            .unwrap();

        // Upsert replaces the value for the same (host, path, name).
        let mut updated = session_cookie.clone();
        updated.value = "def".to_string();
        storage.upsert_cookie(&updated).unwrap();

        let cookies = storage.cookies_for_host("example.com").unwrap();
        assert_eq!(cookies.len(), 2);
        assert!(cookies.iter().any(|c| c.name == "sid" && c.value == "def"));
        assert!(cookies.iter().any(|c| c.name == "theme"));
        let sid = cookies.iter().find(|c| c.name == "sid").unwrap();
        assert!(sid.http_only && sid.secure);
        assert_eq!(sid.same_site, "Strict");

        // Subdomain suffix matching; lookalike domains do not match.
        assert_eq!(
            storage.cookies_for_host("sub.example.com").unwrap().len(),
            2
        );
        assert!(
            storage
                .cookies_for_host("notexample.com")
                .unwrap()
                .is_empty()
        );
        assert!(
            storage
                .cookies_for_host("evil-example.com")
                .unwrap()
                .is_empty()
        );

        assert_eq!(storage.purge_expired_cookies(100).unwrap(), 1);
        assert_eq_or_empty(&storage, "example.com", 1);

        assert!(storage.delete_cookie("example.com", "/", "sid").unwrap());
        assert!(!storage.delete_cookie("example.com", "/", "sid").unwrap());
        assert!(storage.cookies_for_host("example.com").unwrap().is_empty());
        assert_eq!(storage.cookies_for_host("other.org").unwrap().len(), 1);

        storage.clear_cookies().unwrap();
        assert!(storage.cookies_for_host("other.org").unwrap().is_empty());
    }

    fn assert_eq_or_empty(storage: &Storage, host: &str, expected: usize) {
        assert_eq!(storage.cookies_for_host(host).unwrap().len(), expected);
    }

    #[test]
    fn site_settings_partial_updates_preserve_other_fields() {
        let storage = memory();
        assert!(storage.site_settings("example.com").unwrap().is_none());
        let defaults = storage.get_or_default_site_settings("example.com").unwrap();
        assert_eq!(defaults.zoom_level, 1.0);
        assert_eq_none(defaults.blocker_enabled);
        assert_eq_none(defaults.js_enabled);

        let s1 = storage
            .set_blocker_enabled("example.com", Some(false))
            .unwrap();
        assert_eq!(s1.blocker_enabled, Some(false));
        assert_eq_none(s1.js_enabled);
        assert_eq!(s1.zoom_level, 1.0);

        let s2 = storage.set_zoom("example.com", 1.5).unwrap();
        assert_eq!(s2.blocker_enabled, Some(false));
        assert_eq_none(s2.js_enabled);
        assert_eq!(s2.zoom_level, 1.5);

        let s3 = storage.set_js_enabled("example.com", Some(true)).unwrap();
        assert_eq!(s3.blocker_enabled, Some(false));
        assert_eq!(s3.js_enabled, Some(true));
        assert_eq!(s3.zoom_level, 1.5);

        let s4 = storage.set_blocker_enabled("example.com", None).unwrap();
        assert_eq_none(s4.blocker_enabled);
        assert_eq!(s4.js_enabled, Some(true));
        assert_eq!(s4.zoom_level, 1.5);

        let stored = storage.site_settings("example.com").unwrap().unwrap();
        assert_eq!(stored, s4);

        // Upsert with explicit values.
        let replaced = SiteSettings {
            host: "example.com".to_string(),
            blocker_enabled: Some(true),
            js_enabled: None,
            zoom_level: 0.8,
            updated_at: 42,
        };
        storage.upsert_site_settings(&replaced).unwrap();
        assert_eq!(
            storage.site_settings("example.com").unwrap().unwrap(),
            replaced
        );
    }

    fn assert_eq_none(value: Option<bool>) {
        assert!(value.is_none());
    }

    #[test]
    fn session_tabs_roundtrip_and_replace() {
        let storage = memory();
        let mut tab0 = session_tab(0, "https://example.com/", "Example");
        tab0.pinned = true;
        tab0.is_active = true;
        tab0.scroll_x = 0.0;
        tab0.scroll_y = 420.5;
        tab0.zoom_level = 1.25;
        tab0.history_json = r#"{"index":1,"entries":[{"url":"https://example.com/"}]}"#.to_string();
        tab0.form_drafts_json = r##"[{"selector":"#q","value":"hello"}]"##.to_string();
        let tab1 = session_tab(1, "https://rust-lang.org/", "Rust");
        storage.save_session(&[tab1.clone(), tab0.clone()]).unwrap();

        let loaded = storage.load_session().unwrap();
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0], tab0);
        assert_eq!(loaded[1], tab1);

        // Saving again replaces the previous session atomically.
        let replacement = session_tab(0, "https://docs.rs/", "Docs");
        storage
            .save_session(std::slice::from_ref(&replacement))
            .unwrap();
        assert_eq!(storage.load_session().unwrap(), vec![replacement]);

        storage.clear_session().unwrap();
        assert!(storage.load_session().unwrap().is_empty());
    }

    #[test]
    fn save_session_normalizes_empty_json_columns() {
        let storage = memory();
        let mut tab = session_tab(0, "https://example.com/", "");
        tab.history_json = String::new();
        tab.form_drafts_json = String::new();
        storage.save_session(&[tab]).unwrap();
        let loaded = storage.load_session().unwrap();
        assert_eq!(loaded[0].history_json, "[]");
        assert_eq!(loaded[0].form_drafts_json, "[]");
    }

    #[test]
    fn persist_cookies_batch_applies_upserts_and_deletes_atomically() {
        let storage = memory();
        storage
            .upsert_cookie(&cookie("example.com", "/", "keep", "old"))
            .unwrap();
        storage
            .upsert_cookie(&cookie("example.com", "/", "remove", "bye"))
            .unwrap();
        let mut updated = cookie("example.com", "/", "keep", "new");
        updated.http_only = true;
        storage
            .persist_cookies_batch(&[
                (updated.clone(), false),
                (cookie("example.com", "/", "added", "1"), false),
                (cookie("example.com", "/", "remove", ""), true),
            ])
            .unwrap();
        // Empty batch is a no-op.
        storage.persist_cookies_batch(&[]).unwrap();

        let stored = storage.cookies_for_host("example.com").unwrap();
        assert_eq!(stored.len(), 2);
        let keep = stored.iter().find(|c| c.name == "keep").unwrap();
        assert_eq!(keep.value, "new");
        assert!(keep.http_only);
        assert!(stored.iter().any(|c| c.name == "added"));
        assert!(!stored.iter().any(|c| c.name == "remove"));
    }

    #[test]
    fn clear_all_data_empties_every_table() {
        let storage = memory();
        storage
            .add_bookmark("https://example.com/", "Example", "", &[])
            .unwrap();
        storage
            .record_visit("https://example.com/", "Example")
            .unwrap();
        storage
            .insert_download("https://example.com/f", "/tmp/f", "", None)
            .unwrap();
        storage
            .upsert_cookie(&cookie("example.com", "/", "k", "v"))
            .unwrap();
        storage.set_zoom("example.com", 1.1).unwrap();
        storage
            .save_session(&[session_tab(0, "https://example.com/", "Example")])
            .unwrap();

        storage.clear_all_data().unwrap();
        assert!(storage.list_bookmarks().unwrap().is_empty());
        assert_eq!(storage.history_count().unwrap(), 0);
        assert!(storage.search_history("example", 10).unwrap().is_empty());
        assert!(storage.list_downloads(10).unwrap().is_empty());
        assert!(storage.cookies_for_host("example.com").unwrap().is_empty());
        assert!(storage.site_settings("example.com").unwrap().is_none());
        assert!(storage.load_session().unwrap().is_empty());
    }
}
