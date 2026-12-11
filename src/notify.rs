//! Desktop notifications on Linux: a session that starts waiting for a permission answer, or that finished a
//! turn, pings the user when the window is closed or not focused; clicking the notification shows the window
//! on that session. Sent from the window app, never from the service (the service may run on another machine).
//!
//! `decide` is the whole "when to notify" rule, pure: it is what the unit tests pin down.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, OnceLock};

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

/// Whether the window is on screen, and whether it has the OS focus: kept by `main.rs`, read when a session
/// list arrives.
pub struct WindowState {
    pub open: AtomicBool,
    pub focused: AtomicBool,
}

pub fn window_state() -> &'static Arc<WindowState> {
    static STATE: OnceLock<Arc<WindowState>> = OnceLock::new();
    STATE.get_or_init(|| Arc::new(WindowState { open: AtomicBool::new(false), focused: AtomicBool::new(false) }))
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

/// A notification for session `sid`; clicking it asks the app to show the window on that session.
pub fn send(sid: String, body: String) {
    let title = "Agent client".to_string();
    // its own thread: notify-send waits for the click, and every child is waited for (no zombies)
    std::thread::spawn(move || match notify_send(&title, &body) {
        Reply::Clicked => clicked(sid),
        // a notify-send without actions (libnotify before 0.7.10): just the notification
        Reply::Unsupported => {
            let _ = quiet("notify-send").args(NOTIFY_BASE).args(["--", &title, &body]).status();
        }
        Reply::Closed | Reply::Gone => {}
    });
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

    #[test]
    fn other_transitions_do_not_ping() {
        assert_eq!(decide(Some(Status::Ready), Status::Running, CLOSED.0, CLOSED.1), None);
        assert_eq!(decide(Some(Status::Waiting), Status::Running, CLOSED.0, CLOSED.1), None);
        assert_eq!(decide(Some(Status::Running), Status::Closed, CLOSED.0, CLOSED.1), None);
    }
}
