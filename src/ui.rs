//! A session's view, laid out and colored as claude-sessions is: on the left the tree (the service's sessions,
//! this one as a card with its model, context and buttons, then its model API calls turn by turn, then its
//! protocol traffic), in the
//! middle the chat drawn the way Claude Code draws itself in a terminal (`>` prompts on a band, `●` replies,
//! tool lines with their `⎿` output, a braille spinner and `Working…` while a turn runs) or, on its other tab, the
//! session's trajectory (`ledger.rs`), on the right an inspector for the call or the traffic picked in the tree or
//! the record picked in the trajectory, and a status bar along the bottom.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

use agent_client_protocol::v1::schema::{PermissionOptionKind, ToolCallStatus, ToolKind};
use gpui::prelude::*;
use gpui::{
    AnyElement, App, ClickEvent, Context, Div, Entity, FocusHandle, FollowMode, FontWeight, KeyDownEvent, ListAlignment, ListState, MouseButton,
    ImageSource, RenderImage, ScrollHandle, SharedString, Stateful, Subscription, WeakEntity, Window, WindowId, Anchor, anchored, deferred, div, img, list, px,
};
use std::sync::Arc;
use gpui_component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_component::menu::{ContextMenuExt, PopupMenuItem};
use gpui_component::text::TextView;
use gpui_base::{SelectableText, TextSelection};
use gpui_component::{h_flex, h_resizable, resizable_panel, v_flex};

use crate::acp::{Dir, Event, PastSession};
use crate::hub::{Conn, Hub};
use crate::proto::{Caps, SessionInfo, Status, ToService, now_ms};
use crate::api::{ApiTrace, CallState, Item, Style};
use crate::style::*;
use crate::thread::{ConfigOption, Entry, Thread};
use crate::trajectory::{At, Trajectory};

mod ledger;

/// A HISTORY row: its agent (`SessionInfo::agent_key`), the agent's name, whether it deletes sessions, the
/// session, where it ran, and its folder's listing.
type PastRow = (String, String, bool, PastSession, String, Option<Arc<crate::icons::Folder>>);

const MAC: bool = cfg!(target_os = "macos");
/// claude-sessions' tree geometry: the connector line under the section caret, the icon column
const LINE_X: f32 = 18.0;
const ROW_X: f32 = 32.0;
const CALL_H: f32 = 50.0;
const SESSION_H: f32 = 56.0;
/// The spinner while waiting for the agent: cli-spinners' "dots", a frame every 80 ms. Each frame is drawn as
/// the braille cell it names (`spinner_el`), not as text: fonts disagree on braille (RobotoMono Nerd Font has
/// square dots on the HP, none on the Mac, where Apple Braille's are tiny).
const SPINNER: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
const SPIN_MS: u64 = 80;
const SPIN_BEHIND_MS: u64 = 1000;
/// The new-session dialog: its distance from the window's top, a folder row's height, and its rows' (8 of them)
const NEW_TOP: f32 = 96.;
const NEW_ROW_H: f32 = 34.;
const NEW_ROWS_H: f32 = 8. * NEW_ROW_H;

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Starting,
    Ready,
    Running,
    Closed,
}

/// What the inspector on the right shows.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Inspect {
    None,
    /// a record of the trajectory: a request (also from the tree), a tool run, a prompt, a system change
    Rec(At),
    Acp,
}

/// What the main pane shows.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pane {
    Chat,
    Trajectory,
}

pub struct TraceLine {
    /// the event's seq in the session's log
    pub seq: u64,
    pub at: f32,
    pub dir: Dir,
    pub text: String,
}

struct TraceRow {
    first: usize,
    count: usize,
    key: String,
}

pub struct ChatView {
    thread: Thread,
    /// each agent message's parsed markdown, by entry: a `TextView::markdown` element keeps it only from one frame
    /// to the next, so a message scrolled out of the list's range (or the session switched away) was parsed anew
    /// when it came back, a long one in the background: drawn empty for a frame, the list jumped
    md: Rc<RefCell<HashMap<usize, Entity<gpui_component::text::TextViewState>>>>,
    /// chat entries folded open (thinking, long tool output)
    open: HashSet<usize>,
    chat: ListState,
    trace: Vec<TraceLine>,
    /// the traffic list: runs of lines, a run of the same streamed chunk kind folded into one row
    trace_rows: Vec<TraceRow>,
    trace_open: HashSet<usize>,
    trace_list: ListState,
    /// the folded turns' traffic was asked for (the service sends it only on request, `ToService::Traffic`), and
    /// while it comes, the seq it goes up to and its lines so far
    traffic_asked: bool,
    traffic_in: Option<(u64, Vec<TraceLine>)>,
    /// the trajectory is behind the API trace: made again before the next frame (once for many events)
    ledger_stale: bool,
    /// token use of the last finished turn, from the prompt's result
    turn: Option<String>,
    api: ApiTrace,
    /// how many earlier calls beyond the newest turn the tree lists ("N earlier calls" reveals 10 more)
    api_more: usize,
    /// sections of an inspected record shown whole: (record, tab, section)
    api_full: HashSet<(At, usize, usize)>,
    inspect: Inspect,
    /// the inspector's tab
    tab: usize,
    pane: Pane,
    /// the trace as one ledger (`trajectory.rs`), and its rows as the Trajectory tab shows them
    traj: Trajectory,
    traj_rows: Vec<ledger::Row>,
    traj_list: ListState,
    /// turns folded in the ledger, by number
    traj_folded: HashSet<usize>,
    /// tool runs shown as records of their own
    traj_tools: bool,
    /// the overview in real time, idle gaps not cut
    traj_real: bool,
    traj_query: Entity<InputState>,
    /// the search, lowercase
    traj_q: String,
    /// the tree's sections folded: API calls, protocol
    folded: [bool; 2],
    /// the session card's details folded (a click on its row)
    details_folded: bool,
    /// the composer's open menu: an option's id, or "compact"
    menu: Option<String>,
    /// "Delete this session?" open for a HISTORY session: its agent (`SessionInfo::agent_key`), the session,
    /// and its place and age as its row shows them
    ask_delete: Option<(String, PastSession, String)>,
    /// the new-session dialog open (`+`), the agent picked in it (`AgentDef::id`), its folder field
    new_open: bool,
    new_agent: String,
    /// the dialog's machine (`MachineInfo::name`; empty: the service's own)
    new_machine: String,
    new_folder: Entity<InputState>,
    /// the agent's settings on its machine (`Event::Settings`): ("compression.threshold", "0.5"); why they
    /// couldn't be read or set; a change on its way
    settings: Vec<(String, String)>,
    settings_error: String,
    settings_saving: bool,
    tree_scroll: ScrollHandle,
    inspect_scroll: ScrollHandle,
    input: Entity<TextareaState>,
    /// the window the inputs above were made in: their focus/blur listeners are bound to it, so a view
    /// rendered in a new window (reopened from the tray) gets new inputs, the text copied over
    input_window: WindowId,
    /// the service connection this session goes through (none in screenshots)
    hub: Option<WeakEntity<Hub>>,
    /// the service's id of the session
    sid: String,
    /// the last logged event applied: one seen again (after a reconnect) is skipped
    last_seq: u64,
    /// when the service opened the session, ms since the epoch: trace times count from it
    created_ms: u64,
    /// the spinner's timer runs
    spinning: bool,
    /// "Close session" was clicked once while a turn ran: the next click stops it
    close_armed: bool,
    state: State,
    agent: String,
    /// the agent's name to show ("Claude Code")
    label: String,
    /// where the agent runs: "hp · /tmp/acp-probe"
    place: String,
    /// the session's folder on the agent's machine, and what is in it once listed (for its icon)
    cwd: String,
    /// that machine, as the service calls it (empty: the service's own)
    machine: String,
    folder: Option<crate::icons::Folder>,
    session: String,
    turn_started: Option<Instant>,
    /// Stop was pressed in this turn: the agent is told, the turn not ended yet.
    stopping: bool,
    /// the turn guard stopped the last turn: the limit it passed (`Event::Guarded`), until the next prompt
    guarded: Option<String>,
    started: Instant,
    _subs: Vec<Subscription>,
    /// ⌘K's overlay is up (`find.rs`): its field, the hit picked, and while up the keys ↑ ↓ taken from the field
    find_open: bool,
    find_query: Entity<InputState>,
    find_pick: usize,
    find_keys: Option<Subscription>,
    find_scroll: ScrollHandle,
    /// the window's view while no session is shown (`home`): no session of its own, the tree's sessions, HISTORY
    /// and `+` around a New session button; `focus` takes the keys (⌘K) as no composer shows
    home: bool,
    focus: FocusHandle,
}

impl ChatView {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        title: String,
        place: String,
        thread: Thread,
        api: ApiTrace,
        trace: Vec<TraceLine>,
        link: Option<(WeakEntity<Hub>, SessionInfo)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let chat = ListState::new(thread.entries.len(), ListAlignment::Top, px(600.));
        chat.set_follow_mode(FollowMode::Tail);
        let mut trace_rows = vec![];
        let mut turn = None;
        for (i, l) in trace.iter().enumerate() {
            fold_in(&mut trace_rows, i, l);
            turn = turn_usage(l).or(turn);
        }
        let trace_list = ListState::new(trace_rows.len(), ListAlignment::Top, px(600.));
        trace_list.set_follow_mode(FollowMode::Tail);
        let label = link.as_ref().map_or_else(|| "Hermes".to_string(), |(_, info)| info.label());
        let input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 8).placeholder(format!("Message {label}…")).submit_on_enter(true));
        let traj_query = cx.new(|cx| InputState::new(window, cx).placeholder("Search the trajectory"));
        let new_folder = cx.new(|cx| InputState::new(window, cx).placeholder("~/Projects/…"));
        let find_query = cx.new(|cx| InputState::new(window, cx).placeholder("Find a session on any machine: title, prompt, folder, machine"));
        let input_window = window.window_handle().window_id();
        let traj_list = ListState::new(0, ListAlignment::Top, px(600.));
        traj_list.set_follow_mode(FollowMode::Tail);
        let state = if link.is_some() { State::Starting } else { State::Ready };
        let (hub, info) = match link {
            Some((hub, info)) => (Some(hub), info),
            None => (None, SessionInfo { created: now_ms(), ..Default::default() }),
        };
        let mut this = Self {
            thread,
            open: HashSet::new(),
            chat,
            trace,
            md: Default::default(),
            trace_rows,
            trace_open: HashSet::new(),
            trace_list,
            traffic_asked: false,
            traffic_in: None,
            ledger_stale: false,
            turn,
            api,
            api_more: 0,
            api_full: HashSet::new(),
            inspect: Inspect::None,
            tab: 0,
            pane: Pane::Chat,
            traj: Trajectory { records: vec![], turns: vec![], number: Default::default() },
            traj_rows: vec![],
            traj_list,
            traj_folded: HashSet::new(),
            traj_tools: true,
            traj_real: false,
            traj_query,
            traj_q: String::new(),
            folded: [false, false],
            details_folded: false,
            menu: None,
            ask_delete: None,
            new_open: false,
            new_agent: String::new(),
            new_machine: String::new(),
            new_folder,
            settings: vec![],
            settings_error: String::new(),
            settings_saving: false,
            tree_scroll: ScrollHandle::new(),
            inspect_scroll: ScrollHandle::new(),
            input,
            input_window,
            hub,
            sid: info.sid,
            last_seq: 0,
            created_ms: info.created,
            spinning: false,
            close_armed: false,
            state,
            agent: title,
            label,
            place,
            cwd: info.cwd,
            machine: info.machine,
            folder: None,
            session: String::new(),
            turn_started: None,
            stopping: false,
            guarded: None,
            started: Instant::now(),
            _subs: vec![],
            find_open: false,
            find_query,
            find_pick: 0,
            find_keys: None,
            find_scroll: ScrollHandle::new(),
            home: false,
            focus: cx.focus_handle(),
        };
        this.subscribe_inputs(window, cx);
        this.refresh_ledger();
        this
    }

    /// The subscriptions the composer and the search box need; `_subs` holds them for the view's life. Made
    /// anew with every window the inputs are mounted in (they are remounted after a tray reopen, see `render`).
    fn subscribe_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.input.clone();
        let sub = cx.subscribe_in(&input, window, |this: &mut Self, input, ev: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { shift: false, .. } = ev {
                let text = input.read(cx).value().to_string();
                if text.trim().is_empty() || this.state != State::Ready || !this.connected(cx) {
                    return;
                }
                input.update(cx, |s, cx| s.set_value("", window, cx));
                this.send(text, cx);
            }
        });
        let traj_query = self.traj_query.clone();
        let search = cx.subscribe(&traj_query, |this: &mut Self, input, ev: &InputEvent, cx| {
            if let InputEvent::Change = ev {
                this.traj_q = input.read(cx).value().trim().to_lowercase();
                this.refresh_ledger();
                cx.notify();
            }
        });
        let new_folder = self.new_folder.clone();
        let folder = cx.subscribe_in(&new_folder, window, |this: &mut Self, input, ev: &InputEvent, _, cx| match ev {
            InputEvent::Change => {
                let text = input.read(cx).value().to_string();
                let machine = this.new_machine.clone();
                if let Some(h) = this.hub_entity() {
                    h.update(cx, |h, cx| h.ask_folders(&machine, &text, cx));
                }
            }
            InputEvent::PressEnter { .. } => this.start_new(None, cx),
            _ => {}
        });
        let find_query = self.find_query.clone();
        let find = cx.subscribe(&find_query, |this: &mut Self, _, ev: &InputEvent, cx| match ev {
            InputEvent::Change => {
                this.find_pick = 0;
                this.find_scroll.scroll_to_item(0);
                cx.notify();
            }
            InputEvent::PressEnter { .. } => this.find_go(None, cx),
            _ => {}
        });
        self._subs = vec![sub, search, folder, find];
    }

    /// The view of one of the service's sessions; its events come through the hub (`on_logged`).
    pub fn for_session(hub: WeakEntity<Hub>, info: SessionInfo, place: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name = if info.name.is_empty() { info.label().to_lowercase() } else { info.name.clone() };
        Self::new(name, place, Thread::default(), ApiTrace::default(), vec![], Some((hub, info)), window, cx)
    }

    /// The window's view while no session is shown: `info` names no session, only the machine, folder and agent
    /// that New session starts on.
    pub fn home(hub: WeakEntity<Hub>, info: SessionInfo, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut v = Self::new(String::new(), String::new(), Thread::default(), ApiTrace::default(), vec![], Some((hub, info)), window, cx);
        v.home = true;
        v.state = State::Ready;
        v.label = "Agent Client".into();
        v
    }

    pub fn last_seq(&self) -> u64 {
        self.last_seq
    }

    pub fn cwd(&self) -> &str {
        &self.cwd
    }

    pub fn machine(&self) -> &str {
        &self.machine
    }

    pub fn set_place(&mut self, place: String) {
        self.place = place;
    }

    fn hub_entity(&self) -> Option<Entity<Hub>> {
        self.hub.as_ref().and_then(|h| h.upgrade())
    }

    /// What this session's agent has (the service's word; a screenshot's view has Hermes's).
    fn caps(&self, cx: &App) -> Caps {
        self.hub_entity()
            .and_then(|h| h.read(cx).sessions.iter().find(|i| i.sid == self.sid).map(|i| i.caps()))
            .unwrap_or_else(|| SessionInfo::default().caps())
    }

    /// The new-session dialog (`+`): this session's machine and agent picked, its folder in the field, the rows
    /// for it asked.
    pub fn focus_composer(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.home {
            window.focus(&self.focus, cx);
            return;
        }
        self.input.update(cx, |s, cx| s.focus(window, cx));
    }

    /// ⌘K: the overlay finding a session on any machine (`find.rs`). ↑ ↓ pick a hit while it is up: taken before
    /// the field, which would move its caret with them.
    fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.hub_entity().is_none() {
            return;
        }
        self.find_open = true;
        self.new_open = false;
        self.menu = None;
        self.find_pick = 0;
        self.find_query.update(cx, |s, cx| {
            s.set_value("", window, cx);
            s.focus(window, cx);
        });
        let me = cx.entity().downgrade();
        let wid = window.window_handle().window_id();
        self.find_keys = Some(cx.intercept_keystrokes(move |e, window, cx| {
            let k = &e.keystroke;
            let step = match k.key.as_str() {
                "up" => -1,
                "down" => 1,
                _ => return,
            };
            if window.window_handle().window_id() != wid || k.modifiers.modified() {
                return;
            }
            if me.update(cx, |v, cx| v.find_step(step, cx)).is_ok() {
                cx.stop_propagation();
            }
        }));
        cx.notify();
    }

    fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find_open = false;
        self.find_keys = None;
        self.input.update(cx, |s, cx| s.focus(window, cx));
        cx.notify();
    }

    fn find_hits(&self, cx: &App) -> Vec<crate::find::Hit> {
        let query = self.find_query.read(cx).value().to_string();
        self.hub_entity().map(|h| crate::find::hits(h.read(cx), &query)).unwrap_or_default()
    }

    fn find_step(&mut self, step: i32, cx: &mut Context<Self>) {
        let n = self.find_hits(cx).len();
        if n == 0 {
            return;
        }
        self.find_pick = (self.find_pick as i32 + step).clamp(0, n as i32 - 1) as usize;
        self.find_scroll.scroll_to_item(self.find_pick);
        cx.notify();
    }

    /// The hit picked (or `pick`) opened: an open session shown, a past one opened again on its machine.
    fn find_go(&mut self, pick: Option<usize>, cx: &mut Context<Self>) {
        let Some(hub) = self.hub_entity() else { return };
        let Some(hit) = self.find_hits(cx).into_iter().nth(pick.unwrap_or(self.find_pick)) else { return };
        self.find_open = false;
        self.find_keys = None;
        hub.update(cx, |h, cx| match &hit.found {
            crate::find::Found::Open(sid) => h.select(sid, cx),
            crate::find::Found::Past(key, p) => h.open_past(key, p, cx),
        });
        cx.notify();
    }

    /// ⌘J: the next session waiting for an answer, on whichever machine.
    fn next_waiting(&mut self, cx: &mut Context<Self>) {
        let Some(hub) = self.hub_entity() else { return };
        let next = {
            let h = hub.read(cx);
            crate::find::next_waiting(&h.sessions, h.selected.as_deref())
        };
        if let Some(sid) = next {
            hub.update(cx, |h, cx| h.select(&sid, cx));
        }
    }

    /// The overlay of ⌘K: the field, the hits under it, the one picked lit.
    fn find_dialog(&self, cx: &mut Context<Self>) -> AnyElement {
        let hits = self.find_hits(cx);
        let pick = self.find_pick.min(hits.len().saturating_sub(1));
        let mut list = v_flex().id("find-list").max_h(px(460.)).overflow_y_scroll().track_scroll(&self.find_scroll);
        for (i, hit) in hits.iter().enumerate() {
            let on = i == pick;
            let pill = match hit.status {
                Some(Status::Running) => Some(("Running", ACCENT)),
                Some(Status::Waiting) => Some(("Waiting", WAIT)),
                Some(Status::Starting) => Some(("Starting", WAIT)),
                Some(_) => None,
                None => Some(("History", FG_DIM)),
            };
            list = list.child(
                h_flex()
                    .id(SharedString::from(format!("find-{i}")))
                    .px(px(12.))
                    .py(px(7.))
                    .gap(px(10.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .when(on, |d| d.bg(c(SEL_OFF)))
                    .when(!on, |d| d.hover(|s| s.bg(ca(0xffffff, 0.04))))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(div().truncate().text_size(px(13.5)).text_color(c(if on { FG_STRONG } else { FG })).child(hit.title.clone()))
                            .child(div().truncate().text_size(px(12.)).text_color(c(FG_DIM)).child(hit.sub.clone())),
                    )
                    .when_some(pill, |d, (text, color)| {
                        d.child(div().flex_none().px(px(7.)).h(px(18.)).flex().items_center().rounded(px(9.)).bg(ca(color, 0.16)).text_size(px(11.)).text_color(c(color)).child(text))
                    })
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.find_go(Some(i), cx))),
            );
        }
        let key = if MAC { "⌘K" } else { "Ctrl+Shift+K" };
        div()
            .id("find-backdrop")
            .absolute()
            .inset_0()
            .occlude()
            .bg(ca(0x000000, 0.45))
            .flex()
            .items_start()
            .justify_center()
            .pt(px(90.))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.close_find(window, cx)))
            .child(
                v_flex()
                    .id("find-card")
                    .w(px(640.))
                    .max_h(px(600.))
                    .p(px(12.))
                    .gap(px(8.))
                    .rounded(px(10.))
                    .bg(c(BG_MENU))
                    .border_1()
                    .border_color(c(BORDER_INPUT))
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(Input::new(&self.find_query))
                    .child(if hits.is_empty() {
                        div().px(px(12.)).py(px(10.)).text_size(px(13.)).text_color(c(FG_DIM)).child("No session matches.").into_any_element()
                    } else {
                        list.into_any_element()
                    })
                    .child(div().px(px(4.)).text_size(px(11.5)).text_color(c(FG_DIM)).child(format!("↑ ↓ pick · Enter open · Esc close · {key} again from any session"))),
            )
            .into_any_element()
    }

    fn open_new(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(hub) = self.hub_entity() else { return };
        let home = hub.read(cx).folder(&self.machine, &self.cwd).map(|f| f.home.clone()).unwrap_or_default();
        let folder = if home.is_empty() { self.cwd.clone() } else { crate::folders::tilde(&self.cwd, std::path::Path::new(&home)) };
        self.new_open = true;
        self.menu = None;
        let mine = match self.home {
            true => hub.read(cx).home_agent(),
            false => hub.read(cx).sessions.iter().find(|i| i.sid == self.sid).map(|i| i.agent_id.clone()).unwrap_or_default(),
        };
        self.pick_machine(self.machine.clone(), &mine, &folder, window, cx);
        self.new_folder.update(cx, |s, cx| s.focus(window, cx));
    }

    /// The dialog's machine: its agent `agent` if it has one (else its first), `folder` in the field and its
    /// rows asked there.
    fn pick_machine(&mut self, machine: String, agent: &str, folder: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(hub) = self.hub_entity() else { return };
        let agents = hub.read(cx).agents_of(&machine);
        self.new_agent = if agents.iter().any(|d| d.id == agent) { agent.to_string() } else { agents.first().map(|d| d.id.clone()).unwrap_or_default() };
        self.new_machine = machine.clone();
        self.new_folder.update(cx, |s, cx| s.set_value(folder.to_string(), window, cx));
        hub.update(cx, |h, cx| {
            h.folder_rows = None;
            h.ask_folders(&machine, folder, cx);
        });
        cx.notify();
    }

    /// For screenshots: `text` in the new-session dialog's folder field as an input method still composing puts it
    /// (marked: no change is said).
    #[cfg(feature = "shot")]
    pub fn find_for_shot(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.find_query.update(cx, |s, cx| s.set_value(text.to_string(), window, cx));
        self.find_pick = 0;
        cx.notify();
    }

    #[cfg(feature = "shot")]
    pub fn mark_folder_for_shot(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        use gpui::EntityInputHandler;
        self.new_folder.update(cx, |s, cx| {
            let all = 0..s.value().encode_utf16().count();
            s.replace_and_mark_text_in_range(Some(all), text, None, window, cx);
        });
    }

    /// For screenshots: the new-session dialog open on `agent`, with `folder` typed (the hub has its rows).
    #[cfg(feature = "shot")]
    pub fn show_new_for_shot(&mut self, machine: &str, agent: &str, folder: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.new_open = true;
        self.new_machine = machine.to_string();
        self.new_agent = agent.to_string();
        self.new_folder.update(cx, |s, cx| s.set_value(folder.to_string(), window, cx));
    }

    /// Starts the dialog's session: in `folder`, else in the field's when it names a folder there.
    fn start_new(&mut self, folder: Option<String>, cx: &mut Context<Self>) {
        let Some(hub) = self.hub_entity() else { return };
        if !self.new_open {
            return;
        }
        let typed = self.new_folder.read(cx).value().trim().to_string();
        let folder = match folder {
            Some(f) => f,
            None => {
                let machine = &self.new_machine;
                let known = hub.read(cx).folder_rows.as_ref().filter(|(m, input, _, _)| m == machine && input.trim() == typed).map(|(.., dir)| *dir);
                match known {
                    Some(true) => typed,
                    // the dialog says there is no such folder
                    Some(false) => return,
                    // not known yet: an input method still composing said nothing of it, or the answer is on its
                    // way. Asked now; the hub starts the session when the answer says it is a folder
                    None if !typed.is_empty() => {
                        let (machine, agent, me) = (self.new_machine.clone(), self.new_agent.clone(), cx.entity().downgrade());
                        hub.update(cx, |h, cx| {
                            h.ask_folders(&machine, &typed, cx);
                            h.start_when = Some((machine, typed, agent, me));
                        });
                        cx.notify();
                        return;
                    }
                    None => return,
                }
            }
        };
        self.new_open = false;
        let (machine, agent) = (self.new_machine.clone(), self.new_agent.clone());
        hub.update(cx, |h, cx| h.start(&machine, &agent, &folder, cx));
        cx.notify();
    }

    /// The new-session dialog is open, on `machine`.
    pub fn new_open_on(&self, machine: &str) -> bool {
        self.new_open && self.new_machine == machine
    }

    /// The new-session dialog closed: its session was started.
    pub fn close_new(&mut self, cx: &mut Context<Self>) {
        self.new_open = false;
        cx.notify();
    }

    /// The service can be told something about this session now: it is reached, and so is the session's
    /// machine (a prompt to one that is down got no answer: the card stayed Running, Stop at "Stopping…").
    /// Always true without a service, in screenshots.
    fn connected(&self, cx: &App) -> bool {
        self.hub_entity().is_none_or(|h| h.read(cx).conn == Conn::Up) && self.machine_down(cx).is_none()
    }

    /// Why this session's machine can't be reached now, when it can't.
    fn machine_down(&self, cx: &App) -> Option<String> {
        if self.home {
            return None;
        }
        self.hub_entity().and_then(|h| h.read(cx).unreachable(&self.machine))
    }

    /// Something said to the service about this session.
    fn tell(&self, msg: ToService, cx: &mut App) {
        if let Some(hub) = self.hub.as_ref().and_then(|h| h.upgrade()) {
            hub.read(cx).send(msg);
        }
    }

    /// A folder as the hub would have listed it, for screenshots.
    #[allow(dead_code)]
    pub fn set_folder(&mut self, cwd: &str, folder: crate::icons::Folder) {
        self.cwd = cwd.to_string();
        self.folder = Some(folder);
    }

    /// The prompt goes to the service, which logs it: it shows (here and in every window) when it comes back.
    fn send(&mut self, text: String, cx: &mut Context<Self>) {
        self.tell(ToService::Prompt { sid: self.sid.clone(), text }, cx);
        // nothing may be sent until it is back
        self.state = State::Running;
        self.turn_started = Some(Instant::now());
        self.spin(cx);
        cx.notify();
    }

    /// The spinner frames and the seconds of "Working…", while a turn runs.
    fn spin(&mut self, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.spinning, true) {
            return;
        }
        cx.spawn(async move |this, cx| {
            // a frame every SPIN_MS while the app is in front; behind another app, a tick a second (the seconds of
            // "Working…" go on): each one draws the whole window again
            let mut every = SPIN_MS;
            loop {
                cx.background_executor().timer(Duration::from_millis(every)).await;
                let going = this.update(cx, |this, cx| {
                    cx.notify();
                    every = if cx.active_window().is_some() { SPIN_MS } else { SPIN_BEHIND_MS };
                    this.spinning = this.state == State::Running;
                    this.spinning
                });
                if !matches!(going, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        if self.state == State::Running {
            self.tell(ToService::Cancel { sid: self.sid.clone() }, cx);
            // the agent can take seconds to stop (Hermes on a busy machine: ~4 s): the click shows until then
            self.stopping = true;
        }
        cx.notify();
    }

    fn changed(&mut self, c: crate::thread::Change) {
        if c.new {
            let n = self.chat.item_count();
            self.chat.splice(n..n, 1);
        } else {
            self.chat.remeasure_items(c.index..c.index + 1);
        }
    }

    /// An event of the session's log, as the service sent it: `seq` its number, `at` when it was logged.
    pub fn on_logged(&mut self, seq: u64, at: u64, ev: Event, cx: &mut Context<Self>) {
        // the folded turns' traffic, asked for by the traffic panel: lines this view has had in their place
        if let Some((upto, lines)) = &mut self.traffic_in
            && seq <= *upto
        {
            if let Event::Trace(dir, text) = ev {
                lines.push(TraceLine { seq, at: at.saturating_sub(self.created_ms) as f32 / 1000., dir, text });
            }
            return;
        }
        if seq <= self.last_seq {
            return;
        }
        self.last_seq = seq;
        self.on_event(ev, seq, at, cx);
    }

    /// The folded turns' traffic follows (`FromService::Traffic`), up to `upto`.
    pub fn traffic_begin(&mut self, upto: u64) {
        self.traffic_in = Some((upto, vec![]));
    }

    /// The folded turns' traffic has come: it takes the place of the few lines of theirs the view had (requests
    /// and answers; the folded log has no raw `session/update` lines).
    pub fn traffic_end(&mut self, cx: &mut Context<Self>) {
        let Some((upto, mut lines)) = self.traffic_in.take() else { return };
        lines.extend(self.trace.drain(..).filter(|l| l.seq > upto));
        self.trace = lines;
        self.trace_rows.clear();
        for (i, l) in self.trace.iter().enumerate() {
            fold_in(&mut self.trace_rows, i, l);
        }
        self.trace_open.clear();
        self.trace_list.reset(self.trace_rows.len());
        cx.notify();
    }

    /// The traffic panel shows: the folded turns' traffic is asked for, once (a service before v4 sent it all).
    fn want_traffic(&mut self, cx: &mut Context<Self>) {
        if self.traffic_asked || self.last_seq == 0 || !self.hub_entity().is_some_and(|h| h.read(cx).service_version >= 4) {
            return;
        }
        self.traffic_asked = true;
        self.tell(ToService::Traffic { sid: self.sid.clone() }, cx);
    }

    /// The text being typed.
    pub fn draft(&self, cx: &gpui::App) -> String {
        self.input.read(cx).value().to_string()
    }

    pub fn set_draft(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |s, cx| s.set_value(text, window, cx));
    }

    fn on_event(&mut self, ev: Event, seq: u64, at: u64, cx: &mut Context<Self>) {
        match ev {
            Event::Trace(dir, text) => {
                let line = TraceLine { seq, at: at.saturating_sub(self.created_ms) as f32 / 1000., dir, text };
                if let Some(u) = turn_usage(&line) {
                    self.turn = Some(u);
                }
                self.trace.push(line);
                let before = self.trace_rows.len();
                fold_in(&mut self.trace_rows, self.trace.len() - 1, self.trace.last().unwrap());
                if self.trace_rows.len() > before {
                    self.trace_list.splice(before..before, 1);
                } else {
                    self.trace_list.remeasure_items(before - 1..before);
                }
            }
            Event::Ready { agent, session, .. } => {
                self.agent = agent;
                self.session = session;
                if self.state == State::Starting {
                    self.state = State::Ready;
                }
            }
            Event::Prompt(text) => {
                let c = self.thread.prompt(text, at);
                self.changed(c);
                self.state = State::Running;
                self.stopping = false;
                self.guarded = None;
                // the turn's clock starts when the service sent the prompt, also for a window opened later
                let ago = Duration::from_millis(now_ms().saturating_sub(at));
                self.turn_started = Instant::now().checked_sub(ago).or(Some(Instant::now()));
                self.spin(cx);
            }
            Event::Answered { id, label } => {
                if let Some(c) = self.thread.answer(id, label) {
                    self.changed(c);
                }
            }
            Event::Update(u) => {
                if let Some(c) = self.thread.apply(u) {
                    self.changed(c);
                }
            }
            Event::Permission { id, request } => {
                let c = self.thread.ask(id, &request);
                self.changed(c);
            }
            Event::TurnEnded(why) => {
                self.state = State::Ready;
                self.turn_started = None;
                self.stopping = false;
                // a Close armed while it ran ("Stop and close") is for that turn: the next click asks again
                self.close_armed = false;
                for c in self.thread.stop_tools() {
                    self.changed(c);
                }
                if why != "EndTurn" {
                    let c = self.thread.push(Entry::Notice(format!("turn ended: {why}")));
                    self.changed(c);
                }
                if let Some(c) = self.thread.end_turn(at, why != "EndTurn") {
                    self.changed(c);
                }
            }
            Event::Closed(why) => {
                self.state = State::Closed;
                self.turn_started = None;
                for c in self.thread.stop_tools() {
                    self.changed(c);
                }
                self.thread.drop_turn();
                let c = self.thread.push(Entry::Notice(format!("connection closed: {why}")));
                self.changed(c);
            }
            Event::Settings { values, error } => {
                self.settings_saving = false;
                if !values.is_empty() {
                    self.settings = values;
                }
                self.settings_error = error;
            }
            // the tree's HISTORY: the hub keeps the list
            Event::Past { .. } | Event::Deleted { .. } => {}
            Event::Failed(why) => {
                let c = self.thread.push(Entry::Notice(why));
                self.changed(c);
            }
            Event::Guarded(why) => {
                let c = self.thread.push(Entry::Notice(format!("the turn guard stopped the turn: {why}")));
                self.changed(c);
                self.stopping = true;
                self.guarded = Some(why);
            }
            Event::ApiLive => {}
            Event::Api(line) => {
                let follow = self.tree_at_bottom();
                if let Some(c) = self.api.apply(&line) {
                    if c.new && follow {
                        self.tree_scroll.scroll_to_bottom();
                    }
                    self.ledger_stale = true;
                }
            }
        }
        cx.notify();
    }

    /// The spinner's frame now (the same one everywhere it shows).
    fn spinner(&self) -> char {
        SPINNER[(self.started.elapsed().as_millis() / SPIN_MS as u128) as usize % SPINNER.len()]
    }

    fn tree_at_bottom(&self) -> bool {
        -self.tree_scroll.offset().y >= self.tree_scroll.max_offset().y - px(8.)
    }

    /// The answer goes to the service; the request shows it answered when the service logs it.
    fn answer(&mut self, id: u64, option: Option<(String, String)>, cx: &mut Context<Self>) {
        let label = option.as_ref().map_or("cancelled".to_string(), |o| o.1.clone());
        self.tell(ToService::Permission { sid: self.sid.clone(), id, option: option.map(|o| o.0), label }, cx);
        cx.notify();
    }

    /// For `--shot`: the first thinking open, the first call in the inspector
    /// (`SHOT_ACP=1`: the traffic instead, `SHOT_PLAIN=1`: no inspector).
    #[cfg(feature = "shot")]
    pub fn expand_for_shot(&mut self) {
        self.api_more = usize::MAX;
        if self.state == State::Starting {
            self.state = State::Ready;
        }
        if let Some(i) = self.thread.entries.iter().position(|e| matches!(e, Entry::Thought(_))) {
            self.open.insert(i);
        }
        if let Some(i) = self.trace_rows.iter().position(|r| r.key.ends_with("agent_thought_chunk")) {
            self.trace_open.insert(i);
        }
        let first_call = self.api.items.iter().position(|i| matches!(i, Item::Call(_)));
        self.inspect = if std::env::var_os("SHOT_PLAIN").is_some() {
            Inspect::None
        } else if std::env::var_os("SHOT_ACP").is_some() || first_call.is_none() {
            Inspect::Acp
        } else {
            Inspect::Rec(At::Call(first_call.unwrap()))
        };
        // SHOT_TRAJ=1: the Trajectory tab; SHOT_PICK=N opens the ledger's Nth record (or the first whose label
        // has that text: SHOT_PICK=updated), scrolled to, SHOT_TAB=N its tab
        if std::env::var_os("SHOT_TRAJ").is_some() {
            self.pane = Pane::Trajectory;
            let pick = std::env::var("SHOT_PICK").ok().and_then(|s| match s.parse::<usize>() {
                Ok(i) => Some(i),
                Err(_) => self.traj.records.iter().position(|r| r.label.to_lowercase().contains(&s.to_lowercase())),
            });
            if let Some((i, r)) = pick.and_then(|i| Some((i, self.traj.records.get(i)?))) {
                self.inspect = Inspect::Rec(r.at);
                if let Some(row) = self.traj_rows.iter().position(|row| *row == ledger::Row::Rec(i)) {
                    self.traj_list.scroll_to_reveal_item(row);
                }
            }
            self.tab = std::env::var("SHOT_TAB").ok().and_then(|s| s.parse().ok()).unwrap_or(0);
            // SHOT_NOTOOLS=1: tool runs hidden, counted on their requests
            if std::env::var_os("SHOT_NOTOOLS").is_some() {
                self.traj_tools = false;
                self.refresh_ledger();
            }
        }
        // SHOT_RUNNING=1: mid-turn, 7 s in, a few API calls done and the last one still waiting
        if std::env::var_os("SHOT_RUNNING").is_some() {
            self.state = State::Running;
            self.turn_started = Instant::now().checked_sub(Duration::from_secs(7));
            for line in [
                r#"{"ev":"api_req","req":"t:api:1","model":"shot","n":1}"#,
                r#"{"ev":"tool_start","req":"t:api:1","id":"c1","name":"terminal","args":{"command":"cd ~/gp-creative && pytest -q"}}"#,
                r#"{"ev":"api_res","req":"t:api:1","finish":"tool_calls","duration":2.1}"#,
                r#"{"ev":"tool_end","req":"t:api:1","id":"c1","name":"terminal","status":"ok","ms":2310}"#,
                r#"{"ev":"api_req","req":"t:api:2","model":"shot","n":2}"#,
                r#"{"ev":"tool_start","req":"t:api:2","id":"c2","name":"read_file","args":{"path":"gpc.py"}}"#,
                r#"{"ev":"api_res","req":"t:api:2","finish":"tool_calls","duration":1.4}"#,
                r#"{"ev":"tool_end","req":"t:api:2","id":"c2","name":"read_file","status":"error","error":"no such file"}"#,
                r#"{"ev":"api_req","req":"t:api:3","model":"shot","n":3}"#,
                r#"{"ev":"tool_start","req":"t:api:3","id":"c3","name":"web_search","args":{"query":"pytest KeyError"}}"#,
                r#"{"ev":"api_res","req":"t:api:3","finish":"tool_calls","duration":1.9}"#,
                r#"{"ev":"tool_end","req":"t:api:3","id":"c3","name":"web_search","status":"ok","ms":800}"#,
                r#"{"ev":"api_req","req":"t:api:4","model":"shot","n":4}"#,
                r#"{"ev":"api_res","req":"t:api:4","finish":"stop","duration":3.2}"#,
                r#"{"ev":"api_req","req":"t:api:5","model":"shot","n":5}"#,
            ] {
                self.api.apply(line);
            }
            self.refresh_ledger();
        }
    }

    fn toggle(&mut self, ix: usize, cx: &mut Context<Self>) {
        if !self.open.remove(&ix) {
            self.open.insert(ix);
        }
        self.chat.remeasure_items(ix..ix + 1);
        cx.notify();
    }

    fn toggle_trace(&mut self, ix: usize, cx: &mut Context<Self>) {
        if !self.trace_open.remove(&ix) {
            self.trace_open.insert(ix);
        }
        self.trace_list.remeasure_items(ix..ix + 1);
        cx.notify();
    }

    fn toggle_section(&mut self, at: At, tab: usize, section: usize, cx: &mut Context<Self>) {
        if !self.api_full.remove(&(at, tab, section)) {
            self.api_full.insert((at, tab, section));
        }
        cx.notify();
    }

    fn pick(&mut self, what: Inspect, cx: &mut Context<Self>) {
        self.inspect = if self.inspect == what { Inspect::None } else { what };
        self.inspect_scroll.set_offset(gpui::point(px(0.), px(0.)));
        cx.notify();
    }

    /// The agent's automatic compaction (its settings, `agents/hermes.rs`): None until read, then Some(None) when
    /// it is off, else the threshold.
    fn compaction(&self) -> Option<Option<f64>> {
        crate::agents::hermes::compaction(&self.settings)
    }

    /// Turns the agent's automatic compaction off, or on at a threshold (set where the agent runs).
    fn set_compaction(&mut self, to: Option<f64>, cx: &mut Context<Self>) {
        let set = crate::agents::hermes::set_compaction(&self.settings, to);
        self.settings_saving = true;
        self.tell(ToService::AgentSettings { sid: self.sid.clone(), set }, cx);
        cx.notify();
    }

    fn set_option(&mut self, id: String, value: String, cx: &mut Context<Self>) {
        self.menu = None;
        self.tell(ToService::SetConfig { sid: self.sid.clone(), id, value }, cx);
        cx.notify();
    }

    /// The service runs a build from before the pickers (it can't set options or settings).
    fn service_too_old(&self, cx: &App) -> bool {
        self.hub_entity().is_some_and(|h| {
            let v = h.read(cx).service_version;
            v > 0 && v < 2
        })
    }

    fn tree_hidden(&self, cx: &App) -> bool {
        self.hub_entity().is_some_and(|h| h.read(cx).tree_hidden)
    }

    fn toggle_tree(&mut self, cx: &mut Context<Self>) {
        if let Some(h) = self.hub_entity() {
            h.update(cx, |h, cx| {
                h.tree_hidden = !h.tree_hidden;
                cx.notify();
            });
        }
        cx.notify();
    }

    fn model(&self) -> (String, String) {
        let get = |k: &str| self.thread.config.iter().find(|(key, _)| key == k).map(|(_, v)| v.clone()).unwrap_or_default();
        (get("model"), get("thought_level"))
    }

    // ------------------------------------------------------------------------------------------ the tree

    fn tree(&self, cx: &mut Context<Self>) -> AnyElement {
        let header = h_flex()
            .id("tree-header")
            .h(px(40.))
            .flex_none()
            .pl(px(if MAC { 78. } else { 14. }))
            .pr(px(14.))
            .on_mouse_down(MouseButton::Left, drag_window)
            .child(div().text_size(px(12.)).text_color(c(HEADER)).child(self.label.to_uppercase()))
            .child(div().flex_1())
            .child(div().text_size(px(11.5)).text_color(c(FG_DIM)).child(self.agent.clone()));
        let calls = self.api.calls();
        let running = self.api.items.iter().any(|i| matches!(i, Item::Call(c) if c.response.is_none() && c.error.is_none()));
        let failed = self.api.items.iter().filter(|i| matches!(i, Item::Call(c) if c.error.is_some())).count();
        let badge = if failed > 0 {
            Some((format!("{failed} failed"), DANGER))
        } else if running {
            Some(("calling".to_string(), ACCENT))
        } else {
            None
        };
        let mut col = v_flex().w_full().pb(px(12.));
        match self.hub_entity() {
            // every session the service holds: this one as its card, the others as rows to switch to
            Some(hub) => {
                if let Some(machine) = self.machine_section(&hub, cx) {
                    col = col.child(machine).child(divider());
                }
                let rows: Vec<(SessionInfo, String, Option<Arc<crate::icons::Folder>>)> = {
                    let h = hub.read(cx);
                    h.sessions.iter().map(|s| (s.clone(), h.place(&s.machine, &s.cwd), h.folder(&s.machine, &s.cwd))).collect()
                };
                let n = rows.len();
                let add = div()
                    .id("new-session")
                    .mr(px(8.))
                    .size(px(22.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(5.))
                    .text_size(px(16.))
                    .text_color(c(FG_MUTED))
                    .cursor_pointer()
                    .hover(|s| s.bg(c(SEL_OFF)).text_color(c(FG_STRONG)))
                    .child("+")
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        // not a click on the header too: that folds the section
                        cx.stop_propagation();
                        this.open_new(window, cx);
                    }));
                let folded = hub.read(cx).sessions_folded;
                col = col.child(section_header("tree-session", format!("SESSIONS · {n}"), None, Some(folded)).child(add).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    if let Some(h) = this.hub_entity() {
                        h.update(cx, |h, cx| {
                            h.sessions_folded = !h.sessions_folded;
                            cx.notify();
                        });
                    }
                    cx.notify();
                })));
                if !folded {
                    // grouped by machine once the service reaches any: this one first, each with how it is reached
                    let groups: Vec<(String, Option<(String, u32)>)> = {
                        let h = hub.read(cx);
                        let mut g: Vec<(String, Option<(String, u32)>)> = vec![];
                        if !h.machines.is_empty() {
                            g.push((String::new(), Some((format!("{} · this machine", h.host), ACCENT))));
                            for m in &h.machines {
                                let state = match m.state {
                                    crate::proto::Link::Up => (format!("{} · {}", m.name, if m.host.is_empty() || m.host == m.name { "reached".to_string() } else { format!("reached ({})", m.host) }), ACCENT),
                                    crate::proto::Link::Connecting => (format!("{} · connecting…", m.name), WAIT),
                                    crate::proto::Link::Down => (format!("{} · can't be reached: {} · retrying", m.name, m.why), DANGER),
                                };
                                g.push((m.name.clone(), Some(state)));
                            }
                        }
                        // sessions of a machine not listed (one its service reaches itself): under their own name
                        for (info, ..) in &rows {
                            if !g.iter().any(|(name, _)| *name == info.machine) {
                                g.push((info.machine.clone(), (!g.is_empty()).then(|| (info.machine.clone(), FG_DIM))));
                            }
                        }
                        g
                    };
                    for (machine, header) in groups {
                        if let Some((text, dot)) = header {
                            col = col.child(machine_row(SharedString::from(format!("machine-{machine}")), text, dot));
                        }
                        let mine: Vec<_> = rows.iter().filter(|(info, ..)| info.machine == machine).collect();
                        let k = mine.len();
                        for (i, (info, place, folder)) in mine.into_iter().enumerate() {
                            let last = i + 1 == k;
                            col = col.child(if info.sid == self.sid { self.session_card(last, cx) } else { self.session_row(info, place.clone(), folder.clone(), last, cx) });
                        }
                    }
                }
                col = col.child(divider());
                col = self.history(col, &hub, cx);
            }
            None => col = col.child(section_header("tree-session", "SESSION".into(), None, None)).child(self.session_card(true, cx)),
        }
        // the model API calls, for an agent whose calls are followed (Hermes's api-trace plugin)
        let api_trace = self.caps(cx).api_trace && !self.home;
        if api_trace {
            col = col
                .child(divider())
                .child(section_header("tree-api", format!("API CALLS · {calls}"), badge, Some(self.folded[0])).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.folded[0] = !this.folded[0];
                    cx.notify();
                })));
        }
        if api_trace && !self.folded[0] {
            if self.api.items.is_empty() {
                col = col.child(
                    div()
                        .pl(px(ROW_X))
                        .pr(px(16.))
                        .pb(px(6.))
                        .text_size(px(12.))
                        .text_color(c(FG_DIM))
                        .whitespace_normal()
                        .child(format!("None yet. Each request {} sends to the model shows up here as it goes (the api-trace plugin where it runs records them).", self.label)),
                );
            }
            // newest turn first, its calls in the order they were made; "N earlier calls" reveals 10 more
            let (rows, hidden) = self.api.rows(self.api_more);
            for row in &rows {
                col = col.child(match &self.api.items[row.index] {
                    Item::Turn(t) => turn_row(row.turn.unwrap_or(0), &t.user, row.last),
                    Item::Call(call) => self.call_row(row.index, self.api.summary(call), row.last, cx),
                });
            }
            if hidden > 0 {
                col = col.child(
                    tree_row("api-more", 26., false, true)
                        .child(div().text_size(px(12.)).text_color(c(FG_MUTED)).child(format!("{hidden} earlier calls")))
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.api_more += 10;
                            cx.notify();
                        })),
                );
            }
        }
        if !self.home {
            col = col.child(divider()).child(section_header("tree-acp", "PROTOCOL".into(), None, Some(self.folded[1])).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.folded[1] = !this.folded[1];
                cx.notify();
            })));
        }
        if !self.folded[1] && !self.home {
            let selected = self.inspect == Inspect::Acp;
            col = col.child(
                tree_row("acp-row", 44., selected, true)
                    .child(match crate::icons::image("utilities-log-viewer", cx) {
                        Some(i) => papirus(i, 26.),
                        None => icon_box("⇄", WORK, 26.),
                    })
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(div().text_size(px(13.5)).text_color(c(FG_STRONG)).child("ACP traffic"))
                            .child(div().text_size(px(12.)).text_color(c(FG_DIM)).truncate().child(format!("{} lines · JSON-RPC over the agent's stdio", self.trace.len()))),
                    )
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.pick(Inspect::Acp, cx))),
            );
        }
        v_flex()
            .size_full()
            .bg(c(BG_SIDE))
            .child(header)
            .child(div().id("tree").flex_1().min_h_0().overflow_y_scroll().track_scroll(&self.tree_scroll).child(col))
            .into_any_element()
    }

    /// The session as claude-sessions draws its selected tab: a row on an accent card, its details under a hairline.
    fn session_card(&self, last: bool, cx: &mut Context<Self>) -> AnyElement {
        // a request of this turn (one left open by an older service's Stop read Waiting at every turn after)
        let asking = self.thread.entries.iter().rev().take_while(|e| !matches!(e, Entry::User(_))).any(|e| matches!(e, Entry::Permission(p) if p.answer.is_none()));
        let (pill, pill_color) = match self.state {
            _ if self.machine_down(cx).is_some() => (Some("Offline"), FG_DIM),
            State::Starting => (Some("Starting"), WAIT),
            State::Running if asking => (Some("Waiting"), WAIT),
            State::Running => (Some("Running"), ACCENT),
            State::Closed => (Some("Closed"), DANGER),
            State::Ready => (None, ACCENT),
        };
        let first_prompt = self.thread.entries.iter().find_map(|e| if let Entry::User(t) = e { Some(t.clone()) } else { None });
        // the agent's name for it, or the one the service has (a session opened again: its name in the list)
        let named = self.thread.title.clone().or_else(|| {
            let hub = self.hub_entity()?;
            hub.read(cx).sessions.iter().find(|i| i.sid == self.sid).map(|i| i.title.clone()).filter(|t| !t.is_empty())
        });
        let title = named.clone().or_else(|| first_prompt.as_deref().map(first_line)).unwrap_or_else(|| {
            if self.session.is_empty() { format!("Starting {}…", self.label) } else { "New session".into() }
        });
        // the icon's topic words: the session's title, or its first prompt until the agent names it
        let topic_of = named.or(first_prompt).unwrap_or_default();
        let folder = self.folder.clone().or_else(|| {
            let hub = self.hub_entity()?;
            hub.read(cx).folder(&self.machine, &self.cwd).map(|f| (*f).clone())
        });
        let (model, effort) = self.model();
        let prompts = self.thread.entries.iter().filter(|e| matches!(e, Entry::User(_))).count();
        let mut facts = vec![];
        if !model.is_empty() {
            facts.push(model);
        }
        if !effort.is_empty() {
            facts.push(effort);
        }
        facts.push(format!("{prompts} prompt{}", if prompts == 1 { "" } else { "s" }));
        let folded = self.details_folded;
        let row = h_flex()
            .id("session-card-row")
            .h(px(SESSION_H))
            .gap(px(12.))
            .pl(px(7.))
            .pr(px(10.))
            .cursor_pointer()
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.details_folded = !this.details_folded;
                cx.notify();
            }))
            .child(match crate::icons::session(&self.cwd, &topic_of, folder.as_ref(), cx) {
                Some(i) => papirus(i, 34.),
                None => icon_box(">_", ACCENT, 34.),
            })
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(3.))
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .child(div().flex_1().min_w_0().truncate().text_size(px(14.)).text_color(c(FG_STRONG)).child(title))
                            .when_some(pill, |d, p| d.child(pill_el(p, pill_color)))
                            .child(div().flex_none().w(px(10.)).text_size(px(9.)).text_color(c(HEADER)).child(if folded { "▶" } else { "▼" })),
                    )
                    .child(div().truncate().text_size(px(12.)).text_color(c(FG_DIM)).child(self.place.clone())),
            );
        let mut details = v_flex()
            .px(px(9.))
            .pt(px(8.))
            .pb(px(10.))
            .gap(px(8.))
            .border_t_1()
            .border_color(ca(ACCENT, 0.3))
            .child(div().truncate().text_size(px(11.5)).text_color(c(FG_MUTED)).child(facts.join(" · ")));
        if let Some((used, size)) = self.thread.usage {
            let frac = if size == 0 { 0. } else { (used as f32 / size as f32).clamp(0., 1.) };
            let color = if frac < 0.5 { FG_MUTED } else if frac < 0.8 { WAIT } else { DANGER };
            // where Hermes compacts by itself, marked on the bar
            let mark = self.compaction().flatten().map(|t| compact_at(t, size) as f32);
            details = details.child(
                h_flex()
                    .gap(px(10.))
                    .child(
                        div()
                            .flex_1()
                            .h(px(6.))
                            .relative()
                            .rounded(px(3.))
                            .bg(c(BORDER))
                            .child(div().h_full().w(gpui::relative(frac.max(0.004))).rounded(px(3.)).bg(c(color)))
                            .when_some(mark, |d, m| d.child(div().absolute().top(px(-3.)).h(px(12.)).w(px(2.)).left(gpui::relative(m.clamp(0., 1.))).bg(c(FG_MUTED)))),
                    )
                    .child(div().text_size(px(12.)).text_color(c(color)).child(format!("{}k / {}", (used + 500) / 1000, tokens_short(size)))),
            );
        }
        if let Some(turn) = &self.turn {
            details = details.child(div().truncate().text_size(px(11.5)).text_color(c(FG_DIM)).child(format!("last turn · {turn}")));
        }
        let mut buttons = h_flex().gap(px(5.)).flex_wrap();
        if self.state == State::Running {
            buttons = buttons.child(button("stop", if self.stopping { "Stopping…" } else { "Stop" }, DANGER, true).on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.stop(cx))));
        }
        if !self.session.is_empty() {
            let id = self.session.clone();
            buttons = buttons.child(button("copy-id", "Copy session id", FG, false).on_click(move |_, _, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string(id.clone()))));
        }
        if self.inspect != Inspect::None {
            buttons = buttons.child(button("close-inspector", "Close inspector", FG, false).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.inspect = Inspect::None;
                cx.notify();
            })));
        }
        if self.hub.is_some() {
            // a turn in flight is asked about first: a second click stops it with the session
            let busy = self.state == State::Running;
            let label = if self.close_armed { "Stop and close" } else { "Close session" };
            buttons = buttons.child(button("close-session", label, DANGER, self.close_armed).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                if busy && !this.close_armed {
                    this.close_armed = true;
                } else if let Some(h) = this.hub_entity() {
                    let sid = this.sid.clone();
                    h.read(cx).close_session(&sid);
                }
                cx.notify();
            })));
        }
        details = details.child(buttons);
        div()
            .w_full()
            .relative()
            .child(connector(SESSION_H / 2. + 1., last, ACCENT))
            .child(
                v_flex()
                    .ml(px(ROW_X - 7.))
                    .mr(px(8.))
                    .mb(px(6.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(ca(ACCENT, 0.65))
                    .bg(ca(ACCENT, 0.12))
                    .child(row)
                    .when(!folded, |d| d.child(details)),
            )
            .into_any_element()
    }

    /// The service runs a build from before protocol `version`.
    fn service_older_than(&self, version: u32, cx: &App) -> bool {
        self.hub_entity().is_some_and(|h| {
            let v = h.read(cx).service_version;
            v > 0 && v < version
        })
    }

    /// Opens one of the composer's menus (an option's id, or "compact"), or closes it if it is the open one.
    fn toggle_menu(&mut self, id: &str, cx: &mut Context<Self>) {
        self.menu = if self.menu.as_deref() == Some(id) { None } else { Some(id.to_string()) };
        cx.notify();
    }

    /// Hermes's automatic compaction applies: its settings were read (or failed to be), or the agent is Hermes
    /// (its reasoning-effort picker) and they are on their way.
    fn has_compaction(&self, cx: &App) -> bool {
        self.hub.is_some()
            && !self.service_too_old(cx)
            && self.caps(cx).settings
            && (!self.settings.is_empty() || !self.settings_error.is_empty() || self.thread.options.iter().any(|o| o.category == "thought_level"))
    }

    /// The prompt box's bottom row, as Zed's composer has it: the agent's pickers (model, reasoning effort, edit
    /// policy: its ACP config options) on the left, the context used and Hermes's automatic compaction on the right.
    fn composer_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut left = h_flex().flex_1().min_w_0().flex_wrap().gap(px(2.));
        let old = self.service_too_old(cx);
        if old || self.thread.options.is_empty() {
            // no pickers (another agent, an older service, a session still opening): what the agent runs
            let (model, effort) = self.model();
            let text = [model.rsplit(" · ").next().unwrap_or("").to_string(), effort].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
            left = left.child(div().px(px(7.)).py(px(3.)).min_w_0().truncate().child(text));
            if old {
                left = left.child(div().px(px(7.)).py(px(3.)).text_color(c(TERM_YELLOW)).child("pickers need a newer agent service"));
            }
        } else {
            let mut options = self.thread.options.clone();
            options.sort_by_key(|o| match o.category.as_str() {
                "model" => 0,
                "thought_level" => 1,
                "mode" => 2,
                _ => 3,
            });
            for o in options {
                left = left.child(self.option_picker(o, cx));
            }
        }
        h_flex()
            .px(px(5.))
            .pb(px(5.))
            .gap(px(8.))
            .text_size(px(12.5))
            .text_color(c(TERM_DIM))
            .child(left)
            .children(self.context_picker(cx))
            .into_any_element()
    }

    /// One of the agent's ACP config options: its current choice, opening a menu of the others above it. A
    /// choice is made between turns (Hermes applies it to an idle session).
    fn option_picker(&self, o: ConfigOption, cx: &mut Context<Self>) -> AnyElement {
        let short = |name: &str| name.rsplit(" · ").next().unwrap_or(name).to_string();
        let current = o.choices.iter().find(|(v, _)| *v == o.value).map(|(_, n)| short(n)).unwrap_or_else(|| o.value.clone());
        let prefix = match o.category.as_str() {
            "model" => None,
            "thought_level" => Some("effort".to_string()),
            _ => Some(o.name.to_lowercase()),
        };
        let open = self.menu.as_deref() == Some(o.id.as_str());
        let id = o.id.clone();
        let trigger = bar_trigger(SharedString::from(format!("pick-{}", o.id)), open)
            .when_some(prefix, |d, p| d.child(div().flex_none().child(p)))
            .child(div().min_w_0().max_w(px(280.)).truncate().text_color(c(term_fg())).child(current))
            .child(caret(open))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_menu(&id, cx)));
        let menu = open.then(|| {
            let idle = self.state == State::Ready;
            let items: Vec<AnyElement> = o
                .choices
                .iter()
                .map(|(value, name)| {
                    let on = *value == o.value;
                    let (id, value) = (o.id.clone(), value.clone());
                    menu_item(SharedString::from(format!("pick-{}-{value}", o.id)), short(name), on, idle)
                        .when(idle, |d| {
                            d.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                if on {
                                    this.menu = None;
                                    cx.notify();
                                } else {
                                    this.set_option(id.clone(), value.clone(), cx);
                                }
                            }))
                        })
                        .into_any_element()
                })
                .collect();
            let list = div().id(SharedString::from(format!("menu-{}", o.id))).max_h(px(340.)).overflow_y_scroll().child(v_flex().children(items));
            menu_panel(&o.name, fonts(cx).ui)
                .min_w(px(220.))
                .max_w(px(400.))
                .child(list)
                .when(!idle, |d| d.child(menu_note("Picked between turns: this one is still running.".into(), FG_DIM)))
        });
        popover_at(trigger, menu, Corner::BottomLeft)
    }

    /// The context used of the window (a bar with where Hermes compacts by itself marked), opening the menu of
    /// Hermes's automatic compaction: its config where the agent runs, for every session there.
    fn context_picker(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let usage = self.thread.usage;
        let hermes = self.has_compaction(cx);
        if usage.is_none() && !hermes {
            return None;
        }
        let now = self.compaction();
        let size = usage.map_or(0, |u| u.1);
        let open = self.menu.as_deref() == Some("compact");
        let mut trigger = bar_trigger("pick-compact", open);
        if let Some((used, size)) = usage {
            let frac = if size == 0 { 0. } else { (used as f32 / size as f32).clamp(0., 1.) };
            let color = if frac < 0.5 { TERM_DIM } else if frac < 0.8 { WAIT } else { DANGER };
            let mark = now.flatten().map(|t| compact_at(t, size) as f32);
            trigger = trigger
                .child(
                    div()
                        .flex_none()
                        .w(px(46.))
                        .h(px(5.))
                        .relative()
                        .rounded(px(3.))
                        .bg(c(term_band()))
                        .child(div().h_full().w(gpui::relative(frac.max(0.02))).rounded(px(3.)).bg(c(if frac < 0.5 { TERM_DIM } else { color })))
                        .when_some(mark, |d, m| d.child(div().absolute().top(px(-2.)).h(px(9.)).w(px(2.)).left(gpui::relative(m.clamp(0., 0.97))).bg(c(term_fg())))),
                )
                .child(div().flex_none().text_color(c(if frac < 0.5 { term_fg() } else { color })).child(format!("{}k / {}", (used + 500) / 1000, tokens_short(size))));
        }
        if !hermes {
            return Some(trigger.into_any_element());
        }
        let label = if self.settings_saving {
            "saving…".to_string()
        } else if !self.settings_error.is_empty() {
            "compact ?".to_string()
        } else {
            match now {
                None => "compact …".to_string(),
                Some(None) => "compact off".to_string(),
                Some(Some(t)) => format!("compact {}%", (t * 100.).round()),
            }
        };
        let trigger = trigger.child(div().flex_none().child(label)).child(caret(open)).on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_menu("compact", cx)));
        let menu = open.then(|| {
            let saving = self.settings_saving;
            let mut panel = menu_panel("Auto compact", fonts(cx).ui).w(px(310.));
            if now.is_some() {
                let mut levels: Vec<Option<f64>> = vec![None, Some(0.5), Some(0.6), Some(0.7), Some(0.8), Some(0.9)];
                if let Some(Some(t)) = now
                    && !levels.iter().flatten().any(|l| (l - t).abs() < 0.005)
                {
                    levels.push(Some(t));
                    levels[1..].sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                }
                for level in levels {
                    let on = match (now, level) {
                        (Some(None), None) => true,
                        (Some(Some(t)), Some(l)) => (t - l).abs() < 0.005,
                        _ => false,
                    };
                    let label = match level {
                        None => "Off".to_string(),
                        Some(l) if size > 0 => format!("At {}%  ·  ≈ {}k", (l * 100.).round(), (compact_at(l, size) * size as f64 / 1000.).round()),
                        Some(l) => format!("At {}%", (l * 100.).round()),
                    };
                    let id = SharedString::from(format!("compact-{}", level.map_or(0, |l| (l * 1000.).round() as u32)));
                    panel = panel.child(menu_item(id, label, on, !saving).when(!saving, |d| {
                        d.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.menu = None;
                            if !on {
                                this.set_compaction(level, cx);
                            }
                            cx.notify();
                        }))
                    }));
                }
            } else if self.settings_error.is_empty() {
                panel = panel.child(menu_note("reading Hermes's config…".into(), FG_DIM));
            }
            if !self.settings_error.is_empty() {
                panel = panel.child(menu_note(self.settings_error.clone(), DANGER)).child(menu_item("compact-retry", "Retry".into(), false, !saving).when(!saving, |d| {
                    d.on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.settings_saving = true;
                        this.tell(ToService::AgentSettings { sid: this.sid.clone(), set: vec![] }, cx);
                        cx.notify();
                    }))
                }));
            }
            let note = match now {
                Some(Some(t)) if compact_at(t, size) > t => {
                    format!("Under 512k Hermes never compacts below 75%: this window compacts at ≈ {}k. ", (0.75 * size as f64 / 1000.).round())
                }
                Some(None) => "Off: the context grows until the window is full. ".to_string(),
                _ => String::new(),
            };
            panel = panel.child(menu_note(format!("{note}Hermes's config where the agent runs: every session there."), FG_DIM));
            // Hermes's /compress: the conversation summed up now, whatever the threshold
            let can = self.state == State::Ready && self.connected(cx);
            panel.child(menu_separator()).child(menu_item("compact-now", "Compact now  (/compress)".into(), false, can).when(can, |d| {
                d.on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.menu = None;
                    if this.state == State::Ready && this.connected(cx) {
                        this.send("/compress".into(), cx);
                    }
                    cx.notify();
                }))
            }))
        });
        Some(popover_at(trigger, menu, Corner::BottomRight))
    }

    /// Another session of the service, as claude-sessions draws an open tab that isn't selected: a click shows it.
    /// The tree's HISTORY: the agent's sessions not open here, newest first (the latest `HISTORY_FEW` until
    /// "Show all"); a click opens one again with its conversation (ACP `session/load`).
    fn history(&self, mut col: Div, hub: &Entity<Hub>, cx: &mut Context<Self>) -> Div {
        const HISTORY_FEW: usize = 6;
        let (past, errors, pending, folded, all, rows, deleting, several, unlisting) = {
            let h = hub.read(cx);
            // every agent's but the open ones, newest first whichever agent: (its key, its name, whether it
            // deletes, the session, its place, its folder)
            let mut rows: Vec<PastRow> = vec![];
            for (key, p) in &h.past {
                let kind = crate::agents::Kind::of(&p.kind);
                let open: Vec<&str> = h.sessions.iter().filter(|i| !i.acp.is_empty() && i.machine == p.machine).map(|i| i.acp.as_str()).collect();
                for s in p.list.iter().flatten().filter(|s| !open.iter().any(|acp| kind.same_session(&s.id, acp))) {
                    rows.push((key.clone(), p.label.clone(), p.caps.delete, s.clone(), h.place(&p.machine, &s.cwd), h.folder(&p.machine, &s.cwd)));
                }
            }
            rows.sort_by_key(|r| std::cmp::Reverse(iso_ms(&r.3.updated).unwrap_or(0)));
            let errors: Vec<String> = h.past.values().filter(|p| !p.error.is_empty()).map(|p| format!("{} on {}: {}", p.label, h.machine_name(&p.machine), p.error)).collect();
            let listed = h.past.values().any(|p| p.list.is_some() && p.caps.list);
            let several = h.past.values().filter(|p| p.list.as_ref().is_some_and(|l| !l.is_empty())).count() > 1;
            // asked and said it lists none (its `initialize`)
            let unlisting: Vec<String> = h.past.values().filter(|p| p.list.is_some() && !p.caps.list).map(|p| p.label.clone()).collect();
            (listed, errors, h.past.values().any(|p| p.pending), h.history_folded, h.history_all, rows, h.deleting.clone(), several, unlisting)
        };
        let n = rows.len();
        let badge = pending.then(|| ("listing".to_string(), ACCENT));
        let sid = self.sid.clone();
        let refresh = div()
            .id("history-refresh")
            .mr(px(8.))
            .h(px(22.))
            .px(px(7.))
            .flex()
            .items_center()
            .rounded(px(5.))
            .text_size(px(11.5))
            .text_color(c(FG_DIM))
            .cursor_pointer()
            .hover(|s| s.bg(c(SEL_OFF)).text_color(c(FG_STRONG)))
            .child("Refresh")
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                if let Some(h) = this.hub_entity() {
                    h.update(cx, |h, cx| {
                        h.want_past(&sid, true);
                        h.refresh_past();
                        cx.notify();
                    });
                }
            }));
        let label = if past { format!("HISTORY · {n}") } else { "HISTORY".to_string() };
        col = col.child(section_header("tree-history", label, badge, Some(folded)).child(refresh).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
            if let Some(h) = this.hub_entity() {
                h.update(cx, |h, cx| {
                    h.history_folded = !h.history_folded;
                    cx.notify();
                });
            }
            cx.notify();
        })));
        if folded {
            return col;
        }
        let note = |text: String, color: u32| div().pl(px(ROW_X + 12.)).pr(px(18.)).pb(px(8.)).text_size(px(12.5)).text_color(c(color)).whitespace_normal().child(text);
        if self.service_older_than(3, cx) {
            return col.child(note("Needs a newer agent service: the running one is an older build. It is replaced a minute after its last session and window close.".into(), WAIT));
        }
        for e in errors {
            col = col.child(note(e, DANGER));
        }
        if !past {
            let (text, color) = if pending {
                ("Asking the agents…".to_string(), ACCENT)
            } else if !unlisting.is_empty() {
                (format!("{} doesn't list its sessions.", unlisting.join(", ")), FG_DIM)
            } else if self.home || self.state == State::Closed {
                ("Open a session (+) to list them.".to_string(), FG_DIM)
            } else if !self.caps(cx).list {
                (format!("{} doesn't list its sessions.", self.label), FG_DIM)
            } else {
                (format!("Asking {}…", self.label), ACCENT)
            };
            return col.child(note(text, color));
        }
        if n == 0 {
            return col.child(note("None besides the open ones.".into(), FG_DIM));
        }
        let now = now_ms();
        let shown = if all { n } else { n.min(HISTORY_FEW) };
        let more = n > HISTORY_FEW;
        for (i, (key, label, deletes, p, place, folder)) in rows.into_iter().take(shown).enumerate() {
            let last = i + 1 == shown && !more;
            // a title that is only its id (OpenClaw's gateway key) names nothing
            let title = if p.title.trim().is_empty() || p.title == p.id { "Untitled".to_string() } else { p.title.clone() };
            // which agent, once there are several
            let place = if several { format!("{label} · {place}") } else { place };
            let sub = match ago(&p.updated, now) {
                Some(when) => format!("{place} · {when}"),
                None => place,
            };
            let gone = deleting.contains(&p.id);
            let sub_shown = if gone { "deleting…".to_string() } else { sub.clone() };
            let icon = crate::icons::session(&p.cwd, &title, folder.as_deref(), cx);
            let row: SharedString = format!("past-{}", p.id).into();
            // claude-sessions' trash button: shown while the row is hovered, red under the pointer
            let trash = (!gone && deletes).then(|| {
                let (key, p, sub) = (key.clone(), p.clone(), sub.clone());
                div()
                    .id(SharedString::from(format!("past-del-{}", p.id)))
                    .flex_none()
                    .size(px(26.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(6.))
                    .font_family(fonts(cx).mono)
                    .text_size(px(14.))
                    .text_color(c(FG_DIM))
                    .opacity(0.)
                    .group_hover(row.clone(), |s| s.opacity(1.))
                    .hover(|s| s.bg(ca(DANGER, 0.14)).text_color(c(DANGER)))
                    // nf-fa-trash in the Nerd Font the chat uses
                    .child("\u{f1f8}")
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.menu = None;
                        this.ask_delete = Some((key.clone(), p.clone(), sub.clone()));
                        cx.notify();
                    }))
            });
            col = col.child(
                tree_row(row.clone(), CALL_H, false, last)
                    .group(row.clone())
                    .when(gone, |d| d.opacity(0.55))
                    .child(match icon {
                        Some(i) => papirus(i, 30.),
                        None => icon_box(">_", FG_DIM, 30.),
                    })
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(div().truncate().text_size(px(13.5)).text_color(c(FG)).child(title))
                            .child(div().truncate().text_size(px(12.)).text_color(c(FG_DIM)).child(sub_shown)),
                    )
                    .children(trash)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if gone {
                            return;
                        }
                        if let Some(h) = this.hub_entity() {
                            h.update(cx, |h, cx| h.open_past(&key, &p, cx));
                        }
                    })),
            );
        }
        if more {
            let label = if all { "Show fewer".to_string() } else { format!("Show all {n}") };
            col = col.child(
                tree_row("history-more", 26., false, true)
                    .child(div().text_size(px(12.)).text_color(c(FG_MUTED)).child(label))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        if let Some(h) = this.hub_entity() {
                            h.update(cx, |h, cx| {
                                h.history_all = !h.history_all;
                                cx.notify();
                            });
                        }
                        cx.notify();
                    })),
            );
        }
        col
    }

    /// "Delete this session?" over the window, as claude-sessions asks it: the session named, then what deleting
    /// means. A click outside it or Esc cancels.
    fn delete_dialog(&self, key: String, p: PastSession, sub: String, cx: &mut Context<Self>) -> AnyElement {
        let label = self.hub_entity().and_then(|h| h.read(cx).past.get(&key).map(|p| p.label.clone())).unwrap_or_else(|| self.label.clone());
        let title = if p.title.trim().is_empty() || p.title == p.id { "Untitled".to_string() } else { p.title.clone() };
        let button = |id: &'static str, label: &'static str, fg: u32, bg: gpui::Hsla, hover: gpui::Hsla| {
            div()
                .id(id)
                .h(px(30.))
                .px(px(14.))
                .flex()
                .items_center()
                .rounded(px(6.))
                .text_size(px(13.))
                .text_color(c(fg))
                .bg(bg)
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .child(label)
        };
        let cancel = button("delete-cancel", "Cancel", FG, c(BG_INPUT), c(SEL_OFF)).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
            this.ask_delete = None;
            cx.notify();
        }));
        let delete = button("delete-confirm", "Delete", DANGER, ca(DANGER, 0.14), ca(DANGER, 0.24)).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            this.ask_delete = None;
            if let Some(h) = this.hub_entity() {
                h.update(cx, |h, cx| h.delete_past(&key, &p, cx));
            }
            cx.notify();
        }));
        div()
            .id("delete-backdrop")
            .absolute()
            .inset_0()
            .occlude()
            .bg(ca(0x000000, 0.45))
            .flex()
            .items_center()
            .justify_center()
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.ask_delete = None;
                cx.notify();
            }))
            .child(
                v_flex()
                    .id("delete-card")
                    .w(px(440.))
                    .p(px(18.))
                    .gap(px(12.))
                    .rounded(px(10.))
                    .bg(c(BG_MENU))
                    .border_1()
                    .border_color(c(BORDER_INPUT))
                    // a click on the card is not a click outside it
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(div().text_size(px(15.)).text_color(c(FG_STRONG)).child("Delete this session?"))
                    .child(
                        v_flex()
                            .gap(px(2.))
                            .child(div().text_size(px(13.5)).text_color(c(FG)).whitespace_normal().child(title))
                            .child(div().text_size(px(12.)).text_color(c(FG_DIM)).child(sub)),
                    )
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(c(FG_MUTED))
                            .whitespace_normal()
                            .child(format!("{label} deletes it for good: its conversation can't be opened again or restored.")),
                    )
                    .child(h_flex().justify_end().gap(px(8.)).child(cancel).child(delete)),
            )
            .into_any_element()
    }

    /// "New session" over the window, as claude-sessions' "New Claude session" dialog: which of the service's
    /// agents, in which folder (typed, completed from the agent's machine, `ToService::Folders`), then Start.
    /// A recent folder starts there at a click; a completion goes into the field. Enter starts, Esc or a click
    /// outside cancels.
    fn new_dialog(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(hub) = self.hub_entity() else { return div().into_any_element() };
        let machine = self.new_machine.clone();
        let (agents, rows, old, host, machines, waiting) = {
            let h = hub.read(cx);
            (h.agents_of(&machine), h.folder_rows.clone(), h.service_version < 5, h.host.clone(), h.machines.clone(), h.start_when.clone())
        };
        let reached = machines.iter().find(|m| m.name == machine).cloned();
        let typed = self.new_folder.read(cx).value().trim().to_string();
        // rows for what is in the field now, on the machine picked; while the answer for the last keystroke is on
        // its way, the rows before it stay (an empty list for a moment at each keystroke made the dialog jump)
        let here = rows.filter(|(m, ..)| *m == machine);
        let fresh = here.clone().filter(|(_, input, _, _)| input.trim() == typed).map(|(_, input, list, dir)| (input, list, dir));
        let shown = fresh.clone().or_else(|| here.map(|(_, input, list, dir)| (input, list, dir)));
        let up = reached.as_ref().is_none_or(|m| m.state == crate::proto::Link::Up);
        // Start pressed, the folder being asked
        let checking = waiting.is_some_and(|(m, folder, ..)| m == machine && folder == typed);
        // a folder not known yet is asked when Start is pressed (`start_new`); between keystrokes the last
        // answer stands, so Start doesn't blink while a name is typed
        let can_start = up && !typed.is_empty() && !checking && !shown.as_ref().is_some_and(|(_, _, dir)| !*dir);
        let chip = |id: SharedString, label: String, on: bool| {
            div()
                .id(id)
                .h(px(32.))
                .px(px(14.))
                .flex()
                .items_center()
                .rounded(px(16.))
                .border_1()
                .text_size(px(15.))
                .when(on, |d| d.bg(ca(ACCENT, 0.12)).border_color(ca(ACCENT, 0.6)).text_color(c(ACCENT)))
                .when(!on, |d| d.bg(c(BG_INPUT)).border_color(c(BORDER_INPUT)).text_color(c(FG)).cursor_pointer().hover(|s| s.bg(c(SEL_OFF))))
                .when(!label.is_empty(), |d| d.child(label))
        };
        // the machines, once the service reaches any: this one first
        let mut hosts = h_flex().gap(px(6.)).flex_wrap();
        for (name, label, state) in std::iter::once((String::new(), host.clone(), crate::proto::Link::Up)).chain(machines.iter().map(|m| (m.name.clone(), m.name.clone(), m.state))) {
            let on = name == machine;
            let dot = match state {
                crate::proto::Link::Up => ACCENT,
                crate::proto::Link::Connecting => WAIT,
                crate::proto::Link::Down => DANGER,
            };
            let chip = chip(SharedString::from(format!("new-machine-{name}")), String::new(), on)
                .gap(px(7.))
                .child(div().size(px(7.)).rounded_full().bg(c(dot)))
                .child(label);
            hosts = hosts.child(chip.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                // the home there: a path of this machine names nothing there
                let (agent, folder) = (this.new_agent.clone(), if name == this.new_machine { this.new_folder.read(cx).value().to_string() } else { "~/".to_string() });
                this.pick_machine(name.clone(), &agent, &folder, window, cx);
            })));
        }
        let mut chips = h_flex().gap(px(6.)).flex_wrap();
        if agents.is_empty() && machine.is_empty() {
            chips = chips.child(chip("new-agent-only".into(), self.label.clone(), true));
        } else if agents.is_empty() {
            chips = chips.child(div().text_size(px(14.)).text_color(c(FG_DIM)).child(if up { "No agent found there." } else { "Its agents show once it is reached." }));
        }
        for d in agents {
            let on = d.id == self.new_agent;
            let id = d.id.clone();
            chips = chips.child(chip(SharedString::from(format!("new-agent-{}", d.id)), d.label.clone(), on).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.new_agent = id.clone();
                cx.notify();
            })));
        }
        let mut list = v_flex();
        let suggestions = shown.as_ref().map(|(_, l, _)| l.clone()).unwrap_or_default();
        let none_listed = suggestions.is_empty();
        for (i, sug) in suggestions.into_iter().enumerate() {
            let path = sug.path.clone();
            list = list.child(
                h_flex()
                    .id(SharedString::from(format!("new-row-{i}")))
                    .h(px(NEW_ROW_H))
                    .px(px(10.))
                    .gap(px(10.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .hover(|s| s.bg(c(SEL_OFF)))
                    .child(div().flex_none().text_size(px(15.)).text_color(c(if sug.recent { ACCENT } else { FG_DIM })).child(if sug.recent { "↺" } else { "›" }))
                    .child(div().flex_1().min_w_0().truncate().text_size(px(15.)).text_color(c(FG)).child(sug.path.clone()))
                    .when(sug.recent, |d| d.child(div().flex_none().text_size(px(13.)).text_color(c(FG_DIM)).child("recent")))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        if sug.recent {
                            this.start_new(Some(path.clone()), cx);
                            return;
                        }
                        // a completion goes in, its folders listed next
                        let inside = format!("{}/", path.trim_end_matches('/'));
                        this.new_folder.update(cx, |s, cx| {
                            s.set_value(inside.clone(), window, cx);
                            s.focus(window, cx);
                        });
                        let machine = this.new_machine.clone();
                        if let Some(h) = this.hub_entity() {
                            h.update(cx, |h, cx| h.ask_folders(&machine, &inside, cx));
                        }
                        cx.notify();
                    })),
            );
        }
        let note = |text: String, color: u32| div().text_size(px(13.5)).text_color(c(color)).whitespace_normal().child(text);
        let mut notes = v_flex().gap(px(4.));
        if old {
            notes = notes.child(note("The agent service here is an older build: it starts the window's agent only, and lists no folders.".into(), WAIT));
        } else if let Some(m) = reached.as_ref().filter(|m| m.state != crate::proto::Link::Up) {
            let why = if m.why.is_empty() { "connecting".to_string() } else { m.why.clone() };
            notes = notes.child(note(format!("{} can't be reached now ({why}).", m.name), WAIT));
        } else if checking {
            notes = notes.child(note(format!("Checking {typed} on {}…", if machine.is_empty() { &host } else { &machine }), FG_DIM));
        } else if !typed.is_empty() && none_listed && fresh.as_ref().is_some_and(|(_, _, dir)| !dir) {
            // only with nothing listed: a name half typed (`~/Desk`) has its completions under it
            notes = notes.child(note(format!("No folder {typed} on {}.", if machine.is_empty() { &host } else { &machine }), WAIT));
        }
        let cancel = div()
            .id("new-cancel")
            .h(px(34.))
            .px(px(16.))
            .flex()
            .items_center()
            .rounded(px(6.))
            .text_size(px(15.))
            .text_color(c(FG))
            .bg(c(BG_INPUT))
            .border_1()
            .border_color(c(BORDER_INPUT))
            .cursor_pointer()
            .hover(|s| s.bg(c(SEL_OFF)))
            .child("Cancel")
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.new_open = false;
                cx.notify();
            }));
        let start = div()
            .id("new-start")
            .h(px(34.))
            .px(px(16.))
            .flex()
            .items_center()
            .rounded(px(6.))
            .text_size(px(15.))
            .text_color(c(ACCENT))
            .bg(ca(ACCENT, 0.12))
            .border_1()
            .border_color(ca(ACCENT, 0.6))
            .child("Start")
            .when(!can_start, |d| d.opacity(0.45))
            .when(can_start, |d| {
                d.cursor_pointer().hover(|s| s.bg(ca(ACCENT, 0.2))).on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.start_new(None, cx)))
            });
        div()
            .id("new-backdrop")
            .absolute()
            .inset_0()
            .occlude()
            .bg(ca(0x000000, 0.45))
            .flex()
            // held at the top, as a launcher is: the rows and notes change its height as one types, which would
            // move the field when centred
            .items_start()
            .justify_center()
            .pt(px(NEW_TOP))
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.new_open = false;
                cx.notify();
            }))
            .child(
                v_flex()
                    .id("new-card")
                    .w(px(600.))
                    .p(px(20.))
                    .gap(px(14.))
                    .rounded(px(10.))
                    .bg(c(BG_MENU))
                    .border_1()
                    .border_color(c(BORDER_INPUT))
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(div().text_size(px(18.)).text_color(c(FG_STRONG)).child("New session"))
                    .when(!machines.is_empty(), |d| d.child(v_flex().gap(px(6.)).child(div().text_size(px(13.5)).text_color(c(FG_DIM)).child("Machine")).child(hosts)))
                    .child(v_flex().gap(px(6.)).child(div().text_size(px(13.5)).text_color(c(FG_DIM)).child("Agent")).child(chips))
                    .child(
                        v_flex()
                            .gap(px(6.))
                            .child(div().text_size(px(13.5)).text_color(c(FG_DIM)).child("Folder"))
                            .child(div().rounded(px(6.)).border_1().border_color(c(BORDER_INPUT)).bg(c(BG_INPUT)).child(gpui_component::Sizable::with_size(Input::new(&self.new_folder).appearance(false), gpui_component::Size::Large).text_size(px(16.)))),
                    )
                    // as high as 8 rows however many there are
                    .child(div().id("new-rows").h(px(NEW_ROWS_H)).overflow_y_scroll().child(list))
                    .child(notes)
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .child(div().flex_1().text_size(px(13.)).text_color(c(FG_DIM)).child("Enter starts · Esc cancels"))
                            .child(cancel)
                            .child(start),
                    ),
            )
            .into_any_element()
    }

    fn session_row(&self, info: &SessionInfo, place: String, folder: Option<Arc<crate::icons::Folder>>, last: bool, cx: &mut Context<Self>) -> AnyElement {
        let topic = if info.title.is_empty() { info.first_prompt.clone() } else { info.title.clone() };
        let title = match (info.title.is_empty(), info.first_prompt.is_empty()) {
            (false, _) => info.title.clone(),
            (true, false) => first_line(&info.first_prompt),
            (true, true) => "New session".to_string(),
        };
        // its machine can't be reached: what it does now isn't known (its service lists it closed meanwhile)
        let offline = self.hub_entity().is_some_and(|h| h.read(cx).unreachable(&info.machine).is_some());
        let pill = match info.status {
            _ if offline => Some(("Offline", FG_DIM)),
            Status::Starting => Some(("Starting", WAIT)),
            Status::Running => Some(("Running", ACCENT)),
            Status::Waiting => Some(("Waiting", WAIT)),
            Status::Closed => Some(("Closed", DANGER)),
            Status::Ready => None,
        };
        let sid = info.sid.clone();
        tree_row(SharedString::from(format!("session-{sid}")), CALL_H, false, last)
            .child(match crate::icons::session(&info.cwd, &topic, folder.as_deref(), cx) {
                Some(i) => papirus(i, 30.),
                None => icon_box(">_", ACCENT, 30.),
            })
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .child(div().flex_1().min_w_0().truncate().text_size(px(13.5)).text_color(c(FG_STRONG)).child(title))
                            .when_some(pill, |d, (p, color)| d.child(pill_el(p, color))),
                    )
                    .child(div().truncate().text_size(px(12.)).text_color(c(FG_DIM)).child(place)),
            )
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                if let Some(h) = this.hub_entity() {
                    h.update(cx, |h, cx| h.select(&sid, cx));
                }
            }))
            .into_any_element()
    }

    fn call_row(&self, ix: usize, s: crate::api::CallSummary, last: bool, cx: &mut Context<Self>) -> AnyElement {
        let selected = self.inspect == Inspect::Rec(At::Call(ix));
        // the Papirus icon of its tool (or the answer, or an error), a dot when one of its tools failed
        let tool_failed = s.runs.iter().any(|r| r.ok == Some(false));
        let icon = match (s.state, crate::icons::image(call_icon(&s), cx)) {
            (CallState::Waiting, _) => icon_frame(spinner_el(self.spinner(), 3., ACCENT), ACCENT, 26.),
            (_, Some(i)) => papirus(i, 26.).relative().when(tool_failed && s.state == CallState::Done, |d| {
                d.child(div().absolute().right(px(-3.)).bottom(px(-3.)).size(px(10.)).rounded_full().bg(c(WAIT)).border_2().border_color(c(BG_SIDE)))
            }),
            (CallState::Done, None) if tool_failed => icon_box("!", WAIT, 26.),
            (CallState::Done, None) => icon_box("✓", ACCENT, 26.),
            (CallState::Failed, None) => icon_box("✗", DANGER, 26.),
        };
        // one tool: its name and command; more: their names
        let (what, brief) = if s.runs.len() == 1 {
            (s.runs[0].name.clone(), s.runs[0].brief.clone())
        } else if !s.runs.is_empty() {
            (s.runs.iter().map(|r| r.name.clone()).collect::<Vec<_>>().join(", "), String::new())
        } else {
            let what = match (s.state, s.finish.as_str()) {
                (CallState::Waiting, _) => "waiting for the model…".to_string(),
                (CallState::Failed, f) => f.to_string(),
                (_, "stop") => "answer".to_string(),
                (_, f) => f.to_string(),
            };
            (what, String::new())
        };
        let right = if s.state == CallState::Failed { String::new() } else { s.timing.split(" · ").next().unwrap_or("").to_string() };
        tree_row(SharedString::from(format!("call-{ix}")), CALL_H, selected, last)
            .child(icon)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .child(div().flex_none().text_size(px(13.5)).text_color(c(FG_MUTED)).child(format!("#{}", self.traj.number.get(&ix).copied().unwrap_or(s.n as usize))))
                            .child(div().flex_none().text_size(px(13.5)).text_color(c(FG_STRONG)).child(what))
                            .child(div().flex_1().min_w_0().truncate().font_family(fonts(cx).mono).text_size(px(12.)).text_color(c(FG_DIM)).child(brief))
                            .child(div().flex_none().text_size(px(12.)).text_color(c(FG_MUTED)).child(right)),
                    )
                    .child(div().truncate().text_size(px(12.)).text_color(c(FG_DIM)).child(if s.tokens.is_empty() { s.model.clone() } else { s.tokens.clone() })),
            )
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.open_record(At::Call(ix), true, cx)))
            .into_any_element()
    }

    // ------------------------------------------------------------------------------------------ the chat

    fn main_pane(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.home {
            return self.home_pane(cx);
        }
        let view = cx.entity();
        let fonts = fonts(cx);
        let chat = list(self.chat.clone(), move |ix, _window, cx| chat_row(&view, ix, cx)).size_full();
        let working = self.turn_started.map(|t| (self.spinner(), t.elapsed().as_secs()));
        v_flex()
            .size_full()
            .bg(c(term_bg()))
            .font_family(fonts.mono.clone())
            .font_weight(FontWeight::MEDIUM)
            .text_size(px(13.))
            .child(self.pane_tabs(cx))
            .child(match self.pane {
                Pane::Chat => div()
                    .flex_1()
                    .min_h_0()
                    .pl(px(22.))
                    .pr(px(18.))
                    .pt(px(12.))
                    .text_size(px(term_size()))
                    .text_color(c(term_fg()))
                    .child(chat)
                    .context_menu(chat_menu)
                    .into_any_element(),
                Pane::Trajectory => div().flex_1().min_h_0().child(self.ledger_pane(cx)).into_any_element(),
            })
            .when_some(working, |d, (frame, secs)| {
                d.child(
                    h_flex()
                        .px(px(22.))
                        .pb(px(8.))
                        .gap(px(10.))
                        .text_size(px(term_size()))
                        .text_color(c(TERM_GREEN))
                        .child(spinner_el(frame, 3.5, TERM_GREEN))
                        .child(if self.stopping { format!("Stopping… ({secs}s)") } else { format!("Working… ({secs}s · esc to interrupt)") }),
                )
            })
            .when(self.state == State::Closed, |d| d.child(self.closed_bar(cx)))
            .when(self.state == State::Ready && self.guarded.is_some(), |d| d.child(self.guard_bar(cx)))
            .child(
                // the prompt, and under it in the same box the pickers and the context (`composer_bar`)
                v_flex()
                    .mx(px(16.))
                    .mb(px(12.))
                    .rounded(px(8.))
                    .border_2()
                    .border_color(c(ACCENT))
                    .child(
                        h_flex()
                            .px(px(10.))
                            .pt(px(11.))
                            .pb(px(7.))
                            .gap(px(8.))
                            .items_start()
                            .text_size(px(term_size()))
                            .child(div().pt(px(4.)).text_color(c(TERM_DIM)).child(">"))
                            .child(div().flex_1().min_w_0().font_family(fonts.mono.clone()).text_color(c(term_fg())).child(gpui_component::Sizable::with_size(Textarea::new(&self.input).appearance(false), gpui_component::Size::Large))),
                    )
                    .child(self.composer_bar(cx)),
            )
            .into_any_element()
    }

    /// Above a closed session's composer: why it closed, and Continue when the agent can open it again with its
    /// history (`Hub::continue_session`).
    /// Above the composer after the turn guard stopped a turn: why, and whether to go on, with the limits (they
    /// count anew) or without them for that one turn.
    fn guard_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let why = self.guarded.clone().unwrap_or_default();
        let can = self.connected(cx);
        // an older service has no Guard: the limits stay
        let unlimited = self.hub_entity().is_some_and(|h| h.read(cx).service_version >= 7);
        let action = |id: &'static str, label: &'static str, accent: bool| {
            div()
                .id(id)
                .h(px(26.))
                .px(px(12.))
                .flex()
                .items_center()
                .rounded(px(5.))
                .border_1()
                .when(accent, |d| d.bg(ca(ACCENT, 0.12)).border_color(ca(ACCENT, 0.6)).text_color(c(ACCENT)))
                .when(!accent, |d| d.bg(c(BG_INPUT)).border_color(c(BORDER_INPUT)).text_color(c(FG)))
                .cursor_pointer()
                .child(label)
        };
        h_flex()
            .px(px(22.))
            .pb(px(8.))
            .gap(px(10.))
            .text_size(px(13.))
            .text_color(c(WAIT))
            .child(div().flex_1().min_w_0().truncate().child(format!("Stopped by the turn guard: {why}. Go on?")))
            .when(can, |d| {
                d.child(action("guard-go", "Continue", true).on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.go_on(false, cx))))
                    .when(unlimited, |d| d.child(action("guard-go-free", "Continue without limits", false).on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.go_on(true, cx)))))
            })
            .into_any_element()
    }

    /// The turn the guard stopped goes on: a prompt saying so, the limits off for it when `free`.
    fn go_on(&mut self, free: bool, cx: &mut Context<Self>) {
        if self.state != State::Ready {
            return;
        }
        if free {
            self.tell(ToService::Guard { sid: self.sid.clone(), off: true }, cx);
        }
        self.guarded = None;
        self.send("Go on with the task where you stopped.".into(), cx);
    }

    /// The home view's main pane: no session open, a New session button that opens the `+` dialog (its machine,
    /// agent and folder picked there), and where else to start from.
    fn home_pane(&self, cx: &mut Context<Self>) -> AnyElement {
        let opening = self.hub_entity().is_some_and(|h| h.read(cx).opening());
        v_flex()
            .size_full()
            .bg(c(term_bg()))
            .items_center()
            .justify_center()
            .gap(px(14.))
            .child(div().text_size(px(14.)).text_color(c(FG_MUTED)).child(if opening { "Opening a session…" } else { "No session open." }))
            .when(!opening, |d| {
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
                        .child("New session…")
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.open_new(window, cx))),
                )
                .child(div().text_size(px(12.)).text_color(c(FG_DIM)).child(format!("or open one from HISTORY · {} finds any session", if MAC { "⌘K" } else { "Ctrl+Shift+K" })))
            })
            .into_any_element()
    }

    fn closed_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let info = self.hub_entity().and_then(|h| h.read(cx).sessions.iter().find(|i| i.sid == self.sid).cloned());
        let why = info.as_ref().map(|i| i.closed.clone()).filter(|w| !w.is_empty()).unwrap_or_else(|| "closed".into());
        let can = info.is_some_and(|i| !i.acp.is_empty()) && self.connected(cx);
        let line = if can { format!("Closed: {why}. Continue opens it again, with its history.") } else { format!("Closed: {why}.") };
        h_flex()
            .px(px(22.))
            .pb(px(8.))
            .gap(px(10.))
            .text_size(px(13.))
            .text_color(c(FG_MUTED))
            .child(div().flex_1().min_w_0().truncate().child(line))
            .when(can, |d| {
                d.child(
                    div()
                        .id("continue")
                        .h(px(26.))
                        .px(px(12.))
                        .flex()
                        .items_center()
                        .rounded(px(5.))
                        .bg(ca(ACCENT, 0.12))
                        .border_1()
                        .border_color(ca(ACCENT, 0.6))
                        .text_color(c(ACCENT))
                        .cursor_pointer()
                        .child("Continue")
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            if let Some(h) = this.hub_entity() {
                                let sid = this.sid.clone();
                                h.update(cx, |h, cx| h.continue_session(&sid, cx));
                            }
                        })),
                )
            })
            .into_any_element()
    }

    /// MACHINE, above SESSIONS: each machine's CPU, memory, swap and GPU load and temperatures, as its node samples
    /// them (`sysmon.rs`); folded, a line a machine ("CPU 23% · RAM 78%"). None before any number came.
    fn machine_section(&self, hub: &Entity<Hub>, cx: &mut Context<Self>) -> Option<AnyElement> {
        let h = hub.read(cx);
        if h.stats.is_empty() {
            return None;
        }
        // this machine first, then the machines reached in their order (one that isn't reached now shows
        // nothing), then any one a machine reaches
        let up = |m: &str| h.machines.iter().any(|i| i.name == m && i.state == crate::proto::Link::Up);
        let mut order: Vec<(String, String)> = vec![];
        if h.stats.contains_key("") {
            order.push((String::new(), h.host.clone()));
        }
        for m in &h.machines {
            if h.stats.contains_key(&m.name) && up(&m.name) {
                order.push((m.name.clone(), m.name.clone()));
            }
        }
        for k in h.stats.keys() {
            if k.contains('/') && k.split('/').next().is_some_and(up) {
                order.push((k.clone(), k.clone()));
            }
        }
        if order.is_empty() {
            return None;
        }
        let folded = h.machine_folded;
        let named = order.len() > 1;
        let mut col = v_flex().w_full().child(section_header("tree-machine", "MACHINE".into(), None, Some(folded)).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
            if let Some(h) = this.hub_entity() {
                h.update(cx, |h, cx| {
                    h.machine_folded = !h.machine_folded;
                    cx.notify();
                });
            }
            cx.notify();
        })));
        for (key, name) in order {
            let Some(s) = h.stats.get(&key) else { continue };
            let pct = |used: u64, total: u64| if total == 0 { 0.0 } else { used as f32 / total as f32 * 100.0 };
            let ram = pct(s.mem_used, s.mem_total);
            if folded {
                col = col.child(
                    h_flex()
                        .h(px(20.))
                        .pl(px(LINE_X + 8.))
                        .pr(px(14.))
                        .gap(px(6.))
                        .text_size(px(11.5))
                        .when(named, |d| d.child(div().flex_1().min_w_0().truncate().text_color(c(FG_DIM)).child(name.clone())))
                        .child(div().text_color(c(load_color(s.cpu))).child(format!("CPU {:.0}%", s.cpu)))
                        .child(div().text_color(c(FG_DIM)).child("·"))
                        .child(div().text_color(c(load_color(ram))).child(format!("RAM {ram:.0}%"))),
                );
                continue;
            }
            if named {
                col = col.child(h_flex().h(px(20.)).pl(px(LINE_X + 8.)).pr(px(14.)).text_size(px(11.5)).text_color(c(FG_MUTED)).child(div().flex_1().min_w_0().truncate().child(name.clone())));
            }
            let temp = |t: Option<f32>| t.map(|t| (format!("{t:.0}°C"), temp_color(t)));
            col = col.child(load_row("CPU", s.cpu, temp(s.cpu_temp)));
            col = col.child(load_row("RAM", ram, Some((crate::sysmon::used_of(s.mem_used, s.mem_total), FG_DIM))));
            if s.swap_total > 0 {
                col = col.child(load_row("SWAP", pct(s.swap_used, s.swap_total), Some((crate::sysmon::used_of(s.swap_used, s.swap_total), FG_DIM))));
            }
            if let Some(g) = s.gpu {
                let extra = temp(s.gpu_temp).or_else(|| s.vram.map(|(u, t)| (crate::sysmon::used_of(u, t), FG_DIM)));
                col = col.child(load_row("GPU", g, extra));
            }
        }
        Some(col.into_any_element())
    }

    /// Chat or Trajectory, above the main pane; the empty part of the strip moves the window.
    fn pane_tabs(&self, cx: &mut Context<Self>) -> AnyElement {
        let requests = self.traj.number.len();
        let tab = |id: &'static str, label: String, pane: Pane, cx: &mut Context<Self>| {
            let on = self.pane == pane;
            div()
                .id(id)
                .h(px(34.))
                .px(px(10.))
                .flex()
                .items_center()
                .border_b_2()
                .border_color(if on { c(ACCENT) } else { ca(0, 0.) })
                .text_size(px(12.5))
                .text_color(c(if on { FG_STRONG } else { FG_DIM }))
                .cursor_pointer()
                .hover(|s| s.text_color(c(FG_STRONG)))
                .child(label)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.pane = pane;
                    cx.notify();
                }))
        };
        let traj_label = if requests > 0 { format!("Trajectory · {requests}") } else { "Trajectory".to_string() };
        let hidden = self.tree_hidden(cx);
        // the tree's toggle (Ctrl+Shift+B); with the tree hidden it moves past the window's buttons on macOS
        let toggle = self.hub.is_some().then(|| {
            div()
                .id("toggle-tree")
                .mr(px(6.))
                .size(px(22.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(5.))
                .text_size(px(15.))
                .text_color(c(FG_MUTED))
                .cursor_pointer()
                .hover(|s| s.bg(c(SEL_OFF)).text_color(c(FG_STRONG)))
                .child(if hidden { "»" } else { "«" })
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_tree(cx)))
        });
        h_flex()
            .flex_none()
            .pl(px(if hidden && MAC { 78. } else { 8. }))
            .pr(px(12.))
            .gap(px(4.))
            .font_family(fonts(cx).ui)
            .border_b_1()
            .border_color(c(BORDER))
            .children(toggle)
            .child(tab("pane-chat", "Chat".into(), Pane::Chat, cx))
            .when(self.caps(cx).api_trace, |d| d.child(tab("pane-trajectory", traj_label, Pane::Trajectory, cx)))
            .child(div().id("pane-drag").flex_1().h(px(34.)).on_mouse_down(MouseButton::Left, drag_window))
            .into_any_element()
    }

    // ------------------------------------------------------------------------------------------ the inspector

    fn inspector(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let view = cx.entity();
        let fonts = fonts(cx);
        let (title, sub, body): (String, String, AnyElement) = match self.inspect {
            Inspect::None => return None,
            Inspect::Acp => {
                let rows = list(self.trace_list.clone(), {
                    let view = view.clone();
                    move |ix, _window, cx| trace_row(&view, ix, cx)
                })
                .size_full();
                let loading = if self.traffic_in.is_some() { " · the earlier ones coming…" } else { "" };
                ("ACP TRAFFIC".into(), format!("{} lines{loading} · click a row for its JSON", self.trace.len()), div().size_full().pb(px(8.)).child(rows).into_any_element())
            }
            Inspect::Rec(at) => {
                self.traj.find(at)?;
                let tab = self.tab.min(crate::trajectory::tabs(&self.api, at).len() - 1);
                let sections: Vec<AnyElement> = crate::trajectory::sections(&self.api, &self.traj, at, tab)
                    .into_iter()
                    .enumerate()
                    .map(|(i, sec)| {
                        let full = self.api_full.contains(&(at, tab, i));
                        section_el(&view, at, tab, i, sec, full, &fonts)
                    })
                    .collect();
                let tabs = h_flex().flex_none().px(px(10.)).gap(px(2.)).border_b_1().border_color(c(BORDER)).children(
                    crate::trajectory::tabs(&self.api, at).into_iter().enumerate().map(|(i, name)| {
                        let on = i == tab;
                        div()
                            .id(SharedString::from(format!("tab-{i}")))
                            .h(px(30.))
                            .px(px(8.))
                            .flex()
                            .items_center()
                            .border_b_2()
                            .border_color(if on { c(ACCENT) } else { ca(0, 0.) })
                            .text_size(px(12.))
                            .text_color(c(if on { FG_STRONG } else { FG_DIM }))
                            .cursor_pointer()
                            .hover(|s| s.text_color(c(FG_STRONG)))
                            .child(name.to_string())
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.tab = i;
                                this.inspect_scroll.set_offset(gpui::point(px(0.), px(0.)));
                                cx.notify();
                            }))
                    }),
                );
                let body = v_flex().size_full().child(tabs).child(
                    div().id("inspect").flex_1().min_h_0().overflow_y_scroll().track_scroll(&self.inspect_scroll).child(
                        v_flex().px(px(16.)).pt(px(10.)).pb(px(20.)).gap(px(8.)).children(sections),
                    ),
                );
                let (title, sub) = crate::trajectory::title(&self.api, &self.traj, at);
                (title, sub, body.into_any_element())
            }
        };
        Some(
            v_flex()
                .size_full()
                .bg(c(BG_SIDE))
                .child(
                    h_flex()
                        .id("inspector-header")
                        .h(px(40.))
                        .flex_none()
                        .pl(px(16.))
                        .pr(px(8.))
                        .gap(px(10.))
                        .on_mouse_down(MouseButton::Left, drag_window)
                        .child(div().flex_none().text_size(px(12.)).text_color(c(HEADER)).child(title))
                        .child(div().flex_1().min_w_0().truncate().text_size(px(11.5)).text_color(c(FG_DIM)).child(sub))
                        .child(
                            div()
                                .id("inspector-close")
                                .size(px(28.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(6.))
                                .cursor_pointer()
                                .hover(|s| s.bg(ca(0xffffff, 0.07)))
                                .text_size(px(16.))
                                .text_color(c(FG_MUTED))
                                .child("×")
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.inspect = Inspect::None;
                                    cx.notify();
                                })),
                        ),
                )
                .child(div().flex_1().min_h_0().child(body))
                .into_any_element(),
        )
    }

    fn status_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let (label, color) = match self.state {
            _ if self.home => ("no session".to_string(), FG_DIM),
            _ if let Some(why) = self.machine_down(cx) => (format!("{} can't be reached ({why}) · retrying", self.machine), DANGER),
            State::Starting => ("starting".to_string(), WAIT),
            State::Ready => ("ready".to_string(), ACCENT),
            State::Running if self.stopping => (format!("stopping · {}s", self.turn_started.map_or(0, |t| t.elapsed().as_secs())), WAIT),
            State::Running => (format!("working · {}s", self.turn_started.map_or(0, |t| t.elapsed().as_secs())), ACCENT),
            State::Closed => ("closed".to_string(), DANGER),
        };
        // the model API calls, for an agent whose calls are followed
        let calls = self.api.calls();
        let trace = (self.caps(cx).api_trace && !self.home).then(|| if calls > 0 { format!("{calls} API call{}", if calls == 1 { "" } else { "s" }) } else { "no API calls traced yet".into() });
        // the service the session lives in: its turns go on while the window is closed
        let new_build = self.hub_entity().is_some_and(|h| h.read(cx).new_build);
        let service = self.hub_entity().map(|h| {
            let h = h.read(cx);
            match &h.conn {
                Conn::Up => (format!("service on {}", h.host), FG_MUTED),
                Conn::Connecting => (format!("connecting to the service on {}…", h.host), WAIT),
                Conn::Down(why) => (format!("service on {} unreachable ({why}) · retrying", h.host), DANGER),
            }
        });
        h_flex()
            .h(px(26.))
            .flex_none()
            .px(px(10.))
            .gap(px(16.))
            .bg(c(BG_TITLE))
            .border_t_1()
            .border_color(c(BORDER))
            .text_size(px(11.5))
            .child(h_flex().flex_none().gap(px(6.)).child(div().size(px(7.)).rounded_full().bg(c(color))).child(div().text_color(c(FG_MUTED)).child(label)))
            .child(match crate::style::terminal_error(cx).or_else(|| crate::icons::error(cx)) {
                // claude-sessions says this in a toast; here it stays until the file is right again
                Some(error) => div().id("file-error").min_w_0().truncate().text_color(c(DANGER)).child(error.clone()).tooltip(move |w, cx| gpui_component::tooltip::Tooltip::new(error.clone()).build(w, cx)).into_any_element(),
                None if self.home => div().min_w_0().truncate().text_color(c(FG_DIM)).child("+ starts a session on any machine · a HISTORY row opens a past one again").into_any_element(),
                None => div().min_w_0().truncate().text_color(c(FG_DIM)).child("Enter send · Shift+Enter new line · Esc stop · a call in the tree opens it on the right").into_any_element(),
            })
            .child(div().flex_1())
            .when_some(trace, |d, trace| d.child(div().flex_none().text_color(c(FG_MUTED)).child(trace)))
            .when_some(service, |d, (text, color)| d.child(div().flex_none().max_w(px(420.)).truncate().text_color(c(color)).child(text)))
            .when(new_build, |d| {
                // claude-sessions' "New build · Restart": the window goes, the sessions stay in the service
                d.child(
                    div()
                        .id("restart")
                        .flex_none()
                        .h(px(18.))
                        .px(px(8.))
                        .flex()
                        .items_center()
                        .rounded(px(9.))
                        .bg(ca(ACCENT, 0.16))
                        .text_color(c(ACCENT))
                        .cursor_pointer()
                        .child("New build · Restart")
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            if let Some(h) = this.hub_entity() {
                                h.update(cx, |h, cx| h.restart(cx));
                            }
                        })),
                )
            })
            .into_any_element()
    }
}

impl Render for ChatView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // the inputs' focus/blur listeners were bound to the window they were made in (the component
        // subscribes once, in new): a view rendered in a new window — reopened from the tray — gets new
        // inputs, with the text being typed copied over
        if std::mem::take(&mut self.ledger_stale) {
            self.refresh_ledger();
        }
        if self.inspect == Inspect::Acp {
            self.want_traffic(cx);
        }
        if self.input_window != window.window_handle().window_id() {
            self.input_window = window.window_handle().window_id();
            let text = self.input.read_with(cx, |s, _| s.value().to_string());
            let q = self.traj_query.read_with(cx, |s, _| s.value().to_string());
            let folder = self.new_folder.read_with(cx, |s, _| s.value().to_string());
            let label = self.label.clone();
            let input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 8).placeholder(format!("Message {label}…")).submit_on_enter(true));
            input.update(cx, |s, cx| s.set_value(text, window, cx));
            let traj_query = cx.new(|cx| InputState::new(window, cx).placeholder("Search the trajectory"));
            traj_query.update(cx, |s, cx| s.set_value(q, window, cx));
            let new_folder = cx.new(|cx| InputState::new(window, cx).placeholder("~/Projects/…"));
            new_folder.update(cx, |s, cx| s.set_value(folder, window, cx));
            self.input = input;
            self.traj_query = traj_query;
            self.new_folder = new_folder;
            self.subscribe_inputs(window, cx);
        }
        let fonts = fonts(cx);
        let ask_delete = self.ask_delete.clone().map(|(key, p, sub)| self.delete_dialog(key, p, sub, cx));
        let new_dialog = self.new_open.then(|| self.new_dialog(cx));
        let find_dialog = self.find_open.then(|| self.find_dialog(cx));
        let tree = (!self.tree_hidden(cx)).then(|| self.tree(cx));
        let main = self.main_pane(cx);
        // the tree as wide as it was last left (`winstate.rs`), kept when dragged; a resized window gives or takes
        // the room from the conversation, as claude-sessions does
        let tree_w = crate::winstate::get().tree;
        let tree_panel = |tree: AnyElement| resizable_panel().fixed().size(px(tree_w)).size_range(px(crate::winstate::TREE_MIN)..px(crate::winstate::TREE_MAX)).child(tree);
        let keep_tree = |state: &Entity<gpui_component::resizable::ResizableState>, _: &mut Window, cx: &mut App| {
            if let Some(w) = state.read(cx).sizes().first() {
                let w = f32::from(*w);
                crate::winstate::update(|s| s.tree = w.clamp(crate::winstate::TREE_MIN, crate::winstate::TREE_MAX));
            }
        };
        let body = match (tree, self.inspector(cx)) {
            (Some(tree), Some(inspector)) => h_resizable("columns-3")
                .on_resize(keep_tree)
                .child(tree_panel(tree))
                .child(resizable_panel().child(main))
                .child(resizable_panel().size(px(540.)).size_range(px(320.)..px(1100.)).child(inspector))
                .into_any_element(),
            (Some(tree), None) => h_resizable("columns-2")
                .on_resize(keep_tree)
                .child(tree_panel(tree))
                .child(resizable_panel().child(main))
                .into_any_element(),
            (None, Some(inspector)) => h_resizable("columns-main")
                .child(resizable_panel().child(main))
                .child(resizable_panel().size(px(540.)).size_range(px(320.)..px(1100.)).child(inspector))
                .into_any_element(),
            (None, None) => main,
        };
        v_flex()
            .size_full()
            .relative()
            .bg(c(BG_SIDE))
            .text_color(c(FG))
            .font_family(fonts.ui)
            .font_weight(FontWeight::MEDIUM)
            .text_size(px(13.5))
            .when(self.home, |d| d.track_focus(&self.focus))
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                let k = &e.keystroke;
                // ⌘K / ⌘J on macOS, Ctrl+Shift+K / J elsewhere (claude-sessions' keys)
                let jump = if MAC { k.modifiers.platform && !k.modifiers.control } else { k.modifiers.control && k.modifiers.shift };
                if k.key == "escape" && this.find_open {
                    this.close_find(window, cx);
                } else if k.key == "k" && jump {
                    if this.find_open {
                        this.close_find(window, cx);
                    } else {
                        this.open_find(window, cx);
                    }
                } else if k.key == "j" && jump {
                    this.next_waiting(cx);
                } else if k.key == "escape" && this.new_open {
                    this.new_open = false;
                    cx.notify();
                } else if k.key == "escape" && this.ask_delete.is_some() {
                    this.ask_delete = None;
                    cx.notify();
                } else if k.key == "escape" && this.menu.is_some() {
                    this.menu = None;
                    cx.notify();
                } else if k.key == "escape" && this.state == State::Running {
                    this.stop(cx);
                } else if k.key == "b" && k.modifiers.control && k.modifiers.shift {
                    this.toggle_tree(cx);
                }
            }))
            .child(div().flex_1().min_h_0().child(body))
            .child(self.status_bar(cx))
            .when_some(ask_delete, |d, dialog| d.child(deferred(dialog).with_priority(3)))
            .when_some(new_dialog, |d, dialog| d.child(deferred(dialog).with_priority(3)))
            .when_some(find_dialog, |d, dialog| d.child(deferred(dialog).with_priority(3)))
            .when(self.menu.is_some(), |d| {
                // under the open menu (drawn above it): a click anywhere else closes it and does nothing more
                d.child(
                    deferred(div().id("menu-backdrop").absolute().inset_0().occlude().on_any_mouse_down(cx.listener(|this, _, _, cx| {
                        this.menu = None;
                        cx.notify();
                    })))
                    .with_priority(1),
                )
            })
    }
}

// ---------------------------------------------------------------------------------------------- tree pieces

/// The headers stand in for the title bar (hidden on macOS): drag to move the window, double-click to zoom it.
fn drag_window(e: &gpui::MouseDownEvent, window: &mut Window, _: &mut App) {
    if e.click_count == 2 {
        window.titlebar_double_click();
    } else {
        window.start_window_move();
    }
}

/// A section header as claude-sessions draws one: caret, 11.5 px capitals, an optional badge on the right.
/// A machine's line in the tree's SESSIONS: a dot for how it is reached, its name and state.
fn machine_row(id: SharedString, text: String, dot: u32) -> AnyElement {
    h_flex()
        .id(id)
        .h(px(24.))
        .pl(px(24.))
        .pr(px(14.))
        .gap(px(8.))
        .child(div().flex_none().size(px(7.)).rounded_full().bg(c(dot)))
        .child(div().min_w_0().truncate().text_size(px(11.5)).text_color(c(FG_DIM)).child(text))
        .into_any_element()
}

fn section_header(id: &'static str, label: String, badge: Option<(String, u32)>, folded: Option<bool>) -> Stateful<Div> {
    h_flex()
        .id(id)
        .h(px(32.))
        .mx(px(6.))
        .rounded(px(6.))
        .when(folded.is_some(), |d| d.cursor_pointer().hover(|s| s.bg(ca(0xffffff, 0.03))))
        .child(div().w(px(LINE_X * 2. - 12.)).flex_none().flex().justify_center().text_size(px(9.)).text_color(c(HEADER)).child(if folded == Some(true) { "▶" } else { "▼" }))
        .child(div().text_size(px(11.5)).text_color(c(HEADER)).child(label))
        .child(div().flex_1())
        .when_some(badge, |d, (text, color)| {
            d.child(div().mr(px(10.)).px(px(7.)).h(px(18.)).flex().items_center().rounded(px(9.)).bg(ca(color, 0.16)).text_size(px(11.)).text_color(c(color)).child(text))
        })
}

/// A load as the MACHINE section colours it: yellow from 60 %, red from 85 %.
fn load_color(pct: f32) -> u32 {
    if pct >= 85.0 {
        DANGER
    } else if pct >= 60.0 {
        WAIT
    } else {
        ACCENT
    }
}

/// A temperature's colour: yellow from 80 °C, red from 90 °C.
fn temp_color(t: f32) -> u32 {
    if t >= 90.0 {
        DANGER
    } else if t >= 80.0 {
        WAIT
    } else {
        FG_DIM
    }
}

/// One MACHINE row: the name, a bar, the percentage, and a temperature or used/total.
fn load_row(label: &'static str, pct: f32, extra: Option<(String, u32)>) -> Div {
    let pct = pct.clamp(0.0, 100.0);
    h_flex()
        .h(px(20.))
        .pl(px(LINE_X + 8.))
        .pr(px(14.))
        .gap(px(8.))
        .text_size(px(11.5))
        .child(div().w(px(34.)).flex_none().text_color(c(FG_DIM)).child(label))
        .child(
            div()
                .flex_1()
                .min_w(px(40.))
                .h(px(4.))
                .rounded(px(2.))
                .bg(ca(0xffffff, 0.08))
                .child(div().h_full().rounded(px(2.)).w(gpui::relative(pct / 100.0)).bg(c(load_color(pct)))),
        )
        .child(div().w(px(36.)).flex_none().flex().justify_end().text_color(c(FG)).child(format!("{pct:.0}%")))
        .child(div().w(px(70.)).flex_none().flex().justify_end().text_color(c(extra.as_ref().map_or(FG_DIM, |e| e.1))).child(extra.map(|e| e.0).unwrap_or_default()))
}

/// The hairline between two sections, across the tree's full width.
fn divider() -> Div {
    div().h(px(13.)).flex().items_center().child(div().w_full().h(px(1.)).bg(c(BORDER_INPUT)))
}

/// The vertical guide under the section caret and the branch to this row (claude-sessions' connectors).
fn connector(mid: f32, last: bool, color: u32) -> Div {
    let line = div().absolute().left(px(LINE_X - 0.75)).top(px(0.)).w(px(1.5)).bg(c(GUIDE));
    let line = if last { line.h(px(mid)) } else { line.bottom(px(0.)) };
    let picked = color != GUIDE;
    div()
        .absolute()
        .left(px(0.))
        .top(px(0.))
        .bottom(px(0.))
        .w(px(ROW_X))
        .child(line)
        .child(div().absolute().left(px(LINE_X)).top(px(mid - 0.75)).w(px(ROW_X - 3. - LINE_X)).h(px(if picked { 2. } else { 1.5 })).bg(c(color)))
        .when(picked, |d| d.child(div().absolute().left(px(LINE_X - 2.5)).top(px(mid - 2.5)).size(px(5.)).rounded_full().bg(c(color))))
}

/// A clickable tree row of `h` px: connector, then the card-shaped area that hovers and selects.
fn tree_row(id: impl Into<SharedString>, h: f32, selected: bool, last: bool) -> Stateful<Div> {
    let id: SharedString = id.into();
    let stub = if selected { ACCENT } else { GUIDE };
    h_flex()
        .id(id)
        .relative()
        .w_full()
        .h(px(h + 3.))
        .cursor_pointer()
        .child(connector((h + 3.) / 2., last, stub))
        .child(
            div()
                .absolute()
                .left(px(ROW_X - 7.))
                .right(px(8.))
                .top(px(2.))
                .bottom(px(1.))
                .rounded(px(8.))
                .when(selected, |d| d.bg(ca(ACCENT, 0.12)).border_1().border_color(ca(ACCENT, 0.65))),
        )
        .gap(px(12.))
        .pl(px(ROW_X))
        .pr(px(18.))
}

fn turn_row(n: usize, user: &str, last: bool) -> AnyElement {
    h_flex()
        .relative()
        .w_full()
        .h(px(28.))
        .child(connector(14., last, GUIDE))
        .pl(px(ROW_X + 2.))
        .pr(px(16.))
        .gap(px(8.))
        .child(div().flex_none().text_size(px(11.)).text_color(c(HEADER)).child(format!("TURN {n}")))
        .child(div().flex_1().min_w_0().truncate().text_size(px(12.)).text_color(c(FG_DIM)).child(first_line(user)))
        .into_any_element()
}

/// A Papirus icon, drawn at `size` px.
fn papirus(image: Arc<RenderImage>, size: f32) -> Div {
    div().flex_none().size(px(size)).child(img(ImageSource::Render(image)).size_full())
}

/// The Papirus icon of an API call: its first tool's, the answer's, or an error's.
fn call_icon(s: &crate::api::CallSummary) -> &'static str {
    if s.state == CallState::Failed {
        return "dialog-error";
    }
    let Some(run) = s.runs.first() else { return "internet-chat" };
    let name = run.name.to_ascii_lowercase();
    match name.as_str() {
        "terminal" | "process" | "shell" | "bash" => "utilities-terminal",
        "execute_code" => "python",
        "read_file" => "text-x-generic",
        "write_file" | "patch" | "edit" => "accessories-text-editor",
        "search_files" | "search" | "grep" | "glob" => "kfind",
        "todo" => "org.gnome.Todo",
        "memory" => "accessories-notes",
        "delegate_task" => "network-workgroup",
        "send_message" => "internet-mail",
        "cronjob" => "preferences-system-time",
        "clarify" => "dialog-question",
        "text_to_speech" => "preferences-sound",
        "vision_analyze" | "image_generate" => "multimedia-photo-viewer",
        n if n.starts_with("web_") || n.starts_with("browser") => "internet-web-browser",
        _ => "applications-utilities",
    }
}

/// A square icon: a glyph in a color on a faint fill of it.
fn icon_box(glyph: &str, color: u32, size: f32) -> Div {
    icon_frame(glyph.to_string(), color, size)
}

/// `icon_box` around any element.
fn icon_frame(inner: impl IntoElement, color: u32, size: f32) -> Div {
    div()
        .flex_none()
        .size(px(size))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(size * 0.26))
        .bg(ca(color, 0.16))
        .border_1()
        .border_color(ca(color, 0.4))
        .text_size(px(size * 0.42))
        .font_weight(FontWeight::BOLD)
        .text_color(c(color))
        .child(inner)
}

/// A braille character's cell drawn as dots (the spinner's frames use dots 1–6: 1–3 down the left column, 4–6
/// down the right; dot n is bit n−1 of the code point past U+2800).
fn spinner_el(frame: char, dot: f32, color: u32) -> Div {
    let bits = (frame as u32).wrapping_sub(0x2800);
    let gap = dot * 0.5;
    let col = |first: u32| {
        v_flex().gap(px(gap)).children((first..first + 3).map(|n| {
            div().size(px(dot)).rounded_full().when(bits >> (n - 1) & 1 == 1, |d| d.bg(c(color)))
        }))
    };
    h_flex().flex_none().gap(px(gap)).child(col(1)).child(col(4))
}

/// claude-sessions' status pill: text in its color on a faint fill, in a rounded border.
fn pill_el(text: &str, color: u32) -> Div {
    div()
        .flex_none()
        .h(px(19.))
        .px(px(8.))
        .flex()
        .items_center()
        .rounded(px(9.5))
        .bg(ca(color, 0.14))
        .border_1()
        .border_color(ca(color, 0.6))
        .text_size(px(11.5))
        .text_color(c(color))
        .child(text.to_string())
}

/// A small button as claude-sessions' details have them (`tint` fills it faintly in its color).
/// One of the composer's pickers: its current value, a menu above it while open.
fn bar_trigger(id: impl Into<SharedString>, open: bool) -> Stateful<Div> {
    let id: SharedString = id.into();
    h_flex()
        .id(id)
        .min_w_0()
        .h(px(24.))
        .px(px(7.))
        .gap(px(6.))
        .rounded(px(5.))
        .when(open, |d| d.bg(c(term_band())).text_color(c(term_fg())))
        .cursor_pointer()
        .hover(|s| s.bg(c(term_band())).text_color(c(term_fg())))
}

fn caret(open: bool) -> Div {
    div().flex_none().text_size(px(9.)).child(if open { "▴" } else { "▾" })
}

/// Where a menu opens from its button: above it, from its left edge or its right one.
#[derive(Clone, Copy)]
enum Corner {
    BottomLeft,
    BottomRight,
}

/// A button and, while open, its menu, drawn over everything (and over the backdrop that closes it), moved
/// back inside the window where it would cross its edge.
fn popover_at(trigger: impl IntoElement, menu: Option<Div>, corner: Corner) -> AnyElement {
    div()
        .relative()
        .min_w_0()
        .child(trigger)
        .when_some(menu, |d, m| {
            // a point at the button's corner (a box of no size), the menu's own corner on it
            let at = div().absolute().w(px(0.)).h(px(0.));
            let (at, anchor) = match corner {
                Corner::BottomLeft => (at.top(px(-6.)).left_0(), Anchor::BottomLeft),
                Corner::BottomRight => (at.top(px(-6.)).right_0(), Anchor::BottomRight),
            };
            d.child(deferred(at.child(anchored().anchor(anchor).snap_to_window_with_margin(px(8.)).child(m))).with_priority(2))
        })
        .into_any_element()
}

/// How long ago an ISO 8601 time was ("2026-12-08T10:20:30.5+00:00", "…Z"): "5 min ago", "3 h ago",
/// "yesterday", "4 days ago", or its date past a month.
pub(crate) fn ago(iso: &str, now_ms: u64) -> Option<String> {
    let ms = iso_ms(iso)?;
    let mins = now_ms.saturating_sub(ms) / 60_000;
    Some(match mins {
        0 => "just now".to_string(),
        1..=59 => format!("{mins} min ago"),
        60..=1439 => format!("{} h ago", mins / 60),
        1440..=2879 => "yesterday".to_string(),
        2880..=43199 => format!("{} days ago", mins / 1440),
        _ => iso.get(..10)?.to_string(),
    })
}

/// An ISO 8601 date-time with an offset (or Z, or none: UTC) in ms since the epoch.
pub(crate) fn iso_ms(iso: &str) -> Option<u64> {
    let num = |a: usize, b: usize| iso.get(a..b)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, se) = (num(0, 4)?, num(5, 7)?, num(8, 10)?, num(11, 13)?, num(14, 16)?, num(17, 19).unwrap_or(0));
    // days from the civil date (Howard Hinnant's days_from_civil)
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * (if mo > 2 { mo - 3 } else { mo + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let rest = iso.get(19..).unwrap_or("");
    let rest = rest.trim_start_matches(|ch: char| ch == '.' || ch.is_ascii_digit());
    let offset = match rest.as_bytes().first() {
        Some(b'+') | Some(b'-') => {
            let sign = if rest.starts_with('-') { -1 } else { 1 };
            let oh = rest.get(1..3)?.parse::<i64>().ok()?;
            let om = rest.get(4..6).and_then(|m| m.parse::<i64>().ok()).unwrap_or(0);
            sign * (oh * 3600 + om * 60)
        }
        _ => 0,
    };
    let secs = days * 86400 + h * 3600 + mi * 60 + se - offset;
    u64::try_from(secs).ok().map(|s| s * 1000)
}

/// A menu's box, its title on top.
fn menu_panel(title: &str, font: SharedString) -> Div {
    v_flex()
        .occlude()
        .p(px(4.))
        .rounded(px(8.))
        .border_1()
        .border_color(c(BORDER_INPUT))
        .bg(c(BG_MENU))
        .shadow_lg()
        .font_family(font)
        .child(div().px(px(10.)).pt(px(5.)).pb(px(5.)).text_size(px(11.5)).text_color(c(FG_DIM)).child(title.to_string()))
}

/// A menu's choice: the current one checked, one that can't be picked now dimmed.
fn menu_item(id: impl Into<SharedString>, label: String, on: bool, enabled: bool) -> Stateful<Div> {
    let id: SharedString = id.into();
    h_flex()
        .id(id)
        .h(px(28.))
        .px(px(8.))
        .gap(px(6.))
        .rounded(px(5.))
        .text_size(px(13.))
        .text_color(c(if !enabled { FG_DIM } else if on { FG_STRONG } else { FG }))
        .when(enabled, |d| d.cursor_pointer().hover(|s| s.bg(c(SEL_OFF))))
        .child(div().w(px(14.)).flex_none().text_color(c(ACCENT)).child(if on { "✓" } else { "" }))
        .child(div().flex_1().min_w_0().truncate().child(label))
}

fn menu_note(text: String, color: u32) -> Div {
    div().px(px(10.)).py(px(4.)).text_size(px(11.5)).text_color(c(color)).whitespace_normal().child(text)
}

fn menu_separator() -> Div {
    div().h(px(1.)).mx(px(6.)).my(px(4.)).bg(c(BORDER_INPUT))
}

use crate::agents::hermes::compact_at;

fn button(id: &'static str, label: &str, color: u32, tint: bool) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(24.))
        .px(px(8.))
        .flex()
        .items_center()
        .rounded(px(4.))
        .bg(if tint { ca(color, 0.12) } else { c(BG_INPUT) })
        .border_1()
        .border_color(c(BORDER_INPUT))
        .text_size(px(11.5))
        .text_color(c(if tint { color } else { FG }))
        .cursor_pointer()
        .hover(|s| s.bg(c(SEL_OFF)))
        .child(label.to_string())
}

fn tokens_short(n: u64) -> String {
    if n >= 1_000_000 { format!("{:.1}M", n as f64 / 1e6).replace(".0M", "M") } else { format!("{}k", n / 1000) }
}

fn first_line(text: &str) -> String {
    text.trim().lines().next().unwrap_or("").chars().take(200).collect()
}

// ---------------------------------------------------------------------------------------------- chat rows

/// `text` cut to its first lines and at most `max_chars`, saying how much was left out.
fn clip(text: &str, max_lines: usize, max_chars: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut shown = lines.iter().take(max_lines).copied().collect::<Vec<_>>().join("\n");
    if shown.len() > max_chars {
        let cut = (0..=max_chars).rev().find(|&i| shown.is_char_boundary(i)).unwrap_or(0);
        shown.truncate(cut);
        let rest = text.chars().count().saturating_sub(shown.chars().count());
        shown.push_str(&format!(" … {rest} more chars"));
    } else if lines.len() > max_lines {
        shown.push_str(&format!("\n… +{} lines", lines.len() - max_lines));
    }
    shown
}

/// How much text a block cut to `lines` shows: long lines (a prompt's paragraphs) count too.
fn char_cap(lines: usize) -> usize {
    if lines == usize::MAX { 400_000 } else { (lines * 300).min(6_000) }
}

/// A tool line's name and argument, as Claude Code writes `Bash(ls -1)`: Hermes titles read `terminal: ls -1`.
fn tool_head(t: &crate::thread::Tool) -> (String, String) {
    let (name, rest) = match t.title.split_once(':') {
        Some((n, r)) => (n.trim().to_string(), r.trim().to_string()),
        None => (t.title.trim().to_string(), String::new()),
    };
    let arg = if t.kind == ToolKind::Execute && !t.input.is_empty() { t.input.lines().next().unwrap_or("").to_string() } else { rest };
    (name, arg.chars().take(160).collect())
}

/// Hermes's tool results are markdown ("terminal result", "- **output:** …", fenced blocks): plain lines instead.
fn tidy(output: &str) -> String {
    let mut out: Vec<String> = vec![];
    for (i, line) in output.lines().enumerate() {
        if i == 0 && line.trim_end().ends_with(" result") {
            continue;
        }
        if line.trim_start().starts_with("```") {
            continue;
        }
        let line = match line.strip_prefix("- **").and_then(|r| r.split_once(":**")) {
            Some(("output", v)) => v.trim_start().to_string(),
            Some((k, v)) => format!("{k}: {}", v.trim()),
            None => line.to_string(),
        };
        if line.trim().is_empty() && out.last().is_some_and(|l| l.trim().is_empty()) {
            continue;
        }
        out.push(line);
    }
    while out.first().is_some_and(|l| l.trim().is_empty()) {
        out.remove(0);
    }
    out.join("\n").trim_end().to_string()
}

/// The chat's right-click menu: Copy, the text selected in the window (a reply, a prompt, an unfolded tool output
/// or thought), greyed out with nothing selected. ⌘C (Ctrl+C) copies the same.
fn chat_menu(menu: gpui_component::menu::PopupMenu, window: &mut Window, cx: &mut Context<gpui_component::menu::PopupMenu>) -> gpui_component::menu::PopupMenu {
    // trimmed, as ⌘C copies it (gpui-base's Root)
    let text = TextSelection::selected_text(window, cx).trim().to_string();
    menu.item(
        PopupMenuItem::new("Copy")
            .disabled(text.is_empty())
            .on_click(move |_, _, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.clone()))),
    )
}

/// The past-tense verb of a turn's `Done` line, as Claude Code picks one at random; here from the turn's end time, so
/// it stays the same on every frame and every window.
fn done_verb(at_ms: u64) -> &'static str {
    const VERBS: [&str; 8] = ["Baked", "Brewed", "Churned", "Cooked", "Crunched", "Sautéed", "Simmered", "Worked"];
    VERBS[(at_ms / 1000 % VERBS.len() as u64) as usize]
}

/// How long a turn took, as Claude Code writes it: "3s", "2m 17s", "1h 2m".
fn took(ms: u64) -> String {
    let s = ((ms + 500) / 1000).max(1);
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m {}s", s / 60, s % 60),
        _ => format!("{}h {}m", s / 3600, s / 60 % 60),
    }
}

/// The local time of an epoch time in ms, as Claude Code writes when a turn was done: "9:56 PM".
fn clock_12h(at_ms: u64) -> String {
    let secs = (at_ms / 1000) as libc::time_t;
    // SAFETY: localtime_r only writes the tm it is given
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&secs, &mut tm) }.is_null() {
        return String::new();
    }
    am_pm(tm.tm_hour as u32, tm.tm_min as u32)
}

fn am_pm(hour: u32, min: u32) -> String {
    let h = if hour.is_multiple_of(12) { 12 } else { hour % 12 };
    format!("{h}:{min:02} {}", if hour < 12 { "AM" } else { "PM" })
}

/// A line with a gutter: `mark` in a fixed column (the bullet), the body beside it.
fn gutter(mark: impl IntoElement, body: impl IntoElement) -> Div {
    h_flex().w_full().items_start().child(div().w(px(20.)).flex_none().child(mark)).child(div().flex_1().min_w_0().child(body))
}

fn chat_row(view: &Entity<ChatView>, ix: usize, cx: &mut App) -> AnyElement {
    let (entry, open, spin, later_prompt, md) = {
        let this = view.read(cx);
        let Some(e) = this.thread.entries.get(ix) else { return div().into_any_element() };
        // a prompt after the first one: a rule above it, between the turns, as Claude Code draws them
        let later = matches!(e, Entry::User(_)) && this.thread.entries[..ix].iter().any(|e| matches!(e, Entry::User(_)));
        (e.clone(), this.open.contains(&ix), this.spinner(), later, this.md.clone())
    };
    let toggle = {
        let view = view.clone();
        move |_: &ClickEvent, _: &mut Window, cx: &mut App| view.update(cx, |this, cx| this.toggle(ix, cx))
    };
    let body: AnyElement = match entry {
        Entry::User(text) => v_flex()
            .w_full()
            .when(later_prompt, |d| d.child(div().w_full().h(px(1.)).mb(px(14.)).bg(ca(TERM_DIM, 0.4))))
            .child(
                gutter(div().text_color(c(TERM_DIM)).child(">"), div().whitespace_normal().text_color(c(TERM_BRIGHT)).child(SelectableText::new(format!("user-{ix}"), text)))
                    .bg(c(term_band()))
                    .px(px(8.))
                    .py(px(5.)),
            )
            .into_any_element(),
        Entry::Agent(text) => {
            // inline code as Claude Code's Dark Green theme prints it in the user's terminal: green, no chip
            let code = gpui::StyleRefinement::default().text_color(c(TERM_GREEN)).bg(gpui::transparent_black());
            // code blocks at the chat's size (the theme's mono size, 13, looked small beside it), in Frog Green's
            // editor colors around its syntax colors (`style::code_theme`)
            let zed = &gpui_component::ActiveTheme::theme(cx).highlight_theme.style;
            let mut block = gpui::StyleRefinement::default().text_size(px(term_size()));
            if let (Some(bg), Some(fg)) = (zed.editor_background, zed.editor_foreground) {
                block = block.bg(bg).text_color(fg);
            }
            // the entry's own parsed text, kept with the view: a streamed reply grows it (`set_text` parses
            // only what was added)
            let known = md.borrow().get(&ix).cloned();
            let state = match known {
                Some(state) => {
                    state.update(cx, |s, cx| s.set_text(&text, cx));
                    state
                }
                None => {
                    let state = cx.new(|cx| gpui_component::text::TextViewState::markdown(&text, cx));
                    md.borrow_mut().insert(ix, state.clone());
                    state
                }
            };
            let md = TextView::new(&state)
                .inline_code_style(code)
                .style(gpui_component::text::TextViewStyle::default().code_block(block));
            gutter(div().text_color(c(term_fg())).child("●"), div().text_color(c(term_fg())).child(md)).into_any_element()
        }
        Entry::Thought(text) => {
            let preview: String = text.trim().lines().last().unwrap_or("").chars().take(140).collect();
            v_flex()
                .w_full()
                .gap(px(4.))
                .child(gutter(
                    div().text_color(c(TERM_DIM)).child("✻"),
                    h_flex()
                        .id(SharedString::from(format!("think-{ix}")))
                        .gap(px(8.))
                        .cursor_pointer()
                        .text_color(c(TERM_DIM))
                        .child(div().flex_none().italic().child(if open { "Thinking ▾" } else { "Thinking…" }))
                        .when(!open, |d| d.child(div().flex_1().min_w_0().italic().truncate().text_color(c(0x5c6566)).child(preview)))
                        .on_click(toggle),
                ))
                .when(open, |d| d.child(gutter(div(), div().italic().whitespace_normal().text_color(c(TERM_DIM)).child(SelectableText::new(format!("think-text-{ix}"), text)))))
                .into_any_element()
        }
        Entry::Tool(tool) => {
            let running = matches!(tool.status, ToolCallStatus::Pending | ToolCallStatus::InProgress) && !tool.stopped;
            let mark = match tool.status {
                ToolCallStatus::Completed => div().text_color(c(TERM_GREEN)).child("●"),
                ToolCallStatus::Failed => div().text_color(c(TERM_RED)).child("●"),
                _ if tool.stopped => div().text_color(c(TERM_DIM)).child("●"),
                _ => div().h(px(20.)).flex().items_center().child(spinner_el(spin, 3.5, TERM_GREEN)),
            };
            let (name, arg) = tool_head(&tool);
            let output = tidy(&tool.output);
            let lines = output.lines().count();
            let shown = if open { clip(&output, 400, 60_000) } else { clip(&output, 3, 600) };
            let long_input = tool.input.lines().count() > 1 || tool.input.chars().count() > 160;
            let folded = !open && shown != output;
            let out_text = if output.is_empty() {
                if running {
                    "Running…".to_string()
                } else if tool.stopped && !matches!(tool.status, ToolCallStatus::Completed | ToolCallStatus::Failed) {
                    "(stopped)".to_string()
                } else {
                    "(no output)".to_string()
                }
            } else if !open && lines > 3 {
                format!("{shown} (click to expand)")
            } else {
                shown
            };
            v_flex()
                .w_full()
                .gap(px(2.))
                .child(gutter(
                    mark,
                    h_flex()
                        .id(SharedString::from(format!("tool-{ix}")))
                        .cursor_pointer()
                        .child(div().flex_none().font_weight(FontWeight::BOLD).text_color(c(TERM_BRIGHT)).child(name))
                        .child(div().min_w_0().truncate().text_color(c(term_fg())).child(format!("({arg})")))
                        .on_click(toggle.clone()),
                ))
                .when(open && long_input, |d| d.child(gutter(div(), div().whitespace_normal().text_color(c(TERM_DIM)).child(SelectableText::new(format!("tool-in-{ix}"), format!("$ {}", tool.input))))))
                .child(gutter(
                    div(),
                    h_flex()
                        .id(SharedString::from(format!("tool-out-{ix}")))
                        .items_start()
                        // folded with more to show: a click unfolds it; the whole output is shown: it can be selected
                        // (a drag would end in a click that folds it again; the tool's line still does)
                        .when(folded, |d| d.cursor_pointer().on_click(toggle))
                        .child(div().w(px(32.)).flex_none().text_color(c(TERM_DIM)).child("⎿"))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .whitespace_normal()
                                .text_color(c(if running && output.is_empty() { TERM_GREEN } else { TERM_DIM }))
                                .map(|d| if folded { d.child(out_text) } else { d.child(SelectableText::new(format!("tool-out-text-{ix}"), out_text)) }),
                        ),
                ))
                .into_any_element()
        }
        Entry::Plan(items) => v_flex()
            .w_full()
            .gap(px(2.))
            .child(gutter(div().text_color(c(term_fg())).child("●"), div().font_weight(FontWeight::BOLD).text_color(c(TERM_BRIGHT)).child("Plan")))
            .children(items.into_iter().enumerate().map(|(k, i)| {
                let (mark, color) = if i.done {
                    ("☒", FG_DIM)
                } else if i.active {
                    ("☐", FG_STRONG)
                } else {
                    ("☐", FG)
                };
                gutter(
                    div(),
                    h_flex()
                        .items_start()
                        .child(div().w(px(32.)).flex_none().text_color(c(TERM_DIM)).child(if k == 0 { "⎿" } else { "" }))
                        .child(div().flex_none().w(px(20.)).text_color(c(color)).child(mark))
                        .child(div().flex_1().min_w_0().whitespace_normal().text_color(c(color)).when(i.active, |d| d.font_weight(FontWeight::BOLD)).child(i.text)),
                )
            }))
            .into_any_element(),
        Entry::Permission(p) => {
            let mut buttons = h_flex().gap(px(6.)).flex_wrap();
            match &p.answer {
                Some(a) => buttons = buttons.child(div().text_color(c(TERM_DIM)).child(format!("→ {a}"))),
                None => {
                    for (k, (id, name, kind)) in p.options.iter().cloned().enumerate() {
                        let view = view.clone();
                        let pid = p.id;
                        let allow = matches!(kind, PermissionOptionKind::AllowOnce | PermissionOptionKind::AllowAlways);
                        let color = if allow { TERM_GREEN } else { TERM_RED };
                        let b = div()
                            .id(SharedString::from(format!("perm-{ix}-{k}")))
                            .h(px(24.))
                            .px(px(10.))
                            .flex()
                            .items_center()
                            .rounded(px(4.))
                            .bg(ca(color, 0.12))
                            .border_1()
                            .border_color(ca(color, 0.55))
                            .text_color(c(color))
                            .cursor_pointer()
                            .hover(|s| s.bg(ca(color, 0.22)))
                            .child(format!("{}. {name}", k + 1));
                        buttons = buttons.child(b.on_click(move |_, _, cx| view.update(cx, |this, cx| this.answer(pid, Some((id.clone(), name.clone())), cx))));
                    }
                }
            }
            v_flex()
                .w_full()
                .gap(px(8.))
                .px(px(12.))
                .py(px(10.))
                .rounded(px(6.))
                .border_1()
                .border_color(ca(TERM_YELLOW, 0.6))
                .bg(ca(TERM_YELLOW, 0.05))
                .child(div().whitespace_normal().text_color(c(TERM_BRIGHT)).child(format!("Allow {}?", p.title)))
                .child(buttons)
                .into_any_element()
        }
        Entry::Notice(text) => gutter(div().text_color(c(TERM_DIM)).child("·"), div().text_color(c(TERM_DIM)).child(text)).into_any_element(),
        Entry::Done { took_ms, at_ms, stopped } => gutter(
            div().text_color(c(TERM_DIM)).child("✻"),
            div().text_color(c(TERM_DIM)).child(format!("{} for {} · {} {}", done_verb(at_ms), took(took_ms), if stopped { "stopped" } else { "done" }, clock_12h(at_ms))),
        )
        .into_any_element(),
    };
    div().w_full().pb(px(14.)).child(body).into_any_element()
}

// ---------------------------------------------------------------------------------------------- inspector rows

/// One block of an inspected call; a title that says "all N lines" opens the rest of its text.
fn section_el(view: &Entity<ChatView>, at: At, tab: usize, i: usize, sec: crate::api::Section, full: bool, fonts: &Fonts) -> AnyElement {
    if sec.style == Style::Heading {
        // a group's title; a rule above it when something comes before
        return div()
            .when(i > 0, |d| d.mt(px(6.)).pt(px(10.)).border_t_1().border_color(c(BORDER)))
            .text_size(px(11.5))
            .text_color(c(HEADER))
            .whitespace_normal()
            .child(sec.title)
            .into_any_element();
    }
    match sec.style {
        Style::Note => {
            return div().text_size(px(12.5)).text_color(c(FG_DIM)).whitespace_normal().child(sec.body).into_any_element();
        }
        Style::Tool => return tool_el(view, at, tab, i, sec, full, fonts),
        _ => {}
    }
    let total = sec.body.lines().count();
    let can_open = sec.lines > 0 && (total > sec.lines || sec.body.len() > char_cap(sec.lines));
    let lines = if full { usize::MAX } else { sec.lines };
    let view = view.clone();
    // a source's name as harness writes it: in code type, its change beside it, kept out of a copied prompt
    let source = matches!(sec.style, Style::Source | Style::Diff);
    let title = h_flex()
        .id(SharedString::from(format!("sec-{at:?}-{tab}-{i}")))
        .gap(px(8.))
        .text_size(px(11.5))
        .text_color(c(if sec.style == Style::Error { DANGER } else { FG_DIM }))
        .child(div().min_w_0().truncate().when(source, |d| d.font_family(fonts.mono.clone()).text_size(px(12.)).text_color(c(FG_MUTED))).child(sec.title))
        .when(!sec.label.is_empty(), |d| d.child(div().flex_none().text_color(c(FG_DIM)).child(sec.label.clone())))
        .when(can_open, |d| {
            d.cursor_pointer()
                .child(div().flex_none().text_color(c(ACCENT)).child(if full { "show less".to_string() } else { format!("all {total} lines") }))
                .on_click(move |_, _, cx| view.update(cx, |this, cx| this.toggle_section(at, tab, i, cx)))
        });
    let text = clip(&sec.body, lines, char_cap(lines));
    let body: Option<AnyElement> = (!sec.body.is_empty() && sec.lines > 0).then(|| match sec.style {
        Style::Mono | Style::Error => div()
            .w_full()
            .px(px(10.))
            .py(px(8.))
            .rounded(px(6.))
            .bg(c(term_bg()))
            .border_1()
            .border_color(c(if sec.style == Style::Error { 0x5a3431 } else { BORDER }))
            .font_family(fonts.mono.clone())
            .text_size(px(12.5))
            .text_color(c(if sec.style == Style::Error { DANGER } else { FG }))
            .whitespace_normal()
            .child(text)
            .into_any_element(),
        Style::Thought => div().italic().text_size(px(13.)).text_color(c(FG_DIM)).whitespace_normal().child(text).into_any_element(),
        Style::Source => source_text(&text, fonts),
        Style::Diff => diff_el(&text, fonts),
        _ => div().text_size(px(13.5)).text_color(c(FG)).whitespace_normal().child(text).into_any_element(),
    });
    v_flex().w_full().gap(px(4.)).child(title).children(body).into_any_element()
}

/// A source of the system prompt as it was sent, line for line: a heading line in bold, an XML-like tag line
/// (`<available_skills>`) quiet in code type, the rest as prose.
fn source_text(text: &str, fonts: &Fonts) -> AnyElement {
    v_flex()
        .w_full()
        .pl(px(10.))
        .border_l_2()
        .border_color(c(BORDER))
        .text_size(px(13.))
        .text_color(c(FG))
        .children(text.lines().map(|line| {
            let t = line.trim_start();
            if t.is_empty() {
                return div().h(px(8.)).into_any_element();
            }
            let tag = t.starts_with('<') && t.trim_end().ends_with('>') && !t[1..].contains('<') || t.starts_with("<!--");
            div()
                .w_full()
                .whitespace_normal()
                .when(t.starts_with('#'), |d| d.font_weight(FontWeight::BOLD).text_color(c(FG_STRONG)))
                .when(tag, |d| d.font_family(fonts.mono.clone()).text_size(px(12.)).text_color(c(FG_DIM)))
                .child(line.to_string())
                .into_any_element()
        }))
        .into_any_element()
}

/// A line diff as harness draws one: added lines green, removed red, hunk headers quiet on a band.
fn diff_el(text: &str, fonts: &Fonts) -> AnyElement {
    v_flex()
        .w_full()
        .py(px(4.))
        .rounded(px(6.))
        .bg(c(term_bg()))
        .border_1()
        .border_color(c(BORDER))
        .font_family(fonts.mono.clone())
        .text_size(px(12.))
        .children(text.lines().map(|line| {
            let (fg, bg) = match line.chars().next() {
                Some('+') => (ACCENT, Some(ca(ACCENT, 0.12))),
                Some('-') => (DANGER, Some(ca(DANGER, 0.12))),
                Some('@') => (FG_DIM, Some(ca(0xffffff, 0.04))),
                _ => (FG_MUTED, None),
            };
            div().w_full().px(px(10.)).whitespace_normal().text_color(c(fg)).when_some(bg, |d, bg| d.bg(bg)).child(if line.is_empty() { " ".to_string() } else { line.to_string() }).into_any_element()
        }))
        .into_any_element()
}

/// A tool on offer, as harness's catalog draws one: a row with its name and description that opens on a click
/// to the whole description and its parameters.
fn tool_el(view: &Entity<ChatView>, at: At, tab: usize, i: usize, sec: crate::api::Section, open: bool, fonts: &Fonts) -> AnyElement {
    let view = view.clone();
    let first = sec.body.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_string();
    let can_open = !sec.body.is_empty() || !sec.detail.is_empty();
    let row = h_flex()
        .id(SharedString::from(format!("tool-{at:?}-{tab}-{i}")))
        .w_full()
        .min_h(px(30.))
        .gap(px(6.))
        .when(can_open, |d| d.cursor_pointer().hover(|s| s.bg(ca(0xffffff, 0.03))).on_click(move |_, _, cx| view.update(cx, |this, cx| this.toggle_section(at, tab, i, cx))))
        .child(div().w(px(10.)).flex_none().text_size(px(9.)).text_color(c(FG_DIM)).child(if !can_open { "" } else if open { "▼" } else { "▶" }))
        // nf-fa-wrench
        .child(div().flex_none().font_family(fonts.mono.clone()).text_size(px(11.)).text_color(c(FG_DIM)).child("\u{f0ad}"))
        .child(div().flex_none().font_family(fonts.mono.clone()).text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(c(FG_STRONG)).child(sec.title.clone()))
        .child(div().flex_1().min_w_0().truncate().text_size(px(12.5)).text_color(c(FG_DIM)).child(first));
    v_flex()
        .w_full()
        .border_b_1()
        .border_color(c(BORDER))
        .child(row)
        .when(open, |d| {
            d.child(
                v_flex()
                    .w_full()
                    .pl(px(28.))
                    .pb(px(10.))
                    .gap(px(8.))
                    .when(!sec.body.is_empty(), |d| d.child(div().text_size(px(13.)).text_color(c(FG)).whitespace_normal().child(sec.body.clone())))
                    .when(!sec.detail.is_empty(), |d| {
                        d.child(
                            div()
                                .w_full()
                                .px(px(10.))
                                .py(px(8.))
                                .rounded(px(6.))
                                .bg(c(term_bg()))
                                .border_1()
                                .border_color(c(BORDER))
                                .font_family(fonts.mono.clone())
                                .text_size(px(12.))
                                .text_color(c(FG))
                                .whitespace_normal()
                                .child(sec.detail.clone()),
                        )
                    }),
            )
        })
        .into_any_element()
}

fn trace_row(view: &Entity<ChatView>, ix: usize, cx: &mut App) -> AnyElement {
    let (at, dir, summary, count, full) = {
        let this = view.read(cx);
        let Some(r) = this.trace_rows.get(ix) else { return div().into_any_element() };
        let first = &this.trace[r.first];
        let full = if !this.trace_open.contains(&ix) {
            None
        } else if r.count > 1 {
            // a folded run of chunks: their text, joined
            Some((r.first..r.first + r.count).filter_map(|i| chunk_text(&this.trace[i].text)).collect::<String>())
        } else {
            Some(match serde_json::from_str::<serde_json::Value>(&first.text) {
                Ok(v) => serde_json::to_string_pretty(&v).unwrap_or_default(),
                Err(_) => first.text.clone(),
            })
        };
        (first.at, first.dir, r.key.clone(), r.count, full)
    };
    let fonts = fonts(cx);
    let (arrow, color) = match dir {
        Dir::Out => ("→", WORK),
        Dir::In => ("←", ACCENT),
        Dir::Err => ("!", FG_DIM),
    };
    let view = view.clone();
    v_flex()
        .id(SharedString::from(format!("trace-{ix}")))
        .w_full()
        .px(px(16.))
        .py(px(2.))
        .cursor_pointer()
        .hover(|s| s.bg(ca(0xffffff, 0.04)))
        .on_click(move |_, _, cx| view.update(cx, |this, cx| this.toggle_trace(ix, cx)))
        .font_family(fonts.mono)
        .text_size(px(12.))
        .child(
            h_flex()
                .gap(px(8.))
                .child(div().flex_none().text_color(c(FG_DIM)).child(format!("{at:6.2}")))
                .child(div().flex_none().text_color(c(color)).child(arrow))
                .child(div().min_w_0().truncate().text_color(c(if dir == Dir::Err { FG_DIM } else { FG })).child(summary))
                .when(count > 1, |d| d.child(div().flex_none().text_color(c(FG_DIM)).child(format!("×{count}")))),
        )
        .when_some(full, |d, full| d.child(div().pl(px(24.)).pb(px(4.)).whitespace_normal().text_color(c(FG_MUTED)).child(full)))
        .into_any_element()
}

/// Adds line `i` to the rows: onto the last row when both are the same kind of streamed chunk.
fn fold_in(rows: &mut Vec<TraceRow>, i: usize, line: &TraceLine) {
    let key = summary(line);
    if let Some(last) = rows.last_mut()
        && last.key == key
        && key.ends_with("_chunk")
        && last.first + last.count == i
    {
        last.count += 1;
        return;
    }
    rows.push(TraceRow { first: i, count: 1, key });
}

/// One line of traffic in a few words: the method (and update kind), or result / error with its id.
fn summary(line: &TraceLine) -> String {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&line.text) else {
        return line.text.chars().take(160).collect();
    };
    let method = v.get("method").and_then(|m| m.as_str());
    let kind = v.pointer("/params/update/sessionUpdate").and_then(|m| m.as_str());
    match (method, kind) {
        (Some(m), Some(k)) => format!("{m} · {k}"),
        (Some(m), None) => m.to_string(),
        (None, _) if v.get("result").is_some() => match v.pointer("/result/stopReason").and_then(|r| r.as_str()) {
            Some(stop) => format!("result {} · {stop}", short_id(&v)),
            None => format!("result {}", short_id(&v)),
        },
        (None, _) if v.get("error").is_some() => {
            format!("error {} {}", short_id(&v), v.pointer("/error/message").and_then(|m| m.as_str()).unwrap_or(""))
        }
        _ => line.text.chars().take(160).collect(),
    }
}

fn chunk_text(text: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    v.pointer("/params/update/content/text")?.as_str().map(String::from)
}

/// "in 14.8k (14.7k cached) · out 78 · think 16" from a prompt result that reports usage.
fn turn_usage(line: &TraceLine) -> Option<String> {
    if line.dir != Dir::In {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(&line.text).ok()?;
    let u = v.pointer("/result/usage")?;
    let n = |k: &str| u.get(k).and_then(|x| x.as_u64()).unwrap_or(0);
    let k = |x: u64| if x >= 1000 { format!("{:.1}k", x as f64 / 1000.0) } else { x.to_string() };
    let mut s = format!("in {}", k(n("inputTokens")));
    if n("cachedReadTokens") > 0 {
        s.push_str(&format!(" ({} cached)", k(n("cachedReadTokens"))));
    }
    s.push_str(&format!(" · out {}", k(n("outputTokens"))));
    if n("thoughtTokens") > 0 {
        s.push_str(&format!(" · think {}", k(n("thoughtTokens"))));
    }
    Some(s)
}

/// A JSON-RPC id, short: numbers as they are, string ids (uuids) cut to 8 characters.
fn short_id(v: &serde_json::Value) -> String {
    match v.get("id") {
        Some(serde_json::Value::String(s)) => format!("#{}", s.chars().take(8).collect::<String>()),
        Some(other) => format!("#{other}"),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_turns_done_line_reads_as_claude_codes() {
        assert_eq!(took(2_600), "3s");
        assert_eq!(took(137_000), "2m 17s");
        assert_eq!(took(307_000), "5m 7s");
        assert_eq!(took(3_725_000), "1h 2m");
        assert_eq!(took(0), "1s");
        assert_eq!(am_pm(21, 56), "9:56 PM");
        assert_eq!(am_pm(0, 5), "12:05 AM");
        assert_eq!(am_pm(12, 0), "12:00 PM");
        assert_eq!(am_pm(9, 7), "9:07 AM");
        assert_eq!(done_verb(1_000), done_verb(1_999), "one verb per turn, whatever the frame");
    }

    #[test]
    fn hermes_tool_results_read_as_plain_lines() {
        assert_eq!(tidy("terminal result\n- **output:** a.txt\nb.txt\n- **exit_code:** 0"), "a.txt\nb.txt\nexit_code: 0");
        assert_eq!(tidy("Read b.txt (limit 1) — 1 total lines\n\n```\n1|beta\n```"), "Read b.txt (limit 1) — 1 total lines\n\n1|beta");
    }

    #[test]
    fn the_agents_session_times_read_as_how_long_ago() {
        assert_eq!(iso_ms("2026-12-08T10:20:30+00:00"), Some(1796725230000));
        assert_eq!(iso_ms("2026-12-08T10:20:30.123456Z"), Some(1796725230000));
        assert_eq!(iso_ms("2026-12-08T17:20:30+07:00"), Some(1796725230000));
        assert_eq!(iso_ms("2026-12-08T03:20:30"), Some(1796700030000));
        assert_eq!(iso_ms("2024-02-29T00:00:00Z"), Some(1709164800000));
        assert_eq!(iso_ms("yesterday"), None);
        let t = 1796725230000;
        assert_eq!(ago("2026-12-08T10:20:30Z", t + 30_000).as_deref(), Some("just now"));
        assert_eq!(ago("2026-12-08T10:20:30Z", t + 3 * 3_600_000).as_deref(), Some("3 h ago"));
        assert_eq!(ago("2026-12-08T10:20:30Z", t + 30 * 3_600_000).as_deref(), Some("yesterday"));
        assert_eq!(ago("2026-12-08T10:20:30Z", t + 40 * 86_400_000).as_deref(), Some("2026-12-08"));
    }
}
