//! The tray icon: a StatusNotifierItem on Linux, an icon in the menu bar on macOS (NSStatusItem). As in Telegram
//! or Slack, closing the window keeps the app running while the icon shows — a click brings the window back, its
//! menu (right click) quits. The window can't be hidden on Wayland, so it is closed and made anew, on macOS too;
//! the hub (the app's state, `main.rs`) outlives it.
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
    #[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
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

/// The app's D-Bus name: one app per service here (the other machines come through it, `machines.rs`).
pub fn dbus_name() -> String {
    local_name(std::env::var("AGENT_CLIENT_DIR").ok().as_deref())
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
#[cfg(target_os = "macos")]
pub use mac::{can_hide, set_count, start};

/// How many sessions wait, beside the icon: the menu bar's on macOS (the StatusNotifierItem shows none).
#[cfg(not(target_os = "macos"))]
pub fn set_count(_n: usize) {}

/// No D-Bus name to hold here: macOS keeps one app per bundle itself (`open -a` reopens the running one, `main.rs`).
#[cfg(not(target_os = "linux"))]
mod other {
    #[cfg(not(target_os = "macos"))]
    pub fn start() {}
    #[cfg(not(target_os = "macos"))]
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
pub use other::{first_instance, release_name, retake_name};
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub use other::{can_hide, start};

#[cfg(target_os = "macos")]
mod mac {
    use super::{Ask, ask};
    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol};
    use objc2::{AnyThread as _, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
    use objc2_app_kit::{
        NSApplication, NSBitmapImageRep, NSCellImagePosition, NSEventMask, NSEventModifierFlags, NSEventType, NSImage, NSMenu, NSMenuItem,
        NSStatusBar, NSStatusItem, NSVariableStatusItemLength,
    };
    use objc2_foundation::{NSData, NSSize, NSString};
    use std::cell::{Cell, RefCell};

    define_class!(
        /// What the icon and its menu call (target and action, AppKit's way): asks of the app, as the Linux tray's.
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "AgentClientStatusTarget"]
        struct Target;

        unsafe impl NSObjectProtocol for Target {}

        impl Target {
            /// The icon clicked: the window; with the right button (or Control held) the menu.
            #[unsafe(method(clicked:))]
            fn clicked(&self, _sender: Option<&AnyObject>) {
                let mtm = self.mtm();
                let event = NSApplication::sharedApplication(mtm).currentEvent();
                let menu = event.is_some_and(|e| e.r#type() == NSEventType::RightMouseUp || e.modifierFlags().contains(NSEventModifierFlags::Control));
                if menu { pop_menu(mtm) } else { ask(Ask::Show) }
            }

            #[unsafe(method(show:))]
            fn show(&self, _sender: Option<&AnyObject>) {
                ask(Ask::Show);
            }

            #[unsafe(method(quit:))]
            fn quit(&self, _sender: Option<&AnyObject>) {
                ask(Ask::Quit);
            }
        }
    );

    /// The icon, its menu and their target, for as long as the app runs (all of it AppKit's, on the main thread).
    struct Shown {
        item: Retained<NSStatusItem>,
        menu: Retained<NSMenu>,
        _target: Retained<Target>,
    }

    thread_local! {
        static SHOWN: RefCell<Option<Shown>> = const { RefCell::new(None) };
        /// the menu is open: its click must not open it again
        static MENU_OPEN: Cell<bool> = const { Cell::new(false) };
    }

    /// The icon in the menu bar, from now on. On the main thread (the app's launch, `main.rs`).
    pub fn start() {
        let Some(mtm) = MainThreadMarker::new() else { return };
        let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        let Some(button) = item.button(mtm) else { return };
        let target: Retained<Target> = unsafe { msg_send![super(Target::alloc(mtm).set_ivars(())), init] };
        button.setImage(icon().as_deref());
        // the image alone (a title, even empty, widens the item): the count adds its title (`set_count`)
        button.setImagePosition(NSCellImagePosition::ImageOnly);
        button.setToolTip(Some(&NSString::from_str("Agent Client")));
        // SAFETY: the target is kept in SHOWN as long as the button lives, and answers `clicked:`
        unsafe {
            button.setTarget(Some(&target));
            button.setAction(Some(sel!(clicked:)));
        }
        button.sendActionOn(NSEventMask::LeftMouseUp | NSEventMask::RightMouseUp);
        let menu = NSMenu::new(mtm);
        menu.addItem(&entry("Show Agent Client", sel!(show:), "", &target, mtm));
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        menu.addItem(&entry("Quit Agent Client", sel!(quit:), "q", &target, mtm));
        SHOWN.set(Some(Shown { item, menu, _target: target }));
    }

    fn entry(title: &str, action: objc2::runtime::Sel, key: &str, target: &Target, mtm: MainThreadMarker) -> Retained<NSMenuItem> {
        // SAFETY: the action is one of Target's methods, and the target outlives the menu (both in SHOWN)
        unsafe {
            let item = NSMenuItem::initWithTitle_action_keyEquivalent(mtm.alloc(), &NSString::from_str(title), Some(action), &NSString::from_str(key));
            item.setTarget(Some(target));
            item
        }
    }

    /// The menu under the icon, as a click on an icon with a menu opens it (the icon highlighted meanwhile): the
    /// menu is the item's only for this click, so a left click goes on showing the window.
    fn pop_menu(mtm: MainThreadMarker) {
        if MENU_OPEN.get() {
            return;
        }
        // out of SHOWN before the menu runs: it tracks the mouse in a loop of its own, until it closes
        let Some((item, menu)) = SHOWN.with_borrow(|s| s.as_ref().map(|s| (s.item.clone(), s.menu.clone()))) else { return };
        let Some(button) = item.button(mtm) else { return };
        MENU_OPEN.set(true);
        item.setMenu(Some(&menu));
        // SAFETY: performClick: with a nil sender, on the item's own button
        let _: () = unsafe { msg_send![&*button, performClick: None::<&AnyObject>] };
        item.setMenu(None);
        MENU_OPEN.set(false);
    }

    /// `assets/menubar-icon*.png` (`scripts/app-icon.py`) as a template image: macOS draws it in the menu bar's
    /// colour, light or dark.
    fn icon() -> Option<Retained<NSImage>> {
        const PNGS: [&[u8]; 2] = [include_bytes!("../assets/menubar-icon.png"), include_bytes!("../assets/menubar-icon@2x.png")];
        let size = NSSize::new(18., 18.);
        let image = NSImage::initWithSize(NSImage::alloc(), size);
        for png in PNGS {
            let rep = NSBitmapImageRep::imageRepWithData(&NSData::with_bytes(png))?;
            rep.setSize(size);
            image.addRepresentation(&rep);
        }
        image.setTemplate(true);
        Some(image)
    }

    /// The icon is the way back to a closed window: while it shows, closing the window keeps the app.
    pub fn can_hide() -> bool {
        SHOWN.with_borrow(|s| s.as_ref().is_some_and(|s| s.item.isVisible()))
    }

    /// How many sessions wait, beside the icon (nothing for none), as on the Dock icon.
    pub fn set_count(n: usize) {
        let Some(mtm) = MainThreadMarker::new() else { return };
        let Some(button) = SHOWN.with_borrow(|s| s.as_ref().and_then(|s| s.item.button(mtm))) else { return };
        button.setTitle(&NSString::from_str(&if n > 0 { n.to_string() } else { String::new() }));
        button.setImagePosition(if n > 0 { NSCellImagePosition::ImageLeft } else { NSCellImagePosition::ImageOnly });
    }
}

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
}
