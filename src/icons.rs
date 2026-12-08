//! Papirus icons from the installed theme (Papirus-Dark first, the user's folder color included), chosen for
//! the session the way claude-sessions chooses them (its src/icons.rs), with the same rules: the project type
//! of its folder → the topic of its title (whole words, no diacritics needed) → a folder icon by location.
//! The rules are claude-sessions' ~/.config/claude-sessions/icons.toml when it exists (read, never written;
//! reloaded when saved), its defaults (`icons.toml` here) otherwise.
//!
//! The folder is looked at on the machine the agent runs on: listed through the agent's ssh when it is remote.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use gpui::{App, BorrowAppContext as _, RenderImage};
use serde::Deserialize;
use unicode_normalization::UnicodeNormalization as _;

const SIZES: [&str; 2] = ["64x64", "48x48"];
const DIRS: [&str; 6] = ["apps", "categories", "devices", "mimetypes", "places", "status"];
/// The SVG is drawn at this many pixels per unit, so a 64 px icon stays sharp on a 2x screen.
const SCALE: f32 = 2.0;
const DEFAULT_RULES: &str = include_str!("icons.toml");

#[derive(Deserialize, Clone, Default)]
struct Rules {
    #[serde(default)]
    project: Vec<ProjectRule>,
    #[serde(default)]
    topic: Vec<TopicRule>,
    #[serde(default)]
    place: Vec<PlaceRule>,
    #[serde(default)]
    home: String,
    #[serde(default)]
    git: String,
    #[serde(default)]
    default: String,
}

#[derive(Deserialize, Clone)]
struct ProjectRule {
    files: Vec<String>,
    icon: String,
}

#[derive(Deserialize, Clone)]
struct TopicRule {
    words: Vec<String>,
    icon: String,
}

#[derive(Deserialize, Clone)]
struct PlaceRule {
    #[serde(default)]
    prefix: Option<String>,
    #[serde(default)]
    contains: Option<String>,
    icon: String,
}

impl Rules {
    fn defaults() -> Self {
        toml::from_str(DEFAULT_RULES).expect("built-in icon rules parse")
    }

    /// The icon of the first topic with a word or phrase of the title (whole words, without diacritics).
    fn topic(&self, title: &str) -> Option<&str> {
        let words: Vec<String> = fold(title).split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(String::from).collect();
        let padded = format!(" {} ", words.join(" "));
        self.topic
            .iter()
            .find(|r| r.words.iter().any(|k| padded.contains(&format!(" {} ", fold(k).trim()))))
            .map(|r| r.icon.as_str())
    }

    /// (icon, is a project) for the session's folder.
    fn dir(&self, cwd: &str, dir: &Folder) -> (String, bool) {
        if let Some(r) = self.project.iter().find(|r| r.files.iter().any(|f| dir.entries.contains(f))) {
            return (r.icon.clone(), true);
        }
        let cwd = cwd.trim_end_matches('/');
        if !dir.home.is_empty() && cwd == dir.home {
            return (self.home.clone(), false);
        }
        if dir.entries.contains(".git") && !self.git.is_empty() {
            return (self.git.clone(), false);
        }
        let rel = if dir.home.is_empty() { cwd } else { cwd.strip_prefix(&dir.home).unwrap_or(cwd) }.trim_start_matches('/');
        let hit = self.place.iter().find(|r| {
            r.prefix.as_deref().is_some_and(|pre| rel == pre || rel.starts_with(&format!("{pre}/")))
                || r.contains.as_deref().is_some_and(|c| rel.contains(c))
        });
        (hit.map(|r| r.icon.clone()).unwrap_or_else(|| self.default.clone()), false)
    }
}

/// Lowercase without diacritics ("Nhịp tim" → "nhip tim"), as claude-sessions compares words.
fn fold(s: &str) -> String {
    s.nfd()
        .filter(|c| !('\u{0300}'..='\u{036f}').contains(c))
        .map(|c| if c == 'đ' || c == 'Đ' { 'd' } else { c })
        .collect::<String>()
        .to_lowercase()
}

/// What the rules look at: the home folder and the names in the session's folder, on the agent's machine.
#[derive(Clone, Default)]
pub struct Folder {
    pub home: String,
    pub entries: HashSet<String>,
}

impl Folder {
    /// Lists `cwd` here, or through the agent's ssh when it runs remotely. Blocking: call it off the UI
    /// thread. None when the listing failed (the rules then see an empty folder).
    pub fn list(agent: &[String], cwd: &str) -> Option<Folder> {
        let Some(prefix) = crate::api::ssh_prefix(agent) else {
            let home = std::env::var("HOME").unwrap_or_default();
            let entries = std::fs::read_dir(cwd).ok()?.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
            return Some(Folder { home, entries });
        };
        let quoted = format!("'{}'", cwd.replace('\'', r"'\''"));
        let script = format!("printf '%s\\n' \"$HOME\"; cd -- {quoted} 2>/dev/null && command ls -A");
        let out = std::process::Command::new(&prefix[0])
            .args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=10"])
            .args(&prefix[1..])
            .arg(script)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        let mut lines = text.lines();
        let home = lines.next()?.trim_end_matches('/').to_string();
        Some(Folder { home, entries: lines.map(String::from).collect() })
    }
}

pub struct Icons {
    themes: Vec<PathBuf>,
    rules: Rules,
    rules_mtime: Option<SystemTime>,
    checked: Option<Instant>,
    images: HashMap<String, Option<Arc<RenderImage>>>,
}

impl Icons {
    pub fn new() -> Self {
        let home = std::env::var("HOME").unwrap_or_default();
        let themes = [
            format!("{home}/.local/share/icons/Papirus-Dark"),
            format!("{home}/.local/share/icons/Papirus"),
            "/usr/share/icons/Papirus-Dark".into(),
            "/usr/share/icons/Papirus".into(),
        ]
        .into_iter()
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .collect();
        let mut me = Self { themes, rules: Rules::defaults(), rules_mtime: None, checked: None, images: HashMap::new() };
        me.reload_if_changed();
        me
    }

    /// Re-reads claude-sessions' icons.toml when it changed, at most every 2 s. A file that does not parse
    /// keeps the rules there were.
    pub fn reload_if_changed(&mut self) {
        if self.checked.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) {
            return;
        }
        self.checked = Some(Instant::now());
        let path = rules_path();
        let mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        if mtime == self.rules_mtime {
            return;
        }
        self.rules_mtime = mtime;
        self.rules = std::fs::read_to_string(&path).ok().and_then(|t| toml::from_str(&t).ok()).unwrap_or_else(Rules::defaults);
    }

    /// The session's icon by the rules, then its folder's, the default and a plain folder: the first that is
    /// installed.
    pub fn session(&mut self, cwd: &str, title: &str, dir: Option<&Folder>, cx: &App) -> Option<Arc<RenderImage>> {
        let empty = Folder::default();
        let dir = dir.unwrap_or(&empty);
        let (dir_icon, is_project) = self.rules.dir(cwd, dir);
        let topic = if is_project { None } else { self.rules.topic(title).map(String::from) };
        let default = self.rules.default.clone();
        [topic.unwrap_or_else(|| dir_icon.clone()), dir_icon, default, "folder".into()].iter().find_map(|n| self.image(n, cx))
    }

    /// A Papirus icon by name (the .svg file name without its extension), drawn once; None when not installed.
    pub fn image(&mut self, name: &str, cx: &App) -> Option<Arc<RenderImage>> {
        if name.is_empty() {
            return None;
        }
        if let Some(i) = self.images.get(name) {
            return i.clone();
        }
        let image = self.find(name).and_then(|p| std::fs::read(p).ok()).and_then(|b| cx.svg_renderer().render_single_frame(&b, SCALE).ok());
        self.images.insert(name.to_string(), image.clone());
        image
    }

    fn find(&self, name: &str) -> Option<PathBuf> {
        self.themes.iter().find_map(|t| SIZES.iter().find_map(|s| DIRS.iter().map(|d| t.join(s).join(d).join(format!("{name}.svg"))).find(|p| p.exists())))
    }
}

impl gpui::Global for Icons {}

/// A Papirus icon by name from the app's [`Icons`] (none before `style::init` installs them).
pub fn image(name: &str, cx: &mut App) -> Option<Arc<RenderImage>> {
    cx.has_global::<Icons>().then(|| cx.update_global::<Icons, _>(|icons, cx| icons.image(name, cx))).flatten()
}

/// The session's icon by the rules (re-read when claude-sessions' file changed).
pub fn session(cwd: &str, title: &str, folder: Option<&Folder>, cx: &mut App) -> Option<Arc<RenderImage>> {
    cx.has_global::<Icons>()
        .then(|| {
            cx.update_global::<Icons, _>(|icons, cx| {
                icons.reload_if_changed();
                icons.session(cwd, title, folder, cx)
            })
        })
        .flatten()
}

fn rules_path() -> PathBuf {
    let base = std::env::var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| Path::new(&std::env::var("HOME").unwrap_or_default()).join(".config"));
    base.join("claude-sessions/icons.toml")
}

#[cfg(test)]
mod tests {
    use super::{Folder, Rules};

    #[test]
    fn claude_sessions_rules_pick_the_icons() {
        let r = Rules::defaults();
        assert_eq!(r.topic("Nhịp tim realtime qua Bluetooth"), Some("bluetooth"));
        assert_eq!(r.topic("Hoàn thành"), None, "whole words only: thành is not anh");
        let dir = |home: &str, names: &[&str]| Folder { home: home.into(), entries: names.iter().map(|s| s.to_string()).collect() };
        assert_eq!(r.dir("/home/u/x", &dir("/home/u", &["Cargo.toml", ".git"])), ("rust".into(), true));
        assert_eq!(r.dir("/home/u/x", &dir("/home/u", &[".git"])), ("folder-git".into(), false));
        assert_eq!(r.dir("/home/u", &dir("/home/u", &[])), ("user-home".into(), false));
        assert_eq!(r.dir("/home/u/Desktop/y", &dir("/home/u", &[])), ("user-desktop".into(), false));
        assert_eq!(r.dir("/tmp/acp-probe", &dir("/home/u", &[])), ("folder".into(), false));
    }
}
