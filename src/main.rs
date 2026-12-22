//! agent-client: a small native chat client for ACP agents (Hermes first).
//!
//!   agent-client [--host HOST] [--agent ID] [--cwd DIR] [-- AGENT COMMAND...]   the chat window
//!       The sessions live in the agent service (`daemon.rs`) on this machine, not in the window: the window
//!       connects to it (starting it when none runs), lists its sessions and shows them live. The service also
//!       reaches the services of other machines (`machines.rs`) and passes their sessions on: `--host HOST` is
//!       one more for it to reach (`ssh -T HOST`, or its line in `machines.toml`), and the machine of new
//!       sessions. New sessions run the agent its service lists as ID (hermes, claude, openclaw: `agents.rs`), else
//!       AGENT COMMAND, else that service's first agent; `+` picks any machine and any of its agents. New
//!       sessions open in DIR (on HOST: its home, unless given). Opening the window starts none: it shows the
//!       most recent session, else a New session button.
//!       `-- ssh [opts] HOST CMD` (before v6 the window ran ssh itself) reads as `--host HOST -- CMD`, reached
//!       with `ssh [opts] HOST`.
//!   agent-client daemon                                       the agent service itself (started on demand)
//!   agent-client attach                                       stdio joined to this machine's service (what
//!                                                             another machine's service runs over ssh)
//!   agent-client --shot OUT.png [--replay TRACE]             (built with --features shot) the window rendered
//!       headless into a PNG, no window opens: a recorded --trace replayed, else a made-up conversation
//!   agent-client --probe PROMPT [--allow] [--trace FILE] [--cwd DIR] [-- AGENT COMMAND...]
//!       no window: sends one prompt, prints every event as it comes, the raw JSON-RPC lines to FILE;
//!       permission requests are cancelled unless --allow (then the first "allow once" option is taken);
//!       the session's model API trace lines go to FILE too (direction `api`)
//!   --no-api-trace: don't follow the model API trace that Hermes's api-trace plugin writes (hermes-plugin/)
//!
//! e.g. from the Mac, Hermes on the HP laptop: agent-client --host hp --agent hermes

mod acp;
mod agents;
mod api;
mod daemon;
mod folders;
mod guard;
mod hub;
mod icons;
mod log;
mod machines;
mod notify;
mod proto;
#[cfg(feature = "shot")]
mod shot;
mod find;
mod winstate;
mod style;
mod sysmon;
mod thread;
mod trajectory;
mod tray;
mod ui;

use std::io::Write;
use std::path::PathBuf;

use agent_client_protocol::v1::schema::PermissionOptionKind;

struct Args {
    agent: Vec<String>,
    /// `--agent ID`: one of the service's agents, for new sessions
    agent_id: String,
    /// `--host HOST`: the machine of new sessions
    host: String,
    cwd: PathBuf,
    /// `--cwd` was given
    cwd_given: bool,
    probe: Option<String>,
    allow: bool,
    trace: Option<PathBuf>,
    shot: Option<PathBuf>,
    replay: Option<PathBuf>,
    api_trace: bool,
}

fn args() -> Args {
    let mut a = Args {
        agent: vec![],
        agent_id: String::new(),
        host: String::new(),
        cwd_given: false,
        cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")),
        probe: None,
        allow: false,
        trace: None,
        shot: None,
        replay: None,
        api_trace: true,
    };
    let mut it = std::env::args().skip(1);
    while let Some(s) = it.next() {
        match s.as_str() {
            "--" => a.agent.extend(it.by_ref()),
            "--cwd" => {
                a.cwd = it.next().map(PathBuf::from).unwrap_or(a.cwd);
                a.cwd_given = true;
            }
            "--host" => a.host = it.next().unwrap_or_default(),
            "--agent" => a.agent_id = it.next().unwrap_or_default(),
            "--probe" => a.probe = it.next(),
            "--allow" => a.allow = true,
            "--trace" => a.trace = it.next().map(PathBuf::from),
            "--shot" => a.shot = it.next().map(PathBuf::from),
            "--replay" => a.replay = it.next().map(PathBuf::from),
            "--no-api-trace" => a.api_trace = false,
            other => {
                eprintln!("agent-client: unknown argument {other} (see the top of src/main.rs)");
                std::process::exit(2);
            }
        }
    }
    // a probe runs an agent itself; a window leaves the choice to the service
    if a.agent.is_empty() && a.probe.is_some() {
        a.agent = vec!["hermes-acp".into()];
    }
    a
}

fn main() {
    // started from a Claude session's shell: its agents (a Claude Code among them) must not run as its child
    agents::claude::drop_parent_markers();
    match std::env::args().nth(1).as_deref() {
        Some("daemon") => std::process::exit(daemon::run()),
        Some("attach") => std::process::exit(daemon::attach()),
        _ => {}
    }
    let a = args();
    if let Some(prompt) = a.probe.clone() {
        return probe(a, prompt);
    }
    if let Some(out) = a.shot.clone() {
        #[cfg(feature = "shot")]
        return shot::run(&out, a.replay.as_deref());
        #[cfg(not(feature = "shot"))]
        {
            eprintln!("agent-client: --shot {} needs a build with --features shot", out.display());
            std::process::exit(2);
        }
    }
    gui(a);
}

/// The app's icon (`assets/app-icon-512.png`, made by `scripts/app-icon.py`) in the Dock and the app switcher: a
/// bare binary has no bundle to take one from.
#[cfg(target_os = "macos")]
fn dock_icon() {
    use objc2::{AnyThread as _, MainThreadMarker};
    use objc2_app_kit::{NSApplication, NSImage};
    use objc2_foundation::NSData;
    const ICON: &[u8] = include_bytes!("../assets/app-icon-512.png");
    let Some(mtm) = MainThreadMarker::new() else { return };
    let data = NSData::with_bytes(ICON);
    if let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) {
        // SAFETY: on the main thread, with an image that lives as long as the app keeps it
        unsafe { NSApplication::sharedApplication(mtm).setApplicationIconImage(Some(&image)) };
    }
}

#[cfg(target_os = "macos")]
gpui::actions!(agent_client, [Quit]);

/// ⌘Q, in the app's menu: closing the window no longer quits on macOS (the menu bar icon keeps the app).
#[cfg(target_os = "macos")]
fn quit_key(cx: &mut gpui::App) {
    use gpui::{KeyBinding, Menu, MenuItem};
    cx.on_action(|_: &Quit, cx| cx.quit());
    cx.bind_keys([KeyBinding::new("cmd-q", Quit, None)]);
    cx.set_menus([Menu::new("Agent Client").items([MenuItem::action("Quit Agent Client", Quit)])]);
}

fn gui(a: Args) {
    use gpui::prelude::*;

    // `-- ssh [opts] HOST CMD`: the machine HOST, reached with that prefix, running CMD
    let (machine, command, agent) = match api::ssh_prefix(&a.agent) {
        Some(prefix) => (machines::window_machine(&api::host(&a.agent), &machines::own_name()), prefix.clone(), a.agent[prefix.len()..].to_vec()),
        None => (machines::window_machine(&a.host, &machines::own_name()), vec![], a.agent.clone()),
    };
    // on another machine, the home there unless a folder was given
    let cwd = if !machine.is_empty() && !a.cwd_given { "~".to_string() } else { a.cwd.display().to_string() };
    // one app per service: a second start asks the first to show its window and leaves
    if !tray::first_instance(&tray::dbus_name()) {
        return;
    }
    let app = gpui_platform::application();
    // macOS: the Dock icon clicked, or the app started again (`open -a`), while the window is closed to the menu
    // bar: the window again (an open window is only brought forward, by macOS)
    app.on_reopen(|_| tray::ask(tray::Ask::Show));
    app.run(move |cx| {
        #[cfg(target_os = "macos")]
        dock_icon();
        #[cfg(target_os = "macos")]
        quit_key(cx);
        gpui_component::init(cx);
        style::init(cx);
        notify::init();
        // gpui's default on Linux quits once the last window closes, before the handler below can keep the app
        // in the tray: quitting is that handler's call (or the tray menu's)
        cx.set_quit_mode(gpui::QuitMode::Explicit);
        // the hub outlives its window: closed to the tray, the window goes, the hub (its state and the
        // service connection) goes on, and a new window is made around it
        let agent_id = a.agent_id.clone();
        let hub = cx.new(|cx| {
            let mut h = hub::Hub::new(agent, machine, command, cwd, cx);
            h.agent_id = agent_id;
            h
        });
        tray::start();
        open_window(hub.clone(), cx).detach_and_log_err(cx);
        // with a tray (the menu bar's icon on macOS), closing the window ends only the window (the icon brings it
        // back); without one, the app quits as before
        cx.on_window_closed(|cx, _| {
            if !tray::can_hide() {
                cx.quit();
            }
        })
        .detach();
        // what the tray and the notifications ask of the app, while the window is open or closed. This runs on
        // the UI thread: it awaits the channel (never a blocking wait, or the event loop never gets the thread
        // back and no window is drawn), and every ask that came while a show was in flight counts once, so two
        // Show requests at once (a double tray click, a notification click and its Show) make one window
        cx.spawn(async move |cx| {
            while let Ok(first) = tray::rx().recv().await {
                let mut show = matches!(first, tray::Ask::Show);
                let mut quit = matches!(first, tray::Ask::Quit);
                while let Ok(a) = tray::rx().try_recv() {
                    show |= matches!(a, tray::Ask::Show);
                    quit |= matches!(a, tray::Ask::Quit);
                }
                if quit {
                    cx.update(|cx| cx.quit());
                    return;
                }
                if show {
                    // the window only exists in cx.windows() once the task ran: await it, so a Show right
                    // after this one can't open a second window
                    if let Some(task) = cx.update(|cx| show_window(&hub, cx))
                        && let Err(e) = task.await
                    {
                        eprintln!("agent-client: opening the window: {e}");
                    }
                    if let Some(sid) = notify::take_clicked() {
                        cx.update(|cx| hub.update(cx, |h, cx| h.select(&sid, cx)));
                    }
                }
            }
        })
        .detach();
        cx.activate(true);
    });
}

/// The window brought to the front, or made anew when it was closed to the tray. An open window that only
/// lacks the focus is not "no window": `active_window()` is None then, and asking it made a second window.
/// The task of making the window, when there is one: await it to be sure it exists.
fn show_window(hub: &gpui::Entity<hub::Hub>, cx: &mut gpui::App) -> Option<gpui::Task<anyhow::Result<gpui::WindowHandle<gpui_component::Root>>>> {
    use gpui::prelude::*;
    let task = match cx.windows().into_iter().next() {
        Some(w) => {
            let _ = w.update(cx, |_, window, _| window.activate_window());
            // tre only grants activation for a bar click (or a token it issued): a notification click or
            // a second start may leave the window behind. When it is still not active a moment later,
            // close it and make a new one — the new window comes to the front on its own.
            let hub = hub.clone();
            cx.spawn(async move |cx| {
                cx.background_executor().timer(std::time::Duration::from_secs(1)).await;
                let active = cx.update(|cx| w.update(cx, |_, window, _| window.is_window_active()).unwrap_or(false));
                // without a tray, closing the window quits the app (`on_window_closed`): leave it behind then.
                // tre's alone: macOS brings the window forward itself
                if cfg!(target_os = "linux") && !active && tray::can_hide() {
                    cx.update(|cx| {
                        let _ = w.update(cx, |_, window, _| window.remove_window());
                        open_window(hub, cx).detach_and_log_err(cx);
                    });
                }
            })
            .detach();
            None
        }
        None => Some(open_window(hub.clone(), cx)),
    };
    cx.activate(true);
    task
}

/// The chat window around the hub (new each time it is closed to the tray and shown again).
fn open_window(hub: gpui::Entity<hub::Hub>, cx: &mut gpui::App) -> gpui::Task<anyhow::Result<gpui::WindowHandle<gpui_component::Root>>> {
    use gpui::prelude::*;
    use gpui::{Bounds, TitlebarOptions, WindowBounds, WindowOptions, point, px, size};
    use gpui_component::Root;

    // where the window was left, when that is still on a display; else its size (or 1440×900) in the middle
    let kept = winstate::get();
    let wanted = if kept.w > 0. { size(px(kept.w), px(kept.h)) } else { size(px(1440.), px(900.)) };
    let at = Bounds { origin: point(px(kept.x), px(kept.y)), size: wanted };
    let shown = kept.w > 0. && cx.displays().iter().any(|d| d.bounds().intersects(&at));
    let bounds = if shown { at } else { Bounds::centered(None, wanted, cx) };
    let options = WindowOptions {
        window_bounds: Some(if kept.maximized { WindowBounds::Maximized(bounds) } else { WindowBounds::Windowed(bounds) }),
        // macOS: the traffic lights over the tree's header, as claude-sessions has them
        titlebar: Some(TitlebarOptions {
            title: Some("Agent client".into()),
            appears_transparent: true,
            traffic_light_position: Some(point(px(13.), px(13.))),
        }),
        window_min_size: Some(size(px(winstate::MIN_W), px(winstate::MIN_H))),
        // Linux: matches the desktop entry `scripts/install-linux.sh` writes, and with it the icon
        app_id: Some("agent-client".into()),
        ..Default::default()
    };
    cx.open_window(options, move |window, cx| {
        cx.new(|cx| {
            // the window's place and size kept as it moves (written once it rests)
            cx.observe_window_bounds(window, |_, window, _| {
                let (b, maximized) = match window.window_bounds() {
                    WindowBounds::Windowed(b) => (b, false),
                    WindowBounds::Maximized(b) => (b, true),
                    // full screen: kept as the window it was
                    WindowBounds::Fullscreen(b) => (b, false),
                };
                winstate::update(|s| {
                    (s.x, s.y, s.w, s.h) = (f32::from(b.origin.x), f32::from(b.origin.y), f32::from(b.size.width), f32::from(b.size.height));
                    s.maximized = maximized;
                });
            })
            .detach();
            Root::new(hub.clone(), window, cx)
        })
    })
}

/// One prompt without a window: every event printed as it arrives.
fn probe(a: Args, prompt: String) {
    let (ev_tx, ev_rx) = async_channel::unbounded();
    let (cmd_tx, cmd_rx) = async_channel::unbounded();
    acp::spawn(a.agent.clone(), agents::Kind::detect(&a.agent), a.cwd.clone(), None, a.api_trace, ev_tx, cmd_rx);
    let mut trace = a.trace.as_ref().map(|p| std::fs::File::create(p).expect("trace file"));
    let mut thread = thread::Thread::default();
    let mut api = api::ApiTrace::default();
    let t0 = std::time::Instant::now();
    let stamp = |t0: std::time::Instant| format!("{:6.2}s", t0.elapsed().as_secs_f32());
    while let Ok(ev) = ev_rx.recv_blocking() {
        match ev {
            acp::Event::Guarded(why) => println!("{} guard: {why}", stamp(t0)),
            acp::Event::Trace(dir, line) => {
                if let Some(f) = trace.as_mut() {
                    let d = match dir {
                        acp::Dir::Out => "out",
                        acp::Dir::In => "in",
                        acp::Dir::Err => "err",
                    };
                    let _ = writeln!(f, "{}\t{d}\t{line}", stamp(t0));
                }
            }
            acp::Event::Ready { agent, session, .. } => {
                println!("{} ready: {agent}, session {session}", stamp(t0));
                println!("{} > {prompt}", stamp(t0));
                thread.push(thread::Entry::User(prompt.clone()));
                let _ = cmd_tx.send_blocking(acp::Command::Prompt(prompt.clone()));
            }
            acp::Event::Update(u) => {
                let kind = format!("{u:?}").split('(').next().unwrap_or("").to_string();
                match thread.apply(u) {
                    Some(c) => println!("{} {kind:<18} #{} {}", stamp(t0), c.index, short(&thread.entries[c.index])),
                    None => println!("{} {kind}", stamp(t0)),
                }
            }
            acp::Event::Permission { id, request } => {
                let c = thread.ask(id, &request);
                println!("{} PERMISSION        #{} {}", stamp(t0), c.index, short(&thread.entries[c.index]));
                let pick = a
                    .allow
                    .then(|| request.options.iter().find(|o| o.kind == PermissionOptionKind::AllowOnce))
                    .flatten()
                    .map(|o| o.option_id.clone());
                println!("{}   answer: {}", stamp(t0), pick.as_ref().map_or("cancel".to_string(), |o| o.to_string()));
                let _ = cmd_tx.send_blocking(acp::Command::Permission(id, pick));
            }
            acp::Event::TurnEnded(why) => {
                println!("{} turn ended: {why}", stamp(t0));
                if let Some((used, size)) = thread.usage {
                    println!("{} context: {used} / {size} tokens", stamp(t0));
                }
                println!("\n--- final entries ---");
                for (i, e) in thread.entries.iter().enumerate() {
                    println!("#{i} {e:#?}");
                }
                // the trace's last lines (the turn's end) can come after the prompt's result
                let until = std::time::Instant::now() + std::time::Duration::from_secs(3);
                while std::time::Instant::now() < until {
                    match ev_rx.try_recv() {
                        Ok(acp::Event::Api(line)) => api_line(&mut trace, &mut api, stamp(t0), &line),
                        Ok(_) => {}
                        Err(_) => std::thread::sleep(std::time::Duration::from_millis(100)),
                    }
                }
                println!("api trace: {} calls", api.calls());
                break;
            }
            acp::Event::Closed(why) => {
                println!("{} connection closed: {why}", stamp(t0));
                std::process::exit(1);
            }
            acp::Event::Api(line) => api_line(&mut trace, &mut api, stamp(t0), &line),
            // logged by the service only
            acp::Event::ApiLive | acp::Event::Prompt(_) | acp::Event::Answered { .. } | acp::Event::Settings { .. } | acp::Event::Failed(_) | acp::Event::Past { .. } | acp::Event::Deleted { .. } => {}
        }
    }
}

/// A model API trace line in probe mode: written to the trace file, folded in, its kind printed.
fn api_line(trace: &mut Option<std::fs::File>, api: &mut api::ApiTrace, at: String, line: &str) {
    if let Some(f) = trace.as_mut() {
        let _ = writeln!(f, "{at}\tapi\t{line}");
    }
    api.apply(line);
    let v: serde_json::Value = serde_json::from_str(line).unwrap_or_default();
    println!("{at} api {:<10} {} ({} bytes)", api::str_of(&v, "ev"), api::str_of(&v, "req"), line.len());
}

fn short(e: &thread::Entry) -> String {
    let s = match e {
        thread::Entry::User(t) | thread::Entry::Agent(t) | thread::Entry::Thought(t) | thread::Entry::Notice(t) => t.clone(),
        thread::Entry::Tool(t) => format!("[{:?} {:?}] {} | in: {} | out: {}", t.kind, t.status, t.title, t.input, t.output),
        thread::Entry::Plan(p) => format!("plan: {} items", p.len()),
        thread::Entry::Done { took_ms, stopped, .. } => format!("turn {} after {took_ms} ms", if *stopped { "stopped" } else { "done" }),
        thread::Entry::Permission(p) => format!("{} {:?}", p.title, p.options.iter().map(|o| &o.1).collect::<Vec<_>>()),
    };
    let one: String = s.replace('\n', "⏎").chars().take(140).collect();
    one
}
