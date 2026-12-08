//! `--shot OUT.png [--replay TRACE]`: the window rendered headless (GPUI's test-support renderer, no window
//! on screen) into a PNG. TRACE is a file `--probe --trace` wrote: its session updates and permission
//! requests are applied in order, its lines fill the traffic pane, its `api` lines the API pane. Without it,
//! a made-up conversation. Env: SHOT_ACP / SHOT_PLAIN pick the inspector (traffic / none), SHOT_RUNNING draws
//! a turn in progress (spinners), SHOT_FONTS draws the font-weight test instead of the window.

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
    let mut cx = gpui::HeadlessAppContext::with_platform(ts, std::sync::Arc::new(()), || gpui_platform::current_headless_renderer());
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
            let view = cx.new(|cx| {
                let mut v = ChatView::new("hermes-agent".into(), "hp · ~/gp-creative".into(), thread, api, trace, None, window, cx);
                // a Python project in git: the session's icon by claude-sessions' rules
                let entries = ["pyproject.toml", ".git", "gpc.py"].map(String::from).into_iter().collect();
                v.set_folder("/home/datnt/gp-creative", crate::icons::Folder { home: "/home/datnt".into(), entries });
                v.expand_for_shot();
                v
            });
            cx.new(|cx| Root::new(view, window, cx))
        })
        .expect("headless window");
    cx.run_until_parked();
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
        trace.push(TraceLine { at: at.trim().trim_end_matches('s').parse().unwrap_or(0.0), dir, text: line.to_string() });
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
        "One test fails: `test_mine_flag` expects a **`mine`** key in each digest row.\n\n- `build_digest()` drops it when `my_apps` is empty\n- fix: default it to `False`\n\n```python\nrow.setdefault(\"mine\", False)\n```",
    )));
    let ask = serde_json::json!({"sessionId": "s", "toolCall": {"toolCallId": "t3", "title": "Edit gpc.py (1 line)"},
        "options": [{"optionId": "allow", "name": "Allow once", "kind": "allow_once"}, {"optionId": "always", "name": "Always allow", "kind": "allow_always"}, {"optionId": "no", "name": "Reject", "kind": "reject_once"}]});
    if let Ok(r) = serde_json::from_value(ask) {
        t.ask(1, &r);
    }
    t.usage = Some((18_400, 128_000));
    t
}
