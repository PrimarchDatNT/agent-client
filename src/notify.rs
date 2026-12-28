//! Desktop notifications: a session that starts waiting for a permission answer, or that finished a turn, pings
//! the user when the window is closed or not focused, naming the machine it runs on; clicking the notification
//! shows the window on that session, whichever machine it is on. Sent from the window app, never from the
//! service (the service may run on another machine). The app's icon carries how many sessions wait: the Dock
//! badge on macOS, the Unity launcher count on Linux (KDE's task manager and Dash to Dock show it).
//!
//! macOS: the app posts its own notifications (UserNotifications, claude-sessions' way), so they carry its name
//! and icon and a click comes back here; macOS asks once whether to allow them. Without a bundle (the bare
//! binary, `cargo run`) they go through osascript, and a click doesn't reach the app. Linux: notify-send with a
//! default action, which is what clicking the notification sends.
//!
//! `decide` is the whole "when to notify" rule, pure: it is what the unit tests pin down.

use std::collections::HashMap;
use std::sync::Mutex;

use crate::proto::{SessionInfo, Status};

/// What a session did that may be worth telling the user about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// a permission request waits for an answer
    Waiting,
    /// a turn ended (the session went back to ready)
    TurnEnded,
}

/// Whether the user should be told about a session's new status: only a change witnessed now (a replayed
/// list after a reconnect, or the first sight of a session, must not ping for what happened before), only
/// the statuses that matter, and only when the window is closed or not focused.
pub fn decide(prev: Option<Status>, now: Status, window_open: bool, window_focused: bool) -> Option<Kind> {
    if window_open && window_focused {
        return None;
    }
    let prev = prev?;
    if prev == now {
        return None;
    }
    match now {
        Status::Waiting => Some(Kind::Waiting),
        Status::Ready if prev == Status::Running || prev == Status::Waiting => Some(Kind::TurnEnded),
        _ => None,
    }
}

/// The status each session was last heard with. One whose machine's link drops reads closed until the link is back:
/// what it did meanwhile is told from the status before that.
#[derive(Default)]
pub struct Heard(HashMap<String, Status>);

impl Heard {
    /// What to tell of `list`, the sessions as they are now (`decide`).
    pub fn news<'a>(&mut self, list: &'a [SessionInfo], window_open: bool, window_focused: bool) -> Vec<(&'a SessionInfo, Kind)> {
        let news = list.iter().filter_map(|s| Some((s, decide(self.0.get(&s.sid).copied(), s.status, window_open, window_focused)?))).collect();
        self.0.retain(|sid, _| list.iter().any(|s| &s.sid == sid));
        self.0.extend(list.iter().filter(|s| s.status != Status::Closed).map(|s| (s.sid.clone(), s.status)));
        news
    }
}

/// How a session reads in a notification: its name, else its first prompt, else its folder.
pub fn describe(info: &SessionInfo) -> String {
    if !info.title.is_empty() {
        return info.title.clone();
    }
    if !info.first_prompt.is_empty() {
        return info.first_prompt.chars().take(120).collect();
    }
    info.cwd.clone()
}

/// session ids whose notification was clicked, for the app's loop in `main.rs`
static CLICKED: Mutex<Option<String>> = Mutex::new(None);

pub fn take_clicked() -> Option<String> {
    CLICKED.lock().unwrap_or_else(|e| e.into_inner()).take()
}

fn clicked(sid: String) {
    *CLICKED.lock().unwrap_or_else(|e| e.into_inner()) = Some(sid);
    crate::tray::ask(crate::tray::Ask::Show);
}

/// Once, as the window app starts (not the service, a probe or a screenshot: on macOS the first run asks for
/// permission).
pub fn init() {
    #[cfg(target_os = "macos")]
    mac::init();
}

/// The title of a session's notification: its agent and the machine it runs on ("Hermes on hp").
pub fn title(agent: &str, machine: &str) -> String {
    if machine.is_empty() { agent.to_string() } else { format!("{agent} on {machine}") }
}

/// A notification for session `sid`; clicking it asks the app to show the window on that session. A newer one
/// for the same session replaces it (macOS).
pub fn send(sid: String, title: String, body: String) {
    #[cfg(target_os = "macos")]
    if mac::send(&sid, &title, &body) {
        return;
    }
    // its own thread: notify-send waits for the click, and every child is waited for (no zombies)
    std::thread::spawn(move || {
        if cfg!(target_os = "macos") {
            // title and body as arguments, never inside the script text
            let script = ["-e", "on run argv", "-e", "display notification (item 2 of argv) with title (item 1 of argv)", "-e", "end run"];
            let _ = quiet("osascript").args(script).args([&title, &body]).status();
            return;
        }
        match notify_send(&title, &body) {
            Reply::Clicked => clicked(sid),
            // a notify-send without actions (libnotify before 0.7.10): just the notification
            Reply::Unsupported => {
                let _ = quiet("notify-send").args(NOTIFY_BASE).args(["--", &title, &body]).status();
            }
            Reply::Closed | Reply::Gone => {}
        }
    });
}

/// How many sessions wait for an answer, on the app's icon (and beside the menu bar's on macOS); 0 hides it. Called
/// when it changes, on the UI thread.
pub fn set_badge(n: usize) {
    crate::tray::set_count(n);
    #[cfg(target_os = "macos")]
    mac::set_badge(n);
    #[cfg(target_os = "linux")]
    linux::set_badge(n);
}

#[cfg(target_os = "linux")]
mod linux {
    use std::collections::HashMap;
    use std::sync::OnceLock;
    use zbus::zvariant::Value;

    /// com.canonical.Unity.LauncherEntry from a connection kept open: KDE drops the count when its sender leaves
    /// the bus, so a one-shot `gdbus emit` would clear it at once
    pub fn set_badge(n: usize) {
        static BUS: OnceLock<Option<zbus::blocking::Connection>> = OnceLock::new();
        let Some(bus) = BUS.get_or_init(|| zbus::blocking::Connection::session().ok()) else { return };
        let props: HashMap<&str, Value> = HashMap::from([("count", Value::I64(n as i64)), ("count-visible", Value::Bool(n > 0))]);
        let _ = bus.emit_signal(
            None::<&str>,
            "/com/canonical/unity/launcherentry/agent_client",
            "com.canonical.Unity.LauncherEntry",
            "Update",
            &("application://agent-client.desktop", props),
        );
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use block2::{DynBlock, RcBlock};
    use objc2::rc::Retained;
    use objc2::runtime::{Bool, NSObject, NSObjectProtocol, ProtocolObject};
    use objc2::{AllocAnyThread, MainThreadMarker, define_class, msg_send};
    use objc2_app_kit::NSApplication;
    use objc2_foundation::{NSBundle, NSError, NSString};
    use objc2_user_notifications::{
        UNAuthorizationOptions, UNMutableNotificationContent, UNNotification, UNNotificationPresentationOptions, UNNotificationRequest,
        UNNotificationResponse, UNUserNotificationCenter, UNUserNotificationCenterDelegate,
    };
    use std::sync::atomic::{AtomicBool, Ordering};

    /// the app runs from its bundle and posts notifications itself
    static OWN: AtomicBool = AtomicBool::new(false);

    define_class!(
        #[unsafe(super(NSObject))]
        #[name = "AgentClientNotificationDelegate"]
        struct Delegate;

        unsafe impl NSObjectProtocol for Delegate {}

        unsafe impl UNUserNotificationCenterDelegate for Delegate {
            /// shown while the app is in front too: `decide` already left out what the window shows
            #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
            fn will_present(
                &self,
                _center: &UNUserNotificationCenter,
                _notification: &UNNotification,
                done: &DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
            ) {
                done.call((UNNotificationPresentationOptions::Banner | UNNotificationPresentationOptions::List,));
            }

            /// clicked: macOS brings the app forward, the app shows the session
            #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
            fn did_receive(&self, _center: &UNUserNotificationCenter, response: &UNNotificationResponse, done: &DynBlock<dyn Fn()>) {
                let id = response.notification().request().identifier().to_string();
                if let Some(sid) = id.strip_prefix("session-") {
                    super::clicked(sid.to_string());
                }
                done.call(());
            }
        }
    );

    pub fn init() {
        // UNUserNotificationCenter throws (the app aborts) in a process without a bundle identifier
        if NSBundle::mainBundle().bundleIdentifier().is_none() {
            return;
        }
        let center = UNUserNotificationCenter::currentNotificationCenter();
        let delegate: Retained<Delegate> = unsafe { msg_send![super(Delegate::alloc().set_ivars(())), init] };
        center.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        // the center holds its delegate weakly: this one lives as long as the app
        std::mem::forget(delegate);
        center.requestAuthorizationWithOptions_completionHandler(UNAuthorizationOptions::Alert, &RcBlock::new(|_ok: Bool, _err: *mut NSError| {}));
        OWN.store(true, Ordering::Relaxed);
    }

    /// false when the app can't post its own (no bundle): the caller falls back to osascript
    pub fn send(sid: &str, title: &str, body: &str) -> bool {
        if !OWN.load(Ordering::Relaxed) {
            return false;
        }
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(title));
        content.setBody(&NSString::from_str(body));
        let id = NSString::from_str(&format!("session-{sid}"));
        let request = UNNotificationRequest::requestWithIdentifier_content_trigger(&id, &content, None);
        UNUserNotificationCenter::currentNotificationCenter().addNotificationRequest_withCompletionHandler(&request, None);
        true
    }

    pub fn set_badge(n: usize) {
        let Some(mtm) = MainThreadMarker::new() else { return };
        let label = (n > 0).then(|| NSString::from_str(&n.to_string()));
        NSApplication::sharedApplication(mtm).dockTile().setBadgeLabel(label.as_deref());
    }
}

/// How long a click on a notification still shows the window. notify-send -A waits for the click or the
/// close, and KDE keeps an expired notification in its history without closing it: with no deadline every
/// notification left a notify-send waiting for good.
const CLICK_WAIT: &str = "1h";

const NOTIFY_BASE: [&str; 6] = ["-a", "Agent client", "-i", "agent-client", "-h", "string:desktop-entry:agent-client"];

/// What became of a notification with a click action.
#[derive(Debug, PartialEq)]
enum Reply {
    Clicked,
    /// closed without a click
    Closed,
    /// `notify-send` failed at once: no actions there (or no `timeout`)
    Unsupported,
    /// still open at the deadline, or stopped by someone else: the notification is out, nothing more to do
    Gone,
}

/// Shows a notification and waits for its click, at most `wait` (`timeout`'s syntax).
fn notify_send(title: &str, body: &str) -> Reply {
    let started = std::time::Instant::now();
    // -A waits for the notification to close and prints the action that was invoked
    let out = quiet("timeout")
        .args([CLICK_WAIT, "notify-send"])
        .args(NOTIFY_BASE)
        .args(["-A", "default=Open", "--", title, body])
        .stdout(std::process::Stdio::piped())
        .output();
    match out {
        Ok(o) if o.status.success() => {
            if String::from_utf8_lossy(&o.stdout).lines().any(|l| l.trim() == "default") { Reply::Clicked } else { Reply::Closed }
        }
        // 124: `timeout` stopped it at the deadline
        Ok(o) if o.status.code() == Some(124) => Reply::Gone,
        // failing only later means it was showing: a second notification would repeat it
        _ if started.elapsed() < std::time::Duration::from_secs(10) => Reply::Unsupported,
        _ => Reply::Gone,
    }
}

fn quiet(program: &str) -> std::process::Command {
    let mut c = std::process::Command::new(program);
    c.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLOSED: (bool, bool) = (false, false);
    const UNFOCUSED: (bool, bool) = (true, false);
    const SHOWN: (bool, bool) = (true, true);

    #[test]
    fn waiting_pings_when_the_window_is_closed() {
        assert_eq!(decide(Some(Status::Running), Status::Waiting, CLOSED.0, CLOSED.1), Some(Kind::Waiting));
    }

    #[test]
    fn waiting_pings_when_the_window_is_not_focused() {
        assert_eq!(decide(Some(Status::Ready), Status::Waiting, UNFOCUSED.0, UNFOCUSED.1), Some(Kind::Waiting));
    }

    #[test]
    fn nothing_when_the_window_is_open_and_focused() {
        assert_eq!(decide(Some(Status::Running), Status::Waiting, SHOWN.0, SHOWN.1), None);
        assert_eq!(decide(Some(Status::Running), Status::Ready, SHOWN.0, SHOWN.1), None);
    }

    #[test]
    fn a_turn_ending_pings() {
        assert_eq!(decide(Some(Status::Running), Status::Ready, CLOSED.0, CLOSED.1), Some(Kind::TurnEnded));
        assert_eq!(decide(Some(Status::Waiting), Status::Ready, CLOSED.0, CLOSED.1), Some(Kind::TurnEnded));
    }

    #[test]
    fn a_replayed_status_does_not_ping() {
        // a reconnected window receives the list it already has: no new notification
        assert_eq!(decide(Some(Status::Waiting), Status::Waiting, CLOSED.0, CLOSED.1), None);
        assert_eq!(decide(Some(Status::Ready), Status::Ready, CLOSED.0, CLOSED.1), None);
    }

    #[test]
    fn a_session_seen_for_the_first_time_does_not_ping() {
        // the list after (re)connecting shows sessions as they are now, not as they changed
        assert_eq!(decide(None, Status::Waiting, CLOSED.0, CLOSED.1), None);
        assert_eq!(decide(None, Status::Ready, CLOSED.0, CLOSED.1), None);
    }

    /// The link to its machine drops (its sessions read closed) and comes back.
    #[test]
    fn a_lost_link_hides_no_turn_that_ended_and_repeats_nothing() {
        let list = |status| vec![SessionInfo { sid: "hp/1".into(), status, ..Default::default() }];
        let kinds = |statuses: &[Status]| {
            let mut heard = Heard::default();
            let told = |&s: &Status| heard.news(&list(s), CLOSED.0, CLOSED.1).into_iter().map(|(_, k)| k).collect::<Vec<_>>();
            statuses.iter().flat_map(told).collect::<Vec<_>>()
        };
        assert_eq!(kinds(&[Status::Running, Status::Closed, Status::Ready]), [Kind::TurnEnded]);
        assert_eq!(kinds(&[Status::Running, Status::Waiting, Status::Closed, Status::Waiting]), [Kind::Waiting]);
        assert_eq!(kinds(&[Status::Ready, Status::Closed, Status::Ready]), []);
        assert_eq!(kinds(&[Status::Closed, Status::Ready]), []);
    }

    #[test]
    fn other_transitions_do_not_ping() {
        assert_eq!(decide(Some(Status::Ready), Status::Running, CLOSED.0, CLOSED.1), None);
        assert_eq!(decide(Some(Status::Waiting), Status::Running, CLOSED.0, CLOSED.1), None);
        assert_eq!(decide(Some(Status::Running), Status::Closed, CLOSED.0, CLOSED.1), None);
    }
}
