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
//! - A session's agent runs until a window closes the session (or the agent exits). The service is its parent:
//!   the ACP crate kills the agent's process group when the connection ends, and an agent left behind by a
//!   service that died reads EOF on stdin.
//! - The logs are on disk and folded (`log.rs`): a service that ends (killed, the machine restarted) has its
//!   sessions again when it starts, closed, with their history; continuing one opens the agent's session again
//!   (`session/load`). It leaves after a minute with no running session and no window.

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

struct Session {
    info: SessionInfo,
    /// every event, as the `FromService::Event` line windows get: folded, and on disk (`log.rs`)
    log: Log,
    commands: Option<async_channel::Sender<acp::Command>>,
    /// the connections attached to it
    watchers: HashSet<u64>,
    /// permission requests not answered yet
    pending: HashSet<u64>,
}

/// A connection: its outgoing lines, and the version its Hello said (0 before it).
struct Client {
    tx: mpsc::Sender<Arc<str>>,
    version: u32,
}

#[derive(Default)]
struct Inner {
    sessions: BTreeMap<String, Session>,
    clients: HashMap<u64, Client>,
    next_client: u64,
    next_session: u64,
    empty_since: Option<Instant>,
}

#[derive(Clone, Default)]
struct Service(Arc<Mutex<Inner>>);

impl Service {
    fn lock(&self) -> MutexGuard<'_, Inner> {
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

    fn broadcast_list(&self) {
        let l = self.list();
        for c in self.clients.values() {
            let _ = c.tx.send(l.clone());
        }
    }

    fn send(&self, client: u64, msg: &FromService) {
        if let Some(c) = self.clients.get(&client) {
            let _ = c.tx.send(line(msg));
        }
    }

    /// Logs an event in its session and sends it to the session's windows; the list goes to every window when
    /// the session's summary changed.
    fn record(&mut self, sid: &str, ev: Event) {
        let Some(s) = self.sessions.get_mut(sid) else { return };
        let before = s.info.clone();
        let at = now_ms();
        // a turn's end folds its streamed pieces (and a session's end all that is left)
        let fold = matches!(ev, Event::TurnEnded(_) | Event::Closed(_));
        let i = &mut s.info;
        i.last = at;
        match &ev {
            Event::Ready { agent, session } => {
                i.name = agent.clone();
                i.acp = session.clone();
                i.status = Status::Ready;
            }
            Event::Prompt(text) => {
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
                s.pending.clear();
                if i.status != Status::Closed {
                    i.status = Status::Ready;
                }
            }
            Event::Closed(why) => {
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
        if after != before {
            self.broadcast_list();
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
    service.lock().empty_since = Some(Instant::now());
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

fn log(msg: &str) {
    eprintln!("{} agentd: {msg}", now_ms() / 1000);
}

/// The sessions a service before this one left on disk: closed (their agent went with it), their history kept.
fn restore(service: &Service, dir: &Path) {
    let mut g = service.lock();
    let mut n = 0;
    for (info, log) in crate::log::load_all(dir) {
        let (sid, alive) = (info.sid.clone(), info.status != Status::Closed);
        g.sessions.insert(sid.clone(), Session { info, log, commands: None, watchers: HashSet::new(), pending: HashSet::new() });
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
        g.clients.insert(id, Client { tx, version: 0 });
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
            g.send(client, &FromService::Hello { version: VERSION, pid: std::process::id() });
            let l = g.list();
            if let Some(c) = g.clients.get_mut(&client) {
                c.version = version;
                let _ = c.tx.send(l);
            }
        }
        ToService::New { agent, cwd, load, title } => {
            g.next_session += 1;
            let created = now_ms();
            let sid = format!("{created:x}-{}", g.next_session);
            let agent = resolve(if agent.is_empty() { vec!["hermes-acp".into()] } else { agent });
            let again = if load.is_empty() { String::new() } else { format!(", loading {load}") };
            log(&format!("session {sid}: {} in {cwd}{again}", agent.join(" ")));
            let (ev_tx, ev_rx) = async_channel::unbounded();
            let (cmd_tx, cmd_rx) = async_channel::unbounded();
            acp::spawn(agent.clone(), PathBuf::from(&cwd), (!load.is_empty()).then_some(load), true, ev_tx, cmd_rx);
            let info = SessionInfo { sid: sid.clone(), agent: agent.clone(), cwd, created, last: created, title, ..Default::default() };
            let log = Log::create(sessions_dir().join(&sid), &info);
            g.sessions.insert(sid.clone(), Session { info, log, commands: Some(cmd_tx), watchers: HashSet::new(), pending: HashSet::new() });
            g.send(client, &FromService::Opened { sid: sid.clone() });
            g.broadcast_list();
            let service = service.clone();
            std::thread::Builder::new()
                .name(format!("session {sid}"))
                .spawn(move || {
                    while let Ok(ev) = ev_rx.recv_blocking() {
                        let (closed, ready) = (matches!(ev, Event::Closed(_)), matches!(ev, Event::Ready { .. }));
                        service.lock().record(&sid, ev);
                        if closed {
                            break;
                        }
                        // a Hermes session shows the settings it runs with (auto compaction) from the start
                        if ready && hermes_cli(&agent).is_some() {
                            settings(service.clone(), sid.clone(), agent.clone(), vec![]);
                        }
                    }
                })
                .expect("session thread");
        }
        ToService::Attach { sid, from } => {
            let Some((tx, version)) = g.clients.get(&client).map(|c| (c.tx.clone(), c.version)) else { return };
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
        ToService::Prompt { sid, text } => {
            let Some(tx) = g.sessions.get(&sid).and_then(|s| s.commands.clone()) else { return };
            g.record(&sid, Event::Prompt(text.clone()));
            let _ = tx.try_send(acp::Command::Prompt(text));
        }
        ToService::Cancel { sid } => {
            if let Some(tx) = g.sessions.get(&sid).and_then(|s| s.commands.clone()) {
                let _ = tx.try_send(acp::Command::Cancel);
            }
        }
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
            if let Some(agent) = g.sessions.get(&sid).map(|s| s.info.agent.clone()) {
                if !set.is_empty() {
                    let pairs: Vec<String> = set.iter().map(|(k, v)| format!("{k}={v}")).collect();
                    log(&format!("session {sid}: agent settings {}", pairs.join(" ")));
                }
                settings(service.clone(), sid, agent, set);
            }
        }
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

/// Sets the agent's settings on its machine, then reads them back, on a thread of its own; logged in the session
/// as `Event::Settings`.
fn settings(service: Service, sid: String, agent: Vec<String>, set: Vec<(String, String)>) {
    std::thread::spawn(move || {
        let (values, error) = agent_settings(&agent, &set);
        service.lock().record(&sid, Event::Settings { values, error });
    });
}

/// `hermes config set` for each pair, then the compression section as `hermes config get` prints it, flattened
/// ("compression.threshold", "0.5"); and the first error, if any.
fn agent_settings(agent: &[String], set: &[(String, String)]) -> (Vec<(String, String)>, String) {
    let Some(cli) = hermes_cli(agent) else { return (vec![], "the agent isn't Hermes: no settings to reach".into()) };
    let mut error = String::new();
    for (k, v) in set {
        let r = if word(k) && word(v) { run_cli(&cli, &["config", "set", k, v]).map(drop) } else { Err(format!("not a setting: {k} = {v}")) };
        if let Err(e) = r {
            error = e;
            break;
        }
    }
    match run_cli(&cli, &["config", "get", "compression"]) {
        Ok(out) => (section("compression", &out), error),
        Err(e) => (vec![], if error.is_empty() { e } else { error }),
    }
}

/// The `hermes` command beside the session's agent command, which runs where the agent does: `hermes-acp` →
/// `hermes`, `ssh -T hp hermes-acp` → `ssh -T hp hermes`, `hermes -p work acp` → `hermes -p work`.
pub(crate) fn hermes_cli(agent: &[String]) -> Option<Vec<String>> {
    let base = |a: &str| a.rsplit('/').next().unwrap_or(a).to_string();
    if let Some(i) = agent.iter().rposition(|a| base(a) == "hermes-acp") {
        let mut cli = agent[..i].to_vec();
        cli.push(format!("{}hermes", &agent[i][..agent[i].len() - "hermes-acp".len()]));
        return Some(cli);
    }
    let i = agent.iter().rposition(|a| a == "acp")?;
    agent[..i].iter().any(|a| base(a) == "hermes").then(|| agent[..i].to_vec())
}

/// A key or value that passes through a remote shell (ssh) as it is: letters, digits and `._-`.
fn word(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

/// Runs `cli args` to the end (30 s at most): its output, or its last line of errors (of its output when it
/// wrote none there: `hermes sessions delete` says "No session …" on stdout).
pub(crate) fn run_cli(cli: &[String], args: &[&str]) -> Result<String, String> {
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

/// The `key: value` lines of a config section as `hermes config get SECTION` prints it, keyed `SECTION.key`.
fn section(name: &str, out: &str) -> Vec<(String, String)> {
    out.lines()
        .filter(|l| !l.starts_with(' '))
        .filter_map(|l| l.split_once(": "))
        .filter(|(k, _)| word(k))
        .map(|(k, v)| (format!("{name}.{k}"), v.trim().to_string()))
        .collect()
}

/// A bare command name looked up in PATH, then in ~/.local/bin (a service started over ssh or from the Dock
/// may have neither on its PATH).
pub(crate) fn resolve(mut agent: Vec<String>) -> Vec<String> {
    if agent[0].contains('/') {
        return agent;
    }
    let home = std::env::var("HOME").unwrap_or_default();
    let path = std::env::var("PATH").unwrap_or_default();
    let found = path
        .split(':')
        .map(PathBuf::from)
        .chain([Path::new(&home).join(".local/bin")])
        .map(|d| d.join(&agent[0]))
        .find(|p| p.is_file());
    if let Some(p) = found {
        agent[0] = p.display().to_string();
    }
    agent
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(inner: &mut Inner, sid: &str) {
        let info = SessionInfo { sid: sid.into(), ..Default::default() };
        inner.sessions.insert(sid.into(), Session { info, log: Log::memory(), commands: None, watchers: HashSet::new(), pending: HashSet::new() });
    }

    #[test]
    fn hermes_settings_go_through_the_hermes_beside_the_agent() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(hermes_cli(&v(&["/Users/me/.local/bin/hermes-acp"])), Some(v(&["/Users/me/.local/bin/hermes"])));
        assert_eq!(hermes_cli(&v(&["ssh", "-T", "hp", "hermes-acp"])), Some(v(&["ssh", "-T", "hp", "hermes"])));
        assert_eq!(hermes_cli(&v(&["hermes", "-p", "work", "acp"])), Some(v(&["hermes", "-p", "work"])));
        assert_eq!(hermes_cli(&v(&["claude-code-acp"])), None);
        assert!(word("compression.threshold") && word("0.75") && !word("1; rm -rf ~") && !word(""));
        let out = "enabled: true\nthreshold: 0.5\nmodel_thresholds: {}\nnested:\n  inner: 1\n";
        assert_eq!(
            section("compression", out),
            [("compression.enabled", "true"), ("compression.threshold", "0.5"), ("compression.model_thresholds", "{}")].map(|(k, v)| (k.to_string(), v.to_string()))
        );
    }

    #[test]
    fn the_log_drives_the_status_and_replays_as_sent() {
        let mut inner = Inner::default();
        session(&mut inner, "s");
        let (tx, rx) = mpsc::channel();
        inner.clients.insert(1, Client { tx, version: VERSION });
        inner.sessions.get_mut("s").unwrap().watchers.insert(1);
        let status = |inner: &Inner| inner.sessions["s"].info.status;

        inner.record("s", Event::Ready { agent: "hermes-agent".into(), session: "local-1".into() });
        assert_eq!(status(&inner), Status::Ready);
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
        assert_eq!((info.status, info.title.as_str(), info.first_prompt.as_str(), info.name.as_str()), (Status::Ready, "Greeting", "hi there", "hermes-agent"));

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
