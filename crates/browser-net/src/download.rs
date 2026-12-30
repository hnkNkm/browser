//! Streaming downloads with safe filenames, progress events, cancellation and
//! optional `browser-storage` persistence (docs/04 §3).

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use browser_common::{ResourceType, Url};
use browser_storage::{DownloadStatus as StorageDownloadStatus, Storage};
use http_body_util::BodyExt;
use tokio::io::AsyncWriteExt;
use tokio::sync::broadcast;

use crate::client::{NetClient, StreamingResponse, collect_headers, connection_close};
use crate::error::NetError;
use crate::request::{CancellationToken, FetchRequest};
use crate::util::{
    header_value, parse_content_disposition_filename, parse_content_type, percent_decode,
};

/// Stable download identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DownloadId(pub u64);

impl std::fmt::Display for DownloadId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "DownloadId({})", self.0)
    }
}

/// Lifecycle state of a download.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadState {
    /// Currently transferring.
    InProgress,
    /// Finished and renamed into place.
    Completed,
    /// Cancelled and temporary file removed.
    Cancelled,
    /// Failed and temporary file removed.
    Failed,
}

/// Point-in-time status of a download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadStatusSnapshot {
    /// Download id.
    pub id: DownloadId,
    /// Source URL (final URL after redirects once known).
    pub url: Url,
    /// Destination path (empty until response headers are received).
    pub file_path: PathBuf,
    /// Current lifecycle state.
    pub state: DownloadState,
    /// Bytes written so far.
    pub received_bytes: u64,
    /// Expected total bytes, when advertised by the server.
    pub total_bytes: Option<u64>,
    /// Recent transfer speed in bytes per second.
    pub speed_bps: u64,
}

/// Events published by [`DownloadManager`].
#[derive(Debug, Clone)]
pub enum DownloadEvent {
    /// Download started and the temporary file was reserved.
    Started {
        /// Download id.
        id: DownloadId,
        /// Final URL being downloaded.
        url: Url,
        /// Final destination path (created when the download completes).
        file_path: PathBuf,
        /// Expected total bytes (`Content-Length`), when known.
        total_bytes: Option<u64>,
    },
    /// Bytes were written to the temporary file.
    Progress {
        /// Download id.
        id: DownloadId,
        /// Bytes received so far.
        received: u64,
        /// Expected total bytes, when known.
        total: Option<u64>,
        /// Recent transfer speed in bytes per second.
        speed_bps: u64,
    },
    /// Download completed and the `.part` file was renamed atomically.
    Completed {
        /// Download id.
        id: DownloadId,
        /// Final destination path.
        file_path: PathBuf,
        /// Total bytes written.
        total_bytes: u64,
    },
    /// Download was cancelled by the user.
    Cancelled {
        /// Download id.
        id: DownloadId,
    },
    /// Download failed.
    Failed {
        /// Download id.
        id: DownloadId,
        /// Failure cause.
        error: NetError,
    },
}

/// Sanitize an untrusted filename (Content-Disposition, URL path, suggestion).
///
/// Strips path separators, `..`, control characters, leading dots/spaces and
/// trailing dots/spaces, neutralizes Windows reserved device names and caps
/// the name at 200 characters. Falls back to `"download"`.
pub fn sanitize_filename(input: &str) -> String {
    let component = input.rsplit(['/', '\\']).next().unwrap_or("").trim();
    let mut cleaned = String::with_capacity(component.len());
    for ch in component.chars() {
        if ch == '\0' || ch.is_control() {
            continue;
        }
        match ch {
            '/' | '\\' | '<' | '>' | ':' | '"' | '|' | '?' | '*' => cleaned.push('_'),
            _ => cleaned.push(ch),
        }
    }
    while cleaned.contains("..") {
        cleaned = cleaned.replace("..", ".");
    }
    let trim = |value: &str| {
        value
            .trim_matches(|ch: char| ch == '.' || ch == ' ')
            .to_string()
    };
    let mut name = trim(&cleaned);
    if name.chars().count() > 200 {
        name = name.chars().take(200).collect();
        name = trim(&name);
    }
    if name.is_empty() {
        return "download".to_string();
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    if is_windows_reserved(&stem) {
        name = format!("_{name}");
    }
    if name.is_empty() {
        "download".to_string()
    } else {
        name
    }
}

fn is_windows_reserved(stem: &str) -> bool {
    matches!(stem, "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit()
            && stem.as_bytes()[3] != b'0')
}

/// Pick a non-existing destination path inside `dir`, suffixing ` (1)`, ` (2)`,
/// … before the extension when needed.
pub fn unique_path(dir: &Path, filename: &str) -> PathBuf {
    let safe = sanitize_filename(filename);
    let candidate = dir.join(&safe);
    if !candidate.exists() {
        return candidate;
    }
    let (stem, extension) = split_extension(&safe);
    for counter in 1..100_000u32 {
        let name = match extension {
            Some(ext) => format!("{stem} ({counter}).{ext}"),
            None => format!("{stem} ({counter})"),
        };
        let candidate = dir.join(name);
        if !candidate.exists() {
            return candidate;
        }
    }
    let suffix = counter_suffix();
    let fallback = match extension {
        Some(ext) => format!("{stem} ({}-{suffix}).{ext}", std::process::id()),
        None => format!("{stem} ({}-{suffix})", std::process::id()),
    };
    dir.join(fallback)
}

fn counter_suffix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0)
}

fn split_extension(filename: &str) -> (&str, Option<&str>) {
    match filename.rfind('.') {
        Some(index) if index > 0 && index + 1 < filename.len() => {
            (&filename[..index], Some(&filename[index + 1..]))
        }
        _ => (filename, None),
    }
}

fn part_path_for(final_path: &Path) -> PathBuf {
    let mut os = OsString::from(final_path.as_os_str());
    os.push(".part");
    PathBuf::from(os)
}

struct ManagerInner {
    client: NetClient,
    dir: PathBuf,
    storage: Option<Arc<Mutex<Storage>>>,
    next_id: AtomicU64,
    states: Mutex<HashMap<DownloadId, DownloadStatusSnapshot>>,
    cancels: Mutex<HashMap<DownloadId, CancellationToken>>,
    events: broadcast::Sender<DownloadEvent>,
}

impl ManagerInner {
    fn emit(&self, event: DownloadEvent) {
        let _ = self.events.send(event);
    }

    fn update_state(&self, id: DownloadId, update: impl FnOnce(&mut DownloadStatusSnapshot)) {
        let mut states = self
            .states
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if let Some(snapshot) = states.get_mut(&id) {
            update(snapshot);
        }
    }
}

enum DownloadOutcome {
    Completed {
        file_path: PathBuf,
        total_bytes: u64,
    },
    Cancelled,
    Failed(NetError),
}

/// Manages streaming downloads through a shared [`NetClient`].
#[derive(Clone)]
pub struct DownloadManager {
    inner: Arc<ManagerInner>,
}

impl DownloadManager {
    /// Create a manager writing downloads into `dir` (created on first use).
    pub fn new(client: NetClient, dir: PathBuf) -> Self {
        Self::create(client, dir, None)
    }

    /// Create a manager that also records download history in `storage`.
    pub fn with_storage(client: NetClient, dir: PathBuf, storage: Arc<Mutex<Storage>>) -> Self {
        Self::create(client, dir, Some(storage))
    }

    fn create(client: NetClient, dir: PathBuf, storage: Option<Arc<Mutex<Storage>>>) -> Self {
        let (events, _) = broadcast::channel(256);
        Self {
            inner: Arc::new(ManagerInner {
                client,
                dir,
                storage,
                next_id: AtomicU64::new(1),
                states: Mutex::new(HashMap::new()),
                cancels: Mutex::new(HashMap::new()),
                events,
            }),
        }
    }

    /// Subscribe to download events. Late subscribers only see later events;
    /// use [`Self::status`] for current state.
    pub fn subscribe(&self) -> broadcast::Receiver<DownloadEvent> {
        self.inner.events.subscribe()
    }

    /// Current status snapshot for `id`.
    pub fn status(&self, id: DownloadId) -> Option<DownloadStatusSnapshot> {
        let states = self
            .inner
            .states
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        states.get(&id).cloned()
    }

    /// Snapshots of all in-progress downloads.
    pub fn list_active(&self) -> Vec<DownloadStatusSnapshot> {
        let states = self
            .inner
            .states
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let mut active: Vec<DownloadStatusSnapshot> = states
            .values()
            .filter(|snapshot| snapshot.state == DownloadState::InProgress)
            .cloned()
            .collect();
        active.sort_by_key(|snapshot| snapshot.id);
        active
    }

    /// Cancel an in-progress download. Returns false when `id` is unknown or
    /// already finished.
    pub fn cancel(&self, id: DownloadId) -> bool {
        let cancels = self
            .inner
            .cancels
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        match cancels.get(&id) {
            Some(token) => {
                token.cancel();
                true
            }
            None => false,
        }
    }

    /// Blocked URLs fail immediately before any socket is opened.
    pub fn start(
        &self,
        url: Url,
        suggested_filename: Option<String>,
        source_url: Option<Url>,
    ) -> Result<DownloadId, NetError> {
        if !matches!(url.scheme(), "http" | "https") {
            return Err(NetError::UnsupportedScheme(url.scheme().to_string()));
        }
        let blocker_source = source_url.clone().unwrap_or_else(|| url.clone());
        self.inner
            .client
            .check_blocked(&url, &blocker_source, ResourceType::Document)?;

        let id = DownloadId(self.inner.next_id.fetch_add(1, Ordering::SeqCst));
        let token = CancellationToken::new();
        {
            let mut cancels = self
                .inner
                .cancels
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            cancels.insert(id, token.clone());
        }
        {
            let mut states = self
                .inner
                .states
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            states.insert(
                id,
                DownloadStatusSnapshot {
                    id,
                    url: url.clone(),
                    file_path: PathBuf::new(),
                    state: DownloadState::InProgress,
                    received_bytes: 0,
                    total_bytes: None,
                    speed_bps: 0,
                },
            );
        }

        let inner = Arc::clone(&self.inner);
        let task_inner = Arc::clone(&self.inner);
        let spawned = inner.client.spawn(async move {
            let outcome = run_download(
                Arc::clone(&task_inner),
                id,
                url,
                suggested_filename,
                source_url,
                token,
            )
            .await;
            finish_download(&task_inner, id, outcome);
        });
        if spawned.is_none() {
            finish_download(
                &self.inner,
                id,
                DownloadOutcome::Failed(NetError::Other("network client is shut down".to_string())),
            );
        }
        Ok(id)
    }
}

fn finish_download(inner: &ManagerInner, id: DownloadId, outcome: DownloadOutcome) {
    {
        let mut cancels = inner
            .cancels
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        cancels.remove(&id);
    }
    match outcome {
        DownloadOutcome::Completed {
            file_path,
            total_bytes,
        } => {
            inner.update_state(id, |snapshot| {
                snapshot.file_path = file_path.clone();
                snapshot.received_bytes = total_bytes;
                snapshot.total_bytes = Some(total_bytes);
                snapshot.speed_bps = 0;
                snapshot.state = DownloadState::Completed;
            });
            inner.emit(DownloadEvent::Completed {
                id,
                file_path,
                total_bytes,
            });
        }
        DownloadOutcome::Cancelled => {
            inner.update_state(id, |snapshot| {
                snapshot.speed_bps = 0;
                snapshot.state = DownloadState::Cancelled;
            });
            inner.emit(DownloadEvent::Cancelled { id });
        }
        DownloadOutcome::Failed(error) => {
            inner.update_state(id, |snapshot| {
                snapshot.speed_bps = 0;
                snapshot.state = DownloadState::Failed;
            });
            inner.emit(DownloadEvent::Failed { id, error });
        }
    }
}

async fn run_download(
    inner: Arc<ManagerInner>,
    id: DownloadId,
    url: Url,
    suggested_filename: Option<String>,
    source_url: Option<Url>,
    token: CancellationToken,
) -> DownloadOutcome {
    let mut req = FetchRequest::document(url.clone())
        .with_header("accept-encoding", "identity")
        .with_bypass_cache(true)
        .with_cancellation(token.clone());
    if let Some(source) = source_url.clone() {
        req = req.with_source_url(source);
    }
    let document_source = req.source_url.clone();
    let blocker_source = document_source.clone().unwrap_or_else(|| url.clone());

    let timeout = inner.client.request_timeout();
    let open_result = {
        let cancel = token.clone();
        let open_future =
            inner
                .client
                .open_stream(&req, &[], document_source.as_ref(), &blocker_source);
        tokio::select! {
            biased;
            _ = cancel.wait() => return DownloadOutcome::Cancelled,
            result = async {
                match timeout {
                    Some(duration) => tokio::time::timeout(duration, open_future)
                        .await
                        .map_err(|_| NetError::Timeout)?,
                    None => open_future.await,
                }
            } => result,
        }
    };
    let StreamingResponse {
        final_url,
        response,
        lease,
        https_fallback: _,
        redirected: _,
    } = match open_result {
        Ok(stream) => stream,
        Err(error) => return DownloadOutcome::Failed(error),
    };

    let status = response.status().as_u16();
    if !(200..=299).contains(&status) {
        drop(response);
        drop(lease);
        return DownloadOutcome::Failed(NetError::Http(status));
    }
    let headers = collect_headers(response.headers());
    let keep_alive = !connection_close(&headers);
    let encoding = header_value(&headers, "content-encoding")
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| !value.is_empty() && value != "identity");
    if encoding.is_some() {
        drop(response);
        drop(lease);
        return DownloadOutcome::Failed(NetError::Network(
            "server sent an encoded body despite Accept-Encoding: identity".to_string(),
        ));
    }
    let total_bytes =
        header_value(&headers, "content-length").and_then(|value| value.trim().parse::<u64>().ok());
    let mime_type = header_value(&headers, "content-type")
        .and_then(|value| parse_content_type(value).0)
        .unwrap_or_default();
    let filename = suggested_filename
        .filter(|name| !name.trim().is_empty())
        .or_else(|| {
            header_value(&headers, "content-disposition")
                .and_then(parse_content_disposition_filename)
        })
        .or_else(|| filename_from_url(&final_url))
        .unwrap_or_else(|| "download".to_string());
    let safe_name = sanitize_filename(&filename);

    if let Err(error) = tokio::fs::create_dir_all(&inner.dir).await {
        drop(response);
        drop(lease);
        return DownloadOutcome::Failed(NetError::FileIo(format!(
            "{}: {error}",
            inner.dir.display()
        )));
    }
    let (file_path, mut file) = match reserve_download_file(&inner.dir, &safe_name).await {
        Ok(pair) => pair,
        Err(error) => {
            drop(response);
            drop(lease);
            return DownloadOutcome::Failed(error);
        }
    };
    let part_path = part_path_for(&file_path);

    inner.update_state(id, |snapshot| {
        snapshot.url = final_url.clone();
        snapshot.file_path = file_path.clone();
        snapshot.total_bytes = total_bytes;
    });
    inner.emit(DownloadEvent::Started {
        id,
        url: final_url.clone(),
        file_path: file_path.clone(),
        total_bytes,
    });

    let storage_record_id =
        record_storage_start(&inner, &final_url, &file_path, &mime_type, total_bytes).await;

    let mut body = response.into_body();
    let mut received: u64 = 0;
    let mut last_storage_bytes: u64 = 0;
    let started = Instant::now();
    let mut last_storage_update = started;
    let mut failure: Option<NetError> = None;

    loop {
        let cancel = token.clone();
        let frame_future = body.frame();
        let frame_result = tokio::select! {
            biased;
            _ = cancel.wait() => {
                failure = Some(NetError::Cancelled);
                break;
            }
            result = async {
                match timeout {
                    Some(duration) => tokio::time::timeout(duration, frame_future)
                        .await
                        .map_err(|_| NetError::Timeout),
                    None => Ok(frame_future.await),
                }
            } => result,
        };
        let frame = match frame_result {
            Ok(frame) => frame,
            Err(error) => {
                failure = Some(error);
                break;
            }
        };
        let Some(frame) = frame else {
            break;
        };
        let frame = match frame {
            Ok(frame) => frame,
            Err(error) => {
                failure = Some(NetError::Network(format!("response body error: {error}")));
                break;
            }
        };
        let Ok(data) = frame.into_data() else {
            continue;
        };
        if data.is_empty() {
            continue;
        }
        if let Err(error) = file.write_all(&data).await {
            failure = Some(NetError::FileIo(format!(
                "{}: {error}",
                part_path.display()
            )));
            break;
        }
        received = received.saturating_add(data.len() as u64);
        let elapsed_ms = started.elapsed().as_millis().max(1) as u64;
        let speed_bps = received.saturating_mul(1000) / elapsed_ms;
        inner.update_state(id, |snapshot| {
            snapshot.received_bytes = received;
            snapshot.speed_bps = speed_bps;
        });
        inner.emit(DownloadEvent::Progress {
            id,
            received,
            total: total_bytes,
            speed_bps,
        });
        if received.saturating_sub(last_storage_bytes) >= 512 * 1024
            && last_storage_update.elapsed().as_millis() >= 250
        {
            update_storage_progress(&inner, storage_record_id, received, total_bytes).await;
            last_storage_bytes = received;
            last_storage_update = Instant::now();
        }
    }

    if let Some(error) = failure {
        drop(file);
        let _ = tokio::fs::remove_file(&part_path).await;
        let (storage_status, message) = match &error {
            NetError::Cancelled => (StorageDownloadStatus::Cancelled, None),
            other => (StorageDownloadStatus::Failed, Some(other.to_string())),
        };
        finish_storage(
            &inner,
            storage_record_id,
            storage_status,
            message.as_deref(),
            received,
            total_bytes,
        )
        .await;
        return if matches!(error, NetError::Cancelled) {
            DownloadOutcome::Cancelled
        } else {
            DownloadOutcome::Failed(error)
        };
    }

    if let Err(error) = file.flush().await {
        drop(file);
        let _ = tokio::fs::remove_file(&part_path).await;
        let error = NetError::FileIo(format!("{}: {error}", part_path.display()));
        finish_storage(
            &inner,
            storage_record_id,
            StorageDownloadStatus::Failed,
            Some(&error.to_string()),
            received,
            total_bytes,
        )
        .await;
        return DownloadOutcome::Failed(error);
    }
    drop(file);
    if let Err(error) = tokio::fs::rename(&part_path, &file_path).await {
        let _ = tokio::fs::remove_file(&part_path).await;
        let error = NetError::FileIo(format!(
            "{} -> {}: {error}",
            part_path.display(),
            file_path.display()
        ));
        finish_storage(
            &inner,
            storage_record_id,
            StorageDownloadStatus::Failed,
            Some(&error.to_string()),
            received,
            total_bytes,
        )
        .await;
        return DownloadOutcome::Failed(error);
    }
    lease.finish(keep_alive);
    finish_storage(
        &inner,
        storage_record_id,
        StorageDownloadStatus::Completed,
        None,
        received,
        Some(received),
    )
    .await;
    DownloadOutcome::Completed {
        file_path,
        total_bytes: received,
    }
}

async fn reserve_download_file(
    dir: &Path,
    safe_name: &str,
) -> Result<(PathBuf, tokio::fs::File), NetError> {
    let (stem, extension) = split_extension(safe_name);
    for counter in 0u32..100_000 {
        let name = if counter == 0 {
            safe_name.to_string()
        } else {
            match extension {
                Some(ext) => format!("{stem} ({counter}).{ext}"),
                None => format!("{stem} ({counter})"),
            }
        };
        let final_path = dir.join(name);
        if final_path.exists() {
            continue;
        }
        let part_path = part_path_for(&final_path);
        match tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&part_path)
            .await
        {
            Ok(file) => return Ok((final_path, file)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(NetError::FileIo(format!(
                    "{}: {error}",
                    part_path.display()
                )));
            }
        }
    }
    Err(NetError::FileIo(
        "could not allocate a unique download filename".to_string(),
    ))
}

fn filename_from_url(url: &Url) -> Option<String> {
    let segment = url.path_segments()?.rfind(|part| !part.is_empty())?;
    let decoded = String::from_utf8_lossy(&percent_decode(segment)).into_owned();
    let trimmed = decoded.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

async fn record_storage_start(
    inner: &ManagerInner,
    url: &Url,
    file_path: &Path,
    mime_type: &str,
    total_bytes: Option<u64>,
) -> Option<i64> {
    let storage = inner.storage.as_ref().cloned()?;
    let url = url.as_str().to_string();
    let file_path = file_path.to_string_lossy().into_owned();
    let mime_type = mime_type.to_string();
    let result = tokio::task::spawn_blocking(move || {
        let storage = storage.lock().unwrap_or_else(|poison| poison.into_inner());
        storage.insert_download(&url, &file_path, &mime_type, total_bytes)
    })
    .await;
    match result {
        Ok(Ok(id)) => Some(id),
        Ok(Err(error)) => {
            tracing::warn!(%error, "failed to record download start in storage");
            None
        }
        Err(error) => {
            tracing::warn!(%error, "failed to record download start in storage");
            None
        }
    }
}

async fn update_storage_progress(
    inner: &ManagerInner,
    record_id: Option<i64>,
    received: u64,
    total: Option<u64>,
) {
    let (Some(storage), Some(record_id)) = (inner.storage.as_ref().cloned(), record_id) else {
        return;
    };
    let result = tokio::task::spawn_blocking(move || {
        let storage = storage.lock().unwrap_or_else(|poison| poison.into_inner());
        storage
            .update_download_progress(record_id, received, total)
            .map(|_| ())
    })
    .await;
    match result {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            tracing::warn!(%error, "failed to update download progress in storage");
        }
        Err(error) => {
            tracing::warn!(%error, "failed to update download progress in storage");
        }
    }
}

async fn finish_storage(
    inner: &ManagerInner,
    record_id: Option<i64>,
    status: StorageDownloadStatus,
    error_message: Option<&str>,
    received: u64,
    total: Option<u64>,
) {
    let (Some(storage), Some(record_id)) = (inner.storage.as_ref().cloned(), record_id) else {
        return;
    };
    let error_message = error_message.map(str::to_string);
    let result = tokio::task::spawn_blocking(move || {
        let storage = storage.lock().unwrap_or_else(|poison| poison.into_inner());
        let _ = storage.update_download_progress(record_id, received, total);
        storage
            .finish_download(record_id, status, error_message.as_deref())
            .map(|_| ())
    })
    .await;
    match result {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            tracing::warn!(%error, "failed to finish download record in storage");
        }
        Err(error) => {
            tracing::warn!(%error, "failed to finish download record in storage");
        }
    }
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
        let dir = std::env::temp_dir().join(format!(
            "browser-net-download-{label}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn sanitize_filename_strips_traversal_and_controls() {
        assert_eq!(sanitize_filename("report.pdf"), "report.pdf");
        assert_eq!(sanitize_filename("C:\\Users\\evil\\file.txt"), "file.txt");
        assert_eq!(sanitize_filename("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_filename(".."), "download");
        assert_eq!(sanitize_filename("."), "download");
        assert_eq!(sanitize_filename("   "), "download");
        assert_eq!(sanitize_filename(""), "download");
        assert_eq!(sanitize_filename("a\0b\nc.txt"), "abc.txt");
        assert_eq!(sanitize_filename("...hidden"), "hidden");
        assert_eq!(sanitize_filename("trailing..."), "trailing");
        assert_eq!(
            sanitize_filename("a<b>c:d\"e|f?g*h.txt"),
            "a_b_c_d_e_f_g_h.txt"
        );
        assert_eq!(sanitize_filename("foo..bar.txt"), "foo.bar.txt");
        assert_eq!(sanitize_filename("CON"), "_CON");
        assert_eq!(sanitize_filename("con.txt"), "_con.txt");
        assert_eq!(sanitize_filename("COM1.log"), "_COM1.log");
        assert_eq!(sanitize_filename("LPT9"), "_LPT9");
        assert_eq!(sanitize_filename("COM0"), "COM0");
        assert_eq!(sanitize_filename("console.txt"), "console.txt");
        let long = format!("{}.txt", "a".repeat(300));
        let sanitized = sanitize_filename(&long);
        assert!(sanitized.chars().count() <= 200);
        assert!(!sanitized.is_empty());
    }

    #[test]
    fn unique_path_increments_suffix() {
        let dir = temp_dir("unique");
        let first = unique_path(&dir, "file.txt");
        assert_eq!(first, dir.join("file.txt"));
        std::fs::write(&first, b"one").unwrap();
        let second = unique_path(&dir, "file.txt");
        assert_eq!(second, dir.join("file (1).txt"));
        std::fs::write(&second, b"two").unwrap();
        let third = unique_path(&dir, "file.txt");
        assert_eq!(third, dir.join("file (2).txt"));
        // Archive names keep the last extension.
        std::fs::write(dir.join("archive.tar.gz"), b"x").unwrap();
        assert_eq!(
            unique_path(&dir, "archive.tar.gz"),
            dir.join("archive.tar (1).gz")
        );
        // No extension.
        std::fs::write(dir.join("README"), b"x").unwrap();
        assert_eq!(unique_path(&dir, "README"), dir.join("README (1)"));
        // Untrusted names are sanitized before use.
        assert_eq!(unique_path(&dir, "../evil"), dir.join("evil"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
