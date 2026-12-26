//! `--shot OUT.png [--replay TRACE]`: the window rendered headless (GPUI's test-support renderer, no window
//! on screen) into a PNG. TRACE is a file `--probe --trace` wrote: its session updates and permission
//! requests are applied in order, its lines fill the traffic pane, its `api` lines the API pane. Without it,
//! a made-up conversation. Env: SHOT_ACP / SHOT_PLAIN pick the inspector (traffic / none), SHOT_RUNNING draws
//! a turn in progress (spinners), SHOT_FONTS draws the font-weight test instead of the window, SHOT_SESSIONS the
//! window as the service's client: three sessions in the tree, the conversation in the selected one. SHOT_LIVE
//! connects to this machine's real service (AGENT_CLIENT_DIR) and draws what it shows after SHOT_WAIT seconds; its
//! new sessions run SHOT_AGENT (a command, split at spaces: `python3 scripts/fake-agent.py`) instead of hermes-acp,
//! on the machine SHOT_HOST when set. SHOT_MACHINES (with SHOT_SESSIONS) has the service reach two machines, SHOT_DOWN with hp's link lost. SHOT_TIME prints how long the frames drawn live took.
//! SHOT_HISTORY puts three made-up past sessions of two agents in HISTORY (with SHOT_SESSIONS; SHOT_CLICK on a row's
//! trash asks to delete it; SHOT_HOVER=X,Y leaves the pointer there). SHOT_NEW=FOLDER opens the new-session dialog
//! (with SHOT_SESSIONS) with FOLDER typed: one ending in `/` lists completions, one with "nope" names no folder. SHOT_TRAJ the Trajectory tab: SHOT_PICK=N opens its Nth record on the tab SHOT_TAB=N, SHOT_NOTOOLS hides tool runs.

use std::path::Path;

use agent_client_protocol::v1::schema::{RequestPermissionRequest, SessionNotification};
use gpui::{AppContext as _, px, size};
use gpui_component::Root;

use crate::acp::Dir;
use crate::api::ApiTrace;
use crate::thread::{Entry, Thread};
use crate::ui::{ChatView, TraceLine};

pub fn run(out: &Path, replay: Option<&Path>) {
    let (thread, api, trace) = match replay {
        Some(p) => replayed(&std::fs::read_to_string(p).expect("trace file")),
        None => (made_up(), ApiTrace::default(), vec![]),
    };
    let ts = gpui_platform::current_platform(true).text_system();
    let mut cx = gpui::HeadlessAppContext::with_platform(ts, std::sync::Arc::new(()), gpui_platform::current_headless_renderer);
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::style::init(cx);
    });
    let win = cx
        .open_window(size(px(1440.), px(900.)), move |window, cx| {
            if std::env::var_os("SHOT_FONTS").is_some() {
                let view = cx.new(|_| FontTest);
                return cx.new(|cx| Root::new(view, window, cx));
            }
            if std::env::var_os("SHOT_LIVE").is_some() {
                let host = std::env::var("SHOT_HOST").unwrap_or_default();
                let cwd = if host.is_empty() { std::env::var("HOME").unwrap_or_default() } else { "~".into() };
                let agent: Vec<String> = match std::env::var("SHOT_AGENT") {
                    Ok(a) if !a.trim().is_empty() => a.split_whitespace().map(String::from).collect(),
                    _ => vec!["hermes-acp".into()],
                };
                let hub = cx.new(|cx| crate::hub::Hub::new(agent, host, vec![], cwd, cx));
                LIVE_HUB.with(|h| *h.borrow_mut() = Some(hub.clone()));
                return cx.new(|cx| Root::new(hub, window, cx));
            }
            if std::env::var_os("SHOT_SESSIONS").is_some() {
                return sessions_window(thread, api, trace, window, cx);
            }
            let view = cx.new(|cx| {
                let mut v = ChatView::new("hermes-agent".into(), "hp · ~/gp-creative".into(), thread, api, trace, None, window, cx);
                // a Python project in git: the session's icon by claude-sessions' rules
                v.set_folder("/home/datnt/gp-creative", crate::icons::Folder::flat("/home/datnt/gp-creative", "/home/datnt", &["pyproject.toml", ".git", "gpc.py"]));
                v.expand_for_shot();
                v
            });
            cx.new(|cx| Root::new(view, window, cx))
        })
        .expect("headless window");
    cx.run_until_parked();
    // SHOT_LIVE: let the service's events come in for SHOT_WAIT seconds (default 5). SHOT_CLICK=X,Y[;X,Y…] then
    // clicks there (window coordinates) one after another, SHOT_AFTER seconds apart and before the PNG (default
    // 3 with SHOT_LIVE, else a moment)
    let secs = |var, default| std::env::var(var).ok().and_then(|s| s.parse().ok()).unwrap_or(default);
    let live_mode = std::env::var_os("SHOT_LIVE").is_some();
    live(&mut cx, win.into(), if live_mode { secs("SHOT_WAIT", 5.) } else { 0.2 });
    // a step `drag:X,Y-X,Y` drags the left button from one point to the other (a text selection), `right:X,Y` clicks
    // the right button there (a context menu), `wheel:X,Y,DY` scrolls DY pixels there (up: positive);
    // a step `mark:TEXT` puts TEXT in the new-session dialog's folder field as an input method composing it does;
    // `key:STROKE` presses a key the way the platform does (cmd-k, down, enter); `find:TEXT` puts TEXT in ⌘K's field
    for step in std::env::var("SHOT_CLICK").unwrap_or_default().split(';') {
        if let Some(stroke) = step.strip_prefix("key:") {
            let Ok(keystroke) = gpui::Keystroke::parse(Box::leak(stroke.to_string().into_boxed_str())) else { continue };
            let _ = cx.update_window(win.into(), |_, window, cx| {
                window.dispatch_event(gpui::PlatformInput::KeyDown(gpui::KeyDownEvent { keystroke, is_held: false, prefer_character_input: false }), cx);
            });
        } else if let Some(text) = step.strip_prefix("find:") {
            let view = LIVE_HUB.with(|h| h.borrow().as_ref().and_then(|h| cx.read_entity(h, |h, _| h.selected_view())));
            if let Some(view) = view {
                let _ = cx.update_window(win.into(), |_, window, cx| view.update(cx, |v, cx| v.find_for_shot(text, window, cx)));
            }
        } else if let Some(text) = step.strip_prefix("mark:") {
            let view = LIVE_HUB.with(|h| h.borrow().as_ref().and_then(|h| cx.read_entity(h, |h, _| h.selected_view())));
            if let Some(view) = view {
                let _ = cx.update_window(win.into(), |_, window, cx| view.update(cx, |v, cx| v.mark_folder_for_shot(text, window, cx)));
            }
        } else if let Some((a, b)) = step.strip_prefix("drag:").and_then(|r| r.split_once('-')).and_then(|(a, b)| Some((point(a)?, point(b)?))) {
            drag(&mut cx, win.into(), a, b);
        } else if let Some(at) = step.strip_prefix("right:").and_then(point) {
            right_click(&mut cx, win.into(), at);
        } else if let Some((at, dy)) = step.strip_prefix("wheel:").and_then(|r| r.rsplit_once(',')).and_then(|(p, d)| Some((point(p)?, d.trim().parse::<f32>().ok()?))) {
            let _ = cx.update_window(win.into(), |_, window, cx| {
                let m = gpui::Modifiers::default();
                window.dispatch_event(gpui::PlatformInput::MouseMove(gpui::MouseMoveEvent { position: at, pressed_button: None, modifiers: m }), cx);
                let delta = gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(dy)));
                window.dispatch_event(gpui::PlatformInput::Scroll(gpui::ScrollEvent { position: at, delta, modifiers: m, touch_phase: gpui::TouchPhase::Moved, source: gpui::ScrollSource::Pointer }), cx);
            });
            cx.run_until_parked();
        } else if let Some(at) = point(step) {
            click(&mut cx, win.into(), at);
        } else {
            continue;
        }
        live(&mut cx, win.into(), secs("SHOT_AFTER", if live_mode { 3. } else { 0.2 }));
    }
    // SHOT_HOVER=X,Y: the pointer left there (no click), for what shows on hover
    if let Some(at) = std::env::var("SHOT_HOVER").ok().as_deref().and_then(point) {
        let _ = cx.update_window(win.into(), |_, window, cx| {
            let m = gpui::Modifiers::default();
            window.dispatch_event(gpui::PlatformInput::MouseMove(gpui::MouseMoveEvent { position: at, pressed_button: None, modifiers: m }), cx);
        });
        cx.run_until_parked();
    }
    for _ in 0..3 {
        cx.update_window(win.into(), |_, window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        })
        .expect("draw");
        cx.run_until_parked();
    }
    cx.capture_screenshot(win.into()).expect("capture").save(out).expect("png");
    println!("{}", out.display());
    if std::env::var_os("SHOT_TIME").is_some() {
        let mut d = DRAWS.with(|d| d.borrow().clone());
        d.sort_by(f64::total_cmp);
        if !d.is_empty() {
            let mid = d[d.len() / 2];
            let p90 = d[d.len() * 9 / 10];
            println!("frames: {} · median {mid:.1} ms · p90 {p90:.1} ms · max {:.1} ms", d.len(), d[d.len() - 1]);
        }
    }
    // SHOT_CLIPBOARD=1: what the steps put on the clipboard (a menu's Copy)
    if std::env::var_os("SHOT_CLIPBOARD").is_some() {
        let text = cx.update(|cx| cx.read_from_clipboard().and_then(|c| c.text()));
        println!("clipboard: {text:?}");
    }
}

/// The window drawn as it goes for `secs` seconds, the service's messages coming in.
fn live(cx: &mut gpui::HeadlessAppContext, win: gpui::AnyWindowHandle, secs: f64) {
    let until = std::time::Instant::now() + std::time::Duration::from_secs_f64(secs);
    while std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(50));
        cx.run_until_parked();
        let _ = cx.update_window(win, |_, window, cx| {
            window.refresh();
            let t = std::time::Instant::now();
            window.draw(cx).clear(cx);
            DRAWS.with(|d| d.borrow_mut().push(t.elapsed().as_secs_f64() * 1000.));
        });
    }
}

thread_local! {
    /// SHOT_TIME: how long each frame `live` drew took (ms), printed at the end
    static DRAWS: std::cell::RefCell<Vec<f64>> = const { std::cell::RefCell::new(vec![]) };
}

thread_local! {
    /// SHOT_LIVE's hub, for steps that act on its view.
    static LIVE_HUB: std::cell::RefCell<Option<gpui::Entity<crate::hub::Hub>>> = const { std::cell::RefCell::new(None) };
}

fn point(s: &str) -> Option<gpui::Point<gpui::Pixels>> {
    let (x, y) = s.split_once(',')?;
    Some(gpui::point(px(x.trim().parse().ok()?), px(y.trim().parse().ok()?)))
}

/// A left click at `at` (window coordinates), as the platform would deliver it: move, down, up.
fn click(cx: &mut gpui::HeadlessAppContext, win: gpui::AnyWindowHandle, at: gpui::Point<gpui::Pixels>) {
    use gpui::{Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput};
    let m = Modifiers::default();
    let _ = cx.update_window(win, |_, window, cx| {
        window.dispatch_event(PlatformInput::MouseMove(MouseMoveEvent { position: at, pressed_button: None, modifiers: m }), cx);
        window.dispatch_event(PlatformInput::MouseDown(MouseDownEvent { button: MouseButton::Left, position: at, modifiers: m, click_count: 1, first_mouse: false }), cx);
        window.dispatch_event(PlatformInput::MouseUp(MouseUpEvent { button: MouseButton::Left, position: at, modifiers: m, click_count: 1 }), cx);
    });
    cx.run_until_parked();
}

/// The left button dragged from `a` to `b` in a few moves, as a selection by mouse.
fn drag(cx: &mut gpui::HeadlessAppContext, win: gpui::AnyWindowHandle, a: gpui::Point<gpui::Pixels>, b: gpui::Point<gpui::Pixels>) {
    use gpui::{Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput};
    let m = Modifiers::default();
    let _ = cx.update_window(win, |_, window, cx| {
        window.dispatch_event(PlatformInput::MouseMove(MouseMoveEvent { position: a, pressed_button: None, modifiers: m }), cx);
        window.dispatch_event(PlatformInput::MouseDown(MouseDownEvent { button: MouseButton::Left, position: a, modifiers: m, click_count: 1, first_mouse: false }), cx);
    });
    cx.run_until_parked();
    for k in 1..=4 {
        let at = a + (b - a) * (k as f32 / 4.);
        let _ = cx.update_window(win, |_, window, cx| {
            window.dispatch_event(PlatformInput::MouseMove(MouseMoveEvent { position: at, pressed_button: Some(MouseButton::Left), modifiers: m }), cx);
        });
        cx.run_until_parked();
    }
    let _ = cx.update_window(win, |_, window, cx| {
        window.dispatch_event(PlatformInput::MouseUp(MouseUpEvent { button: MouseButton::Left, position: b, modifiers: m, click_count: 1 }), cx);
    });
    cx.run_until_parked();
}

/// A right click at `at`: move, down, up.
fn right_click(cx: &mut gpui::HeadlessAppContext, win: gpui::AnyWindowHandle, at: gpui::Point<gpui::Pixels>) {
    use gpui::{Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput};
    let m = Modifiers::default();
    let _ = cx.update_window(win, |_, window, cx| {
        window.dispatch_event(PlatformInput::MouseMove(MouseMoveEvent { position: at, pressed_button: None, modifiers: m }), cx);
        window.dispatch_event(PlatformInput::MouseDown(MouseDownEvent { button: MouseButton::Right, position: at, modifiers: m, click_count: 1, first_mouse: false }), cx);
        window.dispatch_event(PlatformInput::MouseUp(MouseUpEvent { button: MouseButton::Right, position: at, modifiers: m, click_count: 1 }), cx);
    });
    cx.run_until_parked();
}

/// `SHOT_SESSIONS=1`: the hub with three sessions of a service on "hp": the conversation's (selected), a running
/// one in a Rust project and one waiting for a permission answer in the home folder. `SHOT_MACHINES=1`: the
/// service is "mac-mini" and reaches "hp" (the first two sessions) and "desk" (down); the third is its own.
fn sessions_window(thread: Thread, api: ApiTrace, trace: Vec<TraceLine>, window: &mut gpui::Window, cx: &mut gpui::App) -> gpui::Entity<Root> {
    use crate::proto::{SessionInfo, Status};
    let now = crate::proto::now_ms();
    let info = |sid: &str, cwd: &str, title: &str, status, mins: u64| SessionInfo {
        sid: sid.into(),
        agent: vec!["hermes-acp".into()],
        cwd: cwd.into(),
        created: now - mins * 60_000,
        title: title.into(),
        status,
        name: "hermes-agent".into(),
        prompts: 1,
        last: now - mins * 30_000,
        ..Default::default()
    };
    let mut sessions = vec![
        info("a", "/home/datnt/Projects/btfix", "Fix bluetooth pairing on resume", Status::Running, 40),
        info("b", "/home/datnt/gp-creative", "", Status::Ready, 20),
        info("c", "/home/datnt", "Weekly push plan", Status::Waiting, 5),
    ];
    let machines = std::env::var_os("SHOT_MACHINES").is_some();
    if machines {
        for s in &mut sessions[..2] {
            (s.sid, s.machine) = (format!("hp/{}", s.sid), "hp".into());
        }
    }
    let on = |cwd: &str| if machines && cwd != "/home/datnt" { "hp".to_string() } else { String::new() };
    let folder = |cwd: &str, names: &[&str]| (on(cwd), cwd.to_string(), crate::icons::Folder::flat(cwd, "/home/datnt", names));
    let folders = vec![
        folder("/home/datnt/Projects/btfix", &["Cargo.toml", "src", ".git"]),
        folder("/home/datnt/gp-creative", &["pyproject.toml", ".git", "gpc.py"]),
        folder("/home/datnt", &["Desktop", "Projects"]),
    ];
    let selected = sessions[1].clone();
    let hub = cx.new(|cx| {
        let weak = cx.entity().downgrade();
        let view = cx.new(|cx| {
            let mut v = ChatView::new("hermes-agent".into(), "hp · ~/gp-creative".into(), thread, api, trace, Some((weak, selected)), window, cx);
            v.expand_for_shot();
            v
        });
        let selected_sid = if machines { "hp/b" } else { "b" };
        let mut hub = crate::hub::Hub::offline(if machines { "mac-mini" } else { "hp" }, sessions, folders, selected_sid, view.clone());
        let def = |id: &str, label: &str, cmd: &str| crate::proto::AgentDef { id: id.into(), label: label.into(), kind: id.into(), command: vec![cmd.into()] };
        hub.agents = vec![def("hermes", "Hermes", "/home/datnt/.local/bin/hermes-acp"), def("claude", "Claude Code", "/usr/bin/claude-agent-acp"), def("openclaw", "OpenClaw", "/home/datnt/.local/bin/openclaw")];
        if machines {
            use crate::proto::{Link, MachineInfo};
            // SHOT_DOWN: hp's link lost (its sessions read offline)
            let (state, why) = if std::env::var_os("SHOT_DOWN").is_some() { (Link::Down, "Timeout, server hp not responding.".to_string()) } else { (Link::Up, String::new()) };
            let hp = MachineInfo { name: "hp".into(), state, why, host: "hp".into(), version: crate::proto::VERSION, agents: vec![hub.agents[0].clone(), hub.agents[2].clone()], ..Default::default() };
            let desk = MachineInfo { name: "desk".into(), state: Link::Down, why: "connect to host desk port 22: No route to host".into(), ..Default::default() };
            hub.machines = vec![hp, desk];
        }
        if std::env::var_os("SHOT_HISTORY").is_some() {
            // made-up past sessions of two agents (nothing is deleted: the offline hub reaches no agent)
            let past = |id: &str, cwd: &str, title: &str, updated: &str| crate::acp::PastSession { id: id.into(), cwd: cwd.into(), title: title.into(), updated: updated.into() };
            let entry = |label: &str, id: &str, delete: bool, list: Vec<crate::acp::PastSession>| crate::hub::Past::listed(label, id, crate::proto::Caps { list: true, load: true, delete, ..Default::default() }, list);
            hub.past.insert(
                "hermes".into(),
                entry("Hermes", "hermes", true, vec![past("local-1", "/home/datnt/xfce", "Vẽ kiến trúc XFCE", "2026-12-19T09:00:00Z"), past("local-3", "/home/datnt/Projects/btfix", "Crawl Play reviews", "2026-12-10T09:00:00Z")]),
            );
            hub.past.insert("claude".into(), entry("Claude Code", "claude", true, vec![past("c-2", "/home/datnt", "Weekly push plan", "2026-12-18T09:00:00Z")]));
        }
        if let Ok(folder) = std::env::var("SHOT_NEW") {
            // the new-session dialog: Claude Code picked, the rows for what is typed
            let row = |path: &str, recent: bool| crate::proto::Suggestion { path: path.into(), recent };
            let rows = if folder.ends_with('/') {
                vec![row(&format!("{folder}agent-client"), false), row(&format!("{folder}claude-sessions"), false), row(&format!("{folder}tre-term"), false)]
            } else {
                vec![row("~/gp-creative", true), row("~/Projects/btfix", true), row("~/Projects", false)]
            };
            let (machine, agent) = if machines { ("hp", "openclaw") } else { ("", "claude") };
            hub.folder_rows = Some((machine.into(), folder.clone(), rows, !folder.contains("nope")));
            view.update(cx, |v, cx| v.show_new_for_shot(machine, agent, &folder, window, cx));
        }
        hub
    });
    cx.new(|cx| Root::new(hub, window, cx))
}

/// `SHOT_FONTS=1`: the interface and mono families at 400 / 500 / 700, one 60 px band each, to check the weight
/// really changes (GPUI on Linux draws a variable font at its default weight whatever is asked).
struct FontTest;

impl gpui::Render for FontTest {
    fn render(&mut self, _: &mut gpui::Window, cx: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
        use gpui::{FontWeight, ParentElement as _, Styled as _, div};
        let f = crate::style::fonts(cx).clone();
        let mut col = div().size_full().bg(gpui::white()).text_color(gpui::black()).text_size(px(22.));
        for fam in [f.ui.clone(), f.mono.clone()] {
            for w in [FontWeight::NORMAL, FontWeight::MEDIUM, FontWeight::BOLD] {
                col = col.child(
                    div().h(px(60.)).px(px(20.)).font_family(fam.clone()).font_weight(w).child(format!(
                        "{fam} {} Hamburgefonstiv 0123456789 sessions chat ⠋⠙⠹",
                        w.0 as u32
                    )),
                );
            }
        }
        // markdown in the chat's mono Medium: body, inline code, a highlighted and a plain code block
        col.child(
            div().px(px(20.)).font_family(f.mono.clone()).font_weight(FontWeight::MEDIUM).text_size(px(13.)).child(
                gpui_component::text::TextView::markdown(
                    "font-test-md",
                    "Body text with `inline_code` here.\n\n```python\nrow.setdefault(\"mine\", False)\n```\n\n```\nrow.setdefault(\"mine\", False)\n```",
                ),
            ),
        )
    }
}

fn replayed(text: &str) -> (Thread, ApiTrace, Vec<TraceLine>) {
    let mut thread = Thread::default();
    let mut api = ApiTrace::default();
    let mut trace = vec![];
    let mut asks = 0;
    for l in text.lines() {
        let mut f = l.splitn(3, '\t');
        let (Some(at), Some(dir), Some(line)) = (f.next(), f.next(), f.next()) else { continue };
        if dir == "api" {
            api.apply(line);
            continue;
        }
        let dir = match dir {
            "out" => Dir::Out,
            "in" => Dir::In,
            _ => Dir::Err,
        };
        trace.push(TraceLine { seq: trace.len() as u64 + 1, at: at.trim().trim_end_matches('s').parse().unwrap_or(0.0), dir, text: line.to_string() });
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        match (dir, v.get("method").and_then(|m| m.as_str())) {
            (Dir::In, Some("session/update")) => {
                if let Ok(n) = serde_json::from_value::<SessionNotification>(v["params"].clone()) {
                    thread.apply(n.update);
                }
            }
            (Dir::In, Some("session/request_permission")) => {
                if let Ok(r) = serde_json::from_value::<RequestPermissionRequest>(v["params"].clone()) {
                    asks += 1;
                    thread.ask(asks, &r);
                }
            }
            (Dir::Out, Some("session/prompt")) => {
                let text = v.pointer("/params/prompt/0/text").and_then(|t| t.as_str()).unwrap_or("").to_string();
                thread.push(Entry::User(text));
            }
            _ => {}
        }
    }
    (thread, api, trace)
}

fn made_up() -> Thread {
    use agent_client_protocol::v1::schema::{
        ContentBlock, ContentChunk, SessionUpdate, TextContent, ToolCall, ToolCallStatus, ToolCallUpdate, ToolCallUpdateFields,
        ToolKind,
    };
    let chunk = |s: &str| ContentChunk::new(ContentBlock::Text(TextContent::new(s)));
    let mut t = Thread::default();
    // a turn done before: its Done line, then the rule above the next prompt
    t.prompt("Is the scraper still up on the HP?".into(), 1_797_000_000_000);
    t.apply(SessionUpdate::AgentMessageChunk(chunk("Yes: gp-creative's web answers on `:8090`, last crawl at 08:30.")));
    t.end_turn(1_797_000_137_000, false);
    t.push(Entry::User("Run the tests of gp-creative and fix what fails.".into()));
    t.apply(SessionUpdate::AgentThoughtChunk(chunk("The user wants the tests run. I'll start with pytest -q in the project dir,\nthen read the failure.")));
    t.apply(SessionUpdate::ToolCall(
        ToolCall::new("t1", "Run pytest").kind(ToolKind::Execute).status(ToolCallStatus::Completed).raw_input(serde_json::json!({"command": "cd ~/gp-creative && pytest -q"})),
    ));
    t.apply(SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
        "t1",
        ToolCallUpdateFields::new().raw_output(serde_json::json!("....F...\nFAILED tests/test_digest.py::test_mine_flag - KeyError: 'mine'\n1 failed, 7 passed in 2.31s")),
    )));
    t.apply(SessionUpdate::ToolCall(
        ToolCall::new("t2", "Read gpc.py").kind(ToolKind::Read).status(ToolCallStatus::InProgress).raw_input(serde_json::json!({"path": "gpc.py", "offset": 1200, "limit": 80})),
    ));
    t.apply(SessionUpdate::AgentMessageChunk(chunk(
        "One test fails: `test_mine_flag` expects a **`mine`** key in each digest row.\n\n- `build_digest()` drops it when `my_apps` is empty\n- fix: default it to `False`\n\n```python\nfor row in rows:  # the digest's rows\n    row.setdefault(\"mine\", False)\n```",
    )));
    let ask = serde_json::json!({"sessionId": "s", "toolCall": {"toolCallId": "t3", "title": "Edit gpc.py (1 line)"},
        "options": [{"optionId": "allow", "name": "Allow once", "kind": "allow_once"}, {"optionId": "always", "name": "Always allow", "kind": "allow_always"}, {"optionId": "no", "name": "Reject", "kind": "reject_once"}]});
    if let Ok(r) = serde_json::from_value(ask) {
        t.ask(1, &r);
    }
    t.usage = Some((18_400, 128_000));
    t
}
