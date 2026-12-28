//! The agent service (`agent-client daemon`): a small background process on the agent's machine that holds every
//! session's agent process and its ACP connection, so a session outlives the window that opened it. Closing
//! the window, updating the app or losing the network between the Mac and the HP no longer ends a turn; the
//! next window takes the session back where it is, mid-turn included. It is to the agent what claude-sessions'
//! keeper (`ptyd`) is to a terminal, with one difference: the window doesn't read the agent itself, the service
//! does, and keeps each session's events in a log that windows replay and then follow (see `proto.rs`).
//!
//! - One service per user, started by the first window that needs it (`connect`), detached with `setsid`; a
//!   lock file keeps a second one from starting. Socket `agentd.sock` (0600, in a 0700 folder: `dir()`), its
//!   log `agentd.log` beside it.
//! - `agent-client attach`: stdin and stdout joined to the service's socket, starting the service when none
//!   runs. A window reaches a service on another machine through it: `ssh -T hp agent-client attach`.
//! - The agents it runs (`agents.rs`): those found on its machine and in its `agents.toml`, listed in its Hello.
//!   What a kind has beyond ACP goes through its driver (Hermes: settings, API trace, deleting a session).
//! - A session's agent runs until a window closes the session (or the agent exits). The service is its parent:
//!   the ACP crate kills the agent's process group when the connection ends, and an agent left behind by a
//!   service that died reads EOF on stdin.
//! - The logs are on disk and folded (`log.rs`): a service that ends (killed, the machine restarted) has its
//!   sessions again when it starts, closed, with their history; continuing one opens the agent's session again
//!   (`session/load`). It leaves after a minute with no running session and no window.
//! - It reaches the services of other machines (`machines.rs`) and passes their sessions on as `MACHINE/sid`,
//!   mirrored here; what a window says of one goes there.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use agent_client_protocol::v1::schema::{PermissionOptionId, SessionUpdate};

use crate::acp::{self, Event};
use crate::agents::{self, Kind};
use crate::log::{FOLD_AT, Log, Replay};
use crate::proto::{FromService, SessionInfo, Status, ToService, VERSION, now_ms};

/// With no session and no window for this long, the service leaves.
const IDLE_EXIT: Duration = Duration::from_secs(60);

/// The folder of the socket, the lock and the log: `AGENT_CLIENT_DIR`, else `$XDG_RUNTIME_DIR/agent-client`
/// (Linux), `~/Library/Caches/agent-client` (macOS).
pub fn dir() -> PathBuf {
    if let Some(d) = std::env::var_os("AGENT_CLIENT_DIR") {
        return PathBuf::from(d);
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    if cfg!(target_os = "macos") {
        return home.join("Library/Caches/agent-client");
    }
    match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(d) => PathBuf::from(d).join("agent-client"),
        None => home.join(".cache/agent-client"),
    }
}

/// Where the sessions' logs are kept, as they outlive the service: `AGENT_CLIENT_DIR` when set (a test keeps to
/// its folder), else `~/Library/Application Support/agent-client` (macOS), `$XDG_STATE_HOME/agent-client`
/// (`~/.local/state/agent-client`).
pub fn sessions_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("AGENT_CLIENT_DIR") {
        return PathBuf::from(d).join("sessions");
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let state = if cfg!(target_os = "macos") {
        home.join("Library/Application Support")
    } else {
        std::env::var_os("XDG_STATE_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| home.join(".local/state"))
    };
    state.join("agent-client/sessions")
}

fn socket_path() -> PathBuf {
    dir().join("agentd.sock")
}

/// A connection to this machine's service, started first when none answers.
pub fn connect() -> io::Result<UnixStream> {
    if let Ok(s) = UnixStream::connect(socket_path()) {
        return Ok(s);
    }
    let d = dir();
    fs::create_dir_all(&d)?;
    fs::set_permissions(&d, fs::Permissions::from_mode(0o700))?;
    let log = OpenOptions::new().create(true).append(true).open(d.join("agentd.log"))?;
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.arg("daemon").stdin(Stdio::null()).stdout(log.try_clone()?).stderr(log);
    // a session of its own: the terminal, the window or the ssh connection that started it can go away
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let mut child = cmd.spawn()?;
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(s) = UnixStream::connect(socket_path()) {
            // it forked nothing: reap it in the background when it leaves, so it isn't left a zombie
            std::thread::spawn(move || child.wait());
            return Ok(s);
        }
        if let Ok(Some(status)) = child.try_wait() {
            // another service won the lock between our connect and its start: it is coming up
            if status.success() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
            return Err(io::Error::other(format!("the service exited ({status}); see {}", d.join("agentd.log").display())));
        }
        if Instant::now() > until {
            return Err(io::Error::new(ErrorKind::TimedOut, "the service didn't come up in 10 s"));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// `agent-client attach`: stdin to the service, the service to stdout, until either side closes.
pub fn attach() -> i32 {
    let sock = match connect() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("agent-client attach: {e}");
            return 1;
        }
    };
    let Ok(mut to_service) = sock.try_clone() else { return 1 };
    std::thread::spawn(move || {
        let _ = io::copy(&mut io::stdin().lock(), &mut to_service);
        // the window went (ssh closed): tell the service, then leave
        let _ = to_service.shutdown(std::net::Shutdown::Both);
        std::process::exit(0);
    });
    let mut from_service = sock;
    let mut out = io::stdout().lock();
    let mut buf = [0u8; 64 * 1024];
    loop {
        match from_service.read(&mut buf) {
            Ok(0) | Err(_) => return 0,
            Ok(n) => {
                if out.write_all(&buf[..n]).and_then(|_| out.flush()).is_err() {
                    return 0;
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------- the service

pub(crate) struct Session {
    pub info: SessionInfo,
    /// every event, as the `FromService::Event` line windows get: folded, and on disk (`log.rs`); a mirror's in
    /// memory
    pub log: Log,
    commands: Option<async_channel::Sender<acp::Command>>,
    /// the connections attached to it
    pub watchers: HashSet<u64>,
    /// permission requests not answered yet
    pending: HashSet<u64>,
    /// a session of another machine's service, mirrored here (`machines.rs`)
    pub remote: Option<Remote>,
    /// its running turn as the turn guard counts it (`guard.rs`); a mirror's is kept where it runs
    turn: crate::guard::Turn,
}

/// Where a mirrored session is, and how far its mirror goes.
pub(crate) struct Remote {
    /// the machine (`machines::Link`) and the session's sid there
    pub machine: String,
    pub sid: String,
    /// attached there (a window attached to it since this service started): attached again when the link
    /// comes back
    pub attached: bool,
    /// the last seq mirrored
    pub last: u64,
}

impl Session {
    pub fn mirror(info: SessionInfo, remote: Remote) -> Session {
        Session { info, log: Log::memory(), commands: None, watchers: HashSet::new(), pending: HashSet::new(), remote: Some(remote), turn: Default::default() }
    }
}

/// A connection: its outgoing lines, and the version its Hello said (0 before it).
pub(crate) struct Client {
    pub tx: mpsc::Sender<Arc<str>>,
    pub version: u32,
    /// wants the machines' load (`ToService::Stats`)
    pub stats: bool,
}

#[derive(Default)]
pub(crate) struct Inner {
    pub sessions: BTreeMap<String, Session>,
    pub clients: HashMap<u64, Client>,
    next_client: u64,
    next_session: u64,
    empty_since: Option<Instant>,
    /// the other machines it reaches, by name
    pub machines: BTreeMap<String, crate::machines::Link>,
    /// this machine's name (`machines::own_name`)
    pub name: String,
    /// the sampler of this machine's load (`sysmon.rs`), made when a client first wants it: sampling while set
    stats_on: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// some client wants the load (told to the machines reached, `machines::want_stats`)
    pub stats_wanted: bool,
}

#[derive(Clone, Default)]
pub(crate) struct Service(Arc<Mutex<Inner>>);

impl Service {
    pub fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn line(msg: &FromService) -> Arc<str> {
    serde_json::to_string(msg).unwrap_or_default().into()
}

fn seq_of(line: &str) -> Option<u64> {
    #[derive(serde::Deserialize)]
    struct Seq {
        seq: u64,
    }
    serde_json::from_str::<Seq>(line).ok().map(|s| s.seq)
}

impl Inner {
    fn list(&self) -> Arc<str> {
        line(&FromService::Sessions { list: self.sessions.values().map(|s| s.info.clone()).collect() })
    }

    /// The agents' ids of the sessions open in this service, for `Kind::own_past`.
    fn open_acp(&self) -> HashSet<String> {
        let open = self.sessions.values().filter(|s| s.remote.is_none() && s.info.status != Status::Closed);
        open.map(|s| s.info.acp.clone()).collect()
    }

    pub fn broadcast_list(&self) {
        let l = self.list();
        for c in self.clients.values() {
            let _ = c.tx.send(l.clone());
        }
    }

    pub fn send(&self, client: u64, msg: &FromService) {
        if let Some(c) = self.clients.get(&client) {
            let _ = c.tx.send(line(msg));
        }
    }

    /// Logs an event in its session and sends it to the session's windows; the list goes to every window when
    /// the session's summary changed.
    fn record(&mut self, sid: &str, ev: Event) {
        // a turn that ends (or an agent that goes) with a request still open: the request is over, logged as
        // answered first (a mirror's log is its machine's, which does this itself)
        if matches!(ev, Event::TurnEnded(_) | Event::Closed(_)) && self.sessions.get(sid).is_some_and(|s| s.remote.is_none() && !s.pending.is_empty()) {
            let tx = self.sessions.get(sid).and_then(|s| s.commands.clone());
            self.answer_open(sid, tx.as_ref());
        }
        let Some(s) = self.sessions.get_mut(sid) else { return };
        let before = s.info.clone();
        let at = now_ms();
        // a turn's end folds its streamed pieces (and a session's end all that is left)
        let fold = matches!(ev, Event::TurnEnded(_) | Event::Closed(_));
        let i = &mut s.info;
        i.last = at;
        match &ev {
            Event::Ready { agent, session, list, load, delete } => {
                i.name = agent.clone();
                i.acp = session.clone();
                i.status = Status::Ready;
                i.caps = Some(agents::with_acp(Kind::of(&i.kind).caps(), *list, *load, *delete));
            }
            Event::Prompt(text) => {
                s.turn.begin(crate::guard::limits(), Instant::now());
                i.prompts += 1;
                if i.first_prompt.is_empty() {
                    i.first_prompt = text.chars().take(200).collect();
                }
                i.status = Status::Running;
            }
            Event::Permission { id, .. } => {
                s.pending.insert(*id);
                i.status = Status::Waiting;
            }
            Event::Answered { id, .. } => {
                s.pending.remove(id);
                if s.pending.is_empty() && i.status == Status::Waiting {
                    i.status = Status::Running;
                }
            }
            Event::TurnEnded(_) => {
                s.turn.end();
                s.pending.clear();
                if i.status != Status::Closed {
                    i.status = Status::Ready;
                }
            }
            Event::Api(line) => s.turn.api(line),
            Event::ApiLive => s.turn.trace_live(),
            Event::Closed(why) => {
                s.turn.close();
                i.status = Status::Closed;
                i.closed = why.clone();
                s.commands = None;
            }
            Event::Update(SessionUpdate::SessionInfoUpdate(u)) => {
                if let Some(t) = serde_json::to_value(u).ok().and_then(|v| v.get("title")?.as_str().map(String::from)) {
                    i.title = t;
                }
            }
            _ => {}
        }
        let seq = s.log.next_seq();
        let l = line(&FromService::Event { sid: sid.to_string(), seq, at, ev: Box::new(ev) });
        s.log.push(l.clone());
        for w in &s.watchers {
            if let Some(c) = self.clients.get(w) {
                let _ = c.tx.send(l.clone());
            }
        }
        if fold || s.log.tail.len() >= FOLD_AT {
            s.log.fold();
        }
        // `last` alone changes with every event: the list goes out (and to disk) only when something it shows
        // changed, or with a fold
        let mut after = s.info.clone();
        after.last = before.last;
        if after != before || fold {
            s.log.save_info(&s.info);
        }
        // past a limit of the turn guard: stopped (below)
        let over = if s.remote.is_none() { s.turn.over(Instant::now()) } else { None };
        if after != before {
            self.broadcast_list();
        }
        if let Some(why) = over {
            self.guard_stop(sid, why);
        }
    }

    /// The turn guard stops the session's turn (`guard.rs`): the agent is told to cancel it, the windows why.
    fn guard_stop(&mut self, sid: &str, why: String) {
        if !self.sessions.contains_key(sid) {
            return;
        }
        self.cancel_turn(sid);
        log(&format!("session {sid}: the turn guard stopped the turn: {why}"));
        self.record(sid, Event::Guarded(why));
    }

    /// A turn stopped (Stop, the turn guard): `session/cancel`, then its open permission requests answered
    /// "cancelled", as ACP has a client do (an agent may wait for them to end the turn), each logged as answered:
    /// unanswered, their buttons stayed in every window and the session read Waiting at its next turns.
    fn cancel_turn(&mut self, sid: &str) {
        let Some(tx) = self.sessions.get(sid).and_then(|s| s.commands.clone()) else { return };
        let _ = tx.try_send(acp::Command::Cancel);
        self.answer_open(sid, Some(&tx));
    }

    /// The session's open permission requests logged as answered "cancelled", oldest first, and so answered to
    /// its agent while it runs (`tx`).
    fn answer_open(&mut self, sid: &str, tx: Option<&async_channel::Sender<acp::Command>>) {
        let mut ids: Vec<u64> = self.sessions.get(sid).map(|s| s.pending.iter().copied().collect()).unwrap_or_default();
        ids.sort_unstable();
        for id in ids {
            self.record(sid, Event::Answered { id, label: "cancelled".into() });
            if let Some(tx) = tx {
                let _ = tx.try_send(acp::Command::Permission(id, None));
            }
        }
    }

    /// The turns run past their minutes (the guard's other limits are checked as the events come).
    fn guard_tick(&mut self) {
        let now = Instant::now();
        let over: Vec<(String, String)> = self.sessions.iter_mut().filter(|(_, s)| s.remote.is_none()).filter_map(|(sid, s)| s.turn.over(now).map(|why| (sid.clone(), why))).collect();
        for (sid, why) in over {
            self.guard_stop(&sid, why);
        }
    }
}

/// `agent-client daemon`: runs the service until it has been idle for `IDLE_EXIT`.
pub fn run() -> i32 {
    let d = dir();
    if let Err(e) = fs::create_dir_all(&d).and_then(|_| fs::set_permissions(&d, fs::Permissions::from_mode(0o700))) {
        eprintln!("agentd: {}: {e}", d.display());
        return 1;
    }
    let lock = match File::create(d.join("agentd.lock")) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("agentd: lock: {e}");
            return 1;
        }
    };
    if lock.try_lock().is_err() {
        // one runs already: the window that started us connects to it
        return 0;
    }
    let path = socket_path();
    let _ = fs::remove_file(&path);
    let listener = match UnixListener::bind(&path) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("agentd: {}: {e}", path.display());
            return 1;
        }
    };
    let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
    log(&format!("started, pid {}, socket {}", std::process::id(), path.display()));
    let service = Service::default();
    {
        let mut g = service.lock();
        g.empty_since = Some(Instant::now());
        g.name = crate::machines::own_name();
        let (machines, error) = crate::machines::configured();
        if !error.is_empty() {
            log(&error);
        }
        for (name, command) in machines {
            crate::machines::ensure(&service, &mut g, &name, command);
        }
    }
    let sessions = sessions_dir();
    // the user's conversations: theirs only
    let _ = fs::create_dir_all(&sessions).and_then(|_| fs::set_permissions(&sessions, fs::Permissions::from_mode(0o700)));
    restore(&service, &sessions);
    {
        let service = service.clone();
        std::thread::spawn(move || idle_exit(service, path, lock));
    }
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let service = service.clone();
        std::thread::spawn(move || serve(service, stream));
    }
    0
}

pub(crate) fn log(msg: &str) {
    eprintln!("{} agentd: {msg}", now_ms() / 1000);
}

/// The sessions a service before this one left on disk: closed (their agent went with it), their history kept.
fn restore(service: &Service, dir: &Path) {
    let mut g = service.lock();
    let mut n = 0;
    for (mut info, log) in crate::log::load_all(dir) {
        // from a service before agents had kinds: told from the command
        if info.caps.is_none() {
            let kind = Kind::detect(&info.agent);
            (info.kind, info.label, info.caps) = (kind.name().into(), kind.label().into(), Some(kind.caps()));
        }
        let (sid, alive) = (info.sid.clone(), info.status != Status::Closed);
        g.sessions.insert(sid.clone(), Session { info, log, commands: None, watchers: HashSet::new(), pending: HashSet::new(), remote: None, turn: Default::default() });
        if alive {
            g.record(&sid, Event::Closed("the agent service stopped".into()));
        }
        n += 1;
    }
    if n > 0 {
        log(&format!("{n} sessions back from {}", dir.display()));
    }
}

fn idle_exit(service: Service, path: PathBuf, _lock: File) {
    loop {
        std::thread::sleep(Duration::from_secs(5));
        let mut g = service.lock();
        g.guard_tick();
        // closed sessions are only their logs, on disk: they keep nothing running
        if g.sessions.values().any(|s| s.commands.is_some()) || !g.clients.is_empty() {
            g.empty_since = None;
            continue;
        }
        let since = *g.empty_since.get_or_insert_with(Instant::now);
        if since.elapsed() >= IDLE_EXIT {
            log("idle: leaving");
            let _ = fs::remove_file(&path);
            std::process::exit(0);
        }
    }
}

/// One connection: its lines in, its messages out (on a writer thread, so a slow window never holds the lock).
fn serve(service: Service, stream: UnixStream) {
    let Ok(write_half) = stream.try_clone() else { return };
    let (tx, rx) = mpsc::channel::<Arc<str>>();
    let id = {
        let mut g = service.lock();
        g.next_client += 1;
        let id = g.next_client;
        g.clients.insert(id, Client { tx, version: 0, stats: false });
        id
    };
    std::thread::spawn(move || write_lines(write_half, rx));
    for l in BufReader::new(&stream).lines() {
        let Ok(l) = l else { break };
        if l.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<ToService>(&l) {
            Ok(msg) => handle(&service, id, msg),
            Err(e) => service.lock().send(id, &FromService::Err { msg: format!("not understood ({e}): {}", l.chars().take(120).collect::<String>()) }),
        }
    }
    let mut g = service.lock();
    g.clients.remove(&id);
    for s in g.sessions.values_mut() {
        s.watchers.remove(&id);
    }
    want_stats(&service, &mut g);
}

/// The machine's load sampled while a client wants it, and asked of the machines reached.
fn want_stats(service: &Service, g: &mut Inner) {
    let wanted = g.clients.values().any(|c| c.stats);
    if wanted && g.stats_on.is_none() {
        let service = service.clone();
        g.stats_on = Some(crate::sysmon::start(move |stats| {
            let g = service.lock();
            let l = line(&FromService::Stats { machine: String::new(), stats });
            for c in g.clients.values().filter(|c| c.stats) {
                let _ = c.tx.send(l.clone());
            }
        }));
    }
    if let Some(on) = &g.stats_on {
        on.store(wanted, std::sync::atomic::Ordering::Relaxed);
    }
    if wanted != g.stats_wanted {
        g.stats_wanted = wanted;
        crate::machines::want_stats(g);
    }
}

fn write_lines(stream: UnixStream, rx: mpsc::Receiver<Arc<str>>) {
    let mut w = io::BufWriter::new(stream);
    while let Ok(l) = rx.recv() {
        let mut ok = w.write_all(l.as_bytes()).and_then(|_| w.write_all(b"\n")).is_ok();
        // whatever else is queued goes in the same write
        while ok {
            match rx.try_recv() {
                Ok(l) => ok = w.write_all(l.as_bytes()).and_then(|_| w.write_all(b"\n")).is_ok(),
                Err(_) => break,
            }
        }
        if !ok || w.flush().is_err() {
            break;
        }
    }
    let _ = w.get_ref().shutdown(std::net::Shutdown::Both);
}

fn handle(service: &Service, client: u64, msg: ToService) {
    let mut g = service.lock();
    match msg {
        ToService::Hello { version } => {
            let (agents, error) = agents::list();
            if !error.is_empty() {
                log(&error);
            }
            let (name, machines) = (g.name.clone(), crate::machines::infos(&g));
            g.send(client, &FromService::Hello { version: VERSION, pid: std::process::id(), agents, name, machines });
            let l = g.list();
            if let Some(c) = g.clients.get_mut(&client) {
                c.version = version;
                let _ = c.tx.send(l);
            }
        }
        ToService::New { agent, cwd, load, title, id, machine } if !machine.is_empty() && machine != g.name => {
            let msg = ToService::New { agent, cwd, load, title, id, machine: String::new() };
            if let Err(msg) = crate::machines::open(&mut g, client, &machine, msg) {
                g.send(client, &FromService::Err { msg });
            }
        }
        ToService::New { agent, cwd, load, title, id, .. } => {
            g.next_session += 1;
            let created = now_ms();
            let sid = format!("{created:x}-{}", g.next_session);
            let (def, kind) = pick_agent(&id, agent);
            let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
            let cwd = agents::expand(&cwd, &home);
            let again = if load.is_empty() { String::new() } else { format!(", loading {load}") };
            log(&format!("session {sid}: {} in {cwd}{again}", def.command.join(" ")));
            let (ev_tx, ev_rx) = async_channel::unbounded();
            let (cmd_tx, cmd_rx) = async_channel::unbounded();
            acp::spawn(def.command.clone(), kind, PathBuf::from(&cwd), (!load.is_empty()).then_some(load), true, ev_tx, cmd_rx);
            let info = SessionInfo {
                sid: sid.clone(),
                agent: def.command.clone(),
                cwd,
                created,
                last: created,
                title,
                agent_id: def.id,
                label: def.label,
                kind: def.kind,
                caps: Some(kind.caps()),
                ..Default::default()
            };
            let log = Log::create(sessions_dir().join(&sid), &info);
            g.sessions.insert(sid.clone(), Session { info, log, commands: Some(cmd_tx), watchers: HashSet::new(), pending: HashSet::new(), remote: None, turn: Default::default() });
            g.send(client, &FromService::Opened { sid: sid.clone() });
            g.broadcast_list();
            let (service, agent) = (service.clone(), def.command);
            std::thread::Builder::new()
                .name(format!("session {sid}"))
                .spawn(move || {
                    while let Ok(ev) = ev_rx.recv_blocking() {
                        // its sessions as it lists them, but another agent's of the same store (`Kind::own_past`),
                        // read here, off the lock
                        let ev = match ev {
                            Event::Past { list, error } => {
                                let open = service.lock().open_acp();
                                Event::Past { list: kind.own_past(&agents::list().0, &agent, list, &open), error }
                            }
                            ev => ev,
                        };
                        let (closed, ready) = (matches!(ev, Event::Closed(_)), matches!(ev, Event::Ready { .. }));
                        service.lock().record(&sid, ev);
                        if closed {
                            break;
                        }
                        // an agent with settings on its machine shows them from the start (Hermes: auto compaction)
                        if ready && kind.caps().settings {
                            settings(service.clone(), sid.clone(), kind, agent.clone(), vec![]);
                        }
                    }
                })
                .expect("session thread");
        }
        ToService::Attach { sid, from } => {
            let Some((tx, version)) = g.clients.get(&client).map(|c| (c.tx.clone(), c.version)) else { return };
            // a mirror this service hasn't attached there yet (it restarted) can't continue the window's view
            if !crate::machines::attach(&mut g, &sid, from) {
                let _ = tx.send(line(&FromService::Reset { sid }));
                return;
            }
            let Some(s) = g.sessions.get_mut(&sid) else {
                g.send(client, &FromService::Err { msg: format!("no session {sid}") });
                return;
            };
            match s.log.replay(from, version >= 4) {
                Replay::Lines(lines) => {
                    for l in lines {
                        let _ = tx.send(l);
                    }
                    s.watchers.insert(client);
                }
                // the window attaches again from 1
                Replay::Reset => {
                    let _ = tx.send(line(&FromService::Reset { sid }));
                }
            }
        }
        ToService::Traffic { sid } if is_mirror(&g, &sid) => crate::machines::traffic(&mut g, client, &sid),
        ToService::Traffic { sid } => {
            let Some(tx) = g.clients.get(&client).map(|c| c.tx.clone()) else { return };
            let Some((path, len, upto)) = g.sessions.get(&sid).and_then(|s| s.log.traffic()) else {
                g.send(client, &FromService::TrafficEnd { sid });
                return;
            };
            let _ = tx.send(line(&FromService::Traffic { sid: sid.clone(), upto }));
            // read off the lock: the lines up to `upto` (a fold may be writing after them)
            std::thread::spawn(move || {
                if let Ok(f) = File::open(&path) {
                    for l in BufReader::new(f.take(len)).lines() {
                        let Ok(l) = l else { break };
                        if seq_of(&l).is_some_and(|seq| seq <= upto) && tx.send(l.into()).is_err() {
                            return;
                        }
                    }
                }
                let _ = tx.send(line(&FromService::TrafficEnd { sid }));
            });
        }
        ToService::Detach { sid } => {
            if let Some(s) = g.sessions.get_mut(&sid) {
                s.watchers.remove(&client);
            }
        }
        // what a window says of a mirrored session goes to its machine
        ToService::Prompt { sid, text } if is_mirror(&g, &sid) => there(&g, client, &sid, |sid| ToService::Prompt { sid, text }),
        ToService::Cancel { sid } if is_mirror(&g, &sid) => there(&g, client, &sid, |sid| ToService::Cancel { sid }),
        ToService::Permission { sid, id, option, label } if is_mirror(&g, &sid) => there(&g, client, &sid, |sid| ToService::Permission { sid, id, option, label }),
        ToService::Past { sid } if is_mirror(&g, &sid) => there(&g, client, &sid, |sid| ToService::Past { sid }),
        ToService::SetConfig { sid, id, value } if is_mirror(&g, &sid) => there(&g, client, &sid, |sid| ToService::SetConfig { sid, id, value }),
        ToService::AgentSettings { sid, set } if is_mirror(&g, &sid) => there(&g, client, &sid, |sid| ToService::AgentSettings { sid, set }),
        ToService::DeletePast { sid, id } if is_mirror(&g, &sid) => there(&g, client, &sid, |sid| ToService::DeletePast { sid, id }),
        // it goes from here when it goes from that machine's list
        ToService::Close { sid } if is_mirror(&g, &sid) => there(&g, client, &sid, |sid| ToService::Close { sid }),
        ToService::Guard { sid, off } if is_mirror(&g, &sid) => there(&g, client, &sid, |sid| ToService::Guard { sid, off }),
        ToService::Stats { on } => {
            if let Some(c) = g.clients.get_mut(&client) {
                c.stats = on;
            }
            want_stats(service, &mut g);
        }
        ToService::Guard { sid, off } => {
            if let Some(s) = g.sessions.get_mut(&sid) {
                s.turn.off_next = off;
            }
        }
        ToService::Prompt { sid, text } => send_prompt(&mut g, &sid, text),
        ToService::Cancel { sid } => g.cancel_turn(&sid),
        ToService::Permission { sid, id, option, label } => {
            let Some(s) = g.sessions.get(&sid) else { return };
            // the first window to answer wins; the others see `Answered`
            if !s.pending.contains(&id) {
                return;
            }
            let tx = s.commands.clone();
            g.record(&sid, Event::Answered { id, label });
            if let Some(tx) = tx {
                let _ = tx.try_send(acp::Command::Permission(id, option.map(PermissionOptionId::new)));
            }
        }
        ToService::Past { sid } => {
            if let Some(tx) = g.sessions.get(&sid).and_then(|s| s.commands.clone()) {
                let _ = tx.try_send(acp::Command::ListPast);
            }
        }
        ToService::SetConfig { sid, id, value } => {
            if let Some(tx) = g.sessions.get(&sid).and_then(|s| s.commands.clone()) {
                let _ = tx.try_send(acp::Command::SetConfig(id, value));
            }
        }
        ToService::AgentSettings { sid, set } => {
            if let Some((kind, agent)) = g.sessions.get(&sid).map(|s| (Kind::of(&s.info.kind), s.info.agent.clone())) {
                if !set.is_empty() {
                    let pairs: Vec<String> = set.iter().map(|(k, v)| format!("{k}={v}")).collect();
                    log(&format!("session {sid}: agent settings {}", pairs.join(" ")));
                }
                settings(service.clone(), sid, kind, agent, set);
            }
        }
        ToService::DeletePast { sid, id } => {
            let Some(s) = g.sessions.get(&sid) else { return };
            let (kind, agent, commands) = (Kind::of(&s.info.kind), s.info.agent.clone(), s.commands.clone());
            log(&format!("session {sid}: deleting the agent's session {id}"));
            match (kind, commands) {
                // through its CLI (Hermes, OpenClaw), on a thread: it may take seconds
                (Kind::Hermes | Kind::OpenClaw, _) => {
                    let service = service.clone();
                    std::thread::spawn(move || {
                        let error = kind.delete(&agent, &id).and_then(Result::err).unwrap_or_default();
                        service.lock().record(&sid, Event::Deleted { id, error });
                    });
                }
                (_, Some(tx)) if s.info.caps.is_some_and(|c| c.delete) => {
                    let _ = tx.try_send(acp::Command::Delete(id));
                }
                _ => g.record(&sid, Event::Deleted { id, error: "this agent can't delete its sessions from here".into() }),
            }
        }
        ToService::PastOf { machine, id, agent } if !machine.is_empty() && machine != g.name => {
            crate::machines::ask(&mut g, client, &machine, crate::machines::Ask::Past { id, agent });
        }
        ToService::DeletePastOf { machine, id, agent, session } if !machine.is_empty() && machine != g.name => {
            crate::machines::ask(&mut g, client, &machine, crate::machines::Ask::Delete { id, agent, session });
        }
        ToService::PastOf { id, agent, .. } => {
            let Some(tx) = g.clients.get(&client).map(|c| c.tx.clone()) else { return };
            let (def, kind) = pick_agent(&id, agent.clone());
            let service = service.clone();
            // off the lock: the agent takes a second or more to start
            std::thread::spawn(move || {
                let (caps, list, error) = match acp::once(def.command.clone(), acp::Once::List) {
                    Ok(((list, load, delete), past)) => (agents::with_acp(kind.caps(), list, load, delete), {
                        let open = service.lock().open_acp();
                        kind.own_past(&agents::list().0, &def.command, past, &open)
                    }, String::new()),
                    Err(e) => (kind.caps(), vec![], e),
                };
                let _ = tx.send(line(&FromService::PastOf { machine: String::new(), id, agent, caps, list, error }));
            });
        }
        ToService::DeletePastOf { id, agent, session, .. } => {
            let Some(tx) = g.clients.get(&client).map(|c| c.tx.clone()) else { return };
            let (def, kind) = pick_agent(&id, agent.clone());
            log(&format!("deleting {}'s session {session}, none of its sessions open", def.label));
            std::thread::spawn(move || {
                // through its CLI (Hermes, OpenClaw), else over ACP by an agent started for it
                let error = match kind.delete(&def.command, &session) {
                    Some(r) => r.err().unwrap_or_default(),
                    None => acp::once(def.command, acp::Once::Delete(session.clone())).err().unwrap_or_default(),
                };
                let _ = tx.send(line(&FromService::DeletedOf { machine: String::new(), id, agent, session, error }));
            });
        }
        ToService::Folders { input, recent, machine } if !machine.is_empty() && machine != g.name => crate::machines::folders(&mut g, client, &machine, input, recent),
        ToService::Folders { input, recent, .. } => {
            let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
            let Some(tx) = g.clients.get(&client).map(|c| c.tx.clone()) else { return };
            // off the lock: it reads folders
            std::thread::spawn(move || {
                let (list, dir) = (crate::folders::suggestions(&input, &recent, &home), crate::folders::is_dir(&input, &home));
                let _ = tx.send(line(&FromService::Folders { input, list, dir, machine: String::new() }));
            });
        }
        ToService::Listing { machine, dir } if !machine.is_empty() && machine != g.name => crate::machines::listing(&mut g, client, &machine, dir),
        ToService::Listing { machine, dir } => {
            let Some(tx) = g.clients.get(&client).map(|c| c.tx.clone()) else { return };
            // off the lock: it reads folders
            std::thread::spawn(move || {
                let folder = crate::icons::Folder::list(&[], &dir);
                let _ = tx.send(line(&FromService::Listing { machine, dir, folder }));
            });
        }
        ToService::Machine { name, command } => crate::machines::ensure(service, &mut g, &name, command),
        ToService::Close { sid } => {
            // dropping the commands ends the connection, and the ACP crate kills the agent; its log goes
            if let Some(mut s) = g.sessions.remove(&sid) {
                s.log.remove();
                log(&format!("session {sid}: closed"));
                g.broadcast_list();
            }
        }
    }
}

/// A session another machine's service holds, mirrored here.
/// A prompt to the session's agent, logged (and its turn begun) only once it is on its way: one that can't be sent
/// gets no TurnEnded, and the guard would count that turn as running until the session ends.
fn send_prompt(g: &mut Inner, sid: &str, text: String) {
    let Some(tx) = g.sessions.get(sid).and_then(|s| s.commands.clone()) else { return };
    if tx.try_send(acp::Command::Prompt(text.clone())).is_ok() {
        g.record(sid, Event::Prompt(text));
    }
}

fn is_mirror(g: &Inner, sid: &str) -> bool {
    g.sessions.get(sid).is_some_and(|s| s.remote.is_some())
}

/// A message of a window about a mirrored session, sent to its machine; the window is told when it can't be.
fn there(g: &Inner, client: u64, sid: &str, msg: impl FnOnce(String) -> ToService) {
    if let Err(msg) = crate::machines::forward(g, sid, msg) {
        g.send(client, &FromService::Err { msg });
    }
}

/// Sets the agent's settings on its machine, then reads them back, on a thread of its own; logged in the session
/// as `Event::Settings`.
fn settings(service: Service, sid: String, kind: Kind, agent: Vec<String>, set: Vec<(String, String)>) {
    std::thread::spawn(move || {
        let (values, error) = match kind {
            Kind::Hermes => agents::hermes::settings(&agent, &set),
            _ => (vec![], format!("{} has no settings to reach", kind.label())),
        };
        service.lock().record(&sid, Event::Settings { values, error });
    });
}

/// The agent a `New` asks for: one of `agents::list` by its id, else the command as sent (the first agent
/// listed when there is none, as an older window sends), named after the agent listed with that command.
fn pick_agent(id: &str, command: Vec<String>) -> (crate::proto::AgentDef, Kind) {
    let (list, _) = agents::list();
    if let Some(d) = list.iter().find(|d| !id.is_empty() && d.id == id) {
        return (d.clone(), Kind::of(&d.kind));
    }
    let command = match command.is_empty() {
        true => list.first().map(|d| d.command.clone()).unwrap_or_else(|| vec!["hermes-acp".into()]),
        false => command,
    };
    let command = agents::resolve(command);
    if let Some(d) = list.iter().find(|d| d.command == command) {
        return (d.clone(), Kind::of(&d.kind));
    }
    let kind = Kind::detect(&command);
    (crate::proto::AgentDef { id: String::new(), label: kind.label().into(), kind: kind.name().into(), command }, kind)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(inner: &mut Inner, sid: &str) {
        let info = SessionInfo { sid: sid.into(), kind: "claude".into(), caps: Some(Kind::Claude.caps()), ..Default::default() };
        inner.sessions.insert(sid.into(), Session { info, log: Log::memory(), commands: None, watchers: HashSet::new(), pending: HashSet::new(), remote: None, turn: Default::default() });
    }

    #[test]
    fn a_prompt_that_cant_be_sent_begins_no_turn() {
        let mut inner = Inner::default();
        session(&mut inner, "s");
        let (tx, rx) = async_channel::bounded(1);
        inner.sessions.get_mut("s").unwrap().commands = Some(tx);
        send_prompt(&mut inner, "s", "one".into());
        assert_eq!(inner.sessions["s"].info.prompts, 1);
        drop(rx);
        send_prompt(&mut inner, "s", "two".into());
        assert_eq!(inner.sessions["s"].info.prompts, 1, "the agent never got it");
    }

    fn ask(inner: &mut Inner, id: u64) {
        let request: agent_client_protocol::v1::schema::RequestPermissionRequest = serde_json::from_value(serde_json::json!({
            "sessionId": "local-1",
            "toolCall": {"toolCallId": format!("t{id}"), "title": "rm -rf build"},
            "options": [{"optionId": "allow", "name": "Allow once", "kind": "allow_once"}]
        }))
        .unwrap();
        inner.record("s", Event::Permission { id, request });
    }

    /// A window watching session "s": what it gets, as events.
    fn watch(inner: &mut Inner) -> mpsc::Receiver<Arc<str>> {
        let (tx, rx) = mpsc::channel();
        inner.clients.insert(1, Client { tx, version: VERSION, stats: false });
        inner.sessions.get_mut("s").unwrap().watchers.insert(1);
        rx
    }

    fn got(rx: &mpsc::Receiver<Arc<str>>) -> Vec<Event> {
        rx.try_iter()
            .filter_map(|l| match serde_json::from_str::<FromService>(&l).unwrap() {
                FromService::Event { ev, .. } => Some(*ev),
                _ => None,
            })
            .collect()
    }

    fn answers(events: &[Event]) -> Vec<(u64, String)> {
        events.iter().filter_map(|ev| if let Event::Answered { id, label } = ev { Some((*id, label.clone())) } else { None }).collect()
    }

    /// Stop while the agent asks: the agent is told cancel, then "cancelled" for each request, which every
    /// window sees answered; the session is Running (stopping), not Waiting, until the turn's end.
    #[test]
    fn stop_answers_the_open_requests_cancelled() {
        let mut inner = Inner::default();
        session(&mut inner, "s");
        let (tx, commands) = async_channel::unbounded();
        inner.sessions.get_mut("s").unwrap().commands = Some(tx);
        let rx = watch(&mut inner);
        inner.record("s", Event::Prompt("clean up".into()));
        ask(&mut inner, 3);
        ask(&mut inner, 2);
        assert_eq!(inner.sessions["s"].info.status, Status::Waiting);
        inner.cancel_turn("s");
        let sent: Vec<String> = std::iter::from_fn(|| commands.try_recv().ok()).map(|c| format!("{c:?}")).collect();
        assert_eq!(sent, ["Cancel", "Permission(2, None)", "Permission(3, None)"]);
        assert_eq!(answers(&got(&rx)), [(2, "cancelled".to_string()), (3, "cancelled".to_string())]);
        assert_eq!(inner.sessions["s"].info.status, Status::Running);
        assert!(inner.sessions["s"].pending.is_empty());
        inner.record("s", Event::TurnEnded("Cancelled".into()));
        assert_eq!(inner.sessions["s"].info.status, Status::Ready);
        assert!(answers(&got(&rx)).is_empty(), "nothing more to answer");
    }

    /// A turn that ends with a request open (the agent gave up on it): logged answered before the end.
    #[test]
    fn a_turn_ending_with_a_request_open_answers_it() {
        let mut inner = Inner::default();
        session(&mut inner, "s");
        let rx = watch(&mut inner);
        inner.record("s", Event::Prompt("clean up".into()));
        ask(&mut inner, 5);
        inner.record("s", Event::TurnEnded("EndTurn".into()));
        let events = got(&rx);
        assert_eq!(answers(&events), [(5, "cancelled".to_string())]);
        assert!(matches!(&events[events.len() - 2..], [Event::Answered { .. }, Event::TurnEnded(_)]));
        assert_eq!(inner.sessions["s"].info.status, Status::Ready);
    }

    #[test]
    fn the_log_drives_the_status_and_replays_as_sent() {
        let mut inner = Inner::default();
        session(&mut inner, "s");
        let (tx, rx) = mpsc::channel();
        inner.clients.insert(1, Client { tx, version: VERSION, stats: false });
        inner.sessions.get_mut("s").unwrap().watchers.insert(1);
        let status = |inner: &Inner| inner.sessions["s"].info.status;

        inner.record("s", Event::Ready { agent: "claude-agent-acp".into(), session: "local-1".into(), list: true, load: true, delete: true });
        assert_eq!(status(&inner), Status::Ready);
        // what the agent said it does joins what its kind has
        let caps = inner.sessions["s"].info.caps.unwrap();
        assert!(caps.list && caps.load && caps.delete && !caps.api_trace);
        inner.record("s", Event::Prompt("hi there".into()));
        assert_eq!((status(&inner), inner.sessions["s"].info.prompts), (Status::Running, 1));
        let request: agent_client_protocol::v1::schema::RequestPermissionRequest = serde_json::from_value(serde_json::json!({
            "sessionId": "local-1",
            "toolCall": {"toolCallId": "t1", "title": "Edit a.py"},
            "options": [{"optionId": "allow", "name": "Allow once", "kind": "allow_once"}]
        }))
        .unwrap();
        inner.record("s", Event::Permission { id: 7, request });
        assert_eq!(status(&inner), Status::Waiting);
        inner.record("s", Event::Answered { id: 7, label: "Allow once".into() });
        assert_eq!(status(&inner), Status::Running);
        let title: SessionUpdate = serde_json::from_value(serde_json::json!({"sessionUpdate": "session_info_update", "title": "Greeting"})).unwrap();
        inner.record("s", Event::Update(title));
        inner.record("s", Event::TurnEnded("EndTurn".into()));
        let info = &inner.sessions["s"].info;
        assert_eq!((info.status, info.title.as_str(), info.first_prompt.as_str(), info.name.as_str()), (Status::Ready, "Greeting", "hi there", "claude-agent-acp"));

        // what the watcher got: every event, numbered from 1, each line parsing back into the event it was
        let lines: Vec<Arc<str>> = rx.try_iter().collect();
        let events: Vec<(u64, Event)> = lines
            .iter()
            .filter_map(|l| match serde_json::from_str::<FromService>(l).unwrap() {
                FromService::Event { seq, ev, .. } => Some((seq, *ev)),
                _ => None,
            })
            .collect();
        assert_eq!(events.iter().map(|e| e.0).collect::<Vec<_>>(), [1, 2, 3, 4, 5, 6]);
        assert!(matches!(&events[3].1, Event::Answered { id: 7, label } if label == "Allow once"));
        assert!(matches!(&events[2].1, Event::Permission { id: 7, request } if request.options.len() == 1));
        // the turn's end folded the log: it replays the same events
        let log = &inner.sessions["s"].log;
        assert_eq!((log.folded.len(), log.tail.len(), log.next_seq()), (6, 0, 7));
    }
}
