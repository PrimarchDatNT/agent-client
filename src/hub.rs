//! The window's side of the agent service (`daemon.rs`): one connection to it, kept up (made again 2 s after it
//! drops, then every attached session catches up from the last event it has), the service's session list, and
//! a chat view per session opened in this window. The hub is the window's root view: it shows the selected
//! session's view, whose tree lists the others.
//!
//! The service is this machine's. The sessions of other machines come through it (`machines.rs`): the window
//! names a machine (`--host hp`) and the service reaches it, so a session on the HP goes on while the Mac sleeps
//! or the network drops, and the window holds no ssh.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use gpui::prelude::*;
use gpui::{Context, Entity, FontWeight, SharedString, Window, div, px};

use crate::acp::PastSession;
use crate::icons::Folder;
use crate::proto::{AgentDef, Caps, FromService, Link, MachineInfo, SessionInfo, Status, Suggestion, ToService, VERSION};
use crate::style::*;
use crate::ui::ChatView;

#[derive(Clone, Debug, PartialEq)]
pub enum Conn {
    Connecting,
    Up,
    /// lost (or never made): why; tried again shortly
    Down(String),
}

enum Incoming {
    Up(mpsc::Sender<String>),
    Msg(FromService),
    Down(String),
}

/// The most messages from the service applied in one update.
const BATCH: usize = 512;
/// The sessions whose views the window keeps (the one shown and those shown before it, `Hub::keep_views`).
const VIEWS_KEPT: usize = 4;

/// Lets the UI thread do its other work (draw a frame) before this task goes on.
async fn yield_now() {
    let mut once = false;
    futures::future::poll_fn(|c| {
        if std::mem::replace(&mut once, true) {
            std::task::Poll::Ready(())
        } else {
            c.waker().wake_by_ref();
            std::task::Poll::Pending
        }
    })
    .await
}

pub struct Hub {
    /// the agent command of new sessions, as their machine runs it (empty: the service's choice)
    agent: Vec<String>,
    /// one of the agents of that machine (`AgentDef::id`) for new sessions, in place of `agent` (`--agent`)
    pub agent_id: String,
    /// the machine of new sessions (`--host`; empty: the service's own), and the prefix that reaches it when the
    /// window gave one (`-- ssh -T hp CMD`)
    pub machine: String,
    machine_command: Vec<String>,
    /// the folder of a new session when none is selected
    cwd: String,
    /// this machine's name, as its service says it
    pub host: String,
    /// the machines the service reaches (its Hello, then `Machines`)
    pub machines: Vec<MachineInfo>,
    /// the machines' load for the MACHINE section, by machine (empty: the service's own), as last sampled
    pub stats: std::collections::BTreeMap<String, crate::sysmon::Stats>,
    /// the MACHINE section folded to a line a machine
    pub machine_folded: bool,
    /// a session list came while the window's machine was reached: its sessions are in it
    out: Option<mpsc::Sender<String>>,
    pub conn: Conn,
    pub sessions: Vec<SessionInfo>,
    /// their statuses, for the notifications
    heard: crate::notify::Heard,
    pub selected: Option<String>,
    views: HashMap<String, Entity<ChatView>>,
    /// the text being typed in a view the service reset (`FromService::Reset`), for the view made again
    drafts: HashMap<String, String>,
    machine_listed: bool,
    /// each session folder's listing, for its icon (None while it is listed), by `folder_key`
    folders: HashMap<String, Option<Arc<Folder>>>,
    /// a New sent from here: its Opened selects the session
    asked_new: bool,
    /// A closed session continued as a new one (`continue_session`): the old one is closed once the new one is
    /// up, so its history stays if the agent can't load it
    continuing: Option<Continuing>,
    /// The past session whose New is on its way (`open_past`), and the sessions past ones were opened as: a
    /// second click while it loads (seconds, on another machine) selects it instead of opening it again.
    past_pending: Option<String>,
    past_sids: HashMap<String, String>,
    /// the session the window showed last: another one shown gets the keys (its composer focused)
    shown: Option<String>,
    /// the sessions shown, the latest last: past `VIEWS_KEPT`, the oldest's view goes (`keep_views`)
    shown_order: Vec<String>,
    /// the app's icon was given its count of waiting sessions once (`notify::set_badge`)
    badged: bool,
    /// the first list came: a service with no session got one then
    listed: bool,
    /// this window's binary, as started: a new build put there offers a restart
    exe: Option<std::path::PathBuf>,
    pub new_build: bool,
    /// the service's protocol version, from its Hello (0 until then)
    pub service_version: u32,
    /// the tree's SESSIONS section folded, the same in every session's view
    pub sessions_folded: bool,
    /// the tree hidden (Ctrl+Shift+B), the main pane across the window
    pub tree_hidden: bool,
    /// each agent's past sessions, by `SessionInfo::agent_key`
    pub past: std::collections::BTreeMap<String, Past>,
    /// HISTORY sessions being deleted (their ids), their agent still at it
    pub deleting: std::collections::HashSet<String>,
    /// the agents the service runs (its Hello), the first one its default; none from a service before v5
    pub agents: Vec<AgentDef>,
    /// the new-session dialog's rows: the machine and input they are for, the rows, whether the input names a
    /// folder there
    pub folder_rows: Option<(String, String, Vec<Suggestion>, bool)>,
    /// the machine and input the last rows were asked for
    folders_asked: (String, String),
    /// The new-session dialog's Start pressed before the service said whether its folder is one (an input method
    /// still composing sends no change, or the answer is on its way): machine, folder, agent, the view whose
    /// dialog it is; started when the answer says it is a folder.
    pub start_when: Option<(String, String, String, gpui::WeakEntity<ChatView>)>,
    /// the tree's HISTORY section folded, and showing all its rows rather than the latest few
    pub history_folded: bool,
    pub history_all: bool,
    /// the window's view while no session is shown (`ChatView::home`): the tree, HISTORY, `+`
    home: Option<Entity<ChatView>>,
}

/// One agent's past sessions as it last listed them (ACP `session/list`, logged in one of its sessions as
/// `Event::Past`), and how to open or delete one.
pub struct Past {
    pub label: String,
    /// the machine its agent runs on (`SessionInfo::machine`)
    pub machine: String,
    /// its driver (`AgentDef::kind`)
    pub kind: String,
    /// its `AgentDef::id` and command, for a `New` that opens one of them again
    pub agent_id: String,
    pub command: Vec<String>,
    pub caps: Caps,
    /// None until listed
    pub list: Option<Vec<PastSession>>,
    pub error: String,
    /// asked and not come yet
    pub pending: bool,
    asked: Option<std::time::Instant>,
}

impl Past {
    /// Whether its list has the session open as `acp`.
    fn has(&self, acp: &str) -> bool {
        let kind = crate::agents::Kind::of(&self.kind);
        self.list.iter().flatten().any(|s| kind.same_session(&s.id, acp))
    }
}

#[cfg(feature = "shot")]
impl Past {
    /// For screenshots: an agent's list, as if it had come.
    pub fn listed(label: &str, agent_id: &str, caps: Caps, list: Vec<PastSession>) -> Past {
        Past { label: label.into(), machine: String::new(), kind: agent_id.into(), agent_id: agent_id.into(), command: vec![], caps, list: Some(list), error: String::new(), pending: false, asked: None }
    }
}

/// What tells builds apart: the file's inode and mtime (an install replaces the file).
fn build_stamp(exe: &std::path::Path) -> Option<(u64, std::time::SystemTime)> {
    use std::os::unix::fs::MetadataExt as _;
    let m = std::fs::metadata(exe).ok()?;
    Some((m.ino(), m.modified().ok()?))
}

impl Hub {
    pub fn new(agent: Vec<String>, machine: String, machine_command: Vec<String>, cwd: String, cx: &mut Context<Self>) -> Self {
        cx.spawn(async move |this, cx| {
            loop {
                if this.read_with(cx, |_, _| ()).is_err() {
                    return;
                }
                let (tx, rx) = async_channel::unbounded();
                std::thread::Builder::new().name("service".into()).spawn(move || connection(tx)).expect("service thread");
                while let Ok(m) = rx.recv().await {
                    // what has come already goes in one update (a session's history is thousands of lines), and
                    // the window draws between batches
                    let mut batch = vec![m];
                    while batch.len() < BATCH
                        && let Ok(m) = rx.try_recv()
                    {
                        batch.push(m);
                    }
                    let more = !rx.is_empty();
                    let applied = this.update(cx, |h, cx| {
                        for m in batch {
                            h.on_incoming(m, cx);
                        }
                    });
                    if applied.is_err() {
                        return;
                    }
                    if more {
                        yield_now().await;
                    }
                }
                cx.background_executor().timer(Duration::from_secs(2)).await;
            }
        })
        .detach();
        // the chat's look follows claude-sessions' terminal.toml when it is saved, the session icons its icons.toml
        // and pins
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                let hub_gone = this
                    .update(cx, |_, cx| {
                        let look = reload_terminal(cx);
                        if crate::icons::reload(cx) | look {
                            cx.refresh_windows();
                        }
                    })
                    .is_err();
                if hub_gone {
                    return;
                }
            }
        })
        .detach();
        // the path as started: on Linux current_exe() later names the replaced file "(deleted)"
        let exe = std::env::current_exe().ok();
        if let Some(path) = exe.clone() {
            let first = build_stamp(&path);
            cx.spawn(async move |this, cx| {
                let mut seen = first;
                loop {
                    cx.background_executor().timer(Duration::from_secs(3)).await;
                    let now = build_stamp(&path);
                    // a new file that stayed the same for one check (the copy is finished)
                    if now.is_some() && now != first && now == seen {
                        let _ = this.update(cx, |h, cx| {
                            h.new_build = true;
                            cx.notify();
                        });
                        return;
                    }
                    seen = now;
                }
            })
            .detach();
        }
        Self {
            agent,
            agent_id: String::new(),
            machine,
            machine_command,
            cwd,
            host: crate::machines::own_name(),
            machines: vec![],
            stats: Default::default(),
            machine_folded: false,
            machine_listed: false,
            out: None,
            conn: Conn::Connecting,
            sessions: vec![],
            heard: Default::default(),
            selected: None,
            views: HashMap::new(),
            drafts: HashMap::new(),
            folders: HashMap::new(),
            asked_new: false,
            continuing: None,
            past_pending: None,
            past_sids: HashMap::new(),
            shown: None,
            shown_order: vec![],
            badged: false,
            listed: false,
            exe,
            new_build: false,
            service_version: 0,
            sessions_folded: false,
            tree_hidden: false,
            past: Default::default(),
            deleting: Default::default(),
            agents: vec![],
            folder_rows: None,
            folders_asked: Default::default(),
            start_when: None,
            history_folded: false,
            history_all: false,
            home: None,
        }
    }

    /// The new build in place of this window: the sessions stay in the service, so nothing is lost.
    pub fn restart(&self, cx: &mut gpui::App) {
        let Some(exe) = &self.exe else { return };
        // the D-Bus name goes first: a new build that finds the name still held would ask to show and
        // leave, and this one is about to quit — the app would be gone
        let name = crate::tray::release_name();
        let started = Command::new(exe).args(std::env::args().skip(1)).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
        match started {
            Ok(_) => cx.quit(),
            Err(e) => {
                eprintln!("agent-client: restart: {e}");
                // the start failed: the name comes back, a later start must still find this app
                if let Some(name) = name {
                    crate::tray::retake_name(&name);
                }
            }
        }
    }

    /// For screenshots: the view shown.
    #[cfg(feature = "shot")]
    pub fn selected_view(&self) -> Option<Entity<ChatView>> {
        self.selected.as_ref().and_then(|s| self.views.get(s).cloned())
    }

    /// For screenshots: a hub with these sessions and folders, connected to nothing, showing `view` as `selected`.
    #[cfg(feature = "shot")]
    pub fn offline(host: &str, sessions: Vec<SessionInfo>, folders: Vec<(String, String, Folder)>, selected: &str, view: Entity<ChatView>) -> Self {
        Self {
            agent: vec![],
            agent_id: String::new(),
            machine: String::new(),
            machine_command: vec![],
            cwd: String::new(),
            host: host.to_string(),
            machines: vec![],
            stats: Default::default(),
            machine_folded: false,
            machine_listed: true,
            out: None,
            conn: Conn::Up,
            sessions,
            selected: Some(selected.to_string()),
            views: HashMap::from([(selected.to_string(), view)]),
            drafts: HashMap::new(),
            folders: folders.into_iter().map(|(machine, cwd, f)| (folder_key(&machine, &cwd), Some(Arc::new(f)))).collect(),
            asked_new: false,
            continuing: None,
            past_pending: None,
            past_sids: HashMap::new(),
            shown: None,
            shown_order: vec![],
            badged: false,
            listed: true,
            exe: None,
            new_build: std::env::var_os("SHOT_NEW_BUILD").is_some(),
            service_version: crate::proto::VERSION,
            sessions_folded: false,
            tree_hidden: false,
            past: Default::default(),
            agents: vec![],
            folder_rows: None,
            folders_asked: Default::default(),
            start_when: None,
            deleting: Default::default(),
            history_folded: false,
            history_all: false,
            home: None,
        }
    }

    pub fn send(&self, msg: ToService) {
        if let Some(out) = &self.out {
            let _ = out.send(serde_json::to_string(&msg).unwrap_or_default());
        }
    }

    /// `sid` shown now: the views of the `VIEWS_KEPT` sessions shown last stay; an older one is detached
    /// from its session and dropped (what was typed in it kept), as a view keeps every event of its session
    /// and was sent each new one for the window's life. Shown again, it is made anew from the session's log
    /// (folded at each turn's end), as after a `Reset`.
    fn keep_views(&mut self, sid: &str, cx: &mut Context<Self>) {
        let views = &self.views;
        for old in shown_now(&mut self.shown_order, sid, |s| views.contains_key(s), VIEWS_KEPT) {
            if let Some(v) = self.views.remove(&old) {
                let draft = v.read(cx).draft(cx);
                if !draft.is_empty() {
                    self.drafts.insert(old.clone(), draft);
                }
                self.send(ToService::Detach { sid: old });
            }
        }
    }

    /// The session `sid` shown, when the list has it: a notification of one closed since (or continued in a new
    /// one) left the window on "Opening a session…" until the list next changed.
    pub fn select(&mut self, sid: &str, cx: &mut Context<Self>) {
        if !self.sessions.iter().any(|s| s.sid == sid) {
            return;
        }
        self.selected = Some(sid.to_string());
        cx.notify();
    }

    /// Why `machine` can't be reached now (a session's `MACHINE`, `hp/desk` through hp: its first part), when
    /// it can't; None for the service's own machine.
    pub fn unreachable(&self, machine: &str) -> Option<String> {
        let first = machine.split('/').next().unwrap_or_default();
        if first.is_empty() {
            return None;
        }
        match self.machine_info(first) {
            Some(m) if m.state == Link::Up => None,
            Some(m) if m.why.is_empty() => Some("connecting".into()),
            Some(m) => Some(m.why.clone()),
            None => Some("not reached by this service".into()),
        }
    }

    /// The command of the window's agent: its own (`-- AGENT COMMAND`), else none for the service to choose
    /// (`--agent`, else its first agent); a service before v5 lists no agents and runs Hermes.
    fn own_agent(&self) -> Vec<String> {
        if self.agent.is_empty() && self.service_version < 5 { vec!["hermes-acp".into()] } else { self.agent.clone() }
    }

    /// The window's agent as its machine lists it: `--agent ID`, else the one run by the window's command (by
    /// its program's name when the command is a bare one), else that machine's first.
    fn own_def(&self) -> Option<AgentDef> {
        let agents = self.agents_of(&self.machine);
        let program = |c: &[String]| c.first().and_then(|p| std::path::Path::new(p).file_name().map(|f| f.to_os_string()));
        agents
            .iter()
            .find(|d| !self.agent_id.is_empty() && d.id == self.agent_id)
            .or_else(|| agents.iter().find(|d| !self.agent.is_empty() && d.command == self.agent))
            .or_else(|| agents.iter().find(|d| !self.agent.is_empty() && program(&d.command) == program(&self.agent) && d.command.get(1..) == self.agent.get(1..)))
            .or_else(|| agents.first())
            .cloned()
    }

    /// The agent the home view's `+` dialog picks first: the window's own.
    pub fn home_agent(&self) -> String {
        self.own_def().map(|d| d.id).unwrap_or_default()
    }

    /// A New sent from here hasn't been answered yet.
    pub fn opening(&self) -> bool {
        self.asked_new
    }

    /// The service of `machine` answers `PastOf` and `DeletePastOf` (v8), through this one.
    fn asks_of(&self, machine: &str) -> bool {
        let first = machine.split('/').next().unwrap_or_default();
        self.service_version >= 8 && (first.is_empty() || self.machine_info(first).is_some_and(|m| m.state == Link::Up && m.version >= 8))
    }

    /// The past sessions of every agent HISTORY shows that has no session open to list them through: the
    /// window's own, every machine's that list from their store (`agents::unopened_listers`: Hermes, Claude
    /// Code), and those of the closed sessions. Each is asked of its machine's service, which runs the agent for
    /// that alone (`ToService::PastOf`): once, unless `force`d (HISTORY's Refresh).
    pub fn want_history(&mut self, force: bool) {
        const EVERY: Duration = Duration::from_secs(30);
        let mut want: Vec<(String, AgentDef, Caps)> = vec![];
        // the window's own agent is asked even when its kind isn't known to list: its `initialize` tells (the
        // answer keeps an empty list for one that doesn't, not asked again but by Refresh)
        if self.machine_listed
            && let Some(d) = self.own_def()
        {
            let caps = Caps { list: true, ..crate::agents::Kind::of(&d.kind).caps() };
            want.push((self.machine.clone(), d, caps));
        }
        // the service's own machine and every one it reaches (`asks_of` skips one that is down), once its
        // service keeps each Claude agent's own sessions (v9): an older one lists them all under every one
        let own = (self.service_version >= 9).then(|| (String::new(), self.agents.clone()));
        let others = self.machines.iter().filter(|m| m.version >= 9).map(|m| (m.name.clone(), m.agents.clone()));
        let machines: Vec<(String, Vec<AgentDef>)> = own.into_iter().chain(others).collect();
        want.extend(crate::agents::unopened_listers(&machines));
        for s in &self.sessions {
            want.push((s.machine.clone(), AgentDef { id: s.agent_id.clone(), label: s.label(), kind: s.kind.clone(), command: s.agent.clone() }, s.caps()));
        }
        let mut asks = vec![];
        for (machine, def, caps) in want {
            let key = crate::proto::agent_key(&machine, &def.id, &def.command);
            if !caps.list || self.through(&key).is_some() || !self.asks_of(&machine) {
                continue;
            }
            let entry = self.past.entry(key).or_insert_with(|| Past {
                label: def.label.clone(),
                machine: machine.clone(),
                kind: def.kind.clone(),
                agent_id: def.id.clone(),
                command: def.command.clone(),
                caps,
                list: None,
                error: String::new(),
                pending: false,
                asked: None,
            });
            let recent = entry.asked.is_some_and(|t| t.elapsed() < EVERY);
            if entry.pending || (!force && (entry.list.is_some() || recent)) {
                continue;
            }
            entry.asked = Some(std::time::Instant::now());
            entry.pending = true;
            asks.push(ToService::PastOf { machine, id: def.id, agent: def.command });
        }
        for a in asks {
            self.send(a);
        }
    }

    /// The agents of `machine` (empty: the service's own).
    pub fn agents_of(&self, machine: &str) -> Vec<AgentDef> {
        if machine.is_empty() {
            return self.agents.clone();
        }
        self.machines.iter().find(|m| m.name == machine).map(|m| m.agents.clone()).unwrap_or_default()
    }

    /// The machine `name` as the service reaches it: None for the service's own (or one it doesn't know yet).
    pub fn machine_info(&self, name: &str) -> Option<&MachineInfo> {
        self.machines.iter().find(|m| m.name == name)
    }

    /// A new session of one of `machine`'s agents (`AgentDef::id`; none: the window's own), in `cwd` (`~` is
    /// the home there).
    pub fn start(&mut self, machine: &str, agent_id: &str, cwd: &str, cx: &mut Context<Self>) {
        if !ask_new(&mut self.asked_new) {
            return;
        }
        let agent = self.agents_of(machine).into_iter().find(|d| d.id == agent_id).map_or_else(|| self.own_agent(), |d| d.command);
        // a service before v5 knows no `~`: the home, when a listed folder told it
        // a new session, not a past one
        self.past_pending = None;
        let mut cwd = cwd.trim().to_string();
        if self.service_version < 5
            && let Some(home) = self.folders.values().flatten().map(|f| f.home.clone()).find(|h| !h.is_empty())
        {
            cwd = crate::agents::expand(&cwd, std::path::Path::new(&home));
        }
        self.send(ToService::New { agent, cwd, load: String::new(), title: String::new(), id: agent_id.to_string(), machine: machine.to_string() });
        cx.notify();
    }

    /// The session folders this window knows on `machine`, newest first: the sessions', then the agents' past
    /// ones.
    pub fn recent_folders(&self, machine: &str) -> Vec<String> {
        let mut sessions: Vec<&SessionInfo> = self.sessions.iter().filter(|s| s.machine == machine).collect();
        sessions.sort_by_key(|s| std::cmp::Reverse(s.last));
        let mut past: Vec<&PastSession> = self.past.values().filter(|p| p.machine == machine).filter_map(|p| p.list.as_ref()).flatten().collect();
        past.sort_by(|a, b| b.updated.cmp(&a.updated));
        let mut out: Vec<String> = vec![];
        for cwd in sessions.iter().map(|s| &s.cwd).chain(past.iter().map(|p| &p.cwd)) {
            if !cwd.is_empty() && !out.contains(cwd) {
                out.push(cwd.clone());
            }
        }
        out
    }

    /// The new-session dialog's rows for `input`, from `machine` (`FromService::Folders`); a service before v5
    /// lists none: the recent folders that contain it, here.
    pub fn ask_folders(&mut self, machine: &str, input: &str, cx: &mut Context<Self>) {
        self.folders_asked = (machine.to_string(), input.to_string());
        let recent = self.recent_folders(machine);
        if self.service_version >= 5 {
            self.send(ToService::Folders { input: input.to_string(), recent, machine: machine.to_string() });
            return;
        }
        let word = input.trim().to_lowercase();
        let list = recent.into_iter().filter(|p| p.to_lowercase().contains(&word)).map(|path| Suggestion { path, recent: true }).collect();
        self.folder_rows = Some((machine.to_string(), input.to_string(), list, !input.trim().is_empty()));
        cx.notify();
    }

    /// One of an agent's past sessions opened again, its history replayed into a new session of the service;
    /// the one open already is selected instead.
    pub fn open_past(&mut self, key: &str, past: &PastSession, cx: &mut Context<Self>) {
        let open = |i: &SessionInfo| i.status != Status::Closed && !i.acp.is_empty() && crate::agents::Kind::of(&i.kind).same_session(&past.id, &i.acp);
        let loading = self.past_sids.get(&past.id).filter(|sid| self.sessions.iter().any(|i| &i.sid == *sid && i.status != Status::Closed)).cloned();
        if let Some(sid) = self.sessions.iter().find(|i| open(i)).map(|i| i.sid.clone()).or(loading) {
            self.select(&sid, cx);
            return;
        }
        // not opened yet (a click on the same one again included)
        if !ask_new(&mut self.asked_new) {
            return;
        }
        self.past_pending = Some(past.id.clone());
        let (agent, id, machine) = self.past.get(key).map_or_else(|| (self.own_agent(), String::new(), self.machine.clone()), |p| (p.command.clone(), p.agent_id.clone(), p.machine.clone()));
        self.send(ToService::New { agent, cwd: past.cwd.clone(), load: past.id.clone(), title: past.title.clone(), id, machine });
        cx.notify();
    }

    /// An open session of the agent `key` (not closed: its connection is up), through which its past sessions are
    /// listed and deleted.
    fn through(&self, key: &str) -> Option<String> {
        self.sessions.iter().filter(|s| s.agent_key() == key && s.status != Status::Closed && !s.acp.is_empty()).max_by_key(|s| s.last).map(|s| s.sid.clone())
    }

    /// Deletes one of an agent's past sessions for good, as claude-sessions deletes a recent one, by the agent on
    /// its machine (`ToService::DeletePast`: Hermes through its CLI, others over ACP); the row goes when it is
    /// done (`Event::Deleted`), what went wrong shows in HISTORY.
    pub fn delete_past(&mut self, key: &str, past: &PastSession, cx: &mut Context<Self>) {
        let title = if past.title.trim().is_empty() { "Untitled".to_string() } else { past.title.clone() };
        let Some(entry) = self.past.get_mut(key) else { return };
        let Some(sid) = self.sessions.iter().filter(|s| s.agent_key() == key && s.status != Status::Closed && !s.acp.is_empty()).max_by_key(|s| s.last).map(|s| s.sid.clone()) else {
            // none open: its machine's service deletes it, by the agent's CLI or an agent run for it (v8)
            let (machine, id, agent) = (entry.machine.clone(), entry.agent_id.clone(), entry.command.clone());
            if self.asks_of(&machine) {
                self.deleting.insert(past.id.clone());
                self.send(ToService::DeletePastOf { machine, id, agent, session: past.id.clone() });
            } else if let Some(entry) = self.past.get_mut(key) {
                entry.error = format!("“{title}” wasn't deleted: open a {} session first.", entry.label);
            }
            cx.notify();
            return;
        };
        self.deleting.insert(past.id.clone());
        self.send(ToService::DeletePast { sid, id: past.id.clone() });
        cx.notify();
    }

    /// Asks for the past sessions of session `sid`'s agent, through it: at most every 30 s unless `force`d.
    pub fn want_past(&mut self, sid: &str, force: bool) {
        const EVERY: Duration = Duration::from_secs(30);
        let Some(info) = self.sessions.iter().find(|s| s.sid == sid) else { return };
        let caps = info.caps();
        if self.service_version < 3 || !caps.list || info.status == Status::Closed {
            return;
        }
        let key = info.agent_key();
        let entry = self.past.entry(key).or_insert_with(|| Past {
            label: info.label(),
            machine: info.machine.clone(),
            kind: info.kind.clone(),
            agent_id: info.agent_id.clone(),
            command: info.agent.clone(),
            caps,
            list: None,
            error: String::new(),
            pending: false,
            asked: None,
        });
        entry.caps = caps;
        if !force && entry.asked.is_some_and(|t| t.elapsed() < EVERY) {
            return;
        }
        entry.asked = Some(std::time::Instant::now());
        entry.pending = true;
        self.send(ToService::Past { sid: sid.to_string() });
    }

    /// Every agent's past sessions listed again (HISTORY's Refresh): through an open session of it, else by its
    /// machine's service.
    pub fn refresh_past(&mut self) {
        let keys: Vec<String> = self.sessions.iter().map(|s| s.agent_key()).collect();
        for key in keys {
            if let Some(sid) = self.through(&key) {
                self.want_past(&sid, true);
            }
        }
        self.want_history(true);
    }

    pub fn close_session(&self, sid: &str) {
        self.send(ToService::Close { sid: sid.to_string() });
    }

    /// A closed session (its agent gone: the service restarted, the agent exited) opened again with the agent's
    /// history of it (ACP `session/load`), in a new session that takes its place.
    pub fn continue_session(&mut self, sid: &str, cx: &mut Context<Self>) {
        let Some(info) = self.sessions.iter().find(|s| s.sid == sid && !s.acp.is_empty()).cloned() else { return };
        if !ask_new(&mut self.asked_new) {
            return;
        }
        self.continuing = Some(Continuing { old: sid.to_string(), new: None });
        self.send(ToService::New { agent: info.agent, cwd: info.cwd, load: info.acp, title: info.title, id: info.agent_id, machine: info.machine });
        cx.notify();
    }

    fn on_incoming(&mut self, m: Incoming, cx: &mut Context<Self>) {
        match m {
            Incoming::Up(out) => {
                self.out = Some(out);
                self.conn = Conn::Up;
                self.send(ToService::Hello { version: VERSION });
                // the window's machine, reached by the service from now on
                if !self.machine.is_empty() {
                    self.send(ToService::Machine { name: self.machine.clone(), command: self.machine_command.clone() });
                }
                for (sid, v) in &self.views {
                    let from = v.read(cx).last_seq() + 1;
                    self.send(ToService::Attach { sid: sid.clone(), from });
                }
            }
            Incoming::Down(why) => {
                self.out = None;
                self.conn = Conn::Down(why);
                // a New sent on the link that went has no answer coming
                self.asked_new = false;
                self.continuing = None;
                self.past_pending = None;
                // the machines' load as last heard is not theirs now: MACHINE shows none until the service is back
                self.stats.clear();
            }
            Incoming::Msg(FromService::Hello { version, agents, name, machines, .. }) => {
                self.service_version = version;
                self.agents = agents;
                if !name.is_empty() {
                    self.host = name;
                }
                self.machines = machines;
                // the load of every machine it reaches, every 2 s while the window is up
                if version >= 7 {
                    self.send(ToService::Stats { on: true });
                }
            }
            Incoming::Msg(FromService::Machines { list }) => {
                // a machine that came up lists again the folders it answered nothing for while it was down (a
                // session's place and icon stayed `/home/…` and `>_` until the app restarted)
                let back: Vec<String> = list.iter().filter(|m| m.state == Link::Up && self.machine_info(&m.name).is_none_or(|was| was.state != Link::Up)).map(|m| m.name.clone()).collect();
                for name in back {
                    let (prefix, nested) = (format!("{name}\n"), format!("{name}/"));
                    self.folders.retain(|k, f| f.is_some() || !(k.starts_with(&prefix) || k.starts_with(&nested)));
                }
                self.machines = list;
                // a machine that came up (or a newer build there) lists its agents' sessions now
                self.want_history(false);
            }
            Incoming::Msg(FromService::PastOf { machine, id, agent, caps, list, error }) => {
                let key = crate::proto::agent_key(&machine, &id, &agent);
                if let Some(p) = self.past.get_mut(&key) {
                    p.pending = false;
                    p.caps = caps;
                    p.error = error;
                    // empty for an agent that lists none (its `initialize` says so): HISTORY says so
                    p.list = Some(list.clone());
                }
                for p in &list {
                    self.list_folder(&machine, &p.cwd, cx);
                }
            }
            Incoming::Msg(FromService::DeletedOf { machine, id, agent, session, error }) => {
                self.deleting.remove(&session);
                if let Some(p) = self.past.get_mut(&crate::proto::agent_key(&machine, &id, &agent)) {
                    if error.is_empty() {
                        if let Some(list) = p.list.as_mut() {
                            list.retain(|x| x.id != session);
                        }
                    } else {
                        p.error = format!("It wasn't deleted: {error}");
                    }
                }
            }
            Incoming::Msg(FromService::Stats { machine, stats }) => {
                self.stats.insert(machine, stats);
            }
            Incoming::Msg(FromService::Sessions { mut list }) => {
                list.sort_by_key(|s| s.created);
                self.views.retain(|sid, _| list.iter().any(|s| &s.sid == sid));
                // the window's machine's sessions are in this list once it is reached: until then, nothing is
                // picked for the window. Opening the window starts no session: the most recent one shows, else
                // "No session open." with its New session button
                self.machine_listed |= self.machine.is_empty() || self.machine_info(&self.machine).is_some_and(|m| m.state == Link::Up);
                if self.machine_listed && !self.selected.as_ref().is_some_and(|s| list.iter().any(|i| &i.sid == s)) {
                    let mine = list.iter().filter(|s| s.machine == self.machine).max_by_key(|s| s.last);
                    self.selected = mine.or_else(|| list.iter().max_by_key(|s| s.last)).map(|s| s.sid.clone());
                }
                self.listed = true;
                for s in &list {
                    self.list_folder(&s.machine, &s.cwd, cx);
                }
                // a status that changed now is worth a notification when the window is closed or not
                // focused; the list replayed after a reconnect (same status as before) is not. The
                // window's presence and focus are read here, as they are now (this runs on the UI thread)
                let open = !cx.windows().is_empty();
                let focused = cx.active_window().is_some();
                for (s, kind) in self.heard.news(&list, open, focused) {
                    let what = match kind {
                        crate::notify::Kind::Waiting => format!("{} waits for an answer", crate::notify::describe(s)),
                        crate::notify::Kind::TurnEnded => format!("{}: the turn ended", crate::notify::describe(s)),
                    };
                    crate::notify::send(s.sid.clone(), crate::notify::title(&s.label(), self.machine_name(&s.machine)), what);
                }
                // the sessions waiting, on the app's icon
                let waiting = list.iter().filter(|s| s.status == Status::Waiting).count();
                if waiting != self.sessions.iter().filter(|s| s.status == Status::Waiting).count() || !self.badged {
                    self.badged = true;
                    crate::notify::set_badge(waiting);
                }
                self.sessions = list;
                if let Some(c) = self.continuing.take() {
                    match c.step(&self.sessions) {
                        Step::Wait => self.continuing = Some(c),
                        Step::CloseOld => self.send(ToService::Close { sid: c.old }),
                        Step::Keep => {}
                    }
                }
                self.want_history(false);
            }
            Incoming::Msg(FromService::Opened { sid }) => {
                if std::mem::take(&mut self.asked_new) {
                    if let Some(c) = self.continuing.as_mut() {
                        c.new = Some(sid.clone());
                    }
                    if let Some(id) = self.past_pending.take() {
                        self.past_sids.insert(id, sid.clone());
                    }
                    self.selected = Some(sid);
                }
            }
            Incoming::Msg(FromService::Event { sid, seq, at, ev }) => {
                // the agent's sessions, for the tree's HISTORY: listed again once a session opens and after its
                // turns (now and then), through that session's connection
                let (key, machine) = self.sessions.iter().find(|s| s.sid == sid).map(|s| (s.agent_key(), s.machine.clone())).unzip();
                match &*ev {
                    crate::acp::Event::Past { list, error } => {
                        if let Some(p) = key.and_then(|k| self.past.get_mut(&k)) {
                            p.list = Some(list.clone());
                            p.error = error.clone();
                            p.pending = false;
                        }
                        let machine = machine.unwrap_or_default();
                        for p in list {
                            self.list_folder(&machine, &p.cwd, cx);
                        }
                    }
                    crate::acp::Event::Deleted { id, error } => {
                        self.deleting.remove(id);
                        if let Some(p) = key.and_then(|k| self.past.get_mut(&k)) {
                            if error.is_empty() {
                                if let Some(list) = p.list.as_mut() {
                                    list.retain(|x| &x.id != id);
                                }
                            } else {
                                p.error = format!("It wasn't deleted: {error}");
                            }
                        }
                    }
                    crate::acp::Event::Ready { .. } => self.want_past(&sid, false),
                    // one not listed yet (its first turn) is asked for now: closed next, it shows in HISTORY
                    crate::acp::Event::TurnEnded(_) => {
                        let acp = self.sessions.iter().find(|s| s.sid == sid).map(|s| s.acp.as_str()).unwrap_or_default();
                        let new = !key.and_then(|k| self.past.get(&k)).is_some_and(|p| p.has(acp));
                        self.want_past(&sid, new);
                    }
                    _ => {}
                }
                // HISTORY's lists, and its "listing" (asked again at a turn's end)
                let history = matches!(&*ev, crate::acp::Event::Past { .. } | crate::acp::Event::Deleted { .. } | crate::acp::Event::Ready { .. } | crate::acp::Event::TurnEnded(_));
                if let Some(v) = self.views.get(&sid) {
                    v.update(cx, |v, cx| v.on_logged(seq, at, *ev, cx));
                }
                // the view redraws the window itself when it is the one shown (GPUI redraws a window for an
                // entity it draws): the whole window drawn again for every streamed chunk of every session open
                // here, shown or not, is what this saves
                if !history {
                    return;
                }
            }
            Incoming::Msg(FromService::Reset { sid }) => {
                // made again when shown (`render`), attached from 1; what was being typed stays
                if let Some(v) = self.views.remove(&sid) {
                    let draft = v.read(cx).draft(cx);
                    if !draft.is_empty() {
                        self.drafts.insert(sid, draft);
                    }
                }
            }
            Incoming::Msg(FromService::Traffic { sid, upto }) => {
                if let Some(v) = self.views.get(&sid) {
                    v.update(cx, |v, _| v.traffic_begin(upto));
                }
            }
            Incoming::Msg(FromService::TrafficEnd { sid }) => {
                if let Some(v) = self.views.get(&sid) {
                    v.update(cx, |v, cx| v.traffic_end(cx));
                }
            }
            Incoming::Msg(FromService::Folders { input, list, dir, machine }) => {
                // rows for what is in the field now, not for what was typed before it
                if (&machine, &input) == (&self.folders_asked.0, &self.folders_asked.1) {
                    let waiting = self.start_when.take_if(|(m, folder, ..)| *m == machine && folder.trim() == input.trim());
                    self.folder_rows = Some((machine, input, list, dir));
                    // Start was pressed for it: the session starts, the dialog (still open on it) goes
                    if let Some((m, folder, agent, view)) = waiting
                        && dir
                        && let Some(view) = view.upgrade().filter(|v| v.read(cx).new_open_on(&m))
                    {
                        self.start(&m, &agent, &folder, cx);
                        view.update(cx, |v, cx| v.close_new(cx));
                    }
                }
            }
            Incoming::Msg(FromService::Listing { machine, dir, folder }) => {
                self.folders.insert(folder_key(&machine, &dir), folder.map(Arc::new));
            }
            Incoming::Msg(FromService::Err { msg }) => {
                eprintln!("agent-client: the service says: {msg}");
                // a New it couldn't send (its machine is down) gets no Opened
                if msg.contains(crate::proto::NOT_OPENED) {
                    self.asked_new = false;
                    self.continuing = None;
                    self.past_pending = None;
                }
            }
        }
        cx.notify();
    }

    /// A session folder on `machine` listed by the service there (`ToService::Listing`), for its icon; a service
    /// before v6 has it listed here, by the window.
    fn list_folder(&mut self, machine: &str, cwd: &str, cx: &mut Context<Self>) {
        let key = folder_key(machine, cwd);
        if self.folders.contains_key(&key) || cwd.is_empty() {
            return;
        }
        self.folders.insert(key.clone(), None);
        if self.service_version >= 6 {
            self.send(ToService::Listing { machine: machine.to_string(), dir: cwd.to_string() });
            return;
        }
        let dir = cwd.to_string();
        let listing = cx.background_executor().spawn(async move { Folder::list(&[], &dir) });
        cx.spawn(async move |this, cx| {
            let folder = listing.await.map(Arc::new);
            let _ = this.update(cx, |h, cx| {
                h.folders.insert(key, folder);
                cx.notify();
            });
        })
        .detach();
    }

    /// A session folder's listing on `machine`, once it came.
    pub fn folder(&self, machine: &str, cwd: &str) -> Option<Arc<Folder>> {
        self.folders.get(&folder_key(machine, cwd)).cloned().flatten()
    }

    /// The name of `machine` to show: the service's own is this machine's.
    pub fn machine_name<'a>(&'a self, machine: &'a str) -> &'a str {
        if machine.is_empty() { &self.host } else { machine }
    }

    /// "hp · ~/gp-creative": where a session runs, its folder shortened against the home there; on the service's
    /// own machine the folder alone (its name, "datnt1s-Mac-mini", took the row's width before the folder and
    /// the time could show; the status bar names it).
    pub fn place(&self, machine: &str, cwd: &str) -> String {
        let home = self.folder(machine, cwd).map(|f| f.home.clone()).unwrap_or_default();
        let short = match cwd.strip_prefix(&home) {
            Some(rest) if !home.is_empty() && (rest.is_empty() || rest.starts_with('/')) => format!("~{rest}"),
            _ => cwd.to_string(),
        };
        if machine.is_empty() { short } else { format!("{machine} · {short}") }
    }
}

impl Render for Hub {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(sid) = self.selected.clone() {
            // a view is made only from the session's entry in the list: `Opened` can come before the list that
            // has it, and a view made then had no id (its Close, prompts and card went nowhere)
            if !self.views.contains_key(&sid)
                && let Some(info) = self.sessions.iter().find(|s| s.sid == sid).cloned()
            {
                let hub = cx.entity().downgrade();
                let place = self.place(&info.machine, &info.cwd);
                let view = cx.new(|cx| ChatView::for_session(hub, info, place, window, cx));
                if let Some(draft) = self.drafts.remove(&sid) {
                    view.update(cx, |v, cx| v.set_draft(draft, window, cx));
                }
                self.views.insert(sid.clone(), view);
                self.send(ToService::Attach { sid: sid.clone(), from: 1 });
            }
            if let Some(view) = self.views.get(&sid).cloned() {
                let place = { let v = view.read(cx); self.place(v.machine(), v.cwd()) };
                view.update(cx, |v, _| v.set_place(place));
                // the view the keys went to is gone from the window (⌘J, ⌘K, a row clicked): its composer has them
                if self.shown.as_deref() != Some(sid.as_str()) {
                    self.shown = Some(sid.clone());
                    self.keep_views(&sid, cx);
                    let v = view.clone();
                    window.defer(cx, move |window, cx| v.update(cx, |v, cx| v.focus_composer(window, cx)));
                }
                return div().size_full().child(view).into_any_element();
            }
        }
        // no session shown: the service is starting, its machine not reached yet, the list with the one just
        // opened hasn't come; else none is open (none at all, or none picked), and the home view shows
        let machine = self.machine_info(&self.machine).filter(|_| !self.machine_listed);
        let line = match (&self.conn, machine) {
            (Conn::Connecting, _) => Some(format!("Connecting to the agent service ({})…", self.host)),
            (Conn::Down(why), _) => Some(format!("The agent service ({}) can't be reached: {why}. Trying again…", self.host)),
            (Conn::Up, Some(m)) if m.state == Link::Down => Some(format!("{} can't be reached: {}. Trying again…", m.name, m.why)),
            (Conn::Up, Some(m)) => Some(format!("Connecting to {}…", m.name)),
            (Conn::Up, None) if !self.machine.is_empty() && !self.machine_listed => Some(format!("Connecting to {}…", self.machine)),
            (Conn::Up, None) if !self.listed => Some("Listing the sessions…".to_string()),
            (Conn::Up, None) if self.selected.is_some() => Some("Opening a session…".to_string()),
            (Conn::Up, None) => None,
        };
        let Some(line) = line else {
            let home = match self.home.clone() {
                Some(v) => v,
                None => {
                    let hub = cx.entity().downgrade();
                    let def = self.own_def().unwrap_or_default();
                    let info = SessionInfo { machine: self.machine.clone(), cwd: self.cwd.clone(), agent_id: def.id, agent: def.command, label: def.label, kind: def.kind, ..Default::default() };
                    let (machine, cwd) = (self.machine.clone(), self.cwd.clone());
                    self.list_folder(&machine, &cwd, cx);
                    let v = cx.new(|cx| ChatView::home(hub, info, window, cx));
                    self.home = Some(v.clone());
                    v
                }
            };
            // the keys go to it (⌘K), as to a session's composer
            if self.shown.as_deref() != Some("") {
                self.shown = Some(String::new());
                let v = home.clone();
                window.defer(cx, move |window, cx| v.update(cx, |v, cx| v.focus_composer(window, cx)));
            }
            return div().size_full().child(home).into_any_element();
        };
        let fonts = fonts(cx);
        div()
            .size_full()
            .bg(c(BG_SIDE))
            .text_color(c(FG))
            .font_family(fonts.ui)
            .font_weight(FontWeight::MEDIUM)
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(14.))
            .child(div().text_size(px(14.)).text_color(c(FG_MUTED)).child(SharedString::from(line)))
            .into_any_element()
    }
}

// ---------------------------------------------------------------------------------------------- the connection

/// A key of `Hub::folders`: a path on a machine.
/// One New at a time: its `Opened` is what the window waits for, and what it selects. False when one is out.
fn ask_new(asked_new: &mut bool) -> bool {
    !std::mem::replace(asked_new, true)
}

/// A closed session being continued: `old` is closed when `new` (its `Opened`) is up. Closing it deletes its log.
struct Continuing {
    old: String,
    new: Option<String>,
}

#[derive(Debug, PartialEq)]
enum Step {
    Wait,
    CloseOld,
    /// the new one failed: the old one and its history stay
    Keep,
}

impl Continuing {
    /// What the list says now: the agent loaded the session (it is Ready or past it), or it didn't (Closed).
    fn step(&self, list: &[SessionInfo]) -> Step {
        match self.new.as_ref().and_then(|n| list.iter().find(|s| &s.sid == n)).map(|s| s.status) {
            None | Some(Status::Starting) => Step::Wait,
            Some(Status::Closed) => Step::Keep,
            Some(_) => Step::CloseOld,
        }
    }
}

/// `sid` shown now, last in `order` (the sessions shown, oldest first, those with no view any more left out):
/// the ones past the latest `kept`, oldest first, whose views go.
fn shown_now(order: &mut Vec<String>, sid: &str, has_view: impl Fn(&str) -> bool, kept: usize) -> Vec<String> {
    order.retain(|s| s != sid && has_view(s));
    order.push(sid.to_string());
    let over = order.len().saturating_sub(kept);
    order.drain(..over).collect()
}

fn folder_key(machine: &str, cwd: &str) -> String {
    format!("{machine}\n{cwd}")
}

/// One connection to this machine's service, on its own thread: Up with the sender of lines to it, every
/// message, then Down when it ends.
fn connection(events: async_channel::Sender<Incoming>) {
    let (reader, writer) = match crate::daemon::connect().and_then(|s| Ok((s.try_clone()?, s))) {
        Ok(t) => t,
        Err(e) => {
            let _ = events.send_blocking(Incoming::Down(e.to_string()));
            return;
        }
    };
    let (out_tx, out_rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        let mut w = writer;
        while let Ok(l) = out_rx.recv() {
            if w.write_all(l.as_bytes()).and_then(|_| w.write_all(b"\n")).and_then(|_| w.flush()).is_err() {
                break;
            }
        }
    });
    let _ = events.send_blocking(Incoming::Up(out_tx));
    let mut why = "the connection closed".to_string();
    for l in BufReader::new(reader).lines() {
        let l = match l {
            Ok(l) => l,
            Err(e) => {
                why = e.to_string();
                break;
            }
        };
        // a line of another build that doesn't parse is skipped
        if let Ok(msg) = serde_json::from_str::<FromService>(&l)
            && events.send_blocking(Incoming::Msg(msg)).is_err()
        {
            break;
        }
    }
    let _ = events.send_blocking(Incoming::Down(why));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(sid: &str, status: Status) -> SessionInfo {
        SessionInfo { sid: sid.into(), status, ..Default::default() }
    }

    /// Four views kept: the fifth session shown lets the least recently shown one go; one shown again moves
    /// to the end; one whose view went otherwise (its session closed, a Reset) is no longer counted.
    #[test]
    fn the_views_of_the_sessions_shown_last_are_kept() {
        let mut order = vec![];
        let all = |_: &str| true;
        for sid in ["a", "b", "c", "d"] {
            assert!(shown_now(&mut order, sid, all, 4).is_empty());
        }
        assert_eq!(shown_now(&mut order, "a", all, 4), Vec::<String>::new(), "shown again: last now");
        assert_eq!(order, ["b", "c", "d", "a"]);
        assert_eq!(shown_now(&mut order, "e", all, 4), ["b"]);
        assert_eq!(order, ["c", "d", "a", "e"]);
        assert!(shown_now(&mut order, "f", |s| s != "c", 4).is_empty(), "c's view went: no room to make");
        assert_eq!(order, ["d", "a", "e", "f"]);
    }

    #[test]
    fn a_list_has_the_sessions_it_names() {
        let mut p = Past {
            label: String::new(),
            machine: String::new(),
            kind: "claude".into(),
            agent_id: String::new(),
            command: vec![],
            caps: Caps::default(),
            list: None,
            error: String::new(),
            pending: false,
            asked: None,
        };
        assert!(!p.has("new"), "not listed yet");
        p.list = Some(vec![PastSession { id: "old".into(), ..Default::default() }]);
        assert!(p.has("old") && !p.has("new"));
    }

    #[test]
    fn a_new_waits_for_the_one_out() {
        let mut asked = false;
        assert!(ask_new(&mut asked));
        assert!(!ask_new(&mut asked), "a second New while the first is unanswered");
        asked = false;
        assert!(ask_new(&mut asked));
    }

    #[test]
    fn a_continued_session_is_closed_only_once_the_new_one_is_up() {
        let mut c = Continuing { old: "a".into(), new: None };
        let closed = info("a", Status::Closed);
        assert_eq!(c.step(std::slice::from_ref(&closed)), Step::Wait, "no Opened yet");
        c.new = Some("b".into());
        assert_eq!(c.step(std::slice::from_ref(&closed)), Step::Wait, "not in the list yet");
        assert_eq!(c.step(&[closed.clone(), info("b", Status::Starting)]), Step::Wait, "the agent is loading it");
        assert_eq!(c.step(&[closed.clone(), info("b", Status::Ready)]), Step::CloseOld);
        // the agent couldn't load it: the old one keeps its history
        assert_eq!(c.step(&[closed, info("b", Status::Closed)]), Step::Keep);
    }
}
