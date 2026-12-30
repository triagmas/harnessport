//! Durable cross-process dispatch and event journal.
//!
//! The check + claim is serialized by an exclusive OS file lock. A previously
//! initialized journal that is missing or corrupt fails closed; it is never
//! silently re-created for an existing dispatch identity. The journal stores
//! only dispatch identity, payload fingerprint, state and sanitized results.

use harnessport_protocol::errors::{ErrorCode, PortError};
use harnessport_protocol::remote::RemoteEvent;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const META_FILE: &str = "journal.meta";
const DATA_FILE: &str = "journal.json";
const LOCK_FILE: &str = "journal.lock";
const COMMIT_FILE: &str = "journal.commit";
const JOURNAL_VERSION: &str = "r8b/1";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct JournalCommitMarker {
    version: String,
    dispatches: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct JournalMeta {
    version: String,
    epoch: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DispatchEntry {
    pub dispatch_id: String,
    pub fingerprint: String,
    pub state: String,
    pub response: Option<serde_json::Value>,
    pub error: Option<PortError>,
    pub updated_at_unix_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct EventStream {
    next_cursor: u64,
    events: Vec<RemoteEvent>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct JournalData {
    version: String,
    epoch: u64,
    entries: BTreeMap<String, DispatchEntry>,
    streams: BTreeMap<String, EventStream>,
    last_runtime_digest: Option<String>,
}

impl JournalData {
    fn new(epoch: u64) -> Self {
        Self {
            version: JOURNAL_VERSION.to_string(),
            epoch,
            entries: BTreeMap::new(),
            streams: BTreeMap::new(),
            last_runtime_digest: None,
        }
    }
}

#[derive(Debug, Clone)]
pub enum Claim {
    Claimed,
    Duplicate(DispatchEntry),
}

#[derive(Debug, Clone)]
pub enum PollResult {
    Events {
        events: Vec<RemoteEvent>,
        next_cursor: u64,
        journal_epoch: u64,
    },
    Gap {
        journal_epoch: u64,
        reason: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenState {
    Fresh,
    Ready(u64),
    Corrupt,
}

#[derive(Debug)]
pub struct Journal {
    state_dir: PathBuf,
    capacity: usize,
    max_entries: usize,
}

impl Journal {
    pub fn new(state_dir: PathBuf, capacity: usize, max_entries: usize) -> Result<Self, PortError> {
        prepare_state_dir(&state_dir)?;
        Ok(Self {
            state_dir,
            capacity,
            max_entries,
        })
    }

    pub fn inspect(&self) -> Result<OpenState, PortError> {
        let meta_path = self.state_dir.join(META_FILE);
        let data_path = self.state_dir.join(DATA_FILE);
        let meta_exists = meta_path.exists();
        let data_exists = data_path.exists();
        let marker_exists = self.state_dir.join(COMMIT_FILE).exists();
        if !meta_exists && !data_exists {
            if marker_exists {
                return Ok(OpenState::Corrupt);
            }
            return Ok(OpenState::Fresh);
        }
        if meta_exists != data_exists {
            return Ok(OpenState::Corrupt);
        }
        let meta = match std::fs::read_to_string(&meta_path)
            .ok()
            .and_then(|text| serde_json::from_str::<JournalMeta>(&text).ok())
        {
            Some(meta) if meta.version == JOURNAL_VERSION && meta.epoch != 0 => meta,
            _ => return Ok(OpenState::Corrupt),
        };
        match std::fs::read_to_string(&data_path)
            .ok()
            .and_then(|text| serde_json::from_str::<JournalData>(&text).ok())
        {
            Some(data)
                if data.version == JOURNAL_VERSION
                    && data.epoch == meta.epoch
                    && data.entries.len() <= self.max_entries =>
            {
                Ok(OpenState::Ready(meta.epoch))
            }
            _ => Ok(OpenState::Corrupt),
        }
    }

    pub fn initialize(
        &self,
        expected_epoch: Option<u64>,
        connector_id: &str,
    ) -> Result<u64, PortError> {
        with_lock(&self.state_dir, || match self.inspect()? {
            OpenState::Corrupt => Err(journal_error("durable journal повреждён или неполон")),
            OpenState::Ready(epoch) => {
                if let Some(expected) = expected_epoch {
                    if expected != epoch {
                        return Err(journal_error(
                            "journal epoch не совпал с ожидаемым (журнал заменён/потерян)",
                        ));
                    }
                }
                // Recover a pending terminal-commit marker before serving any
                // status/duplicate lookup from this journal.
                self.load_ready(epoch)?;
                Ok(epoch)
            }
            OpenState::Fresh => {
                if expected_epoch.is_some() {
                    return Err(journal_error(
                        "ожидаемый journal epoch отсутствует: журнал потерян",
                    ));
                }
                let epoch = new_epoch(connector_id);
                let data = JournalData::new(epoch);
                let meta = JournalMeta {
                    version: JOURNAL_VERSION.to_string(),
                    epoch,
                };
                atomic_write(
                    &self.state_dir.join(DATA_FILE),
                    serde_json::to_string(&data)
                        .map_err(|error| journal_error(&error.to_string()))?
                        .as_bytes(),
                )?;
                atomic_write(
                    &self.state_dir.join(META_FILE),
                    serde_json::to_string(&meta)
                        .map_err(|error| journal_error(&error.to_string()))?
                        .as_bytes(),
                )?;
                Ok(epoch)
            }
        })
    }

    /// Atomically checks and claims a dispatch before any adapter call.
    pub fn claim(
        &self,
        epoch: u64,
        dispatch_id: &str,
        fingerprint: &str,
    ) -> Result<Claim, PortError> {
        with_lock(&self.state_dir, || {
            let mut data = self.load_ready(epoch)?;
            if let Some(entry) = data.entries.get(dispatch_id) {
                if entry.fingerprint != fingerprint {
                    return Err(PortError::new(
                        ErrorCode::Conflict,
                        "dispatch_id уже использован с другим payload fingerprint",
                    ));
                }
                return Ok(Claim::Duplicate(entry.clone()));
            }
            if data.entries.len() >= self.max_entries {
                return Err(journal_error("dispatch journal достиг лимита записей"));
            }
            data.entries.insert(
                dispatch_id.to_string(),
                DispatchEntry {
                    dispatch_id: dispatch_id.to_string(),
                    fingerprint: fingerprint.to_string(),
                    state: "dispatching".to_string(),
                    response: None,
                    error: None,
                    updated_at_unix_ms: now_ms(),
                },
            );
            self.save(epoch, &data)?;
            Ok(Claim::Claimed)
        })
    }

    /// Records the sanitized terminal result. Never deletes an entry.
    pub fn finish(
        &self,
        epoch: u64,
        dispatch_id: &str,
        result: Result<serde_json::Value, PortError>,
    ) -> Result<(), PortError> {
        with_lock(&self.state_dir, || {
            let mut data = self.load_ready(epoch)?;
            let Some(entry) = data.entries.get_mut(dispatch_id) else {
                return Err(journal_error("dispatch entry исчезла из журнала"));
            };
            if entry.state != "dispatching" {
                return Ok(());
            }
            match result {
                Ok(response) => {
                    entry.state = "completed".to_string();
                    entry.response = Some(response);
                    entry.error = None;
                }
                Err(error) => {
                    entry.state = "failed".to_string();
                    entry.response = None;
                    entry.error = Some(PortError::new(
                        error.code,
                        "remote adapter dispatch завершился ошибкой",
                    ));
                }
            }
            entry.updated_at_unix_ms = now_ms();
            self.save_terminal(epoch, &data, dispatch_id)
        })
    }

    pub fn dispatch_status(
        &self,
        epoch: u64,
        dispatch_id: &str,
    ) -> Result<Option<DispatchEntry>, PortError> {
        with_lock(&self.state_dir, || {
            let data = self.load_ready(epoch)?;
            Ok(data.entries.get(dispatch_id).cloned())
        })
    }

    pub fn subscribe(&self, epoch: u64, stream: &str) -> Result<(u64, u64), PortError> {
        with_lock(&self.state_dir, || {
            let data = self.load_ready(epoch)?;
            let cursor = data
                .streams
                .get(stream)
                .map(|stream| stream.next_cursor.saturating_sub(1))
                .unwrap_or(0);
            Ok((cursor, data.epoch))
        })
    }

    pub fn poll(
        &self,
        epoch: u64,
        stream: &str,
        cursor: u64,
        limit: usize,
    ) -> Result<PollResult, PortError> {
        with_lock(&self.state_dir, || {
            let data = self.load_ready(epoch)?;
            let Some(state) = data.streams.get(stream) else {
                if cursor == 0 {
                    return Ok(PollResult::Events {
                        events: Vec::new(),
                        next_cursor: 0,
                        journal_epoch: data.epoch,
                    });
                }
                return Ok(PollResult::Gap {
                    journal_epoch: data.epoch,
                    reason: "stream отсутствует в journal epoch".to_string(),
                });
            };
            let latest = state.next_cursor.saturating_sub(1);
            if cursor > latest {
                return Ok(PollResult::Gap {
                    journal_epoch: data.epoch,
                    reason: "cursor впереди journal".to_string(),
                });
            }
            let first = state.events.first().map(|event| event.cursor);
            if let Some(first) = first {
                if cursor + 1 < first {
                    return Ok(PollResult::Gap {
                        journal_epoch: data.epoch,
                        reason: "cursor вытеснен из bounded journal".to_string(),
                    });
                }
            } else if cursor < latest {
                return Ok(PollResult::Gap {
                    journal_epoch: data.epoch,
                    reason: "stream history отсутствует".to_string(),
                });
            }
            let events: Vec<RemoteEvent> = state
                .events
                .iter()
                .filter(|event| event.cursor > cursor)
                .take(limit.max(1))
                .cloned()
                .collect();
            let next_cursor = events.last().map(|event| event.cursor).unwrap_or(cursor);
            Ok(PollResult::Events {
                events,
                next_cursor,
                journal_epoch: data.epoch,
            })
        })
    }

    /// Stores the latest runtime digest and appends a sanitized event if it changed.
    pub fn update_runtime_digest(
        &self,
        epoch: u64,
        environment_id: &str,
        digest: &str,
        data: serde_json::Value,
    ) -> Result<bool, PortError> {
        with_lock(&self.state_dir, || {
            let mut journal = self.load_ready(epoch)?;
            if journal.last_runtime_digest.as_deref() == Some(digest) {
                return Ok(false);
            }
            journal.last_runtime_digest = Some(digest.to_string());
            append_event_locked(
                &mut journal,
                self.capacity,
                "runtime",
                environment_id,
                "runtime_inventory_changed",
                data,
            )?;
            self.save(epoch, &journal)?;
            Ok(true)
        })
    }

    pub fn append_event(
        &self,
        epoch: u64,
        environment_id: &str,
        stream: &str,
        kind: &str,
        data: serde_json::Value,
    ) -> Result<RemoteEvent, PortError> {
        with_lock(&self.state_dir, || {
            let mut journal = self.load_ready(epoch)?;
            let event = append_event_locked(
                &mut journal,
                self.capacity,
                stream,
                environment_id,
                kind,
                data,
            )?;
            self.save(epoch, &journal)?;
            Ok(event)
        })
    }

    fn load_ready(&self, epoch: u64) -> Result<JournalData, PortError> {
        match self.inspect()? {
            OpenState::Ready(stored) if stored == epoch => {
                let text = std::fs::read_to_string(self.state_dir.join(DATA_FILE))
                    .map_err(|_| journal_error("journal.json недоступен"))?;
                let data: JournalData = serde_json::from_str(&text)
                    .map_err(|_| journal_error("journal.json повреждён"))?;
                if data.version != JOURNAL_VERSION || data.epoch != epoch {
                    return Err(journal_error("journal identity не совпадает"));
                }
                let mut data = data;
                self.recover_commit_marker(epoch, &mut data)?;
                Ok(data)
            }
            OpenState::Ready(_) => Err(journal_error("journal epoch изменился")),
            OpenState::Corrupt => Err(journal_error("durable journal повреждён или неполон")),
            OpenState::Fresh => Err(journal_error("durable journal отсутствует")),
        }
    }

    fn save(&self, epoch: u64, data: &JournalData) -> Result<(), PortError> {
        debug_assert_eq!(data.epoch, epoch);
        let text =
            serde_json::to_string(data).map_err(|error| journal_error(&error.to_string()))?;
        atomic_write(&self.state_dir.join(DATA_FILE), text.as_bytes())
    }

    /// Persists a terminal entry with a durable prepare marker. If the data
    /// rename cannot be confirmed or marker removal fails, the caller gets an
    /// error and a later open downgrades the listed terminal entry to
    /// `unknown` instead of serving an unproven completed result. Once the
    /// marker unlink succeeds the data write is already durable; a failure to
    /// sync that unlink is best effort and does not fail the outcome (a crash
    /// that resurrects the marker still downgrades on reopen).
    fn save_terminal(
        &self,
        epoch: u64,
        data: &JournalData,
        dispatch_id: &str,
    ) -> Result<(), PortError> {
        let mut ids = read_commit_marker(&self.state_dir)?
            .map(|marker| marker.dispatches)
            .unwrap_or_default();
        if !ids.iter().any(|id| id == dispatch_id) {
            ids.push(dispatch_id.to_string());
        }
        ids.sort();
        ids.dedup();
        write_commit_marker(&self.state_dir, &ids)?;
        self.save(epoch, data)?;
        clear_commit_marker(&self.state_dir)
    }

    fn recover_commit_marker(&self, epoch: u64, data: &mut JournalData) -> Result<(), PortError> {
        let Some(marker) = read_commit_marker(&self.state_dir)? else {
            return Ok(());
        };
        let mut changed = false;
        for dispatch_id in &marker.dispatches {
            if let Some(entry) = data.entries.get_mut(dispatch_id) {
                if matches!(entry.state.as_str(), "completed" | "failed") {
                    entry.state = "unknown".to_string();
                    entry.response = None;
                    entry.error = None;
                    entry.updated_at_unix_ms = now_ms();
                    changed = true;
                }
            }
        }
        if changed {
            self.save(epoch, data)?;
        }
        clear_commit_marker(&self.state_dir)
    }
}

fn append_event_locked(
    data: &mut JournalData,
    capacity: usize,
    stream: &str,
    environment_id: &str,
    kind: &str,
    payload: serde_json::Value,
) -> Result<RemoteEvent, PortError> {
    if stream.is_empty()
        || stream.len() > 128
        || stream
            .chars()
            .any(|ch| !(ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | ':' | '.')))
    {
        return Err(PortError::invalid_input("stream невалиден"));
    }
    let state = data
        .streams
        .entry(stream.to_string())
        .or_insert_with(|| EventStream {
            next_cursor: 1,
            events: Vec::new(),
        });
    let cursor = state.next_cursor;
    state.next_cursor = state.next_cursor.saturating_add(1);
    let mut hasher = Sha256::new();
    hasher.update(JOURNAL_VERSION.as_bytes());
    hasher.update(data.epoch.to_le_bytes());
    hasher.update(stream.as_bytes());
    hasher.update(cursor.to_le_bytes());
    hasher.update(kind.as_bytes());
    let digest = hasher.finalize();
    let mut event_id = String::from("r8b-");
    for byte in &digest[..16] {
        event_id.push_str(&format!("{byte:02x}"));
    }
    let event = RemoteEvent {
        protocol_version: JOURNAL_VERSION.to_string(),
        event_id,
        stream: stream.to_string(),
        cursor,
        journal_epoch: data.epoch,
        environment_id: harnessport_protocol::identity::EnvironmentId::new(environment_id)
            .map_err(|error| journal_error(&error.to_string()))?,
        host_id: String::new(),
        kind: kind.to_string(),
        data: payload,
    };
    state.events.push(event.clone());
    if state.events.len() > capacity {
        let drop = state.events.len() - capacity;
        state.events.drain(..drop);
    }
    Ok(event)
}

fn prepare_state_dir(path: &Path) -> Result<(), PortError> {
    let metadata = std::fs::symlink_metadata(path).ok();
    match metadata {
        Some(meta) if !meta.file_type().is_dir() => {
            return Err(PortError::invalid_input(
                "state_dir должен быть каталогом (не symlink/файл)",
            ));
        }
        None => {
            std::fs::create_dir_all(path).map_err(|error| journal_error(&error.to_string()))?;
        }
        Some(_) => {}
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .map_err(|error| journal_error(&error.to_string()))?;
    }
    Ok(())
}

static TEMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn commit_marker_path(state_dir: &Path) -> PathBuf {
    state_dir.join(COMMIT_FILE)
}

fn read_commit_marker(state_dir: &Path) -> Result<Option<JournalCommitMarker>, PortError> {
    let path = commit_marker_path(state_dir);
    match std::fs::read(&path) {
        Ok(bytes) => {
            let marker: JournalCommitMarker = serde_json::from_slice(&bytes)
                .map_err(|error| journal_error(&format!("commit marker повреждён: {error}")))?;
            if marker.version != JOURNAL_VERSION {
                return Err(journal_error("commit marker version несовместим"));
            }
            Ok(Some(marker))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(journal_error(&error.to_string())),
    }
}

fn write_commit_marker(state_dir: &Path, dispatch_ids: &[String]) -> Result<(), PortError> {
    let marker = JournalCommitMarker {
        version: JOURNAL_VERSION.to_string(),
        dispatches: dispatch_ids.to_vec(),
    };
    let text = serde_json::to_string(&marker).map_err(|error| journal_error(&error.to_string()))?;
    atomic_write(&commit_marker_path(state_dir), text.as_bytes())
}

fn clear_commit_marker(state_dir: &Path) -> Result<(), PortError> {
    let path = commit_marker_path(state_dir);
    // Removal failure leaves the terminal commit unproven and fails closed.
    // After a successful unlink the terminal journal write (with its own
    // parent fsync) is already durable; failing to open/sync the directory
    // only risks the unlink not surviving a crash, where a resurrected marker
    // makes recovery conservatively downgrade the entry to `unknown`.
    inject_fault(5, &path).map_err(|error| journal_error(&error.to_string()))?;
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(journal_error(&error.to_string())),
    }
    let _ = inject_fault(6, &path);
    let parent = path
        .parent()
        .ok_or_else(|| journal_error("commit marker path без родителя"))?;
    if let Ok(directory) = std::fs::File::open(parent) {
        let _ = directory.sync_all();
    }
    Ok(())
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), PortError> {
    let parent = path
        .parent()
        .ok_or_else(|| journal_error("journal path без родителя"))?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| journal_error("journal filename"))?;
    let mut opened = None;
    for _ in 0..32 {
        let sequence = TEMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let temp = parent.join(format!(
            ".{name}.tmp-{}-{}-{}",
            std::process::id(),
            now_nanos(),
            sequence
        ));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&temp) {
            Ok(file) => {
                opened = Some((temp, file));
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(journal_error(&error.to_string())),
        }
    }
    let Some((temp, mut file)) = opened else {
        return Err(journal_error("не удалось выделить временный файл журнала"));
    };
    let write_result: std::io::Result<()> = (|| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        inject_fault(1, path)?;
        file.write_all(bytes)?;
        inject_fault(2, path)?;
        file.sync_all()
    })();
    drop(file);
    if let Err(error) = write_result {
        let _ = std::fs::remove_file(&temp);
        return Err(journal_error(&error.to_string()));
    }
    inject_fault(3, path).map_err(|error| {
        let _ = std::fs::remove_file(&temp);
        journal_error(&error.to_string())
    })?;
    if let Err(error) = std::fs::rename(&temp, path) {
        let _ = std::fs::remove_file(&temp);
        return Err(journal_error(&error.to_string()));
    }
    // Parent open/sync errors are not ignorable: without the directory fsync
    // the rename may not be durable after a crash.
    inject_fault(4, path).map_err(|error| journal_error(&error.to_string()))?;
    let directory =
        std::fs::File::open(parent).map_err(|error| journal_error(&error.to_string()))?;
    directory
        .sync_all()
        .map_err(|error| journal_error(&error.to_string()))?;
    Ok(())
}

/// Test-only deterministic fault injection for atomic_write stages:
/// 1 before write, 2 before file fsync, 3 before rename, 4 post-rename before
/// parent open/sync. Marker cleanup uses 5 before remove and 6 post-remove
/// before parent dir open/sync (an error at 6 is intentionally ignored because
/// the data write is already durable and recovery still downgrades a
/// resurrected marker). A target filters by filename so marker and data
/// writes can be faulted independently.
fn inject_fault(point: u8, path: &Path) -> std::io::Result<()> {
    #[cfg(test)]
    {
        let target_matches = FAULT_TARGET.with(|cell| {
            cell.borrow()
                .map(|target| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .map(|name| name == target)
                        .unwrap_or(false)
                })
                .unwrap_or(true)
        });
        if FAULT_POINT.with(|cell| cell.get()) == point && target_matches {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "injected journal write fault",
            ));
        }
    }
    let _ = (point, path);
    Ok(())
}

#[cfg(test)]
thread_local! {
    static FAULT_POINT: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
    static FAULT_TARGET: std::cell::RefCell<Option<&'static str>> = const { std::cell::RefCell::new(None) };
}

fn with_lock<T>(
    state_dir: &Path,
    action: impl FnOnce() -> Result<T, PortError>,
) -> Result<T, PortError> {
    prepare_state_dir(state_dir)?;
    let path = state_dir.join(LOCK_FILE);
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .map_err(|error| journal_error(&error.to_string()))?;
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        let status = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
        if status != 0 {
            return Err(journal_error("не удалось взять exclusive lock journal"));
        }
        let result = action();
        unsafe {
            libc::flock(file.as_raw_fd(), libc::LOCK_UN);
        }
        result
    }
    #[cfg(not(unix))]
    {
        let _ = file;
        // Windows support is NOT VERIFIED; fail closed rather than pretending.
        Err(PortError::new(
            ErrorCode::Unsupported,
            "cross-process journal lock на этой ОС не подтверждён",
        ))
    }
}

fn new_epoch(connector_id: &str) -> u64 {
    let now = now_nanos();
    let mut hasher = Sha256::new();
    hasher.update(connector_id.as_bytes());
    hasher.update(now.to_le_bytes());
    hasher.update(std::process::id().to_le_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&digest[..8]);
    let value = u64::from_le_bytes(bytes);
    if value == 0 { 1 } else { value }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn now_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0)
}

fn journal_error(message: &str) -> PortError {
    PortError::new(
        ErrorCode::JournalUnavailable,
        format!("durable journal: {message}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set_fault_target(point: u8, target: Option<&'static str>) {
        FAULT_POINT.with(|cell| cell.set(point));
        FAULT_TARGET.with(|cell| *cell.borrow_mut() = target);
    }

    fn clear_faults() {
        set_fault_target(0, None);
    }

    fn set_fault(point: u8) {
        set_fault_target(point, None);
    }

    #[test]
    fn atomic_write_propagates_faults_cleans_own_temp_and_keeps_previous_on_pre_rename_failure() {
        let root = std::env::temp_dir().join(format!(
            "harnessport-journal-atomic-{}-{}",
            std::process::id(),
            now_nanos()
        ));
        std::fs::create_dir_all(&root).expect("temp dir");
        let target = root.join("journal.json");
        std::fs::write(&target, b"OLD").expect("old");
        for point in 1..=3u8 {
            set_fault(point);
            let result = atomic_write(&target, b"NEW");
            set_fault(0);
            assert!(result.is_err(), "fault point {point} must propagate");
            assert_eq!(
                std::fs::read(&target).expect("target"),
                b"OLD",
                "point {point}"
            );
            let leftovers: Vec<_> = std::fs::read_dir(&root)
                .expect("read dir")
                .map(|entry| entry.expect("entry").file_name())
                .collect();
            assert_eq!(leftovers, vec![std::ffi::OsString::from("journal.json")]);
        }
        // Rename already committed; parent open/sync failure must still be
        // propagated even though the target file now contains the new bytes.
        set_fault(4);
        let result = atomic_write(&target, b"NEW");
        set_fault(0);
        assert!(result.is_err(), "parent open/sync fault must propagate");
        assert_eq!(std::fs::read(&target).expect("target"), b"NEW");
        let leftovers: Vec<_> = std::fs::read_dir(&root)
            .expect("read dir")
            .map(|entry| entry.expect("entry").file_name())
            .collect();
        assert_eq!(leftovers, vec![std::ffi::OsString::from("journal.json")]);

        atomic_write(&target, b"FINAL").expect("normal write");
        assert_eq!(std::fs::read(&target).expect("target"), b"FINAL");
        let _ = std::fs::remove_dir_all(&root);
    }

    fn fresh_journal(name: &str) -> (PathBuf, Journal, u64) {
        let root = std::env::temp_dir().join(format!(
            "harnessport-journal-{name}-{}-{}",
            std::process::id(),
            now_nanos()
        ));
        std::fs::create_dir_all(&root).expect("temp dir");
        let journal = Journal::new(root.clone(), 8, 16).expect("journal");
        let epoch = journal
            .initialize(None, "connector-test")
            .expect("initialize");
        assert!(
            matches!(
                journal.claim(epoch, "dispatch-1", "fingerprint-1").unwrap(),
                Claim::Claimed
            ),
            "fresh dispatch claim"
        );
        (root, journal, epoch)
    }

    fn raw_entry(root: &Path, dispatch_id: &str) -> DispatchEntry {
        let data: JournalData =
            serde_json::from_slice(&std::fs::read(root.join(DATA_FILE)).expect("raw journal data"))
                .expect("raw journal json");
        data.entries
            .get(dispatch_id)
            .cloned()
            .expect("raw dispatch entry")
    }

    #[test]
    fn terminal_commit_pre_and_post_rename_faults_reopen_as_unproven() {
        for point in [3u8, 4] {
            let (root, journal, epoch) = fresh_journal(&format!("fault-{point}"));
            set_fault_target(point, Some(DATA_FILE));
            let result = journal.finish(
                epoch,
                "dispatch-1",
                Ok(serde_json::json!({"accepted": true, "status": "completed"})),
            );
            clear_faults();
            assert!(result.is_err(), "fault point {point} must propagate");
            let disk = raw_entry(&root, "dispatch-1");
            assert_eq!(
                disk.state,
                if point == 4 {
                    "completed"
                } else {
                    "dispatching"
                },
                "disk state for fault point {point}"
            );
            assert!(
                root.join(COMMIT_FILE).exists(),
                "prepared marker must remain for point {point}"
            );

            // Reopen: a completed rename that was not directory-fsynced must be
            // downgraded to unknown before any duplicate can read it.
            let reopened = Journal::new(root.clone(), 8, 16).expect("reopen journal");
            let reopened_epoch = reopened
                .initialize(Some(epoch), "connector-test")
                .expect("reopen initialize");
            assert_eq!(reopened_epoch, epoch);
            let entry = reopened
                .dispatch_status(epoch, "dispatch-1")
                .expect("status")
                .expect("entry");
            assert_eq!(
                entry.state,
                if point == 4 { "unknown" } else { "dispatching" },
                "reopened state for point {point}"
            );
            assert!(
                entry.response.is_none(),
                "no stale response for point {point}"
            );
            assert!(
                !root.join(COMMIT_FILE).exists(),
                "marker cleared after recovery for point {point}"
            );
            match reopened
                .claim(epoch, "dispatch-1", "fingerprint-1")
                .expect("duplicate claim")
            {
                Claim::Duplicate(entry) => {
                    assert_ne!(entry.state, "completed");
                    assert!(entry.response.is_none());
                }
                Claim::Claimed => panic!("duplicate identity must never be reclaimed"),
            }
            let _ = std::fs::remove_dir_all(&root);
        }
    }

    #[test]
    fn terminal_commit_cleanup_fault_fails_closed_and_reopen_downgrades() {
        let (root, journal, epoch) = fresh_journal("cleanup-fault");
        set_fault_target(5, Some(COMMIT_FILE));
        let result = journal.finish(
            epoch,
            "dispatch-1",
            Ok(serde_json::json!({"accepted": true, "status": "completed"})),
        );
        clear_faults();
        assert!(result.is_err(), "marker cleanup failure must propagate");
        assert_eq!(raw_entry(&root, "dispatch-1").state, "completed");
        assert!(root.join(COMMIT_FILE).exists());

        let reopened = Journal::new(root.clone(), 8, 16).expect("reopen journal");
        reopened
            .initialize(Some(epoch), "connector-test")
            .expect("reopen initialize");
        let entry = reopened
            .dispatch_status(epoch, "dispatch-1")
            .expect("status")
            .expect("entry");
        assert_eq!(entry.state, "unknown");
        assert!(entry.response.is_none());
        assert!(!root.join(COMMIT_FILE).exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn terminal_commit_post_unlink_dir_sync_fault_keeps_durable_outcome() {
        let (root, journal, epoch) = fresh_journal("post-unlink-dir-sync");
        set_fault_target(6, Some(COMMIT_FILE));
        let result = journal.finish(
            epoch,
            "dispatch-1",
            Ok(serde_json::json!({"accepted": true, "status": "completed"})),
        );
        clear_faults();
        assert!(
            result.is_ok(),
            "post-unlink dir-sync fault must not turn a durable terminal outcome into an error: {result:?}"
        );
        assert_eq!(raw_entry(&root, "dispatch-1").state, "completed");
        assert!(raw_entry(&root, "dispatch-1").response.is_some());
        assert!(!root.join(COMMIT_FILE).exists());

        let reopened = Journal::new(root.clone(), 8, 16).expect("reopen journal");
        let reopened_epoch = reopened
            .initialize(Some(epoch), "connector-test")
            .expect("reopen initialize");
        assert_eq!(reopened_epoch, epoch);
        let entry = reopened
            .dispatch_status(epoch, "dispatch-1")
            .expect("status")
            .expect("entry");
        assert_eq!(entry.state, "completed");
        assert!(entry.response.is_some());

        // If the unlink itself does not survive a crash, a resurrected marker
        // conservatively downgrades the durable terminal entry before serving.
        write_commit_marker(&root, &["dispatch-1".to_string()]).expect("resurrect marker");
        let recovered = Journal::new(root.clone(), 8, 16).expect("reopen journal");
        recovered
            .initialize(Some(epoch), "connector-test")
            .expect("recover resurrected marker");
        let entry = recovered
            .dispatch_status(epoch, "dispatch-1")
            .expect("status")
            .expect("entry");
        assert_eq!(entry.state, "unknown");
        assert!(entry.response.is_none());
        assert!(!root.join(COMMIT_FILE).exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn terminal_commit_marker_write_fault_keeps_pending_without_false_completed() {
        let (root, journal, epoch) = fresh_journal("marker-write-fault");
        set_fault_target(1, Some(COMMIT_FILE));
        let result = journal.finish(
            epoch,
            "dispatch-1",
            Ok(serde_json::json!({"accepted": true, "status": "completed"})),
        );
        clear_faults();
        assert!(result.is_err(), "marker write failure must propagate");
        assert_eq!(raw_entry(&root, "dispatch-1").state, "dispatching");
        assert!(!root.join(COMMIT_FILE).exists());

        let reopened = Journal::new(root.clone(), 8, 16).expect("reopen journal");
        reopened
            .initialize(Some(epoch), "connector-test")
            .expect("reopen initialize");
        let entry = reopened
            .dispatch_status(epoch, "dispatch-1")
            .expect("status")
            .expect("entry");
        assert_eq!(entry.state, "dispatching");
        assert!(entry.response.is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn corrupt_commit_marker_fails_closed_before_duplicate_lookup() {
        let (root, _journal, epoch) = fresh_journal("corrupt-marker");
        std::fs::write(root.join(COMMIT_FILE), b"not-json").expect("corrupt marker");
        let reopened = Journal::new(root.clone(), 8, 16).expect("reopen journal");
        let error = reopened
            .initialize(Some(epoch), "connector-test")
            .expect_err("corrupt marker must fail closed");
        assert_eq!(error.code, ErrorCode::JournalUnavailable);
        let error = reopened
            .dispatch_status(epoch, "dispatch-1")
            .expect_err("corrupt marker must fail closed on status");
        assert_eq!(error.code, ErrorCode::JournalUnavailable);
        let _ = std::fs::remove_dir_all(&root);
    }
}
