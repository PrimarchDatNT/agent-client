//! The window's side of the agent service (`daemon.rs`): one connection to it, kept up (made again 2 s after it
//! drops, then every attached session catches up from the last event it has), the service's session list, and
//! a chat view per session opened in this window. The hub is the window's root view: it shows the selected
//! session's view, whose tree lists the others.
//!
//! Where the service runs: here for a local agent; for `-- ssh [opts] HOST CMD` on HOST, reached with
//! `ssh [opts] HOST agent-client attach` (`$HOME/.local/bin/agent-client` there, or `AGENT_CLIENT_REMOTE`),
//! so a session on the HP goes on while the Mac sleeps or the network drops.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use gpui::prelude::*;
use gpui::{Context, Entity, FontWeight, SharedString, Window, div, px};

use crate::acp::PastSession;
use crate::icons::Folder;
use crate::proto::{AgentDef, Caps, FromService, SessionInfo, Status, Suggestion, ToService, VERSION};
use crate::style::*;
use crate::ui::ChatView;

#[derive(Clone, Debug)]
pub enum Target {
    Local,
    /// `ssh [options] HOST`
    Remote(Vec<String>),
}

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
    target: Target,
    /// the agent command of new sessions, as the service's machine runs it (empty: the service's choice)
    agent: Vec<String>,
    /// one of the service's agents (`AgentDef::id`) for new sessions, in place of `agent` (`--agent`)
    pub agent_id: String,
    /// the command as given (with its ssh part): folders are listed through it
    launch: Vec<String>,
    /// the folder of a new session when none is selected
    cwd: String,
    pub host: String,
    out: Option<mpsc::Sender<String>>,
    pub conn: Conn,
    pub sessions: Vec<SessionInfo>,
    pub selected: Option<String>,
    views: HashMap<String, Entity<ChatView>>,
    /// the text being typed in a view the service reset (`FromService::Reset`), for the view made again
    drafts: HashMap<String, String>,
    /// each session folder's listing, for its icon (None while it is listed)
    pub folders: HashMap<String, Option<Arc<Folder>>>,
    /// a New sent from here: its Opened selects the session
    asked_new: bool,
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
    /// the new-session dialog's rows: the input they are for, the rows, whether the input names a folder
    pub folder_rows: Option<(String, Vec<Suggestion>, bool)>,
    /// the input the last rows were asked for
    folders_asked: String,
    /// the tree's HISTORY section folded, and showing all its rows rather than the latest few
    pub history_folded: bool,
    pub history_all: bool,
}

/// One agent's past sessions as it last listed them (ACP `session/list`, logged in one of its sessions as
/// `Event::Past`), and how to open or delete one.
pub struct Past {
    pub label: String,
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

#[cfg(feature = "shot")]
impl Past {
    /// For screenshots: an agent's list, as if it had come.
    pub fn listed(label: &str, agent_id: &str, caps: Caps, list: Vec<PastSession>) -> Past {
        Past { label: label.into(), kind: agent_id.into(), agent_id: agent_id.into(), command: vec![], caps, list: Some(list), error: String::new(), pending: false, asked: None }
    }
}

/// What tells builds apart: the file's inode and mtime (an install replaces the file).
fn build_stamp(exe: &std::path::Path) -> Option<(u64, std::time::SystemTime)> {
    use std::os::unix::fs::MetadataExt as _;
    let m = std::fs::metadata(exe).ok()?;
    Some((m.ino(), m.modified().ok()?))
}

impl Hub {
    pub fn new(target: Target, agent: Vec<String>, launch: Vec<String>, cwd: String, host: String, cx: &mut Context<Self>) -> Self {
        cx.spawn(async move |this, cx| {
            loop {
                let Ok(target) = this.read_with(cx, |h, _| h.target.clone()) else { return };
                let (tx, rx) = async_channel::unbounded();
                std::thread::Builder::new().name("service".into()).spawn(move || connection(target, tx)).expect("service thread");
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
            target,
            agent,
            agent_id: String::new(),
            launch,
            cwd,
            host,
            out: None,
            conn: Conn::Connecting,
            sessions: vec![],
            selected: None,
            views: HashMap::new(),
            drafts: HashMap::new(),
            folders: HashMap::new(),
            asked_new: false,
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
            folders_asked: String::new(),
            history_folded: false,
            history_all: false,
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

    /// For screenshots: a hub with these sessions and folders, connected to nothing, showing `view` as `selected`.
    #[cfg(feature = "shot")]
    pub fn offline(host: &str, sessions: Vec<SessionInfo>, folders: Vec<(String, Folder)>, selected: &str, view: Entity<ChatView>) -> Self {
        Self {
            target: Target::Local,
            agent: vec![],
            agent_id: String::new(),
            launch: vec![],
            cwd: String::new(),
            host: host.to_string(),
            out: None,
            conn: Conn::Up,
            sessions,
            selected: Some(selected.to_string()),
            views: HashMap::from([(selected.to_string(), view)]),
            drafts: HashMap::new(),
            folders: folders.into_iter().map(|(cwd, f)| (cwd, Some(Arc::new(f)))).collect(),
            asked_new: false,
            listed: true,
            exe: None,
            new_build: std::env::var_os("SHOT_NEW_BUILD").is_some(),
            service_version: crate::proto::VERSION,
            sessions_folded: false,
            tree_hidden: false,
            past: Default::default(),
            agents: vec![],
            folder_rows: None,
            folders_asked: String::new(),
            deleting: Default::default(),
            history_folded: false,
            history_all: false,
        }
    }

    pub fn send(&self, msg: ToService) {
        if let Some(out) = &self.out {
            let _ = out.send(serde_json::to_string(&msg).unwrap_or_default());
        }
    }

    pub fn select(&mut self, sid: &str, cx: &mut Context<Self>) {
        self.selected = Some(sid.to_string());
        cx.notify();
    }

    /// The command of the window's agent: its own (`-- AGENT COMMAND`), else none for the service to choose
    /// (`--agent`, else its first agent); a service before v5 lists no agents and runs Hermes.
    fn own_agent(&self) -> Vec<String> {
        if self.agent.is_empty() && self.service_version < 5 { vec!["hermes-acp".into()] } else { self.agent.clone() }
    }

    /// A new session of the window's agent, in the selected one's folder.
    pub fn new_session(&mut self, cx: &mut Context<Self>) {
        let cwd = self.selected.as_ref().and_then(|s| self.sessions.iter().find(|i| &i.sid == s)).map_or(self.cwd.clone(), |i| i.cwd.clone());
        self.asked_new = true;
        self.send(ToService::New { agent: self.own_agent(), cwd, load: String::new(), title: String::new(), id: self.agent_id.clone() });
        cx.notify();
    }

    /// A new session of one of the service's agents (`AgentDef::id`; none: the window's own), in `cwd` (`~` is
    /// the home where the service runs).
    pub fn start(&mut self, agent_id: &str, cwd: &str, cx: &mut Context<Self>) {
        let agent = self.agents.iter().find(|d| d.id == agent_id).map_or_else(|| self.own_agent(), |d| d.command.clone());
        // a service before v5 knows no `~`: the home, when a listed folder told it
        let mut cwd = cwd.trim().to_string();
        if self.service_version < 5
            && let Some(home) = self.folders.values().flatten().map(|f| f.home.clone()).find(|h| !h.is_empty())
        {
            cwd = crate::agents::expand(&cwd, std::path::Path::new(&home));
        }
        self.asked_new = true;
        self.send(ToService::New { agent, cwd, load: String::new(), title: String::new(), id: agent_id.to_string() });
        cx.notify();
    }

    /// The session folders this window knows, newest first: the sessions', then the agents' past ones.
    pub fn recent_folders(&self) -> Vec<String> {
        let mut sessions: Vec<&SessionInfo> = self.sessions.iter().collect();
        sessions.sort_by_key(|s| std::cmp::Reverse(s.last));
        let mut past: Vec<&PastSession> = self.past.values().filter_map(|p| p.list.as_ref()).flatten().collect();
        past.sort_by(|a, b| b.updated.cmp(&a.updated));
        let mut out: Vec<String> = vec![];
        for cwd in sessions.iter().map(|s| &s.cwd).chain(past.iter().map(|p| &p.cwd)) {
            if !cwd.is_empty() && !out.contains(cwd) {
                out.push(cwd.clone());
            }
        }
        out
    }

    /// The new-session dialog's rows for `input`, from the service's machine (`FromService::Folders`); a
    /// service before v5 lists none: the recent folders that contain it, here.
    pub fn ask_folders(&mut self, input: &str, cx: &mut Context<Self>) {
        self.folders_asked = input.to_string();
        let recent = self.recent_folders();
        if self.service_version >= 5 {
            self.send(ToService::Folders { input: input.to_string(), recent });
            return;
        }
        let word = input.trim().to_lowercase();
        let list = recent.into_iter().filter(|p| p.to_lowercase().contains(&word)).map(|path| Suggestion { path, recent: true }).collect();
        self.folder_rows = Some((input.to_string(), list, !input.trim().is_empty()));
        cx.notify();
    }

    /// One of an agent's past sessions opened again, its history replayed into a new session of the service;
    /// the one open already is selected instead.
    pub fn open_past(&mut self, key: &str, past: &PastSession, cx: &mut Context<Self>) {
        let open = |i: &SessionInfo| i.status != Status::Closed && !i.acp.is_empty() && crate::agents::Kind::of(&i.kind).same_session(&past.id, &i.acp);
        if let Some(sid) = self.sessions.iter().find(|i| open(i)).map(|i| i.sid.clone()) {
            self.select(&sid, cx);
            return;
        }
        let (agent, id) = self.past.get(key).map_or_else(|| (self.own_agent(), String::new()), |p| (p.command.clone(), p.agent_id.clone()));
        self.asked_new = true;
        self.send(ToService::New { agent, cwd: past.cwd.clone(), load: past.id.clone(), title: past.title.clone(), id });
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
            entry.error = format!("“{title}” wasn't deleted: open a {} session first.", entry.label);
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

    /// Every agent's past sessions listed again (HISTORY's Refresh).
    pub fn refresh_past(&mut self) {
        let keys: Vec<String> = self.sessions.iter().map(|s| s.agent_key()).collect();
        for key in keys {
            if let Some(sid) = self.through(&key) {
                self.want_past(&sid, true);
            }
        }
    }

    pub fn close_session(&self, sid: &str) {
        self.send(ToService::Close { sid: sid.to_string() });
    }

    /// A closed session (its agent gone: the service restarted, the agent exited) opened again with the agent's
    /// history of it (ACP `session/load`), in a new session that takes its place.
    pub fn continue_session(&mut self, sid: &str, cx: &mut Context<Self>) {
        let Some(info) = self.sessions.iter().find(|s| s.sid == sid && !s.acp.is_empty()).cloned() else { return };
        self.asked_new = true;
        self.send(ToService::New { agent: info.agent, cwd: info.cwd, load: info.acp, title: info.title, id: info.agent_id });
        self.send(ToService::Close { sid: sid.to_string() });
        cx.notify();
    }

    fn on_incoming(&mut self, m: Incoming, cx: &mut Context<Self>) {
        match m {
            Incoming::Up(out) => {
                self.out = Some(out);
                self.conn = Conn::Up;
                self.send(ToService::Hello { version: VERSION });
                for (sid, v) in &self.views {
                    let from = v.read(cx).last_seq() + 1;
                    self.send(ToService::Attach { sid: sid.clone(), from });
                }
            }
            Incoming::Down(why) => {
                self.out = None;
                self.conn = Conn::Down(why);
            }
            Incoming::Msg(FromService::Hello { version, agents, .. }) => {
                self.service_version = version;
                self.agents = agents;
            }
            Incoming::Msg(FromService::Sessions { mut list }) => {
                let before: HashMap<String, Status> = self.sessions.iter().map(|s| (s.sid.clone(), s.status)).collect();
                list.sort_by_key(|s| s.created);
                self.views.retain(|sid, _| list.iter().any(|s| &s.sid == sid));
                if !self.selected.as_ref().is_some_and(|s| list.iter().any(|i| &i.sid == s)) {
                    self.selected = list.iter().max_by_key(|s| s.last).map(|s| s.sid.clone());
                }
                // a service with nothing running (none, or only sessions closed when it last stopped): a new one,
                // as when the window opens
                if list.iter().all(|s| s.status == Status::Closed) && !self.listed && !self.asked_new {
                    self.asked_new = true;
                    self.send(ToService::New { agent: self.own_agent(), cwd: self.cwd.clone(), load: String::new(), title: String::new(), id: self.agent_id.clone() });
                }
                self.listed = true;
                for s in &list {
                    self.list_folder(&s.cwd, cx);
                }
                // a status that changed now is worth a notification when the window is closed or not
                // focused; the list replayed after a reconnect (same status as before) is not. The
                // window's presence and focus are read here, as they are now (this runs on the UI thread)
                let open = !cx.windows().is_empty();
                let focused = cx.active_window().is_some();
                for s in &list {
                    if let Some(kind) = crate::notify::decide(before.get(&s.sid).copied(), s.status, open, focused) {
                        let what = match kind {
                            crate::notify::Kind::Waiting => format!("{} waits for an answer", crate::notify::describe(s)),
                            crate::notify::Kind::TurnEnded => format!("{}: the turn ended", crate::notify::describe(s)),
                        };
                        crate::notify::send(s.sid.clone(), what);
                    }
                }
                self.sessions = list;
            }
            Incoming::Msg(FromService::Opened { sid }) => {
                if std::mem::take(&mut self.asked_new) {
                    self.selected = Some(sid);
                }
            }
            Incoming::Msg(FromService::Event { sid, seq, at, ev }) => {
                // the agent's sessions, for the tree's HISTORY: listed again once a session opens and after its
                // turns (now and then), through that session's connection
                let key = self.sessions.iter().find(|s| s.sid == sid).map(|s| s.agent_key());
                match &*ev {
                    crate::acp::Event::Past { list, error } => {
                        if let Some(p) = key.and_then(|k| self.past.get_mut(&k)) {
                            p.list = Some(list.clone());
                            p.error = error.clone();
                            p.pending = false;
                        }
                        for p in list {
                            self.list_folder(&p.cwd, cx);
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
                    crate::acp::Event::Ready { .. } | crate::acp::Event::TurnEnded(_) => self.want_past(&sid, false),
                    _ => {}
                }
                if let Some(v) = self.views.get(&sid) {
                    v.update(cx, |v, cx| v.on_logged(seq, at, *ev, cx));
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
            Incoming::Msg(FromService::Folders { input, list, dir }) => {
                // rows for what is in the field now, not for what was typed before it
                if input == self.folders_asked {
                    self.folder_rows = Some((input, list, dir));
                }
            }
            Incoming::Msg(FromService::Err { msg }) => eprintln!("agent-client: the service says: {msg}"),
        }
        cx.notify();
    }

    fn list_folder(&mut self, cwd: &str, cx: &mut Context<Self>) {
        if self.folders.contains_key(cwd) {
            return;
        }
        self.folders.insert(cwd.to_string(), None);
        let (launch, dir) = (self.launch.clone(), cwd.to_string());
        let listing = cx.background_executor().spawn(async move { Folder::list(&launch, &dir) });
        let cwd = cwd.to_string();
        cx.spawn(async move |this, cx| {
            let folder = listing.await.map(Arc::new);
            let _ = this.update(cx, |h, cx| {
                h.folders.insert(cwd, folder);
                cx.notify();
            });
        })
        .detach();
    }

    /// "hp · ~/gp-creative": where a session runs, its folder shortened against the home there.
    pub fn place(&self, cwd: &str) -> String {
        let home = self.folders.get(cwd).cloned().flatten().map(|f| f.home.clone()).unwrap_or_default();
        let short = match cwd.strip_prefix(&home) {
            Some(rest) if !home.is_empty() && (rest.is_empty() || rest.starts_with('/')) => format!("~{rest}"),
            _ => cwd.to_string(),
        };
        format!("{} · {short}", self.host)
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
                let place = self.place(&info.cwd);
                let view = cx.new(|cx| ChatView::for_session(hub, info, place, window, cx));
                if let Some(draft) = self.drafts.remove(&sid) {
                    view.update(cx, |v, cx| v.set_draft(draft, window, cx));
                }
                self.views.insert(sid.clone(), view);
                self.send(ToService::Attach { sid: sid.clone(), from: 1 });
            }
            if let Some(view) = self.views.get(&sid).cloned() {
                view.update(cx, |v, _| v.set_place(self.place(v.cwd())));
                return div().size_full().child(view).into_any_element();
            }
        }
        // no session yet: the service is starting, every session was closed, or the list with the one just
        // opened hasn't come
        let fonts = fonts(cx);
        let (line, can_open) = match &self.conn {
            Conn::Connecting => (format!("Connecting to the agent service ({})…", self.host), false),
            Conn::Down(why) => (format!("The agent service ({}) can't be reached: {why}. Trying again…", self.host), false),
            Conn::Up if self.asked_new || !self.listed || self.selected.is_some() => ("Opening a session…".to_string(), false),
            Conn::Up => ("No session open.".to_string(), true),
        };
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
            .when(can_open, |d| {
                d.child(
                    div()
                        .id("open-first")
                        .h(px(30.))
                        .px(px(12.))
                        .flex()
                        .items_center()
                        .rounded(px(5.))
                        .bg(ca(ACCENT, 0.12))
                        .border_1()
                        .border_color(ca(ACCENT, 0.6))
                        .text_size(px(13.))
                        .text_color(c(ACCENT))
                        .cursor_pointer()
                        .child("New session")
                        .on_click(cx.listener(|h, _: &gpui::ClickEvent, _, cx| h.new_session(cx))),
                )
            })
            .into_any_element()
    }
}

// ---------------------------------------------------------------------------------------------- the connection

/// One connection to the service, on its own thread: Up with the sender of lines to it, every message, then
/// Down when it ends.
fn connection(target: Target, events: async_channel::Sender<Incoming>) {
    let ssh_said = Arc::new(std::sync::Mutex::new(String::new()));
    let (reader, writer, child): (Box<dyn Read + Send>, Box<dyn Write + Send>, Option<Child>) = match open(&target, ssh_said.clone()) {
        Ok(t) => t,
        Err(e) => {
            let _ = events.send_blocking(Incoming::Down(e));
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
    if let Some(mut child) = child {
        let _ = child.kill();
        let _ = child.wait();
        // ssh's own last word says more ("Connection timed out", "agent-client: not found")
        let said = ssh_said.lock().map(|s| s.clone()).unwrap_or_default();
        if !said.is_empty() {
            why = said;
        }
    }
    let _ = events.send_blocking(Incoming::Down(why));
}

type Transport = (Box<dyn Read + Send>, Box<dyn Write + Send>, Option<Child>);

fn open(target: &Target, ssh_said: Arc<std::sync::Mutex<String>>) -> Result<Transport, String> {
    match target {
        Target::Local => {
            let s = crate::daemon::connect().map_err(|e| e.to_string())?;
            let r = s.try_clone().map_err(|e| e.to_string())?;
            Ok((Box::new(r), Box::new(s), None))
        }
        Target::Remote(prefix) => {
            let bin = std::env::var("AGENT_CLIENT_REMOTE").unwrap_or_else(|_| "\"$HOME/.local/bin/agent-client\"".into());
            let mut child = Command::new(&prefix[0])
                // a dead link is noticed within ~45 s, not at the next keypress
                .args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=10", "-o", "ServerAliveInterval=15", "-o", "ServerAliveCountMax=3"])
                .args(&prefix[1..])
                .arg(format!("exec {bin} attach"))
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|e| format!("{}: {e}", prefix[0]))?;
            let stdout = child.stdout.take().ok_or("no stdout")?;
            let stdin = child.stdin.take().ok_or("no stdin")?;
            // ssh's own complaints (host down, no agent-client there): to our stderr, the last one kept
            if let Some(err) = child.stderr.take() {
                std::thread::spawn(move || {
                    for l in BufReader::new(err).lines().map_while(Result::ok) {
                        eprintln!("agent-client: ssh: {l}");
                        if let Ok(mut s) = ssh_said.lock() {
                            *s = l.trim().trim_start_matches("ssh: ").to_string();
                        }
                    }
                });
            }
            Ok((Box::new(stdout), Box::new(stdin), Some(child)))
        }
    }
}
