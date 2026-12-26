//! The other machines a service reaches (plan phase 2). To a service, another machine's service is one more
//! adapter: it runs `PREFIX agent-client attach` (`ssh -T hp` by default), says Hello, and passes that service's
//! sessions on as its own, each `sid` written `MACHINE/sid`, so the window talks only to the service on its own
//! machine and knows no ssh.
//!
//! - The machines: `machines.toml` beside `agents.toml` (`[[machine]] name = "hp"`, `command = ["ssh", "-T",
//!   "hp"]` by default), and any a window asks for (`ToService::Machine`, its `--host`). A prefix such as
//!   `env AGENT_CLIENT_DIR=/tmp/x` reaches a second service on this machine (tests): then this binary runs.
//! - The link is made again 2 s after it drops (ssh notices a dead one within ~45 s); its state goes to the
//!   windows (`FromService::Machines`).
//! - A session there is mirrored here, in memory (`daemon::Remote`): attached there the first time a window
//!   attaches to it, then kept attached, from the last seq it has after the link comes back. Its log keeps that
//!   service's seqs (`Log::mirror`), so the traffic panel's lines (asked of that service) fit the window's view.
//!   That service resetting it (its log was folded past where the link dropped) resets it here, and the windows
//!   on it attach again from 1.
//! - Everything else a window says of such a session goes to that service under its own sid; its answers that
//!   aren't a session's events (`Opened`, `Folders`, `Listing`, the traffic) come back to the window that asked.

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use serde::Deserialize;

use crate::acp::Event;
use crate::daemon::{Inner, Remote, Service, Session};
use crate::log::{FOLD_AT, Log};
use crate::proto::{FromService, Link as State, MachineInfo, SessionInfo, ToService, VERSION};

/// A link down is made again after this.
const RETRY: Duration = Duration::from_secs(2);

/// One machine this service reaches.
pub struct Link {
    pub info: MachineInfo,
    /// lines to its service, while the link is up
    tx: Option<mpsc::Sender<String>>,
    /// the connections whose `New` it hasn't answered yet, in order (it answers in order)
    opening: VecDeque<u64>,
    /// the connections waiting for folder suggestions, with the input asked
    /// and the machine there they asked about (empty: its own)
    folders: Vec<(u64, String, String)>,
    /// the connections waiting for a folder's listing, with the folder
    listings: Vec<(u64, String)>,
    /// traffic panels being filled, by its sid
    traffic: HashMap<String, Traffic>,
    /// the connections waiting for an agent's past sessions there or for one deleted (v8), with the machine
    /// asked of that service (empty: its own) and what
    asks: Vec<(u64, String, Ask)>,
    /// its session list came since the link came up: the windows got the list with its sessions in it
    listed: bool,
}

/// A session's traffic asked of the service there: its lines up to `upto` go to `to`, not to the mirror.
#[derive(Default)]
struct Traffic {
    /// None until that service says how far its lines go
    upto: Option<u64>,
    to: Vec<u64>,
    /// asked while these lines were coming: asked again after them
    next: Vec<u64>,
}

impl Link {
    fn new(name: &str, command: Vec<String>) -> Link {
        let command = if command.is_empty() { vec!["ssh".into(), "-T".into(), name.into()] } else { command };
        Link {
            info: MachineInfo { name: name.into(), command, ..Default::default() },
            tx: None,
            opening: VecDeque::new(),
            folders: vec![],
            listings: vec![],
            traffic: HashMap::new(),
            asks: vec![],
            listed: false,
        }
    }

    /// Sends a message to its service; false when the link is down.
    fn send(&self, msg: &ToService) -> bool {
        self.tx.as_ref().is_some_and(|tx| tx.send(serde_json::to_string(msg).unwrap_or_default()).is_ok())
    }
}

/// This machine's name, as windows and other services show it: `AGENT_CLIENT_NAME`, else the host name up to
/// its first dot.
pub fn own_name() -> String {
    if let Ok(n) = std::env::var("AGENT_CLIENT_NAME")
        && !n.trim().is_empty()
    {
        return n.trim().to_string();
    }
    let mut buf = [0u8; 256];
    // SAFETY: the buffer is as long as said, and gethostname writes at most that much
    let ok = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } == 0;
    let name = if ok { String::from_utf8_lossy(&buf[..buf.iter().position(|b| *b == 0).unwrap_or(buf.len())]).into_owned() } else { String::new() };
    match name.split('.').next().unwrap_or("").trim() {
        "" => "local".into(),
        n => n.to_string(),
    }
}

/// `machines.toml`, beside `agents.toml`.
fn config_path() -> PathBuf {
    crate::agents::config_path().with_file_name("machines.toml")
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    machine: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    name: String,
    #[serde(default)]
    command: Vec<String>,
}

/// The machines `machines.toml` lists, with what went wrong reading it.
pub fn configured() -> (Vec<(String, Vec<String>)>, String) {
    let path = config_path();
    let Ok(text) = std::fs::read_to_string(&path) else { return (vec![], String::new()) };
    match parse(&text) {
        Ok(list) => (list, String::new()),
        Err(e) => (vec![], format!("{}: {e}", path.display())),
    }
}

fn parse(text: &str) -> Result<Vec<(String, Vec<String>)>, String> {
    let file: File = toml::from_str(text).map_err(|e| e.message().to_string())?;
    let mut out = vec![];
    for m in file.machine {
        if !plain_name(&m.name) {
            return Err(format!("\"{}\" can't name a machine: letters, digits, '.', '-', '_' only", m.name));
        }
        out.push((m.name, m.command));
    }
    Ok(out)
}

/// A machine's name is the `MACHINE` of `MACHINE/sid`: no '/', nothing a shell or a path reads.
pub fn plain_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64 && !name.starts_with('-') && name.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

/// A machine's name from the host an ssh prefix names (`me@box.tail.ts.net` → `box.tail.ts.net`): what a name
/// can't hold becomes '-'.
pub fn name_of(host: &str) -> String {
    let host = host.rsplit('@').next().unwrap_or(host);
    let name: String = host.chars().map(|c| if c.is_ascii_alphanumeric() || "._-".contains(c) { c } else { '-' }).take(64).collect();
    name.trim_start_matches('-').to_string()
}

/// The machine a window's `--host` names, as the services call it: `name_of` the host, and empty (this machine's
/// own) when that is this machine (`own`): `ensure` reaches no machine by that name, so the window would wait for it.
pub fn window_machine(host: &str, own: &str) -> String {
    let name = name_of(host);
    if name == own { String::new() } else { name }
}

/// The machines reached are asked for their load while a client here wants it (`daemon::want_stats`).
pub fn want_stats(g: &Inner) {
    for l in g.machines.values().filter(|l| l.info.state == State::Up && l.info.version >= 7) {
        l.send(&ToService::Stats { on: g.stats_wanted });
    }
}

/// The machine of a `MACHINE/sid` this service passes on, and the sid there.
pub fn split(sid: &str) -> Option<(&str, &str)> {
    sid.split_once('/')
}

/// The command that reaches the service there: an ssh prefix runs the agent-client installed there (in
/// `~/.local/bin`, or `AGENT_CLIENT_REMOTE`), with options that notice a dead link; any other prefix runs this
/// binary after it.
fn attach_command(prefix: &[String]) -> Vec<String> {
    let ssh = prefix.first().and_then(|p| std::path::Path::new(p).file_name()).is_some_and(|n| n == "ssh");
    if ssh {
        let bin = std::env::var("AGENT_CLIENT_REMOTE").unwrap_or_else(|_| "\"$HOME/.local/bin/agent-client\"".into());
        let mut c = vec![prefix[0].clone()];
        for o in ["BatchMode=yes", "ConnectTimeout=10", "ServerAliveInterval=15", "ServerAliveCountMax=3"] {
            c.extend(["-o".to_string(), o.to_string()]);
        }
        c.extend(prefix[1..].iter().cloned());
        c.push(format!("exec {bin} attach"));
        return c;
    }
    let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_else(|_| "agent-client".into());
    prefix.iter().cloned().chain([exe, "attach".into()]).collect()
}

/// The machine `name`, reached from now on if it isn't yet: `command` its prefix (none: `ssh -T NAME`).
pub fn ensure(service: &Service, g: &mut Inner, name: &str, command: Vec<String>) {
    if name.is_empty() || name == g.name || !plain_name(name) {
        return;
    }
    match g.machines.get_mut(name) {
        // a window's prefix for a machine that is down replaces the one that fails
        Some(l) if !command.is_empty() && l.info.command != command && l.info.state == State::Down => l.info.command = command,
        Some(_) => {}
        None => {
            g.machines.insert(name.to_string(), Link::new(name, command));
            let (service, name) = (service.clone(), name.to_string());
            std::thread::Builder::new().name(format!("machine {name}")).spawn(move || run(service, name)).expect("machine thread");
        }
    }
    broadcast(g);
}

/// The machines as windows see them.
pub fn infos(g: &Inner) -> Vec<MachineInfo> {
    g.machines.values().map(|l| l.info.clone()).collect()
}

fn broadcast(g: &Inner) {
    let line: Arc<str> = serde_json::to_string(&FromService::Machines { list: infos(g) }).unwrap_or_default().into();
    for c in g.clients.values().filter(|c| c.version >= 6) {
        let _ = c.tx.send(line.clone());
    }
}

/// The link to `name`, made and made again while the machine is configured.
fn run(service: Service, name: String) {
    loop {
        let Some((command, state)) = service.lock().machines.get(&name).map(|l| (l.info.command.clone(), l.info.state)) else { return };
        // a link that is down stays shown down while it is tried again, until it is up
        if state != State::Down {
            set_state(&service, &name, State::Connecting, "");
        }
        let said = Arc::new(Mutex::new(String::new()));
        let why = match spawn(&attach_command(&command), said.clone()) {
            Err(e) => e,
            Ok((mut child, stdout, stdin)) => {
                let (tx, rx) = mpsc::channel::<String>();
                std::thread::spawn(move || {
                    let mut w = stdin;
                    while let Ok(l) = rx.recv() {
                        if w.write_all(l.as_bytes()).and_then(|_| w.write_all(b"\n")).and_then(|_| w.flush()).is_err() {
                            break;
                        }
                    }
                });
                let _ = tx.send(serde_json::to_string(&ToService::Hello { version: VERSION }).unwrap_or_default());
                if let Some(l) = service.lock().machines.get_mut(&name) {
                    l.tx = Some(tx);
                }
                let mut why = "the link closed".to_string();
                for l in BufReader::new(stdout).lines() {
                    let l = match l {
                        Ok(l) => l,
                        Err(e) => {
                            why = e.to_string();
                            break;
                        }
                    };
                    // a line of another build that doesn't parse is skipped
                    if let Ok(msg) = serde_json::from_str::<FromService>(&l) {
                        from_there(&mut service.lock(), &name, msg);
                    }
                }
                let _ = child.kill();
                let _ = child.wait();
                // ssh's own last word says more ("Connection timed out", "agent-client: not found")
                let said = said.lock().map(|s| s.clone()).unwrap_or_default();
                if said.is_empty() { why } else { said }
            }
        };
        down(&service, &name, &why);
        std::thread::sleep(RETRY);
    }
}

type Spawned = (Child, std::process::ChildStdout, std::process::ChildStdin);

fn spawn(command: &[String], said: Arc<Mutex<String>>) -> Result<Spawned, String> {
    let mut child = Command::new(&command[0])
        .args(&command[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{}: {e}", command[0]))?;
    let stdout = child.stdout.take().ok_or("no stdout")?;
    let stdin = child.stdin.take().ok_or("no stdin")?;
    // its complaints (host down, no agent-client there): the last one says why the link went (logged when it
    // changes, `down`)
    if let Some(err) = child.stderr.take() {
        std::thread::spawn(move || {
            for l in BufReader::new(err).lines().map_while(Result::ok) {
                if let Ok(mut s) = said.lock() {
                    *s = l.trim().trim_start_matches("ssh: ").to_string();
                }
            }
        });
    }
    Ok((child, stdout, stdin))
}

fn set_state(service: &Service, name: &str, state: State, why: &str) {
    let mut g = service.lock();
    if let Some(l) = g.machines.get_mut(name) {
        l.info.state = state;
        l.info.why = why.to_string();
    }
    broadcast(&g);
}

/// The link went: what waited for an answer from there gets one now.
fn down(service: &Service, name: &str, why: &str) {
    down_in(&mut service.lock(), name, why);
}

fn down_in(g: &mut Inner, name: &str, why: &str) {
    let Some(l) = g.machines.get_mut(name) else { return };
    l.tx = None;
    // said once, not at every try
    let news = l.info.state != State::Down || l.info.why != why;
    l.info.state = State::Down;
    l.info.why = why.to_string();
    let (opening, folders, listings) = (std::mem::take(&mut l.opening), std::mem::take(&mut l.folders), std::mem::take(&mut l.listings));
    let traffic: Vec<(String, Traffic)> = l.traffic.drain().collect();
    let asks = std::mem::take(&mut l.asks);
    if news {
        crate::daemon::log(&format!("machine {name}: down ({why})"));
    }
    for c in opening {
        g.send(c, &FromService::Err { msg: format!("{name} can't be reached ({why}): {}", crate::proto::NOT_OPENED) });
    }
    for (c, input, rest) in folders {
        g.send(c, &FromService::Folders { input, list: vec![], dir: false, machine: under(name, &rest) });
    }
    for (c, dir) in listings {
        g.send(c, &FromService::Listing { machine: name.into(), dir, folder: None });
    }
    for (sid, t) in traffic {
        for c in t.to.into_iter().chain(t.next) {
            g.send(c, &FromService::TrafficEnd { sid: format!("{name}/{sid}") });
        }
    }
    for (c, rest, ask) in asks {
        g.send(c, &ask.failed(&under(name, &rest), format!("{name} can't be reached ({why})")));
    }
    // its sessions here stay as last heard (Running, Waiting) though nothing more will come from them: they read
    // closed, "{name} can't be reached", until the link's next list has them as they are (a window shows them
    // offline, out of the waiting count and of a turn's end notification)
    let prefix = format!("{name}/");
    let mut gone = false;
    for s in g.sessions.values_mut().filter(|s| s.remote.as_ref().is_some_and(|r| r.machine == name) && s.info.sid.starts_with(&prefix)) {
        if s.info.status != crate::proto::Status::Closed {
            s.info.status = crate::proto::Status::Closed;
            s.info.closed = format!("{name} can't be reached");
            gone = true;
        }
    }
    if gone {
        g.broadcast_list();
    }
    if news {
        broadcast(g);
    }
}

/// What the service there said, on the link to `name`.
fn from_there(g: &mut Inner, name: &str, msg: FromService) {
    match msg {
        FromService::Hello { version, agents, name: host, .. } => {
            let mut attach = vec![];
            for r in g.sessions.values().filter_map(|s| s.remote.as_ref()).filter(|r| r.machine == name && r.attached) {
                attach.push(ToService::Attach { sid: r.sid.clone(), from: r.last + 1 });
            }
            let Some(l) = g.machines.get_mut(name) else { return };
            (l.info.version, l.info.agents, l.info.host) = (version, agents, host);
            l.info.state = State::Up;
            l.listed = false;
            l.info.why.clear();
            // a node before v7 knows no Stats
            if g.stats_wanted && version >= 7 {
                attach.push(ToService::Stats { on: true });
            }
            crate::daemon::log(&format!("machine {name}: up, v{version}"));
            // the sessions windows look at catch up from where the link dropped
            for a in attach {
                l.send(&a);
            }
            broadcast(g);
        }
        FromService::Sessions { list } => sessions(g, name, list),
        FromService::Event { sid, seq, at, ev } => event(g, name, sid, seq, at, *ev),
        FromService::Opened { sid } => {
            if let Some(c) = g.machines.get_mut(name).and_then(|l| l.opening.pop_front()) {
                g.send(c, &FromService::Opened { sid: format!("{name}/{sid}") });
            }
        }
        FromService::Reset { sid } => {
            // its log was folded past where this mirror stops: the mirror starts again, and the windows on it
            let mine = format!("{name}/{sid}");
            let Some(s) = g.sessions.get_mut(&mine) else { return };
            s.log = Log::memory();
            let watchers: Vec<u64> = s.watchers.drain().collect();
            if let Some(r) = s.remote.as_mut() {
                r.last = 0;
            }
            if let Some(l) = g.machines.get(name) {
                l.send(&ToService::Attach { sid, from: 1 });
            }
            for c in watchers {
                g.send(c, &FromService::Reset { sid: mine.clone() });
            }
        }
        FromService::Traffic { sid, upto } => {
            let Some(t) = g.machines.get_mut(name).and_then(|l| l.traffic.get_mut(&sid)) else { return };
            t.upto = Some(upto);
            let to = t.to.clone();
            for c in to {
                g.send(c, &FromService::Traffic { sid: format!("{name}/{sid}"), upto });
            }
        }
        FromService::TrafficEnd { sid } => {
            let Some(l) = g.machines.get_mut(name) else { return };
            let Some(t) = l.traffic.remove(&sid) else { return };
            if !t.next.is_empty() {
                l.traffic.insert(sid.clone(), Traffic { upto: None, to: t.next, next: vec![] });
                l.send(&ToService::Traffic { sid: sid.clone() });
            }
            for c in t.to {
                g.send(c, &FromService::TrafficEnd { sid: format!("{name}/{sid}") });
            }
        }
        FromService::Folders { input, list, dir, machine } => {
            let Some(l) = g.machines.get_mut(name) else { return };
            let Some(i) = l.folders.iter().position(|(_, asked, m)| *asked == input && *m == machine) else { return };
            let (c, ..) = l.folders.remove(i);
            g.send(c, &FromService::Folders { input, list, dir, machine: under(name, &machine) });
        }
        FromService::Listing { dir, folder, .. } => {
            let Some(l) = g.machines.get_mut(name) else { return };
            let (to, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut l.listings).into_iter().partition(|(_, d)| *d == dir);
            l.listings = rest;
            for (c, _) in to {
                g.send(c, &FromService::Listing { machine: name.into(), dir: dir.clone(), folder: folder.clone() });
            }
        }
        FromService::PastOf { machine, id, agent, caps, list, error } => {
            let Some(l) = g.machines.get_mut(name) else { return };
            let asked = Ask::Past { id: id.clone(), agent: agent.clone() };
            let (to, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut l.asks).into_iter().partition(|(_, m, a)| *m == machine && *a == asked);
            l.asks = rest;
            let msg = FromService::PastOf { machine: under(name, &machine), id, agent, caps, list, error };
            for (c, ..) in to {
                g.send(c, &msg);
            }
        }
        FromService::DeletedOf { machine, id, agent, session, error } => {
            let Some(l) = g.machines.get_mut(name) else { return };
            let asked = Ask::Delete { id: id.clone(), agent: agent.clone(), session: session.clone() };
            let (to, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut l.asks).into_iter().partition(|(_, m, a)| *m == machine && *a == asked);
            l.asks = rest;
            let msg = FromService::DeletedOf { machine: under(name, &machine), id, agent, session, error };
            for (c, ..) in to {
                g.send(c, &msg);
            }
        }
        FromService::Err { msg } => {
            crate::daemon::log(&format!("machine {name} says: {msg}"));
            // a New it passed on failed there (no Opened will come): its window gets the error, and the queue
            // keeps the others' places
            if msg.contains(crate::proto::NOT_OPENED)
                && let Some(c) = g.machines.get_mut(name).and_then(|l| l.opening.pop_front())
            {
                g.send(c, &FromService::Err { msg: format!("{name}: {msg}") });
            }
        }
        // the machines it reaches itself: not shown here (yet)
        FromService::Machines { .. } => {}
        // a machine's load (its own, or one it reaches): to the clients that want it, under its name here
        FromService::Stats { machine, stats } => {
            let machine = if machine.is_empty() { name.to_string() } else { format!("{name}/{machine}") };
            let line: Arc<str> = serde_json::to_string(&FromService::Stats { machine, stats }).unwrap_or_default().into();
            for c in g.clients.values().filter(|c| c.stats) {
                let _ = c.tx.send(line.clone());
            }
        }
    }
}

/// Its session list: each one mirrored here under `NAME/sid`, those gone from it gone from here.
fn sessions(g: &mut Inner, name: &str, list: Vec<SessionInfo>) {
    let mut changed = false;
    let mut there = std::collections::HashSet::new();
    for mut info in list {
        let sid = info.sid.clone();
        let mine = format!("{name}/{sid}");
        there.insert(mine.clone());
        info.sid = mine.clone();
        info.machine = if info.machine.is_empty() { name.to_string() } else { format!("{name}/{}", info.machine) };
        match g.sessions.get_mut(&mine) {
            Some(s) if s.info == info => {}
            Some(s) => {
                s.info = info;
                changed = true;
            }
            None => {
                let remote = Remote { machine: name.to_string(), sid, attached: false, last: 0 };
                g.sessions.insert(mine, Session::mirror(info, remote));
                changed = true;
            }
        }
    }
    let before = g.sessions.len();
    g.sessions.retain(|sid, s| s.remote.as_ref().is_none_or(|r| r.machine != name) || there.contains(sid));
    // the first list after the link came up goes out even when nothing changed: a window waiting for the
    // machine's sessions learns they are in (none, maybe)
    let first = g.machines.get_mut(name).is_some_and(|l| !std::mem::replace(&mut l.listed, true));
    if changed || first || g.sessions.len() != before {
        g.broadcast_list();
    }
}

/// One of its sessions' events: a traffic panel's line, or the mirror's next line.
fn event(g: &mut Inner, name: &str, sid: String, seq: u64, at: u64, ev: Event) {
    let mine = format!("{name}/{sid}");
    let line: Arc<str> = serde_json::to_string(&FromService::Event { sid: mine.clone(), seq, at, ev: Box::new(ev.clone()) }).unwrap_or_default().into();
    if matches!(ev, Event::Trace(..))
        && let Some(t) = g.machines.get(name).and_then(|l| l.traffic.get(&sid))
        && t.upto.is_some_and(|upto| seq <= upto)
    {
        for c in &t.to {
            if let Some(cl) = g.clients.get(c) {
                let _ = cl.tx.send(line.clone());
            }
        }
        return;
    }
    let Some(s) = g.sessions.get_mut(&mine) else { return };
    let Some(r) = s.remote.as_mut() else { return };
    // the link's replay after it came back repeats nothing, but a Reset's can
    if seq <= r.last {
        return;
    }
    r.last = seq;
    s.log.mirror(seq, line.clone());
    for w in &s.watchers {
        if let Some(c) = g.clients.get(w) {
            let _ = c.tx.send(line.clone());
        }
    }
    if matches!(ev, Event::TurnEnded(_) | Event::Closed(_)) || s.log.tail.len() >= FOLD_AT {
        s.log.fold();
    }
}

/// A window attaches to a session mirrored here: the mirror is attached there the first time. A window that asks
/// from further than 1 of a mirror this service hasn't attached yet (this service restarted) can't be sure of
/// what it has: false, and it is told to start again.
pub fn attach(g: &mut Inner, sid: &str, from: u64) -> bool {
    let Some(s) = g.sessions.get_mut(sid) else { return true };
    let Some(r) = s.remote.as_mut() else { return true };
    if r.attached {
        return true;
    }
    if from > 1 {
        return false;
    }
    r.attached = true;
    let (machine, there) = (r.machine.clone(), r.sid.clone());
    if let Some(l) = g.machines.get(&machine) {
        l.send(&ToService::Attach { sid: there, from: 1 });
    }
    true
}

/// Sends a message about a session mirrored here to the service there, under its sid there; what went wrong
/// otherwise.
pub fn forward(g: &Inner, sid: &str, msg: impl FnOnce(String) -> ToService) -> Result<(), String> {
    let (name, there) = split(sid).ok_or("not a session of another machine")?;
    let l = g.machines.get(name).ok_or_else(|| format!("no machine {name}"))?;
    if !l.send(&msg(there.to_string())) {
        return Err(format!("{name} can't be reached now ({})", if l.info.why.is_empty() { "connecting" } else { &l.info.why }));
    }
    Ok(())
}

/// A `New` for the machine `machine` (`NAME` or `NAME/MACHINE` there): sent there, its `Opened` to `client`.
pub fn open(g: &mut Inner, client: u64, machine: &str, msg: ToService) -> Result<(), String> {
    let (name, rest) = machine.split_once('/').unwrap_or((machine, ""));
    let l = g.machines.get_mut(name).ok_or_else(|| format!("no machine {name}: {}", crate::proto::NOT_OPENED))?;
    let msg = match msg {
        ToService::New { agent, cwd, load, title, id, .. } => ToService::New { agent, cwd, load, title, id, machine: rest.into() },
        other => other,
    };
    if !l.send(&msg) {
        return Err(format!("{name} can't be reached now: {}", crate::proto::NOT_OPENED));
    }
    l.opening.push_back(client);
    Ok(())
}

/// What a window asks of an agent on another machine with none of its sessions open (v8).
#[derive(Clone, Debug, PartialEq)]
pub enum Ask {
    /// its past sessions (`ToService::PastOf`)
    Past { id: String, agent: Vec<String> },
    /// one of them deleted (`ToService::DeletePastOf`)
    Delete { id: String, agent: Vec<String>, session: String },
}

impl Ask {
    fn message(&self, machine: &str) -> ToService {
        match self.clone() {
            Ask::Past { id, agent } => ToService::PastOf { machine: machine.into(), id, agent },
            Ask::Delete { id, agent, session } => ToService::DeletePastOf { machine: machine.into(), id, agent, session },
        }
    }

    /// Its answer when it can't be asked there: `why`.
    fn failed(&self, machine: &str, why: String) -> FromService {
        match self.clone() {
            Ask::Past { id, agent } => FromService::PastOf { machine: machine.into(), id, agent, caps: Default::default(), list: vec![], error: why },
            Ask::Delete { id, agent, session } => FromService::DeletedOf { machine: machine.into(), id, agent, session, error: why },
        }
    }
}

/// A machine that service names (empty: its own) as named here, through the link to `name`.
fn under(name: &str, machine: &str) -> String {
    if machine.is_empty() { name.to_string() } else { format!("{name}/{machine}") }
}

/// An agent's past sessions on `machine`, or one deleted there, with none of its sessions open: asked of the
/// service there, answered to `client`. A service there before v8 can't.
pub fn ask(g: &mut Inner, client: u64, machine: &str, ask: Ask) {
    let (name, rest) = machine.split_once('/').unwrap_or((machine, ""));
    let why = match g.machines.get_mut(name) {
        None => format!("{name} isn't one of the machines reached"),
        Some(l) if l.info.state == State::Up && l.info.version < 8 => format!("{name}'s agent service is an older build: open a session there first"),
        Some(l) => {
            // one ask there for every window waiting on the same thing
            let asked = l.asks.iter().any(|(_, m, a)| m == rest && *a == ask);
            if asked || l.send(&ask.message(rest)) {
                l.asks.push((client, rest.to_string(), ask));
                return;
            }
            format!("{name} can't be reached now")
        }
    };
    g.send(client, &ask.failed(machine, why));
}

/// Folder suggestions from `machine`, answered to `client`.
pub fn folders(g: &mut Inner, client: u64, machine: &str, input: String, recent: Vec<String>) {
    let (name, rest) = machine.split_once('/').unwrap_or((machine, ""));
    let sent = g.machines.get_mut(name).is_some_and(|l| {
        let ok = l.send(&ToService::Folders { input: input.clone(), recent, machine: rest.into() });
        if ok {
            l.folders.push((client, input.clone(), rest.to_string()));
        }
        ok
    });
    if !sent {
        g.send(client, &FromService::Folders { input, list: vec![], dir: false, machine: machine.into() });
    }
}

/// A folder's listing from `machine`, answered to `client`.
pub fn listing(g: &mut Inner, client: u64, machine: &str, dir: String) {
    let (name, rest) = machine.split_once('/').unwrap_or((machine, ""));
    let sent = g.machines.get_mut(name).is_some_and(|l| {
        // one ask there for every window waiting on the same folder
        let asked = l.listings.iter().any(|(_, d)| *d == dir);
        let ok = asked || l.send(&ToService::Listing { machine: rest.into(), dir: dir.clone() });
        if ok {
            l.listings.push((client, dir.clone()));
        }
        ok
    });
    if !sent {
        g.send(client, &FromService::Listing { machine: machine.into(), dir, folder: None });
    }
}

/// The traffic panel's lines of a session mirrored here, asked there; one ask at a time per session.
pub fn traffic(g: &mut Inner, client: u64, sid: &str) {
    let Some((name, there)) = split(sid) else { return };
    let sent = g.machines.get_mut(name).is_some_and(|l| match l.traffic.get_mut(there) {
        Some(t) => {
            t.next.push(client);
            true
        }
        None => {
            let ok = l.send(&ToService::Traffic { sid: there.to_string() });
            if ok {
                l.traffic.insert(there.to_string(), Traffic { upto: None, to: vec![client], next: vec![] });
            }
            ok
        }
    });
    if !sent {
        g.send(client, &FromService::TrafficEnd { sid: sid.to_string() });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::Status;

    #[test]
    fn machines_toml_names_them_plainly() {
        let list = parse("[[machine]]\nname = \"hp\"\n\n[[machine]]\nname = \"box\"\ncommand = [\"ssh\", \"-p\", \"2222\", \"me@box\"]\n").unwrap();
        assert_eq!(list, [("hp".to_string(), vec![]), ("box".to_string(), vec!["ssh".into(), "-p".into(), "2222".into(), "me@box".into()])]);
        assert!(parse("[[machine]]\nname = \"a/b\"\n").is_err());
        assert!(parse("[[machine]]\nname = \"hp\"\nhost = \"x\"\n").is_err());
    }

    #[test]
    fn ssh_reaches_the_agent_client_there_and_other_prefixes_this_one() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let c = attach_command(&v(&["ssh", "-T", "hp"]));
        assert_eq!(c.first().map(String::as_str), Some("ssh"));
        assert!(c.contains(&"ServerAliveInterval=15".to_string()));
        assert_eq!(&c[c.len() - 3..], &v(&["-T", "hp", "exec \"$HOME/.local/bin/agent-client\" attach"]));
        let c = attach_command(&v(&["env", "AGENT_CLIENT_DIR=/tmp/x"]));
        assert_eq!(&c[..2], &v(&["env", "AGENT_CLIENT_DIR=/tmp/x"]));
        assert_eq!(c.last().map(String::as_str), Some("attach"));
    }

    /// A service with two windows, and the link to "hp" up at `version`: what is sent there comes out of the
    /// receiver.
    fn reached(version: u32) -> (Inner, [mpsc::Receiver<Arc<str>>; 2], mpsc::Receiver<String>) {
        let mut g = Inner::default();
        let (c1, r1) = mpsc::channel();
        let (c2, r2) = mpsc::channel();
        g.clients.insert(1, crate::daemon::Client { tx: c1, version: VERSION, stats: false });
        g.clients.insert(2, crate::daemon::Client { tx: c2, version: VERSION, stats: false });
        let mut l = Link::new("hp", vec![]);
        let (there, sent) = mpsc::channel();
        l.tx = Some(there);
        l.info.state = State::Up;
        l.info.version = version;
        g.machines.insert("hp".into(), l);
        (g, [r1, r2], sent)
    }

    fn got(r: &mpsc::Receiver<Arc<str>>) -> FromService {
        serde_json::from_str(&r.try_recv().expect("an answer")).expect("a message")
    }

    #[test]
    fn history_is_asked_there_once_and_answered_to_each_window() {
        let (mut g, [r1, r2], sent) = reached(8);
        let past = Ask::Past { id: "hermes".into(), agent: vec![] };
        ask(&mut g, 1, "hp", past.clone());
        ask(&mut g, 2, "hp", past);
        let asked: Vec<String> = sent.try_iter().collect();
        assert_eq!(asked.len(), 1, "{asked:?}");
        assert!(matches!(serde_json::from_str(&asked[0]).unwrap(), ToService::PastOf { machine, id, .. } if machine.is_empty() && id == "hermes"));
        let list = vec![crate::acp::PastSession { id: "local-1".into(), ..Default::default() }];
        from_there(&mut g, "hp", FromService::PastOf { machine: String::new(), id: "hermes".into(), agent: vec![], caps: Default::default(), list, error: String::new() });
        for r in [&r1, &r2] {
            assert!(matches!(got(r), FromService::PastOf { machine, list, .. } if machine == "hp" && list.len() == 1));
        }
        assert!(g.machines["hp"].asks.is_empty());
        // a deletion there, answered under the machine's name here
        ask(&mut g, 1, "hp", Ask::Delete { id: "hermes".into(), agent: vec![], session: "local-1".into() });
        assert_eq!(sent.try_iter().count(), 1);
        from_there(&mut g, "hp", FromService::DeletedOf { machine: String::new(), id: "hermes".into(), agent: vec![], session: "local-1".into(), error: String::new() });
        assert!(matches!(got(&r1), FromService::DeletedOf { machine, session, error, .. } if machine == "hp" && session == "local-1" && error.is_empty()));
        assert!(r2.try_recv().is_err());
    }

    #[test]
    fn history_asks_that_cant_go_there_are_answered_at_once() {
        // a service there before v8 doesn't know them
        let (mut g, [r1, _], sent) = reached(7);
        ask(&mut g, 1, "hp", Ask::Past { id: "hermes".into(), agent: vec![] });
        assert!(matches!(got(&r1), FromService::PastOf { machine, error, .. } if machine == "hp" && error.contains("older build")));
        assert_eq!(sent.try_iter().count(), 0);
        // a machine not reached, and a link down
        ask(&mut g, 1, "box", Ask::Past { id: "hermes".into(), agent: vec![] });
        assert!(matches!(got(&r1), FromService::PastOf { error, .. } if error.contains("isn't one of the machines")));
        let (mut g, [r1, _], _) = reached(8);
        g.machines.get_mut("hp").unwrap().tx = None;
        ask(&mut g, 1, "hp", Ask::Delete { id: "hermes".into(), agent: vec![], session: "x".into() });
        assert!(matches!(got(&r1), FromService::DeletedOf { error, .. } if error.contains("can't be reached")));
    }

    /// The link lost: its sessions mirrored here stop reading Running or Waiting (nothing more will come from
    /// them), every window is told; the next list from there has them as they are.
    #[test]
    fn a_lost_link_closes_its_mirrors_until_the_next_list() {
        let (mut g, [r1, _], _) = reached(9);
        let info = |sid: &str, status| SessionInfo { sid: sid.into(), status, ..Default::default() };
        sessions(&mut g, "hp", vec![info("a", Status::Running), info("b", Status::Waiting), info("c", Status::Ready)]);
        while r1.try_recv().is_ok() {}
        down_in(&mut g, "hp", "Timeout, server hp not responding.");
        let status = |g: &Inner, sid: &str| (g.sessions[sid].info.status, g.sessions[sid].info.closed.clone());
        for sid in ["hp/a", "hp/b", "hp/c"] {
            assert_eq!(status(&g, sid), (Status::Closed, "hp can't be reached".to_string()), "{sid}");
        }
        let lists: Vec<FromService> = r1.try_iter().map(|l| serde_json::from_str(&l).unwrap()).collect();
        assert!(lists.iter().any(|m| matches!(m, FromService::Sessions { list } if list.iter().all(|s| s.status == Status::Closed))), "{lists:?}");
        // back: as it says they are
        sessions(&mut g, "hp", vec![info("a", Status::Ready), info("b", Status::Waiting)]);
        assert_eq!(status(&g, "hp/a").0, Status::Ready);
        assert_eq!(status(&g, "hp/b").0, Status::Waiting);
        assert!(!g.sessions.contains_key("hp/c"));
    }

    #[test]
    fn a_host_names_its_machine() {
        assert_eq!(name_of("hp"), "hp");
        assert_eq!(name_of("datnt@cachyos-datnt-ikame.tail78b5e2.ts.net"), "cachyos-datnt-ikame.tail78b5e2.ts.net");
        assert!(plain_name(&name_of("me@[::1]")));
    }

    #[test]
    fn the_window_machine_is_the_name_the_services_know() {
        assert_eq!(window_machine("box", "box"), "", "this machine: the service's own");
        assert_eq!(window_machine("me@box", "box"), "");
        assert_eq!(window_machine("me@hp", "box"), "hp");
        assert_eq!(window_machine("hp:22", "box"), "hp-22");
        assert_eq!(window_machine("", "box"), "");
    }

    fn new_on(machine: &str) -> ToService {
        ToService::New { agent: vec![], cwd: String::new(), load: String::new(), title: String::new(), id: String::new(), machine: machine.into() }
    }

    #[test]
    fn every_error_of_a_new_carries_the_mark() {
        let mut g = Inner::default();
        let e = open(&mut g, 1, "nobody", new_on("nobody")).unwrap_err();
        assert!(e.contains(crate::proto::NOT_OPENED), "{e}");
        let (mut g, ..) = reached(8);
        g.machines.get_mut("hp").unwrap().tx = None;
        let e = open(&mut g, 1, "hp", new_on("hp")).unwrap_err();
        assert!(e.contains(crate::proto::NOT_OPENED), "{e}");
    }

    #[test]
    fn a_new_refused_there_is_answered_to_its_window_and_leaves_the_queue() {
        let (mut g, [r1, r2], sent) = reached(8);
        open(&mut g, 1, "hp", new_on("hp")).unwrap();
        open(&mut g, 2, "hp", new_on("hp")).unwrap();
        assert_eq!(sent.try_iter().count(), 2);
        from_there(&mut g, "hp", FromService::Err { msg: format!("box can't be reached now: {}", crate::proto::NOT_OPENED) });
        assert!(matches!(got(&r1), FromService::Err { msg } if msg.contains(crate::proto::NOT_OPENED)));
        assert!(r2.try_recv().is_err());
        // the second one's Opened is the second window's
        from_there(&mut g, "hp", FromService::Opened { sid: "7".into() });
        assert!(matches!(got(&r2), FromService::Opened { sid } if sid == "hp/7"));
        // an error that isn't a New's takes nobody off the queue
        open(&mut g, 1, "hp", new_on("hp")).unwrap();
        from_there(&mut g, "hp", FromService::Err { msg: "no session x".into() });
        assert_eq!(g.machines["hp"].opening.len(), 1);
        assert!(r1.try_recv().is_err());
    }

    #[test]
    fn folders_of_a_nested_machine_come_back_under_its_whole_name() {
        let (mut g, [r1, _], sent) = reached(8);
        folders(&mut g, 1, "hp/box", "~/a".into(), vec![]);
        assert_eq!(sent.try_iter().count(), 1);
        from_there(&mut g, "hp", FromService::Folders { input: "~/a".into(), list: vec![], dir: true, machine: "box".into() });
        assert!(matches!(got(&r1), FromService::Folders { machine, dir: true, .. } if machine == "hp/box"));
    }

    #[test]
    fn a_sid_of_another_machine_splits_at_its_first_slash() {
        assert_eq!(split("hp/19a-1"), Some(("hp", "19a-1")));
        assert_eq!(split("hp/desk/19a-1"), Some(("hp", "desk/19a-1")));
        assert_eq!(split("19a-1"), None);
    }
}
