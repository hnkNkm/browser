//! Two-tier (memory + disk) HTTP cache with LRU eviction and RFC 9111-style
//! freshness/validation metadata.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use bytes::Bytes;
use serde::{Deserialize, Serialize};

use crate::util::{fnv1a64, header_joined, header_value, parse_http_date};

/// Snapshot of cache usage for `about:memory` and diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CacheStats {
    /// Bytes held in the L1 memory cache.
    pub memory_bytes: usize,
    /// Number of entries in the L1 memory cache.
    pub memory_entries: usize,
    /// Bytes held in the L2 disk cache.
    pub disk_bytes: usize,
    /// Number of entries in the L2 disk cache.
    pub disk_entries: usize,
}

/// A cached response (metadata + decoded body).
#[derive(Debug, Clone)]
pub(crate) struct CacheEntry {
    /// Cache key (the originally requested URL).
    pub(crate) url: String,
    /// Final URL after redirects / upgrades.
    pub(crate) final_url: String,
    /// HTTP status (200).
    pub(crate) status: u16,
    /// Response headers without `Set-Cookie` or decoded-transfer headers.
    pub(crate) headers: Vec<(String, String)>,
    /// Decoded body bytes (cheaply cloneable via `Bytes`).
    pub(crate) body: Bytes,
    /// Storage time (Unix epoch seconds).
    pub(crate) stored_at: u64,
    /// Freshness deadline (Unix epoch seconds).
    pub(crate) expires_at: u64,
    /// ETag validator, when present.
    pub(crate) etag: Option<String>,
    /// Last-Modified validator, when present.
    pub(crate) last_modified: Option<String>,
}

impl CacheEntry {
    /// Whether the entry can be revalidated with a conditional request.
    pub(crate) fn can_revalidate(&self) -> bool {
        self.etag.is_some() || self.last_modified.is_some()
    }

    /// Approximate retained size in bytes.
    pub(crate) fn size(&self) -> usize {
        let headers: usize = self
            .headers
            .iter()
            .map(|(key, value)| key.len() + value.len() + 32)
            .sum();
        self.body.len()
            + headers
            + self.url.len()
            + self.final_url.len()
            + self.etag.as_ref().map_or(0, String::len)
            + self.last_modified.as_ref().map_or(0, String::len)
            + std::mem::size_of::<Self>()
    }
}

/// Outcome of a cache lookup.
pub(crate) enum CacheLookup {
    /// Entry is fresh and can be served directly.
    Fresh(Arc<CacheEntry>),
    /// Entry is stale and may be revalidated.
    Stale(Arc<CacheEntry>),
    /// No usable entry.
    Miss,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DiskMeta {
    url: String,
    final_url: String,
    status: u16,
    headers: Vec<(String, String)>,
    stored_at: u64,
    expires_at: u64,
    etag: Option<String>,
    last_modified: Option<String>,
    body_len: u64,
    size: u64,
    last_access: u64,
}

struct L1Slot {
    entry: Arc<CacheEntry>,
    last_access: u64,
}

struct DiskSlot {
    stem: String,
    meta: DiskMeta,
    /// Entry whose disk write is still queued; served from memory until the
    /// background writer finishes (or fails and drops the slot).
    pending: Option<Arc<CacheEntry>>,
    /// Generation that produced this slot, used to ignore stale completions.
    generation: u64,
}

#[derive(Default)]
struct CacheState {
    l1: HashMap<String, L1Slot>,
    l1_bytes: usize,
    l2: HashMap<String, DiskSlot>,
    stem_to_key: HashMap<String, String>,
    l2_bytes: usize,
    access: u64,
    generation: u64,
}

/// Maximum number of queued disk writes/removals before callers apply
/// backpressure. Bodies are `Bytes` clones, so queued writes do not copy.
const DISK_QUEUE_CAPACITY: usize = 64;

struct WriteCommand {
    key: String,
    stem: String,
    meta: DiskMeta,
    body: Bytes,
    generation: u64,
}

enum DiskCommand {
    Write(Box<WriteCommand>),
    Remove {
        stems: Vec<String>,
    },
    Clear {
        ack: SyncSender<()>,
    },
    #[cfg(test)]
    Flush {
        ack: SyncSender<()>,
    },
    Shutdown,
}

struct DiskWriter {
    tx: SyncSender<DiskCommand>,
    handle: Option<JoinHandle<()>>,
}

impl Drop for DiskWriter {
    fn drop(&mut self) {
        // Commands are FIFO: Shutdown arrives after every queued write, so
        // joining drains pending persistence before the cache is released.
        let _ = self.tx.send(DiskCommand::Shutdown);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// L1/L2 HTTP cache.
pub(crate) struct HttpCache {
    memory_budget: usize,
    disk_budget: usize,
    disk_dir: Option<PathBuf>,
    /// Set once the disk index has been scanned. Construction stays cheap;
    /// the first cache access triggers the scan.
    disk_index_loaded: AtomicBool,
    /// Serializes the one-time disk index scan.
    load_lock: Mutex<()>,
    state: Arc<Mutex<CacheState>>,
    /// Background disk writer; `None` when the disk tier is disabled or the
    /// worker thread could not be started (callers then write synchronously).
    writer: Option<DiskWriter>,
}

impl HttpCache {
    /// Create a cache. An existing disk cache directory is indexed lazily on
    /// the first cache access so startup never scans the disk.
    pub(crate) fn new(memory_budget: usize, disk_budget: usize, disk_dir: Option<PathBuf>) -> Self {
        let disk_dir = disk_dir.filter(|_| disk_budget > 0);
        if let Some(dir) = &disk_dir
            && let Err(error) = std::fs::create_dir_all(dir)
        {
            tracing::warn!(?error, path = %dir.display(), "failed to create HTTP cache directory");
        }
        let state = Arc::new(Mutex::new(CacheState::default()));
        let writer = disk_dir
            .as_ref()
            .and_then(|dir| spawn_disk_writer(dir.clone(), Arc::clone(&state)));
        Self {
            memory_budget,
            disk_budget,
            disk_dir,
            disk_index_loaded: AtomicBool::new(false),
            load_lock: Mutex::new(()),
            state,
            writer,
        }
    }

    /// Whether this cache reads and writes the disk tier.
    pub(crate) fn uses_disk(&self) -> bool {
        self.disk_dir.is_some()
    }

    /// Whether the lazy disk index scan has completed.
    #[cfg(test)]
    pub(crate) fn disk_index_loaded(&self) -> bool {
        self.disk_index_loaded.load(Ordering::Acquire)
    }

    fn ensure_disk_index(&self) {
        if self.disk_dir.is_none() || self.disk_index_loaded.load(Ordering::Acquire) {
            return;
        }
        let _guard = self
            .load_lock
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if self.disk_index_loaded.load(Ordering::Acquire) {
            return;
        }
        self.load_disk_index();
        self.disk_index_loaded.store(true, Ordering::Release);
    }

    fn load_disk_index(&self) {
        let Some(dir) = self.disk_dir.clone() else {
            return;
        };
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return;
        };
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("meta") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            let Ok(meta_bytes) = std::fs::read(&path) else {
                continue;
            };
            let Ok(meta) = serde_json::from_slice::<DiskMeta>(&meta_bytes) else {
                let _ = std::fs::remove_file(&path);
                continue;
            };
            let body_path = dir.join(format!("{stem}.body"));
            let body_ok = std::fs::metadata(&body_path)
                .map(|metadata| metadata.len() == meta.body_len)
                .unwrap_or(false);
            if !body_ok {
                let _ = std::fs::remove_file(&path);
                let _ = std::fs::remove_file(&body_path);
                continue;
            }
            let size = usize::try_from(meta.size).unwrap_or(usize::MAX);
            let slot = DiskSlot {
                stem: stem.to_string(),
                meta,
                pending: None,
                generation: 0,
            };
            if let Some(previous) = state.l2.remove(&slot.meta.url) {
                state.l2_bytes = state.l2_bytes.saturating_sub(previous_size(&previous));
                state.stem_to_key.remove(&previous.stem);
            }
            state.l2_bytes = state.l2_bytes.saturating_add(size);
            state
                .stem_to_key
                .insert(slot.stem.clone(), slot.meta.url.clone());
            state.l2.insert(slot.meta.url.clone(), slot);
        }
        let evicted = collect_evicted_l2_locked(&mut state, self.disk_budget);
        drop(state);
        remove_disk_stems(&dir, &evicted);
    }

    /// Look up `key` at time `now` (Unix epoch seconds).
    pub(crate) fn get(&self, key: &str, now: u64) -> CacheLookup {
        self.ensure_disk_index();
        let (dir, stem, meta, access) = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            state.access = state.access.wrapping_add(1);
            let access = state.access;
            if let Some(slot) = state.l1.get_mut(key) {
                slot.last_access = access;
                let entry = Arc::clone(&slot.entry);
                return if entry.expires_at > now {
                    CacheLookup::Fresh(entry)
                } else {
                    CacheLookup::Stale(entry)
                };
            }

            // L2 metadata lookup under lock; read body file outside lock.
            let Some(dir) = self.disk_dir.clone() else {
                return CacheLookup::Miss;
            };
            let Some(slot) = state.l2.get(key) else {
                return CacheLookup::Miss;
            };
            let stem = slot.stem.clone();
            let meta = slot.meta.clone();
            let pending = slot.pending.clone();
            if let Some(entry) = pending {
                if let Some(slot) = state.l2.get_mut(key) {
                    slot.meta.last_access = access;
                }
                insert_l1_locked(&mut state, key, Arc::clone(&entry), self.memory_budget);
                evict_l1_locked(&mut state, self.memory_budget);
                return if entry.expires_at > now {
                    CacheLookup::Fresh(entry)
                } else {
                    CacheLookup::Stale(entry)
                };
            }
            (dir, stem, meta, access)
        };

        let body_path = dir.join(format!("{stem}.body"));
        let body = match std::fs::read(&body_path) {
            Ok(body) if body.len() as u64 == meta.body_len => Bytes::from(body),
            _ => {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner());
                if let Some(removed) = state.l2.remove(key) {
                    state.l2_bytes = state.l2_bytes.saturating_sub(previous_size(&removed));
                    if state
                        .stem_to_key
                        .get(&removed.stem)
                        .is_some_and(|k| k == key)
                    {
                        state.stem_to_key.remove(&removed.stem);
                    }
                }
                drop(state);
                let _ = std::fs::remove_file(&body_path);
                let _ = std::fs::remove_file(dir.join(format!("{stem}.meta")));
                return CacheLookup::Miss;
            }
        };
        let entry = Arc::new(CacheEntry {
            url: meta.url,
            final_url: meta.final_url,
            status: meta.status,
            headers: meta.headers,
            body,
            stored_at: meta.stored_at,
            expires_at: meta.expires_at,
            etag: meta.etag,
            last_modified: meta.last_modified,
        });
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if let Some(slot) = state.l2.get_mut(key) {
            slot.meta.last_access = access;
        }
        insert_l1_locked(&mut state, key, Arc::clone(&entry), self.memory_budget);
        evict_l1_locked(&mut state, self.memory_budget);
        drop(state);
        if entry.expires_at > now {
            CacheLookup::Fresh(entry)
        } else {
            CacheLookup::Stale(entry)
        }
    }

    /// Insert or replace an entry in L1 immediately and enqueue its L2 disk
    /// persistence on the background writer so callers do not wait for disk
    /// I/O. Disk index/LRU accounting is updated synchronously, including for
    /// entries whose write is still pending.
    pub(crate) fn put(&self, key: &str, mut entry: CacheEntry) {
        self.ensure_disk_index();
        entry.url = key.to_string();
        let size = entry.size();
        if size == 0 {
            return;
        }
        let entry = Arc::new(entry);
        let (dir, stem, meta, generation, collided_stem, evicted) = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());

            if self.memory_budget > 0 && size <= self.memory_budget {
                state.access = state.access.wrapping_add(1);
                let access = state.access;
                insert_l1_locked(&mut state, key, Arc::clone(&entry), self.memory_budget);
                if let Some(slot) = state.l1.get_mut(key) {
                    slot.last_access = access;
                }
                evict_l1_locked(&mut state, self.memory_budget);
            }

            let Some(dir) = self.disk_dir.clone() else {
                return;
            };
            if self.disk_budget == 0 || size > self.disk_budget {
                return;
            }
            state.access = state.access.wrapping_add(1);
            state.generation = state.generation.wrapping_add(1);
            let access = state.access;
            let generation = state.generation;
            let stem = format!("{:016x}", fnv1a64(key.as_bytes()));
            // O(1) collision detection with a different key.
            let collided = if let Some(old_key) = state.stem_to_key.get(&stem)
                && old_key != key
            {
                let old_key = old_key.clone();
                if let Some(removed) = state.l2.remove(&old_key) {
                    state.l2_bytes = state.l2_bytes.saturating_sub(previous_size(&removed));
                }
                state.stem_to_key.remove(&stem);
                Some(stem.clone())
            } else {
                None
            };
            // Replacing the same key: drop the previous slot's accounting.
            if let Some(previous) = state.l2.remove(key) {
                state.l2_bytes = state.l2_bytes.saturating_sub(previous_size(&previous));
                state.stem_to_key.remove(&previous.stem);
            }
            let meta = DiskMeta {
                url: entry.url.clone(),
                final_url: entry.final_url.clone(),
                status: entry.status,
                headers: entry.headers.clone(),
                stored_at: entry.stored_at,
                expires_at: entry.expires_at,
                etag: entry.etag.clone(),
                last_modified: entry.last_modified.clone(),
                body_len: entry.body.len() as u64,
                size: size as u64,
                last_access: access,
            };
            state.l2_bytes = state.l2_bytes.saturating_add(size);
            state.stem_to_key.insert(stem.clone(), key.to_string());
            state.l2.insert(
                key.to_string(),
                DiskSlot {
                    stem: stem.clone(),
                    meta: meta.clone(),
                    pending: Some(Arc::clone(&entry)),
                    generation,
                },
            );
            let evicted = collect_evicted_l2_locked(&mut state, self.disk_budget);
            (dir, stem, meta, generation, collided, evicted)
        };

        // Ordering: remove a collided stem before writing the new entry (same
        // stem), and remove evicted entries after any queued writes for them.
        if let Some(old_stem) = collided_stem {
            self.enqueue_disk(
                &dir,
                DiskCommand::Remove {
                    stems: vec![old_stem],
                },
            );
        }
        self.enqueue_disk(
            &dir,
            DiskCommand::Write(Box::new(WriteCommand {
                key: key.to_string(),
                stem,
                meta,
                body: entry.body.clone(),
                generation,
            })),
        );
        if !evicted.is_empty() {
            self.enqueue_disk(&dir, DiskCommand::Remove { stems: evicted });
        }
    }

    fn enqueue_disk(&self, dir: &Path, command: DiskCommand) {
        let Some(writer) = &self.writer else {
            execute_disk_command(dir, &self.state, command);
            return;
        };
        match writer.tx.try_send(command) {
            Ok(()) => {}
            Err(TrySendError::Full(command)) => {
                // Bounded queue is saturated: apply backpressure until the
                // writer makes room, preserving FIFO persistence order.
                let _ = writer.tx.send(command);
            }
            Err(TrySendError::Disconnected(command)) => {
                execute_disk_command(dir, &self.state, command);
            }
        }
    }

    /// Wait until every previously queued disk write/removal has completed.
    #[cfg(test)]
    pub(crate) fn flush(&self) {
        let Some(writer) = &self.writer else {
            return;
        };
        let (ack_tx, ack_rx) = sync_channel::<()>(1);
        if writer.tx.send(DiskCommand::Flush { ack: ack_tx }).is_ok() {
            let _ = ack_rx.recv();
        }
    }

    /// Drop L1 entries until the memory cache is within budget.
    pub(crate) fn trim_memory(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        evict_l1_locked(&mut state, self.memory_budget);
    }

    /// Remove all L1 and L2 entries (and their files).
    pub(crate) fn clear(&self) {
        self.ensure_disk_index();
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        state.l1.clear();
        state.l1_bytes = 0;
        state.l2.clear();
        state.stem_to_key.clear();
        state.l2_bytes = 0;
        drop(state);
        let Some(dir) = self.disk_dir.clone() else {
            return;
        };
        if let Some(writer) = &self.writer {
            let (ack_tx, ack_rx) = sync_channel::<()>(1);
            if writer.tx.send(DiskCommand::Clear { ack: ack_tx }).is_ok() {
                let _ = ack_rx.recv();
                return;
            }
        }
        remove_all_cache_files(&dir);
    }

    /// Current cache usage snapshot.
    pub(crate) fn stats(&self) -> CacheStats {
        self.ensure_disk_index();
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        CacheStats {
            memory_bytes: state.l1_bytes,
            memory_entries: state.l1.len(),
            disk_bytes: state.l2_bytes,
            disk_entries: state.l2.len(),
        }
    }
}

fn previous_size(slot: &DiskSlot) -> usize {
    usize::try_from(slot.meta.size).unwrap_or(usize::MAX)
}

fn insert_l1_locked(state: &mut CacheState, key: &str, entry: Arc<CacheEntry>, budget: usize) {
    let size = entry.size();
    if budget == 0 || size > budget {
        return;
    }
    if let Some(previous) = state.l1.remove(key) {
        state.l1_bytes = state.l1_bytes.saturating_sub(previous.entry.size());
    }
    state.l1_bytes = state.l1_bytes.saturating_add(size);
    state.l1.insert(
        key.to_string(),
        L1Slot {
            entry,
            last_access: state.access,
        },
    );
}

fn evict_l1_locked(state: &mut CacheState, budget: usize) {
    while state.l1_bytes > budget && !state.l1.is_empty() {
        let oldest = state
            .l1
            .iter()
            .min_by_key(|(_, slot)| slot.last_access)
            .map(|(key, _)| key.clone());
        let Some(key) = oldest else {
            break;
        };
        if let Some(removed) = state.l1.remove(&key) {
            state.l1_bytes = state.l1_bytes.saturating_sub(removed.entry.size());
        }
    }
}

fn collect_evicted_l2_locked(state: &mut CacheState, budget: usize) -> Vec<String> {
    let mut evicted = Vec::new();
    while state.l2_bytes > budget && !state.l2.is_empty() {
        let oldest = state
            .l2
            .iter()
            .min_by_key(|(_, slot)| slot.meta.last_access)
            .map(|(key, _)| key.clone());
        let Some(key) = oldest else {
            break;
        };
        if let Some(removed) = state.l2.remove(&key) {
            state.l2_bytes = state.l2_bytes.saturating_sub(previous_size(&removed));
            state.stem_to_key.remove(&removed.stem);
            evicted.push(removed.stem);
        }
    }
    evicted
}

fn remove_disk_stems(dir: &Path, stems: &[String]) {
    for stem in stems {
        let _ = std::fs::remove_file(dir.join(format!("{stem}.meta")));
        let _ = std::fs::remove_file(dir.join(format!("{stem}.body")));
    }
}

fn write_disk_entry(dir: &Path, stem: &str, meta: &DiskMeta, body: &[u8]) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let body_tmp = dir.join(format!("{stem}.body.tmp"));
    let body_path = dir.join(format!("{stem}.body"));
    std::fs::write(&body_tmp, body)?;
    std::fs::rename(&body_tmp, &body_path)?;

    let meta_tmp = dir.join(format!("{stem}.meta.tmp"));
    let meta_path = dir.join(format!("{stem}.meta"));
    let meta_json = serde_json::to_vec(meta)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    if let Err(error) = std::fs::write(&meta_tmp, meta_json) {
        let _ = std::fs::remove_file(&body_path);
        let _ = std::fs::remove_file(&body_tmp);
        return Err(error);
    }
    if let Err(error) = std::fs::rename(&meta_tmp, &meta_path) {
        let _ = std::fs::remove_file(&meta_tmp);
        let _ = std::fs::remove_file(&body_path);
        return Err(error);
    }
    Ok(())
}

fn spawn_disk_writer(dir: PathBuf, state: Arc<Mutex<CacheState>>) -> Option<DiskWriter> {
    let (tx, rx) = sync_channel::<DiskCommand>(DISK_QUEUE_CAPACITY);
    let handle = std::thread::Builder::new()
        .name("browser-net-cache".to_string())
        .spawn(move || run_disk_writer(dir, state, rx));
    match handle {
        Ok(handle) => Some(DiskWriter {
            tx,
            handle: Some(handle),
        }),
        Err(error) => {
            tracing::warn!(?error, "failed to start HTTP cache writer thread");
            None
        }
    }
}

fn run_disk_writer(dir: PathBuf, state: Arc<Mutex<CacheState>>, rx: Receiver<DiskCommand>) {
    while let Ok(command) = rx.recv() {
        if matches!(command, DiskCommand::Shutdown) {
            break;
        }
        execute_disk_command(&dir, &state, command);
    }
}

fn execute_disk_command(dir: &Path, state: &Mutex<CacheState>, command: DiskCommand) {
    match command {
        DiskCommand::Write(command) => {
            let WriteCommand {
                key,
                stem,
                meta,
                body,
                generation,
            } = *command;
            match write_disk_entry(dir, &stem, &meta, &body) {
                Ok(()) => {
                    let mut state = state.lock().unwrap_or_else(|poison| poison.into_inner());
                    if let Some(slot) = state.l2.get_mut(&key)
                        && slot.stem == stem
                        && slot.generation == generation
                    {
                        slot.pending = None;
                    }
                }
                Err(error) => {
                    tracing::debug!(?error, "failed to write HTTP disk cache entry");
                    let mut state = state.lock().unwrap_or_else(|poison| poison.into_inner());
                    if let Some(slot) = state.l2.get(&key)
                        && slot.stem == stem
                        && slot.generation == generation
                        && let Some(removed) = state.l2.remove(&key)
                    {
                        state.l2_bytes = state.l2_bytes.saturating_sub(previous_size(&removed));
                        state.stem_to_key.remove(&removed.stem);
                    }
                }
            }
        }
        DiskCommand::Remove { stems } => remove_disk_stems(dir, &stems),
        DiskCommand::Clear { ack } => {
            remove_all_cache_files(dir);
            let _ = ack.send(());
        }
        #[cfg(test)]
        DiskCommand::Flush { ack } => {
            let _ = ack.send(());
        }
        DiskCommand::Shutdown => {}
    }
}

fn remove_all_cache_files(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let extension = path.extension().and_then(|ext| ext.to_str());
        if matches!(extension, Some("meta") | Some("body") | Some("tmp")) {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Directives relevant to caching.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CacheDirectives {
    pub(crate) no_store: bool,
    pub(crate) no_cache: bool,
    pub(crate) immutable: bool,
    pub(crate) must_revalidate: bool,
    pub(crate) max_age: Option<u64>,
}

/// Parse a `Cache-Control` header value.
pub(crate) fn parse_cache_control(value: &str) -> CacheDirectives {
    let mut directives = CacheDirectives::default();
    for part in value.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let (name, raw_value) = match part.split_once('=') {
            Some((name, value)) => (name.trim(), Some(value.trim().trim_matches('"'))),
            None => (part, None),
        };
        match name.to_ascii_lowercase().as_str() {
            "no-store" => directives.no_store = true,
            "no-cache" => directives.no_cache = true,
            "immutable" => directives.immutable = true,
            "must-revalidate" => directives.must_revalidate = true,
            "max-age" => {
                if let Some(seconds) = raw_value.and_then(|value| value.parse::<u64>().ok()) {
                    directives.max_age = Some(seconds);
                }
            }
            _ => {}
        }
    }
    directives
}

/// Cacheability and freshness computed from response headers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ResponseCachePolicy {
    /// Whether the response may be stored at all.
    pub(crate) store: bool,
    /// Freshness lifetime in seconds (0 means stale immediately and requires
    /// revalidation/refetch).
    pub(crate) lifetime_secs: u64,
}

/// Decide whether and for how long a 200 GET response may be cached.
pub(crate) fn response_cache_policy(
    headers: &[(String, String)],
    last_modified_fallback: Option<u64>,
    now: u64,
) -> ResponseCachePolicy {
    let cache_control = header_joined(headers, "cache-control")
        .map(|value| parse_cache_control(&value))
        .unwrap_or_default();
    if cache_control.no_store {
        return ResponseCachePolicy {
            store: false,
            lifetime_secs: 0,
        };
    }
    if header_joined(headers, "vary")
        .map(|value| value.split(',').any(|part| part.trim() == "*"))
        .unwrap_or(false)
    {
        return ResponseCachePolicy {
            store: false,
            lifetime_secs: 0,
        };
    }
    let lifetime_secs = if cache_control.no_cache {
        0
    } else if let Some(max_age) = cache_control.max_age {
        max_age
    } else if cache_control.immutable {
        31_536_000
    } else if let Some(expires) = header_value(headers, "expires") {
        parse_http_date(expires)
            .map(|expires_at| expires_at.saturating_sub(now))
            .unwrap_or(0)
    } else {
        let last_modified = header_value(headers, "last-modified")
            .and_then(parse_http_date)
            .or(last_modified_fallback);
        match last_modified {
            Some(last_modified) => {
                let date = header_value(headers, "date")
                    .and_then(parse_http_date)
                    .unwrap_or(now);
                if date > last_modified {
                    ((date - last_modified) / 10).clamp(60, 86_400)
                } else {
                    300
                }
            }
            None => 300,
        }
    };
    ResponseCachePolicy {
        store: true,
        lifetime_secs,
    }
}

/// Request-side cache directives derived from custom request headers.
pub(crate) fn request_cache_flags(headers: &[(String, String)]) -> (bool, bool) {
    let directives = header_joined(headers, "cache-control")
        .map(|value| parse_cache_control(&value))
        .unwrap_or_default();
    let pragma_no_cache = header_joined(headers, "pragma")
        .map(|value| value.to_ascii_lowercase().contains("no-cache"))
        .unwrap_or(false);
    let bypass_lookup = directives.no_cache || directives.no_store || pragma_no_cache;
    let allow_store = !directives.no_store;
    (bypass_lookup, allow_store)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!(
            "browser-net-cache-{label}-{}-{nanos}",
            std::process::id()
        ))
    }

    fn entry(key: &str, body: &[u8], stored_at: u64, expires_at: u64) -> CacheEntry {
        CacheEntry {
            url: key.to_string(),
            final_url: key.to_string(),
            status: 200,
            headers: vec![("content-type".into(), "text/plain".into())],
            body: Bytes::copy_from_slice(body),
            stored_at,
            expires_at,
            etag: Some("\"v1\"".into()),
            last_modified: None,
        }
    }

    #[test]
    fn l1_fresh_stale_and_eviction() {
        let cache = HttpCache::new(700, 0, None);
        cache.put("https://a/", entry("https://a/", &[b'a'; 80], 100, 200));
        match cache.get("https://a/", 150) {
            CacheLookup::Fresh(hit) => assert_eq!(hit.body, vec![b'a'; 80]),
            _ => panic!("expected fresh hit"),
        }
        match cache.get("https://a/", 200) {
            CacheLookup::Stale(hit) => assert_eq!(hit.etag.as_deref(), Some("\"v1\"")),
            _ => panic!("expected stale hit"),
        }
        assert!(matches!(
            cache.get("https://missing/", 150),
            CacheLookup::Miss
        ));

        // Insert enough entries to exceed the 250-byte budget.
        cache.put("https://b/", entry("https://b/", &[b'b'; 80], 100, 300));
        cache.put("https://c/", entry("https://c/", &[b'c'; 80], 100, 300));
        let stats = cache.stats();
        assert!(stats.memory_bytes <= 700);
        assert!(stats.memory_entries <= 2);
        // Least recently used entry was evicted.
        assert!(matches!(cache.get("https://a/", 150), CacheLookup::Miss));
        assert!(matches!(
            cache.get("https://c/", 150),
            CacheLookup::Fresh(_)
        ));
    }

    #[test]
    fn l2_persists_across_instances_and_clears() {
        let dir = temp_dir("persist");
        let key = "https://example.com/asset.css";
        {
            let cache = HttpCache::new(0, 1024 * 1024, Some(dir.clone()));
            cache.put(key, entry(key, b"body{}", 100, 500));
            let stats = cache.stats();
            assert_eq!(stats.disk_entries, 1);
            assert!(stats.disk_bytes > 0);
            assert_eq!(stats.memory_entries, 0);
        }
        {
            let cache = HttpCache::new(1024 * 1024, 1024 * 1024, Some(dir.clone()));
            let stats = cache.stats();
            assert_eq!(stats.disk_entries, 1);
            match cache.get(key, 150) {
                CacheLookup::Fresh(hit) => {
                    assert_eq!(hit.body.as_ref(), b"body{}");
                    assert_eq!(hit.final_url, key);
                }
                _ => panic!("expected disk cache hit"),
            }
            // Promoted to L1.
            assert_eq!(cache.stats().memory_entries, 1);

            cache.clear();
            assert_eq!(cache.stats().disk_entries, 0);
            assert!(matches!(cache.get(key, 150), CacheLookup::Miss));
        }
        {
            let cache = HttpCache::new(0, 1024 * 1024, Some(dir.clone()));
            assert_eq!(cache.stats().disk_entries, 0);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn disk_index_loads_lazily_on_first_access() {
        let dir = temp_dir("lazy");
        let key = "https://example.com/lazy.css";
        {
            let cache = HttpCache::new(0, 1024 * 1024, Some(dir.clone()));
            cache.put(key, entry(key, b"lazy{}", 100, 500));
        }
        // Corrupt metadata is normally pruned by the index scan.
        let bad_meta = dir.join("ffffffffffffffff.meta");
        std::fs::write(&bad_meta, b"{not json").unwrap();

        let cache = HttpCache::new(1024 * 1024, 1024 * 1024, Some(dir.clone()));
        assert!(
            !cache.disk_index_loaded(),
            "construction must not scan disk"
        );
        assert!(
            bad_meta.is_file(),
            "construction must not touch cache directory entries"
        );

        match cache.get(key, 150) {
            CacheLookup::Fresh(hit) => assert_eq!(hit.body.as_ref(), b"lazy{}"),
            _ => panic!("expected disk cache hit after lazy index load"),
        }
        assert!(cache.disk_index_loaded());
        assert!(
            !bad_meta.exists(),
            "first cache access must index and prune corrupt metadata"
        );
        cache.clear();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn disk_eviction_respects_budget() {
        let dir = temp_dir("evict");
        let budget = 1000usize;
        let cache = HttpCache::new(0, budget, Some(dir.clone()));
        for index in 0..5 {
            let key = format!("https://example.com/{index}");
            cache.put(&key, entry(&key, &[b'x'; 100], 100 + index, 500));
        }
        let stats = cache.stats();
        assert!(
            stats.disk_bytes <= budget,
            "disk bytes {}",
            stats.disk_bytes
        );
        assert!(stats.disk_entries < 5);
        // Oldest entries evicted first.
        assert!(matches!(
            cache.get("https://example.com/0", 150),
            CacheLookup::Miss
        ));
        assert!(matches!(
            cache.get("https://example.com/4", 150),
            CacheLookup::Fresh(_)
        ));
        cache.clear();
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn cache_dir_files(dir: &Path) -> (usize, usize, usize) {
        let mut meta = 0;
        let mut body = 0;
        let mut tmp = 0;
        let Ok(entries) = std::fs::read_dir(dir) else {
            return (0, 0, 0);
        };
        for entry in entries.flatten() {
            match entry.path().extension().and_then(|ext| ext.to_str()) {
                Some("meta") => meta += 1,
                Some("body") => body += 1,
                Some("tmp") => tmp += 1,
                _ => {}
            }
        }
        (meta, body, tmp)
    }

    #[test]
    fn disk_put_serves_pending_entry_before_write_completes() {
        let dir = temp_dir("writeback");
        let key = "https://example.com/writeback.js";
        let cache = HttpCache::new(0, 1024 * 1024, Some(dir.clone()));
        cache.put(key, entry(key, b"body{}", 100, 500));
        // L2-only cache: the pending write is still immediately readable.
        match cache.get(key, 150) {
            CacheLookup::Fresh(hit) => assert_eq!(hit.body.as_ref(), b"body{}"),
            _ => panic!("expected fresh hit from pending write"),
        }
        assert_eq!(cache.stats().disk_entries, 1);
        cache.flush();
        let stem = format!("{:016x}", fnv1a64(key.as_bytes()));
        assert!(dir.join(format!("{stem}.meta")).is_file());
        assert!(dir.join(format!("{stem}.body")).is_file());
        assert_eq!(cache_dir_files(&dir), (1, 1, 0));
        cache.clear();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn overwrite_with_pending_write_keeps_newest_body() {
        let dir = temp_dir("overwrite");
        let key = "https://example.com/asset.js";
        let cache = HttpCache::new(0, 1024 * 1024, Some(dir.clone()));
        cache.put(key, entry(key, b"old", 100, 500));
        cache.put(key, entry(key, b"new-body", 100, 500));
        match cache.get(key, 150) {
            CacheLookup::Fresh(hit) => assert_eq!(hit.body.as_ref(), b"new-body"),
            _ => panic!("expected newest pending entry"),
        }
        assert_eq!(cache.stats().disk_entries, 1);
        cache.flush();
        let reopened = HttpCache::new(0, 1024 * 1024, Some(dir.clone()));
        match reopened.get(key, 150) {
            CacheLookup::Fresh(hit) => assert_eq!(hit.body.as_ref(), b"new-body"),
            _ => panic!("expected newest disk entry"),
        }
        assert_eq!(cache_dir_files(&dir), (1, 1, 0));
        reopened.clear();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn eviction_with_pending_writes_matches_index() {
        let dir = temp_dir("pending-evict");
        let budget = 1000usize;
        let cache = HttpCache::new(0, budget, Some(dir.clone()));
        for index in 0..5 {
            let key = format!("https://example.com/{index}");
            cache.put(&key, entry(&key, &[b'x'; 100], 100 + index, 500));
        }
        let stats = cache.stats();
        assert!(
            stats.disk_bytes <= budget,
            "disk bytes {}",
            stats.disk_bytes
        );
        assert!(stats.disk_entries < 5);
        cache.flush();
        let (meta, body, tmp) = cache_dir_files(&dir);
        assert_eq!(meta, stats.disk_entries);
        assert_eq!(body, stats.disk_entries);
        assert_eq!(tmp, 0, "temporary files must not linger");
        let reopened = HttpCache::new(0, budget, Some(dir.clone()));
        assert_eq!(reopened.stats().disk_entries, stats.disk_entries);
        assert!(matches!(
            reopened.get("https://example.com/0", 150),
            CacheLookup::Miss
        ));
        assert!(matches!(
            reopened.get("https://example.com/4", 150),
            CacheLookup::Fresh(_)
        ));
        reopened.clear();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clear_with_pending_writes_removes_everything() {
        let dir = temp_dir("pending-clear");
        let key = "https://example.com/pending.js";
        let cache = HttpCache::new(0, 1024 * 1024, Some(dir.clone()));
        cache.put(key, entry(key, b"pending", 100, 500));
        cache.clear();
        assert_eq!(cache_dir_files(&dir), (0, 0, 0));
        cache.flush();
        assert_eq!(cache_dir_files(&dir), (0, 0, 0));
        assert!(matches!(cache.get(key, 150), CacheLookup::Miss));
        let reopened = HttpCache::new(0, 1024 * 1024, Some(dir.clone()));
        assert_eq!(reopened.stats().disk_entries, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn trim_memory_drops_over_budget() {
        let cache = HttpCache::new(1024 * 1024, 0, None);
        cache.put("https://a/", entry("https://a/", &[b'a'; 100], 100, 500));
        assert_eq!(cache.stats().memory_entries, 1);
        cache.trim_memory();
        assert_eq!(cache.stats().memory_entries, 1);
    }

    #[test]
    fn cache_policy_directives() {
        let headers = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
            pairs
                .iter()
                .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
                .collect()
        };

        let policy =
            response_cache_policy(&headers(&[("cache-control", "max-age=120")]), None, 1000);
        assert_eq!(
            policy,
            ResponseCachePolicy {
                store: true,
                lifetime_secs: 120
            }
        );

        let policy = response_cache_policy(&headers(&[("cache-control", "no-store")]), None, 1000);
        assert!(!policy.store);

        let policy = response_cache_policy(&headers(&[("cache-control", "no-cache")]), None, 1000);
        assert!(policy.store);
        assert_eq!(policy.lifetime_secs, 0);

        let policy = response_cache_policy(&headers(&[("cache-control", "immutable")]), None, 1000);
        assert!(policy.lifetime_secs > 86_400);

        let policy = response_cache_policy(&headers(&[("vary", "*")]), None, 1000);
        assert!(!policy.store);

        let policy = response_cache_policy(
            &headers(&[("expires", "Wed, 21 Oct 2015 07:28:00 GMT")]),
            None,
            1_445_412_000,
        );
        assert_eq!(policy.lifetime_secs, 480);

        let policy = response_cache_policy(&headers(&[("content-type", "text/html")]), None, 1000);
        assert!(policy.store);
        assert_eq!(policy.lifetime_secs, 300);

        let policy = response_cache_policy(
            &headers(&[
                ("date", "Wed, 21 Oct 2015 07:28:00 GMT"),
                ("last-modified", "Wed, 21 Oct 2015 06:28:00 GMT"),
            ]),
            None,
            1_445_412_480,
        );
        assert_eq!(policy.lifetime_secs, 360);
    }

    #[test]
    fn request_flags() {
        let headers = vec![("Cache-Control".into(), "no-cache".into())];
        assert_eq!(request_cache_flags(&headers), (true, true));
        let headers = vec![("cache-control".into(), "no-store".into())];
        assert_eq!(request_cache_flags(&headers), (true, false));
        assert_eq!(request_cache_flags(&[]), (false, true));
    }
}
