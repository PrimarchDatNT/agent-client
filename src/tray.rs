//! The tray icon (StatusNotifierItem) on Linux: as in Telegram or Slack, closing the window keeps the app
//! running while a tray shows icons — the icon brings the window back, its menu quits. Wayland can't hide a
//! window, so it is closed and made anew; the hub (the app's state, `main.rs`) outlives it.
//!
//! Without a tray (no StatusNotifierHost on the session bus), closing the window quits as before
//! (`main.rs` asks `can_hide` in its window-closed handler).

use std::sync::OnceLock;

use async_channel::{Receiver, Sender};

/// What the tray asks of the app.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Ask {
    Show,
    /// the tray's menu
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    Quit,
}

struct Asks {
    tx: Sender<Ask>,
    rx: Receiver<Ask>,
}

fn asks() -> &'static Asks {
    static ASKS: OnceLock<Asks> = OnceLock::new();
    ASKS.get_or_init(|| {
        let (tx, rx) = async_channel::unbounded();
        Asks { tx, rx }
    })
}

pub fn ask(a: Ask) {
    let _ = asks().tx.try_send(a);
}

/// The receiver the app's UI loop awaits (`main.rs`): it yields the UI thread between asks, and wakes only
/// when one comes.
pub fn rx() -> &'static Receiver<Ask> {
    &asks().rx
}

/// One D-Bus name per target — local is one, each ssh host is one — as D-Bus spells the last element: the
/// prefix (command, options and host) hashed, never a host name as given.
pub fn dbus_name(target: &crate::hub::Target) -> String {
    match target {
        crate::hub::Target::Local => local_name(std::env::var("AGENT_CLIENT_DIR").ok().as_deref()),
        // an element of a well-known name may not start with a digit: the bus refuses "…AgentClient.123"
        crate::hub::Target::Remote(prefix) => format!("io.github.AgentClient.h{:016x}", fnv1a(&prefix.join(" "))),
    }
}

/// The local target's name. One app per agent service: a service of its own (`AGENT_CLIENT_DIR`, as a test
/// run beside the user's app has) is an app of its own, with its own name, tray icon and windows.
fn local_name(service_dir: Option<&str>) -> String {
    match service_dir {
        Some(d) if !d.is_empty() => format!("io.github.AgentClient.d{:016x}", fnv1a(d)),
        _ => "io.github.AgentClient".to_string(),
    }
}

/// FNV-1a 64-bit: deterministic across builds and releases, unlike the standard library's hashers.
fn fnv1a(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

#[cfg(target_os = "linux")]
pub use linux::{can_hide, first_instance, release_name, retake_name, start};

#[cfg(not(target_os = "linux"))]
mod other {
    pub fn start() {}
    pub fn can_hide() -> bool {
        false
    }
    pub fn first_instance(_name: &str) -> bool {
        true
    }
    pub fn release_name() -> Option<String> {
        None
    }
    pub fn retake_name(_name: &str) -> bool {
        false
    }
}
#[cfg(not(target_os = "linux"))]
pub use other::{can_hide, first_instance, release_name, retake_name, start};

#[cfg(target_os = "linux")]
mod linux {
    use super::{Ask, ask};
    use ksni::blocking::TrayMethods as _;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Mutex, OnceLock};
    use std::time::Duration;
    struct Icon;

    impl ksni::Tray for Icon {
        fn id(&self) -> String {
            "agent-client".into()
        }

        fn title(&self) -> String {
            "Agent client".into()
        }

        fn icon_pixmap(&self) -> Vec<ksni::Icon> {
            static PIXMAPS: OnceLock<Vec<ksni::Icon>> = OnceLock::new();
            PIXMAPS.get_or_init(pixmaps).clone()
        }

        fn tool_tip(&self) -> ksni::ToolTip {
            ksni::ToolTip { title: "Agent client".into(), description: String::new(), ..Default::default() }
        }

        fn activate(&mut self, _x: i32, _y: i32) {
            ask(Ask::Show);
        }

        fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
            use ksni::menu::StandardItem;
            vec![
                StandardItem {
                    label: "Show agent client".into(),
                    activate: Box::new(|_: &mut Self| ask(Ask::Show)),
                    ..Default::default()
                }
                .into(),
                ksni::MenuItem::Separator,
                StandardItem {
                    label: "Quit".into(),
                    icon_name: "application-exit".into(),
                    activate: Box::new(|_: &mut Self| ask(Ask::Quit)),
                    ..Default::default()
                }
                .into(),
            ]
        }

        /// the tray went away (the panel restarts): keep the item, it registers again when one is back;
        /// meanwhile the app can't hide its window behind the tray
        fn watcher_offline(&self, _reason: ksni::OfflineReason) -> bool {
            HOST.store(false, Ordering::Relaxed);
            true
        }

        /// a StatusNotifierHost is registered: the tray shows icons, so closing the window may keep the
        /// app running
        fn watcher_online(&self) {
            HOST.store(true, Ordering::Relaxed);
        }
    }

    /// Whether a tray shows icons: read once when the icon starts (`start`), then kept by the watcher's
    /// callbacks. `can_hide` reads only this, because it runs on the UI thread.
    static HOST: AtomicBool = AtomicBool::new(false);

    /// The app icon at the sizes trays draw, ARGB32 in network order.
    fn pixmaps() -> Vec<ksni::Icon> {
        let Ok(img) = image::load_from_memory_with_format(include_bytes!("../assets/app-icon-128.png"), image::ImageFormat::Png)
        else {
            return vec![];
        };
        let img = img.to_rgba8();
        [22u32, 32, 48, 64]
            .iter()
            .map(|&n| {
                let px = image::imageops::resize(&img, n, n, image::imageops::FilterType::Lanczos3);
                let data = px.pixels().flat_map(|p| [p[3], p[0], p[1], p[2]]).collect();
                ksni::Icon { width: n as i32, height: n as i32, data }
            })
            .collect()
    }

    static HANDLE: OnceLock<ksni::blocking::Handle<Icon>> = OnceLock::new();

    /// The tray icon, from now on (registers with the panel's tray whenever there is one). On its own
    /// thread: spawning the item does blocking D-Bus, never on the UI thread.
    pub fn start() {
        std::thread::spawn(|| {
            for _ in 0..20 {
                match Icon.assume_sni_available(true).spawn() {
                    Ok(h) => {
                        // ksni calls watcher_online only after a watcher_offline, never at start: the tray
                        // that is there now is read once, here, off the UI thread
                        HOST.store(host_registered(), Ordering::Relaxed);
                        let _ = HANDLE.set(h);
                        return;
                    }
                    Err(e) => {
                        eprintln!("agent-client: tray icon: {e}");
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            }
        });
    }

    /// Whether a tray that shows icons (a StatusNotifierHost) is registered: one blocking D-Bus read, made
    /// on the tray's own thread.
    fn host_registered() -> bool {
        let read = || -> zbus::Result<bool> {
            let c = zbus::blocking::Connection::session()?;
            let p = zbus::blocking::Proxy::new(&c, "org.kde.StatusNotifierWatcher", "/StatusNotifierWatcher", "org.kde.StatusNotifierWatcher")?;
            p.get_property::<bool>("IsStatusNotifierHostRegistered")
        };
        read().unwrap_or(false)
    }

    /// Closing the window may only keep the app running while a tray shows icons: the icon is the way
    /// back. The answer is `HOST` (read at start, then kept by the watcher's callbacks), never a D-Bus
    /// call — this runs in the window-closed handler on the UI thread, where a hanging watcher would stall it.
    pub fn can_hide() -> bool {
        HANDLE.get().is_some_and(|h| !h.is_closed()) && HOST.load(Ordering::Relaxed)
    }

    const PATH: &str = "/io/github/AgentClient";
    /// the interface the Remote object serves (`#[zbus::interface]` below), whatever the D-Bus name of the
    /// target that owns it
    const IFACE: &str = "io.github.AgentClient";

    struct Remote;

    #[zbus::interface(name = "io.github.AgentClient")]
    impl Remote {
        /// Another start of the app: show this one's window instead.
        fn show(&self) {
            ask(Ask::Show);
        }
    }

    /// The connection that holds the app's D-Bus name and serves the Show method, and the name it holds.
    static CONN: OnceLock<zbus::blocking::Connection> = OnceLock::new();
    static HELD: Mutex<Option<String>> = Mutex::new(None);

    /// Takes the app's D-Bus name (one per target, see `dbus_name`). False when another app has it: it was
    /// asked to show its window, and this one should leave. Without a session bus there's no telling: true.
    pub fn first_instance(name: &str) -> bool {
        use zbus::fdo::{RequestNameFlags, RequestNameReply};
        // the object first, then the name: a Show sent right after can't be lost
        let conn = match zbus::blocking::connection::Builder::session().and_then(|b| b.serve_at(PATH, Remote)).and_then(|b| b.build()) {
            Ok(c) => CONN.get_or_init(|| c),
            Err(e) => {
                eprintln!("agent-client: no D-Bus session ({e}); not checking for another window");
                return true;
            }
        };
        for _ in 0..40 {
            let taken = match conn.request_name_with_flags(name, RequestNameFlags::DoNotQueue.into()) {
                Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => {
                    *HELD.lock().unwrap_or_else(|e| e.into_inner()) = Some(name.to_string());
                    return true;
                }
                Ok(_) | Err(zbus::Error::NameTaken) => true,
                Err(e) => {
                    eprintln!("agent-client: D-Bus name {name}: {e}; not checking for another window");
                    return true;
                }
            };
            if taken {
                match show_other(name) {
                    // shown, or alive but slow to answer: it's there
                    Some(true) | None => return false,
                    // the name is going away (the old process of a restart in place): once more
                    Some(false) => std::thread::sleep(Duration::from_millis(50)),
                }
            }
        }
        // held all along by something that doesn't answer: rather no window than the same sessions twice
        eprintln!("agent-client: {name} is held by another process that doesn't answer; leaving");
        false
    }

    /// The D-Bus name goes before a new process starts: a restart in place spawns the new build while this
    /// one still answers, and a new build that finds the name held asks to show and leaves — the app would
    /// be gone with the old one. The name is returned, so a failed start can take it back.
    pub fn release_name() -> Option<String> {
        let name = HELD.lock().unwrap_or_else(|e| e.into_inner()).take()?;
        let _ = CONN.get().and_then(|c| c.release_name(name.as_str()).ok());
        Some(name)
    }

    /// Takes the name again (after a failed restart).
    pub fn retake_name(name: &str) -> bool {
        use zbus::fdo::{RequestNameFlags, RequestNameReply};
        let Some(conn) = CONN.get() else { return false };
        match conn.request_name_with_flags(name, RequestNameFlags::DoNotQueue.into()) {
            Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => true,
            Ok(_) | Err(_) => false,
        }
    }

    /// Asks the app holding the name to show itself: Some(true) done, Some(false) nobody answers to the name,
    /// None no answer within 2 s.
    fn show_other(name: &str) -> Option<bool> {
        let (tx, rx) = std::sync::mpsc::channel();
        let name = name.to_string();
        std::thread::spawn(move || {
            let r = (|| -> zbus::Result<()> {
                let c = zbus::blocking::Connection::session()?;
                // the interface the object serves, never the name of its target: with ssh the name is
                // `io.github.AgentClient.h…` and passing it as the interface got UnknownInterface
                c.call_method(Some(name.as_str()), PATH, Some(IFACE), "Show", &())?;
                Ok(())
            })();
            if let Err(e) = &r {
                eprintln!("agent-client: asking the other window to show: {e}");
            }
            let _ = tx.send(r.is_ok());
        });
        rx.recv_timeout(Duration::from_secs(2)).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_target_has_the_plain_name() {
        assert_eq!(local_name(None), "io.github.AgentClient");
        assert_eq!(local_name(Some("")), "io.github.AgentClient");
    }

    #[test]
    fn a_service_of_its_own_is_an_app_of_its_own() {
        let a = local_name(Some("/tmp/test-a"));
        assert_ne!(a, local_name(None));
        assert_ne!(a, local_name(Some("/tmp/test-b")));
        assert_eq!(a, local_name(Some("/tmp/test-a")));
        #[cfg(target_os = "linux")]
        assert!(zbus::names::WellKnownName::try_from(a.as_str()).is_ok(), "{a}");
    }

    #[test]
    fn each_remote_target_has_its_own_name() {
        let a = dbus_name(&crate::hub::Target::Remote(vec!["ssh".into(), "hp".into()]));
        let b = dbus_name(&crate::hub::Target::Remote(vec!["ssh".into(), "mac".into()]));
        assert_ne!(a, b);
        assert_ne!(a, dbus_name(&crate::hub::Target::Local));
        // the same target, however written, takes the same name
        assert_eq!(a, dbus_name(&crate::hub::Target::Remote(vec!["ssh".into(), "hp".into()])));
    }

    #[test]
    fn remote_name_is_a_valid_dbus_element() {
        let n = dbus_name(&crate::hub::Target::Remote(vec!["ssh".into(), "-p".into(), "22".into(), "host".into()]));
        let last = n.rsplit('.').next().unwrap();
        assert!(last.starts_with(|c: char| c.is_ascii_alphabetic()), "{n}: an element may not start with a digit");
        assert!(last.chars().all(|c| c.is_ascii_alphanumeric()));
        #[cfg(target_os = "linux")]
        assert!(zbus::names::WellKnownName::try_from(n.as_str()).is_ok(), "{n}");
    }
}
