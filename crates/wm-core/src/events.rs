//! Events the core pushes to the UI. Terminal output does not go through here: it has
//! its own per-session byte channel.

use serde::Serialize;

use crate::model::Id;
use crate::prompts::{AuthPrompt, ChoicePrompt, HostKeyPrompt, PromptNotice};
use crate::texts::Texts;

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum ConnState {
    Connecting,
    Authenticating,
    Connected,
    Reconnecting,
    Disconnected,
    Failed,
}

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct TransferInfo {
    pub id: String,
    pub host_id: Id,
    pub host_label: String,
    /// "upload" | "download" | "remote"
    pub direction: String,
    pub name: String,
    pub source: String,
    pub dest: String,
    /// Destination server for server-to-server copies.
    pub dest_host_id: Option<Id>,
    pub dest_host_label: Option<String>,
    /// "queued" | "running" | "paused" | "done" | "failed" | "cancelled"
    pub state: String,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub files_done: u64,
    pub files_total: u64,
    pub speed_bps: f64,
    pub eta_secs: Option<f64>,
    pub error: Option<String>,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
    pub checksum_ok: Option<bool>,
    pub attempts: u32,
}

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct TunnelStatus {
    pub id: Id,
    /// "stopped" | "starting" | "running" | "error"
    pub status: String,
    pub connections: u32,
    pub bytes_in: u64,
    pub bytes_out: u64,
    pub error: Option<String>,
    pub bound_port: Option<u16>,
}

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct AgentSession {
    pub session_id: String,
    /// "claude" | "codex" | "gemini" | "aider" | "opencode" | other
    pub kind: String,
    pub display_name: String,
    /// "working" | "waiting" | "finished" | "idle"
    pub state: String,
    pub cwd: Option<String>,
    pub pid: u32,
    pub cpu_percent: f32,
    pub memory_bytes: u64,
    pub started_at: i64,
    pub last_activity: i64,
    pub title: Option<String>,
}

#[derive(Serialize, Clone, Debug)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Event {
    ConnectionState { host_id: Id, state: ConnState, message: Option<String> },
    /// Measured after connecting and every so often while the connection lasts (None: the
    /// server didn't answer in time).
    Latency { host_id: Id, latency_ms: Option<u32> },
    HostKeyPrompt(HostKeyPrompt),
    AuthPrompt(AuthPrompt),
    ChoicePrompt(ChoicePrompt),
    /// A vault question, a text entry or a secret, open in the secure prompt window
    /// (asked again with the same id after a wrong answer).
    SecurePrompt(PromptNotice),
    PromptClosed { prompt_id: String },
    Transfer(TransferInfo),
    Tunnel(TunnelStatus),
    TerminalExit { session_id: String, code: Option<u32>, reason: String },
    TerminalState { session_id: String, state: ConnState },
    /// Session logging started (`path` set) or stopped (`path` empty).
    TerminalLog { session_id: String, path: Option<String> },
    AgentSessions { sessions: Vec<AgentSession> },
    VaultLocked,
    LibraryChanged,
    /// `tr`: the keys the UI translates title and body by (see `texts`).
    Notify {
        title: String,
        body: String,
        kind: String,
        #[serde(skip_serializing_if = "Texts::is_empty")]
        tr: Texts,
    },
}

pub trait EventSink: Send + Sync + 'static {
    fn emit(&self, event: Event);
}

/// Discards events (tests, CLI).
pub struct NullSink;

impl EventSink for NullSink {
    fn emit(&self, _event: Event) {}
}

/// Collects events (tests).
#[derive(Default)]
pub struct VecSink(pub std::sync::Mutex<Vec<Event>>);

impl EventSink for VecSink {
    fn emit(&self, event: Event) {
        self.0.lock().unwrap().push(event);
    }
}
