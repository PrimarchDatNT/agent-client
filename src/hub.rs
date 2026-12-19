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

use crate::icons::Folder;
use crate::proto::{FromService, SessionInfo, Status, ToService, VERSION};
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
    /// the agent command of new sessions, as the service's machine runs it
    agent: Vec<String>,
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
    /// the agent's sessions as it last listed them (ACP `session/list`, logged in a session as `Event::Past`;
    /// None until then), why it couldn't, a list asked for and not come yet, and when it was asked for
    pub past: Option<Vec<crate::acp::PastSession>>,
    pub past_error: String,
    pub past_pending: bool,
    past_asked: Option<std::time::Instant>,
    /// HISTORY sessions being deleted (their ids), `hermes sessions delete` still running for them
    pub deleting: std::collections::HashSet<String>,
    /// the tree's HISTORY section folded, and showing all its rows rather than the latest few
    pub history_folded: bool,
    pub history_all: bool,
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
            past: None,
            past_error: String::new(),
            past_pending: false,
            past_asked: None,
            deleting: Default::default(),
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
            past: None,
            past_error: String::new(),
            past_pending: false,
            past_asked: None,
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

    /// A new session, in the selected one's folder.
    pub fn new_session(&mut self, cx: &mut Context<Self>) {
        let cwd = self.selected.as_ref().and_then(|s| self.sessions.iter().find(|i| &i.sid == s)).map_or(self.cwd.clone(), |i| i.cwd.clone());
        self.asked_new = true;
        self.send(ToService::New { agent: self.agent.clone(), cwd, load: String::new(), title: String::new() });
        cx.notify();
    }

    /// One of the agent's sessions opened again, its history replayed into a new session of the service; the
    /// one open already is selected instead.
    pub fn open_past(&mut self, past: &crate::acp::PastSession, cx: &mut Context<Self>) {
        if let Some(sid) = self.sessions.iter().find(|i| i.acp == past.id && i.status != Status::Closed).map(|i| i.sid.clone()) {
            self.select(&sid, cx);
            return;
        }
        self.asked_new = true;
        self.send(ToService::New { agent: self.agent.clone(), cwd: past.cwd.clone(), load: past.id.clone(), title: past.title.clone() });
        cx.notify();
    }

    /// Deletes one of the agent's past sessions for good, as claude-sessions deletes a recent one: `hermes sessions
    /// delete --yes ID` on the agent's machine (here, or through the agent's ssh as folders are listed), then its
    /// row goes; what went wrong shows in HISTORY. ACP has no way to delete a session, and the service needn't
    /// know: an older service is fine.
    pub fn delete_past(&mut self, past: &crate::acp::PastSession, cx: &mut Context<Self>) {
        let title = if past.title.trim().is_empty() { "Untitled".to_string() } else { past.title.clone() };
        let Some(cli) = crate::daemon::hermes_cli(&self.launch).map(crate::daemon::resolve) else {
            self.past_error = format!("“{title}” wasn't deleted: only Hermes sessions can be deleted from here.");
            cx.notify();
            return;
        };
        // the id goes through a remote shell as it is
        if !safe_id(&past.id) {
            self.past_error = format!("“{title}” wasn't deleted: its id has characters a shell would read ({}).", past.id);
            cx.notify();
            return;
        }
        let id = past.id.clone();
        self.deleting.insert(id.clone());
        cx.notify();
        let run = {
            let id = id.clone();
            cx.background_executor().spawn(async move { crate::daemon::run_cli(&cli, &["sessions", "delete", "--yes", &id]) })
        };
        cx.spawn(async move |this, cx| {
            let result = run.await;
            let _ = this.update(cx, |h, cx| {
                h.deleting.remove(&id);
                match result {
                    Ok(_) => {
                        if let Some(list) = h.past.as_mut() {
                            list.retain(|p| p.id != id);
                        }
                    }
                    Err(e) => h.past_error = format!("“{title}” wasn't deleted: {e}"),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Asks for the agent's sessions through session `sid`: at most every 30 s unless `force`d.
    pub fn want_past(&mut self, sid: &str, force: bool) {
        const EVERY: Duration = Duration::from_secs(30);
        if self.service_version < 3 || (!force && self.past_asked.is_some_and(|t| t.elapsed() < EVERY)) {
            return;
        }
        self.past_asked = Some(std::time::Instant::now());
        self.past_pending = true;
        self.send(ToService::Past { sid: sid.to_string() });
    }

    pub fn close_session(&self, sid: &str) {
        self.send(ToService::Close { sid: sid.to_string() });
    }

    /// A closed session (its agent gone: the service restarted, the agent exited) opened again with the agent's
    /// history of it (ACP `session/load`), in a new session that takes its place.
    pub fn continue_session(&mut self, sid: &str, cx: &mut Context<Self>) {
        let Some(info) = self.sessions.iter().find(|s| s.sid == sid && !s.acp.is_empty()).cloned() else { return };
        self.asked_new = true;
        self.send(ToService::New { agent: info.agent, cwd: info.cwd, load: info.acp, title: info.title });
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
            Incoming::Msg(FromService::Hello { version, .. }) => self.service_version = version,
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
                    self.send(ToService::New { agent: self.agent.clone(), cwd: self.cwd.clone(), load: String::new(), title: String::new() });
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
                match &*ev {
                    crate::acp::Event::Past { list, error } => {
                        self.past = Some(list.clone());
                        self.past_error = error.clone();
                        self.past_pending = false;
                        for p in list {
                            self.list_folder(&p.cwd, cx);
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

/// An agent session id that passes through a remote shell as it is: letters, digits and `._-` ("local-3bc9…",
/// "20261210_101500_ab12").
fn safe_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 200 && !id.starts_with('-') && id.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_plain_ids_go_to_the_shell() {
        assert!(super::safe_id("local-3bc9121d4977f10e61af5ff6e292eef83090f6fdf3287a0a65be15078465601a"));
        assert!(super::safe_id("20261210_101500_ab12"));
        for bad in ["", "-rf", "a b", "a;rm -rf ~", "$(id)", "x'y"] {
            assert!(!super::safe_id(bad), "{bad}");
        }
    }
}
