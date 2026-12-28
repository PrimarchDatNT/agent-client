//! The agents a node runs, one driver per kind. Every agent speaks ACP over its stdio (`acp.rs`); a driver adds
//! what its kind has beyond ACP, and the rest of the app asks it rather than knowing the kind:
//!
//! | kind | driver | beyond ACP |
//! |---|---|---|
//! | Hermes | `hermes.rs` | its settings (`hermes config`), the model API trace (its api-trace plugin), deleting a past session |
//! | Claude Code | `claude.rs` | nothing: its ACP adapter lists, loads and deletes sessions itself |
//! | OpenClaw | `openclaw.rs` | deleting a past session (`openclaw sessions delete`) |
//! | any other ACP agent | — | what its `initialize` says |
//!
//! The agents a node offers (`list`): the ones found on its PATH (and in the folders a node started over ssh or
//! from the Dock may lack on it), then its `agents.toml` (`config_path`), whose entries replace a found one of
//! the same id or come after them:
//!
//! ```toml
//! [[agent]]
//! id = "hermes-work"                         # how a window names it
//! command = ["hermes", "-p", "work", "acp"]  # as this machine runs it; [] drops the agent of that id
//! label = "Hermes (work)"                    # optional: the kind's name
//! kind = "hermes"                            # optional: told from the command
//! ```

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use serde::Deserialize;

use crate::acp::PastSession;
use crate::proto::{AgentDef, Caps};

pub mod claude;
pub mod hermes;
pub mod openclaw;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Hermes,
    Claude,
    OpenClaw,
    /// an ACP agent with no driver
    Other,
}

impl Kind {
    pub const ALL: [Kind; 3] = [Kind::Hermes, Kind::Claude, Kind::OpenClaw];

    /// The kind of `AgentDef::kind`.
    pub fn of(name: &str) -> Kind {
        match name {
            "hermes" => Kind::Hermes,
            "claude" => Kind::Claude,
            "openclaw" => Kind::OpenClaw,
            _ => Kind::Other,
        }
    }

    /// As `AgentDef::kind` and `SessionInfo::kind` write it.
    pub fn name(self) -> &'static str {
        match self {
            Kind::Hermes => "hermes",
            Kind::Claude => "claude",
            Kind::OpenClaw => "openclaw",
            Kind::Other => "",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Kind::Hermes => "Hermes",
            Kind::Claude => "Claude Code",
            Kind::OpenClaw => "OpenClaw",
            Kind::Other => "Agent",
        }
    }

    /// Told from the command, past an ssh prefix and `env` settings: the program's name, and `acp` after it for
    /// the CLIs whose ACP side is a subcommand.
    pub fn detect(command: &[String]) -> Kind {
        let start = crate::api::ssh_prefix(command).map_or(0, |p| p.len());
        let words: Vec<&str> = command[start.min(command.len())..].iter().map(|w| w.rsplit('/').next().unwrap_or(w)).collect();
        let acp_after = |i: usize| words[i + 1..].contains(&"acp");
        for (i, w) in words.iter().enumerate() {
            match *w {
                hermes::ACP => return Kind::Hermes,
                hermes::CLI if acp_after(i) => return Kind::Hermes,
                claude::ACP | claude::OLD_ACP => return Kind::Claude,
                openclaw::CLI if acp_after(i) => return Kind::OpenClaw,
                _ => {}
            }
        }
        Kind::Other
    }

    /// What it has whatever its `initialize` says (merged with that when it comes: `with_acp`).
    pub fn caps(self) -> Caps {
        match self {
            Kind::Hermes => Caps { api_trace: true, settings: true, list: true, load: true, delete: true },
            Kind::OpenClaw => Caps { delete: true, ..Caps::default() },
            Kind::Claude | Kind::Other => Caps::default(),
        }
    }

    /// The command this machine runs it with, when its program is found.
    fn found(self, dirs: &[PathBuf]) -> Option<Vec<String>> {
        let (program, args): (&str, &[&str]) = match self {
            Kind::Hermes => (hermes::ACP, &[]),
            Kind::Claude => (claude::ACP, &[]),
            Kind::OpenClaw => (openclaw::CLI, &["acp"]),
            Kind::Other => return None,
        };
        let path = dirs.iter().map(|d| d.join(program)).find(|p| p.is_file())?;
        Some(std::iter::once(path.display().to_string()).chain(args.iter().map(|a| a.to_string())).collect())
    }
}

impl Kind {
    /// What runs beside a session of this kind while it is open (Hermes: its API trace followed, when
    /// `api_trace`), stopped when dropped.
    pub fn beside(self, agent: &[String], session: &str, api_trace: bool, events: async_channel::Sender<crate::acp::Event>) -> Beside {
        Beside(match self {
            Kind::Hermes if api_trace => hermes::follow(agent, session, events),
            _ => None,
        })
    }
}

impl Kind {
    /// Deletes one of its past sessions for good through its own CLI, where the agent runs (Hermes, OpenClaw);
    /// None for a kind that does it over ACP (`session/delete`) if at all.
    pub fn delete(self, agent: &[String], id: &str) -> Option<Result<(), String>> {
        match self {
            Kind::Hermes => Some(hermes::delete(agent, id)),
            Kind::OpenClaw => Some(openclaw::delete(agent, id)),
            Kind::Claude | Kind::Other => None,
        }
    }

    /// Whether a session the agent lists (`session/list`) is the one it opened as `acp`: the same id, except
    /// that OpenClaw lists a bridge session by its gateway key (`openclaw::same_session`).
    pub fn same_session(self, listed: &str, acp: &str) -> bool {
        match self {
            Kind::OpenClaw => openclaw::same_session(listed, acp),
            _ => listed == acp,
        }
    }

    /// Whether HISTORY lists its sessions with none of them open, started for that alone: Hermes and Claude Code
    /// read their store. Not OpenClaw, whose bridge needs its gateway (one that isn't up may be started by it),
    /// nor an agent with no driver, which may do anything when started.
    pub fn lists_unopened(self) -> bool {
        matches!(self, Kind::Hermes | Kind::Claude)
    }

    /// The sessions of `list` (as the agent run by `command` listed them) that are its own and not open
    /// elsewhere. Claude Code lists the sessions a claude runs now too (in a terminal, in claude-sessions): they
    /// are left out (`claude::live_sessions`), as opening one here too would have two processes write it (and
    /// their updates kept moving them up HISTORY); the ones open in this service (`open`: their ACP ids) stay, as
    /// the window hides them while they are open and shows them once closed, with no new list. Every Claude agent of a machine lists the same store
    /// (`~/.claude/projects`): where `agents` has more than one, one run through a program before the adapter
    /// (claude-local) keeps those sent to a custom endpoint, the adapter run as it is the others
    /// (`claude::custom_endpoint`), so that each shows once and opens on the model it ran on.
    pub fn own_past(self, agents: &[AgentDef], command: &[String], list: Vec<PastSession>, open: &HashSet<String>) -> Vec<PastSession> {
        let list = if self == Kind::Claude && crate::api::ssh_prefix(command).is_none() {
            not_elsewhere(list, &claude::live_sessions(), open)
        } else {
            list
        };
        self.own_past_by(agents, command, list, |s| claude::custom_endpoint(&s.cwd, &s.id))
    }

    fn own_past_by(self, agents: &[AgentDef], command: &[String], list: Vec<PastSession>, custom: impl Fn(&PastSession) -> bool) -> Vec<PastSession> {
        // another machine's store (`ssh HOST …`) is read there
        let here = |c: &[String]| crate::api::ssh_prefix(c).is_none();
        let shared = agents.iter().filter(|d| Kind::of(&d.kind) == Kind::Claude && here(&d.command)).count() > 1;
        if self != Kind::Claude || !here(command) || !shared {
            return list;
        }
        let proxied = !claude::is_adapter(command);
        list.into_iter().filter(|s| custom(s) == proxied).collect()
    }
}

/// `list` without the sessions that run now (`live`) but not in this service (`open`).
fn not_elsewhere(mut list: Vec<PastSession>, live: &HashSet<String>, open: &HashSet<String>) -> Vec<PastSession> {
    list.retain(|s| !live.contains(&s.id) || open.contains(&s.id));
    list
}

/// The agents HISTORY asks for their sessions while none is open (`Kind::lists_unopened`), on each machine
/// (`""`: the service's own), as listing ones: their `initialize` says whether they do.
pub fn unopened_listers(machines: &[(String, Vec<AgentDef>)]) -> Vec<(String, AgentDef, Caps)> {
    let mut out = vec![];
    for (machine, agents) in machines {
        for d in agents {
            let kind = Kind::of(&d.kind);
            if kind.lists_unopened() {
                out.push((machine.clone(), d.clone(), Caps { list: true, ..kind.caps() }));
            }
        }
    }
    out
}

/// See `Kind::beside`.
pub struct Beside(#[allow(dead_code)] Option<hermes::Follower>);

/// `caps` with what the agent's `initialize` said it does (`acp::Event::Ready`).
pub fn with_acp(mut caps: Caps, list: bool, load: bool, delete: bool) -> Caps {
    caps.list |= list;
    caps.load |= load;
    caps.delete |= delete;
    caps
}

/// Where a node looks for programs: its PATH, then the folders a node started over ssh or from the Dock may
/// lack on it.
fn search_dirs() -> Vec<PathBuf> {
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
    let mut dirs: Vec<PathBuf> = std::env::var("PATH").unwrap_or_default().split(':').filter(|d| !d.is_empty()).map(PathBuf::from).collect();
    for d in [home.join(".local/bin"), home.join(".npm-global/bin"), PathBuf::from("/opt/homebrew/bin"), PathBuf::from("/usr/local/bin")] {
        if !dirs.contains(&d) {
            dirs.push(d);
        }
    }
    dirs
}

/// A bare command name looked up where `search_dirs` look (a node started over ssh or from the Dock may have
/// neither ~/.local/bin nor the npm folders on its PATH).
pub fn resolve(mut agent: Vec<String>) -> Vec<String> {
    if agent.is_empty() || agent[0].contains('/') {
        return agent;
    }
    if let Some(p) = search_dirs().into_iter().map(|d| d.join(&agent[0])).find(|p| p.is_file()) {
        agent[0] = p.display().to_string();
    }
    agent
}

/// The folder of `agents.toml`: `AGENT_CLIENT_DIR` (tests), else `$XDG_CONFIG_HOME/agent-client`, else
/// `~/.config/agent-client` (on the Mac too, as claude-sessions keeps its own).
pub fn config_path() -> PathBuf {
    if let Some(d) = std::env::var_os("AGENT_CLIENT_DIR") {
        return PathBuf::from(d).join("agents.toml");
    }
    let base = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| {
        PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".config")
    });
    base.join("agent-client").join("agents.toml")
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    agent: Vec<Entry>,
    /// the turn guard's limits: `guard.rs` reads them, here they are only allowed
    #[serde(default)]
    #[allow(dead_code)]
    guard: Option<toml::Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    id: String,
    command: Vec<String>,
    #[serde(default)]
    label: String,
    #[serde(default)]
    kind: String,
}

/// The agents this node offers, and what is wrong with its `agents.toml` (empty when nothing is).
pub fn list() -> (Vec<AgentDef>, String) {
    let dirs = search_dirs();
    let mut out: Vec<AgentDef> = Kind::ALL
        .iter()
        .filter_map(|k| k.found(&dirs).map(|command| AgentDef { id: k.name().into(), label: k.label().into(), kind: k.name().into(), command }))
        .collect();
    let path = config_path();
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (out, String::new()),
        Err(e) => return (out, format!("{}: {e}", path.display())),
    };
    let error = match merge(&mut out, &text) {
        Ok(()) => String::new(),
        Err(e) => format!("{}: {e}", path.display()),
    };
    (out, error)
}

/// `agents.toml`'s entries over the agents found.
fn merge(out: &mut Vec<AgentDef>, text: &str) -> Result<(), String> {
    let file: File = toml::from_str(text).map_err(|e| e.message().to_string())?;
    for e in file.agent {
        if e.id.trim().is_empty() {
            return Err("an agent without an id".into());
        }
        if e.command.is_empty() {
            out.retain(|d| d.id != e.id);
            continue;
        }
        let command = resolve(e.command);
        let kind = if e.kind.is_empty() { Kind::detect(&command) } else { Kind::of(&e.kind) };
        let label = if e.label.is_empty() { kind.label().to_string() } else { e.label };
        let def = AgentDef { id: e.id, label, kind: kind.name().into(), command };
        match out.iter_mut().find(|d| d.id == def.id) {
            Some(d) => *d = def,
            None => out.push(def),
        }
    }
    Ok(())
}

/// Runs `cli args` to the end (30 s at most): its output, or its last line of errors (of its output when it
/// wrote none there: `hermes sessions delete` says "No session …" on stdout).
pub fn run_cli(cli: &[String], args: &[&str]) -> Result<String, String> {
    let child = Command::new(&cli[0])
        .args(&cli[1..])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{}: {e}", cli[0]))?;
    let pid = child.id();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || tx.send(child.wait_with_output()));
    let what = format!("`{} {}`", cli.join(" "), args.join(" "));
    match rx.recv_timeout(Duration::from_secs(30)) {
        Ok(Ok(out)) if out.status.success() => Ok(String::from_utf8_lossy(&out.stdout).into_owned()),
        Ok(Ok(out)) => {
            let last_line = |b: &[u8]| String::from_utf8_lossy(b).lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_string();
            let last = Some(last_line(&out.stderr)).filter(|l| !l.is_empty()).unwrap_or_else(|| last_line(&out.stdout));
            Err(format!("{what}: {}", if last.is_empty() { out.status.to_string() } else { last }))
        }
        Ok(Err(e)) => Err(format!("{what}: {e}")),
        Err(_) => {
            unsafe { libc::kill(pid as i32, libc::SIGKILL) };
            Err(format!("{what} took over 30 s"))
        }
    }
}

/// An agent's session id that passes through a remote shell as it is, and isn't read as an option: letters,
/// digits and `._-:` ("local-3bc9…", "20261210_101500_ab12", "agent:main:x").
pub fn plain_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 200 && !id.starts_with('-') && id.chars().all(|c| c.is_ascii_alphanumeric() || "._-:".contains(c))
}

/// `~` and `~/…` under `home`.
pub fn expand(path: &str, home: &Path) -> String {
    let h = home.to_string_lossy();
    match path.strip_prefix('~') {
        Some("") => h.into_owned(),
        Some(rest) if rest.starts_with('/') => format!("{h}{rest}"),
        _ => path.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    fn def(id: &str, kind: &str, command: &str) -> AgentDef {
        AgentDef { id: id.into(), label: id.into(), kind: kind.into(), command: words(command) }
    }

    fn past(id: &str) -> PastSession {
        PastSession { id: id.into(), cwd: "/Users/me".into(), ..Default::default() }
    }

    /// Claude Code and Claude Code · Qwen4 list the same store: each keeps its own, by where the session went.
    #[test]
    fn claude_agents_sharing_a_store_list_each_their_own() {
        let claude = def("claude", "claude", "/opt/homebrew/bin/claude-agent-acp");
        let qwen = def("claude-qwen4", "claude", "/Users/me/.local/bin/claude-local -- /opt/homebrew/bin/claude-agent-acp");
        let hermes = def("hermes", "hermes", "/Users/me/.local/bin/hermes-acp");
        let list = || vec![past("on-claude"), past("on-qwen"), past("new")];
        let custom = |s: &PastSession| s.id == "on-qwen";
        let ids = |l: Vec<PastSession>| l.into_iter().map(|s| s.id).collect::<Vec<_>>();
        let both = [hermes.clone(), claude.clone(), qwen.clone()];
        assert_eq!(ids(Kind::Claude.own_past_by(&both, &claude.command, list(), custom)), ["on-claude", "new"]);
        assert_eq!(ids(Kind::Claude.own_past_by(&both, &qwen.command, list(), custom)), ["on-qwen"]);
        // alone, an agent lists them all: none would show otherwise
        assert_eq!(ids(Kind::Claude.own_past_by(&[hermes.clone(), claude.clone()], &claude.command, list(), custom)).len(), 3);
        assert_eq!(ids(Kind::Claude.own_past_by(std::slice::from_ref(&qwen), &qwen.command, list(), custom)).len(), 3);
        // another machine's Claude has its own store; Hermes has one of its own
        let far = def("claude-hp", "claude", "ssh -T hp claude-agent-acp");
        assert_eq!(ids(Kind::Claude.own_past_by(&[claude.clone(), far.clone()], &far.command, list(), custom)).len(), 3);
        assert_eq!(ids(Kind::Claude.own_past_by(&[claude, far], &words("/opt/homebrew/bin/claude-agent-acp"), list(), custom)).len(), 3);
        assert_eq!(ids(Kind::Hermes.own_past_by(&both, &hermes.command, list(), custom)).len(), 3);
    }

    /// A session open here stays listed though its claude runs: closing it must not lose it from HISTORY.
    #[test]
    fn only_sessions_running_elsewhere_are_left_out() {
        let set = |ids: &[&str]| ids.iter().map(|s| s.to_string()).collect::<HashSet<_>>();
        let left = not_elsewhere(vec![past("terminal"), past("here"), past("old")], &set(&["terminal", "here"]), &set(&["here"]));
        assert_eq!(left.into_iter().map(|s| s.id).collect::<Vec<_>>(), ["here", "old"]);
    }

    /// HISTORY asks Hermes and Claude Code on every machine, never OpenClaw (its gateway) nor an unknown agent.
    #[test]
    fn history_asks_the_agents_that_list_from_their_store() {
        let machines = vec![
            (String::new(), vec![def("hermes", "hermes", "hermes-acp"), def("claude", "claude", "claude-agent-acp"), def("claude-qwen4", "claude", "claude-local -- claude-agent-acp")]),
            ("hp".to_string(), vec![def("hermes", "hermes", "hermes-acp"), def("openclaw", "openclaw", "openclaw acp"), def("mine", "", "my-agent")]),
        ];
        let asked: Vec<(String, String, bool)> = unopened_listers(&machines).into_iter().map(|(m, d, caps)| (m, d.id, caps.list)).collect();
        let want = [("", "hermes"), ("", "claude"), ("", "claude-qwen4"), ("hp", "hermes")].map(|(m, id)| (m.to_string(), id.to_string(), true));
        assert_eq!(asked, want);
    }

    #[test]
    fn the_kind_is_told_from_the_command() {
        assert_eq!(Kind::detect(&words("hermes-acp")), Kind::Hermes);
        assert_eq!(Kind::detect(&words("/home/u/.local/bin/hermes-acp --cwd x")), Kind::Hermes);
        assert_eq!(Kind::detect(&words("ssh -T hp /home/u/.local/bin/hermes-acp")), Kind::Hermes);
        assert_eq!(Kind::detect(&words("hermes -p work acp")), Kind::Hermes);
        assert_eq!(Kind::detect(&words("hermes chat")), Kind::Other);
        assert_eq!(Kind::detect(&words("env ANTHROPIC_MODEL=haiku claude-agent-acp")), Kind::Claude);
        assert_eq!(Kind::detect(&words("/opt/homebrew/bin/claude-code-acp")), Kind::Claude);
        assert_eq!(Kind::detect(&words("openclaw acp --session agent:main:main")), Kind::OpenClaw);
        assert_eq!(Kind::detect(&words("openclaw gateway")), Kind::Other);
        assert_eq!(Kind::detect(&words("python3 scripts/fake-agent.py")), Kind::Other);
        // an ssh host named like an agent is not one
        assert_eq!(Kind::detect(&words("ssh hermes-acp other")), Kind::Other);
    }

    #[test]
    fn the_toml_replaces_adds_and_drops_agents() {
        let found = |id: &str| AgentDef { id: id.into(), label: Kind::of(id).label().into(), kind: id.into(), command: vec![format!("/bin/{id}")] };
        let mut out = vec![found("hermes"), found("claude")];
        let text = r#"
            [[agent]]
            id = "claude"
            command = []

            [[agent]]
            id = "hermes"
            command = ["/opt/h/hermes", "-p", "work", "acp"]

            [[agent]]
            id = "fake"
            label = "Fake"
            command = ["/usr/bin/python3", "fake-agent.py"]
        "#;
        merge(&mut out, text).unwrap();
        let ids: Vec<&str> = out.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(ids, ["hermes", "fake"]);
        assert_eq!(out[0].kind, "hermes");
        assert_eq!(out[0].label, "Hermes");
        assert_eq!(out[0].command, ["/opt/h/hermes", "-p", "work", "acp"]);
        assert_eq!((out[1].kind.as_str(), out[1].label.as_str()), ("", "Fake"));
        // a mistake keeps what was found and says where
        let mut keep = vec![found("hermes")];
        assert!(merge(&mut keep, "[[agent]]\nid = \"x\"\ncomand = [\"y\"]\n").is_err());
        assert_eq!(keep.len(), 1);
    }

    #[test]
    fn caps_merge_what_initialize_says() {
        let c = with_acp(Kind::Claude.caps(), true, true, true);
        assert!(c.list && c.load && c.delete && !c.api_trace && !c.settings);
        // Hermes deletes through its CLI whatever ACP says
        assert!(with_acp(Kind::Hermes.caps(), true, true, false).delete);
    }

    #[test]
    fn an_openclaw_bridge_session_is_listed_by_its_gateway_key() {
        let id = "fed37339-839d-4ec7-a2b2-3f9cfa5b76ca";
        assert!(Kind::OpenClaw.same_session(&format!("agent:main:acp-bridge:{id}"), id));
        assert!(Kind::OpenClaw.same_session(id, id));
        assert!(!Kind::OpenClaw.same_session("agent:main:main", id));
        assert!(!Kind::Hermes.same_session(&format!("agent:main:acp-bridge:{id}"), id));
    }

    #[test]
    fn only_plain_ids_go_to_the_shell() {
        assert!(plain_id("local-3bc9121d4977f10e61af5ff6e292eef83090f6fdf3287a0a65be15078465601a"));
        assert!(plain_id("20261210_101500_ab12"));
        for bad in ["", "-rf", "a b", "a;rm -rf ~", "$(id)", "x'y"] {
            assert!(!plain_id(bad), "{bad}");
        }
    }

    #[test]
    fn a_tilde_is_the_home() {
        let h = Path::new("/home/u");
        assert_eq!(expand("~", h), "/home/u");
        assert_eq!(expand("~/x", h), "/home/u/x");
        assert_eq!(expand("~x", h), "~x");
        assert_eq!(expand("/abs", h), "/abs");
    }
}
