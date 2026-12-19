//! A session's log in the node (`daemon.rs`): kept on disk, so a node that restarts has its sessions again, and
//! folded, so a window opening a long session gets its turns whole rather than in the thousands of pieces they
//! streamed in.
//!
//! - Every event is logged as the `FromService::Event` line windows get, numbered from 1 without gaps.
//! - The lines since the last fold are the *tail*: in memory and in `tail.jsonl`, as they came.
//! - When a turn ends, the session closes or the tail reaches `FOLD_AT` lines, the tail folds (`fold_lines`):
//!   the streamed text chunks of one message join into one event (with the last chunk's seq); the traffic's raw
//!   `session/update` lines go, as they repeat those updates; of the agent's session lists (`Past`) only the
//!   last stays. The folded lines go to `log.jsonl` and stay in memory; every `Trace` line goes to
//!   `trace.jsonl`, read only when a window opens its traffic panel (`ToService::Traffic`).
//! - A window attaching from 1 gets the folded lines, then the tail: it shows what every line would have shown.
//!   One coming back from inside the folded part can't tell which pieces of a joined message it has: it is told
//!   to start again from 1 (`FromService::Reset`). A window too old for that gets the folded lines from where
//!   it asks, as before.
//!
//! A session's folder is `<sessions>/<sid>/`: `info.json` (its `SessionInfo`) and the three logs. A disk that
//! fails is logged once; the session goes on in memory.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use agent_client_protocol::v1::schema::{ContentBlock, ContentChunk, SessionUpdate};
use serde::Deserialize;

use crate::acp::{Dir, Event};
use crate::proto::{FromService, SessionInfo, now_ms};

/// The tail folds when it is this long, also in the middle of a turn.
pub const FOLD_AT: usize = 2000;

/// A session not touched for this long is deleted when the node starts (the agent keeps the conversation).
const KEEP: Duration = Duration::from_secs(14 * 24 * 3600);

pub struct Log {
    /// its folder; None: memory only (tests, or the folder couldn't be made)
    dir: Option<PathBuf>,
    /// the folded lines, seqs increasing; the last one's seq is `upto`
    pub folded: Vec<(u64, Arc<str>)>,
    /// the seq of the last folded line, 0 before the first fold
    pub upto: u64,
    /// the lines after `upto`, every one of them, as they came
    pub tail: Vec<Arc<str>>,
    /// the next event's seq
    next: u64,
    tail_file: Option<File>,
    /// the last seq in `trace.jsonl`, and its length: what a traffic request reads
    trace_upto: u64,
    pub trace_len: u64,
    /// a disk error was logged already
    broken: bool,
}

/// What a window attaching from some seq gets.
#[derive(Debug, PartialEq)]
pub enum Replay {
    Lines(Vec<Arc<str>>),
    /// it must start again from 1
    Reset,
}

impl Log {
    pub fn memory() -> Log {
        Log { dir: None, folded: vec![], upto: 0, tail: vec![], next: 1, tail_file: None, trace_upto: 0, trace_len: 0, broken: false }
    }

    /// A new session's log in `dir`, or in memory when the folder can't be made.
    pub fn create(dir: PathBuf, info: &SessionInfo) -> Log {
        let mut log = Log::memory();
        // the user's conversations: theirs only (the sessions' folder is made so by the service, `daemon::run`)
        let made = fs::create_dir_all(&dir).and_then(|_| fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)));
        match made.and_then(|_| append_file(&dir.join("tail.jsonl"))) {
            Ok(f) => {
                log.tail_file = Some(f);
                log.dir = Some(dir);
                log.save_info(info);
            }
            Err(e) => log.disk_error(&dir, e),
        }
        log
    }

    /// A session's log as the node left it: its info, the folded lines, the tail after them. A line cut short
    /// (the machine stopped mid-write) is dropped from the file.
    pub fn open(dir: &Path) -> io::Result<(SessionInfo, Log)> {
        let info: SessionInfo = serde_json::from_slice(&fs::read(dir.join("info.json"))?).map_err(io::Error::other)?;
        let mut log = Log::memory();
        for l in read_lines(&dir.join("log.jsonl"))? {
            if let Some(seq) = seq_of(&l) {
                log.folded.push((seq, l.into()));
            }
        }
        log.upto = log.folded.last().map_or(0, |f| f.0);
        log.trace_upto = last_line(&dir.join("trace.jsonl"))?.and_then(|l| seq_of(&l)).unwrap_or(0);
        log.trace_len = fs::metadata(dir.join("trace.jsonl")).map_or(0, |m| m.len());
        let mut last = log.upto;
        for l in read_lines(&dir.join("tail.jsonl"))? {
            match seq_of(&l) {
                // folded already: the node stopped between writing the fold and cutting the tail
                Some(seq) if seq <= log.upto => {}
                Some(seq) => {
                    last = seq;
                    log.tail.push(l.into());
                }
                None => {}
            }
        }
        log.next = last + 1;
        // the tail file as it is in memory
        let mut f = append_file(&dir.join("tail.jsonl"))?;
        f.set_len(0)?;
        write_lines(&mut f, log.tail.iter())?;
        log.tail_file = Some(f);
        log.dir = Some(dir.to_path_buf());
        Ok((info, log))
    }

    pub fn next_seq(&self) -> u64 {
        self.next
    }

    /// Logs the line of event `next_seq()`.
    pub fn push(&mut self, line: Arc<str>) {
        self.next += 1;
        if let Some(f) = &mut self.tail_file
            && let Err(e) = write_lines(f, std::iter::once(&line))
        {
            self.tail_file = None;
            let dir = self.dir.clone().unwrap_or_default();
            self.disk_error(&dir, e);
        }
        self.tail.push(line);
    }

    /// Logs a line another service logged as `seq`, for a session it passes on (`machines.rs`): the seqs are
    /// its, with the gaps of its folded part. The lines before a gap were folded there: they join the folded part
    /// as they are, so the tail stays without a gap.
    pub fn mirror(&mut self, seq: u64, line: Arc<str>) {
        if seq != self.next && !self.tail.is_empty() {
            let first = self.next - self.tail.len() as u64;
            self.folded.extend(self.tail.drain(..).enumerate().map(|(i, l)| (first + i as u64, l)));
            self.upto = self.next - 1;
        }
        self.next = seq;
        self.push(line);
    }

    /// Folds the tail (see the module's doc): written out first, then kept.
    pub fn fold(&mut self) {
        let f = fold_lines(&self.tail);
        if f.used == 0 {
            return;
        }
        if let Some(dir) = self.dir.clone() {
            let traces: Vec<&Arc<str>> = f.traces.iter().filter(|(seq, _)| *seq > self.trace_upto).map(|(_, l)| l).collect();
            let written = append_lines(&dir.join("trace.jsonl"), traces.into_iter())
                .and_then(|_| append_lines(&dir.join("log.jsonl"), f.lines.iter().map(|(_, l)| l)))
                .and_then(|_| match &mut self.tail_file {
                    Some(t) => t.set_len(0).and_then(|_| write_lines(t, self.tail[f.used..].iter())),
                    None => Ok(()),
                });
            self.trace_len = fs::metadata(dir.join("trace.jsonl")).map_or(self.trace_len, |m| m.len());
            if let Err(e) = written {
                self.disk_error(&dir, e);
            }
        }
        if let Some((seq, _)) = f.traces.last() {
            self.trace_upto = self.trace_upto.max(*seq);
        }
        self.upto = f.lines.last().map_or(self.upto, |l| l.0);
        self.folded.extend(f.lines);
        self.tail.drain(..f.used);
    }

    /// The lines for a window attaching from `from`; `resets`: the window knows `Reset`.
    pub fn replay(&self, from: u64, resets: bool) -> Replay {
        // the tail's seqs run without a gap up to the last one
        let first = self.next - self.tail.len() as u64;
        let tail_from = |from: u64| self.tail.iter().skip(from.saturating_sub(first) as usize).cloned();
        if from > self.upto {
            return Replay::Lines(tail_from(from).collect());
        }
        if from > 1 && resets {
            return Replay::Reset;
        }
        let folded = self.folded.iter().filter(|(seq, _)| *seq >= from).map(|(_, l)| l.clone());
        Replay::Lines(folded.chain(tail_from(0)).collect())
    }

    /// `trace.jsonl` and how much of it a traffic request reads now, with the seq it goes up to.
    pub fn traffic(&self) -> Option<(PathBuf, u64, u64)> {
        Some((self.dir.as_ref()?.join("trace.jsonl"), self.trace_len, self.upto))
    }

    pub fn save_info(&mut self, info: &SessionInfo) {
        let Some(dir) = self.dir.clone() else { return };
        let tmp = dir.join("info.json.tmp");
        let r = fs::write(&tmp, serde_json::to_vec(info).unwrap_or_default()).and_then(|_| fs::rename(&tmp, dir.join("info.json")));
        if let Err(e) = r {
            self.disk_error(&dir, e);
        }
    }

    /// The session's folder goes (the user closed it).
    pub fn remove(&mut self) {
        self.tail_file = None;
        if let Some(dir) = self.dir.take() {
            let _ = fs::remove_dir_all(dir);
        }
    }

    fn disk_error(&mut self, dir: &Path, e: io::Error) {
        if !std::mem::replace(&mut self.broken, true) {
            eprintln!("{} agentd: {}: {e} (the session's log goes on in memory only)", now_ms() / 1000, dir.display());
        }
    }
}

/// Every session in `dir`, oldest first; those not touched for `KEEP` are deleted.
pub fn load_all(dir: &Path) -> Vec<(SessionInfo, Log)> {
    let Ok(entries) = fs::read_dir(dir) else { return vec![] };
    let old = now_ms().saturating_sub(KEEP.as_millis() as u64);
    let mut all = vec![];
    for e in entries.flatten() {
        let path = e.path();
        if !path.join("info.json").exists() {
            continue;
        }
        match Log::open(&path) {
            Ok((info, mut log)) if info.last.max(info.created) < old => {
                eprintln!("{} agentd: session {}: not used for 14 days, deleted", now_ms() / 1000, info.sid);
                log.remove();
            }
            Ok(s) => all.push(s),
            Err(e) => eprintln!("{} agentd: {}: {e} (left as it is)", now_ms() / 1000, path.display()),
        }
    }
    all.sort_by_key(|(i, _)| i.created);
    all
}

// ---------------------------------------------------------------------------------------------- folding

pub struct Folded {
    /// what the lines folded into, with their seqs
    pub lines: Vec<(u64, Arc<str>)>,
    /// every `Trace` line among them
    pub traces: Vec<(u64, Arc<str>)>,
    /// how many lines of the tail went in: up to the last one that stays as it is (the traffic lines after it
    /// wait for the next fold, so the last folded seq is always one a window got)
    pub used: usize,
}

/// Folds log lines (see the module's doc).
pub fn fold_lines(tail: &[Arc<str>]) -> Folded {
    let parsed: Vec<Option<(String, u64, u64, Event)>> = tail
        .iter()
        .map(|l| match serde_json::from_str::<FromService>(l) {
            Ok(FromService::Event { sid, seq, at, ev }) => Some((sid, seq, at, *ev)),
            _ => None,
        })
        .collect();
    let gone: Vec<bool> = parsed.iter().map(|p| matches!(p, Some((.., Event::Trace(Dir::In, text))) if is_update_line(text))).collect();
    let used = gone.iter().rposition(|g| !g).map_or(0, |i| i + 1);
    let last_past = parsed[..used].iter().rposition(|p| matches!(p, Some((.., Event::Past { .. }))));
    let mut out = Folded { lines: vec![], traces: vec![], used };
    // the message being joined: its sid, seq and at (the last chunk's), and the chunk so far
    let mut open: Option<(String, u64, u64, SessionUpdate)> = None;
    let flush = |open: &mut Option<(String, u64, u64, SessionUpdate)>, lines: &mut Vec<(u64, Arc<str>)>| {
        if let Some((sid, seq, at, u)) = open.take() {
            let l = serde_json::to_string(&FromService::Event { sid, seq, at, ev: Box::new(Event::Update(u)) }).unwrap_or_default();
            lines.push((seq, l.into()));
        }
    };
    for (i, p) in parsed.into_iter().enumerate().take(used) {
        let Some((sid, seq, at, ev)) = p else { continue };
        match ev {
            Event::Trace(..) => {
                out.traces.push((seq, tail[i].clone()));
                if !gone[i] {
                    flush(&mut open, &mut out.lines);
                    out.lines.push((seq, tail[i].clone()));
                }
            }
            Event::Past { .. } if Some(i) != last_past => {}
            Event::Update(u) if text_chunk(&u).is_some() => match &mut open {
                Some((_, s, a, prev)) if joins(prev, &u) => {
                    if let (Some(c), Some(more)) = (text_chunk_mut(prev), text_chunk(&u))
                        && let (ContentBlock::Text(t), ContentBlock::Text(m)) = (&mut c.content, &more.content)
                    {
                        t.text.push_str(&m.text);
                    }
                    (*s, *a) = (seq, at);
                }
                _ => {
                    flush(&mut open, &mut out.lines);
                    open = Some((sid, seq, at, u));
                }
            },
            _ => {
                flush(&mut open, &mut out.lines);
                out.lines.push((seq, tail[i].clone()));
            }
        }
    }
    flush(&mut open, &mut out.lines);
    out
}

/// A raw traffic line that is a `session/update` notification (the update is logged on its own as well).
fn is_update_line(text: &str) -> bool {
    #[derive(Deserialize)]
    struct Method<'a> {
        #[serde(borrow)]
        method: Option<&'a str>,
    }
    text.contains("session/update") && serde_json::from_str::<Method>(text).is_ok_and(|m| m.method == Some("session/update"))
}

/// The chunk of a streamed text update (a message, a thought, the user's message replayed).
fn text_chunk(u: &SessionUpdate) -> Option<&ContentChunk> {
    let c = match u {
        SessionUpdate::AgentMessageChunk(c) | SessionUpdate::AgentThoughtChunk(c) | SessionUpdate::UserMessageChunk(c) => c,
        _ => return None,
    };
    matches!(c.content, ContentBlock::Text(_)).then_some(c)
}

fn text_chunk_mut(u: &mut SessionUpdate) -> Option<&mut ContentChunk> {
    match u {
        SessionUpdate::AgentMessageChunk(c) | SessionUpdate::AgentThoughtChunk(c) | SessionUpdate::UserMessageChunk(c) => Some(c),
        _ => None,
    }
}

/// `next` goes on the message `prev` is: the same kind of chunk, of the same message.
fn joins(prev: &SessionUpdate, next: &SessionUpdate) -> bool {
    let same_kind = matches!(
        (prev, next),
        (SessionUpdate::AgentMessageChunk(_), SessionUpdate::AgentMessageChunk(_))
            | (SessionUpdate::AgentThoughtChunk(_), SessionUpdate::AgentThoughtChunk(_))
            | (SessionUpdate::UserMessageChunk(_), SessionUpdate::UserMessageChunk(_))
    );
    same_kind && matches!((text_chunk(prev), text_chunk(next)), (Some(a), Some(b)) if a.message_id == b.message_id)
}

// ---------------------------------------------------------------------------------------------- files

fn seq_of(line: &str) -> Option<u64> {
    #[derive(Deserialize)]
    struct Seq {
        seq: u64,
    }
    serde_json::from_str::<Seq>(line).ok().map(|s| s.seq)
}

fn append_file(path: &Path) -> io::Result<File> {
    OpenOptions::new().create(true).append(true).open(path)
}

/// The lines in one write.
fn write_lines<'a>(f: &mut File, lines: impl Iterator<Item = &'a Arc<str>>) -> io::Result<()> {
    let mut buf = Vec::new();
    for l in lines {
        buf.extend_from_slice(l.as_bytes());
        buf.push(b'\n');
    }
    if buf.is_empty() { Ok(()) } else { f.write_all(&buf) }
}

fn append_lines<'a>(path: &Path, lines: impl Iterator<Item = &'a Arc<str>>) -> io::Result<()> {
    let mut lines = lines.peekable();
    if lines.peek().is_none() {
        return Ok(());
    }
    write_lines(&mut append_file(path)?, lines)
}

/// The last line of a file, read from its end (a line cut short is cut from the file first); None: no line.
fn last_line(path: &Path) -> io::Result<Option<String>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = match OpenOptions::new().read(true).write(true).open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let len = f.metadata()?.len();
    let mut size = 64 * 1024;
    loop {
        let start = len.saturating_sub(size);
        f.seek(SeekFrom::Start(start))?;
        let mut buf = vec![];
        (&mut f).take(len - start).read_to_end(&mut buf)?;
        let Some(end) = buf.iter().rposition(|b| *b == b'\n') else {
            if start > 0 {
                size *= 4;
                continue;
            }
            f.set_len(0)?;
            return Ok(None);
        };
        if end + 1 < buf.len() {
            f.set_len(start + end as u64 + 1)?;
        }
        match buf[..end].iter().rposition(|b| *b == b'\n') {
            Some(p) => return Ok(Some(String::from_utf8_lossy(&buf[p + 1..end]).into_owned())),
            None if start == 0 => return Ok(Some(String::from_utf8_lossy(&buf[..end]).into_owned())),
            None => size *= 4,
        }
    }
}

/// A file's lines; a last one without its newline (cut short) is cut from the file. No file: none.
fn read_lines(path: &Path) -> io::Result<Vec<String>> {
    let mut bytes = match fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e),
    };
    if !bytes.is_empty() && bytes.last() != Some(&b'\n') {
        let keep = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
        OpenOptions::new().write(true).open(path)?.set_len(keep as u64)?;
        bytes.truncate(keep);
    }
    Ok(String::from_utf8_lossy(&bytes).lines().filter(|l| !l.is_empty()).map(String::from).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::thread::{Entry, Thread};

    fn ev_line(seq: u64, ev: Event) -> Arc<str> {
        serde_json::to_string(&FromService::Event { sid: "s".into(), seq, at: 1000 + seq, ev: Box::new(ev) }).unwrap().into()
    }

    fn update(v: serde_json::Value) -> Event {
        Event::Update(serde_json::from_value(v).unwrap())
    }

    fn chunk(kind: &str, text: &str) -> Event {
        update(serde_json::json!({"sessionUpdate": kind, "content": {"type": "text", "text": text}}))
    }

    /// The raw line of an update, as the traffic shows it.
    fn wire(ev: &Event) -> Event {
        let Event::Update(u) = ev else { unreachable!() };
        let note = serde_json::json!({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "x", "update": u}});
        Event::Trace(Dir::In, note.to_string())
    }

    /// A turn as Hermes streams it: each update with its raw line before it.
    fn turn() -> Vec<Event> {
        let mut evs = vec![Event::Prompt("hi".into())];
        let streamed = |e: Event, evs: &mut Vec<Event>| {
            evs.push(wire(&e));
            evs.push(e);
        };
        for w in ["let ", "me ", "think"] {
            streamed(chunk("agent_thought_chunk", w), &mut evs);
        }
        streamed(update(serde_json::json!({"sessionUpdate": "tool_call", "toolCallId": "t1", "title": "ls", "kind": "execute", "status": "pending"})), &mut evs);
        streamed(update(serde_json::json!({"sessionUpdate": "tool_call_update", "toolCallId": "t1", "status": "completed"})), &mut evs);
        evs.push(Event::Past { list: vec![], error: "first".into() });
        for w in ["Hello", " there", "!"] {
            streamed(chunk("agent_message_chunk", w), &mut evs);
        }
        evs.push(Event::Trace(Dir::Err, "a line on stderr".into()));
        streamed(chunk("agent_message_chunk", " Bye."), &mut evs);
        evs.push(Event::Past { list: vec![], error: "last".into() });
        evs.push(Event::Trace(Dir::In, r#"{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}"#.into()));
        evs.push(Event::TurnEnded("EndTurn".into()));
        evs
    }

    fn lines(evs: Vec<Event>) -> Vec<Arc<str>> {
        evs.into_iter().enumerate().map(|(i, e)| ev_line(i as u64 + 1, e)).collect()
    }

    /// What a window shows from these lines: the chat's entries, the traffic lines, the last session list.
    fn shown(lines: &[Arc<str>]) -> (Vec<Entry>, usize, Option<String>) {
        let (mut thread, mut trace, mut past, mut last) = (Thread::default(), 0, None, 0);
        for l in lines {
            let Ok(FromService::Event { seq, ev, .. }) = serde_json::from_str(l) else { panic!("{l}") };
            assert!(seq > last, "seqs go up: {seq} after {last}");
            last = seq;
            match *ev {
                Event::Prompt(t) => {
                    thread.push(Entry::User(t));
                }
                Event::Update(u) => {
                    thread.apply(u);
                }
                Event::Trace(..) => trace += 1,
                Event::Past { error, .. } => past = Some(error),
                _ => {}
            }
        }
        (thread.entries, trace, past)
    }

    #[test]
    fn a_folded_turn_shows_what_its_lines_showed() {
        let raw = lines(turn());
        let f = fold_lines(&raw);
        assert_eq!(f.used, raw.len());
        let folded: Vec<Arc<str>> = f.lines.iter().map(|(_, l)| l.clone()).collect();
        let (entries, trace, past) = shown(&raw);
        let (f_entries, f_trace, f_past) = shown(&folded);
        assert_eq!(f_entries, entries);
        assert_eq!(entries[1], Entry::Thought("let me think".into()));
        assert_eq!(entries.last(), Some(&Entry::Agent("Hello there! Bye.".into())));
        assert_eq!(f_past, past);
        // only the raw session/update lines go from what the window gets; every traffic line is kept aside
        assert_eq!((trace, f_trace), (raw.iter().filter(|l| l.contains("\"Trace\"")).count(), 2));
        assert_eq!(f.traces.len(), trace);
        // thoughts and message parts joined, the first session list gone
        assert_eq!(folded.len(), 10, "{folded:#?}");
        assert_eq!(f.lines.last().unwrap().0, raw.len() as u64);
    }

    #[test]
    fn traffic_after_the_last_event_waits_and_messages_stay_apart() {
        let mut evs = vec![chunk("agent_message_chunk", "a")];
        let other = update(serde_json::json!({"sessionUpdate": "agent_message_chunk", "messageId": "m2", "content": {"type": "text", "text": "b"}}));
        evs.push(other.clone());
        evs.push(wire(&other));
        let raw = lines(evs);
        let f = fold_lines(&raw);
        // the raw line after the last update waits in the tail
        assert_eq!(f.used, 2);
        // another message id: another message
        assert_eq!(f.lines.len(), 2);
    }

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("agent-client-log-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    fn log_of(evs: Vec<Event>, log: &mut Log) {
        for e in evs {
            let l = ev_line(log.next_seq(), e);
            log.push(l);
        }
    }

    #[test]
    fn the_log_on_disk_comes_back_as_it_was() {
        let dir = temp("disk");
        let info = SessionInfo { sid: "s".into(), title: "a turn".into(), created: now_ms(), ..Default::default() };
        let mut log = Log::create(dir.clone(), &info);
        log_of(turn(), &mut log);
        log.fold();
        log_of(vec![Event::Prompt("again".into()), chunk("agent_message_chunk", "half")], &mut log);
        let (folded, tail, next, upto) = (log.folded.clone(), log.tail.clone(), log.next_seq(), log.upto);
        assert_eq!(tail.len(), 2);
        drop(log);
        // the machine stopped in the middle of a line
        let mut f = append_file(&dir.join("tail.jsonl")).unwrap();
        f.write_all(br#"{"t":"Event","sid":"s","seq":9"#).unwrap();

        let (back, log) = Log::open(&dir).unwrap();
        assert_eq!(back.title, "a turn");
        assert_eq!((log.folded.clone(), log.tail.clone(), log.next_seq(), log.upto), (folded, tail, next, upto));
        let (path, len, traffic_upto) = log.traffic().unwrap();
        assert_eq!(traffic_upto, upto);
        let traffic = read_lines(&path).unwrap();
        assert_eq!((traffic.len() as u64, len), (turn().iter().filter(|e| matches!(e, Event::Trace(..))).count() as u64, fs::metadata(&path).unwrap().len()));
        assert!(!fs::read_to_string(dir.join("tail.jsonl")).unwrap().contains("\"seq\":9\n"));

        let mut log = log;
        log.remove();
        assert!(!dir.exists());
    }

    #[test]
    fn the_last_line_read_from_the_end() {
        let dir = temp("last");
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join("f.jsonl");
        assert_eq!(last_line(&p).unwrap(), None);
        let long = "x".repeat(200_000);
        fs::write(&p, format!("one\n{long}\nthree\npartial")).unwrap();
        assert_eq!(last_line(&p).unwrap().as_deref(), Some("three"));
        assert_eq!(fs::read_to_string(&p).unwrap(), format!("one\n{long}\nthree\n"));
        fs::write(&p, format!("{long}\n")).unwrap();
        assert_eq!(last_line(&p).unwrap(), Some(long.clone()));
        fs::write(&p, format!("one\n{long}\n")).unwrap();
        assert_eq!(last_line(&p).unwrap(), Some(long));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_mirror_keeps_the_seqs_of_the_log_it_mirrors() {
        // what another service replays from 1: its folded lines (seqs with gaps: a joined message has its last
        // piece's), then its tail
        let mut there = Log::memory();
        log_of(turn(), &mut there);
        there.fold();
        log_of(vec![Event::Prompt("again".into()), chunk("agent_message_chunk", "one "), chunk("agent_message_chunk", "two")], &mut there);
        let Replay::Lines(lines) = there.replay(1, true) else { panic!("a replay from 1") };
        let mut mirror = Log::memory();
        for l in &lines {
            mirror.mirror(seq_of(l).unwrap(), l.clone());
        }
        assert_eq!(mirror.next_seq(), there.next_seq());
        assert_eq!(mirror.replay(1, true), Replay::Lines(lines.clone()));
        // from inside its folded part: start again, as from there; from its tail: the same lines
        assert_eq!(mirror.replay(2, true), Replay::Reset);
        let from = there.next_seq() - 2;
        assert_eq!(mirror.replay(from, true), there.replay(from, true));
        // it folds as the log there does: the same lines for a window from 1
        mirror.fold();
        there.fold();
        assert_eq!(mirror.replay(1, true), there.replay(1, true));
    }

    #[test]
    fn attaching_from_inside_the_fold_starts_again() {
        let mut log = Log::memory();
        log_of(turn(), &mut log);
        log.fold();
        log_of(vec![Event::Prompt("again".into()), chunk("agent_message_chunk", "x")], &mut log);
        let upto = log.upto;
        let seqs = |r: Replay| match r {
            Replay::Lines(l) => l.iter().map(|l| seq_of(l).unwrap()).collect::<Vec<_>>(),
            Replay::Reset => vec![],
        };
        let all = seqs(log.replay(1, true));
        assert_eq!(all.len(), log.folded.len() + 2);
        assert_eq!(seqs(log.replay(upto + 1, true)), [upto + 1, upto + 2]);
        assert_eq!(seqs(log.replay(upto + 2, true)), [upto + 2]);
        assert_eq!(seqs(log.replay(upto + 3, true)), Vec::<u64>::new());
        assert_eq!(log.replay(3, true), Replay::Reset);
        // an older window: the folded lines from there on
        assert!(seqs(log.replay(3, false)).iter().all(|s| *s >= 3));
    }
}
