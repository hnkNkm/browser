//! Two-tier (memory + disk) HTTP cache with LRU eviction and RFC 9111-style
//! freshness/validation metadata.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Condvar, Mutex};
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

/// Latest pending disk write for one cache key. Overwrites coalesce in
/// `CacheState::l2` (only one `DiskSlot` exists per key), so memory held by
/// pending bodies is bounded by the disk budget accounting.
struct PendingWrite {
    key: String,
    stem: String,
    meta: DiskMeta,
    body: Bytes,
    generation: u64,
}

enum DiskWork {
    Clear(Vec<SyncSender<()>>),
    Remove(Vec<String>),
    Write(Box<PendingWrite>),
    Flush(Vec<SyncSender<()>>),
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
    /// FIFO of cache keys with a pending disk write (coalesced per key).
    dirty: VecDeque<String>,
    /// Set of keys currently present in `dirty` (avoids duplicate queue
    /// entries when a key is overwritten before the writer runs).
    dirty_set: HashSet<String>,
    /// Stems whose disk files must be removed (evicted/collided slots).
    pending_removals: HashSet<String>,
    /// Waiters signalled once all pending writes/removals have drained.
    flush_waiters: Vec<SyncSender<()>>,
    /// Waiters signalled after every cache file has been deleted.
    clear_waiters: Vec<SyncSender<()>>,
    /// Set by `DiskWriter::drop`; the writer exits after draining pending work.
    shutdown: bool,
}

struct DiskWriter {
    state: Arc<Mutex<CacheState>>,
    wake: Arc<Condvar>,
    handle: Option<JoinHandle<()>>,
}

impl Drop for DiskWriter {
    fn drop(&mut self) {
        // Ask the writer to exit only after draining pending writes/removals.
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            state.shutdown = true;
            self.wake.notify_all();
        }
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
    /// Wakeup for the background disk writer.
    wake: Arc<Condvar>,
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
        let wake = Arc::new(Condvar::new());
        let writer = disk_dir
            .as_ref()
            .and_then(|dir| spawn_disk_writer(dir.clone(), Arc::clone(&state), Arc::clone(&wake)));
        Self {
            memory_budget,
            disk_budget,
            disk_dir,
            disk_index_loaded: AtomicBool::new(false),
            load_lock: Mutex::new(()),
            state,
            wake,
            writer,
        }
    }

    /// Whether this cache reads and writes the disk tier.
    pub(crate) fn uses_disk(&self) -> bool {
        self.disk_dir.is_some()
    }

    /// Whether the lazy disk index scan has completed.
    pub(crate) fn disk_index_loaded(&self) -> bool {
        self.disk_index_loaded.load(Ordering::Acquire)
    }

    /// Whether `put` is purely in-memory bookkeeping (no index scan, no
    /// synchronous disk fallback) and safe to call directly from async code.
    pub(crate) fn put_is_nonblocking(&self) -> bool {
        !self.uses_disk()
            || (self.disk_index_loaded.load(Ordering::Acquire) && self.writer.is_some())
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
        let mut valid_stems: HashSet<String> = HashSet::new();
        let mut body_files: Vec<(String, PathBuf)> = Vec::new();
        let mut tmp_files: Vec<PathBuf> = Vec::new();
        let mut stale_stems: HashSet<String> = HashSet::new();
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        for entry in entries.flatten() {
            let path = entry.path();
            match path.extension().and_then(|ext| ext.to_str()) {
                Some("meta") => {
                    let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
                        continue;
                    };
                    let stem = stem.to_string();
                    let Ok(meta_bytes) = std::fs::read(&path) else {
                        continue;
                    };
                    let Ok(meta) = serde_json::from_slice::<DiskMeta>(&meta_bytes) else {
                        stale_stems.insert(stem);
                        continue;
                    };
                    let body_path = dir.join(format!("{stem}.body"));
                    let body_ok = std::fs::metadata(&body_path)
                        .map(|metadata| metadata.len() == meta.body_len)
                        .unwrap_or(false);
                    if !body_ok {
                        stale_stems.insert(stem);
                        continue;
                    }
                    valid_stems.insert(stem.clone());
                    let size = usize::try_from(meta.size).unwrap_or(usize::MAX);
                    let slot = DiskSlot {
                        stem: stem.clone(),
                        meta,
                        pending: None,
                        generation: 0,
                    };
                    if let Some(previous) = state.l2.remove(&slot.meta.url) {
                        state.l2_bytes = state.l2_bytes.saturating_sub(previous_size(&previous));
                        state.stem_to_key.remove(&previous.stem);
                        stale_stems.insert(previous.stem);
                    }
                    state.l2_bytes = state.l2_bytes.saturating_add(size);
                    state
                        .stem_to_key
                        .insert(slot.stem.clone(), slot.meta.url.clone());
                    state.l2.insert(slot.meta.url.clone(), slot);
                }
                Some("body") => {
                    if let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) {
                        body_files.push((stem.to_string(), path));
                    }
                }
                Some("tmp") => tmp_files.push(path),
                _ => {}
            }
        }
        let evicted = collect_evicted_l2_locked(&mut state, self.disk_budget);
        stale_stems.extend(evicted);
        drop(state);
        // Prune corrupt metadata, bodies without matching metadata, leftover
        // temp files, superseded duplicate stems and budget-evicted entries.
        let stale: Vec<String> = stale_stems.iter().cloned().collect();
        remove_disk_stems(&dir, &stale);
        for (stem, path) in body_files {
            if !valid_stems.contains(&stem) || stale_stems.contains(&stem) {
                let _ = std::fs::remove_file(path);
            }
        }
        for path in tmp_files {
            let _ = std::fs::remove_file(path);
        }
    }

    /// Look up `key` at time `now` (Unix epoch seconds).
    pub(crate) fn get(&self, key: &str, now: u64) -> CacheLookup {
        self.ensure_disk_index();
        let (dir, stem, meta, access, generation) = {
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
            let generation = slot.generation;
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
            (dir, stem, meta, access, generation)
        };

        let body_path = dir.join(format!("{stem}.body"));
        let body = match std::fs::read(&body_path) {
            Ok(body) if body.len() as u64 == meta.body_len => Bytes::from(body),
            _ => {
                // Only evict the slot we actually tried to read; a concurrent
                // put may have replaced it with a newer pending entry.
                let removed = {
                    let mut state = self
                        .state
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner());
                    let matches = state.l2.get(key).is_some_and(|slot| {
                        slot.stem == stem && slot.generation == generation && slot.pending.is_none()
                    });
                    if matches {
                        state.l2.remove(key).inspect(|removed| {
                            state.l2_bytes = state.l2_bytes.saturating_sub(previous_size(removed));
                            if state
                                .stem_to_key
                                .get(&removed.stem)
                                .is_some_and(|k| k == key)
                            {
                                state.stem_to_key.remove(&removed.stem);
                            }
                        })
                    } else {
                        None
                    }
                };
                if removed.is_some() {
                    remove_disk_stems(&dir, std::slice::from_ref(&stem));
                }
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
        if let Some(slot) = state.l2.get_mut(key)
            && slot.stem == stem
            && slot.generation == generation
        {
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
        let dir = {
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
            // O(1) collision detection with a different key. The collided
            // stem is reused by the new write, so no file removal is queued.
            if let Some(old_key) = state.stem_to_key.get(&stem)
                && old_key != key
            {
                let old_key = old_key.clone();
                if let Some(removed) = state.l2.remove(&old_key) {
                    state.l2_bytes = state.l2_bytes.saturating_sub(previous_size(&removed));
                }
                state.stem_to_key.remove(&stem);
            }
            // Replacing the same key: drop the previous slot's accounting.
            // The previous pending write (if any) is superseded in place.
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
                    meta,
                    pending: Some(Arc::clone(&entry)),
                    generation,
                },
            );
            // A new slot now owns this stem; cancel any queued removal.
            state.pending_removals.remove(&stem);
            let evicted = collect_evicted_l2_locked(&mut state, self.disk_budget);
            state.pending_removals.extend(evicted);
            if state.dirty_set.insert(key.to_string()) {
                state.dirty.push_back(key.to_string());
            }
            dir
        };
        // Non-blocking: overwrites coalesce in the shared state and the
        // writer drains at its own pace. Memory for pending bodies is bounded
        // by the disk budget because every pending slot counts toward it.
        if let Some(writer) = &self.writer {
            writer.wake.notify_one();
        } else {
            drain_pending_disk_sync(&dir, &self.state);
        }
    }

    /// Wait until every previously queued disk write/removal has completed.
    #[cfg(test)]
    pub(crate) fn flush(&self) {
        if self.writer.is_none() {
            return;
        }
        let (ack_tx, ack_rx) = sync_channel::<()>(1);
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            state.flush_waiters.push(ack_tx);
        }
        self.wake.notify_all();
        let _ = ack_rx.recv();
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
    ///
    /// Memory (L1/L2 index, pending writes and pending removals) is cleared
    /// synchronously, so a saturated write-back cannot delay the clear and
    /// stale in-flight writes are discarded (their generation no longer
    /// matches any slot and `finish_disk_write` removes their files). The
    /// call still waits for the background writer to delete the disk files,
    /// preserving the synchronous `clear_http_cache` contract. The lazy disk
    /// index scan is skipped: the files are deleted directly, so there is no
    /// need to parse metadata first.
    pub(crate) fn clear(&self) {
        let Some(dir) = self.disk_dir.clone() else {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            state.l1.clear();
            state.l1_bytes = 0;
            state.l2.clear();
            state.stem_to_key.clear();
            state.l2_bytes = 0;
            state.dirty.clear();
            state.dirty_set.clear();
            state.pending_removals.clear();
            return;
        };
        let ack_rx = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            state.l1.clear();
            state.l1_bytes = 0;
            state.l2.clear();
            state.stem_to_key.clear();
            state.l2_bytes = 0;
            state.dirty.clear();
            state.dirty_set.clear();
            state.pending_removals.clear();
            if self.writer.is_some() {
                let (ack_tx, ack_rx) = sync_channel::<()>(1);
                state.clear_waiters.push(ack_tx);
                Some(ack_rx)
            } else {
                None
            }
        };
        if let Some(ack_rx) = ack_rx {
            self.wake.notify_all();
            let _ = ack_rx.recv();
            return;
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

fn take_pending_write(state: &mut CacheState) -> Option<PendingWrite> {
    while let Some(key) = state.dirty.pop_front() {
        state.dirty_set.remove(&key);
        let Some(slot) = state.l2.get(&key) else {
            continue;
        };
        let Some(entry) = &slot.pending else {
            continue;
        };
        return Some(PendingWrite {
            key,
            stem: slot.stem.clone(),
            meta: slot.meta.clone(),
            body: entry.body.clone(),
            generation: slot.generation,
        });
    }
    None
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
    if let Err(error) = std::fs::write(&body_tmp, body) {
        let _ = std::fs::remove_file(&body_tmp);
        return Err(error);
    }
    if let Err(error) = std::fs::rename(&body_tmp, &body_path) {
        let _ = std::fs::remove_file(&body_tmp);
        return Err(error);
    }

    let meta_tmp = dir.join(format!("{stem}.meta.tmp"));
    let meta_path = dir.join(format!("{stem}.meta"));
    let meta_json = serde_json::to_vec(meta)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    if let Err(error) = std::fs::write(&meta_tmp, meta_json) {
        let _ = std::fs::remove_file(&meta_tmp);
        let _ = std::fs::remove_file(&body_path);
        return Err(error);
    }
    if let Err(error) = std::fs::rename(&meta_tmp, &meta_path) {
        let _ = std::fs::remove_file(&meta_tmp);
        let _ = std::fs::remove_file(&meta_path);
        let _ = std::fs::remove_file(&body_path);
        return Err(error);
    }
    Ok(())
}

fn spawn_disk_writer(
    dir: PathBuf,
    state: Arc<Mutex<CacheState>>,
    wake: Arc<Condvar>,
) -> Option<DiskWriter> {
    let thread_state = Arc::clone(&state);
    let thread_wake = Arc::clone(&wake);
    let handle = std::thread::Builder::new()
        .name("browser-net-cache".to_string())
        .spawn(move || run_disk_writer(dir, thread_state, thread_wake));
    match handle {
        Ok(handle) => Some(DiskWriter {
            state,
            wake,
            handle: Some(handle),
        }),
        Err(error) => {
            tracing::warn!(?error, "failed to start HTTP cache writer thread");
            None
        }
    }
}

fn run_disk_writer(dir: PathBuf, state: Arc<Mutex<CacheState>>, wake: Arc<Condvar>) {
    loop {
        let work = {
            let mut guard = state.lock().unwrap_or_else(|poison| poison.into_inner());
            loop {
                if !guard.clear_waiters.is_empty() {
                    break DiskWork::Clear(std::mem::take(&mut guard.clear_waiters));
                }
                if let Some(write) = take_pending_write(&mut guard) {
                    break DiskWork::Write(Box::new(write));
                }
                if !guard.pending_removals.is_empty() {
                    break DiskWork::Remove(guard.pending_removals.drain().collect());
                }
                if !guard.flush_waiters.is_empty() {
                    break DiskWork::Flush(std::mem::take(&mut guard.flush_waiters));
                }
                if guard.shutdown {
                    return;
                }
                guard = wake
                    .wait(guard)
                    .unwrap_or_else(|poison| poison.into_inner());
            }
        };
        perform_disk_work(&dir, &state, work);
    }
}

fn drain_pending_disk_sync(dir: &Path, state: &Mutex<CacheState>) {
    loop {
        let work = {
            let mut guard = state.lock().unwrap_or_else(|poison| poison.into_inner());
            if let Some(write) = take_pending_write(&mut guard) {
                DiskWork::Write(Box::new(write))
            } else if !guard.pending_removals.is_empty() {
                DiskWork::Remove(guard.pending_removals.drain().collect())
            } else if !guard.flush_waiters.is_empty() {
                DiskWork::Flush(std::mem::take(&mut guard.flush_waiters))
            } else {
                break;
            }
        };
        perform_disk_work(dir, state, work);
    }
}

fn perform_disk_work(dir: &Path, state: &Mutex<CacheState>, work: DiskWork) {
    match work {
        DiskWork::Clear(waiters) => {
            remove_all_cache_files(dir);
            for ack in waiters {
                let _ = ack.send(());
            }
        }
        DiskWork::Remove(stems) => remove_disk_stems(dir, &stems),
        DiskWork::Flush(waiters) => {
            for ack in waiters {
                let _ = ack.send(());
            }
        }
        DiskWork::Write(write) => finish_disk_write(dir, state, *write),
    }
}

fn finish_disk_write(dir: &Path, state: &Mutex<CacheState>, write: PendingWrite) {
    match write_disk_entry(dir, &write.stem, &write.meta, &write.body) {
        Ok(()) => {
            let matched = {
                let mut guard = state.lock().unwrap_or_else(|poison| poison.into_inner());
                if let Some(slot) = guard.l2.get_mut(&write.key)
                    && slot.stem == write.stem
                    && slot.generation == write.generation
                {
                    slot.pending = None;
                    true
                } else {
                    false
                }
            };
            if !matched {
                // The slot was evicted, cleared or superseded while the write
                // was in flight; do not leave orphan files behind.
                remove_disk_stems(dir, std::slice::from_ref(&write.stem));
            }
        }
        Err(error) => {
            tracing::debug!(?error, "failed to write HTTP disk cache entry");
            {
                let mut guard = state.lock().unwrap_or_else(|poison| poison.into_inner());
                let matches = guard.l2.get(&write.key).is_some_and(|slot| {
                    slot.stem == write.stem && slot.generation == write.generation
                });
                if matches && let Some(removed) = guard.l2.remove(&write.key) {
                    guard.l2_bytes = guard.l2_bytes.saturating_sub(previous_size(&removed));
                    if guard
                        .stem_to_key
                        .get(&removed.stem)
                        .is_some_and(|key| key == &write.key)
                    {
                        guard.stem_to_key.remove(&removed.stem);
                    }
                }
            }
            remove_disk_stems(dir, std::slice::from_ref(&write.stem));
        }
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
    fn saturated_puts_coalesce_and_keep_latest_body() {
        let dir = temp_dir("saturation");
        let budget = 4 * 1024 * 1024;
        let cache = HttpCache::new(0, budget, Some(dir.clone()));
        let hot = "https://example.com/hot";
        for index in 0..1000 {
            cache.put(hot, entry(hot, format!("v{index}").as_bytes(), 100, 500));
        }
        for index in 0..300 {
            let key = format!("https://example.com/{index}");
            cache.put(&key, entry(&key, &[b'x'; 64], 100, 500));
        }
        let stats = cache.stats();
        assert_eq!(stats.disk_entries, 301);
        assert!(stats.disk_bytes <= budget);
        match cache.get(hot, 150) {
            CacheLookup::Fresh(hit) => assert_eq!(hit.body.as_ref(), b"v999"),
            _ => panic!("expected latest coalesced pending body"),
        }
        cache.flush();
        assert_eq!(cache_dir_files(&dir), (301, 301, 0));
        let reopened = HttpCache::new(0, budget, Some(dir.clone()));
        assert_eq!(reopened.stats().disk_entries, 301);
        match reopened.get(hot, 150) {
            CacheLookup::Fresh(hit) => assert_eq!(hit.body.as_ref(), b"v999"),
            _ => panic!("expected latest coalesced body on disk"),
        }
        reopened.clear();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_failure_drops_pending_slot_and_cleans_up() {
        let dir = temp_dir("write-failure");
        std::fs::create_dir_all(&dir).unwrap();
        let not_a_dir = dir.join("cache-as-file");
        std::fs::write(&not_a_dir, b"not a directory").unwrap();
        let cache = HttpCache::new(0, 1024 * 1024, Some(not_a_dir.clone()));
        let key = "https://example.com/fail.js";
        cache.put(key, entry(key, b"body", 100, 500));
        assert_eq!(cache.stats().disk_entries, 1);
        assert_eq!(
            cache.stats().disk_bytes,
            entry(key, b"body", 100, 500).size()
        );
        cache.flush();
        let stats = cache.stats();
        assert_eq!(stats.disk_entries, 0);
        assert_eq!(stats.disk_bytes, 0);
        assert!(matches!(cache.get(key, 150), CacheLookup::Miss));
        // Only the sentinel file remains in the temp directory.
        let entries: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name())
            .collect();
        assert_eq!(entries, vec![std::ffi::OsString::from("cache-as-file")]);
        drop(cache);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clear_before_disk_index_load_deletes_files_without_scanning() {
        let dir = temp_dir("clear-unloaded");
        let key = "https://example.com/unloaded.js";
        {
            let cache = HttpCache::new(0, 1024 * 1024, Some(dir.clone()));
            cache.put(key, entry(key, b"body", 100, 500));
            cache.flush();
        }
        // Orphan temp/body files that a direct file sweep must also remove.
        std::fs::write(dir.join("00000000000000aa.tmp"), b"junk").unwrap();
        std::fs::write(dir.join("00000000000000bb.body"), b"orphan").unwrap();
        let cache = HttpCache::new(0, 1024 * 1024, Some(dir.clone()));
        assert!(!cache.disk_index_loaded());
        cache.clear();
        assert_eq!(cache_dir_files(&dir), (0, 0, 0));
        assert!(
            !cache.disk_index_loaded(),
            "clear must not trigger the lazy metadata scan"
        );
        // The next access scans the now-empty directory.
        assert_eq!(cache.stats().disk_entries, 0);
        assert!(cache.disk_index_loaded());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn disk_index_prunes_orphans_and_temp_files() {
        let dir = temp_dir("orphans");
        let key = "https://example.com/keep.js";
        {
            let cache = HttpCache::new(0, 1024 * 1024, Some(dir.clone()));
            cache.put(key, entry(key, b"keep", 100, 500));
            cache.flush();
        }
        std::fs::write(dir.join("00000000000000aa.tmp"), b"junk").unwrap();
        std::fs::write(dir.join("00000000000000bb.body"), b"orphan").unwrap();
        std::fs::write(dir.join("00000000000000cc.meta"), b"{bad").unwrap();
        std::fs::write(dir.join("00000000000000cc.body"), b"bad").unwrap();

        let cache = HttpCache::new(0, 1024 * 1024, Some(dir.clone()));
        assert_eq!(cache.stats().disk_entries, 1);
        assert_eq!(cache_dir_files(&dir), (1, 1, 0));
        match cache.get(key, 150) {
            CacheLookup::Fresh(hit) => assert_eq!(hit.body.as_ref(), b"keep"),
            _ => panic!("expected valid entry to survive orphan pruning"),
        }
        cache.clear();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_in_flight_write_is_discarded_after_clear() {
        let dir = temp_dir("stale-write");
        std::fs::create_dir_all(&dir).unwrap();
        let key = "https://example.com/stale";
        let stem = format!("{:016x}", fnv1a64(key.as_bytes()));
        let meta = DiskMeta {
            url: key.to_string(),
            final_url: key.to_string(),
            status: 200,
            headers: vec![],
            stored_at: 100,
            expires_at: 500,
            etag: None,
            last_modified: None,
            body_len: 4,
            size: 100,
            last_access: 1,
        };
        let write = |generation: u64| PendingWrite {
            key: key.to_string(),
            stem: stem.clone(),
            meta: meta.clone(),
            body: Bytes::from_static(b"body"),
            generation,
        };

        // State cleared by `clear()`: the in-flight write no longer matches
        // any slot, so its files are removed instead of becoming orphans.
        write_disk_entry(&dir, &stem, &meta, b"body").unwrap();
        let cleared = Mutex::new(CacheState::default());
        finish_disk_write(&dir, &cleared, write(1));
        assert!(!dir.join(format!("{stem}.meta")).exists());
        assert!(!dir.join(format!("{stem}.body")).exists());
        assert!(cleared.lock().unwrap().l2.is_empty());

        // A matching live slot keeps its files and clears the pending marker.
        let mut live = CacheState::default();
        live.l2.insert(
            key.to_string(),
            DiskSlot {
                stem: stem.clone(),
                meta: meta.clone(),
                pending: Some(Arc::new(entry(key, b"body", 100, 500))),
                generation: 7,
            },
        );
        let live = Mutex::new(live);
        write_disk_entry(&dir, &stem, &meta, b"body").unwrap();
        finish_disk_write(&dir, &live, write(7));
        assert!(dir.join(format!("{stem}.meta")).is_file());
        assert!(dir.join(format!("{stem}.body")).is_file());
        assert!(live.lock().unwrap().l2.get(key).unwrap().pending.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clear_with_saturated_pending_writes_leaves_no_files_after_drop() {
        let dir = temp_dir("saturated-clear");
        let budget = 4 * 1024 * 1024;
        {
            let cache = HttpCache::new(0, budget, Some(dir.clone()));
            for index in 0..500 {
                let key = format!("https://example.com/{index}");
                cache.put(&key, entry(&key, b"old", 100, 500));
            }
            for index in 0..500 {
                let key = format!("https://example.com/{index}");
                cache.put(&key, entry(&key, b"new", 100, 500));
            }
            cache.clear();
            let stats = cache.stats();
            assert_eq!(stats.disk_entries, 0);
            assert_eq!(stats.disk_bytes, 0);
            assert_eq!(cache_dir_files(&dir), (0, 0, 0));
            assert!(matches!(
                cache.get("https://example.com/0", 150),
                CacheLookup::Miss
            ));
        }
        assert_eq!(cache_dir_files(&dir), (0, 0, 0));
        let reopened = HttpCache::new(0, budget, Some(dir.clone()));
        assert_eq!(reopened.stats().disk_entries, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn drop_drains_saturated_pending_writes() {
        let dir = temp_dir("drop-drain");
        let budget = 4 * 1024 * 1024;
        {
            let cache = HttpCache::new(0, budget, Some(dir.clone()));
            for index in 0..200 {
                let key = format!("https://example.com/{index}");
                cache.put(&key, entry(&key, &[b'y'; 32], 100, 500));
            }
            // Drop without flush: the writer drains pending persistence.
        }
        assert_eq!(cache_dir_files(&dir), (200, 200, 0));
        let reopened = HttpCache::new(0, budget, Some(dir.clone()));
        assert_eq!(reopened.stats().disk_entries, 200);
        match reopened.get("https://example.com/199", 150) {
            CacheLookup::Fresh(hit) => assert_eq!(hit.body.as_ref(), &[b'y'; 32]),
            _ => panic!("expected drained disk entry"),
        }
        reopened.clear();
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
