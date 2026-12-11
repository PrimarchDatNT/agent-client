//! The tray icon (StatusNotifierItem) on Linux: as in Telegram or Slack, closing the window keeps the app
//! running while a tray shows icons — the icon brings the window back, its menu quits. Wayland can't hide a
//! window, so it is closed and made anew; the hub (the app's state, `main.rs`) outlives it.
//!
//! Without a tray (no StatusNotifierHost on the session bus), closing the window quits as before
//! (`main.rs` asks `can_hide` in its window-closed handler).

use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// What the tray asks of the app.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Ask {
    Show,
    /// the tray's menu
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    Quit,
}

struct Asks {
    tx: Mutex<Sender<Ask>>,
    rx: Mutex<Receiver<Ask>>,
}

fn asks() -> &'static Asks {
    static ASKS: OnceLock<Asks> = OnceLock::new();
    ASKS.get_or_init(|| {
        let (tx, rx) = channel();
        Asks { tx: Mutex::new(tx), rx: Mutex::new(rx) }
    })
}

pub fn ask(a: Ask) {
    let _ = asks().tx.lock().unwrap_or_else(|e| e.into_inner()).send(a);
}

/// The next ask, waiting at most `d` (the window may be open or closed).
pub fn wait(d: Duration) -> Option<Ask> {
    asks().rx.lock().unwrap_or_else(|e| e.into_inner()).recv_timeout(d).ok()
}

#[cfg(target_os = "linux")]
pub use linux::{can_hide, start};

#[cfg(not(target_os = "linux"))]
mod other {
    pub fn start() {}
    pub fn can_hide() -> bool {
        false
    }
}
#[cfg(not(target_os = "linux"))]
pub use other::{can_hide, start};

#[cfg(target_os = "linux")]
mod linux {
    use super::{Ask, ask};
    use ksni::blocking::TrayMethods as _;
    use std::sync::OnceLock;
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

        /// the tray went away (the panel restarts): keep the item, it registers again when one is back
        fn watcher_offline(&self, _reason: ksni::OfflineReason) -> bool {
            true
        }
    }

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

    /// The tray icon, from now on (registers with the panel's tray whenever there is one).
    pub fn start() {
        for _ in 0..20 {
            match Icon.assume_sni_available(true).spawn() {
                Ok(h) => {
                    let _ = HANDLE.set(h);
                    return;
                }
                Err(e) => {
                    eprintln!("agent-client: tray icon: {e}");
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
    }

    /// Closing the window may only keep the app running while a tray shows icons: the icon is the way back.
    pub fn can_hide() -> bool {
        if HANDLE.get().is_none_or(|h| h.is_closed()) {
            return false;
        }
        let host = || -> zbus::Result<bool> {
            let c = session()?;
            let p = zbus::blocking::Proxy::new(c, "org.kde.StatusNotifierWatcher", "/StatusNotifierWatcher", "org.kde.StatusNotifierWatcher")?;
            p.get_property::<bool>("IsStatusNotifierHostRegistered")
        };
        host().unwrap_or(false)
    }

    fn session() -> zbus::Result<&'static zbus::blocking::Connection> {
        static CONN: OnceLock<zbus::blocking::Connection> = OnceLock::new();
        if let Some(c) = CONN.get() {
            return Ok(c);
        }
        let c = zbus::blocking::Connection::session()?;
        Ok(CONN.get_or_init(|| c))
    }
}
