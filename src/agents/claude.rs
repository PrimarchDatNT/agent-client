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

/// The adapter's program.
pub const ACP: &str = "claude-agent-acp";
/// Its name before the move to the ACP organization.
pub const OLD_ACP: &str = "claude-code-acp";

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
