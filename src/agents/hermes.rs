//! Hermes (hermes-agent, `hermes-acp`) beyond ACP. Everything here runs where the agent does: on the node's
//! machine, or through the agent command's own ssh (`ssh -T hp hermes-acp` → `ssh -T hp hermes`).
//!
//! - Its settings: `hermes config set KEY VALUE`, read back with `hermes config get compression` (the window's
//!   compact menu: Hermes compacts a conversation by itself past a share of the context window).
//! - The model API trace: the lines its api-trace plugin (`hermes-plugin/api-trace`) writes to
//!   `plugin-data/api-trace/events.jsonl`, followed for one session (`follow`; read by `api.rs`).
//! - Deleting a past session for good: `hermes sessions delete --yes ID` (its ACP side can't).

use std::io::{BufRead, BufReader};
use std::process::{ChildStdin, Command, Stdio};

use async_channel::Sender;

use super::run_cli;
use crate::acp::Event;

/// The ACP side as a program of its own.
pub const ACP: &str = "hermes-acp";
/// The CLI, whose `acp` subcommand is the same (`hermes -p work acp`).
pub const CLI: &str = "hermes";

/// The `hermes` command beside the session's agent command, which runs where the agent does: `hermes-acp` →
/// `hermes`, `ssh -T hp hermes-acp` → `ssh -T hp hermes`, `hermes -p work acp` → `hermes -p work`.
pub fn cli(agent: &[String]) -> Option<Vec<String>> {
    let base = |a: &str| a.rsplit('/').next().unwrap_or(a).to_string();
    if let Some(i) = agent.iter().rposition(|a| base(a) == ACP) {
        let mut cli = agent[..i].to_vec();
        cli.push(format!("{}{CLI}", &agent[i][..agent[i].len() - ACP.len()]));
        return Some(cli);
    }
    let i = agent.iter().rposition(|a| a == "acp")?;
    agent[..i].iter().any(|a| base(a) == CLI).then(|| agent[..i].to_vec())
}

/// `hermes config set` for each pair, then the compression section as `hermes config get` prints it, flattened
/// ("compression.threshold", "0.5"); and the first error, if any.
pub fn settings(agent: &[String], set: &[(String, String)]) -> (Vec<(String, String)>, String) {
    let Some(cli) = cli(agent) else { return (vec![], "the agent isn't Hermes: no settings to reach".into()) };
    let mut error = String::new();
    for (k, v) in set {
        let r = if word(k) && word(v) { run_cli(&cli, &["config", "set", k, v]).map(drop) } else { Err(format!("not a setting: {k} = {v}")) };
        if let Err(e) = r {
            error = e;
            break;
        }
    }
    match run_cli(&cli, &["config", "get", "compression"]) {
        Ok(out) => (section("compression", &out), error),
        Err(e) => (vec![], if error.is_empty() { e } else { error }),
    }
}

/// Deletes one of its sessions for good (`hermes sessions delete --yes ID`).
pub fn delete(agent: &[String], id: &str) -> Result<(), String> {
    let cli = cli(agent).ok_or("the agent isn't Hermes")?;
    // the id goes through a remote shell as it is
    if !super::plain_id(id) {
        return Err(format!("its id has characters a shell would read ({id})"));
    }
    run_cli(&cli, &["sessions", "delete", "--yes", id]).map(drop)
}

/// Its automatic compaction in the settings `settings` read (`compression.*`): None until read, then Some(None)
/// when it is off, else the share of the context window it compacts at.
pub fn compaction(settings: &[(String, String)]) -> Option<Option<f64>> {
    let get = |k: &str| settings.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str());
    if get("compression.enabled")? != "true" {
        return Some(None);
    }
    Some(Some(get("compression.threshold").and_then(|t| t.parse().ok()).unwrap_or(0.5)))
}

/// The settings that turn its automatic compaction off (`None`) or on at a threshold, given the ones read.
pub fn set_compaction(settings: &[(String, String)], to: Option<f64>) -> Vec<(String, String)> {
    let on = settings.iter().any(|(k, v)| k == "compression.enabled" && v == "true");
    match to {
        None => vec![("compression.enabled".into(), "false".into())],
        Some(t) if on => vec![("compression.threshold".into(), format!("{t}"))],
        Some(t) => vec![("compression.enabled".into(), "true".into()), ("compression.threshold".into(), format!("{t}"))],
    }
}

/// Where Hermes compacts a window of `size` tokens at `threshold`: under 512k never below 75%
/// (`_effective_threshold_percent` in Hermes's context_compressor.py).
pub fn compact_at(threshold: f64, size: u64) -> f64 {
    if size > 0 && size < 512_000 { threshold.max(0.75) } else { threshold }
}

/// A key or value that passes through a remote shell (ssh) as it is: letters, digits and `._-`.
fn word(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

/// The `key: value` lines of a config section as `hermes config get SECTION` prints it, keyed `SECTION.key`.
fn section(name: &str, out: &str) -> Vec<(String, String)> {
    out.lines()
        .filter(|l| !l.starts_with(' '))
        .filter_map(|l| l.split_once(": "))
        .filter(|(k, _)| word(k))
        .map(|(k, v)| (format!("{name}.{k}"), v.trim().to_string()))
        .collect()
}

/// The line the follower prints after the trace's history: not JSON, so no trace line is it.
const LIVE: &str = "LIVE";

/// Stops a trace follower when dropped: its stdin closes, `read` returns, and `kill 0` ends the pipeline.
pub struct Follower(#[allow(dead_code)] ChildStdin);

/// Starts following the trace lines of `session`, each sent as `Event::Api`. The follower runs on the
/// agent's host when the agent command is `ssh ... HOST ...`, else here; it runs until the returned
/// `Follower` is dropped or this process ends. A session can end long before the service does, and a
/// quiet trace never wakes the reader, so the session must hold the `Follower` to stop it.
pub fn follow(agent: &[String], session: &str, events: Sender<Event>) -> Option<Follower> {
    if !super::plain_id(session) {
        return None;
    }
    // `read` waits for our end of stdin to close; `kill 0` then stops the pipeline with its shell.
    // The file's lines at the start are history: listed, then `LIVE`, then the lines that come after (the service
    // counts only those for the turn guard). The count is made where the file is, so no clock is compared.
    let script = format!(
        "f=\"${{HERMES_HOME:-$HOME/.hermes}}/plugin-data/api-trace/events.jsonl\"; n=$(( $(wc -l < \"$f\" 2>/dev/null || echo 0) )); \
         {{ head -n $n \"$f\" 2>/dev/null | grep -F '\"sid\": \"{session}\"'; echo {LIVE}; \
         tail -n +$((n + 1)) -F \"$f\" 2>/dev/null | grep --line-buffered -F '\"sid\": \"{session}\"'; }} & read x; kill 0"
    );
    let mut cmd = match crate::api::ssh_prefix(agent) {
        Some(prefix) => {
            let mut c = Command::new(&prefix[0]);
            c.args(&prefix[1..]).arg(&script);
            c
        }
        None => {
            use std::os::unix::process::CommandExt as _;
            let mut c = Command::new("sh");
            // a process group of its own, so `kill 0` stops only the follower
            c.arg("-c").arg(&script).process_group(0);
            c
        }
    };
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = cmd.spawn().ok()?;
    let (Some(stdout), Some(stdin)) = (child.stdout.take(), child.stdin.take()) else {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    };
    let _ = std::thread::Builder::new().name("api-trace".into()).spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            let ev = if line == LIVE { Event::ApiLive } else { Event::Api(line) };
            if events.send_blocking(ev).is_err() {
                break;
            }
        }
        // not kill(): that would stop only the shell and leave tail and grep behind
        let _ = child.wait();
    });
    Some(Follower(stdin))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn settings_go_through_the_hermes_beside_the_agent() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(cli(&v(&["/Users/me/.local/bin/hermes-acp"])), Some(v(&["/Users/me/.local/bin/hermes"])));
        assert_eq!(cli(&v(&["ssh", "-T", "hp", "hermes-acp"])), Some(v(&["ssh", "-T", "hp", "hermes"])));
        assert_eq!(cli(&v(&["hermes", "-p", "work", "acp"])), Some(v(&["hermes", "-p", "work"])));
        assert_eq!(cli(&v(&["claude-code-acp"])), None);
        assert!(word("compression.threshold") && word("0.75") && !word("1; rm -rf ~") && !word(""));
        let out = "enabled: true\nthreshold: 0.5\nmodel_thresholds: {}\nnested:\n  inner: 1\n";
        assert_eq!(
            section("compression", out),
            [("compression.enabled", "true"), ("compression.threshold", "0.5"), ("compression.model_thresholds", "{}")].map(|(k, v)| (k.to_string(), v.to_string()))
        );
    }

    #[test]
    fn compaction_reads_and_sets_the_compression_section() {
        let kv = |a: &[(&str, &str)]| a.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<Vec<_>>();
        assert_eq!(compaction(&[]), None);
        assert_eq!(compaction(&kv(&[("compression.enabled", "false")])), Some(None));
        let on = kv(&[("compression.enabled", "true"), ("compression.threshold", "0.6")]);
        assert_eq!(compaction(&on), Some(Some(0.6)));
        assert_eq!(set_compaction(&on, Some(0.8)), kv(&[("compression.threshold", "0.8")]));
        assert_eq!(set_compaction(&kv(&[("compression.enabled", "false")]), Some(0.8)), kv(&[("compression.enabled", "true"), ("compression.threshold", "0.8")]));
        assert_eq!(set_compaction(&on, None), kv(&[("compression.enabled", "false")]));
    }

    #[test]
    fn under_512k_it_never_compacts_below_three_quarters() {
        assert_eq!(compact_at(0.5, 128_000), 0.75);
        assert_eq!(compact_at(0.9, 128_000), 0.9);
        assert_eq!(compact_at(0.5, 1_000_000), 0.5);
    }

    #[test]
    fn the_traces_history_is_listed_before_the_live_mark() {
        use std::io::Write as _;
        let dir = std::env::temp_dir().join(format!("ac-trace-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("plugin-data/api-trace")).unwrap();
        let file = dir.join("plugin-data/api-trace/events.jsonl");
        let line = |sid: &str, n: u32| format!("{{\"v\": 1, \"t\": 1.0, \"ev\": \"api_req\", \"sid\": \"{sid}\", \"n\": {n}}}\n");
        std::fs::write(&file, [line("s1", 1), line("other", 2), line("s1", 3)].concat()).unwrap();
        // SAFETY: no other test reads HERMES_HOME
        unsafe { std::env::set_var("HERMES_HOME", &dir) };
        let (tx, rx) = async_channel::unbounded();
        let _follower = follow(&["hermes-acp".to_string()], "s1", tx).expect("a follower");
        let next = || {
            let until = std::time::Instant::now() + Duration::from_secs(10);
            while std::time::Instant::now() < until {
                if let Ok(e) = rx.try_recv() {
                    return match e {
                        Event::Api(l) => format!("api {}", serde_json::from_str::<serde_json::Value>(&l).unwrap()["n"]),
                        Event::ApiLive => "live".to_string(),
                        _ => "other".to_string(),
                    };
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            "nothing".to_string()
        };
        assert_eq!([next(), next(), next()], ["api 1", "api 3", "live"]);
        std::fs::OpenOptions::new().append(true).open(&file).unwrap().write_all(line("s1", 4).as_bytes()).unwrap();
        assert_eq!(next(), "api 4");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_session_id_with_shell_characters_is_not_deleted() {
        let e = delete(&["hermes-acp".to_string()], "x; rm -rf ~").unwrap_err();
        assert!(e.contains("characters a shell would read"), "{e}");
    }
}
