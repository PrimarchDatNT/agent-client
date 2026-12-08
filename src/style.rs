//! The look of claude-sessions (its src/theme.rs, the file manager's dark palette): the same colors, Google Sans
//! Medium for the interface and RobotoMono Nerd Font Medium for code, so the two apps look like one; the chat takes
//! the colors and size of the user's terminal (`TERM_*`).
//!
//! On Linux GPUI loads every face at its default weight (cosmic-text `get_font(id, Weight::NORMAL)`), so the
//! variable Google Sans would draw Regular whatever weight is asked: there the static instances come first
//! ("Google Sans Static", e.g. ~/.local/share/fonts/google-sans-static/GoogleSansStatic-Medium.ttf).

use gpui::{App, Global, Hsla, SharedString, px, rgb};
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
/// The chat as the user's terminal draws Claude Code: Ghostty's profile "Materia Manjaro" (~/.config/ghostty/config,
/// copied from Apple Terminal), its 16 colors and RobotoMono Nerd Font Propo Medium at 16. Claude Code's "Dark Green"
/// theme (dark-ansi) draws with the ANSI colors, so each role takes the ANSI color it has there.
pub const TERM_BG: u32 = 0x282828;
/// white (7): text
pub const TERM_FG: u32 = 0xedf0f5;
/// bright white (15): the user's prompt, tool names
pub const TERM_BRIGHT: u32 = 0xfbfcfc;
/// bright black (8): secondary text, tool results
pub const TERM_DIM: u32 = 0x7f8c8d;
/// green (2 and 10, and blue 4 and 12 in this profile): success, inline code
pub const TERM_GREEN: u32 = 0x41c77c;
/// bright red (9): errors, and Claude's own color (the spinner)
pub const TERM_RED: u32 = 0xe7564b;
/// bright yellow (11): waiting, warnings
pub const TERM_YELLOW: u32 = 0xf99948;
/// the selection's background
pub const TERM_SEL: u32 = 0x7f8c8d;
/// the band under the user's prompt
pub const TERM_BAND: u32 = 0x383838;
/// the terminal's font size
pub const TERM_SIZE: f32 = 16.;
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
    colors.background = c(TERM_BG);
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
    colors.primary_foreground = c(TERM_BG);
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
    // the Base theme the text views draw from (code blocks and inline code take its mono family) is rebuilt
    // from this one only on change/update: without this they kept the stock mono (Menlo on the Mac)
    Theme::sync_base(cx);
    cx.set_global(fonts);
    cx.set_global(crate::icons::Icons::new());
}
