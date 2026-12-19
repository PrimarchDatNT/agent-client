//! Papirus icons from the installed theme (Papirus-Dark first, the user's folder color included), chosen for
//! the session the way claude-sessions chooses them (its src/icons.rs): every clue about the session is a
//! candidate with a strength, and the strongest installed one wins (`Icons::candidates`):
//!
//! | strength | clue |
//! |---|---|
//! | 80 | a [[topic]] rule on the title (whole words or phrases, no diacritics needed, camelCase split) |
//! | 75 | an installed app's name in the title ("KDE", "Slack"), no rule needed; common words never count (DENY) |
//! | 72 | the newest icon pinned in claude-sessions on a session of the same project (git root or project folder) |
//! | 70 / 68 | a [[topic]] rule / an app's name on the folder's name (~/StudioProjects/password-manager → password) |
//! | 60 | the project type: a [[project]] marker file in the folder or up to its git root |
//! | 50 / 40 | a general [[topic]] rule (`general = true`) on the title / on the folder's name |
//! | 20 | [[place]] rules, then the `home`, `git` and `default` keys |
//!
//! (claude-sessions' own 100, an icon pinned to the session, has no counterpart: Hermes sessions are not its.)
//! The rules are claude-sessions' ~/.config/claude-sessions/icons.toml when it exists (read, never written;
//! reloaded when saved, an error in it keeps the rules before and is shown in the status bar), its defaults
//! (`icons.toml` here) otherwise; its pins are ~/.local/state/claude-sessions/icon-pins.json and icon-pin-dirs.json.
//!
//! The folder is looked at on the machine the agent runs on: listed through the agent's ssh when it is remote.

use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use gpui::{App, BorrowAppContext as _, RenderImage};
use serde::Deserialize;
use unicode_normalization::UnicodeNormalization as _;

const SIZES: [&str; 2] = ["64x64", "48x48"];
const DIRS: [&str; 6] = ["apps", "categories", "devices", "mimetypes", "places", "status"];
/// The SVG is drawn at this many pixels per unit, so a 64 px icon stays sharp on a 2x screen.
const SCALE: f32 = 2.0;
const DEFAULT_RULES: &str = include_str!("icons.toml");
/// How many folders, the session's and those above it, are looked at for its git root.
const UP: usize = 6;

/// Installed icon names that are ordinary English words: a title or folder with one of them is not about that app
/// ("code", "zoom", "video"). Papirus apps named by a dictionary word (macOS /usr/share/dict/words), minus the ones
/// that do name what they show (camera, calendar, keyboard, password, slack, telegram, …).
const DENY: &str = "abe access ace administration agave agenda agent air albert alexandra alligator allusion amor anaconda \
anatine antidote app apport archipelago ark around artha assistant asunder athena athens atom atomic audience augur avocado \
babe background badland baloo baobab barony barrier basket bass bastion beaker beast becalm beholder bell besiege birdie \
bless blobby bluefish bomber bookworm boot browser bugdom builder bulky bum bumblebee burp butter cache cadence caffeine \
calf california cantata cantor caprine caption cardo catfish celeste cervisia cheese chinese chirp cider claudia \
clementine cockatrice code colon colors commix coypu cozy crawl crossover css cuckoo cumulus curlew cutter cuttlefish \
cyan date deluge designer desktop diffuse ding diodon display downline dusk eagle ease electrum element elixir empathy \
entangle eric eureka eversion evolution exodus exult factor feather fez fiji filter fish flare flash florence flow fluid \
folder foot football footnote forager foursquare freezer fuse gens gerbera giggle girl gish glade golly gourmet granule \
grass groove groovy hamster harmony helix helm heroic hon hook hourglass hub hydrogen hyper hyperspace icarus ice idea \
idle image indivisible infector inky insomnia insurgency itch jami jockey john johnny kadu keep keysmith kicker koala \
labyrinth lash launch lazarus libation limbo linguist links lite locale love lunacy lynx lyrebird maelstrom maple marble \
mat mate maxima maya meld memento memory mess methane metronome micro min minuet miro mist mnemosyne mog mono moonlight \
moonlighter morgen morpheus mosaic muck mutt natron network nighthawk nim nitrogen nocturn nootka notable notebook \
nuclear nutty octave octopi olivia olympus oolite orage orca outlast pac package palimpsest pan parley parole parsec \
peek pencil penguin peruse phototonic pia pinguin pinta pipal pithos pix plan plank plasma play pocket polo \
polychromatic polyphone portal portfolio porthole postal prey protege psi quanta quaternion quodlibet rare redirection \
redream relay remarkable repository resolve responder revelation revolt ricin rider riot satisfactory sauerbraten \
scenarist schism scratch selene sentinel servo shadow shredder shutter sigil simon singular slade sleep slingshot \
software soma sonata sound sparrow spectacle squeak stack stage stella step sticky strawberry stride studio style \
subsonic substance sunflower sweeper synapse synergy system tali tandem tar taxi tenacity terminator terminology \
terminus thingy thorium tibia ticktick tidal tilda tiled time timidity tinder tomahawk tomato tomboy toolbox tracker \
tranquil tremulous trine tusk twin twinkle ubiquity unknown unturned uplink vacuum variety video viking vocal webby \
weka whalebird wire wop worker xenia yad yed zeal ziggurat zoom";

/// Folder names that say nothing about what a folder holds.
const GENERIC_DIRS: [&str; 16] =
    ["desktop", "documents", "downloads", "projects", "studioprojects", "work", "temp", "tmp", "src", "repos", "code", "dev", "git", "github", "home", "users"];

#[derive(Deserialize, Clone, Default, Debug)]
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

#[derive(Deserialize, Clone, Debug)]
struct ProjectRule {
    files: Vec<String>,
    icon: String,
}

#[derive(Deserialize, Clone, Debug)]
struct TopicRule {
    words: Vec<String>,
    icon: String,
    /// a broad topic: loses to a project type and to a specific word in the folder's name
    #[serde(default)]
    general: bool,
}

#[derive(Deserialize, Clone, Debug)]
struct PlaceRule {
    #[serde(default)]
    prefix: Option<String>,
    #[serde(default)]
    contains: Option<String>,
    icon: String,
}

/// "TVRound11" → TV, Round, 11; "KOpsAll" → K, Ops, All; "WorkflowOptimize" → Workflow, Optimize.
fn parts(w: &str) -> Vec<&str> {
    let cs: Vec<(usize, char)> = w.char_indices().collect();
    let mut cuts = vec![0];
    for i in 1..cs.len() {
        let (p, c) = (cs[i - 1].1, cs[i].1);
        let next_lower = cs.get(i + 1).is_some_and(|(_, n)| n.is_lowercase());
        if (p.is_lowercase() && c.is_uppercase()) || (p.is_uppercase() && c.is_uppercase() && next_lower) || p.is_alphabetic() != c.is_alphabetic() {
            cuts.push(cs[i].0);
        }
    }
    cuts.push(w.len());
    cuts.windows(2).map(|x| &w[x[0]..x[1]]).collect()
}

/// Words of a text as written: split at anything not a letter or digit, a word made of parts ("TVRound11")
/// followed by its parts.
fn raw_words(text: &str) -> Vec<&str> {
    let mut out = vec![];
    for w in text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()) {
        out.push(w);
        let p = parts(w);
        if p.len() > 1 {
            out.extend(p);
        }
    }
    out
}

/// Words of a text for the rules: as raw_words, lower case, without diacritics.
fn words(text: &str) -> Vec<String> {
    raw_words(text).into_iter().map(fold).collect()
}

/// Lowercase without diacritics ("Nhịp tim" → "nhip tim"), as claude-sessions compares words.
fn fold(s: &str) -> String {
    s.nfd()
        .filter(|c| !('\u{0300}'..='\u{036f}').contains(c))
        .map(|c| if c == 'đ' || c == 'Đ' { 'd' } else { c })
        .collect::<String>()
        .to_lowercase()
}

impl Rules {
    fn defaults() -> Self {
        toml::from_str(DEFAULT_RULES).expect("built-in icon rules parse")
    }

    /// The first [[topic]] rule (specific or general ones) with a word or phrase among `words`: (icon, that word).
    fn topic_hit(&self, words: &[String], general: bool) -> Option<(&str, &str)> {
        let padded = format!(" {} ", words.join(" "));
        self.topic.iter().filter(|r| r.general == general).find_map(|r| {
            r.words.iter().find(|k| padded.contains(&format!(" {} ", fold(k).trim()))).map(|k| (r.icon.as_str(), k.as_str()))
        })
    }

    /// Icon from the title alone: a specific rule, else a general one.
    #[cfg(test)]
    fn topic(&self, title: &str) -> Option<&str> {
        let w = words(title);
        self.topic_hit(&w, false).or_else(|| self.topic_hit(&w, true)).map(|(i, _)| i)
    }

    /// The project type of the first folder of `chain` (the folder, then up to its git root) with a marker file
    /// ("*.ext": any name with that ending): (icon, the marker).
    fn project(&self, chain: &[(String, HashSet<String>)]) -> Option<(String, String)> {
        chain.iter().find_map(|(_, names)| {
            self.project.iter().find_map(|r| {
                r.files
                    .iter()
                    .find(|f| match f.strip_prefix('*') {
                        Some(ext) => names.iter().any(|n| n.ends_with(ext)),
                        None => names.contains(*f),
                    })
                    .map(|f| (r.icon.clone(), f.clone()))
            })
        })
    }

    /// The icon by where the folder is: [[place]] rules and the home / git / default keys.
    fn place(&self, cwd: &str, dir: &Folder) -> String {
        let cwd = cwd.trim_end_matches('/');
        if !dir.home.is_empty() && cwd == dir.home {
            return self.home.clone();
        }
        if dir.levels.first().is_some_and(|(_, names)| names.contains(".git")) && !self.git.is_empty() {
            return self.git.clone();
        }
        let rel = if dir.home.is_empty() { cwd } else { cwd.strip_prefix(&dir.home).unwrap_or(cwd) }.trim_start_matches('/');
        let hit = self.place.iter().find(|r| {
            r.prefix.as_deref().is_some_and(|pre| rel == pre || rel.starts_with(&format!("{pre}/")))
                || r.contains.as_deref().is_some_and(|c| rel.contains(c))
        });
        hit.map(|r| r.icon.clone()).unwrap_or_else(|| self.default.clone())
    }
}

/// What the rules look at, on the agent's machine: the home folder, and the session's folder with the ones above
/// it up to its git root (at most `UP`, never the home folder or above it), each with the names in it.
#[derive(Clone, Default, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Folder {
    pub home: String,
    /// (path, names in it), the session's folder first; none for the home folder itself
    pub levels: Vec<(String, HashSet<String>)>,
}

impl Folder {
    /// A folder seen alone (no folder above it looked at), for screenshots and tests.
    #[cfg_attr(not(any(test, feature = "shot")), allow(dead_code))]
    pub fn flat(cwd: &str, home: &str, names: &[&str]) -> Folder {
        let levels = if cwd == home { vec![] } else { vec![(cwd.to_string(), names.iter().map(|s| s.to_string()).collect())] };
        Folder { home: home.into(), levels }
    }

    /// Lists `cwd` and the folders above it here, or through the agent's ssh when it runs remotely. Blocking: call
    /// it off the UI thread. None when the listing failed (the rules then see an empty folder).
    pub fn list(agent: &[String], cwd: &str) -> Option<Folder> {
        let cwd = match cwd.trim_end_matches('/') {
            "" => "/",
            c => c,
        };
        let Some(prefix) = crate::api::ssh_prefix(agent) else {
            let home = std::env::var("HOME").unwrap_or_default();
            if !Path::new(cwd).is_dir() {
                return None;
            }
            let mut levels = vec![];
            let mut at = Some(Path::new(cwd));
            while let Some(d) = at {
                if levels.len() >= UP || d.as_os_str().to_string_lossy() == home || d.parent().is_none() {
                    break;
                }
                let Ok(rd) = std::fs::read_dir(d) else { break };
                let names: HashSet<String> = rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
                let git = names.contains(".git");
                levels.push((d.to_string_lossy().into_owned(), names));
                if git {
                    break;
                }
                at = d.parent();
            }
            return Some(Folder { home, levels });
        };
        let quote = |s: &str| format!("'{}'", s.replace('\'', r"'\''"));
        // POSIX sh whatever the login shell there is; a line starting with "//" is a folder (no name has a '/')
        let script = format!(
            "printf '%s\\n' \"$HOME\"; d={}; n=0; while [ \"$n\" -lt {UP} ] && [ \"$d\" != \"$HOME\" ] && [ \"$d\" != / ] && [ -d \"$d\" ]; do \
             printf '//%s\\n' \"$d\"; command ls -A -- \"$d\" 2>/dev/null; [ -e \"$d/.git\" ] && break; d=$(dirname -- \"$d\"); n=$((n+1)); done",
            quote(cwd)
        );
        let out = std::process::Command::new(&prefix[0])
            .args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=10"])
            .args(&prefix[1..])
            .arg(format!("sh -c {}", quote(&script)))
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        Self::parse_listing(&String::from_utf8_lossy(&out.stdout))
    }

    /// The remote listing: the home folder, then each folder as "//PATH" followed by its names.
    fn parse_listing(text: &str) -> Option<Folder> {
        let mut lines = text.lines();
        let home = lines.next()?.trim_end_matches('/').to_string();
        let mut levels: Vec<(String, HashSet<String>)> = vec![];
        for line in lines {
            match (line.strip_prefix("//"), levels.last_mut()) {
                (Some(path), _) => levels.push((path.to_string(), HashSet::new())),
                (None, Some((_, names))) if !line.is_empty() => {
                    names.insert(line.to_string());
                }
                _ => {}
            }
        }
        Some(Folder { home, levels })
    }
}

/// What a session's folder says.
#[derive(Debug, Default, PartialEq)]
struct DirInfo {
    /// the project the folder is in: its git root, else the folder when it has a marker file
    root: Option<String>,
    /// (icon, marker file) of its project type
    project: Option<(String, String)>,
    /// the names of the folder and up to two above it that say something (not ~/Desktop, work, src…), the folder's
    /// own first: a word in it beats one in a folder above
    names: Vec<String>,
}

impl DirInfo {
    fn new(rules: &Rules, cwd: &str, dir: &Folder) -> DirInfo {
        let cwd = cwd.trim_end_matches('/');
        let git_root = dir.levels.last().filter(|(_, names)| names.contains(".git")).map(|(p, _)| p.clone());
        // without a git root only the folder itself says what project it is
        let chain = if git_root.is_some() { &dir.levels[..] } else { &dir.levels[..dir.levels.len().min(1)] };
        let project = rules.project(chain);
        let root = git_root.or_else(|| project.as_ref().map(|_| cwd.to_string()));
        let rel = if dir.home.is_empty() { cwd } else { cwd.strip_prefix(&dir.home).unwrap_or(cwd) };
        let names = rel.split('/').rev().filter(|n| !n.is_empty() && !GENERIC_DIRS.contains(&fold(n).as_str())).take(3).map(String::from).collect();
        DirInfo { root, project, names }
    }
}

/// Where a session pinned in claude-sessions has its project (its icon-pin-dirs.json).
#[derive(Deserialize, Clone)]
struct PinDir {
    root: String,
    /// when it was pinned (unix seconds)
    #[serde(default)]
    at: u64,
}

pub struct Icons {
    themes: Vec<PathBuf>,
    rules: Rules,
    /// icons.toml's and the two pin files' times when last read
    stamps: Option<[Option<SystemTime>; 3]>,
    /// claude-sessions' pins: its session id → icon, and → where its project is
    pins: HashMap<String, String>,
    pin_dirs: HashMap<String, PinDir>,
    /// what is wrong in icons.toml while it is wrong (the rules before it are kept)
    error: Option<String>,
    images: HashMap<String, Option<Arc<RenderImage>>>,
    /// the icon picked per session folder and title (emptied when the rules or the pins change)
    picked: HashMap<String, String>,
    installed: HashMap<String, bool>,
    /// installed app and device icon names that are plain words: lower case → the name (for app names in titles)
    plain: OnceCell<HashMap<String, String>>,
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
        let mut me = Self {
            themes,
            rules: Rules::defaults(),
            stamps: None,
            pins: HashMap::new(),
            pin_dirs: HashMap::new(),
            error: None,
            images: HashMap::new(),
            picked: HashMap::new(),
            installed: HashMap::new(),
            plain: OnceCell::new(),
        };
        me.reload_if_changed();
        me
    }

    /// Reads claude-sessions' icons.toml and pins again when one of them changed (or went): true then. A rules
    /// file that does not parse keeps the rules there were and sets `error`; no file is the defaults.
    pub fn reload_if_changed(&mut self) -> bool {
        let (rules, state) = paths();
        let files = [rules.clone(), state.join("icon-pins.json"), state.join("icon-pin-dirs.json")];
        let stamps = files.clone().map(|f| std::fs::metadata(f).and_then(|m| m.modified()).ok());
        if self.stamps == Some(stamps) {
            return false;
        }
        let rules_changed = self.stamps.is_none_or(|s| s[0] != stamps[0]);
        self.stamps = Some(stamps);
        if rules_changed {
            match read_rules(std::fs::read_to_string(&rules)) {
                Ok(r) => {
                    self.rules = r;
                    self.error = None;
                }
                Err(e) => self.error = Some(e),
            }
        }
        let json = |f: &PathBuf| std::fs::read(f).ok();
        self.pins = json(&files[1]).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        self.pin_dirs = json(&files[2]).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        self.picked.clear();
        true
    }

    /// Every icon a session's clues point to, strongest first, one entry per icon: (icon, strength). Not yet
    /// filtered by what is installed.
    fn candidates(&self, cwd: &str, title: &str, dir: &Folder) -> Vec<(String, u8)> {
        let mut v: Vec<(String, u8)> = vec![];
        let mut add = |icon: &str, strength: u8| {
            if !icon.is_empty() {
                v.push((icon.to_string(), strength));
            }
        };
        let info = DirInfo::new(&self.rules, cwd, dir);
        let tw = words(title);
        let fw: Vec<Vec<String>> = info.names.iter().map(|n| words(n)).collect();
        if let Some((icon, _)) = self.rules.topic_hit(&tw, false) {
            add(icon, 80);
        }
        if let Some(icon) = self.app_name(title) {
            add(&icon, 75);
        }
        if let Some(icon) = info.root.as_deref().and_then(|root| self.learned(root)) {
            add(&icon, 72);
        }
        if let Some((icon, _)) = fw.iter().find_map(|w| self.rules.topic_hit(w, false)) {
            add(icon, 70);
        }
        if let Some(icon) = info.names.iter().find_map(|n| self.app_name(n)) {
            add(&icon, 68);
        }
        if let Some((icon, _)) = &info.project {
            add(icon, 60);
        }
        if let Some((icon, _)) = self.rules.topic_hit(&tw, true) {
            add(icon, 50);
        }
        if let Some((icon, _)) = fw.iter().find_map(|w| self.rules.topic_hit(w, true)) {
            add(icon, 40);
        }
        add(&self.rules.place(cwd, dir), 20);
        v.sort_by_key(|(_, strength)| std::cmp::Reverse(*strength));
        let mut seen = HashSet::new();
        v.retain(|(icon, _)| seen.insert(icon.clone()));
        v
    }

    /// The newest icon pinned in claude-sessions on a session of the project at `root`.
    fn learned(&self, root: &str) -> Option<String> {
        self.pin_dirs.iter().filter(|(_, d)| d.root == root).filter_map(|(k, d)| self.pins.get(k).map(|icon| (d.at, k, icon))).max().map(|(_, _, icon)| icon.clone())
    }

    /// An installed app whose name is a word of `text` as written (no diacritics, 3+ letters, not in DENY, not a
    /// word of a general rule: "Rust" in a game's title doesn't make it about Rust).
    fn app_name(&self, text: &str) -> Option<String> {
        let plain = self.plain.get_or_init(|| {
            let deny: HashSet<&str> = DENY.split_whitespace().collect();
            let mut names = vec![];
            for s in SIZES {
                for d in ["apps", "devices"] {
                    let Some(rd) = self.themes.first().and_then(|t| std::fs::read_dir(t.join(s).join(d)).ok()) else { continue };
                    names.extend(rd.flatten().filter_map(|e| e.file_name().to_string_lossy().strip_suffix(".svg").map(String::from)));
                }
            }
            names
                .into_iter()
                .filter(|n| n.len() >= 3 && n.bytes().all(|b| b.is_ascii_alphanumeric()) && !n.bytes().all(|b| b.is_ascii_digit()))
                .map(|n| (n.to_ascii_lowercase(), n))
                .filter(|(l, _)| !deny.contains(l.as_str()))
                .collect()
        });
        let general = |w: &str| self.rules.topic.iter().any(|r| r.general && r.words.iter().any(|k| fold(k) == w));
        raw_words(text).into_iter().filter(|w| w.is_ascii() && w.len() >= 3).find_map(|w| {
            let l = w.to_ascii_lowercase();
            plain.get(&l).filter(|_| !general(&l)).cloned()
        })
    }

    /// The session's icon: its strongest installed candidate, else a plain folder.
    pub fn session(&mut self, cwd: &str, title: &str, dir: Option<&Folder>, cx: &App) -> Option<Arc<RenderImage>> {
        let key = format!("{cwd}\u{1}{title}\u{1}{}", dir.is_some());
        let name = match self.picked.get(&key) {
            Some(n) => n.clone(),
            None => {
                let empty = Folder::default();
                let found = self.candidates(cwd, title, dir.unwrap_or(&empty)).into_iter().map(|(icon, _)| icon).find(|icon| self.is_installed(icon));
                let name = found.unwrap_or_else(|| "folder".into());
                self.picked.insert(key, name.clone());
                name
            }
        };
        self.image(&name, cx)
    }

    fn is_installed(&mut self, name: &str) -> bool {
        if let Some(&yes) = self.installed.get(name) {
            return yes;
        }
        let yes = self.find(name).is_some();
        self.installed.insert(name.to_string(), yes);
        yes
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

/// icons.toml's text as rules; no file is the defaults, an unreadable or wrong one an error saying why.
fn read_rules(text: std::io::Result<String>) -> Result<Rules, String> {
    match text {
        Ok(t) => toml::from_str(&t).map_err(|e| format!("icons.toml has an error, the rules before it stay: {}", e.message())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Rules::defaults()),
        Err(e) => Err(format!("icons.toml can't be read, the rules before it stay: {e}")),
    }
}

/// A Papirus icon by name from the app's [`Icons`] (none before `style::init` installs them).
pub fn image(name: &str, cx: &mut App) -> Option<Arc<RenderImage>> {
    cx.has_global::<Icons>().then(|| cx.update_global::<Icons, _>(|icons, cx| icons.image(name, cx))).flatten()
}

/// The session's icon by the rules.
pub fn session(cwd: &str, title: &str, folder: Option<&Folder>, cx: &mut App) -> Option<Arc<RenderImage>> {
    cx.has_global::<Icons>().then(|| cx.update_global::<Icons, _>(|icons, cx| icons.session(cwd, title, folder, cx))).flatten()
}

/// Reads claude-sessions' rules and pins again when they changed: true then (the windows are to be drawn again).
pub fn reload(cx: &mut App) -> bool {
    cx.has_global::<Icons>() && cx.update_global::<Icons, _>(|icons, _| icons.reload_if_changed())
}

/// What is wrong in icons.toml, while something is.
pub fn error(cx: &App) -> Option<String> {
    cx.try_global::<Icons>().and_then(|i| i.error.clone())
}

/// claude-sessions' icons.toml, and the folder of its state (the pins).
fn paths() -> (PathBuf, PathBuf) {
    let home = std::env::var("HOME").unwrap_or_default();
    let base = std::env::var("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|_| Path::new(&home).join(".config"));
    (base.join("claude-sessions/icons.toml"), Path::new(&home).join(".local/state/claude-sessions"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn topics_from_real_titles() {
        let r = Rules::defaults();
        assert_eq!(r.topic("Tệp PDF thử nghiệm ứng dụng"), Some("application-pdf"));
        assert_eq!(r.topic("Nhịp tim realtime qua Bluetooth"), Some("bluetooth"));
        assert_eq!(r.topic("Repo headroomlabs-ai/headroom"), Some("github"));
        assert_eq!(r.topic("Lỗi language server rust-analyzer"), Some("rust"));
        // "thành" must not match "anh" (image): whole words only
        assert_eq!(r.topic("Hoàn thành"), None);
        // specific beats general: GitHub is where it is, Docker is what it is about
        assert_eq!(r.topic("Docker-android trên GitHub"), Some("docker-desktop"));
        // camelCase and digits split: "TVRound11" reads as "tv round 11"
        assert_eq!(r.topic("TVRound11"), Some("freetuxtv"));
        assert_eq!(r.topic("Lịch thi BSKT cá nhân"), Some("calendar"));
        assert_eq!(r.topic("Vẽ kiến trúc XFCE"), None);
    }

    #[test]
    fn word_parts() {
        assert_eq!(parts("TVRound11"), ["TV", "Round", "11"]);
        assert_eq!(parts("KOpsAll"), ["K", "Ops", "All"]);
        assert_eq!(parts("macOS"), ["mac", "OS"]);
        assert_eq!(words("Kéo code về"), ["keo", "code", "ve"]);
    }

    fn icons() -> Icons {
        Icons {
            themes: vec![],
            rules: Rules::defaults(),
            stamps: None,
            pins: HashMap::new(),
            pin_dirs: HashMap::new(),
            error: None,
            images: HashMap::new(),
            picked: HashMap::new(),
            installed: HashMap::new(),
            plain: OnceCell::from(HashMap::new()),
        }
    }

    fn level(path: &str, names: &[&str]) -> (String, HashSet<String>) {
        (path.into(), names.iter().map(|s| s.to_string()).collect())
    }

    /// The strongest clue wins: a project type over the place, a specific word over a project type, a general
    /// word only over the place; a subfolder takes the project type of its git root.
    #[test]
    fn the_strongest_clue_wins() {
        let i = icons();
        let best = |cwd: &str, title: &str, dir: &Folder| i.candidates(cwd, title, dir)[0].0.clone();
        let repo = Folder { home: "/home/u".into(), levels: vec![level("/home/u/x/app/src", &["main.rs"]), level("/home/u/x/app", &["src"]), level("/home/u/x", &["Cargo.toml", ".git"])] };
        assert_eq!(best("/home/u/x/app/src", "", &repo), "rust", "the project type from the git root");
        assert_eq!(best("/home/u/x/app/src", "Rust and python", &repo), "rust", "a general word loses to the project");
        assert_eq!(best("/home/u/x/app/src", "Nhịp tim qua Bluetooth", &repo), "bluetooth", "a specific word wins");
        let git = Folder::flat("/home/u/x", "/home/u", &[".git"]);
        assert_eq!(best("/home/u/x", "", &git), "folder-git");
        assert_eq!(best("/home/u/x", "Push lên GitHub", &git), "github", "a general word beats the place");
        assert_eq!(best("/home/u", "", &Folder::flat("/home/u", "/home/u", &[])), "user-home");
        assert_eq!(best("/home/u/Desktop/y", "", &Folder::flat("/home/u/Desktop/y", "/home/u", &[])), "user-desktop");
        assert_eq!(best("/tmp/acp-probe", "", &Folder::flat("/tmp/acp-probe", "/home/u", &[])), "folder");
        // a word in the folder's name: ~/StudioProjects/password-manager
        let pm = Folder::flat("/home/u/StudioProjects/password-manager", "/home/u", &["settings.gradle.kts", ".git"]);
        assert_eq!(best("/home/u/StudioProjects/password-manager", "", &pm), "password");
        // no git: the folder itself is the project when it has a marker, "*.ext" included
        let info = DirInfo::new(&i.rules, "/home/u/y", &Folder::flat("/home/u/y", "/home/u", &["go.mod"]));
        assert_eq!((info.root.as_deref(), info.project), (Some("/home/u/y"), Some(("go".into(), "go.mod".into()))));
        assert_eq!(DirInfo::new(&i.rules, "/home/u/y", &Folder::flat("/home/u/y", "/home/u", &["notes.txt"])).root, None);
    }

    /// An icon pinned in claude-sessions on a session of the same project carries over, the newest pin first.
    #[test]
    fn claude_sessions_pins_carry_over_to_the_project() {
        let mut i = icons();
        let repo = Folder::flat("/home/u/tv", "/home/u", &[".git", "Cargo.toml"]);
        i.pins.insert("a".into(), "freetuxtv".into());
        i.pin_dirs.insert("a".into(), PinDir { root: "/home/u/tv".into(), at: 1 });
        i.pins.insert("b".into(), "tvmaxe".into());
        i.pin_dirs.insert("b".into(), PinDir { root: "/home/u/tv".into(), at: 2 });
        assert_eq!(i.candidates("/home/u/tv", "", &repo)[0], ("tvmaxe".into(), 72));
        assert_eq!(i.candidates("/home/u/tv", "Nhịp tim qua Bluetooth", &repo)[0].0, "bluetooth");
        assert_eq!(i.learned("/home/u/other"), None);
    }

    #[test]
    fn the_listing_from_the_agents_machine() {
        let f = Folder::parse_listing("/home/u\n///home/u/x/app\nsrc\nbuild.gradle\n///home/u/x\n.git\nREADME.md\n").unwrap();
        assert_eq!(f.home, "/home/u");
        assert_eq!(f.levels, vec![level("/home/u/x/app", &["src", "build.gradle"]), level("/home/u/x", &[".git", "README.md"])]);
        assert_eq!(Folder::parse_listing("/home/u/\n").unwrap(), Folder { home: "/home/u".into(), levels: vec![] });
        assert_eq!(Folder::parse_listing(""), None);
    }

    /// The same listing here: the folder up to its git root, never the home folder.
    #[test]
    fn the_listing_here_stops_at_the_git_root() {
        let base = std::env::temp_dir().join(format!("ac-icons-{}", std::process::id()));
        let sub = base.join("repo/app/src");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(base.join("repo/.git")).unwrap();
        let f = Folder::list(&[], &sub.to_string_lossy()).unwrap();
        let paths: Vec<&str> = f.levels.iter().map(|(p, _)| p.as_str()).collect();
        let s = |p: PathBuf| p.to_string_lossy().into_owned();
        assert_eq!(paths, [s(sub.clone()), s(base.join("repo/app")), s(base.join("repo"))]);
        assert!(f.levels[2].1.contains(".git"));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_wrong_rules_file_is_an_error_no_file_the_defaults() {
        assert!(read_rules(Ok("[[topic]]\nwords = [\"x\"]\nicon = \"y\"\n".into())).is_ok());
        assert!(read_rules(Ok("[[topic]\n".into())).unwrap_err().starts_with("icons.toml has an error"));
        assert!(read_rules(Err(std::io::ErrorKind::NotFound.into())).is_ok());
        assert!(read_rules(Err(std::io::ErrorKind::PermissionDenied.into())).is_err());
    }
}
