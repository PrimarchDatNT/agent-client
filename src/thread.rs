//! The conversation as the chat shows it: entries built from the ACP session updates. Streaming chunks
//! extend the entry they belong to, tool-call updates change the tool's entry in place.

use agent_client_protocol::v1::schema::{
    ContentBlock, PermissionOptionKind, RequestPermissionRequest, SessionUpdate, ToolCallContent, ToolCallStatus,
    ToolKind,
};

#[derive(Clone, Debug, PartialEq)]
pub enum Entry {
    User(String),
    Agent(String),
    Thought(String),
    Tool(Tool),
    Plan(Vec<PlanItem>),
    Permission(Permission),
    Notice(String),
    /// The end of a turn, as Claude Code marks it (`✻ Cooked for 2m 17s · done 9:56 PM`): how long it ran from its
    /// prompt (ms), when it ended (epoch ms), and whether it ended otherwise than by the agent finishing (cancelled,
    /// a limit).
    Done { took_ms: u64, at_ms: u64, stopped: bool },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Tool {
    pub id: String,
    pub title: String,
    pub kind: ToolKind,
    pub status: ToolCallStatus,
    /// the raw input, pretty JSON (or the command, when it is the only field)
    pub input: String,
    /// what the tool returned: its text content, else the raw output
    pub output: String,
    /// its turn ended (Stop, an error) or its session went while it ran: no update will say it is done
    pub stopped: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlanItem {
    pub text: String,
    pub done: bool,
    pub active: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Permission {
    pub id: u64,
    pub title: String,
    pub options: Vec<(String, String, PermissionOptionKind)>,
    /// the option picked (its name), or "cancelled"
    pub answer: Option<String>,
}

/// What an update did to the entries: which one, and whether it is new (appended).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Change {
    pub index: usize,
    pub new: bool,
}

#[derive(Default)]
pub struct Thread {
    pub entries: Vec<Entry>,
    /// context tokens used and the window size, from the last usage update
    pub usage: Option<(u64, u64)>,
    /// the session's title, as the agent names it
    pub title: Option<String>,
    /// the agent's settings as it reports them: (category, current choice), e.g. ("model", "DeepSeek · v4-pro")
    pub config: Vec<(String, String)>,
    /// the same options whole, for the pickers
    pub options: Vec<ConfigOption>,
    /// when the turn running now was prompted (epoch ms), for its `Done`
    turn_at: Option<u64>,
}

/// A session config option the agent offers (ACP `configOptions`, type "select").
#[derive(Clone, Debug, PartialEq)]
pub struct ConfigOption {
    pub id: String,
    pub name: String,
    /// "thought_level", "model", "mode", or empty
    pub category: String,
    /// the current value
    pub value: String,
    /// (value, name)
    pub choices: Vec<(String, String)>,
}

impl Thread {
    pub fn push(&mut self, entry: Entry) -> Change {
        self.entries.push(entry);
        Change { index: self.entries.len() - 1, new: true }
    }

    /// A prompt sent at `at` (epoch ms): its turn starts.
    pub fn prompt(&mut self, text: String, at: u64) -> Change {
        self.turn_at = Some(at);
        self.push(Entry::User(text))
    }

    /// The turn ended at `at`: a `Done` line after it, when its prompt was seen here (not in a conversation the agent
    /// replays, whose turns have no times).
    pub fn end_turn(&mut self, at: u64, stopped: bool) -> Option<Change> {
        let from = self.turn_at.take()?;
        Some(self.push(Entry::Done { took_ms: at.saturating_sub(from), at_ms: at, stopped }))
    }

    /// The turn's tools still running when it ended (or its session went): marked stopped, as no update will
    /// come for them (a Stop in the middle of a command left its spinner and "Running…" for good).
    pub fn stop_tools(&mut self) -> Vec<Change> {
        let from = self.entries.iter().rposition(|e| matches!(e, Entry::User(_))).map_or(0, |i| i + 1);
        let mut out = vec![];
        for (index, e) in self.entries.iter_mut().enumerate().skip(from) {
            if let Entry::Tool(t) = e
                && matches!(t.status, ToolCallStatus::Pending | ToolCallStatus::InProgress)
                && !t.stopped
            {
                t.stopped = true;
                out.push(Change { index, new: false });
            }
        }
        out
    }

    /// The session went away in the middle of a turn: that turn gets no `Done`.
    pub fn drop_turn(&mut self) {
        self.turn_at = None;
    }

    pub fn apply(&mut self, update: SessionUpdate) -> Option<Change> {
        match update {
            SessionUpdate::UserMessageChunk(c) => Some(self.extend(text_of(&c.content), Entry::User)),
            SessionUpdate::AgentMessageChunk(c) => Some(self.extend(text_of(&c.content), Entry::Agent)),
            SessionUpdate::AgentThoughtChunk(c) => Some(self.extend(text_of(&c.content), Entry::Thought)),
            SessionUpdate::ToolCall(t) => {
                let mut tool = Tool {
                    id: t.tool_call_id.to_string(),
                    title: t.title,
                    kind: t.kind,
                    status: t.status,
                    input: String::new(),
                    output: String::new(),
                    stopped: false,
                };
                // a new call's text content is what it runs (Hermes: "$ ls -1"), unless it arrives already done
                let done = matches!(tool.status, ToolCallStatus::Completed | ToolCallStatus::Failed);
                if t.raw_input.is_none() && !done && !t.content.is_empty() {
                    tool.input = joined(&t.content).trim_start_matches("$ ").to_string();
                    fill(&mut tool, None, None, t.raw_output);
                } else {
                    fill(&mut tool, t.raw_input, Some(t.content), t.raw_output);
                }
                // a ToolCall for an id already shown (some agents resend it) replaces that entry
                match self.tool_index(&tool.id) {
                    Some(i) => {
                        self.entries[i] = Entry::Tool(tool);
                        Some(Change { index: i, new: false })
                    }
                    None => Some(self.push(Entry::Tool(tool))),
                }
            }
            SessionUpdate::ToolCallUpdate(u) => {
                let id = u.tool_call_id.to_string();
                let i = self.tool_index(&id)?;
                let Entry::Tool(tool) = &mut self.entries[i] else { return None };
                let f = u.fields;
                if let Some(title) = f.title {
                    tool.title = title;
                }
                if let Some(kind) = f.kind {
                    tool.kind = kind;
                }
                if let Some(status) = f.status {
                    tool.status = status;
                }
                fill(tool, f.raw_input, f.content, f.raw_output);
                Some(Change { index: i, new: false })
            }
            SessionUpdate::Plan(p) => {
                let items = p
                    .entries
                    .into_iter()
                    .map(|e| {
                        let status = format!("{:?}", e.status);
                        PlanItem { text: e.content, done: status == "Completed", active: status == "InProgress" }
                    })
                    .collect();
                // one plan, updated in place when it is the last thing shown
                match self.entries.last_mut() {
                    Some(Entry::Plan(old)) => {
                        *old = items;
                        Some(Change { index: self.entries.len() - 1, new: false })
                    }
                    _ => Some(self.push(Entry::Plan(items))),
                }
            }
            SessionUpdate::UsageUpdate(u) => {
                self.usage = Some((u.used, u.size));
                None
            }
            SessionUpdate::SessionInfoUpdate(u) => {
                if let Some(title) = serde_json::to_value(&u).ok().and_then(|v| v.get("title")?.as_str().map(String::from)) {
                    self.title = Some(title);
                }
                None
            }
            SessionUpdate::ConfigOptionUpdate(u) => {
                let v = serde_json::to_value(&u).unwrap_or_default();
                self.config = v
                    .get("configOptions")
                    .and_then(|o| o.as_array())
                    .map(|opts| opts.iter().filter_map(config_choice).collect())
                    .unwrap_or_default();
                self.options = v.get("configOptions").and_then(|o| o.as_array()).map(|opts| opts.iter().filter_map(config_option).collect()).unwrap_or_default();
                None
            }
            _ => None,
        }
    }

    pub fn ask(&mut self, id: u64, r: &RequestPermissionRequest) -> Change {
        let title = r.tool_call.fields.title.clone().unwrap_or_else(|| "Allow this tool call?".into());
        let options = r.options.iter().map(|o| (o.option_id.to_string(), o.name.clone(), o.kind)).collect();
        self.push(Entry::Permission(Permission { id, title, options, answer: None }))
    }

    pub fn answer(&mut self, id: u64, answer: String) -> Option<Change> {
        let i = self.entries.iter().position(|e| matches!(e, Entry::Permission(p) if p.id == id))?;
        let Entry::Permission(p) = &mut self.entries[i] else { return None };
        p.answer = Some(answer);
        Some(Change { index: i, new: false })
    }

    fn tool_index(&self, id: &str) -> Option<usize> {
        self.entries.iter().rposition(|e| matches!(e, Entry::Tool(t) if t.id == id))
    }

    /// Appends a streamed chunk to the last entry when it is of the same kind, else starts one.
    fn extend(&mut self, text: String, make: fn(String) -> Entry) -> Change {
        let last = self.entries.len().checked_sub(1);
        if let Some(i) = last {
            let same = match (&mut self.entries[i], make(String::new())) {
                (Entry::User(s), Entry::User(_)) | (Entry::Agent(s), Entry::Agent(_)) | (Entry::Thought(s), Entry::Thought(_)) => Some(s),
                _ => None,
            };
            if let Some(s) = same {
                s.push_str(&text);
                return Change { index: i, new: false };
            }
        }
        self.push(make(text))
    }
}

pub fn text_of(c: &ContentBlock) -> String {
    match c {
        ContentBlock::Text(t) => t.text.clone(),
        ContentBlock::Image(_) => "[image]".into(),
        ContentBlock::Audio(_) => "[audio]".into(),
        ContentBlock::ResourceLink(l) => format!("[{}]", l.uri),
        ContentBlock::Resource(_) => "[resource]".into(),
        _ => "[content]".into(),
    }
}

fn fill(tool: &mut Tool, raw_input: Option<serde_json::Value>, content: Option<Vec<ToolCallContent>>, raw_output: Option<serde_json::Value>) {
    if let Some(v) = raw_input {
        tool.input = match v.as_object().filter(|o| o.len() == 1).and_then(|o| o.get("command")).and_then(|c| c.as_str()) {
            Some(cmd) => cmd.to_string(),
            None => pretty(&v),
        };
    }
    if let Some(content) = content.filter(|c| !c.is_empty()) {
        tool.output = joined(&content);
    } else if let Some(v) = raw_output.filter(|_| tool.output.is_empty()) {
        tool.output = match v.as_str() {
            Some(s) => s.to_string(),
            None => pretty(&v),
        };
    }
}

fn joined(content: &[ToolCallContent]) -> String {
    content
        .iter()
        .map(|c| match c {
            ToolCallContent::Content(c) => text_of(&c.content),
            ToolCallContent::Diff(d) => format!("diff {}", d.path.display()),
            ToolCallContent::Terminal(t) => format!("[terminal {}]", t.terminal_id),
            _ => "[content]".into(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// One config option as (category or id, the current choice's name).
fn config_choice(o: &serde_json::Value) -> Option<(String, String)> {
    let key = o.get("category").or_else(|| o.get("id"))?.as_str()?.to_string();
    let current = o.get("currentValue")?;
    let name = o
        .get("options")
        .and_then(|x| x.as_array())
        .and_then(|opts| opts.iter().find(|x| x.get("value") == Some(current)))
        .and_then(|x| x.get("name")?.as_str().map(String::from))
        .unwrap_or_else(|| current.as_str().map(String::from).unwrap_or_else(|| current.to_string()));
    Some((key, name))
}

fn config_option(o: &serde_json::Value) -> Option<ConfigOption> {
    let s = |v: &serde_json::Value, k: &str| v.get(k).and_then(|x| x.as_str()).map(String::from);
    if o.get("type").and_then(|t| t.as_str()).is_some_and(|t| t != "select") {
        return None;
    }
    let choices: Vec<(String, String)> = o
        .get("options")?
        .as_array()?
        .iter()
        // grouped choices ({name, group, options: [..]}) are listed one after another
        .flat_map(|c| match c.get("options").and_then(|g| g.as_array()) {
            Some(group) => group.iter().collect::<Vec<_>>(),
            None => vec![c],
        })
        .filter_map(|c| {
            let value = s(c, "value")?;
            Some((value.clone(), s(c, "name").unwrap_or(value)))
        })
        .collect();
    let id = s(o, "id")?;
    Some(ConfigOption {
        name: s(o, "name").unwrap_or_else(|| id.clone()),
        category: s(o, "category").unwrap_or_default(),
        value: s(o, "currentValue").unwrap_or_default(),
        id,
        choices,
    })
}

fn pretty(v: &serde_json::Value) -> String {
    serde_json::to_string_pretty(v).unwrap_or_else(|_| v.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol::v1::schema::{ContentChunk, TextContent, ToolCall, ToolCallUpdate, ToolCallUpdateFields};

    fn chunk(s: &str) -> ContentChunk {
        ContentChunk::new(ContentBlock::Text(TextContent::new(s)))
    }

    #[test]
    fn a_turn_prompted_here_ends_with_how_long_it_took() {
        let mut t = Thread::default();
        t.prompt("hi".into(), 1_000);
        t.push(Entry::Agent("hello".into()));
        assert_eq!(t.end_turn(138_000, false), Some(Change { index: 2, new: true }));
        assert_eq!(t.entries[2], Entry::Done { took_ms: 137_000, at_ms: 138_000, stopped: false });
        // one Done per turn; a turn the agent replays (no prompt here) or one whose session went away gets none
        assert_eq!(t.end_turn(139_000, false), None);
        t.apply(SessionUpdate::UserMessageChunk(chunk("again")));
        assert_eq!(t.end_turn(140_000, false), None);
        t.prompt("third".into(), 150_000);
        t.drop_turn();
        assert_eq!(t.end_turn(160_000, true), None);
        t.prompt("fourth".into(), 170_000);
        assert_eq!(t.end_turn(175_000, true), Some(Change { index: 6, new: true }));
        assert_eq!(t.entries[6], Entry::Done { took_ms: 5_000, at_ms: 175_000, stopped: true });
    }

    #[test]
    fn chunks_extend_their_entry_and_tools_update_in_place() {
        let mut t = Thread::default();
        t.push(Entry::User("hi".into()));
        t.apply(SessionUpdate::AgentThoughtChunk(chunk("let me ")));
        t.apply(SessionUpdate::AgentThoughtChunk(chunk("look")));
        let tool = ToolCall::new("t1", "ls").kind(ToolKind::Execute).raw_input(serde_json::json!({"command": "ls -la"}));
        assert_eq!(t.apply(SessionUpdate::ToolCall(tool)), Some(Change { index: 2, new: true }));
        let done = ToolCallUpdate::new("t1", ToolCallUpdateFields::new().status(ToolCallStatus::Completed).raw_output(serde_json::json!("a\nb")));
        assert_eq!(t.apply(SessionUpdate::ToolCallUpdate(done)), Some(Change { index: 2, new: false }));
        t.apply(SessionUpdate::AgentMessageChunk(chunk("Two ")));
        t.apply(SessionUpdate::AgentMessageChunk(chunk("files.")));
        assert_eq!(t.entries[1], Entry::Thought("let me look".into()));
        let Entry::Tool(tool) = &t.entries[2] else { panic!() };
        assert_eq!((tool.input.as_str(), tool.output.as_str(), tool.status), ("ls -la", "a\nb", ToolCallStatus::Completed));
        assert_eq!(t.entries[3], Entry::Agent("Two files.".into()));
        assert_eq!(t.entries.len(), 4);
    }

    /// Stopped in the middle of two tools (one done): the running one reads stopped, the earlier turn's
    /// running tool (left so by an older build) is not this turn's, and a second stop changes nothing.
    #[test]
    fn a_turns_running_tools_read_stopped_at_its_end() {
        let mut t = Thread::default();
        let call = |id: &str| SessionUpdate::ToolCall(ToolCall::new(id.to_string(), "ls").kind(ToolKind::Execute).status(ToolCallStatus::InProgress));
        t.prompt("first".into(), 1_000);
        t.apply(call("old"));
        t.prompt("second".into(), 2_000);
        t.apply(call("a"));
        t.apply(SessionUpdate::ToolCallUpdate(ToolCallUpdate::new("a", ToolCallUpdateFields::new().status(ToolCallStatus::Completed))));
        t.apply(call("b"));
        assert_eq!(t.stop_tools(), [Change { index: 4, new: false }]);
        let stopped: Vec<(String, bool)> = t.entries.iter().filter_map(|e| if let Entry::Tool(x) = e { Some((x.id.clone(), x.stopped)) } else { None }).collect();
        assert_eq!(stopped, [("old".to_string(), false), ("a".to_string(), false), ("b".to_string(), true)]);
        assert!(t.stop_tools().is_empty());
    }

    #[test]
    fn a_new_calls_text_is_its_command_and_the_update_its_output() {
        use agent_client_protocol::v1::schema::{Content, ToolCallContent};
        let text = |s: &str| ToolCallContent::Content(Content::new(ContentBlock::Text(TextContent::new(s))));
        let mut t = Thread::default();
        t.apply(SessionUpdate::ToolCall(ToolCall::new("c", "terminal: ls -1").kind(ToolKind::Execute).content(vec![text("$ ls -1")])));
        let done = ToolCallUpdate::new("c", ToolCallUpdateFields::new().status(ToolCallStatus::Completed).content(vec![text("a.txt\nb.txt")]));
        t.apply(SessionUpdate::ToolCallUpdate(done));
        let Entry::Tool(tool) = &t.entries[0] else { panic!() };
        assert_eq!((tool.input.as_str(), tool.output.as_str()), ("ls -1", "a.txt\nb.txt"));
    }

    #[test]
    fn config_options_keep_their_choices() {
        // as Hermes sends it after session/new
        let u: SessionUpdate = serde_json::from_value(serde_json::json!({"sessionUpdate": "config_option_update", "configOptions": [
            {"id": "model", "name": "Model", "category": "model", "type": "select", "currentValue": "deepseek:deepseek-v4-pro",
             "options": [{"name": "DeepSeek · deepseek-flash", "value": "deepseek:deepseek-flash"}, {"name": "DeepSeek · deepseek-v4-pro", "value": "deepseek:deepseek-v4-pro"}]},
            {"id": "reasoning_effort", "name": "Reasoning effort", "category": "thought_level", "type": "select", "currentValue": "default",
             "options": [{"group": "g", "name": "Levels", "options": [{"name": "Default", "value": "default"}, {"name": "High", "value": "high"}]}]}
        ]}))
        .unwrap();
        let mut t = Thread::default();
        t.apply(u);
        assert_eq!(t.config, [("model".to_string(), "DeepSeek · deepseek-v4-pro".to_string()), ("thought_level".to_string(), "default".to_string())]);
        assert_eq!(t.options.len(), 2);
        assert_eq!((t.options[1].id.as_str(), t.options[1].value.as_str()), ("reasoning_effort", "default"));
        assert_eq!(t.options[1].choices, [("default".to_string(), "Default".to_string()), ("high".to_string(), "High".to_string())]);
    }
}
