//! What the window and the agent service (`daemon.rs`) say to each other: one JSON object per line, over the
//! service's Unix socket, or over `ssh HOST agent-client attach` when the service runs on the agent's machine.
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

/// One more for each message added.
pub const VERSION: u32 = 4;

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
}

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(tag = "t")]
pub enum FromService {
    Hello { version: u32, pid: u32 },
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
    Err { msg: String },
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
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}
