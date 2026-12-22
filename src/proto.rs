//! What the window and the agent service (`daemon.rs`) say to each other: one JSON object per line, over the
//! service's Unix socket. A service says the same to another service: one that reaches other machines
//! (`machines.rs`) runs `ssh HOST agent-client attach` and passes their sessions on, each `sid` written
//! `MACHINE/sid` (v6).
//!
//! Every session's events are logged in the service with a sequence number. A window attaches to a session
//! with the first number it lacks and gets the logged events from there on, then the new ones as they come:
//! a window opened later, or one that lost its connection, catches up without gaps or repeats. The log is
//! folded at the end of each turn (`log.rs`): from 1, a window gets each finished turn's messages whole, then
//! every event since; one that comes back from inside the folded part is told to start again (`Reset`).
//!
//! Compatibility: messages and fields are only ever added (new fields `#[serde(default)]`), never changed or
//! removed, so a window and a service from different builds keep talking. A line that doesn't parse is skipped.

use serde::{Deserialize, Serialize};

use crate::acp::Event;

/// One more for each message added, or each change a window must know a service has: v9, a Claude agent's
/// list keeps its own sessions (`Kind::own_past`), so HISTORY asks every agent (`Hub::want_history`).
pub const VERSION: u32 = 9;

/// What every `Err` for a `New` that couldn't be sent ends with: the window and the services passing a `New` on
/// tell it from other errors by it (a `New` that failed gets no `Opened`).
pub const NOT_OPENED: &str = "the session wasn't opened";

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(tag = "t")]
pub enum ToService {
    Hello { version: u32 },
    /// open a session: the agent command (as the service's machine runs it) in `cwd`; answered with `Opened`.
    /// `load`: the agent's session of that id opened again with its history (ACP `session/load`), `title` its
    /// name until the agent gives it (v3)
    New {
        agent: Vec<String>,
        cwd: String,
        #[serde(default)]
        load: String,
        #[serde(default)]
        title: String,
        /// one of the agents the service's Hello lists (`AgentDef::id`): its command, in place of `agent`,
        /// which an older service runs (v5). A `cwd` starting with `~` is under the home there (v5)
        #[serde(default)]
        id: String,
        /// the machine it runs on (`MachineInfo::name`), empty for the service's own; `id` is one of that
        /// machine's agents (v6)
        #[serde(default)]
        machine: String,
    },
    /// the agent's sessions (ACP `session/list`) through this session's connection, logged in it as
    /// `Event::Past` (v3)
    Past { sid: String },
    /// this session's events from `from` (its seq; 1 = all) on, then every new one
    Attach { sid: String, #[serde(default)] from: u64 },
    Detach { sid: String },
    Prompt { sid: String, text: String },
    Cancel { sid: String },
    /// the option picked for a permission request (None cancels it), and its name for the log
    Permission { sid: String, id: u64, option: Option<String>, label: String },
    /// end the session: its agent process stops, its log goes
    Close { sid: String },
    /// the raw traffic lines of the session's folded turns, for the traffic panel: answered with `Traffic`,
    /// the lines, `TrafficEnd` (v4)
    Traffic { sid: String },
    /// one of the session's config options as the agent offers them (ACP `session/set_config_option`): the
    /// reasoning effort, the model, the edit policy; the options come back as a config update (v2)
    SetConfig { sid: String, id: String, value: String },
    /// settings the agent keeps on its machine, outside the session (Hermes: `hermes config set KEY VALUE` for
    /// each pair, none to only read): the compression section is read back and logged as `Event::Settings` (v2)
    AgentSettings {
        sid: String,
        #[serde(default)]
        set: Vec<(String, String)>,
    },
    /// one of the agent's past sessions deleted for good (`Caps::delete`), by the agent of session `sid`:
    /// logged in it as `Event::Deleted` (v5)
    DeletePast { sid: String, id: String },
    /// folders for the new-session field, from the service's machine: answered with `Folders` (v5). `recent`:
    /// the session folders the window knows, newest first
    Folders {
        input: String,
        #[serde(default)]
        recent: Vec<String>,
        /// on that machine (v6)
        #[serde(default)]
        machine: String,
    },
    /// a machine to reach, if the service doesn't already (the window's `--host`): `command` the prefix that
    /// reaches it, empty for the service's own (its `machines.toml`, else `ssh -T NAME`); answered with
    /// `Machines` (v6)
    Machine {
        name: String,
        #[serde(default)]
        command: Vec<String>,
    },
    /// a session folder and the folders above it, for its icon (`icons::Folder`), on that machine: answered with
    /// `Listing` (v6)
    Listing {
        #[serde(default)]
        machine: String,
        dir: String,
    },
    /// the turn guard (`guard.rs`) off for the session's next turn, or on again (v7)
    Guard { sid: String, off: bool },
    /// the machines' load (CPU, memory, GPU) every 2 s while `on`, this machine's and those it reaches: answered
    /// with `Stats` (v7)
    Stats { on: bool },
    /// the past sessions of one of `machine`'s agents (`id`, else the command `agent`, as `New` picks one), for
    /// HISTORY when none of its sessions is open: the service starts the agent for this alone (ACP `initialize`,
    /// then `session/list`) and stops it, no session opened; answered with `PastOf` (v8)
    PastOf {
        #[serde(default)]
        machine: String,
        #[serde(default)]
        id: String,
        #[serde(default)]
        agent: Vec<String>,
    },
    /// one of them deleted for good, the same way (Hermes and OpenClaw through their CLI, others by
    /// `session/delete`): answered with `DeletedOf` (v8)
    DeletePastOf {
        #[serde(default)]
        machine: String,
        #[serde(default)]
        id: String,
        #[serde(default)]
        agent: Vec<String>,
        session: String,
    },
}

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(tag = "t")]
pub enum FromService {
    /// a machine's load (`ToService::Stats`): `machine` empty for the service's own, else as `MachineInfo::name`
    /// (v7)
    Stats {
        #[serde(default)]
        machine: String,
        stats: crate::sysmon::Stats,
    },
    /// `agents`: the agents this service runs, the first one the default (v5)
    Hello {
        version: u32,
        pid: u32,
        #[serde(default)]
        agents: Vec<AgentDef>,
        /// its machine's name (the host name, or `AGENT_CLIENT_NAME`) (v6)
        #[serde(default)]
        name: String,
        /// the machines it reaches (v6)
        #[serde(default)]
        machines: Vec<MachineInfo>,
    },
    /// the machines it reaches, whenever one of them changes (v6)
    Machines { list: Vec<MachineInfo> },
    /// every session the service holds, sent after Hello and whenever one changes
    Sessions { list: Vec<SessionInfo> },
    /// `at`: when the service logged it, in ms since the epoch
    /// (boxed: the other messages are small; on the wire it is the event itself)
    Event { sid: String, seq: u64, at: u64, ev: Box<Event> },
    /// the session this connection's `New` opened
    Opened { sid: String },
    /// the window's view of the session can't go on from where it asked (the log was folded past it): it
    /// drops the view and attaches again from 1 (v4, only to windows whose Hello says 4 or more)
    Reset { sid: String },
    /// the session's `Trace` events up to `upto` follow, as `Event` lines with their own seqs (already past for
    /// the window: they go to its traffic panel), then `TrafficEnd` (v4)
    Traffic { sid: String, upto: u64 },
    TrafficEnd { sid: String },
    /// what to list under the new-session field for `input` (`folders.rs`), and whether `input` names a folder
    /// there (v5)
    Folders {
        input: String,
        list: Vec<Suggestion>,
        #[serde(default)]
        dir: bool,
        #[serde(default)]
        machine: String,
    },
    /// `dir` listed on `machine`; None when it can't be (v6)
    Listing {
        #[serde(default)]
        machine: String,
        dir: String,
        folder: Option<crate::icons::Folder>,
    },
    Err { msg: String },
    /// `ToService::PastOf` answered, its `machine`, `id` and `agent` as asked: what the agent's `initialize`
    /// says it does with its kind's (`caps.list` false: it lists none), its sessions newest first, or why not
    /// (v8)
    PastOf {
        #[serde(default)]
        machine: String,
        #[serde(default)]
        id: String,
        #[serde(default)]
        agent: Vec<String>,
        #[serde(default)]
        caps: Caps,
        #[serde(default)]
        list: Vec<crate::acp::PastSession>,
        #[serde(default)]
        error: String,
    },
    /// `ToService::DeletePastOf` done, or why not (v8)
    DeletedOf {
        #[serde(default)]
        machine: String,
        #[serde(default)]
        id: String,
        #[serde(default)]
        agent: Vec<String>,
        session: String,
        #[serde(default)]
        error: String,
    },
}

/// Which agent it is, for its past sessions (HISTORY): its id (else its command) on its machine.
pub fn agent_key(machine: &str, id: &str, agent: &[String]) -> String {
    let agent = if id.is_empty() { agent.join(" ") } else { id.to_string() };
    if machine.is_empty() { agent } else { format!("{machine}/{agent}") }
}

/// One of the agents a service runs (`agents.rs`): from its `agents.toml`, else found on its PATH (v5).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub struct AgentDef {
    /// "hermes", "claude", "openclaw", or the toml's own
    pub id: String,
    /// "Hermes", "Claude Code"
    pub label: String,
    /// which driver runs it: "hermes", "claude", "openclaw", or empty (ACP alone)
    #[serde(default)]
    pub kind: String,
    /// as the service's machine runs it
    pub command: Vec<String>,
}

/// What a session's agent has besides prompts, so the window shows only what applies (v5).
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Caps {
    /// its model API calls are followed (Hermes's api-trace plugin): the API CALLS section
    #[serde(default)]
    pub api_trace: bool,
    /// settings on its machine the window can change (Hermes's automatic compaction): the compact menu
    #[serde(default)]
    pub settings: bool,
    /// it lists its past sessions (ACP `session/list`): HISTORY
    #[serde(default)]
    pub list: bool,
    /// it opens one again with its history (ACP `session/load`): HISTORY's rows, Continue
    #[serde(default)]
    pub load: bool,
    /// it deletes one of them for good: HISTORY's trash button
    #[serde(default)]
    pub delete: bool,
}

/// A machine a service reaches (`machines.rs`), and how its link is.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub struct MachineInfo {
    /// as this service calls it ("hp"): the `MACHINE` of its sessions' `MACHINE/sid`
    pub name: String,
    /// the prefix that reaches it (`ssh -T hp`)
    #[serde(default)]
    pub command: Vec<String>,
    #[serde(default)]
    pub state: Link,
    /// why it can't be reached, when it can't
    #[serde(default)]
    pub why: String,
    /// its service's own name and version, and its agents (its Hello)
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub agents: Vec<AgentDef>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Link {
    #[default]
    Connecting,
    Up,
    /// lost, or never made: tried again every 2 s
    Down,
}

/// A row under the new-session field.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct Suggestion {
    /// as shown and as put back into the field (`~/Projects/agent-client`)
    pub path: String,
    /// a recent session folder (a click starts there) rather than a completion from the disk (a click goes in)
    #[serde(default)]
    pub recent: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Status {
    #[default]
    Starting,
    Ready,
    Running,
    /// a permission request waits for an answer
    Waiting,
    Closed,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub struct SessionInfo {
    pub sid: String,
    pub agent: Vec<String>,
    pub cwd: String,
    /// ms since the epoch
    pub created: u64,
    /// the agent's name for the session (empty until it gives one)
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub status: Status,
    /// the agent's own name ("hermes-agent")
    #[serde(default)]
    pub name: String,
    /// the first prompt, for a session the agent hasn't named yet
    #[serde(default)]
    pub first_prompt: String,
    #[serde(default)]
    pub prompts: u32,
    /// the last event, ms since the epoch
    #[serde(default)]
    pub last: u64,
    /// why it closed, when it did
    #[serde(default)]
    pub closed: String,
    /// the agent's id of the session (ACP), once open (v3)
    #[serde(default)]
    pub acp: String,
    /// which of the service's agents runs it (`AgentDef::id`; empty: a command of the window's own) (v5)
    #[serde(default)]
    pub agent_id: String,
    /// that agent's name to show ("Claude Code") (v5)
    #[serde(default)]
    pub label: String,
    /// its driver (`AgentDef::kind`) (v5)
    #[serde(default)]
    pub kind: String,
    /// what it has; None from a service older than v5, which ran Hermes only (v5)
    #[serde(default)]
    pub caps: Option<Caps>,
    /// the machine it runs on, as the service calls it (`MachineInfo::name`); empty: the service's own (v6)
    #[serde(default)]
    pub machine: String,
}

impl SessionInfo {
    /// What it has: the service's word, else what an older service's sessions had (Hermes's).
    pub fn caps(&self) -> Caps {
        self.caps.unwrap_or(Caps { api_trace: true, settings: true, list: true, load: true, delete: false })
    }

    /// Its agent's name to show.
    pub fn label(&self) -> String {
        if !self.label.is_empty() {
            return self.label.clone();
        }
        if self.caps.is_none() { "Hermes".into() } else { "Agent".into() }
    }

    /// Which agent it is, for the agent's past sessions: its id (else its command) on its machine.
    pub fn agent_key(&self) -> String {
        agent_key(&self.machine, &self.agent_id, &self.agent)
    }
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}
