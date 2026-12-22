//! Claude Code through its ACP adapter: `claude-agent-acp` (npm `@agentclientprotocol/claude-agent-acp`, the one
//! Zed runs, on the Claude Agent SDK; formerly `@zed-industries/claude-code-acp`). It runs on Claude Code's own
//! login on that machine (`claude auth status`: a subscription login is used as it is, no API key needed),
//! with the user's settings, hooks and MCP servers, and writes its sessions where Claude Code does
//! (`~/.claude/projects`, so claude-sessions lists them too).
//!
//! Nothing beyond ACP is needed: its `initialize` says it lists, loads and deletes sessions (`session/list`,
//! `session/load`, `session/delete`), and its config options are the model, the effort, the permission mode
//! and the subagent, which the composer's pickers show like any agent's. Install:
//! `npm install -g @agentclientprotocol/claude-agent-acp`.

use std::io::{BufRead, Read};
use std::path::{Path, PathBuf};

/// The adapter's program.
pub const ACP: &str = "claude-agent-acp";
/// Its name before the move to the ACP organization.
pub const OLD_ACP: &str = "claude-code-acp";

/// Whether `command` starts the adapter itself, rather than through a program before it (claude-local, which
/// runs it on a proxy to the local model: `claude-local -- claude-agent-acp`).
pub fn is_adapter(command: &[String]) -> bool {
    command.first().map(|p| p.rsplit('/').next().unwrap_or(p)).is_some_and(|p| p == ACP || p == OLD_ACP)
}

/// Where Claude Code keeps its sessions on this machine: `CLAUDE_CONFIG_DIR`, else `~/.claude`.
fn store() -> PathBuf {
    match std::env::var_os("CLAUDE_CONFIG_DIR") {
        Some(d) if !d.is_empty() => PathBuf::from(d),
        _ => PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".claude"),
    }
}

/// Whether Claude Code sent session `id` to a custom endpoint (`ANTHROPIC_BASE_URL`: claude-local, a proxy),
/// as it writes at the top of the transcript once it has asked the API:
/// `{"type":"api-request-route","provider":"customEndpoint",…}` ("anthropic", or no such line, otherwise).
pub fn custom_endpoint(cwd: &str, id: &str) -> bool {
    custom_endpoint_in(&store(), cwd, id)
}

fn custom_endpoint_in(store: &Path, cwd: &str, id: &str) -> bool {
    transcript(store, cwd, id).and_then(|p| route(&p)).as_deref() == Some("customEndpoint")
}

/// Session `id`'s transcript: in its project's folder (`project_dir`), else in whichever folder has it (a long
/// path's folder is cut short and hashed).
fn transcript(store: &Path, cwd: &str, id: &str) -> Option<PathBuf> {
    let projects = store.join("projects");
    let name = format!("{id}.jsonl");
    let guess = projects.join(project_dir(cwd)).join(&name);
    if guess.is_file() {
        return Some(guess);
    }
    std::fs::read_dir(&projects).ok()?.flatten().map(|e| e.path().join(&name)).find(|p| p.is_file())
}

/// Claude Code's folder for a project: its path with every character but ASCII letters and digits as `-`.
fn project_dir(cwd: &str) -> String {
    cwd.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

/// The provider of the transcript's first route line, looked for in its first 64 KB (where Claude Code writes
/// it on a session's first request; an old session continued later has it further down, or none).
fn route(path: &Path) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    for line in std::io::BufReader::new(file.take(64 * 1024)).lines().map_while(Result::ok) {
        if line.contains("\"api-request-route\"") {
            let v: serde_json::Value = serde_json::from_str(&line).ok()?;
            return v.get("provider")?.as_str().map(String::from);
        }
    }
    None
}

/// Claude Code marks every process it starts (CLAUDECODE, CLAUDE_CODE_SESSION_ID, CLAUDE_CODE_CHILD_SESSION, its
/// messaging socket…): a Claude Code started under them runs as that session's child (its transcript not saved,
/// the parent's session id). claude-sessions marks its tabs (CLAUDE_SESSIONS_TAB): a claude under that reports to
/// the tab through its hooks. A node or a probe started from a Claude session's shell has them all; its agents
/// must not. The same names as claude-sessions' `cs::is_parent_claude_var`.
pub fn is_parent_marker(name: &str) -> bool {
    name == "CLAUDECODE" || name == "CLAUDE_PID" || name == "CLAUDE_EFFORT" || name.starts_with("CLAUDE_CODE_") || name == "CLAUDE_SESSIONS_TAB"
}

/// Drops those markers from this process's environment, which every agent it starts inherits. First thing in
/// main, before any thread starts.
pub fn drop_parent_markers() {
    let names: Vec<String> = std::env::vars_os().filter_map(|(k, _)| k.into_string().ok()).filter(|k| is_parent_marker(k)).collect();
    for k in names {
        // SAFETY: called at the start of main, single-threaded, before anything reads the environment
        unsafe { std::env::remove_var(k) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_adapter_is_told_from_a_program_before_it() {
        let v = |c: &[&str]| c.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(is_adapter(&v(&["/opt/homebrew/bin/claude-agent-acp"])));
        assert!(is_adapter(&v(&["claude-code-acp"])));
        assert!(!is_adapter(&v(&["/Users/me/.local/bin/claude-local", "--", "/opt/homebrew/bin/claude-agent-acp"])));
        assert!(!is_adapter(&[]));
    }

    /// A store of its own: sessions sent to a custom endpoint, to Anthropic, never sent, in a folder whose name
    /// isn't the project's, its route line past 64 KB, and one that isn't there.
    #[test]
    fn a_session_sent_to_a_custom_endpoint_is_told_by_its_route_line() {
        let store = std::env::temp_dir().join(format!("acx-claude-store-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&store);
        let write = |dir: &str, id: &str, text: &str| {
            let d = store.join("projects").join(dir);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join(format!("{id}.jsonl")), text).unwrap();
        };
        let route = |provider: &str| format!("{{\"type\":\"api-request-route\",\"provider\":\"{provider}\",\"credential\":\"token\"}}\n");
        let mode = "{\"type\":\"mode\",\"mode\":\"normal\"}\n";
        write("-Users-me-T-i-li-u", "qwen", &format!("{}{mode}", route("customEndpoint")));
        write("-Users-me-T-i-li-u", "claude", &format!("{mode}{}", route("anthropic")));
        write("-Users-me-T-i-li-u", "fresh", mode);
        write("-Users-me-a-very-long-path-cut-short-1a2b3c", "far", &route("customEndpoint"));
        write("-Users-me-T-i-li-u", "late", &format!("{}{}", mode.repeat(70 * 1024 / mode.len()), route("customEndpoint")));
        let cwd = "/Users/me/Tài liệu";
        assert_eq!(project_dir(cwd), "-Users-me-T-i-li-u");
        assert!(custom_endpoint_in(&store, cwd, "qwen"));
        assert!(!custom_endpoint_in(&store, cwd, "claude"));
        assert!(!custom_endpoint_in(&store, cwd, "fresh"));
        assert!(custom_endpoint_in(&store, "/Users/me/a/very/long/path", "far"), "found in another folder");
        assert!(!custom_endpoint_in(&store, cwd, "late"), "only the first 64 KB are read");
        assert!(!custom_endpoint_in(&store, cwd, "gone"));
        std::fs::remove_dir_all(&store).unwrap();
    }

    #[test]
    fn a_parent_claudes_markers_are_known() {
        for k in ["CLAUDECODE", "CLAUDE_CODE_SESSION_ID", "CLAUDE_CODE_CHILD_SESSION", "CLAUDE_CODE_MESSAGING_TOKEN", "CLAUDE_PID", "CLAUDE_EFFORT", "CLAUDE_SESSIONS_TAB"] {
            assert!(super::is_parent_marker(k), "{k}");
        }
        for k in ["CLAUDE_CONFIG_DIR", "ANTHROPIC_API_KEY", "PATH", "AI_AGENT"] {
            assert!(!super::is_parent_marker(k), "{k}");
        }
    }
}
