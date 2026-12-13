//! The model API trace of a session: the lines Hermes's `api-trace` plugin (`hermes-plugin/api-trace`) writes
//! to `plugin-data/api-trace/events.jsonl`, followed on the agent's host (through the agent's own ssh when it
//! runs over ssh, filtered to the session there) and folded into rows: a `Turn` where a prompt starts, then
//! one `Call` per model request with its response or error and the tool runs it asked for.

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::process::{ChildStdin, Command, Stdio};

use async_channel::Sender;
use serde_json::Value;

use crate::acp::Event;
use crate::thread::Change;

pub struct Turn {
    pub user: String,
    pub answer: Option<String>,
    /// when it started and ended, seconds since the epoch (the lines' `t`)
    pub start: Option<f64>,
    pub end: Option<f64>,
}

pub struct Call {
    pub req: String,
    /// the `api_req` line: model, sizes, `base` / `new` messages, system prompt hash
    pub request: Value,
    /// the `api_res` line: timing, usage, text, reasoning, tool calls
    pub response: Option<Value>,
    /// the last `api_err` line
    pub error: Option<Value>,
    pub runs: Vec<Run>,
}

pub struct Run {
    pub id: String,
    pub name: String,
    pub args: Value,
    /// the `tool_start` line's `t`
    pub start: Option<f64>,
    /// the `tool_end` line: status, ms, result
    pub end: Option<Value>,
}

pub enum Item {
    Turn(Turn),
    Call(Call),
}

/// One row of the API tree as it is drawn: the item's index, and for a turn row its number
/// counting from the session's first turn.
pub struct Row {
    pub index: usize,
    pub turn: Option<usize>,
    pub last: bool,
}

/// A turn's block in the tree: its header (index and number), then the calls under it.
type Block = (Option<(usize, usize)>, Vec<usize>);

#[derive(Default)]
pub struct ApiTrace {
    pub items: Vec<Item>,
    /// system prompts by hash: a request carries its prompt only when it changed
    pub prompts: HashMap<String, String>,
}

impl ApiTrace {
    /// Folds one line in: the row it added (`new`) or changed, None for lines it does not show.
    pub fn apply(&mut self, line: &str) -> Option<Change> {
        let v: Value = serde_json::from_str(line).ok()?;
        let req = str_of(&v, "req");
        match v.get("ev")?.as_str()? {
            "turn_start" => Some(self.push(Item::Turn(Turn { user: content_text(&v["user"]), answer: None, start: v["t"].as_f64(), end: None }))),
            "turn_end" => {
                let i = self.items.iter().rposition(|i| matches!(i, Item::Turn(_)))?;
                if let Item::Turn(t) = &mut self.items[i] {
                    t.answer = Some(content_text(&v["answer"]));
                    t.end = v["t"].as_f64();
                }
                Some(Change { index: i, new: false })
            }
            "api_req" => {
                if let (Some(h), Some(p)) = (v.get("sys_hash").and_then(Value::as_str), v.get("sys").and_then(Value::as_str)) {
                    self.prompts.insert(h.to_string(), p.to_string());
                }
                Some(self.push(Item::Call(Call { req, request: v, response: None, error: None, runs: vec![] })))
            }
            "api_res" | "api_err" => {
                let i = self.call_of(&req)?;
                if let Item::Call(c) = &mut self.items[i] {
                    if v["ev"] == "api_res" {
                        c.response = Some(v);
                    } else {
                        c.error = Some(v);
                    }
                }
                Some(Change { index: i, new: false })
            }
            "tool_start" => {
                let i = self.call_of(&req)?;
                if let Item::Call(c) = &mut self.items[i] {
                    c.runs.push(Run { id: str_of(&v, "id"), name: str_of(&v, "name"), args: v["args"].clone(), start: v["t"].as_f64(), end: None });
                }
                Some(Change { index: i, new: false })
            }
            "tool_end" => {
                let i = self.call_of(&req)?;
                if let Item::Call(c) = &mut self.items[i] {
                    let (id, name) = (str_of(&v, "id"), str_of(&v, "name"));
                    let run = c.runs.iter_mut().find(|r| r.end.is_none() && if id.is_empty() { r.name == name } else { r.id == id })?;
                    run.end = Some(v);
                }
                Some(Change { index: i, new: false })
            }
            _ => None,
        }
    }

    fn push(&mut self, item: Item) -> Change {
        self.items.push(item);
        Change { index: self.items.len() - 1, new: true }
    }

    /// The latest call with this request id (a retried request is a new row with the same id).
    fn call_of(&self, req: &str) -> Option<usize> {
        self.items.iter().rposition(|i| matches!(i, Item::Call(c) if c.req == req))
    }

    pub fn calls(&self) -> usize {
        self.items.iter().filter(|i| matches!(i, Item::Call(_))).count()
    }

    /// The tree's rows, newest turn first, each turn's calls under it in the order they were
    /// made; `more` earlier calls (beyond the newest turn's) are shown too. A turn's header is a
    /// row when the newest turn it is, when one of its calls shows, or when every call from it on
    /// is shown (a turn the model was never called in). The calls left hidden come second, for
    /// the "N earlier calls" row (a click reveals 10 more).
    pub fn rows(&self, more: usize) -> (Vec<Row>, usize) {
        let n = self.items.len();
        if n == 0 {
            return (vec![], 0);
        }
        // the calls shown: everything of the newest turn, then the newest `more` earlier ones
        let newest = self.items.iter().rposition(|i| matches!(i, Item::Turn(_))).unwrap_or(0);
        let mut shown = vec![false; n];
        let mut left = more;
        for i in (0..n).rev() {
            if let Item::Call(_) = &self.items[i]
                && (i >= newest || left > 0)
            {
                shown[i] = true;
                if i < newest {
                    left -= 1;
                }
            }
        }
        // calls at or after each index, shown or in all: a turn is "passed by" when they match
        let mut calls_at = vec![0usize; n + 1];
        let mut shown_at = vec![0usize; n + 1];
        for i in 0..n {
            let call = matches!(&self.items[i], Item::Call(_));
            calls_at[i + 1] = calls_at[i] + call as usize;
            shown_at[i + 1] = shown_at[i] + (call && shown[i]) as usize;
        }
        // a turn's block: its header (index and number), then the calls under it; one headerless
        // block for the calls that came before the first turn
        let mut blocks: Vec<Block> = Vec::new();
        let mut turn_no = 0usize;
        for (i, item) in self.items.iter().enumerate() {
            match item {
                Item::Turn(_) => {
                    turn_no += 1;
                    blocks.push((Some((i, turn_no)), vec![]));
                }
                Item::Call(_) => {
                    if blocks.is_empty() {
                        blocks.push((None, vec![]));
                    }
                    blocks.last_mut().unwrap().1.push(i);
                }
            }
        }
        let mut rows = vec![];
        for (head, calls) in blocks.iter().rev() {
            if let Some((h, no)) = head {
                let any = calls.iter().any(|&c| shown[c]);
                let passed = calls_at[n] - calls_at[*h] == shown_at[n] - shown_at[*h];
                if any || passed {
                    rows.push(Row { index: *h, turn: Some(*no), last: false });
                }
            }
            rows.extend(calls.iter().filter(|&&c| shown[c]).map(|&c| Row { index: c, turn: None, last: false }));
        }
        if let Some(row) = rows.last_mut() {
            row.last = true;
        }
        (rows, calls_at[n] - shown_at[n])
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Style {
    Heading,
    Mono,
    Prose,
    Thought,
    Error,
    /// a source of the system prompt: `title` its name, `label` what changed, `body` its text as sent
    Source,
    /// a line diff (`title` and `label` as a source's): each line of `body` starts with ' ', '+', '-' or '@'
    Diff,
    /// a tool on offer: `title` its name, `body` its description, `detail` its parameters (JSON); opens on a click
    Tool,
    /// a line of explanation, `body` only
    Note,
}

/// One block of an opened call: a title line and its text, cut to `lines` until it is clicked open.
pub struct Section {
    pub title: String,
    pub body: String,
    pub style: Style,
    pub lines: usize,
    /// beside the title, quieter: "Updated", "Added"
    pub label: String,
    /// what an opened tool shows under its description
    pub detail: String,
}

impl Section {
    pub fn new(style: Style, title: impl Into<String>, body: impl Into<String>, lines: usize) -> Self {
        Section { title: title.into(), body: body.into(), style, lines, label: String::new(), detail: String::new() }
    }

    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = label.into();
        self
    }

    pub fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = detail.into();
        self
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CallState {
    Waiting,
    Done,
    Failed,
}

pub struct RunSummary {
    /// None while it runs
    pub ok: Option<bool>,
    pub name: String,
    pub brief: String,
}

/// What a closed call row shows.
pub struct CallSummary {
    pub n: u64,
    pub model: String,
    pub timing: String,
    pub tokens: String,
    pub finish: String,
    pub state: CallState,
    pub runs: Vec<RunSummary>,
}

impl ApiTrace {
    pub fn summary(&self, c: &Call) -> CallSummary {
        let r = &c.request;
        let mut model = str_of(r, "model");
        if r["retry"].as_u64().unwrap_or(0) > 0 {
            model.push_str(&format!(" · retry {}", r["retry"]));
        }
        let (timing, tokens, finish, state) = match (&c.response, &c.error) {
            (Some(res), _) => {
                let mut timing = secs(&res["duration"]);
                if res["ttfb"].is_number() {
                    timing.push_str(&format!(" · first token {}", secs(&res["ttfb"])));
                }
                (timing, usage_text(&res["usage"]), str_of(res, "finish"), CallState::Done)
            }
            (None, Some(err)) => {
                let status = err["status"].as_u64().map(|s| format!("{s} ")).unwrap_or_default();
                (secs(&err["duration"]), String::new(), format!("error {status}{}", str_of(err, "reason")), CallState::Failed)
            }
            (None, None) => ("waiting…".into(), format!("~{} tokens", k(r["approx_tokens"].as_u64().unwrap_or(0))), String::new(), CallState::Waiting),
        };
        let runs = c
            .runs
            .iter()
            .map(|run| {
                let end = run.end.as_ref();
                RunSummary {
                    ok: end.map(|e| e["status"] == "ok"),
                    name: run.name.clone(),
                    brief: brief(&run.args),
                }
            })
            .collect();
        CallSummary { n: r["n"].as_u64().unwrap_or(0), model, timing, tokens, finish, state, runs }
    }

    /// An opened call: what was sent (only what is new since the last request), what came back, the tools run.
    #[cfg(test)]
    pub fn sections(&self, c: &Call) -> Vec<Section> {
        let mut out = self.request_sections(c);
        out.extend(self.response_sections(c));
        if !c.runs.is_empty() {
            out.push(Section::new(Style::Heading, format!("TOOLS RUN · {}", c.runs.len()), "", 0));
        }
        out.extend(c.runs.iter().map(run_section));
        out
    }

    /// What a call sent: the messages new since the request before it, and the tools it offered.
    pub fn request_sections(&self, c: &Call) -> Vec<Section> {
        use Style::*;
        let r = &c.request;
        let new = r["new"].as_array().map(Vec::as_slice).unwrap_or(&[]);
        let mut out = vec![Section::new(
            Heading,
            format!(
                "REQUEST · {} messages: {} as before, {} new · {} tools · ~{} tokens · {} {}",
                r["msgs"].as_u64().unwrap_or(0),
                r["base"].as_u64().unwrap_or(0),
                new.len(),
                r["tools"].as_u64().unwrap_or(0),
                k(r["approx_tokens"].as_u64().unwrap_or(0)),
                str_of(r, "provider"),
                str_of(r, "api_mode"),
            ),
            "",
            0,
        )];
        for m in new {
            if let Some(h) = m.get("sys_ref").and_then(Value::as_str) {
                let prompt = self.prompts.get(h).map(String::as_str).unwrap_or("(this prompt was sent before the trace started)");
                out.push(Section::new(Mono, format!("system prompt · {} chars", prompt.chars().count()), prompt, 4));
                continue;
            }
            let content = content_text(&m["content"]);
            match m["role"].as_str().unwrap_or("?") {
                "assistant" => {
                    let calls: Vec<String> = m["tool_calls"].as_array().map(|a| a.iter().map(call_name).collect()).unwrap_or_default();
                    let mut title = "assistant (the earlier response, sent back)".to_string();
                    if let Some(n) = m["reasoning_content"].as_str().map(|s| s.chars().count()).filter(|n| *n > 0) {
                        title.push_str(&format!(" · reasoning {n} chars"));
                    }
                    if !calls.is_empty() {
                        title.push_str(&format!(" · calls {}", calls.join(", ")));
                    }
                    out.push(Section::new(Prose, title, content, 3));
                }
                "tool" => {
                    let id = str_of(m, "tool_call_id");
                    let name = self.tool_name(&id).unwrap_or("tool");
                    out.push(Section::new(Mono, format!("{name} result"), readable(&content), 12));
                }
                "user" => out.push(Section::new(Prose, "user", content, 20)),
                role => out.push(Section::new(Mono, role.to_string(), content, 12)),
            }
        }
        if let Some(names) = r["tool_names"].as_array() {
            let names: Vec<&str> = names.iter().filter_map(Value::as_str).collect();
            out.push(Section::new(Prose, format!("tools offered · {}", names.len()), names.join(", "), 4));
        }
        out
    }

    /// What came back: the response's reasoning, text and tool calls, or the error.
    pub fn response_sections(&self, c: &Call) -> Vec<Section> {
        use Style::*;
        let mut out = vec![];
        if let Some(res) = &c.response {
            let usage = &res["usage"];
            out.push(Section::new(
                Heading,
                format!("RESPONSE · {} · {} · {}", str_of(res, "finish"), str_of(res, "model"), usage_text(usage)),
                "",
                0,
            ));
            let reasoning = content_text(&res["reasoning"]);
            if !reasoning.is_empty() {
                out.push(Section::new(Thought, format!("reasoning · {} chars", reasoning.chars().count()), reasoning, 8));
            }
            let content = content_text(&res["content"]);
            if !content.is_empty() {
                out.push(Section::new(Prose, "text", content, 30));
            }
            if let Some(calls) = res["tool_calls"].as_array().filter(|a| !a.is_empty()) {
                let names: Vec<String> = calls.iter().map(call_name).collect();
                out.push(Section::new(Prose, format!("tool calls · {}", names.join(", ")), "", 0));
            }
        }
        if let Some(err) = &c.error {
            let status = err["status"].as_u64().map(|s| format!(" {s}")).unwrap_or_default();
            let retry = match (err["retry"].as_u64(), err["max_retries"].as_u64()) {
                (Some(n), Some(max)) => format!(" · retry {n}/{max}"),
                _ => String::new(),
            };
            let message = err["error"].get("message").map(content_text).unwrap_or_else(|| err["error"].to_string());
            out.push(Section::new(Error, format!("ERROR{status} · {}{retry}", str_of(err, "reason")), message, 12));
        }
        out
    }

    /// The name of a tool call by its id, from the runs seen so far.
    fn tool_name(&self, id: &str) -> Option<&str> {
        self.items.iter().rev().find_map(|i| match i {
            Item::Call(c) => c.runs.iter().find(|r| r.id == id).map(|r| r.name.as_str()),
            Item::Turn(_) => None,
        })
    }
}

/// A tool run: its arguments, then its result (or error) once it ended.
pub fn run_section(run: &Run) -> Section {
    let args = readable(&serde_json::to_string(&run.args).unwrap_or_default());
    match &run.end {
        Some(end) => {
            let ms = end["ms"].as_f64().map(|ms| format!(" · {:.1}s", ms / 1000.0)).unwrap_or_default();
            let result = content_text(&end["result"]);
            let mut body = format!("{args}\n──\n{}", readable(&result));
            let error = content_text(&end["error"]);
            if !error.is_empty() {
                body.push_str(&format!("\n{} {error}", str_of(end, "error_type")));
            }
            let style = if end["status"] == "ok" { Style::Mono } else { Style::Error };
            Section::new(style, format!("{} · {}{ms}", run.name, str_of(end, "status")), body, 16)
        }
        None => Section::new(Style::Mono, format!("{} · running", run.name), args, 16),
    }
}

pub(crate) fn call_name(tc: &Value) -> String {
    tc.pointer("/function/name").or_else(|| tc.get("name")).and_then(Value::as_str).unwrap_or("?").to_string()
}

/// A tool's arguments in a few words: its command or path when it has one.
pub(crate) fn brief(args: &Value) -> String {
    for key in ["command", "path", "query", "url", "code"] {
        if let Some(s) = args.get(key).and_then(Value::as_str) {
            return s.lines().next().unwrap_or("").chars().take(90).collect();
        }
    }
    serde_json::to_string(args).unwrap_or_default().chars().take(90).collect()
}

/// JSON text made readable: an object as `key: value` lines, long string values on lines of their own.
pub fn readable(text: &str) -> String {
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(m)) => m
            .iter()
            .filter(|(_, v)| !v.is_null())
            .map(|(k, v)| match v {
                Value::String(s) if s.contains('\n') => format!("{k}:\n{s}"),
                Value::String(s) => format!("{k}: {s}"),
                other => format!("{k}: {other}"),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => text.to_string(),
    }
}

/// "in 14.7k (14.6k cached) · out 369 (think 322)"
pub(crate) fn usage_text(u: &Value) -> String {
    let n = |key: &str| u[key].as_u64().unwrap_or(0);
    if !u.is_object() {
        return String::new();
    }
    let input = if n("prompt_tokens") > 0 { n("prompt_tokens") } else { n("input_tokens") + n("cache_read_tokens") };
    let mut s = format!("in {}", k(input));
    if n("cache_read_tokens") > 0 {
        s.push_str(&format!(" ({} cached)", k(n("cache_read_tokens"))));
    }
    s.push_str(&format!(" · out {}", k(n("output_tokens"))));
    if n("reasoning_tokens") > 0 {
        s.push_str(&format!(" (think {})", k(n("reasoning_tokens"))));
    }
    s
}

pub(crate) fn k(x: u64) -> String {
    if x >= 1000 { format!("{:.1}k", x as f64 / 1000.0) } else { x.to_string() }
}

fn secs(v: &Value) -> String {
    v.as_f64().map(|s| format!("{s:.2}s")).unwrap_or_default()
}

pub fn str_of(v: &Value, key: &str) -> String {
    v.get(key).and_then(Value::as_str).unwrap_or("").to_string()
}

/// A message's content as text: strings as they are, the text of parts, other parts as `[type]`.
pub fn content_text(c: &Value) -> String {
    match c {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        Value::Array(parts) => parts
            .iter()
            .map(|p| match p.get("text").and_then(Value::as_str) {
                Some(t) => t.to_string(),
                None => format!("[{}]", p.get("type").and_then(Value::as_str).unwrap_or("part")),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        other => other.to_string(),
    }
}

/// Stops a trace follower when dropped: its stdin closes, `read` returns, and `kill 0` ends the pipeline.
pub struct Follower(#[allow(dead_code)] ChildStdin);

/// Starts following the trace lines of `session`, each sent as `Event::Api`. The follower runs on the
/// agent's host when the agent command is `ssh ... HOST ...`, else here; it runs until the returned
/// `Follower` is dropped or this process ends. A session can end long before the service does, and a
/// quiet trace never wakes the reader, so the session must hold the `Follower` to stop it.
pub fn follow(agent: &[String], session: &str, events: Sender<Event>) -> Option<Follower> {
    if session.is_empty() || !session.chars().all(|c| c.is_ascii_alphanumeric() || "-_.:".contains(c)) {
        return None;
    }
    // `read` waits for our end of stdin to close; `kill 0` then stops the pipeline with its shell.
    let script = format!(
        "tail -n +1 -F \"${{HERMES_HOME:-$HOME/.hermes}}/plugin-data/api-trace/events.jsonl\" 2>/dev/null \
         | grep --line-buffered -F '\"sid\": \"{session}\"' & read x; kill 0"
    );
    let mut cmd = match ssh_prefix(agent) {
        Some(prefix) => {
            let mut c = Command::new(&prefix[0]);
            c.args(&prefix[1..]).arg(&script);
            c
        }
        None => {
            use std::os::unix::process::CommandExt as _;
            let mut c = Command::new("sh");
            // a process group of its own, so `kill 0` stops only the follower
            c.arg("-c").arg(&script).process_group(0);
            c
        }
    };
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = cmd.spawn().ok()?;
    let (Some(stdout), Some(stdin)) = (child.stdout.take(), child.stdin.take()) else {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    };
    let _ = std::thread::Builder::new().name("api-trace".into()).spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if events.send_blocking(Event::Api(line)).is_err() {
                break;
            }
        }
        // not kill(): that would stop only the shell and leave tail and grep behind
        let _ = child.wait();
    });
    Some(Follower(stdin))
}

/// Where the agent runs: the ssh host of an agent command run through ssh, else "local".
pub fn host(agent: &[String]) -> String {
    ssh_prefix(agent).and_then(|p| p.last().cloned()).unwrap_or_else(|| "local".into())
}

/// `ssh [options] HOST` of an agent command run through ssh, without the remote command.
pub(crate) fn ssh_prefix(agent: &[String]) -> Option<Vec<String>> {
    let name = std::path::Path::new(agent.first()?).file_name()?.to_str()?;
    if name != "ssh" {
        return None;
    }
    let takes_value = "BbcDEeFIiJLlmOopQRSWw";
    let mut i = 1;
    while i < agent.len() {
        let a = &agent[i];
        if a == "--" {
            i += 1;
            break;
        }
        if !a.starts_with('-') || a.len() < 2 {
            break;
        }
        let takes_next = a.len() == 2 && takes_value.contains(&a[1..]);
        i += if takes_next { 2 } else { 1 };
    }
    (i < agent.len()).then(|| agent[..=i].to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn the_ssh_prefix_ends_at_the_host() {
        assert_eq!(ssh_prefix(&args("ssh -T hp /home/me/.local/bin/hermes-acp")), Some(args("ssh -T hp")));
        assert_eq!(ssh_prefix(&args("ssh -p 2222 -o BatchMode=yes me@box hermes-acp --x")), Some(args("ssh -p 2222 -o BatchMode=yes me@box")));
        assert_eq!(ssh_prefix(&args("/usr/bin/ssh hp")), Some(args("/usr/bin/ssh hp")));
        assert_eq!(ssh_prefix(&args("hermes-acp")), None);
        assert_eq!(ssh_prefix(&args("ssh -T")), None);
    }

    #[test]
    fn lines_fold_into_turns_calls_and_runs() {
        let mut t = ApiTrace::default();
        let lines = [
            r#"{"ev":"turn_start","req":"","user":"hi"}"#,
            r#"{"ev":"api_req","req":"a:api:1","sys_hash":"h","sys":"You are","base":0,"new":[]}"#,
            r#"{"ev":"tool_start","req":"a:api:1","id":"c1","name":"terminal","args":{"command":"ls"}}"#,
            r#"{"ev":"api_res","req":"a:api:1","finish":"tool_calls"}"#,
            r#"{"ev":"tool_end","req":"a:api:1","id":"c1","name":"terminal","status":"ok","result":"x"}"#,
            r#"{"ev":"api_req","req":"a:api:2","sys_hash":"h","base":2,"new":[]}"#,
            r#"{"ev":"api_err","req":"a:api:2","status":429}"#,
            r#"{"ev":"turn_end","req":"","answer":"done"}"#,
        ];
        let changes: Vec<_> = lines.iter().map(|l| t.apply(l).map(|c| (c.index, c.new))).collect();
        assert_eq!(changes, [Some((0, true)), Some((1, true)), Some((1, false)), Some((1, false)), Some((1, false)), Some((2, true)), Some((2, false)), Some((0, false))]);
        assert_eq!(t.prompts.get("h").map(String::as_str), Some("You are"));
        let Item::Call(c) = &t.items[1] else { panic!() };
        assert!(c.response.is_some() && c.runs[0].end.is_some());
        let Item::Call(c) = &t.items[2] else { panic!() };
        assert!(c.error.is_some() && c.response.is_none());
        let Item::Turn(turn) = &t.items[0] else { panic!() };
        assert_eq!(turn.answer.as_deref(), Some("done"));
    }

    #[test]
    fn a_call_reads_as_a_summary_and_sections() {
        let mut t = ApiTrace::default();
        for l in [
            r#"{"ev":"api_req","req":"a:api:1","n":1,"model":"m","msgs":2,"tools":3,"approx_tokens":3829,"sys_hash":"h","sys":"You are Hermes","base":0,"new":[{"role":"system","sys_ref":"h"},{"role":"user","content":"list it"}]}"#,
            r#"{"ev":"tool_start","req":"a:api:1","id":"c1","name":"terminal","args":{"command":"ls && cat a.txt"}}"#,
            r#"{"ev":"api_res","req":"a:api:1","duration":4.056,"ttfb":0.664,"finish":"tool_calls","model":"m","usage":{"input_tokens":119,"output_tokens":369,"cache_read_tokens":14592,"reasoning_tokens":322,"prompt_tokens":14711},"reasoning":"think","tool_calls":[{"id":"c1","function":{"name":"terminal","arguments":"{}"}}]}"#,
            r#"{"ev":"tool_end","req":"a:api:1","id":"c1","name":"terminal","status":"ok","ms":3386,"result":"{\"output\": \"a.txt\\nalpha\", \"exit_code\": 0, \"error\": null}"}"#,
            r#"{"ev":"api_req","req":"a:api:2","n":2,"model":"m","sys_hash":"h","base":2,"new":[{"role":"tool","tool_call_id":"c1","content":"{\"output\": \"a.txt\"}"}]}"#,
        ] {
            t.apply(l);
        }
        let Item::Call(c) = &t.items[0] else { panic!() };
        let s = t.summary(c);
        assert_eq!((s.timing.as_str(), s.tokens.as_str(), s.state), ("4.06s · first token 0.66s", "in 14.7k (14.6k cached) · out 369 (think 322)", CallState::Done));
        assert_eq!((s.runs[0].ok, s.runs[0].brief.as_str()), (Some(true), "ls && cat a.txt"));
        let titles: Vec<String> = t.sections(c).into_iter().map(|s| s.title).collect();
        assert_eq!(titles[1], "system prompt · 14 chars");
        assert_eq!(titles[2], "user");
        assert!(titles.iter().any(|t| t == "tool calls · terminal"));
        let run = t.sections(c).into_iter().find(|s| s.title.starts_with("terminal · ok")).unwrap();
        // keys keep their order (serde_json's preserve_order is on through a dependency)
        assert_eq!(run.body, "command: ls && cat a.txt\n──\noutput:\na.txt\nalpha\nexit_code: 0");
        let Item::Call(c2) = &t.items[1] else { panic!() };
        assert_eq!(t.sections(c2)[1].title, "terminal result");
        assert_eq!(t.summary(c2).state, CallState::Waiting);
    }

    #[test]
    fn the_tree_lists_the_newest_turn_first_and_reveals_earlier_calls() {
        let mut t = ApiTrace::default();
        for l in [
            r#"{"ev":"turn_start","req":"","user":"first"}"#,
            r#"{"ev":"api_req","req":"a:1","n":1,"model":"m","base":0,"new":[]}"#,
            r#"{"ev":"api_req","req":"a:2","n":2,"model":"m","base":0,"new":[]}"#,
            r#"{"ev":"turn_end","req":"","answer":"one"}"#,
            r#"{"ev":"turn_start","req":"","user":"second"}"#,
            r#"{"ev":"api_req","req":"a:3","n":3,"model":"m","base":0,"new":[]}"#,
            r#"{"ev":"api_req","req":"a:4","n":4,"model":"m","base":0,"new":[]}"#,
        ] {
            t.apply(l);
        }
        // the newest turn first, its calls in the order made; the first turn's calls behind "earlier"
        let (rows, hidden) = t.rows(0);
        let shown: Vec<(usize, Option<usize>)> = rows.iter().map(|r| (r.index, r.turn)).collect();
        assert_eq!(shown, [(3, Some(2)), (4, None), (5, None)]);
        assert_eq!(hidden, 2);
        assert!(rows.last().unwrap().last && rows.iter().filter(|r| r.last).count() == 1);
        // a click reveals 10 earlier calls: the first turn comes back whole, numbered 1
        let (rows, hidden) = t.rows(10);
        let shown: Vec<(usize, Option<usize>)> = rows.iter().map(|r| (r.index, r.turn)).collect();
        assert_eq!(shown, [(3, Some(2)), (4, None), (5, None), (0, Some(1)), (1, None), (2, None)]);
        assert_eq!(hidden, 0);
        assert!(rows.last().unwrap().last);
    }

    #[test]
    fn a_turn_the_model_never_ran_in_keeps_its_header_when_nothing_is_hidden() {
        let mut t = ApiTrace::default();
        for l in [
            r#"{"ev":"turn_start","req":"","user":"no calls"}"#,
            r#"{"ev":"turn_end","req":"","answer":"none"}"#,
            r#"{"ev":"turn_start","req":"","user":"with a call"}"#,
            r#"{"ev":"api_req","req":"a:1","n":1,"model":"m","base":0,"new":[]}"#,
        ] {
            t.apply(l);
        }
        // the newest turn's only call shows, so nothing is hidden and the bare turn keeps its header
        let (rows, hidden) = t.rows(0);
        assert_eq!(hidden, 0);
        let shown: Vec<(usize, Option<usize>)> = rows.iter().map(|r| (r.index, r.turn)).collect();
        assert_eq!(shown, [(1, Some(2)), (2, None), (0, Some(1))]);
    }

    #[test]
    fn a_partly_revealed_turn_shows_its_header_and_the_newest_of_its_calls() {
        let mut t = ApiTrace::default();
        for l in [
            r#"{"ev":"turn_start","req":"","user":"many"}"#,
            r#"{"ev":"api_req","req":"a:1","n":1,"model":"m","base":0,"new":[]}"#,
            r#"{"ev":"api_req","req":"a:2","n":2,"model":"m","base":0,"new":[]}"#,
            r#"{"ev":"api_req","req":"a:3","n":3,"model":"m","base":0,"new":[]}"#,
            r#"{"ev":"turn_end","req":"","answer":"three"}"#,
            r#"{"ev":"turn_start","req":"","user":"newer"}"#,
            r#"{"ev":"api_req","req":"a:4","n":4,"model":"m","base":0,"new":[]}"#,
        ] {
            t.apply(l);
        }
        // one older call beyond the newest turn, the newest of the first turn's three
        let (rows, hidden) = t.rows(1);
        let shown: Vec<(usize, Option<usize>)> = rows.iter().map(|r| (r.index, r.turn)).collect();
        assert_eq!(shown, [(4, Some(2)), (5, None), (0, Some(1)), (3, None)]);
        assert_eq!(hidden, 2);
    }
}
