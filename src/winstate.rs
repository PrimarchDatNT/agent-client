//! The window's place, size and tree width, kept from one start to the next as claude-sessions keeps them:
//! `window.json` next to the sessions' logs (`~/Library/Application Support/agent-client`, `~/.local/state/
//! agent-client`). Written a moment after the last change (a drag moves the window many times a second), and
//! read once, when the app starts.

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(default)]
pub struct WinState {
    /// the window's place and size when not maximized (logical pixels)
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub maximized: bool,
    /// the tree's width
    pub tree: f32,
}

impl Default for WinState {
    fn default() -> Self {
        WinState { x: 0., y: 0., w: 0., h: 0., maximized: false, tree: TREE }
    }
}

/// the tree's width before any was chosen, and the range it can be dragged to (`ChatView::render`)
pub const TREE: f32 = 340.;
pub const TREE_MIN: f32 = 260.;
pub const TREE_MAX: f32 = 560.;

/// the smallest window (`main::open_window`)
pub const MIN_W: f32 = 760.;
pub const MIN_H: f32 = 480.;

/// the state as last read or changed, and when it last changed while not written yet
static STATE: Mutex<(Option<WinState>, Option<Instant>)> = Mutex::new((None, None));

fn path() -> PathBuf {
    crate::daemon::sessions_dir().parent().map(|p| p.join("window.json")).unwrap_or_else(|| PathBuf::from("window.json"))
}

/// What was kept, read once; the defaults when nothing (or nothing readable) was.
pub fn get() -> WinState {
    let kept = STATE.lock().unwrap_or_else(|e| e.into_inner()).0;
    if let Some(s) = kept {
        return s;
    }
    // read without the lock held; a change made meanwhile wins
    let read = std::fs::read_to_string(path()).ok().and_then(|t| parse(&t)).unwrap_or_default();
    *STATE.lock().unwrap_or_else(|e| e.into_inner()).0.get_or_insert(read)
}

/// A saved state as it can be used: a size the window can have, a tree width in its range.
pub fn parse(text: &str) -> Option<WinState> {
    let mut s: WinState = serde_json::from_str(text).ok()?;
    if !(s.w.is_finite() && s.h.is_finite() && s.x.is_finite() && s.y.is_finite()) || s.w < MIN_W || s.h < MIN_H {
        (s.w, s.h) = (0., 0.);
    }
    s.tree = if s.tree.is_finite() { s.tree.clamp(TREE_MIN, TREE_MAX) } else { TREE };
    Some(s)
}

/// Changes the state and writes it once it rests.
pub fn update(f: impl FnOnce(&mut WinState)) {
    let mut s = get();
    let before = s;
    f(&mut s);
    if s == before {
        return;
    }
    let writing = {
        let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
        let writing = g.1.is_some();
        *g = (Some(s), Some(Instant::now()));
        writing
    };
    if writing {
        return; // the writer already waiting takes this one too
    }
    std::thread::spawn(|| {
        loop {
            std::thread::sleep(Duration::from_millis(400));
            let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
            let Some(at) = g.1 else { return };
            if at.elapsed() < Duration::from_millis(600) {
                continue;
            }
            g.1 = None;
            let Some(s) = g.0 else { return };
            drop(g);
            write(&s);
            return;
        }
    });
}

fn write(s: &WinState) {
    let p = path();
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = p.with_extension("json.tmp");
    if std::fs::write(&tmp, serde_json::to_string_pretty(s).unwrap_or_default()).is_ok() {
        let _ = std::fs::rename(&tmp, &p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_kept_is_checked() {
        let s = parse(r#"{"x":40,"y":60,"w":1280,"h":820,"maximized":false,"tree":380}"#).unwrap();
        assert_eq!((s.x, s.y, s.w, s.h, s.tree), (40., 60., 1280., 820., 380.));
        // too small a window: none kept (the default size); a tree out of range: brought into it
        let s = parse(r#"{"w":300,"h":200,"tree":9000}"#).unwrap();
        assert_eq!((s.w, s.h, s.tree), (0., 0., TREE_MAX));
        // a field missing or added later
        let s = parse(r#"{"w":1000,"h":700,"later":1}"#).unwrap();
        assert_eq!((s.w, s.tree, s.maximized), (1000., TREE, false));
        assert!(parse("not json").is_none());
    }
}
