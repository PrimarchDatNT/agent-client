//! The look of claude-sessions (its src/theme.rs, the file manager's dark palette): the same colors, Google Sans
//! Medium for the interface and RobotoMono Nerd Font Medium for code, so the two apps look like one; the chat takes
//! the colors and size of the user's terminal (`TERM_*`), its background, text and font size those claude-sessions'
//! terminal draws with (`term_bg`, `term_fg`, `term_size`: its ~/.config/claude-sessions/terminal.toml, re-read when
//! it changes; an error in it keeps the look as it was and shows in the status bar, as claude-sessions' toast).
//!
//! On Linux GPUI loads every face at its default weight (cosmic-text `get_font(id, Weight::NORMAL)`), so the
//! variable Google Sans would draw Regular whatever weight is asked: there the static instances come first
//! ("Google Sans Static", e.g. ~/.local/share/fonts/google-sans-static/GoogleSansStatic-Medium.ttf).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::time::SystemTime;

use gpui::{App, Global, Hsla, SharedString, px, rgb};
use gpui_component::highlighter::HighlightTheme;
use gpui_component::{Theme, ThemeMode};

pub const BG_TITLE: u32 = 0x1b1b1c;
pub const BG_SIDE: u32 = 0x19191a;
#[allow(dead_code)]
pub const BG_MAIN: u32 = 0x1f1f20;
pub const BG_INPUT: u32 = 0x262628;
pub const BG_MENU: u32 = 0x252527;
pub const BORDER: u32 = 0x2c2c2e;
pub const BORDER_INPUT: u32 = 0x3a3a3d;
pub const FG: u32 = 0xd4d4d4;
pub const FG_STRONG: u32 = 0xf2f2f2;
pub const FG_MUTED: u32 = 0xa0a0a0;
pub const FG_DIM: u32 = 0x8c8c8c;
pub const HEADER: u32 = 0xb8b8b8;
pub const GUIDE: u32 = 0x56565c;
pub const SEL_OFF: u32 = 0x37373d;
pub const DANGER: u32 = 0xf28b82;
pub const ACCENT: u32 = 0x41c77c;
pub const WAIT: u32 = 0xe8b33c;
pub const WORK: u32 = 0x6aaef0;
/// A dialog's main action (Start, Continue) and a destructive one (Delete), filled, in white: the accent and
/// DANGER are too light for white text (2.2:1 on ACCENT), these hold it at 4.5:1 or more; a shade lighter on hover
pub const CTA: u32 = 0x1c874b;
pub const CTA_HOVER: u32 = 0x229a57;
pub const CTA_DANGER: u32 = 0xc0392b;
pub const CTA_DANGER_HOVER: u32 = 0xd2453a;
pub const CTA_TEXT: u32 = 0xffffff;
/// The chat as the user's terminal draws Claude Code: Ghostty's profile "Materia Manjaro" (~/.config/ghostty/config,
/// copied from Apple Terminal), its 16 colors and RobotoMono Nerd Font Propo Medium at 16. Claude Code's "Dark Green"
/// theme (dark-ansi) draws with the ANSI colors, so each role takes the ANSI color it has there. The background and
/// the text are claude-sessions' when it sets them ([`term_bg`], [`term_fg`]); these are Ghostty's, for without.
const TERM_BG_GHOSTTY: u32 = 0x282828;
/// white (7): text
const TERM_FG_GHOSTTY: u32 = 0xedf0f5;
/// Ghostty's font-size
const TERM_SIZE_GHOSTTY: f32 = 16.;
static TERM_BG_NOW: AtomicU32 = AtomicU32::new(TERM_BG_GHOSTTY);
static TERM_FG_NOW: AtomicU32 = AtomicU32::new(TERM_FG_GHOSTTY);
static TERM_SIZE_NOW: AtomicU32 = AtomicU32::new(TERM_SIZE_GHOSTTY.to_bits());

/// The chat's background: claude-sessions' terminal background, else Ghostty's.
pub fn term_bg() -> u32 {
    TERM_BG_NOW.load(Relaxed)
}

/// The chat's text: claude-sessions' terminal foreground, else Ghostty's white.
pub fn term_fg() -> u32 {
    TERM_FG_NOW.load(Relaxed)
}

/// How much smaller than the terminal's `font-size` the chat's text is: GPUI's text at Claude Sessions' size looked
/// too big beside its terminal (the user, 12-22: 17 → 16).
const CHAT_SMALLER: f32 = 1.;

/// The chat's font size: claude-sessions' terminal `font-size` (points, as Ghostty's; logical px), else Ghostty's,
/// less [`CHAT_SMALLER`].
pub fn term_size() -> f32 {
    (terminal_size() - CHAT_SMALLER).max(8.)
}

/// The terminal's `font-size` as read.
fn terminal_size() -> f32 {
    f32::from_bits(TERM_SIZE_NOW.load(Relaxed))
}

/// Zed's theme file of the user's "Frog Green" (~/.config/zed/themes/frog-green.json, copied as it is): the colors of
/// the chat's code blocks.
const FROG_GREEN_JSON: &str = include_str!("../assets/frog-green.json");

/// The colors of the chat's code blocks: the theme "Frog Green" of [`FROG_GREEN_JSON`] (its syntax colors and its
/// editor's background and text), else gpui-component's dark one.
pub fn code_theme() -> Arc<HighlightTheme> {
    #[derive(serde::Deserialize)]
    struct File {
        themes: Vec<serde_json::Value>,
    }
    let parsed = serde_json::from_str::<File>(FROG_GREEN_JSON).ok().and_then(|f| {
        let theme = f.themes.into_iter().find(|t| t["name"] == "Frog Green")?;
        serde_json::from_value::<HighlightTheme>(theme).ok()
    });
    parsed.map(Arc::new).unwrap_or_else(HighlightTheme::default_dark)
}

/// Code fences named so are highlighted as bash: gpui-component knows `sh` as bash, but not these, which agents write
/// too.
const SHELL_ALIASES: [&str; 4] = ["shell", "zsh", "console", "shellscript"];

/// Registers [`SHELL_ALIASES`] with the highlighter's languages.
pub fn register_shell_aliases() {
    let langs = gpui_component::highlighter::LanguageRegistry::singleton();
    if let Some(bash) = langs.language("bash") {
        for alias in SHELL_ALIASES {
            langs.register(alias, &bash);
        }
    }
}

/// The band under the user's prompt: the background lifted by 0x10 a channel (Ghostty's 0x282828 gave 0x383838).
pub fn term_band() -> u32 {
    lift(term_bg(), 0x10)
}

fn lift(hex: u32, by: u32) -> u32 {
    [16, 8, 0].iter().fold(0, |acc, shift| acc | ((((hex >> shift) & 0xff) + by).min(0xff) << shift))
}

/// "#RRGGBB" or "#RRGGBBAA" (the alpha ignored, as claude-sessions does).
fn parse_hex(s: &str) -> Option<u32> {
    let h = s.trim().strip_prefix('#')?;
    if (h.len() != 6 && h.len() != 8) || !h.is_ascii() {
        return None;
    }
    u32::from_str_radix(&h[..6], 16).ok()
}

/// What the chat takes from the terminal: background, text, font size.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Look {
    bg: u32,
    fg: u32,
    size: f32,
}

const GHOSTTY: Look = Look { bg: TERM_BG_GHOSTTY, fg: TERM_FG_GHOSTTY, size: TERM_SIZE_GHOSTTY };

/// The terminal's look from claude-sessions' terminal.toml text, as its term::own_look reads it: a key that is not
/// there is Ghostty's; a file that does not parse, an unknown key, a color that is not "#RRGGBB" or a size not from
/// 6 to 72 is an error saying why (the look in use stays).
fn terminal_look(text: &str) -> Result<Look, String> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct File {
        background: Option<String>,
        foreground: Option<String>,
        #[serde(rename = "font-size")]
        font_size: Option<f32>,
    }
    let f: File = toml::from_str(text).map_err(|e| e.message().trim().to_string())?;
    if let Some(size) = f.font_size.filter(|s| !(6.0..=72.0).contains(s)) {
        return Err(format!("font-size = {size} isn't a size from 6 to 72"));
    }
    let color = |key: &str, v: Option<String>, default: u32| match v {
        None => Ok(default),
        Some(s) => parse_hex(&s).ok_or_else(|| format!("{key} = \"{s}\" isn't a #RRGGBB color")),
    };
    Ok(Look {
        bg: color("background", f.background, TERM_BG_GHOSTTY)?,
        fg: color("foreground", f.foreground, TERM_FG_GHOSTTY)?,
        size: f.font_size.unwrap_or(TERM_SIZE_GHOSTTY),
    })
}

fn terminal_path() -> PathBuf {
    let base = std::env::var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| Path::new(&std::env::var("HOME").unwrap_or_default()).join(".config"));
    base.join("claude-sessions/terminal.toml")
}

/// When claude-sessions' terminal.toml was last read, and what is wrong in it while something is.
#[derive(Default)]
struct TerminalFile {
    read: bool,
    mtime: Option<SystemTime>,
    error: Option<String>,
}

impl Global for TerminalFile {}

/// Reads claude-sessions' terminal.toml again when it changed (read, never written; no file: Ghostty's look) and
/// puts its background into the theme; true when the chat's look or the error about the file changed.
pub fn reload_terminal(cx: &mut App) -> bool {
    let path = terminal_path();
    let mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
    let seen = cx.default_global::<TerminalFile>();
    if seen.read && seen.mtime == mtime {
        return false;
    }
    seen.read = true;
    seen.mtime = mtime;
    // gone: Ghostty's look; there but unreadable (not UTF-8, no permission): an error like a bad value
    let look = match std::fs::read_to_string(&path) {
        Ok(text) => terminal_look(&text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(GHOSTTY),
        Err(e) => Err(e.to_string()),
    };
    let error = look.as_ref().err().map(|e| format!("terminal.toml: {e} (the chat's look stays as it was)"));
    let error_changed = std::mem::replace(&mut seen.error, error) != seen.error;
    let Ok(look) = look else { return error_changed };
    if look == (Look { bg: term_bg(), fg: term_fg(), size: terminal_size() }) {
        return error_changed;
    }
    TERM_BG_NOW.store(look.bg, Relaxed);
    TERM_FG_NOW.store(look.fg, Relaxed);
    TERM_SIZE_NOW.store(look.size.to_bits(), Relaxed);
    if cx.has_global::<Theme>() {
        let t = Theme::global_mut(cx);
        t.colors.background = c(look.bg);
        t.colors.primary_foreground = c(look.bg);
        Theme::sync_base(cx);
    }
    true
}

/// What is wrong in claude-sessions' terminal.toml, while something is.
pub fn terminal_error(cx: &App) -> Option<String> {
    cx.try_global::<TerminalFile>().and_then(|t| t.error.clone())
}

/// bright white (15): the user's prompt, tool names
pub const TERM_BRIGHT: u32 = 0xfbfcfc;
/// bright black (8): secondary text, tool results
pub const TERM_DIM: u32 = 0x7f8c8d;
/// green (2 and 10, and blue 4 and 12 in this profile): success, inline code, and what is still going on (the
/// spinners, "Working…", "Running…")
pub const TERM_GREEN: u32 = 0x41c77c;
/// bright red (9): errors
pub const TERM_RED: u32 = 0xe7564b;
/// bright yellow (11): waiting, warnings
pub const TERM_YELLOW: u32 = 0xf99948;
/// the selection's background
pub const TERM_SEL: u32 = 0x7f8c8d;
/// tool runs in the trajectory
pub const TOOL_OK: u32 = 0x3fb27f;
/// the user's records in the trajectory
pub const USER_FG: u32 = 0xc39af2;

pub fn c(hex: u32) -> Hsla {
    rgb(hex).into()
}

pub fn ca(hex: u32, alpha: f32) -> Hsla {
    let mut h = c(hex);
    h.a = alpha;
    h
}

/// The two families in use: claude-sessions' when installed, else the system's.
#[derive(Clone)]
pub struct Fonts {
    pub ui: SharedString,
    pub mono: SharedString,
}

impl Global for Fonts {}

pub fn fonts(cx: &App) -> Fonts {
    cx.global::<Fonts>().clone()
}

/// Picks the fonts and puts the palette into gpui-component's theme (its text inputs and markdown use it).
pub fn init(cx: &mut App) {
    let names = cx.text_system().all_font_names();
    let pick = |wanted: &[&str]| -> SharedString {
        wanted.iter().find(|w| names.iter().any(|n| n == *w)).map(|w| SharedString::from(w.to_string())).unwrap_or_else(|| wanted.last().unwrap().to_string().into())
    };
    let fonts = if cfg!(target_os = "macos") {
        Fonts { ui: pick(&["Google Sans", ".SystemUIFont"]), mono: pick(&["RobotoMono Nerd Font Propo", "RobotoMono Nerd Font", "SF Mono", "Menlo"]) }
    } else {
        Fonts {
            ui: pick(&["Google Sans Static", "Google Sans", "Noto Sans", "DejaVu Sans"]),
            mono: pick(&["RobotoMono Nerd Font Propo", "RobotoMono Nerd Font", "DejaVu Sans Mono", "monospace"]),
        }
    };
    reload_terminal(cx);
    Theme::change(ThemeMode::Dark, None, cx);
    let t = Theme::global_mut(cx);
    t.font_family = fonts.ui.clone();
    t.font_size = px(13.5);
    t.mono_font_family = fonts.mono.clone();
    t.mono_font_size = px(13.);
    t.radius = px(6.);
    t.radius_lg = px(8.);
    t.shadow = false;
    let colors = &mut t.colors;
    colors.background = c(term_bg());
    colors.foreground = c(FG);
    colors.border = c(BORDER);
    colors.input = c(BORDER_INPUT);
    colors.ring = ca(ACCENT, 0.6);
    colors.caret = c(FG_STRONG);
    colors.selection = ca(TERM_SEL, 0.6);
    colors.muted = c(BG_INPUT);
    colors.muted_foreground = c(FG_DIM);
    colors.secondary = c(BG_INPUT);
    colors.secondary_hover = c(SEL_OFF);
    colors.secondary_active = c(SEL_OFF);
    colors.secondary_foreground = c(FG);
    colors.accent = c(SEL_OFF);
    colors.accent_foreground = c(FG_STRONG);
    colors.primary = c(ACCENT);
    colors.primary_hover = c(ACCENT);
    colors.primary_foreground = c(term_bg());
    colors.link = c(ACCENT);
    colors.link_hover = c(ACCENT);
    colors.danger = c(DANGER);
    colors.warning = c(WAIT);
    colors.success = c(ACCENT);
    colors.info = c(WORK);
    colors.popover = c(BG_MENU);
    colors.popover_foreground = c(FG);
    colors.scrollbar = gpui::transparent_black();
    colors.scrollbar_thumb = ca(0xffffff, 0.12);
    colors.scrollbar_thumb_hover = ca(0xffffff, 0.2);
    colors.list = c(BG_SIDE);
    colors.list_hover = ca(0xffffff, 0.04);
    colors.title_bar = c(BG_TITLE);
    colors.title_bar_border = c(BORDER);
    colors.status_bar = c(BG_TITLE);
    colors.status_bar_border = c(BORDER);
    colors.drag_border = c(BORDER);
    colors.window_border = c(BORDER);
    t.highlight_theme = code_theme();
    register_shell_aliases();
    // the Base theme the text views draw from (code blocks and inline code take its mono family, and their
    // highlighter `highlight_theme`) is rebuilt from this one only on change/update: without this they kept the stock
    // mono (Menlo on the Mac)
    Theme::sync_base(cx);
    cx.set_global(fonts);
    cx.set_global(crate::icons::Icons::new());
}

#[cfg(test)]
mod tests {
    use super::{GHOSTTY, Look, SHELL_ALIASES, TERM_FG_GHOSTTY, TERM_SIZE_GHOSTTY, code_theme, lift, parse_hex, register_shell_aliases, terminal_look};

    #[test]
    fn code_blocks_take_zeds_frog_green() {
        let t = code_theme();
        assert_eq!(t.name, "Frog Green");
        // as #RRGGBB: through HSL the channels come back a few ulps off
        let hex = |h: gpui::Hsla| {
            let c = gpui::Rgba::from(h);
            [c.r, c.g, c.b].iter().fold(0u32, |acc, v| acc << 8 | (v * 255.).round() as u32)
        };
        let color = |name: &str| hex(t.style.syntax.style(name).and_then(|s| s.color).unwrap());
        assert_eq!(color("keyword"), 0x7ed957);
        assert_eq!(color("string"), 0xa8e6a3);
        assert_eq!(color("function"), 0x8fd0f7);
        assert_eq!(color("comment"), 0x7f7f7f);
        assert_eq!(hex(t.style.editor_background.unwrap()), 0x252525);
        assert_eq!(hex(t.style.editor_foreground.unwrap()), 0xe8e8e8);
    }

    #[test]
    fn shell_fences_are_highlighted_as_bash() {
        let langs = gpui_component::highlighter::LanguageRegistry::singleton();
        assert!(langs.language("bash").is_some_and(|l| l.has_grammar()), "no bash grammar built in");
        register_shell_aliases();
        for alias in SHELL_ALIASES {
            assert_eq!(langs.language(alias).map(|l| l.name), Some("bash".into()), "{alias}");
        }
        for (fence, name) in [("rs", "rust"), ("py", "python"), ("kt", "kotlin"), ("ts", "typescript"), ("json", "json")] {
            assert!(langs.language(fence).is_some_and(|l| l.name == name && l.has_grammar()), "{fence}");
        }
    }

    #[test]
    fn claude_sessions_terminal_toml_sets_the_chat_look() {
        // the user's file as claude-sessions reads it: comments, colors, the font size in points
        let text = "# The terminal's own colors\nforeground = \"#D1D1D1\"\nbackground = \"#191919\"\nfont-size = 17\n";
        assert_eq!(terminal_look(text), Ok(Look { bg: 0x191919, fg: 0xd1d1d1, size: 17. }));
        assert_eq!(terminal_look("font-size = 18.5"), Ok(Look { size: 18.5, ..GHOSTTY }));
        assert_eq!(
            terminal_look("background = \"#191919CC\""),
            Ok(Look { bg: 0x191919, fg: TERM_FG_GHOSTTY, size: TERM_SIZE_GHOSTTY }),
            "alpha ignored, no foreground or size: Ghostty's"
        );
        assert_eq!(terminal_look(""), Ok(GHOSTTY));
    }

    /// As claude-sessions' bdf99fb: a bad value, an unknown key or a broken file is an error, not a silent reload.
    #[test]
    fn a_wrong_terminal_toml_is_an_error() {
        assert_eq!(terminal_look("background = \"red\""), Err("background = \"red\" isn't a #RRGGBB color".into()));
        assert_eq!(terminal_look("font-size = 1"), Err("font-size = 1 isn't a size from 6 to 72".into()));
        assert!(terminal_look("backgrond = \"#191919\"").unwrap_err().contains("backgrond"), "an unknown key names itself");
        assert!(terminal_look("background = ").is_err(), "a file being edited");
    }

    #[test]
    fn hex_and_band() {
        assert_eq!(parse_hex(" #282828 "), Some(0x282828));
        assert_eq!(parse_hex("282828"), None);
        assert_eq!(parse_hex("#2828"), None);
        assert_eq!(lift(0x282828, 0x10), 0x383838, "Ghostty's band as before");
        assert_eq!(lift(0x191919, 0x10), 0x292929);
        assert_eq!(lift(0xf8f8f8, 0x10), 0xffffff);
    }
}
