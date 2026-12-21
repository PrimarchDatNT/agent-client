//! The turn guard: limits per turn on what an agent may spend (model API calls, input tokens, minutes), kept by
//! the node that runs the session, for every agent. Past one, the node stops the turn (ACP has no pause: it
//! cancels it) and says why (`Event::Guarded`); the window asks whether to go on, with the limits or without them
//! for one turn (`ToService::Guard`).
//!
//! Why: a Hermes session (`local-2352…`) made 304 API calls, ~72.8M input tokens, in two turns with nothing left
//! to do. API calls and tokens are known where the agent's API trace is (Hermes's `api-trace` plugin, `api.rs`);
//! minutes for every agent.
//!
//! The limits: `[guard]` in `agents.toml` (read again at every turn's start), 0 for none:
//!
//! ```toml
//! [guard]
//! api_calls = 150
//! tokens = 20_000_000
//! minutes = 60
//! ```

use std::time::{Duration, Instant};

use serde::Deserialize;

#[derive(Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    /// model requests in one turn
    pub api_calls: u64,
    /// input tokens in one turn, cached ones too (`usage.prompt_tokens`): what a long agent loop piles up
    pub tokens: u64,
    /// the turn's length (a fraction too: tests)
    pub minutes: f64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { api_calls: 150, tokens: 20_000_000, minutes: 60.0 }
    }
}

/// `agents.toml` as the guard reads it: its `[guard]`, the rest is the agents' (`agents::list`)
#[derive(Deserialize, Default)]
struct File {
    #[serde(default)]
    guard: Limits,
}

/// The limits now: `agents.toml`'s `[guard]`, else the defaults (also when the file can't be read: the
/// agents' list says what is wrong with it).
pub fn limits() -> Limits {
    std::fs::read_to_string(crate::agents::config_path()).ok().and_then(|t| parse(&t).ok()).unwrap_or_default()
}

pub fn parse(text: &str) -> Result<Limits, String> {
    toml::from_str::<File>(text).map(|f| f.guard).map_err(|e| e.message().to_string())
}

/// One session's running turn, as the guard counts it.
#[derive(Default)]
pub struct Turn {
    started: Option<Instant>,
    pub calls: u64,
    pub tokens: u64,
    limits: Limits,
    /// stopped once already: said once a turn
    tripped: bool,
    /// no limits for this turn
    off: bool,
    /// no limits for the next turn (`ToService::Guard`)
    pub off_next: bool,
    /// prompts sent whose turn hasn't ended: a prompt sent while a turn runs ends two turns, the older first
    open: u32,
    /// the trace has caught up with the end of the file it had when it was first read (`Event::ApiLive`): what
    /// came before is history (Hermes's trace is read from its start), not a turn's calls. Kept across turns.
    live: bool,
}

impl Turn {
    /// A prompt went to the agent.
    pub fn begin(&mut self, limits: Limits, now: Instant) {
        *self = Turn { started: Some(now), limits, off: std::mem::take(&mut self.off_next), open: self.open + 1, live: self.live, ..Default::default() };
    }

    /// A line of the API trace: a request counts, a response's input tokens add up.
    pub fn api(&mut self, line: &str) {
        if self.started.is_none() || !self.live {
            return;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { return };
        match v.get("ev").and_then(|e| e.as_str()) {
            Some("api_req") => self.calls += 1,
            Some("api_res") => {
                let u = &v["usage"];
                let n = |k: &str| u.get(k).and_then(|x| x.as_u64());
                // prompt_tokens has the cached part in it; without it, the parts
                self.tokens += n("prompt_tokens").unwrap_or_else(|| n("input_tokens").unwrap_or(0) + n("cache_read_tokens").unwrap_or(0));
            }
            _ => {}
        }
    }

    /// The trace's history has been read: its lines from now on are the agent's live ones.
    pub fn trace_live(&mut self) {
        self.live = true;
    }

    /// A turn ended. With a newer prompt's turn still running, it goes on.
    pub fn end(&mut self) {
        self.open = self.open.saturating_sub(1);
        if self.open == 0 {
            self.started = None;
        }
    }

    /// The session ended: no turn runs.
    pub fn close(&mut self) {
        self.open = 0;
        self.started = None;
    }

    /// The limit this turn passed, the first time it does: what to say.
    pub fn over(&mut self, now: Instant) -> Option<String> {
        let started = self.started?;
        if self.tripped || self.off {
            return None;
        }
        let l = self.limits;
        let ran = now.saturating_duration_since(started);
        let why = if l.api_calls > 0 && self.calls >= l.api_calls {
            format!("{} API calls in this turn (the limit is {})", self.calls, l.api_calls)
        } else if l.tokens > 0 && self.tokens >= l.tokens {
            format!("{} input tokens in this turn (the limit is {})", millions(self.tokens), millions(l.tokens))
        } else if l.minutes > 0.0 && ran >= Duration::from_secs_f64(l.minutes * 60.0) {
            format!("{} in this turn (the limit is {})", minutes(ran.as_secs_f64() / 60.0), minutes(l.minutes))
        } else {
            return None;
        };
        self.tripped = true;
        Some(why)
    }
}

/// 72.8M, 950k, 812
fn millions(n: u64) -> String {
    match n {
        n if n >= 1_000_000 => format!("{:.1}M", n as f64 / 1e6).replace(".0M", "M"),
        n if n >= 1_000 => format!("{}k", n / 1_000),
        n => n.to_string(),
    }
}

/// "60 minutes", "1 minute", "0.1 minutes"
fn minutes(m: f64) -> String {
    let n = if m >= 10.0 || m.fract().abs() < 0.05 { format!("{m:.0}") } else { format!("{m:.1}") };
    format!("{n} minute{}", if n == "1" { "" } else { "s" })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req() -> &'static str {
        r#"{"v":1,"ev":"api_req","req":"t:api:1","n":1}"#
    }

    fn res(prompt: u64) -> String {
        format!(r#"{{"v":1,"ev":"api_res","req":"t:api:1","usage":{{"input_tokens":54,"cache_read_tokens":13824,"prompt_tokens":{prompt}}}}}"#)
    }

    #[test]
    fn the_limits_come_from_agents_toml_and_default_when_unsaid() {
        assert_eq!(parse("").unwrap(), Limits::default());
        let text = "[[agent]]\nid = \"x\"\ncommand = [\"x\"]\n\n[guard]\napi_calls = 10\nminutes = 0.5\n";
        assert_eq!(parse(text).unwrap(), Limits { api_calls: 10, tokens: 20_000_000, minutes: 0.5 });
        assert!(parse("[guard]\ncalls = 3\n").is_err(), "a misspelt limit is an error, not a silent default");
    }

    #[test]
    fn a_turn_stops_once_at_the_first_limit_it_passes() {
        let t0 = Instant::now();
        let mut t = Turn::default();
        t.trace_live();
        t.begin(Limits { api_calls: 3, tokens: 1_000_000, minutes: 60.0 }, t0);
        for _ in 0..2 {
            t.api(req());
            t.api(&res(14_000));
        }
        assert_eq!((t.calls, t.tokens), (2, 28_000));
        assert_eq!(t.over(t0), None);
        t.api(req());
        assert_eq!(t.over(t0).as_deref(), Some("3 API calls in this turn (the limit is 3)"));
        t.api(req());
        assert_eq!(t.over(t0), None, "said once a turn");
        // the next turn counts anew
        t.end();
        t.begin(Limits { api_calls: 0, tokens: 30_000, minutes: 0.0 }, t0);
        t.api(req());
        t.api(&res(31_000));
        assert_eq!(t.over(t0).as_deref(), Some("31k input tokens in this turn (the limit is 30k)"));
    }

    #[test]
    fn calls_traced_before_the_trace_is_live_are_not_a_turns() {
        let t0 = Instant::now();
        let mut t = Turn::default();
        t.begin(Limits { api_calls: 2, tokens: 0, minutes: 0.0 }, t0);
        // the trace replayed from its start, the prompt already sent
        for _ in 0..3 {
            t.api(req());
            t.api(&res(5));
        }
        assert_eq!((t.calls, t.tokens, t.over(t0)), (0, 0, None));
        t.trace_live();
        t.api(req());
        t.api(req());
        assert!(t.over(t0).is_some());
        // it stays live for the next turn
        t.end();
        t.begin(Limits { api_calls: 1, tokens: 0, minutes: 0.0 }, t0);
        t.api(req());
        assert!(t.over(t0).is_some());
    }

    #[test]
    fn a_turn_ending_after_a_newer_prompt_leaves_the_newer_one_guarded() {
        let t0 = Instant::now();
        let limits = Limits { api_calls: 1, tokens: 0, minutes: 0.0 };
        let mut t = Turn::default();
        t.trace_live();
        t.begin(limits, t0);
        // sent while the first runs: the first's end comes after
        t.begin(limits, t0);
        t.end();
        t.api(req());
        assert!(t.over(t0).is_some(), "the second turn is still guarded");
        t.end();
        t.api(req());
        t.begin(limits, t0);
        t.close();
        assert_eq!(t.over(t0), None, "the session's end ends it");
    }

    #[test]
    fn minutes_count_for_any_agent_and_a_turn_without_limits_runs_on() {
        let t0 = Instant::now();
        let mut t = Turn::default();
        t.trace_live();
        t.begin(Limits { api_calls: 0, tokens: 0, minutes: 0.5 }, t0);
        assert_eq!(t.over(t0 + Duration::from_secs(29)), None);
        assert_eq!(t.over(t0 + Duration::from_secs(31)).as_deref(), Some("0.5 minutes in this turn (the limit is 0.5 minutes)"));
        t.off_next = true;
        t.begin(Limits { api_calls: 1, tokens: 0, minutes: 0.5 }, t0);
        t.api(req());
        assert_eq!(t.over(t0 + Duration::from_secs(600)), None);
        // only that turn
        t.begin(Limits { api_calls: 1, tokens: 0, minutes: 0.0 }, t0);
        t.api(req());
        assert!(t.over(t0).is_some());
        assert_eq!(millions(72_800_000), "72.8M");
        assert_eq!(millions(20_000_000), "20M");
    }
}
