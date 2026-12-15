use crate::storage::JsonStore;
use axum::body::Bytes;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    convert::Infallible,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::sync::{mpsc, watch};

const MAX_CONNECTION_RECORDS: usize = 256;
const MAX_CHAT_SESSION_RECORDS: usize = 512;
const MAX_BROWSER_CLIENT_RECORDS: usize = 32;
const MAX_MCP_SESSION_RECORDS: usize = 512;
const SOFT_MCP_SESSION_RECORDS: usize = 384;
pub const MCP_IDLE_SESSION_TTL_SECONDS: u64 = 900;
const MAX_SESSION_CALLS: usize = 32;
const MAX_TOTAL_CALLS: usize = 512;
pub const BROWSER_HEARTBEAT_TTL_SECONDS: u64 = 15;
pub const MAX_DIAGNOSTIC_RECORDS: usize = 10_000;
const DIAGNOSTIC_CLASSIFICATION_VERSION: u8 = 1;

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[derive(Clone, Serialize, Deserialize)]
pub struct DiagnosticEvent {
    pub event_id: u64,
    pub timestamp: u64,
    pub level: String,
    pub source: String,
    pub operation: String,
    pub message: String,
    #[serde(default)]
    pub classification_version: u8,
}

#[derive(Default)]
struct DiagnosticLog {
    rows: VecDeque<DiagnosticEvent>,
    errors: usize,
    warnings: usize,
    revision: u64,
}

impl DiagnosticLog {
    fn from_rows(rows: VecDeque<DiagnosticEvent>) -> Self {
        let mut log = Self::default();
        for row in rows {
            log.push(row);
        }
        log
    }

    fn push(&mut self, row: DiagnosticEvent) {
        self.revision = self.revision.wrapping_add(1);
        if self.rows.len() == MAX_DIAGNOSTIC_RECORDS {
            let oldest = self.rows.pop_front().expect("full diagnostic log");
            match oldest.level.as_str() {
                "error" => self.errors -= 1,
                "warning" => self.warnings -= 1,
                _ => {}
            }
        }
        match row.level.as_str() {
            "error" => self.errors += 1,
            "warning" => self.warnings += 1,
            _ => {}
        }
        self.rows.push_back(row);
    }
}

pub struct Diagnostics {
    log: Mutex<DiagnosticLog>,
    next: AtomicU64,
    epoch: String,
    store: JsonStore,
}

impl Diagnostics {
    pub fn load(state_path: PathBuf) -> Self {
        let (store, loaded) =
            JsonStore::load::<VecDeque<DiagnosticEvent>>(state_path, 64 * 1024 * 1024);
        let mut rows = loaded.unwrap_or_default();
        if !store.available() {
            eprintln!("warning: diagnostic history could not be loaded; original file preserved");
        }
        let mut reclassified = false;
        for row in &mut rows {
            if row.level == "error"
                && row.classification_version < DIAGNOSTIC_CLASSIFICATION_VERSION
            {
                // The old format lacks a typed severity. Only migrate known
                // local tool rejections, not unknown external integration errors.
                if matches!(
                    row.source.as_str(),
                    "MCP 도구" | "일괄 읽기" | "일괄 검색" | "mixed inspection"
                ) && crate::tool_error::expected_user_message(&row.message)
                {
                    row.level = "warning".into();
                }
                row.classification_version = DIAGNOSTIC_CLASSIFICATION_VERSION;
                reclassified = true;
            }
        }
        while rows.len() > MAX_DIAGNOSTIC_RECORDS {
            rows.pop_front();
        }
        let next = rows.iter().map(|row| row.event_id).max().unwrap_or(0);
        let diagnostics = Self {
            log: Mutex::new(DiagnosticLog::from_rows(rows)),
            next: AtomicU64::new(next),
            epoch: uuid::Uuid::new_v4().simple().to_string(),
            store,
        };
        if reclassified && let Err(error) = diagnostics.persist(&diagnostics.log.lock().rows) {
            eprintln!("warning: failed to persist diagnostics: {error}");
        }
        diagnostics
    }

    fn persist(&self, rows: &VecDeque<DiagnosticEvent>) -> anyhow::Result<()> {
        self.store.save(rows)
    }

    pub fn record(&self, level: &str, source: &str, operation: &str, message: &str) {
        self.record_many([(level, source, operation, message)]);
    }
    /// Keep original JSON, ID order, caps, and synchronous durability at the
    /// completed wave boundary, instead of rewriting 10,000 events per error.
    pub fn record_many<'a>(
        &self,
        events: impl IntoIterator<Item = (&'a str, &'a str, &'a str, &'a str)>,
    ) {
        let mut log = self.log.lock();
        let mut changed = false;
        for (level, source, operation, message) in events {
            changed = true;
            log.push(DiagnosticEvent {
                event_id: self.next.fetch_add(1, Ordering::Relaxed) + 1,
                timestamp: now(),
                level: trunc(level, 16),
                source: trunc(source, 64),
                operation: trunc(operation, 128),
                message: normalized_message(message, 500),
                classification_version: DIAGNOSTIC_CLASSIFICATION_VERSION,
            });
        }
        if changed && let Err(error) = self.persist(&log.rows) {
            eprintln!("warning: failed to persist diagnostics: {error}");
        }
    }
    #[cfg(test)]
    pub fn rows(&self) -> Vec<DiagnosticEvent> {
        self.log.lock().rows.iter().rev().cloned().collect()
    }
    // Boot epoch + revision prevents reuse across restart or clear.
    pub fn conditional_rows(
        &self,
        known: Option<&str>,
    ) -> (String, Option<Vec<DiagnosticEvent>>, usize, usize) {
        let log = self.log.lock();
        let revision = format!("{}-{:016x}", self.epoch, log.revision);
        let rows =
            (known != Some(revision.as_str())).then(|| log.rows.iter().rev().cloned().collect());
        (revision, rows, log.errors, log.warnings)
    }
    pub fn clear(&self) -> anyhow::Result<()> {
        let mut log = self.log.lock();
        // Do not report a successful clear or discard the in-memory history
        // when the durable replacement fails.
        self.persist(&VecDeque::new())?;
        *log = DiagnosticLog {
            revision: log.revision.wrapping_add(1),
            ..Default::default()
        };
        // Keep IDs monotonic for this server epoch. A UI that has not
        // observed the empty log must still see a new notice after clear.
        Ok(())
    }
    pub fn counts(&self) -> (usize, usize) {
        let log = self.log.lock();
        (log.errors, log.warnings)
    }
}

#[derive(Clone, Serialize)]
pub struct ConnectionRecord {
    pub ip: String,
    pub user_agent: String,
    pub first_seen: u64,
    pub last_seen: u64,
    pub requests: u64,
}

#[derive(Default)]
pub struct Connections {
    rows: Mutex<HashMap<String, ConnectionRecord>>,
}

#[derive(Clone)]
struct StandaloneSse {
    sender: mpsc::Sender<Result<Bytes, Infallible>>,
    // Dropping this sender wakes the heartbeat task immediately on close/revoke.
    _lifetime: watch::Sender<()>,
}

#[derive(Clone, Serialize)]
pub struct McpSessionRecord {
    pub session_id: String,
    pub protocol_version: String,
    pub created_at: u64,
    pub last_seen: u64,
    pub active_calls: u32,
    #[serde(skip)]
    owner: String,
    #[serde(skip)]
    closed: bool,
    #[serde(skip)]
    calls: HashMap<String, Arc<AtomicBool>>,
    #[serde(skip)]
    standalone_sse: Option<StandaloneSse>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionError {
    Missing,
    Protocol,
    Conflict,
    Capacity,
    Draining,
}

pub enum AttachSseResult {
    Attached(watch::Receiver<()>),
    Conflict,
    Missing,
    Protocol,
    Draining,
}

pub struct McpSessions {
    rows: Mutex<HashMap<String, McpSessionRecord>>,
    accepting: AtomicBool,
    idle_closed: AtomicU64,
    pressure_closed: AtomicU64,
    rejected: AtomicU64,
}

impl Default for McpSessions {
    fn default() -> Self {
        Self {
            rows: Mutex::new(HashMap::new()),
            accepting: AtomicBool::new(true),
            idle_closed: AtomicU64::new(0),
            pressure_closed: AtomicU64::new(0),
            rejected: AtomicU64::new(0),
        }
    }
}

impl McpSessions {
    fn has_live_sse(row: &McpSessionRecord) -> bool {
        row.standalone_sse
            .as_ref()
            .is_some_and(|stream| !stream.sender.is_closed())
    }

    fn authorize(
        row: &McpSessionRecord,
        owner: &str,
        protocol: Option<&str>,
    ) -> Result<(), SessionError> {
        if row.closed || row.owner != owner {
            return Err(SessionError::Missing);
        }
        if protocol.is_some_and(|p| p != row.protocol_version) {
            return Err(SessionError::Protocol);
        }
        Ok(())
    }

    fn prune(&self, rows: &mut HashMap<String, McpSessionRecord>, timestamp: u64) {
        let before = rows.len();
        rows.retain(|_, row| {
            if row.active_calls > 0 {
                return true;
            }
            if row.closed {
                return false;
            }
            // Live streams are never idle just because no tool was called.
            // If closure precedes the cleanup task, keep the reconnect grace.
            if Self::has_live_sse(row) {
                return true;
            }
            if row.standalone_sse.take().is_some() {
                row.last_seen = timestamp;
            }
            timestamp.saturating_sub(row.last_seen) <= MCP_IDLE_SESSION_TTL_SECONDS
        });
        self.idle_closed
            .fetch_add(before.saturating_sub(rows.len()) as u64, Ordering::Relaxed);
    }

    pub fn create(&self, protocol_version: &str, owner: &str) -> Option<String> {
        let timestamp = now();
        let mut rows = self.rows.lock();
        if !self.accepting.load(Ordering::Acquire) {
            return None;
        }
        self.prune(&mut rows, timestamp);
        if rows.len() >= MAX_MCP_SESSION_RECORDS {
            // Never trade away an existing client's reconnect grace to
            // accept a new client. Expired/closed sessions were pruned above.
            self.rejected.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        let session_id = uuid::Uuid::new_v4().simple().to_string();
        rows.insert(
            session_id.clone(),
            McpSessionRecord {
                session_id: session_id.clone(),
                protocol_version: trunc(protocol_version, 32),
                created_at: timestamp,
                last_seen: timestamp,
                active_calls: 0,
                owner: owner.to_owned(),
                closed: false,
                calls: HashMap::new(),
                standalone_sse: None,
            },
        );
        Some(session_id)
    }

    pub fn touch(
        &self,
        session_id: &str,
        owner: &str,
        protocol: Option<&str>,
    ) -> Result<String, SessionError> {
        let timestamp = now();
        let mut rows = self.rows.lock();
        self.prune(&mut rows, timestamp);
        let row = rows.get_mut(session_id).ok_or(SessionError::Missing)?;
        Self::authorize(row, owner, protocol)?;
        row.last_seen = timestamp;
        Ok(row.protocol_version.clone())
    }

    // Request IDs are type-preserving serialized JSON values, not display strings.
    pub fn begin_call(
        &self,
        session_id: &str,
        owner: &str,
        protocol: Option<&str>,
        request: &str,
    ) -> Result<Arc<AtomicBool>, SessionError> {
        let timestamp = now();
        let mut rows = self.rows.lock();
        if !self.accepting.load(Ordering::Acquire) {
            return Err(SessionError::Draining);
        }
        self.prune(&mut rows, timestamp);
        let total = rows.values().map(|row| row.calls.len()).sum::<usize>();
        let row = rows.get_mut(session_id).ok_or(SessionError::Missing)?;
        Self::authorize(row, owner, protocol)?;
        if row.calls.contains_key(request) {
            return Err(SessionError::Conflict);
        }
        if row.calls.len() >= MAX_SESSION_CALLS || total >= MAX_TOTAL_CALLS {
            self.rejected.fetch_add(1, Ordering::Relaxed);
            return Err(SessionError::Capacity);
        }
        let cancelled = Arc::new(AtomicBool::new(false));
        row.calls.insert(request.to_owned(), cancelled.clone());
        row.active_calls = row.calls.len() as u32;
        row.last_seen = timestamp;
        Ok(cancelled)
    }

    pub fn end_call(&self, session_id: &str, request: &str) {
        let mut rows = self.rows.lock();
        if let Some(row) = rows.get_mut(session_id) {
            row.calls.remove(request);
            row.active_calls = row.calls.len() as u32;
            row.last_seen = now();
            if row.active_calls == 0 && (row.closed || !self.accepting.load(Ordering::Acquire)) {
                rows.remove(session_id);
            }
        }
    }

    pub fn cancel(
        &self,
        session_id: &str,
        owner: &str,
        protocol: Option<&str>,
        request: &str,
    ) -> Result<(), SessionError> {
        let rows = self.rows.lock();
        let row = rows.get(session_id).ok_or(SessionError::Missing)?;
        Self::authorize(row, owner, protocol)?;
        if let Some(flag) = row.calls.get(request) {
            flag.store(true, Ordering::Release);
        }
        Ok(())
    }

    fn retire(row: &mut McpSessionRecord) {
        row.closed = true;
        row.standalone_sse = None;
        for flag in row.calls.values() {
            flag.store(true, Ordering::Release);
        }
    }

    pub fn close(
        &self,
        session_id: &str,
        owner: &str,
        protocol: Option<&str>,
    ) -> Result<(), SessionError> {
        let mut rows = self.rows.lock();
        let row = rows.get_mut(session_id).ok_or(SessionError::Missing)?;
        Self::authorize(row, owner, protocol)?;
        Self::retire(row);
        if row.active_calls == 0 {
            rows.remove(session_id);
        }
        Ok(())
    }

    pub fn close_owner(&self, owner: &str) {
        let mut rows = self.rows.lock();
        rows.retain(|_, row| {
            if row.owner == owner {
                Self::retire(row);
            }
            !row.closed || row.active_calls != 0
        });
    }

    pub fn attach_sse(
        &self,
        session_id: &str,
        owner: &str,
        protocol: Option<&str>,
        sender: mpsc::Sender<Result<Bytes, Infallible>>,
    ) -> AttachSseResult {
        let timestamp = now();
        let mut rows = self.rows.lock();
        if !self.accepting.load(Ordering::Acquire) {
            return AttachSseResult::Draining;
        }
        self.prune(&mut rows, timestamp);
        let Some(row) = rows.get_mut(session_id) else {
            return AttachSseResult::Missing;
        };
        match Self::authorize(row, owner, protocol) {
            Ok(()) => {}
            Err(SessionError::Protocol) => return AttachSseResult::Protocol,
            Err(_) => return AttachSseResult::Missing,
        }
        if Self::has_live_sse(row) {
            return AttachSseResult::Conflict;
        }
        let (lifetime, receiver) = watch::channel(());
        row.last_seen = timestamp;
        row.standalone_sse = Some(StandaloneSse {
            sender,
            _lifetime: lifetime,
        });
        AttachSseResult::Attached(receiver)
    }

    pub fn detach_sse(&self, session_id: &str, sender: &mpsc::Sender<Result<Bytes, Infallible>>) {
        if let Some(row) = self.rows.lock().get_mut(session_id)
            && row
                .standalone_sse
                .as_ref()
                .is_some_and(|stream| stream.sender.same_channel(sender))
        {
            row.standalone_sse = None;
            row.last_seen = now();
        }
    }

    // Check idle and close admission under the same lock as begin_call. Keep
    // admitted work tracked even when a client has disconnected or deleted.
    pub fn begin_shutdown(
        &self,
        require_idle: bool,
        processes_idle: impl FnOnce() -> bool,
    ) -> bool {
        self.begin_shutdown_with_policy(require_idle, false, processes_idle)
    }

    pub fn begin_shutdown_with_policy(
        &self,
        require_idle: bool,
        allow_idle_sessions: bool,
        processes_idle: impl FnOnce() -> bool,
    ) -> bool {
        let mut rows = self.rows.lock();
        if require_idle {
            // Default: preserve even a thinking/reconnecting client.
            // Only an explicitly confirmed maintenance operation may
            // retire idle sessions. Never cancel admitted work for it.
            self.prune(&mut rows, now());
            if (!allow_idle_sessions && !rows.is_empty())
                || rows.values().any(|row| row.active_calls != 0)
                || !processes_idle()
            {
                return false;
            }
        }
        self.accepting.store(false, Ordering::Release);
        rows.retain(|_, row| {
            row.standalone_sse = None;
            row.active_calls != 0
        });
        true
    }

    pub async fn wait_idle(&self) {
        while self.rows.lock().values().any(|row| row.active_calls != 0) {
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    }

    pub fn snapshot(&self) -> (usize, usize, Value) {
        let (records, live_sse, active_calls) = {
            let timestamp = now();
            let mut rows = self.rows.lock();
            self.prune(&mut rows, timestamp);
            let (live_sse, active_calls) =
                rows.values().fold((0, 0), |(live_sse, active_calls), row| {
                    (
                        live_sse + usize::from(Self::has_live_sse(row)),
                        active_calls + row.active_calls as usize,
                    )
                });
            (rows.len(), live_sse, active_calls)
        };
        let pressure = json!({
            "status": if records >= MAX_MCP_SESSION_RECORDS { "red" } else if records >= SOFT_MCP_SESSION_RECORDS { "yellow" } else { "green" },
            "records": records,
            "accepting": self.accepting.load(Ordering::Acquire),
            "call_limit": MAX_TOTAL_CALLS,
            "per_session_call_limit": MAX_SESSION_CALLS,
            "soft_limit": SOFT_MCP_SESSION_RECORDS,
            "hard_limit": MAX_MCP_SESSION_RECORDS,
            "headroom": MAX_MCP_SESSION_RECORDS.saturating_sub(records),
            "live_sse": live_sse,
            "active_calls": active_calls,
            "idle_closed": self.idle_closed.load(Ordering::Relaxed),
            "pressure_closed": self.pressure_closed.load(Ordering::Relaxed),
            "rejected": self.rejected.load(Ordering::Relaxed)
        });
        (records, live_sse, pressure)
    }

    #[cfg(test)]
    fn rows(&self) -> Vec<McpSessionRecord> {
        self.rows.lock().values().cloned().collect()
    }
}
impl Connections {
    pub fn record(&self, ip: &str, agent: &str) {
        let timestamp = now();
        let key = format!("{ip}\0{agent}");
        let mut rows = self.rows.lock();
        rows.retain(|_, row| timestamp.saturating_sub(row.last_seen) <= 86400);
        if !rows.contains_key(&key) && rows.len() >= MAX_CONNECTION_RECORDS {
            let oldest = rows
                .iter()
                .min_by_key(|(_, row)| row.last_seen)
                .map(|(key, _)| key.clone());
            if let Some(oldest) = oldest {
                rows.remove(&oldest);
            }
        }
        rows.entry(key)
            .and_modify(|r| {
                r.last_seen = timestamp;
                r.requests += 1
            })
            .or_insert(ConnectionRecord {
                ip: trunc(ip, 128),
                user_agent: trunc(agent, 180),
                first_seen: timestamp,
                last_seen: timestamp,
                requests: 1,
            });
    }
    pub fn rows(&self) -> Vec<ConnectionRecord> {
        let mut v: Vec<_> = self.rows.lock().values().cloned().collect();
        v.sort_by_key(|r| std::cmp::Reverse(r.last_seen));
        v
    }
    pub fn active_count(&self) -> usize {
        let cutoff = now().saturating_sub(90);
        self.rows
            .lock()
            .values()
            .filter(|r| r.last_seen >= cutoff)
            .count()
    }
}

#[derive(Clone, Serialize)]
pub struct ChatSessionRecord {
    pub session_id: String,
    pub label: String,
    pub subject: String,
    pub organization: String,
    pub user_agent: String,
    pub locale: String,
    pub browser_title: String,
    pub conversation_id: String,
    pub browser_url: String,
    pub first_seen: u64,
    pub last_seen: u64,
    pub tool_calls: u64,
    pub in_flight: u64,
    pub last_tool: String,
    pub last_status: String,
    pub last_result_chars: usize,
    pub last_duration_ms: u128,
    pub last_truncated: bool,
}

#[derive(Default)]
pub struct ChatSessions {
    rows: Mutex<HashMap<String, ChatSessionRecord>>,
    next: AtomicU64,
}
impl ChatSessions {
    pub fn begin(
        &self,
        meta: Option<&Value>,
        tool: &str,
        browser: Option<&BrowserState>,
    ) -> Option<String> {
        let meta = meta?.as_object()?;
        let id = meta.get("openai/session")?.as_str()?.to_string();
        if id.is_empty() {
            return None;
        }
        let timestamp = now();
        let mut rows = self.rows.lock();
        rows.retain(|_, r| r.in_flight > 0 || timestamp.saturating_sub(r.last_seen) <= 86400);
        if !rows.contains_key(&id) && rows.len() >= MAX_CHAT_SESSION_RECORDS {
            let oldest = rows
                .iter()
                .filter(|(_, row)| row.in_flight == 0)
                .min_by_key(|(_, row)| row.last_seen)
                .map(|(key, _)| key.clone());
            rows.remove(&oldest?);
        }
        let label_num = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let row = rows.entry(id.clone()).or_insert_with(|| ChatSessionRecord {
            session_id: id.clone(),
            label: format!("채팅 {label_num}"),
            subject: String::new(),
            organization: String::new(),
            user_agent: String::new(),
            locale: String::new(),
            browser_title: String::new(),
            conversation_id: String::new(),
            browser_url: String::new(),
            first_seen: timestamp,
            last_seen: timestamp,
            tool_calls: 0,
            in_flight: 0,
            last_tool: String::new(),
            last_status: String::new(),
            last_result_chars: 0,
            last_duration_ms: 0,
            last_truncated: false,
        });
        for (key, target, limit) in [
            ("openai/subject", &mut row.subject, 256),
            ("openai/organization", &mut row.organization, 256),
            ("openai/userAgent", &mut row.user_agent, 180),
            ("openai/locale", &mut row.locale, 32),
        ] {
            if let Some(v) = meta.get(key).and_then(Value::as_str)
                && !v.is_empty()
            {
                *target = trunc(v, limit)
            }
        }
        if let Some(browser) = browser
            && browser.connected
            && !browser.conversation_id.is_empty()
            && (row.conversation_id.is_empty() || row.conversation_id == browser.conversation_id)
        {
            row.conversation_id = browser.conversation_id.clone();
            row.browser_title = browser.title.clone();
            row.browser_url = browser.url.clone();
        }
        row.last_seen = timestamp;
        row.tool_calls += 1;
        row.in_flight += 1;
        row.last_tool = trunc(tool, 128);
        Some(id)
    }
    pub fn end(
        &self,
        id: Option<&str>,
        status: &str,
        result_chars: usize,
        duration_ms: u128,
        truncated: bool,
    ) {
        if let Some(id) = id
            && let Some(r) = self.rows.lock().get_mut(id)
        {
            r.in_flight = r.in_flight.saturating_sub(1);
            r.last_status = trunc(status, 32);
            r.last_result_chars = result_chars;
            r.last_duration_ms = duration_ms;
            r.last_truncated = truncated
        }
    }
    pub fn rows(&self) -> Vec<ChatSessionRecord> {
        let mut v: Vec<_> = self.rows.lock().values().cloned().collect();
        v.sort_by_key(|r| std::cmp::Reverse(r.last_seen));
        v
    }
    pub fn active_count(&self) -> usize {
        let cutoff = now().saturating_sub(90);
        self.rows
            .lock()
            .values()
            .filter(|r| r.in_flight > 0 || r.last_seen >= cutoff)
            .count()
    }

    pub fn remove_closed_browser_sessions(&self, open_conversations: &HashSet<String>) -> usize {
        let mut rows = self.rows.lock();
        let before = rows.len();
        rows.retain(|_, row| {
            row.conversation_id.is_empty()
                || row.in_flight > 0
                || open_conversations.contains(&row.conversation_id)
        });
        before.saturating_sub(rows.len())
    }
}

#[derive(Clone, Deserialize)]
pub struct BrowserHeartbeat {
    #[serde(default)]
    pub instance_id: String,
    #[serde(default)]
    pub browser_name: String,
    #[serde(default)]
    pub extension_version: String,
    #[serde(default)]
    pub conversation_id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub url: String,
    pub tab_id: Option<u64>,
    #[serde(default)]
    pub tabs: Vec<BrowserTabHeartbeat>,
}

#[derive(Clone, Deserialize)]
pub struct BrowserTabHeartbeat {
    pub tab_id: Option<u64>,
    #[serde(default)]
    pub conversation_id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub active: bool,
    #[serde(default)]
    pub status: String,
}

#[derive(Clone, Default, Serialize)]
pub struct BrowserTabState {
    pub tab_id: u64,
    pub conversation_id: String,
    pub title: String,
    pub url: String,
    pub active: bool,
    pub status: String,
}

#[derive(Clone, Default, Serialize)]
pub struct BrowserState {
    pub connected: bool,
    pub instance_id: String,
    pub browser_name: String,
    pub extension_version: String,
    pub conversation_id: String,
    pub title: String,
    pub url: String,
    pub tab_id: Option<u64>,
    pub tabs: Vec<BrowserTabState>,
    pub last_seen: u64,
}

#[derive(Default)]
pub struct BrowserClients {
    rows: Mutex<HashMap<String, BrowserState>>,
}

fn normalized_browser_name(value: &str) -> String {
    match value.trim() {
        "Chrome" | "Chromium" | "Edge" | "Firefox" | "Opera" | "Vivaldi" => value.trim().into(),
        _ => "Chromium".into(),
    }
}

impl BrowserClients {
    pub fn heartbeat(&self, heartbeat: BrowserHeartbeat) -> Result<BrowserState, &'static str> {
        let instance_id = trunc(heartbeat.instance_id.trim(), 128);
        if instance_id.is_empty() {
            return Err("instance_id is required");
        }
        let timestamp = now();
        let tabs = heartbeat
            .tabs
            .into_iter()
            .filter_map(|tab| {
                let tab_id = tab.tab_id?;
                let url = trunc(tab.url.trim(), 2048);
                if !url.starts_with("https://chatgpt.com/")
                    && !url.starts_with("https://chat.openai.com/")
                {
                    return None;
                }
                Some(BrowserTabState {
                    tab_id,
                    conversation_id: trunc(tab.conversation_id.trim(), 256),
                    title: trunc(tab.title.trim(), 256),
                    url,
                    active: tab.active,
                    status: match tab.status.as_str() {
                        "generating" => "generating".into(),
                        "settling" => "settling".into(),
                        "recovering" => "recovering".into(),
                        _ => "idle".into(),
                    },
                })
            })
            .take(64)
            .collect();
        let mut rows = self.rows.lock();
        rows.retain(|_, row| {
            timestamp.saturating_sub(row.last_seen) <= BROWSER_HEARTBEAT_TTL_SECONDS
        });
        if !rows.contains_key(&instance_id)
            && rows.len() >= MAX_BROWSER_CLIENT_RECORDS
            && let Some(oldest) = rows
                .iter()
                .min_by_key(|(_, row)| row.last_seen)
                .map(|(key, _)| key.clone())
        {
            rows.remove(&oldest);
        }
        let state = BrowserState {
            connected: true,
            instance_id: instance_id.clone(),
            browser_name: normalized_browser_name(&heartbeat.browser_name),
            extension_version: trunc(heartbeat.extension_version.trim(), 32),
            conversation_id: trunc(heartbeat.conversation_id.trim(), 256),
            title: trunc(heartbeat.title.trim(), 256),
            url: trunc(heartbeat.url.trim(), 2048),
            tab_id: heartbeat.tab_id,
            tabs,
            last_seen: timestamp,
        };
        rows.insert(instance_id, state.clone());
        Ok(state)
    }

    pub fn disconnect(&self, instance_id: &str) -> bool {
        self.rows.lock().remove(instance_id.trim()).is_some()
    }

    pub fn snapshot(&self) -> BrowserState {
        self.snapshot_at(now())
    }

    pub fn open_conversation_ids(&self) -> HashSet<String> {
        let timestamp = now();
        let rows = self.rows.lock();
        let mut conversations = HashSet::new();
        for row in rows
            .values()
            .filter(|row| timestamp.saturating_sub(row.last_seen) <= BROWSER_HEARTBEAT_TTL_SECONDS)
        {
            if !row.conversation_id.is_empty() {
                conversations.insert(row.conversation_id.clone());
            }
            for tab in &row.tabs {
                if !tab.conversation_id.is_empty() {
                    conversations.insert(tab.conversation_id.clone());
                }
            }
        }
        conversations
    }

    fn snapshot_at(&self, timestamp: u64) -> BrowserState {
        self.rows
            .lock()
            .values()
            .filter(|row| timestamp.saturating_sub(row.last_seen) <= BROWSER_HEARTBEAT_TTL_SECONDS)
            .max_by_key(|row| row.last_seen)
            .cloned()
            .unwrap_or_default()
    }
}

fn normalized_message(value: &str, limit: usize) -> String {
    let mut output = String::new();
    let mut remaining = limit;
    for word in value.split_whitespace() {
        if remaining == 0 {
            break;
        }
        if !output.is_empty() {
            output.push(' ');
            remaining -= 1;
        }
        for ch in word.chars().take(remaining) {
            output.push(ch);
            remaining -= 1;
        }
    }
    output
}

pub fn trunc(value: &str, max: usize) -> String {
    value.chars().take(max).collect()
}

#[cfg(test)]
mod tests {
    use super::{
        AttachSseResult, BROWSER_HEARTBEAT_TTL_SECONDS, BrowserClients, BrowserHeartbeat,
        BrowserTabHeartbeat, ChatSessions, DIAGNOSTIC_CLASSIFICATION_VERSION, DiagnosticEvent,
        Diagnostics, MAX_DIAGNOSTIC_RECORDS, MAX_MCP_SESSION_RECORDS, MCP_IDLE_SESSION_TTL_SECONDS,
        McpSessions, SessionError, now,
    };
    use serde_json::json;
    use std::{collections::VecDeque, fs, sync::atomic::Ordering};

    fn temp_path(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "webjk-state-test-{name}-{}",
            uuid::Uuid::new_v4().simple()
        ))
    }

    #[test]
    fn diagnostics_survive_restart_respect_cap_and_clear_durably() {
        let root = temp_path("diagnostics");
        let path = root.join("diagnostics.json");
        let first = Diagnostics::load(path.clone());
        first.record("error", "MCP 도구", "read_text_file", "first error");
        first.record("warning", "MCP 도구", "search_files", "second warning");
        drop(first);

        let reopened = Diagnostics::load(path.clone());
        let rows = reopened.rows();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].message, "second warning");
        assert_eq!(reopened.counts(), (1, 1));
        drop(reopened);

        fs::create_dir_all(&root).unwrap();
        let oversized = (1..=(MAX_DIAGNOSTIC_RECORDS as u64 + 5))
            .map(|event_id| DiagnosticEvent {
                classification_version: 0,
                event_id,
                timestamp: event_id,
                level: "warning".into(),
                source: "test".into(),
                operation: "cap".into(),
                message: format!("event {event_id}"),
            })
            .collect::<VecDeque<_>>();
        fs::write(&path, serde_json::to_vec(&oversized).unwrap()).unwrap();
        let capped = Diagnostics::load(path.clone());
        let rows = capped.rows();
        assert_eq!(rows.len(), MAX_DIAGNOSTIC_RECORDS);
        assert_eq!(rows[0].event_id, MAX_DIAGNOSTIC_RECORDS as u64 + 5);
        assert_eq!(rows.last().unwrap().event_id, 6);

        assert_eq!(capped.counts(), (0, MAX_DIAGNOSTIC_RECORDS));
        capped.record("error", "test", "cap", "replaces oldest warning");
        assert_eq!(capped.counts(), (1, MAX_DIAGNOSTIC_RECORDS - 1));
        capped.record("info", "test", "cap", "not counted as a warning");
        assert_eq!(capped.counts(), (1, MAX_DIAGNOSTIC_RECORDS - 2));
        capped.clear().unwrap();
        assert_eq!(capped.counts(), (0, 0));
        drop(capped);
        let cleared = Diagnostics::load(path.clone());
        assert!(cleared.rows().is_empty());
        assert_eq!(cleared.counts(), (0, 0));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn diagnostic_wave_preserves_order_counts_and_durable_format() {
        let root = temp_path("diagnostic-wave");
        let path = root.join("diagnostics.json");
        let log = Diagnostics::load(path.clone());
        log.record_many([
            ("warning", "batch", "first", "input"),
            ("error", "batch", "second", "I/O failure"),
            ("info", "batch", "third", "한글🙂"),
        ]);
        let rows: VecDeque<DiagnosticEvent> =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            rows.iter().map(|r| r.event_id).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        assert_eq!(rows[2].message, "한글🙂");
        drop(log);
        let reopened = Diagnostics::load(path);
        assert_eq!(reopened.counts(), (1, 1));
        assert_eq!(reopened.rows().len(), 3);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn diagnostic_external_change_blocks_durable_overwrite_and_clear() {
        let root = temp_path("diagnostic-drift");
        let path = root.join("diagnostics.json");
        let log = Diagnostics::load(path.clone());
        log.record("warning", "test", "write", "old");
        fs::write(&path, b"external diagnostic data").unwrap();
        log.record("error", "test", "write", "new");
        assert!(log.clear().is_err());
        assert_eq!(fs::read(&path).unwrap(), b"external diagnostic data");
        assert_eq!(log.counts(), (1, 1));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn diagnostic_corruption_and_failed_clear_do_not_erase_history() {
        let root = temp_path("diagnostic-preservation");
        fs::create_dir_all(&root).unwrap();
        let path = root.join("diagnostics.json");
        fs::write(&path, b"[damaged").unwrap();
        let log = Diagnostics::load(path.clone());
        log.record("error", "test", "write", "new I/O error");
        assert!(log.clear().is_err());
        assert_eq!(fs::read(&path).unwrap(), b"[damaged");
        assert_eq!(log.counts(), (1, 0));
        drop(log);
        fs::remove_file(&path).unwrap();
        let log = Diagnostics::load(path.clone());
        log.record("warning", "test", "write", "original warning");
        let durable = fs::read(&path).unwrap();
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(log.clear().is_err());
        assert_eq!(log.counts(), (0, 1));
        fs::remove_dir(&path).unwrap();
        fs::write(&path, &durable).unwrap();
        assert_eq!(Diagnostics::load(path).counts(), (0, 1));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    #[ignore = "manual real JSON storage benchmark"]
    fn benchmark_diagnostic_wave() {
        use std::time::Instant;
        let root = temp_path("diagnostic-benchmark");
        fs::create_dir_all(&root).unwrap();
        let seed = (1..=MAX_DIAGNOSTIC_RECORDS as u64)
            .map(|event_id| DiagnosticEvent {
                classification_version: 0,
                event_id,
                timestamp: event_id,
                level: "warning".into(),
                source: "fixture".into(),
                operation: "read_text_files".into(),
                message: "fixture missing file 한글🙂".repeat(4),
            })
            .collect::<VecDeque<_>>();
        let bytes = serde_json::to_vec(&seed).unwrap();
        let events = [("warning", "batch", "read", "missing fixture"); 4];
        let mut before = Vec::new();
        let mut after = Vec::new();
        for trial in 0..7 {
            for batch in if trial % 2 == 0 {
                [false, true]
            } else {
                [true, false]
            } {
                let path = root.join(if batch { "batch.json" } else { "single.json" });
                fs::write(&path, &bytes).unwrap();
                let log = Diagnostics::load(path.clone());
                let start = Instant::now();
                if batch {
                    log.record_many(events);
                } else {
                    for (l, s, o, m) in events {
                        log.record(l, s, o, m);
                    }
                }
                let elapsed = start.elapsed().as_secs_f64() * 1000.0;
                assert_eq!(log.counts(), (0, MAX_DIAGNOSTIC_RECORDS));
                assert_eq!(log.rows()[0].event_id, MAX_DIAGNOSTIC_RECORDS as u64 + 4);
                assert_eq!(Diagnostics::load(path).rows()[0].message, "missing fixture");
                if batch {
                    after.push(elapsed);
                } else {
                    before.push(elapsed);
                }
            }
        }
        before.sort_by(f64::total_cmp);
        after.sort_by(f64::total_cmp);
        println!(
            "PRODUCT JSON WAVE: 10000 rows, 4 events, 7 paired runs: baseline_p50_ms={:.3} candidate_p50_ms={:.3} reduction_pct={:.2}",
            before[3],
            after[3],
            100.0 * (1.0 - after[3] / before[3])
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn diagnostics_reclassify_historical_input_rejections() {
        let root = temp_path("diagnostic-reclassification");
        let path = root.join("diagnostics.json");
        fs::create_dir_all(&root).unwrap();
        let rows = VecDeque::from([
            DiagnosticEvent {
                classification_version: 0,
                event_id: 1,
                timestamp: 1,
                level: "error".into(),
                source: "MCP 도구".into(),
                operation: "apply_patch".into(),
                message: "Error executing tool apply_patch: Patch contains no file operations"
                    .into(),
            },
            DiagnosticEvent {
                classification_version: 0,
                event_id: 2,
                timestamp: 2,
                level: "error".into(),
                source: "MCP 도구".into(),
                operation: "apply_patch".into(),
                message: "Error executing tool apply_patch: rollback failed after an I/O fault"
                    .into(),
            },
            DiagnosticEvent {
                classification_version: 0,
                event_id: 3,
                timestamp: 3,
                level: "error".into(),
                source: "MCP 도구".into(),
                operation: "apply_patch".into(),
                message: "Error executing tool apply_patch: Patch must start with '*** Begin Patch'"
                    .into(),
            },
            DiagnosticEvent {
                classification_version: 0,
                event_id: 4,
                timestamp: 4,
                level: "error".into(),
                source: "MCP 도구".into(),
                operation: "undo_edit".into(),
                message: "Error executing tool undo_edit: unknown or expired edit_id".into(),
            },
            DiagnosticEvent {
                classification_version: 0,
                event_id: 5,
                timestamp: 5,
                level: "error".into(),
                source: "MCP 도구".into(),
                operation: "search_files".into(),
                message: "Error executing tool search_files: 시스템에서 파일에 액세스할 수 없습니다. (os error 1920)"
                    .into(),
            },
        ]);
        fs::write(&path, serde_json::to_vec(&rows).unwrap()).unwrap();

        let diagnostics = Diagnostics::load(path.clone());
        assert_eq!(diagnostics.counts(), (1, 4));
        drop(diagnostics);
        assert_eq!(Diagnostics::load(path.clone()).counts(), (1, 4));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn diagnostics_migrate_recent_validation_errors_without_erasing_real_failures() {
        let root = temp_path("recent-diagnostic-reclassification");
        let path = root.join("diagnostics.json");
        fs::create_dir_all(&root).unwrap();
        let messages = [
            "Error executing tool list_directory: cursor is past the end of the directory",
            "Error executing tool apply_patch: Invalid update line in note.txt: line",
            "Error executing tool apply_patch: request_id was already used with different tool arguments",
            "Error executing tool workflow_apply: patch affects a path that was not declared during workflow_inspect",
            "Error executing tool workflow_apply: unknown workflow_id",
            "Error executing tool workflow_inspect: workflow target must be a file: folder",
            "Error executing tool search_files: ripgrep is not available",
            "Error executing tool apply_patch: rollback failed after an I/O fault",
            "Error executing tool workflow_apply: could not read workflow inspection",
        ];
        let rows = messages
            .iter()
            .enumerate()
            .map(|(index, message)| DiagnosticEvent {
                classification_version: 0,
                event_id: index as u64 + 1,
                timestamp: index as u64 + 1,
                level: "error".into(),
                source: "MCP 도구".into(),
                operation: "test".into(),
                message: (*message).into(),
            })
            .collect::<VecDeque<_>>();
        fs::write(&path, serde_json::to_vec(&rows).unwrap()).unwrap();
        let diagnostics = Diagnostics::load(path.clone());
        assert_eq!(diagnostics.counts(), (3, 6));
        let migrated = diagnostics.rows();
        assert_eq!(migrated.len(), messages.len());
        for row in &migrated {
            assert_eq!(row.message, messages[row.event_id as usize - 1]);
            assert_eq!(row.timestamp, row.event_id);
        }
        drop(diagnostics);
        let reloaded = Diagnostics::load(path);
        assert_eq!(reloaded.counts(), (3, 6));
        assert_eq!(reloaded.rows().len(), messages.len());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn migration_keeps_unknown_external_failures_and_verified_errors() {
        let root = temp_path("diagnostic-severity-version");
        let path = root.join("diagnostics.json");
        fs::create_dir_all(&root).unwrap();
        let make = |id, source: &str, message: &str, version| DiagnosticEvent {
            event_id: id,
            timestamp: id,
            level: "error".into(),
            source: source.into(),
            operation: "apply_patch".into(),
            message: message.into(),
            classification_version: version,
        };
        let rows = VecDeque::from([
            make(
                1,
                "MCP 도구",
                "Error executing tool apply_patch: Update File needs a hunk or Move to: sample",
                0,
            ),
            make(2, "EmuCap MCP", "file not found", 0),
            make(
                3,
                "MCP 도구",
                "file not found",
                DIAGNOSTIC_CLASSIFICATION_VERSION,
            ),
            make(
                4,
                "MCP 도구",
                "translation workflow ledger is invalid: invalid UTF-8",
                0,
            ),
        ]);
        fs::write(&path, serde_json::to_vec(&rows).unwrap()).unwrap();
        let log = Diagnostics::load(path.clone());
        assert_eq!(log.counts(), (3, 1));
        assert_eq!(log.rows().len(), 4);
        let first = fs::read(&path).unwrap();
        drop(log);
        assert_eq!(Diagnostics::load(path.clone()).counts(), (3, 1));
        assert_eq!(fs::read(&path).unwrap(), first);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn diagnostic_revision_tracks_changes_clear_and_restart() {
        let root = temp_path("diagnostic-revision");
        let path = root.join("diagnostics.json");
        let d = Diagnostics::load(path.clone());
        let (first, rows, _, _) = d.conditional_rows(None);
        assert!(rows.unwrap().is_empty());
        assert!(d.conditional_rows(Some(&first)).1.is_none());
        d.record("warning", "test", "read", "한글");
        let (second, rows, errors, warnings) = d.conditional_rows(Some(&first));
        assert_ne!(first, second);
        assert_eq!((errors, warnings), (0, 1));
        assert_eq!(rows.unwrap().len(), 1);
        assert!(d.conditional_rows(Some(&second)).1.is_none());
        d.clear().unwrap();
        let (third, rows, _, _) = d.conditional_rows(Some(&second));
        assert_ne!(first, third);
        assert!(rows.unwrap().is_empty());
        d.record("info", "user_notice", "fixture", "after clear");
        assert_eq!(d.rows()[0].event_id, 2);
        let restarted = Diagnostics::load(path);
        assert!(restarted.conditional_rows(Some(&third)).1.is_some());
        assert_ne!(restarted.conditional_rows(None).0, third);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn mcp_sessions_create_touch_and_close() {
        let sessions = McpSessions::default();
        let id = sessions.create("2025-06-18", "").unwrap();
        assert_eq!(id.len(), 32);
        assert_eq!(sessions.snapshot().0, 1);
        assert_eq!(sessions.touch(&id, "", None).as_deref(), Ok("2025-06-18"));
        assert_eq!(sessions.rows()[0].session_id, id);
        assert!(sessions.close(&id, "", None).is_ok());
        assert!(sessions.close(&id, "", None).is_err());
        assert_eq!(sessions.snapshot().0, 0);
    }

    #[test]
    fn mcp_session_allows_one_live_get_stream() {
        let sessions = McpSessions::default();
        let id = sessions.create("2025-06-18", "").unwrap();
        let (first_sender, first_receiver) = tokio::sync::mpsc::channel(1);
        assert!(matches!(
            sessions.attach_sse(&id, "", None, first_sender),
            AttachSseResult::Attached(_)
        ));
        let (conflict_sender, _conflict_receiver) = tokio::sync::mpsc::channel(1);
        assert!(matches!(
            sessions.attach_sse(&id, "", None, conflict_sender),
            AttachSseResult::Conflict
        ));
        drop(first_receiver);
        let (replacement_sender, _replacement_receiver) = tokio::sync::mpsc::channel(1);
        assert!(matches!(
            sessions.attach_sse(&id, "", None, replacement_sender),
            AttachSseResult::Attached(_)
        ));
        sessions.begin_shutdown(false, || true);
        assert_eq!(sessions.snapshot().0, 0);
    }

    #[test]
    fn stale_idle_mcp_sessions_are_pruned_but_live_sse_is_retained() {
        let sessions = McpSessions::default();
        let idle_id = sessions.create("2025-06-18", "").unwrap();
        let live_id = sessions.create("2025-06-18", "").unwrap();
        let (sender, receiver) = tokio::sync::mpsc::channel(1);
        assert!(matches!(
            sessions.attach_sse(&live_id, "", None, sender),
            AttachSseResult::Attached(_)
        ));
        let stale = now().saturating_sub(MCP_IDLE_SESSION_TTL_SECONDS + 1);
        {
            let mut rows = sessions.rows.lock();
            rows.get_mut(&idle_id).unwrap().last_seen = stale;
            rows.get_mut(&live_id).unwrap().last_seen = stale;
        }
        let (records, live_sse, pressure) = sessions.snapshot();
        assert_eq!((records, live_sse), (1, 1));
        assert_eq!(pressure["records"], records);
        assert_eq!(pressure["live_sse"], live_sse);
        drop(receiver);
        let (records, live_sse, _) = sessions.snapshot();
        assert_eq!((records, live_sse), (1, 0));
        assert!(!sessions.begin_shutdown(true, || true));
        sessions.rows.lock().get_mut(&live_id).unwrap().last_seen = stale;
        assert_eq!(sessions.snapshot().0, 0);
    }

    #[test]
    fn active_calls_survive_idle_pruning_and_capacity_rejects_without_eviction() {
        let sessions = McpSessions::default();
        let mut ids = Vec::new();
        for _ in 0..MAX_MCP_SESSION_RECORDS {
            let id = sessions.create("2025-06-18", "").unwrap();
            assert!(sessions.begin_call(&id, "", None, "1").is_ok());
            ids.push(id);
        }
        {
            let mut rows = sessions.rows.lock();
            for row in rows.values_mut() {
                row.last_seen = now().saturating_sub(MCP_IDLE_SESSION_TTL_SECONDS + 1);
            }
        }
        assert_eq!(sessions.snapshot().0, MAX_MCP_SESSION_RECORDS);
        assert!(sessions.create("2025-06-18", "").is_none());
        let (_, _, pressure) = sessions.snapshot();
        assert_eq!(pressure["status"], "red");
        assert_eq!(pressure["active_calls"], MAX_MCP_SESSION_RECORDS);
        assert_eq!(pressure["rejected"], 1);
        for id in ids {
            sessions.end_call(&id, "1");
        }
    }

    #[test]
    fn fresh_detached_sessions_survive_capacity_pressure() {
        let sessions = McpSessions::default();
        let mut ids = Vec::new();
        for _ in 0..MAX_MCP_SESSION_RECORDS {
            ids.push(sessions.create("2025-06-18", "").unwrap());
        }
        // A disconnected client may legitimately think for several minutes.
        for row in sessions.rows.lock().values_mut() {
            row.last_seen = now().saturating_sub(180);
        }
        assert!(sessions.create("2025-06-18", "").is_none());
        assert_eq!(sessions.snapshot().0, MAX_MCP_SESSION_RECORDS);
        for id in &ids {
            assert!(sessions.touch(id, "", None).is_ok());
        }
        sessions.close(&ids[0], "", None).unwrap();
        assert!(sessions.create("2025-06-18", "").is_some());
    }

    #[test]
    fn confirmed_maintenance_retires_only_idle_sessions() {
        let sessions = McpSessions::default();
        let live = sessions.create("2025-06-18", "").unwrap();
        let detached = sessions.create("2025-06-18", "").unwrap();
        let (sender, _receiver) = tokio::sync::mpsc::channel(1);
        assert!(matches!(
            sessions.attach_sse(&live, "", None, sender),
            AttachSseResult::Attached(_)
        ));
        assert!(!sessions.begin_shutdown(true, || true));
        assert!(!sessions.begin_shutdown_with_policy(true, true, || false));
        let call = sessions.begin_call(&detached, "", None, "work").unwrap();
        assert!(!sessions.begin_shutdown_with_policy(true, true, || true));
        assert!(!call.load(Ordering::Acquire));
        assert!(sessions.touch(&live, "", None).is_ok());
        sessions.end_call(&detached, "work");
        assert!(sessions.begin_shutdown_with_policy(true, true, || true));
        assert_eq!(sessions.snapshot().0, 0);
        assert!(sessions.create("2025-06-18", "").is_none());
        assert!(sessions.begin_call(&live, "", None, "late").is_err());
    }

    #[test]
    fn idle_update_never_retires_open_or_reconnecting_sessions() {
        let sessions = McpSessions::default();
        let id = sessions.create("2025-06-18", "").unwrap();
        assert!(!sessions.begin_shutdown(true, || true));
        let (sender, receiver) = tokio::sync::mpsc::channel(1);
        assert!(matches!(
            sessions.attach_sse(&id, "", None, sender.clone()),
            AttachSseResult::Attached(_)
        ));
        sessions.rows.lock().get_mut(&id).unwrap().last_seen = now().saturating_sub(86401);
        assert_eq!(sessions.snapshot().1, 1);
        assert!(!sessions.begin_shutdown(true, || true));
        drop(receiver);
        sessions.detach_sse(&id, &sender);
        assert_eq!(sessions.snapshot().0, 1);
        assert_eq!(sessions.snapshot().1, 0);
        assert!(!sessions.begin_shutdown(true, || true));
        assert_eq!(sessions.touch(&id, "", None).as_deref(), Ok("2025-06-18"));
        sessions.close(&id, "", None).unwrap();
        assert!(sessions.begin_shutdown(true, || true));
        assert!(sessions.create("2025-06-18", "").is_none());
    }

    #[test]
    fn session_ownership_protocol_and_typed_cancel_are_isolated() {
        let sessions = McpSessions::default();
        let id = sessions.create("2025-06-18", "grant-a").unwrap();
        assert_eq!(
            sessions.touch(&id, "grant-b", None),
            Err(SessionError::Missing)
        );
        assert_eq!(
            sessions.touch(&id, "grant-a", Some("2025-03-26")),
            Err(SessionError::Protocol)
        );
        let number = sessions.begin_call(&id, "grant-a", None, "7").unwrap();
        let string = sessions.begin_call(&id, "grant-a", None, "\"7\"").unwrap();
        assert!(matches!(
            sessions.begin_call(&id, "grant-a", None, "7"),
            Err(SessionError::Conflict)
        ));
        assert!(sessions.cancel(&id, "grant-b", None, "7").is_err());
        sessions.cancel(&id, "grant-a", None, "7").unwrap();
        assert!(number.load(Ordering::Acquire));
        assert!(!string.load(Ordering::Acquire));
        assert!(sessions.close(&id, "grant-b", None).is_err());
        sessions.close(&id, "grant-a", None).unwrap();
        assert!(string.load(Ordering::Acquire));
        assert!(sessions.touch(&id, "grant-a", None).is_err());
        assert_eq!(sessions.snapshot().2["active_calls"], 2);
        assert!(!sessions.begin_shutdown(true, || true));
        sessions.end_call(&id, "7");
        sessions.end_call(&id, "\"7\"");
        assert_eq!(sessions.snapshot().0, 0);
        assert!(!sessions.begin_shutdown(true, || false));
        assert!(sessions.begin_shutdown(true, || true));
        assert!(sessions.create("2025-06-18", "grant-a").is_none());
    }

    #[test]
    fn revoke_closes_only_matching_grant_and_preserves_active_work() {
        let sessions = McpSessions::default();
        let a = sessions.create("2025-06-18", "a").unwrap();
        let b = sessions.create("2025-06-18", "b").unwrap();
        let call = sessions.begin_call(&a, "a", None, "1").unwrap();
        sessions.close_owner("a");
        assert!(call.load(Ordering::Acquire));
        assert!(sessions.touch(&a, "a", None).is_err());
        assert!(sessions.touch(&b, "b", None).is_ok());
        assert_eq!(sessions.snapshot().2["active_calls"], 1);
        sessions.end_call(&a, "1");
        assert_eq!(sessions.snapshot().0, 1);
    }

    #[test]
    fn browser_heartbeat_expires_disconnects_and_links_chat_title() {
        let browsers = BrowserClients::default();
        let browser = browsers
            .heartbeat(BrowserHeartbeat {
                instance_id: "extension-instance".into(),
                browser_name: "Vivaldi".into(),
                extension_version: "0.3.0".into(),
                conversation_id: "conversation-123".into(),
                title: "실제 채팅 제목".into(),
                url: "https://chatgpt.com/c/conversation-123".into(),
                tab_id: Some(17),
                tabs: Vec::new(),
            })
            .unwrap();
        assert!(browser.connected);
        assert_eq!(browser.browser_name, "Vivaldi");
        assert_eq!(browsers.snapshot().title, "실제 채팅 제목");

        let chats = ChatSessions::default();
        let meta = json!({"openai/session":"v1/unrelated-mcp-session"});
        let id = chats.begin(Some(&meta), "read_text_file", Some(&browser));
        chats.end(id.as_deref(), "ok", 0, 12, false);
        let row = &chats.rows()[0];
        assert_eq!(row.session_id, "v1/unrelated-mcp-session");
        assert_eq!(row.conversation_id, "conversation-123");
        assert_eq!(row.browser_title, "실제 채팅 제목");

        let updated = browsers
            .heartbeat(BrowserHeartbeat {
                instance_id: "extension-instance".into(),
                browser_name: "Vivaldi".into(),
                extension_version: "0.3.0".into(),
                conversation_id: "conversation-123".into(),
                title: "수정된 실제 제목".into(),
                url: "https://chatgpt.com/c/conversation-123".into(),
                tab_id: Some(17),
                tabs: Vec::new(),
            })
            .unwrap();
        let id = chats.begin(Some(&meta), "list_directory", Some(&updated));
        chats.end(id.as_deref(), "ok", 0, 3, false);
        assert_eq!(chats.rows()[0].browser_title, "수정된 실제 제목");

        let different = browsers
            .heartbeat(BrowserHeartbeat {
                instance_id: "extension-instance".into(),
                browser_name: "Vivaldi".into(),
                extension_version: "0.3.0".into(),
                conversation_id: "different-conversation".into(),
                title: "다른 대화".into(),
                url: "https://chatgpt.com/c/different-conversation".into(),
                tab_id: Some(17),
                tabs: Vec::new(),
            })
            .unwrap();
        let id = chats.begin(Some(&meta), "list_directory", Some(&different));
        chats.end(id.as_deref(), "ok", 0, 3, false);
        assert_eq!(chats.rows()[0].conversation_id, "conversation-123");
        assert_eq!(chats.rows()[0].browser_title, "수정된 실제 제목");

        assert!(
            !browsers
                .snapshot_at(different.last_seen + BROWSER_HEARTBEAT_TTL_SECONDS + 1)
                .connected
        );
        assert!(browsers.disconnect("extension-instance"));
        assert!(!browsers.snapshot().connected);
    }

    #[test]
    fn closed_browser_tabs_remove_only_inactive_linked_chat_sessions() {
        let browsers = BrowserClients::default();
        let browser = browsers
            .heartbeat(BrowserHeartbeat {
                instance_id: "extension-instance".into(),
                browser_name: "Chrome".into(),
                extension_version: "0.4.12".into(),
                conversation_id: "open-conversation".into(),
                title: "열린 대화".into(),
                url: "https://chatgpt.com/c/open-conversation".into(),
                tab_id: Some(17),
                tabs: vec![BrowserTabHeartbeat {
                    tab_id: Some(17),
                    conversation_id: "open-conversation".into(),
                    title: "열린 대화".into(),
                    url: "https://chatgpt.com/c/open-conversation".into(),
                    active: true,
                    status: "idle".into(),
                }],
            })
            .unwrap();
        let chats = ChatSessions::default();
        let inactive = json!({"openai/session":"inactive-linked"});
        let active = json!({"openai/session":"active-linked"});
        let unlinked = json!({"openai/session":"unlinked"});
        let inactive_id = chats.begin(Some(&inactive), "read_text_file", Some(&browser));
        chats.end(inactive_id.as_deref(), "ok", 0, 1, false);
        let active_id = chats.begin(Some(&active), "exec_command", Some(&browser));
        let unlinked_id = chats.begin(Some(&unlinked), "read_text_file", None);
        chats.end(unlinked_id.as_deref(), "ok", 0, 1, false);

        browsers
            .heartbeat(BrowserHeartbeat {
                instance_id: "extension-instance".into(),
                browser_name: "Chrome".into(),
                extension_version: "0.4.12".into(),
                conversation_id: String::new(),
                title: String::new(),
                url: String::new(),
                tab_id: None,
                tabs: Vec::new(),
            })
            .unwrap();
        let open = browsers.open_conversation_ids();
        assert!(open.is_empty());
        assert_eq!(chats.remove_closed_browser_sessions(&open), 1);
        assert_eq!(chats.rows().len(), 2);
        assert!(
            chats
                .rows()
                .iter()
                .any(|row| row.session_id == "active-linked")
        );
        assert!(chats.rows().iter().any(|row| row.session_id == "unlinked"));

        chats.end(active_id.as_deref(), "ok", 0, 1, false);
        assert_eq!(chats.remove_closed_browser_sessions(&open), 1);
        assert_eq!(chats.rows().len(), 1);
        assert_eq!(chats.rows()[0].session_id, "unlinked");
    }

    #[test]
    fn expired_browser_heartbeat_removes_closed_window_chat_session() {
        let browsers = BrowserClients::default();
        let browser = browsers
            .heartbeat(BrowserHeartbeat {
                instance_id: "closed-window".into(),
                browser_name: "Chrome".into(),
                extension_version: "0.4.12".into(),
                conversation_id: "closed-conversation".into(),
                title: "닫힌 창".into(),
                url: "https://chatgpt.com/c/closed-conversation".into(),
                tab_id: Some(23),
                tabs: Vec::new(),
            })
            .unwrap();
        let chats = ChatSessions::default();
        let meta = json!({"openai/session":"closed-window-session"});
        let id = chats.begin(Some(&meta), "read_text_file", Some(&browser));
        chats.end(id.as_deref(), "ok", 0, 1, false);

        browsers
            .rows
            .lock()
            .get_mut("closed-window")
            .unwrap()
            .last_seen = now().saturating_sub(BROWSER_HEARTBEAT_TTL_SECONDS + 1);
        let open = browsers.open_conversation_ids();
        assert!(open.is_empty());
        assert_eq!(chats.remove_closed_browser_sessions(&open), 1);
        assert!(chats.rows().is_empty());
    }
}
