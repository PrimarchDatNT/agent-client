//! The agent connection: spawns the agent command (`hermes-acp`, `claude-agent-acp`, `ssh hp hermes-acp`), speaks ACP v1 over
//! its stdio on a thread of its own, and talks to the UI through two channels. Every raw JSON-RPC line in both
//! directions (and the agent's stderr) is passed on too, for the trace view.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::v1::schema::{
    CancelNotification, ConfigOptionUpdate, ContentBlock, DeleteSessionRequest, Implementation, InitializeRequest, ListSessionsRequest, LoadSessionRequest,
    NewSessionRequest,
    PermissionOptionId, PromptRequest, RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse,
    SelectedPermissionOutcome, SessionNotification, SessionUpdate, SetSessionConfigOptionRequest, TextContent,
};
use agent_client_protocol::{AcpAgent, Agent, LineDirection, Responder, V1};
use async_channel::{Receiver, Sender};
use serde::{Deserialize, Serialize};

use crate::agents::Kind;

/// Which way a raw line went.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Dir {
    /// to the agent
    Out,
    /// from the agent
    In,
    /// the agent's stderr
    Err,
}

/// Everything a session's log holds. The connection sends all but `Prompt` and `Answered`, which the service
/// (`daemon.rs`) logs itself when a window sends a prompt or answers a request, so every window shows them.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Event {
    Trace(Dir, String),
    /// initialized and a session is open; what its `initialize` says it does besides: list its sessions
    /// (`session/list`), open one again (`session/load`), delete one (`session/delete`)
    Ready {
        agent: String,
        session: String,
        #[serde(default)]
        list: bool,
        #[serde(default)]
        load: bool,
        #[serde(default)]
        delete: bool,
    },
    Update(SessionUpdate),
    /// the agent asks before a tool call; answer with `Command::Permission(id, ..)`
    Permission { id: u64, request: RequestPermissionRequest },
    /// the prompt turn finished: its stop reason, or the error
    TurnEnded(String),
    /// the connection ended (the error, or "closed")
    Closed(String),
    /// a line of the model API trace (see `api.rs`)
    Api(String),
    /// the turn guard stopped the turn (`guard.rs`): the limit it passed
    Guarded(String),
    /// a prompt sent to the agent
    Prompt(String),
    /// a permission request answered: the option's name, or "cancelled"
    Answered { id: u64, label: String },
    /// the agent's settings on its machine, as the service read them (`proto::ToService::AgentSettings`):
    /// ("compression.threshold", "0.5") pairs, or why they couldn't be read or set
    Settings {
        values: Vec<(String, String)>,
        #[serde(default)]
        error: String,
    },
    /// something the client did that failed, for the chat (a config option the agent refused)
    Failed(String),
    /// the agent's sessions, newest first, as `Command::ListPast` asked (ACP `session/list`), or why not
    Past {
        list: Vec<PastSession>,
        #[serde(default)]
        error: String,
    },
    /// one of the agent's past sessions deleted for good (`proto::ToService::DeletePast`), or why it wasn't
    Deleted {
        id: String,
        #[serde(default)]
        error: String,
    },
}

/// One of the agent's sessions, open or not, that `session/load` can open again with its history.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct PastSession {
    pub id: String,
    pub cwd: String,
    #[serde(default)]
    pub title: String,
    /// as the agent gives it (ISO 8601)
    #[serde(default)]
    pub updated: String,
}

#[derive(Debug)]
pub enum Command {
    Prompt(String),
    Cancel,
    /// the chosen option, or None to cancel the request
    Permission(u64, Option<PermissionOptionId>),
    /// a session config option's id and the value picked
    SetConfig(String, String),
    /// the agent's sessions, answered with `Event::Past`
    ListPast,
    /// one of them deleted (ACP `session/delete`), answered with `Event::Deleted`
    Delete(String),
}

type Pending = Arc<Mutex<HashMap<u64, Responder<RequestPermissionResponse, V1>>>>;

/// Starts the connection on its own thread; it runs until `commands` closes or the agent exits. Once the session
/// is open, what its kind runs beside it starts too (`Kind::beside`: Hermes's model API trace, with
/// `api_trace`). With `load`, the agent's session of that id is opened again (ACP `session/load`: the agent
/// replays its history as updates) instead of a new one.
pub fn spawn(args: Vec<String>, kind: Kind, cwd: PathBuf, load: Option<String>, api_trace: bool, events: Sender<Event>, commands: Receiver<Command>) {
    std::thread::Builder::new()
        .name("acp".into())
        .spawn(move || {
            let end = match futures::executor::block_on(run(args, kind, cwd, load, api_trace, events.clone(), commands)) {
                Ok(()) => "closed".to_string(),
                Err(e) => e.to_string(),
            };
            let _ = events.send_blocking(Event::Closed(end));
        })
        .expect("acp thread");
}

#[allow(clippy::too_many_arguments)]
async fn run(args: Vec<String>, kind: Kind, cwd: PathBuf, load: Option<String>, api_trace: bool, events: Sender<Event>, commands: Receiver<Command>) -> anyhow::Result<()> {
    let tx = events.clone();
    let command = args.clone();
    let agent = AcpAgent::from_args(args)?.with_debug(move |line: &str, dir: LineDirection| {
        let dir = match dir {
            LineDirection::Stdin => Dir::Out,
            LineDirection::Stdout => Dir::In,
            LineDirection::Stderr => Dir::Err,
        };
        let _ = tx.try_send(Event::Trace(dir, line.to_string()));
    });
    let pending: Pending = Arc::default();
    let next_id = Arc::new(AtomicU64::new(1));

    let (on_update, on_permission, waiting) = (events.clone(), events.clone(), pending.clone());
    agent_client_protocol::Client
        .v1()
        .on_receive_notification(
            async move |n: SessionNotification, _cx| {
                let _ = on_update.send(Event::Update(n.update)).await;
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_request(
            // runs inside the dispatch loop: park the responder and return, the UI answers later
            async move |request: RequestPermissionRequest, responder, _cx| {
                let id = next_id.fetch_add(1, Ordering::Relaxed);
                waiting.lock().unwrap().insert(id, responder);
                let _ = on_permission.send(Event::Permission { id, request }).await;
                Ok(())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_with(agent, async move |cx: ConnectionTo<Agent>| {
            let init = cx
                .send_request(
                    InitializeRequest::new(ProtocolVersion::V1)
                        .client_info(Implementation::new("agent-client", env!("CARGO_PKG_VERSION"))),
                )
                .block_task()
                .await?;
            let (session, options) = match load {
                Some(id) => {
                    let loaded = cx.send_request(LoadSessionRequest::new(id.clone(), cwd)).block_task().await?;
                    (agent_client_protocol::v1::schema::SessionId::new(id), loaded.config_options)
                }
                None => {
                    let opened = cx.send_request(NewSessionRequest::new(cwd)).block_task().await?;
                    (opened.session_id, opened.config_options)
                }
            };
            let caps = &init.agent_capabilities;
            let (list, load, delete) = (caps.session_capabilities.list.is_some(), caps.load_session, caps.session_capabilities.delete.is_some());
            let agent = init.agent_info.map(|a| a.name).unwrap_or_else(|| "agent".into());
            // dropped with this future, when the session closes or the agent exits
            let _beside = kind.beside(&command, &session.to_string(), api_trace, events.clone());
            let _ = events.send(Event::Ready { agent, session: session.to_string(), list, load, delete }).await;
            // the session's config options come with it (Hermes sends its first update only after a prompt):
            // logged as that update, so the pickers show from the start
            if let Some(options) = options.filter(|o| !o.is_empty()) {
                let _ = events.send(Event::Update(SessionUpdate::ConfigOptionUpdate(ConfigOptionUpdate::new(options)))).await;
            }

            while let Ok(cmd) = commands.recv().await {
                match cmd {
                    Command::Prompt(text) => {
                        let (cx2, sid, ev) = (cx.clone(), session.clone(), events.clone());
                        // a task of its own, so cancel and permission answers get through while the turn runs
                        cx.spawn(async move {
                            let prompt = PromptRequest::new(sid, vec![ContentBlock::Text(TextContent::new(text))]);
                            let end = match cx2.send_request(prompt).block_task().await {
                                Ok(r) => format!("{:?}", r.stop_reason),
                                Err(e) => format!("error: {e}"),
                            };
                            let _ = ev.send(Event::TurnEnded(end)).await;
                            Ok(())
                        })?;
                    }
                    Command::Cancel => cx.send_notification(CancelNotification::new(session.clone()))?,
                    Command::SetConfig(id, value) => {
                        let (cx2, sid, ev) = (cx.clone(), session.clone(), events.clone());
                        cx.spawn(async move {
                            let request = SetSessionConfigOptionRequest::new(sid, id.clone(), value.as_str());
                            // the reply holds every option as it is now: logged as the update it amounts to (an
                            // agent that sends one itself as well changes nothing by it); an empty one says nothing
                            let ev2 = match cx2.send_request(request).block_task().await {
                                Ok(r) if r.config_options.is_empty() => None,
                                Ok(r) => Some(Event::Update(SessionUpdate::ConfigOptionUpdate(ConfigOptionUpdate::new(r.config_options)))),
                                Err(e) => Some(Event::Failed(format!("{id} = {value}: {e}"))),
                            };
                            if let Some(e) = ev2 {
                                let _ = ev.send(e).await;
                            }
                            Ok(())
                        })?;
                    }
                    Command::ListPast => {
                        let (cx2, ev) = (cx.clone(), events.clone());
                        cx.spawn(async move {
                            let _ = ev.send(list_past(&cx2).await).await;
                            Ok(())
                        })?;
                    }
                    Command::Delete(id) => {
                        let (cx2, ev) = (cx.clone(), events.clone());
                        cx.spawn(async move {
                            let error = match cx2.send_request(DeleteSessionRequest::new(id.clone())).block_task().await {
                                Ok(_) => String::new(),
                                Err(e) => e.to_string(),
                            };
                            let _ = ev.send(Event::Deleted { id, error }).await;
                            Ok(())
                        })?;
                    }
                    Command::Permission(id, choice) => {
                        if let Some(responder) = pending.lock().unwrap().remove(&id) {
                            let outcome = match choice {
                                Some(option) => RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(option)),
                                None => RequestPermissionOutcome::Cancelled,
                            };
                            responder.respond(RequestPermissionResponse::new(outcome))?;
                        }
                    }
                }
            }
            Ok(())
        })
        .await?;
    Ok(())
}

/// The agent's sessions through `session/list`, page after page up to `PAST_MAX`.
async fn list_past(cx: &ConnectionTo<Agent>) -> Event {
    const PAST_MAX: usize = 300;
    let mut list = vec![];
    let mut cursor: Option<String> = None;
    loop {
        let mut request = ListSessionsRequest::new();
        request.cursor = cursor.take();
        match cx.send_request(request).block_task().await {
            Ok(r) => {
                list.extend(r.sessions.into_iter().map(|s| PastSession {
                    id: s.session_id.to_string(),
                    cwd: s.cwd.to_string_lossy().into_owned(),
                    title: s.title.unwrap_or_default(),
                    updated: s.updated_at.unwrap_or_default(),
                }));
                match r.next_cursor {
                    Some(c) if list.len() < PAST_MAX => cursor = Some(c),
                    _ => break,
                }
            }
            Err(e) => return Event::Past { list, error: e.to_string() },
        }
    }
    Event::Past { list, error: String::new() }
}
