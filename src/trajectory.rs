//! A session's trajectory: its model API trace (`api.rs`) projected into one ledger, laid out the way
//! deepseek-harness's Trajectory view lays out agent activity. Turn by turn, in log order: the user's prompt,
//! then for each model request the system prompt and tools where they first show or change, what else came into
//! the prompt (a steering message, a note: CONTEXT), the request (`Request #n`, numbered across the session) and
//! the tool runs it asked for. Each record keeps its real start and duration. A timing overview
//! puts the same records on a time axis: model requests on one lane, split into the wait for the first
//! token and the decoding, tools below. A record still in flight has a start and no end, and no duration is
//! made up for it. A pure projection: nothing here draws, and the trace is never changed.

use std::collections::HashMap;

use serde_json::Value;

use crate::api::{self, ApiTrace, Call, Item, Section, Style};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
    /// a message that came into the prompt from elsewhere than the user's prompt or a tool's result
    Context,
}

impl Role {
    pub fn label(self) -> &'static str {
        match self {
            Role::System => "SYSTEM",
            Role::User => "USER",
            Role::Assistant => "ASSISTANT",
            Role::Tool => "TOOL",
            Role::Context => "CONTEXT",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Live {
    Running,
    Done,
    Failed,
}

/// What a record stands for in the trace: indexes into `ApiTrace::items` (and a call's runs).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum At {
    User(usize),
    /// the system prompt or tool catalog as the call at this index sent it, when it changed
    System(usize),
    Call(usize),
    Run(usize, usize),
    /// a message of the call's `new` (its index there) that came into the prompt from elsewhere
    Context(usize, usize),
}

pub struct Record {
    pub at: At,
    pub role: Role,
    /// the turn it belongs to, from 1 (0 before the trace's first turn)
    pub turn: usize,
    /// "Request #3", a tool's name, "Initial system prompt", "steering"; empty for the user's prompt
    pub label: String,
    /// one or two lines of what it said or did
    pub text: String,
    /// tokens of a request; a tool's arguments go in `text`
    pub meta: String,
    /// seconds since the epoch
    pub start: Option<f64>,
    pub end: Option<f64>,
    /// a request's wait for its first token
    pub ttft: Option<f64>,
    pub live: Live,
    /// lowercase text search matches against: everything the record holds, not only what its row shows
    hay: String,
}

impl Record {
    pub fn duration(&self) -> Option<f64> {
        Some(self.end? - self.start?)
    }

    pub fn matches(&self, query: &str) -> bool {
        query.is_empty() || self.hay.contains(query)
    }
}

pub struct TurnHead {
    pub n: usize,
    pub start: Option<f64>,
    pub end: Option<f64>,
    pub requests: usize,
    pub tools: usize,
    pub failed: usize,
    pub input: u64,
    pub cached: u64,
    pub output: u64,
}

impl TurnHead {
    fn new(n: usize, start: Option<f64>) -> Self {
        TurnHead { n, start, end: None, requests: 0, tools: 0, failed: 0, input: 0, cached: 0, output: 0 }
    }

    /// "3 requests · 4 tools (1 failed) · 9.2s · in 27.6k (27.4k cached) · out 60"
    pub fn summary(&self) -> String {
        let plural = |n: usize, one: &str| format!("{n} {one}{}", if n == 1 { "" } else { "s" });
        let mut parts = vec![plural(self.requests, "request")];
        if self.tools > 0 {
            let failed = if self.failed > 0 { format!(" ({} failed)", self.failed) } else { String::new() };
            parts.push(format!("{}{failed}", plural(self.tools, "tool")));
        }
        if let (Some(s), Some(e)) = (self.start, self.end) {
            parts.push(dur(e - s));
        }
        if self.input + self.output > 0 {
            let cached = if self.cached > 0 { format!(" ({} cached)", api::k(self.cached)) } else { String::new() };
            parts.push(format!("in {}{cached} · out {}", api::k(self.input), api::k(self.output)));
        }
        parts.join(" · ")
    }
}

pub struct Trajectory {
    pub records: Vec<Record>,
    pub turns: Vec<TurnHead>,
    /// request numbers across the session, by the call's item index
    pub number: HashMap<usize, usize>,
}

impl Trajectory {
    pub fn turn(&self, n: usize) -> Option<&TurnHead> {
        self.turns.iter().find(|t| t.n == n)
    }

    pub fn find(&self, at: At) -> Option<usize> {
        self.records.iter().position(|r| r.at == at)
    }
}

/// Tokens a request used: (prompt tokens, of them read from the cache, output tokens).
fn usage(c: &Call) -> (u64, u64, u64) {
    let Some(u) = c.response.as_ref().map(|r| &r["usage"]) else { return (0, 0, 0) };
    let n = |key: &str| u[key].as_u64().unwrap_or(0);
    let input = if n("prompt_tokens") > 0 { n("prompt_tokens") } else { n("input_tokens") + n("cache_read_tokens") };
    (input, n("cache_read_tokens"), n("output_tokens"))
}

fn tool_names(c: &Call) -> Option<Vec<String>> {
    c.request["tool_names"].as_array().map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect())
}

fn one_line(text: &str, max: usize) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > max { format!("{}…", flat.chars().take(max).collect::<String>()) } else { flat }
}

pub fn call_start(c: &Call) -> Option<f64> {
    c.request["started"].as_f64().or_else(|| c.request["t"].as_f64())
}

fn call_end(c: &Call) -> Option<f64> {
    let start = call_start(c);
    match (&c.response, &c.error) {
        (Some(r), _) => start.zip(r["duration"].as_f64()).map(|(s, d)| s + d).or_else(|| r["t"].as_f64()),
        (None, Some(e)) => start.zip(e["duration"].as_f64()).map(|(s, d)| s + d).or_else(|| e["t"].as_f64()),
        (None, None) => None,
    }
}

fn run_end(run: &api::Run) -> Option<f64> {
    let end = run.end.as_ref()?;
    end["t"].as_f64().or_else(|| Some(run.start? + end["ms"].as_f64()? / 1000.0))
}

/// Folds the trace into records, turn by turn.
pub fn project(trace: &ApiTrace) -> Trajectory {
    let mut records = vec![];
    let mut turns: Vec<TurnHead> = vec![];
    let mut number = HashMap::new();
    let mut turn = 0;
    let mut last_sys: Option<String> = None;
    let mut last_tools: Option<Vec<String>> = None;
    // the turn's prompt, and whether a request has sent it yet
    let mut prompt = String::new();
    let mut prompt_sent = false;
    for (ix, item) in trace.items.iter().enumerate() {
        match item {
            Item::Turn(t) => {
                prompt = t.user.trim().to_string();
                prompt_sent = false;
                turn = turns.last().map_or(0, |h| h.n) + 1;
                let mut head = TurnHead::new(turn, t.start);
                head.end = t.end;
                turns.push(head);
                records.push(Record {
                    at: At::User(ix),
                    role: Role::User,
                    turn,
                    label: String::new(),
                    text: one_line(&t.user, 400),
                    meta: String::new(),
                    start: t.start,
                    end: None,
                    ttft: None,
                    live: Live::Done,
                    hay: format!("{}\n{}", t.user, t.answer.as_deref().unwrap_or("")).to_lowercase(),
                });
            }
            Item::Call(c) => {
                if turns.is_empty() {
                    turns.push(TurnHead::new(0, call_start(c)));
                }
                let n = number.len() + 1;
                number.insert(ix, n);
                let start = call_start(c);
                // the system prompt and the tools on offer, where they first show or change
                let sys = c.request["sys_hash"].as_str().map(String::from);
                let tools = tool_names(c);
                let sys_changed = sys.is_some() && sys != last_sys;
                let tools_changed = tools.is_some() && tools != last_tools;
                if sys_changed || tools_changed {
                    let text = system_change(trace, last_sys.as_deref(), sys.as_deref().filter(|_| sys_changed), last_tools.as_deref(), tools.as_deref().filter(|_| tools_changed));
                    let sys_text = sys.as_ref().and_then(|h| trace.prompts.get(h)).map(String::as_str).unwrap_or("");
                    // harness's names for the record
                    let label = match (last_sys.is_none() && last_tools.is_none(), sys_changed, tools_changed) {
                        (true, ..) => "Initial system prompt",
                        (false, true, true) => "System prompt and tools updated",
                        (false, true, false) => "System prompt updated",
                        (false, false, _) => "Tools updated",
                    };
                    records.push(Record {
                        at: At::System(ix),
                        role: Role::System,
                        turn,
                        label: label.into(),
                        hay: format!("system {text}\n{sys_text}\n{}", tools.as_deref().unwrap_or(&[]).join(" ")).to_lowercase(),
                        text,
                        meta: String::new(),
                        start,
                        end: None,
                        ttft: None,
                        live: Live::Done,
                    });
                }
                if sys.is_some() {
                    last_sys = sys;
                }
                if tools.is_some() {
                    last_tools = tools;
                }

                // what else came into the prompt, before the request that sent it
                let new = c.request["new"].as_array().map(Vec::as_slice).unwrap_or(&[]);
                // what a request adds after the model's last message: the turn's prompt, the tools' results and
                // anything injected (earlier messages are history a new process sends again)
                let after = new.iter().rposition(|m| m["role"] == "assistant").map_or(0, |i| i + 1);
                for (mi, m) in new.iter().enumerate().skip(after) {
                    let Some((label, text)) = injected(m, &prompt, &mut prompt_sent) else { continue };
                    records.push(Record {
                        at: At::Context(ix, mi),
                        role: Role::Context,
                        turn,
                        hay: format!("context {label}\n{text}").to_lowercase(),
                        label: label.into(),
                        text: one_line(&text, 400),
                        meta: String::new(),
                        start,
                        end: None,
                        ttft: None,
                        live: Live::Done,
                    });
                }

                let (live, text) = match (&c.response, &c.error) {
                    (Some(res), _) => {
                        let content = api::content_text(&res["content"]);
                        let calls: Vec<String> = res["tool_calls"].as_array().map(|a| a.iter().map(api::call_name).collect()).unwrap_or_default();
                        let reasoning = api::content_text(&res["reasoning"]);
                        let text = if !content.trim().is_empty() {
                            one_line(&content, 400)
                        } else if !calls.is_empty() {
                            format!("calls {}", calls.join(", "))
                        } else if !reasoning.trim().is_empty() {
                            one_line(&reasoning, 400)
                        } else {
                            format!("({})", api::str_of(res, "finish"))
                        };
                        (Live::Done, text)
                    }
                    (None, Some(err)) => {
                        let status = err["status"].as_u64().map(|s| format!(" {s}")).unwrap_or_default();
                        let message = err["error"].get("message").map(api::content_text).unwrap_or_default();
                        (Live::Failed, one_line(&format!("error{status} · {} {message}", api::str_of(err, "reason")), 400))
                    }
                    (None, None) => (Live::Running, "waiting for the model…".into()),
                };
                let (input, cached, output) = usage(c);
                let mut meta = c.response.as_ref().map(|r| api::usage_text(&r["usage"])).unwrap_or_default();
                if meta.is_empty() && live == Live::Running {
                    meta = format!("~{} tokens sent", api::k(c.request["approx_tokens"].as_u64().unwrap_or(0)));
                }
                let mut hay = format!("request #{n} {text}");
                if let Some(res) = &c.response {
                    hay.push_str(&format!("\n{}\n{}", api::content_text(&res["content"]), api::content_text(&res["reasoning"])));
                }
                for m in c.request["new"].as_array().map(Vec::as_slice).unwrap_or(&[]) {
                    hay.push('\n');
                    hay.push_str(&api::content_text(&m["content"]));
                }
                records.push(Record {
                    at: At::Call(ix),
                    role: Role::Assistant,
                    turn,
                    label: format!("Request #{n}"),
                    text,
                    meta,
                    start,
                    end: call_end(c),
                    ttft: c.response.as_ref().and_then(|r| r["ttfb"].as_f64()),
                    live,
                    hay: hay.to_lowercase(),
                });
                let head = turns.last_mut().unwrap();
                head.requests += 1;
                head.input += input;
                head.cached += cached;
                head.output += output;

                for (ri, run) in c.runs.iter().enumerate() {
                    let end = run.end.as_ref();
                    let live = match end {
                        None => Live::Running,
                        Some(e) if e["status"] == "ok" => Live::Done,
                        Some(_) => Live::Failed,
                    };
                    let result = end.map(|e| {
                        let error = api::content_text(&e["error"]);
                        if live == Live::Failed && !error.trim().is_empty() { error } else { api::readable(&api::content_text(&e["result"])) }
                    });
                    let brief = api::brief(&run.args);
                    let text = match &result {
                        Some(r) if !r.trim().is_empty() => format!("{brief} → {}", one_line(r, 300)),
                        Some(_) => brief.clone(),
                        None => format!("{brief} · running"),
                    };
                    records.push(Record {
                        at: At::Run(ix, ri),
                        role: Role::Tool,
                        turn,
                        label: run.name.clone(),
                        text,
                        meta: String::new(),
                        start: run.start,
                        end: run_end(run),
                        ttft: None,
                        live,
                        hay: format!("{} {}\n{}", run.name, serde_json::to_string(&run.args).unwrap_or_default(), result.unwrap_or_default()).to_lowercase(),
                    });
                    let head = turns.last_mut().unwrap();
                    head.tools += 1;
                    head.failed += usize::from(live == Live::Failed);
                }
            }
        }
    }
    Trajectory { records, turns, number }
}

/// The message `m` of a request's new part as a CONTEXT record (its producer and text), or None for the turn's
/// own prompt, a tool's result and the system prompt. The first user message of a turn is its prompt; text
/// Hermes put around it shows as "added to the prompt".
fn injected(m: &Value, prompt: &str, prompt_sent: &mut bool) -> Option<(&'static str, String)> {
    let text = api::content_text(&m["content"]);
    let text = text.trim();
    let (label, shown) = match m["role"].as_str().unwrap_or("") {
        "user" if !*prompt_sent => {
            *prompt_sent = true;
            match text.find(prompt).filter(|_| !prompt.is_empty()) {
                _ if text == prompt => return None,
                Some(at) => ("added to the prompt", format!("{}\n{}", &text[..at], &text[at + prompt.len()..])),
                None => ("user message", text.to_string()),
            }
        }
        "user" if text.contains("OUT-OF-BAND USER MESSAGE") => {
            ("steering", text.lines().filter(|l| !l.starts_with("[OUT-OF-BAND") && !l.starts_with("[/OUT-OF-BAND")).collect::<Vec<_>>().join("\n"))
        }
        "user" => ("user message", text.to_string()),
        "system" if m.get("sys_ref").is_none() => ("system message", text.to_string()),
        "developer" => ("developer message", text.to_string()),
        _ => return None,
    };
    let shown = shown.trim().to_string();
    (!shown.is_empty()).then_some((label, shown))
}

/// What a SYSTEM record says: "14,589 chars · 12 sources · 17 tools" for the first, else what changed:
/// "Updated: # Hermes runtime environment · Tool added: web_search".
fn system_change(trace: &ApiTrace, old_sys: Option<&str>, new_sys: Option<&str>, old_tools: Option<&[String]>, new_tools: Option<&[String]>) -> String {
    let text = |h: &str| trace.prompts.get(h).map(String::as_str);
    let mut parts = vec![];
    match (old_sys, new_sys) {
        (None, Some(h)) => parts.push(match text(h) {
            Some(p) => format!("{} chars · {} sources", thousands(p.chars().count()), prompt_sources(p).len()),
            None => "system prompt".into(),
        }),
        (Some(o), Some(h)) => parts.push(match (text(o), text(h)) {
            (Some(a), Some(b)) => {
                let changes = source_changes(a, b);
                let names = |kind: Change| changes.iter().filter(|c| c.1 == kind).map(|c| c.0.as_str()).collect::<Vec<_>>();
                [(Change::Updated, "Updated"), (Change::Added, "Added"), (Change::Removed, "Removed")]
                    .into_iter()
                    .filter_map(|(kind, word)| Some(names(kind)).filter(|n| !n.is_empty()).map(|n| format!("{word}: {}", n.join(", "))))
                    .collect::<Vec<_>>()
                    .join(" · ")
            }
            _ => "the prompt changed".into(),
        }),
        _ => {}
    }
    match (old_tools, new_tools) {
        (None, Some(t)) => parts.push(format!("{} tools", t.len())),
        (Some(o), Some(t)) => {
            let (added, removed) = tool_diff(o, t);
            parts.push(match (added.as_slice(), removed.as_slice()) {
                ([], []) => "Only the order of the tools changed".into(),
                ([one], []) => format!("Tool added: {one}"),
                ([], [one]) => format!("Tool removed: {one}"),
                (a, []) => format!("Added: {}", a.join(", ")),
                ([], r) => format!("Removed: {}", r.join(", ")),
                (a, r) => format!("{} added, {} removed", a.len(), r.len()),
            });
        }
        _ => {}
    }
    parts.retain(|p| !p.is_empty());
    parts.join(" · ")
}

/// The system prompt cut into its sources, the way harness shows a prompt by source: a markdown heading line
/// (`#` to `###`) starts one and names it; Hermes's lines that stand alone ("Active Hermes profile: …",
/// "Conversation started: …") are sources of their own; what comes before the first is "identity". A heading
/// in fenced code or in an XML-like block (`<available_skills>` … `</available_skills>`) doesn't cut. The
/// heading line is the source's name and not part of its text; nothing else is left out.
pub fn prompt_sources(text: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, Vec<&str>)> = vec![("identity".into(), vec![])];
    let (mut fence, mut block): (bool, Option<String>) = (false, None);
    for line in text.lines() {
        let t = line.trim_start();
        if t.starts_with("```") {
            fence = !fence;
        }
        if !fence {
            if let Some(tag) = &block {
                if t.contains(&format!("</{tag}>")) {
                    block = None;
                }
            } else {
                let heading = ["# ", "## ", "### "].iter().any(|h| line.starts_with(h));
                let name = if heading {
                    Some(line.trim().to_string())
                } else if line.starts_with("Active Hermes profile:") {
                    Some("profile".into())
                } else if line.starts_with("Conversation started:") {
                    Some("timestamp".into())
                } else {
                    None
                };
                if let Some(name) = name {
                    out.push((name, if heading { vec![] } else { vec![line] }));
                    continue;
                }
                // an XML-like block opens at the start of a line: `<name>` or `<name attr="…">`, closed by `</name>`
                // on a later line (a placeholder such as `<their message>` has no closing tag and opens nothing)
                if let Some(tag) = t.strip_prefix('<').and_then(|r| r.split(['>', ' ']).next()).filter(|n| !n.is_empty() && n.chars().all(|ch| ch.is_alphanumeric() || ch == '_' || ch == '-')) {
                    let close = format!("</{tag}>");
                    if t.contains('>') && !t.contains(&close) && text.contains(&close) {
                        block = Some(tag.to_string());
                    }
                }
            }
        }
        out.last_mut().unwrap().1.push(line);
    }
    let mut seen: HashMap<String, usize> = HashMap::new();
    out.into_iter()
        .map(|(name, lines)| (name, lines.join("\n").trim_matches('\n').to_string()))
        .filter(|(name, text)| !text.is_empty() || name.starts_with('#'))
        .map(|(name, text)| {
            let n = seen.entry(name.clone()).or_insert(0);
            *n += 1;
            (if *n == 1 { name } else { format!("{name} ({n})") }, text)
        })
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Change {
    Added,
    Updated,
    Removed,
}

impl Change {
    pub fn word(self) -> &'static str {
        match self {
            Change::Added => "Added",
            Change::Updated => "Updated",
            Change::Removed => "Removed",
        }
    }
}

/// The sources that differ between two prompts, in the new prompt's order (removed ones last): (name, how,
/// old text, new text).
pub fn source_changes(old: &str, new: &str) -> Vec<(String, Change, String, String)> {
    let (a, b) = (prompt_sources(old), prompt_sources(new));
    let mut out = vec![];
    for (name, text) in &b {
        match a.iter().find(|(n, _)| n == name) {
            None => out.push((name.clone(), Change::Added, String::new(), text.clone())),
            Some((_, old)) if old != text => out.push((name.clone(), Change::Updated, old.clone(), text.clone())),
            Some(_) => {}
        }
    }
    for (name, text) in &a {
        if !b.iter().any(|(n, _)| n == name) {
            out.push((name.clone(), Change::Removed, text.clone(), String::new()));
        }
    }
    out
}

/// `a` → `b` line by line, as a unified diff's lines: ' ' kept, '-' removed, '+' added, and "@@ -l,n +l,n @@"
/// before each hunk, with `context` kept lines around the changes. Empty when they are equal.
pub fn line_diff(a: &str, b: &str, context: usize) -> Vec<String> {
    let (x, y): (Vec<&str>, Vec<&str>) = (a.lines().collect(), b.lines().collect());
    let (n, m) = (x.len(), y.len());
    // (kind, line in a, line in b), 0-based
    let mut ops: Vec<(char, usize, usize)> = vec![];
    if n.saturating_mul(m) > 4_000_000 {
        ops.extend((0..n).map(|i| ('-', i, 0)));
        ops.extend((0..m).map(|j| ('+', n, j)));
    } else {
        // longest common subsequence from the end, then a walk from the start (removals before additions)
        let w = m + 1;
        let mut l = vec![0u32; (n + 1) * w];
        for i in (0..n).rev() {
            for j in (0..m).rev() {
                l[i * w + j] = if x[i] == y[j] { l[(i + 1) * w + j + 1] + 1 } else { l[(i + 1) * w + j].max(l[i * w + j + 1]) };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < n || j < m {
            if i < n && j < m && x[i] == y[j] {
                ops.push((' ', i, j));
                i += 1;
                j += 1;
            } else if i < n && (j == m || l[(i + 1) * w + j] >= l[i * w + j + 1]) {
                ops.push(('-', i, j));
                i += 1;
            } else {
                ops.push(('+', i, j));
                j += 1;
            }
        }
    }
    let changed: Vec<usize> = ops.iter().enumerate().filter(|(_, o)| o.0 != ' ').map(|(k, _)| k).collect();
    let mut out = vec![];
    let mut k = 0;
    while k < changed.len() {
        // a hunk: changes no more than 2 × context kept lines apart
        let first = changed[k];
        let mut last = first;
        while k + 1 < changed.len() && changed[k + 1] - last <= 2 * context + 1 {
            k += 1;
            last = changed[k];
        }
        k += 1;
        let (s, e) = (first.saturating_sub(context), (last + context + 1).min(ops.len()));
        let hunk = &ops[s..e];
        let old_n = hunk.iter().filter(|o| o.0 != '+').count();
        let new_n = hunk.iter().filter(|o| o.0 != '-').count();
        out.push(format!("@@ -{},{old_n} +{},{new_n} @@", hunk[0].1 + 1, hunk[0].2 + 1));
        for &(kind, i, j) in hunk {
            out.push(format!("{kind}{}", if kind == '+' { y[j] } else { x[i] }));
        }
    }
    out
}

fn tool_diff(old: &[String], new: &[String]) -> (Vec<String>, Vec<String>) {
    let added = new.iter().filter(|t| !old.contains(t)).cloned().collect();
    let removed = old.iter().filter(|t| !new.contains(t)).cloned().collect();
    (added, removed)
}

pub fn thousands(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// "129ms", "3.66s", "1m 05s", "2h 03m"
pub fn dur(secs: f64) -> String {
    let secs = secs.max(0.0);
    if secs < 1.0 {
        format!("{}ms", (secs * 1000.0).round() as u64)
    } else if secs < 60.0 {
        format!("{secs:.2}s")
    } else if secs < 3600.0 {
        format!("{}m {:02}s", secs as u64 / 60, secs as u64 % 60)
    } else {
        format!("{}h {:02}m", secs as u64 / 3600, secs as u64 / 60 % 60)
    }
}

/// The local wall clock of an epoch time: "14:03:21.416".
pub fn clock(t: f64) -> String {
    let secs = t.floor() as libc::time_t;
    let ms = ((t - t.floor()) * 1000.0).round().min(999.0) as u32;
    // SAFETY: localtime_r only writes the tm it is given
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&secs, &mut tm) }.is_null() {
        return format!("{t:.3}");
    }
    format!("{:02}:{:02}:{:02}.{ms:03}", tm.tm_hour, tm.tm_min, tm.tm_sec)
}

// ------------------------------------------------------------------------------------------ the time axis

/// Idle time longer than this between records (mostly the user thinking between turns) is cut down to
/// `CUT_SHARE` of the axis unless real time is asked for.
const IDLE: f64 = 2.0;
const CUT_SHARE: f64 = 0.025;

struct Piece {
    t0: f64,
    t1: f64,
    x0: f64,
    /// shown at `cut_w` wide instead of its real length
    cut: bool,
}

/// Maps times onto 0..1 across the overview, with long idle gaps cut short (`real = false`).
pub struct Axis {
    pieces: Vec<Piece>,
    cut_w: f64,
    width: f64,
    pub start: f64,
    pub end: f64,
}

impl Axis {
    /// Over the spans of the records and turns; None when nothing has a time yet.
    pub fn new(traj: &Trajectory, real: bool) -> Option<Axis> {
        let mut spans: Vec<(f64, f64)> = traj.records.iter().filter_map(|r| r.start.map(|s| (s, r.end.unwrap_or(s).max(s)))).collect();
        spans.extend(traj.turns.iter().filter_map(|t| t.start.map(|s| (s, t.end.unwrap_or(s).max(s)))));
        spans.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut merged: Vec<(f64, f64)> = vec![];
        for (s, e) in spans {
            match merged.last_mut() {
                Some(last) if s <= last.1 => last.1 = last.1.max(e),
                _ => merged.push((s, e)),
            }
        }
        let (start, end) = (merged.first()?.0, merged.last()?.1);
        let mut pieces = vec![];
        let mut active = 0.0;
        for (i, &(s, e)) in merged.iter().enumerate() {
            if i > 0 {
                let gap_start = merged[i - 1].1;
                let cut = !real && s - gap_start > IDLE;
                if !cut {
                    active += s - gap_start;
                }
                pieces.push(Piece { t0: gap_start, t1: s, x0: 0.0, cut });
            }
            active += e - s;
            pieces.push(Piece { t0: s, t1: e, x0: 0.0, cut: false });
        }
        let cut_w = (active * CUT_SHARE).max(0.05);
        let mut x = 0.0;
        for p in &mut pieces {
            p.x0 = x;
            x += if p.cut { cut_w } else { p.t1 - p.t0 };
        }
        Some(Axis { pieces, cut_w, width: x.max(0.5), start, end })
    }

    /// Where `t` falls, 0..1.
    pub fn at(&self, t: f64) -> f32 {
        let Some(p) = self.pieces.iter().find(|p| t <= p.t1).or(self.pieces.last()) else { return 0.0 };
        let within = (t.clamp(p.t0, p.t1) - p.t0).max(0.0);
        let x = if p.cut {
            p.x0 + if p.t1 > p.t0 { within / (p.t1 - p.t0) * self.cut_w } else { 0.0 }
        } else {
            p.x0 + within
        };
        (x / self.width).clamp(0.0, 1.0) as f32
    }

    /// The cut gaps: where each one sits (0..1) and how long it really was.
    pub fn cuts(&self) -> Vec<(f32, f32, f64)> {
        self.pieces.iter().filter(|p| p.cut).map(|p| (self.at(p.t0), self.at(p.t1), p.t1 - p.t0)).collect()
    }

    /// The time shown across the axis: real seconds, less the idle cut out.
    pub fn shown(&self) -> f64 {
        self.pieces.iter().filter(|p| !p.cut).map(|p| p.t1 - p.t0).sum()
    }
}

/// The overview's lane of each timed record: 0 for model requests, 1.. for tools (parallel ones stacked).
pub fn lanes(traj: &Trajectory, max_tool_lanes: usize) -> Vec<(usize, usize)> {
    let mut out = vec![];
    let mut tool_ends: Vec<f64> = vec![];
    for (i, r) in traj.records.iter().enumerate() {
        let Some(start) = r.start else { continue };
        match r.role {
            Role::Assistant => out.push((i, 0)),
            Role::Tool => {
                let end = r.end.unwrap_or(start);
                let lane = tool_ends.iter().position(|&e| e <= start + 1e-6).unwrap_or(tool_ends.len());
                let lane = if lane >= max_tool_lanes {
                    max_tool_lanes - 1
                } else {
                    if lane == tool_ends.len() {
                        tool_ends.push(end);
                    }
                    lane
                };
                tool_ends[lane] = tool_ends[lane].max(end);
                out.push((i, lane + 1));
            }
            _ => {}
        }
    }
    out
}

// ------------------------------------------------------------------------------------------ the inspector

/// The inspector's tabs for a record. A SYSTEM record has an Update tab unless it is the trace's first prompt.
pub fn tabs(trace: &ApiTrace, at: At) -> Vec<&'static str> {
    match at {
        At::Call(_) => vec!["Response", "Request", "System", "Timing"],
        At::Run(..) => vec!["Result", "Timing"],
        At::User(_) => vec!["Prompt"],
        At::System(ix) if first_prompt(trace, ix) => vec!["System prompt", "Tools"],
        At::System(_) => vec!["Update", "System prompt", "Tools"],
        At::Context(..) => vec!["Message", "Raw"],
    }
}

/// No request before the call `ix` sent a prompt or tools.
fn first_prompt(trace: &ApiTrace, ix: usize) -> bool {
    previous_call(trace, ix).is_none_or(|b| prompt_at(trace, b).is_none() && tools_at(trace, b).is_none())
}

/// The header of the inspector: ("REQUEST #3", "Turn 1 · deepseek-v4-pro · 2.77s").
pub fn title(trace: &ApiTrace, traj: &Trajectory, at: At) -> (String, String) {
    let rec = traj.find(at).map(|i| &traj.records[i]);
    let turn = rec.map(|r| format!("Turn {}", r.turn)).unwrap_or_default();
    let took = rec.and_then(Record::duration).map(dur).unwrap_or_default();
    let join = |parts: Vec<String>| parts.into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
    match at {
        At::Call(ix) => {
            let model = match trace.items.get(ix) {
                Some(Item::Call(c)) => api::str_of(&c.request, "model"),
                _ => String::new(),
            };
            (format!("REQUEST #{}", traj.number.get(&ix).copied().unwrap_or(0)), join(vec![turn, model, took]))
        }
        At::Run(..) => (format!("TOOL {}", rec.map(|r| r.label.to_uppercase()).unwrap_or_default()), join(vec![turn, took])),
        At::User(_) => ("USER".into(), turn),
        At::System(_) => ("SYSTEM".into(), join(vec![turn, rec.map(|r| r.label.clone()).unwrap_or_default()])),
        At::Context(ix, _) => {
            let sent = traj.number.get(&ix).map(|n| format!("sent with Request #{n}")).unwrap_or_default();
            ("CONTEXT".into(), join(vec![turn, rec.map(|r| r.label.clone()).unwrap_or_default(), sent]))
        }
    }
}

/// What one tab of the inspector shows.
pub fn sections(trace: &ApiTrace, traj: &Trajectory, at: At, tab: usize) -> Vec<Section> {
    use Style::*;
    let call = |ix: usize| match trace.items.get(ix) {
        Some(Item::Call(c)) => Some(c),
        _ => None,
    };
    let rec = traj.find(at).map(|i| &traj.records[i]);
    let run = |ix: usize, ri: usize| call(ix).and_then(|c| c.runs.get(ri));
    let tab_name = tabs(trace, at).get(tab).copied().unwrap_or("");
    match at {
        At::Call(ix) => call(ix).map(|c| match tab {
            0 => {
                let mut out = trace.response_sections(c);
                if out.is_empty() {
                    out.push(Section::new(Prose, "waiting for the model…", "", 0));
                }
                if !c.runs.is_empty() {
                    let names: Vec<&str> = c.runs.iter().map(|r| r.name.as_str()).collect();
                    out.push(Section::new(Prose, format!("tools it ran · {}", names.join(", ")), "each has its own record below the request in the ledger", 2));
                }
                out
            }
            1 => trace.request_sections(c),
            2 => system_sections(trace, ix, Sys::All),
            _ => call_timing(trace, traj, ix, c),
        }),
        At::System(ix) => Some(system_sections(
            trace,
            ix,
            match tab_name {
                "Update" => Sys::Update,
                "Tools" => Sys::Tools,
                _ => Sys::Prompt,
            },
        )),
        At::Context(ix, mi) => call(ix).and_then(|c| c.request["new"].get(mi)).map(|m| match tab_name {
            "Raw" => vec![Section::new(Mono, "the message as sent", serde_json::to_string_pretty(m).unwrap_or_default(), 400)],
            _ => {
                let label = rec.map(|r| r.label.as_str()).unwrap_or("");
                let mut out = vec![Section::new(Note, "", context_note(label), 0)];
                let mut prompt_sent = false;
                let prompt = trace.items[..ix].iter().rev().find_map(|i| if let Item::Turn(t) = i { Some(t.user.trim().to_string()) } else { None }).unwrap_or_default();
                // the injected part only, as the record shows it
                let text = match injected(m, &prompt, &mut prompt_sent) {
                    Some((_, t)) => t,
                    None => api::content_text(&m["content"]),
                };
                out.push(Section::new(Source, format!("{} message", api::str_of(m, "role")), text, 400));
                out
            }
        }),
        At::Run(ix, ri) if tab == 0 => run(ix, ri).map(|run| vec![api::run_section(run)]),
        At::Run(ix, ri) => run(ix, ri).map(|run| {
            let mut lines = vec![];
            if let Some(s) = run.start {
                lines.push(format!("started    {}", clock(s)));
            }
            if let Some(e) = rec.and_then(|r| r.end) {
                lines.push(format!("ended      {}", clock(e)));
            }
            match rec.and_then(Record::duration) {
                Some(d) => lines.push(format!("took       {}", dur(d))),
                None => lines.push("took       (still running)".into()),
            }
            if let Some(end) = &run.end {
                lines.push(format!("status     {}", api::str_of(end, "status")));
            }
            vec![Section::new(Mono, "timing", lines.join("\n"), 40)]
        }),
        At::User(ix) => match trace.items.get(ix) {
            Some(Item::Turn(t)) => {
                let mut out = vec![Section::new(Prose, "prompt", t.user.clone(), 40)];
                if let Some(a) = t.answer.as_ref().filter(|a| !a.trim().is_empty()) {
                    out.push(Section::new(Prose, "the turn's answer", a.clone(), 20));
                }
                if let Some(head) = rec.and_then(|r| traj.turn(r.turn)) {
                    out.push(Section::new(Mono, "turn", head.summary(), 4));
                }
                Some(out)
            }
            _ => None,
        },
    }
    .unwrap_or_default()
}

/// The prompt in force at the call `ix` (the latest one sent at or before it) and its hash.
fn prompt_at(trace: &ApiTrace, ix: usize) -> Option<(&str, &str)> {
    trace.items[..=ix.min(trace.items.len().saturating_sub(1))].iter().rev().find_map(|i| match i {
        Item::Call(c) => c.request["sys_hash"].as_str().map(|h| (h, trace.prompts.get(h).map(String::as_str).unwrap_or(""))),
        Item::Turn(_) => None,
    })
}

fn tools_at(trace: &ApiTrace, ix: usize) -> Option<Vec<String>> {
    trace.items[..=ix.min(trace.items.len().saturating_sub(1))].iter().rev().find_map(|i| match i {
        Item::Call(c) => tool_names(c),
        Item::Turn(_) => None,
    })
}

/// The call before `ix`, if any.
fn previous_call(trace: &ApiTrace, ix: usize) -> Option<usize> {
    trace.items[..ix.min(trace.items.len())].iter().rposition(|i| matches!(i, Item::Call(_)))
}

/// What a CONTEXT record's producer means.
fn context_note(label: &str) -> String {
    match label {
        "steering" => "The user wrote this while the turn ran; Hermes put it after the latest tool results, marked as an out-of-band user message.",
        "added to the prompt" => "Hermes sent the user's prompt with this added around it.",
        "system message" => "A system message besides the system prompt.",
        "developer message" => "A developer message in the conversation.",
        _ => "A user message that isn't the turn's prompt.",
    }
    .to_string()
}

/// The parts of the system prompt and tools an inspector tab shows.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Sys {
    /// what changed against the request before: sources (diffed), then tools added and removed
    Update,
    /// the prompt in force, by source
    Prompt,
    /// the tools on offer
    Tools,
    /// the prompt and the tools, for a request's System tab
    All,
}

fn tool_defs_at(trace: &ApiTrace, ix: usize) -> Option<Vec<Value>> {
    trace.items[..=ix.min(trace.items.len().saturating_sub(1))].iter().rev().find_map(|i| match i {
        Item::Call(c) => c.request["tool_defs"].as_array().cloned(),
        Item::Turn(_) => None,
    })
}

/// The catalog's rows for `names`: each tool's description and parameters, when the trace has them (the
/// api-trace plugin writes them with the names since it records `tool_defs`).
fn tool_rows(names: &[String], defs: Option<&[Value]>) -> Vec<Section> {
    names
        .iter()
        .map(|name| {
            let def = defs.and_then(|d| d.iter().find(|t| t["name"] == name.as_str()));
            let description = def.map(|d| api::content_text(&d["description"])).unwrap_or_default();
            let params = def.map(|d| &d["parameters"]).filter(|p| !p.is_null()).map(|p| serde_json::to_string_pretty(p).unwrap_or_default()).unwrap_or_default();
            Section::new(Style::Tool, name.clone(), description, 1).detail(params)
        })
        .collect()
}

fn system_sections(trace: &ApiTrace, ix: usize, view: Sys) -> Vec<Section> {
    use Style::*;
    let mut out = vec![];
    let prompt = prompt_at(trace, ix);
    let tools = tools_at(trace, ix).unwrap_or_default();
    let defs = tool_defs_at(trace, ix);
    if view == Sys::Update {
        let before = previous_call(trace, ix);
        let old_prompt = before.and_then(|b| prompt_at(trace, b));
        let old_tools = before.and_then(|b| tools_at(trace, b));
        match (old_prompt, prompt) {
            (Some((a, old)), Some((b, new))) if a != b => {
                out.push(Section::new(Heading, "System message updates", "", 0));
                if old.is_empty() || new.is_empty() {
                    out.push(Section::new(Note, "", "The prompt before this one was sent before the trace started: what changed is not known.", 0));
                }
                for (name, change, old_text, new_text) in source_changes(old, new).into_iter().filter(|_| !old.is_empty() && !new.is_empty()) {
                    out.push(match change {
                        Change::Updated => Section::new(Diff, name, line_diff(&old_text, &new_text, 3).join("\n"), 60).label(change.word()),
                        Change::Added => Section::new(Source, name, new_text, 30).label(change.word()),
                        Change::Removed => Section::new(Source, name, old_text, 3).label(change.word()),
                    });
                }
            }
            _ => {}
        }
        if let Some(old) = old_tools {
            let (added, removed) = tool_diff(&old, &tools);
            if !added.is_empty() {
                out.push(Section::new(Heading, "Added tools", "", 0));
                out.extend(tool_rows(&added, defs.as_deref()));
            }
            if !removed.is_empty() {
                out.push(Section::new(Heading, "Removed tools", "", 0));
                let old_defs = before.and_then(|b| tool_defs_at(trace, b));
                out.extend(tool_rows(&removed, old_defs.as_deref()));
            }
            if added.is_empty() && removed.is_empty() && old != tools {
                out.push(Section::new(Note, "", "Only the order of the tools changed.", 0));
            }
        }
        if out.is_empty() {
            out.push(Section::new(Note, "", "The same system prompt and tools as the request before.", 0));
        }
    }
    if view == Sys::Prompt || view == Sys::All {
        match prompt {
            Some((_, p)) if !p.is_empty() => {
                let sources = prompt_sources(p);
                out.push(Section::new(Note, "", format!("{} chars in {} sources, sent whole with every request. A source here is a part of the prompt under its own heading.", thousands(p.chars().count()), sources.len()), 0));
                out.extend(sources.into_iter().map(|(name, text)| Section::new(Source, name, text, if view == Sys::All { 6 } else { 24 })));
            }
            _ => out.push(Section::new(Note, "", "No system prompt in the trace for this request: it was sent before the trace started.", 0)),
        }
    }
    if view == Sys::Tools || view == Sys::All {
        if view == Sys::All {
            out.push(Section::new(Heading, format!("Tools · {}", tools.len()), "", 0));
        } else {
            out.push(Section::new(Note, "", format!("{} tools on offer{}", tools.len(), if defs.is_none() { " (the trace has their names only)" } else { "" }), 0));
        }
        out.extend(tool_rows(&tools, defs.as_deref()));
    }
    out
}

fn call_timing(trace: &ApiTrace, traj: &Trajectory, ix: usize, c: &Call) -> Vec<Section> {
    use Style::*;
    let mut lines = vec![];
    if let Some(s) = call_start(c) {
        lines.push(format!("sent           {}", clock(s)));
    }
    match &c.response {
        Some(res) => {
            let total = res["duration"].as_f64();
            let ttfb = res["ttfb"].as_f64();
            if let Some(t) = ttfb {
                lines.push(format!("first token    {}   (waiting for the model)", dur(t)));
            }
            if let (Some(d), Some(t)) = (total, ttfb) {
                lines.push(format!("decoding       {}", dur(d - t)));
            }
            if let Some(d) = total {
                lines.push(format!("total          {}", dur(d)));
            }
            let out_tokens = res["usage"]["output_tokens"].as_u64().unwrap_or(0);
            if let (Some(d), Some(t)) = (total, ttfb)
                && out_tokens > 0
                && d - t > 0.05
            {
                lines.push(format!("speed          {:.0} tokens/s   ({out_tokens} tokens over {})", out_tokens as f64 / (d - t), dur(d - t)));
            }
        }
        None if c.error.is_some() => lines.push("failed         (no response)".into()),
        None => lines.push("               (waiting for the model: no duration yet)".into()),
    }
    let mut out = vec![Section::new(Mono, "timing", lines.join("\n"), 40)];
    if let Some(u) = c.response.as_ref().map(|r| &r["usage"]).filter(|u| u.is_object()) {
        let n = |key: &str| u[key].as_u64().unwrap_or(0);
        let mut lines = vec![
            format!("input          {:>9}   (not cached)", thousands(n("input_tokens") as usize)),
            format!("cache read     {:>9}", thousands(n("cache_read_tokens") as usize)),
        ];
        if n("cache_write_tokens") > 0 {
            lines.push(format!("cache write    {:>9}", thousands(n("cache_write_tokens") as usize)));
        }
        lines.push(format!("output         {:>9}", thousands(n("output_tokens") as usize)));
        if n("reasoning_tokens") > 0 {
            lines.push(format!("  reasoning    {:>9}", thousands(n("reasoning_tokens") as usize)));
        }
        let prompt = if n("prompt_tokens") > 0 { n("prompt_tokens") } else { n("input_tokens") + n("cache_read_tokens") };
        if let Some(ctx) = c.response.as_ref().and_then(|r| r["ctx"].as_u64()).filter(|c| *c > 0) {
            let size = if ctx >= 1_000_000 { format!("{}M", (ctx as f64 / 1_048_576.0 * 10.0).round() / 10.0) } else { api::k(ctx) };
            lines.push(format!("context        {} of {size} ({:.1}%)", api::k(prompt), prompt as f64 * 100.0 / ctx as f64));
        }
        if prompt > 0 {
            lines.push(format!("cache hit      {:.0}% of the prompt", n("cache_read_tokens") as f64 * 100.0 / prompt as f64));
        }
        out.push(Section::new(Mono, "tokens", lines.join("\n"), 40));
    }
    // the session so far, through this request
    let (mut input, mut cached, mut output, mut requests) = (0, 0, 0, 0);
    for item in &trace.items[..=ix] {
        if let Item::Call(c) = item {
            let (i, ca, o) = usage(c);
            input += i;
            cached += ca;
            output += o;
            requests += 1;
        }
    }
    let n = traj.number.get(&ix).copied().unwrap_or(requests);
    out.push(Section::new(
        Mono,
        "session so far",
        format!(
            "requests       1–{n}\nprompt tokens  {}   ({} from the cache, {:.0}%)\noutput tokens  {}",
            thousands(input as usize),
            thousands(cached as usize),
            if input > 0 { cached as f64 * 100.0 / input as f64 } else { 0.0 },
            thousands(output as usize)
        ),
        40,
    ));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trace() -> ApiTrace {
        let mut t = ApiTrace::default();
        for l in [
            r#"{"ev":"turn_start","t":100.0,"user":"list the folder"}"#,
            r#"{"ev":"api_req","t":100.02,"started":100.01,"req":"a:api:1","n":1,"model":"m","sys_hash":"h","sys":"You are","tool_names":["terminal","read_file"],"new":[]}"#,
            r#"{"ev":"api_res","t":102.0,"req":"a:api:1","duration":1.99,"ttfb":0.5,"finish":"tool_calls","usage":{"input_tokens":100,"cache_read_tokens":900,"output_tokens":20},"tool_calls":[{"function":{"name":"terminal"}},{"function":{"name":"read_file"}}]}"#,
            r#"{"ev":"tool_start","t":102.01,"req":"a:api:1","id":"c1","name":"terminal","args":{"command":"ls"}}"#,
            r#"{"ev":"tool_start","t":102.02,"req":"a:api:1","id":"c2","name":"read_file","args":{"path":"a.md"}}"#,
            r#"{"ev":"tool_end","t":102.5,"req":"a:api:1","id":"c1","name":"terminal","status":"ok","result":"a.md"}"#,
            r#"{"ev":"tool_end","t":102.1,"req":"a:api:1","id":"c2","name":"read_file","status":"error","error":"no such file"}"#,
            r#"{"ev":"api_req","t":102.6,"started":102.6,"req":"a:api:2","n":2,"model":"m","sys_hash":"h","tool_names":["terminal","read_file"],"new":[]}"#,
            r#"{"ev":"api_res","t":103.6,"req":"a:api:2","duration":1.0,"ttfb":0.4,"finish":"stop","content":"It has a.md.","usage":{"input_tokens":100,"cache_read_tokens":1000,"output_tokens":5}}"#,
            r#"{"ev":"turn_end","t":103.7,"answer":"It has a.md."}"#,
            r#"{"ev":"turn_start","t":4000.0,"user":"and now?"}"#,
            r#"{"ev":"api_req","t":4000.02,"started":4000.01,"req":"b:api:1","n":1,"model":"m","sys_hash":"h2","sys":"You are now","tool_names":["terminal","web_search"],"new":[]}"#,
        ] {
            t.apply(l);
        }
        t
    }

    #[test]
    fn the_trace_reads_as_a_ledger_turn_by_turn() {
        let t = trace();
        let traj = project(&t);
        let rows: Vec<(Role, usize, &str, Live)> = traj.records.iter().map(|r| (r.role, r.turn, r.label.as_str(), r.live)).collect();
        assert_eq!(
            rows,
            [
                (Role::User, 1, "", Live::Done),
                (Role::System, 1, "Initial system prompt", Live::Done),
                (Role::Assistant, 1, "Request #1", Live::Done),
                (Role::Tool, 1, "terminal", Live::Done),
                (Role::Tool, 1, "read_file", Live::Failed),
                (Role::Assistant, 1, "Request #2", Live::Done),
                (Role::User, 2, "", Live::Done),
                (Role::System, 2, "System prompt and tools updated", Live::Done),
                (Role::Assistant, 2, "Request #3", Live::Running),
            ]
        );
        assert_eq!(traj.records[2].text, "calls terminal, read_file");
        assert_eq!(traj.records[4].text, "a.md → no such file");
        assert_eq!(traj.records[5].text, "It has a.md.");
        assert_eq!(traj.records[7].text, "Updated: identity · 1 added, 1 removed");
        // in flight: a start, no end, no made-up duration
        assert_eq!((traj.records[8].start, traj.records[8].end), (Some(4000.01), None));
        assert_eq!(traj.turns[0].summary(), "2 requests · 2 tools (1 failed) · 3.70s · in 2.1k (1.9k cached) · out 25");
        assert!(traj.records[3].matches("a.md") && traj.records[5].matches("it has") && !traj.records[3].matches("zzz"));
    }

    #[test]
    fn idle_between_turns_is_cut_from_the_axis() {
        let traj = project(&trace());
        let cut = Axis::new(&traj, false).unwrap();
        let real = Axis::new(&traj, true).unwrap();
        // the hour between the turns: nearly all of the real axis, a sliver of the cut one
        assert!(real.at(103.7) < 0.01);
        assert!(cut.at(103.7) > 0.9);
        let cuts = cut.cuts();
        assert_eq!(cuts.len(), 1);
        assert!((cuts[0].2 - 3896.3).abs() < 0.01);
        assert!((cut.shown() - 3.71).abs() < 0.01);
        // parallel tools take two lanes
        let lanes: Vec<usize> = lanes(&traj, 3).into_iter().map(|(_, l)| l).collect();
        assert_eq!(lanes, [0, 1, 2, 0, 0]);
    }

    #[test]
    fn a_prompt_reads_by_source() {
        let p = "You are Hermes.\n\n# Finishing the job\nDo it, wrapped as:\n<their message>\n\n## Skills\n<available_skills>\n# not a heading here\n</available_skills>\n\nActive Hermes profile: default.\n\nConversation started: Tuesday\nModel: m\n\n# Hermes runtime environment\n\nHost: macOS";
        let names: Vec<String> = prompt_sources(p).into_iter().map(|(n, _)| n).collect();
        assert_eq!(names, ["identity", "# Finishing the job", "## Skills", "profile", "timestamp", "# Hermes runtime environment"]);
        assert_eq!(prompt_sources(p)[2].1, "<available_skills>\n# not a heading here\n</available_skills>");
        let changes = source_changes(p, &p.replace("Host: macOS", "Host: Linux").replace("Do it,", "Do it well,"));
        let changed: Vec<(&str, Change)> = changes.iter().map(|c| (c.0.as_str(), c.1)).collect();
        assert_eq!(changed, [("# Finishing the job", Change::Updated), ("# Hermes runtime environment", Change::Updated)]);
        let d = line_diff("a\nb\nc\nd\ne\nf\ng\nh\ni\nj", "a\nb\nc\nd\nE\nf\ng\nh\ni\nj", 1);
        assert_eq!(d, ["@@ -4,3 +4,3 @@", " d", "-e", "+E", " f"]);
        assert!(line_diff("same", "same", 3).is_empty());
    }

    #[test]
    fn injected_messages_are_context_records() {
        let mut t = ApiTrace::default();
        for l in [
            r#"{"ev":"turn_start","t":1.0,"user":"fix it"}"#,
            r#"{"ev":"api_req","t":1.1,"req":"a:api:1","n":1,"sys_hash":"h","sys":"S","new":[{"role":"system","sys_ref":"h"},{"role":"user","content":"fix it"}]}"#,
            r#"{"ev":"api_res","t":2.0,"req":"a:api:1","duration":0.9,"finish":"tool_calls","tool_calls":[{"function":{"name":"terminal"}}]}"#,
            r#"{"ev":"api_req","t":2.1,"req":"a:api:2","n":2,"sys_hash":"h","new":[{"role":"assistant","content":""},{"role":"tool","content":"ok"},{"role":"user","content":"[OUT-OF-BAND USER MESSAGE — a direct message]\nuse the other file\n[/OUT-OF-BAND USER MESSAGE]"}]}"#,
        ] {
            t.apply(l);
        }
        let traj = project(&t);
        let rows: Vec<(Role, &str, &str)> = traj.records.iter().map(|r| (r.role, r.label.as_str(), r.text.as_str())).collect();
        assert_eq!(rows[3], (Role::Context, "steering", "use the other file"));
        assert_eq!(rows.iter().filter(|r| r.0 == Role::Context).count(), 1);
        assert_eq!(rows[4].1, "Request #2");
    }

    #[test]
    fn a_request_opens_on_its_tabs() {
        let t = trace();
        let traj = project(&t);
        let timing: Vec<String> = sections(&t, &traj, At::Call(1), 3).into_iter().map(|s| s.body).collect();
        assert!(timing[0].contains("first token    500ms"), "{}", timing[0]);
        assert!(timing[0].contains("speed          13 tokens/s"), "{}", timing[0]);
        assert!(timing[2].contains("requests       1–1"));
        let update: Vec<(Style, String, String, String)> = sections(&t, &traj, At::System(4), 0).into_iter().map(|s| (s.style, s.title, s.label, s.body)).collect();
        let titles: Vec<&str> = update.iter().map(|u| u.1.as_str()).collect();
        assert_eq!(titles, ["System message updates", "identity", "Added tools", "web_search", "Removed tools", "read_file"]);
        assert_eq!((update[1].0, update[1].2.as_str()), (Style::Diff, "Updated"));
        assert_eq!(update[1].3, "@@ -1,1 +1,1 @@\n-You are\n+You are now");
        // the first prompt of the trace has no Update tab
        assert_eq!(tabs(&t, At::System(1)), ["System prompt", "Tools"]);
        assert_eq!(title(&t, &traj, At::Call(2)).0, "REQUEST #2");
    }
}
