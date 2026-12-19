//! OpenClaw through its ACP bridge: `openclaw acp`, which talks to the OpenClaw gateway on that machine (it
//! must run, or be started by whatever wraps `openclaw` there). Each ACP session is a gateway session of its
//! own; the bridge lists, loads (text only, not the old tool calls) and closes them, and relays the gateway's
//! exec approvals as permission requests: none by default (`tools.exec.mode` full); a message starting with
//! `/exec ask=always` would ask for one message's commands, but the bridge's messages aren't allowed that.
//! Deleting a session goes through its CLI: `openclaw sessions delete KEY --yes` (the gateway does it).
//!
//! One quirk: a session opened as `<uuid>` is listed under its gateway key, `agent:<agent>:acp-bridge:<uuid>`
//! (title the same); `session/load` takes either.

use super::run_cli;

/// The CLI, whose `acp` subcommand is the bridge.
pub const CLI: &str = "openclaw";

/// The `openclaw` command beside the bridge's, where it runs: `openclaw acp …` → `openclaw`,
/// `ssh -T hp openclaw acp` → `ssh -T hp openclaw`.
fn cli(agent: &[String]) -> Option<Vec<String>> {
    let i = agent.iter().rposition(|a| a == "acp")?;
    agent[..i].last().is_some_and(|a| a.rsplit('/').next() == Some(CLI)).then(|| agent[..i].to_vec())
}

/// Deletes one of its sessions for good, by its gateway key as `session/list` gives it.
pub fn delete(agent: &[String], key: &str) -> Result<(), String> {
    let cli = cli(agent).ok_or("the agent isn't OpenClaw's bridge")?;
    // the key goes through a remote shell as it is
    if !super::plain_id(key) {
        return Err(format!("its key has characters a shell would read ({key})"));
    }
    run_cli(&cli, &["sessions", "delete", key, "--yes"]).map(drop)
}

/// Whether a listed session (`session/list`) is the bridge session opened as `acp`.
pub fn same_session(listed: &str, acp: &str) -> bool {
    listed == acp || listed.strip_suffix(acp).is_some_and(|key| key.starts_with("agent:") && key.ends_with(":acp-bridge:"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cli_is_the_bridges_command_without_acp() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(cli(&v(&["/home/u/.local/bin/openclaw", "acp"])), Some(v(&["/home/u/.local/bin/openclaw"])));
        assert_eq!(cli(&v(&["ssh", "-T", "hp", "openclaw", "acp", "--session", "agent:main:main"])), Some(v(&["ssh", "-T", "hp", "openclaw"])));
        assert_eq!(cli(&v(&["hermes", "acp"])), None);
        assert!(delete(&v(&["openclaw", "acp"]), "a; rm -rf ~").unwrap_err().contains("characters"));
    }
}
