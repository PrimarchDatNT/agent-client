# Plan: many agents, many machines, one interface

Status: phases 0, 1 and 2 built 2026-12-19, phase 3 built 2026-12-20 (see their sections). Written 2026-12-14 with the user.
"Open" items are still the user's to decide.

## The idea

Every machine runs the same service, the node (`agent-client daemon`). Under it, one adapter per kind of agent
(Claude Code, Hermes, OpenClaw), each an ACP agent the node runs as its child over stdio. Over it, one interface:
the protocol of `src/proto.rs`. To a node, another node is one more adapter: it shows the other node's sessions
through the same interface. The window talks only to the node on its own machine; it knows neither the kind of
agent nor the machine it runs on.

```
Machine you sit at (laptop)                     Target machine (tailnet name "hp")
───────────────────────────                     ─────────────────────────────────────
window ──socket──► node ──ssh -T hp agent-client attach──► node
                   (adapter "node")   (over the tailnet)    ├─ ACP/stdio ─► Claude Code (ACP adapter)
                   ├─ ACP/stdio ─► local agents             ├─ ACP/stdio ─► hermes-acp
                                                            └─ ACP/stdio ─► openclaw
```

## Decided

1. **Direction:** the machine you sit at dials out to the machine the agents run on, with
   `ssh -T HOST agent-client attach` over the tailnet (its MagicDNS name). The target needs sshd and agent-client;
   nothing else listens there. Its agents, their logins (Claude Code's, `~/.hermes` and the model keys) and the
   project folders stay on it; the laptop holds none of them.
2. **ACP never crosses the network.** It runs between the target's node and its agent processes. What crosses is
   the node protocol: numbered events and attach from a seq, so a dropped link or a sleeping laptop loses nothing
   and the turn goes on. ACP straight over ssh (`ssh hp hermes-acp`) would end the turn when the link drops (the
   agent gets SIGHUP), lose the permission requests waiting, and serve one client only.
3. **The window holds no ssh.** The local node does, and reconnects. One window for every machine: the app per
   target (one D-Bus name per target, `tray.rs` `dbus_name`) goes.
4. **The interface up stays this protocol, not ACP.** ACP is one client to one agent, with no attach, catch-up or
   list of running sessions. The rule stays: messages and fields are only added.

## Open

- **Claude Code in this app:** a structured chat through an ACP adapter (as Zed does), or a real terminal as
  claude-sessions has it; and whether agent-client replaces claude-sessions or the two stay side by side.
  Recommendation: the ACP adapter. Every other agent here speaks ACP and the window draws a structured chat;
  claude-sessions stays the terminal app until this one does what the user opens claude-sessions for.
- **Checked in phase 1:** the Claude Code adapter is `@agentclientprotocol/claude-agent-acp` (0.118.1, npm,
  `claude-agent-acp`); it runs on Claude Code's own login (`claude auth status`), no API key. OpenClaw's bridge is
  `openclaw acp`, into its gateway on that machine.

## Where the code is

Already there:
- a node per machine that holds the sessions (`src/daemon.rs`);
- the numbered event log, attach and catch-up (`src/proto.rs`), on disk and folded (`src/log.rs`, phase 0);
- a remote node over `ssh … agent-client attach` (`hub.rs:475` `open`, `daemon.rs:101` `attach`);
- restart in place on a new build.

Missing:
- ~~One window is one target~~, ~~no machine in the protocol~~: phase 2 (`src/machines.rs`).
- ~~Hermes code sits in the node~~: moved to `src/agents/hermes.rs` in phase 1.

## Phases

### 0. The log (built 2026-12-19)

First, because a parent node replays each child's log: with several machines the cost multiplies.

What was built, and how it differs from the plan below:
- Measured (the user's Mac node, one Hermes session of 6,820 events): `Trace` 59% of the bytes, message and
  thought chunks 29%, `Api` 10%. Each streamed chunk is two events: its `Update` and its raw `session/update` line.
- `src/log.rs`: per session a folder (0700) with `info.json`, `log.jsonl` (folded), `trace.jsonl` (every traffic
  line), `tail.jsonl` (the lines since the last fold). Memory holds the folded lines and the tail: the folded
  part is the text itself, not the stream.
- The fold runs at a turn's end, a session's end, and every 2,000 lines mid-turn. The folded events are ordinary
  `Event` lines with their own seqs (a joined message has its last piece's), not a `Snapshot` message: a window
  applies them as it applies any event. So an older window gets the folded log too; it only lacks the raw
  traffic of finished turns. A window that reconnects from inside the folded part gets `Reset` (v4) and attaches
  again from 1.
- The traffic panel asks for the raw lines when it opens (`Traffic`, answered from `trace.jsonl`).
- The window applies up to 512 messages per update and draws between batches. The trajectory is projected
  once per frame, not after each `Api` event, which was quadratic in a replay.
- A restarted node lists its sessions closed ("the agent service stopped"); Continue opens the agent's session
  again (`session/load`) and takes the closed one's place. Sessions untouched for 14 days are deleted at start.
- Measured with `scripts/bench-log.py` on the M4 (one turn of 250,000 chunks from `scripts/fake-agent.py`):
  attach 502,009 lines / 125 MB → 2,257 lines / 3.8 MB; a window opening it 6.4 s (2.2 s CPU) → 0.86 s (0.26 s
  CPU); node heap after the turn 153 MB → 4.6 MB (RSS stays near its peak: the allocator keeps it); after a
  restart, 20 MB with the session back. A real Hermes turn gave the same chat, API trace and settings live and
  folded.

The plan as written:

- Measure first: the events by kind (`Update` by its update kind, `Trace`, `Api`). Hypothesis: most are
  streaming chunks and raw `Trace` lines. An extra attach to the running node only reads.
- Each session's log on disk (append-only JSONL in the node's folder); memory keeps the recent tail.
- When a turn ends, its chunks fold into whole messages. A window that attaches from the start gets the folded
  turns, then the events after them. That is a new message (for example `Snapshot { sid, upto, turns }`), sent
  only to windows whose Hello says a version that knows it; older windows get the raw log as today. Seqs stay as
  they are.
- `Trace` lines (the traffic panel): kept on disk, and sent only when that panel opens, if they turn out to be
  most of the log.
- Done when: a window opens on the longest session in under 1 s (now ~15 s of CPU); the node's memory is
  measured before and after; a node restarted keeps its session list and their history (continuing one opens
  the agent's session again with `session/load`).

### 1. Adapters (built 2026-12-19)

What was built, and how it differs from the plan below:
- `src/agents/`: `mod.rs` (the kinds, the agents found and `agents.toml`, what each has), `hermes.rs` (settings,
  automatic compaction, the API trace follower, deleting through `hermes sessions delete`), `claude.rs` (the
  adapter's command; a Claude Code parent's environment markers are dropped when agent-client starts, or a
  Claude Code under it runs as that session's child), `openclaw.rs` (deleting through `openclaw sessions delete`;
  its listed ids). Nothing Hermes-specific is left outside `agents/hermes.rs` but the window's words for it
  (the compaction menu, which shows only when the agent has settings).
- The agents a node runs: the ones found where it runs (`hermes-acp`, `claude-agent-acp`, `openclaw acp`: PATH,
  `~/.local/bin`, `~/.npm-global/bin`, `/opt/homebrew/bin`, `/usr/local/bin`), then `agents.toml` in its config
  folder (`~/.config/agent-client/`, or `AGENT_CLIENT_DIR`): a `[[agent]]` with an existing id replaces it, a new
  id adds one, `command = []` drops it.
- Protocol v5: `Hello` lists the agents; `SessionInfo` carries its agent's id, name, kind and what it has (`Caps`:
  API trace, settings, list, load, delete). The ACP part comes from `initialize` (`loadSession`,
  `sessionCapabilities.list` / `.delete`); a driver adds the rest. A v4 node's sessions read as Hermes's.
  `New` takes an agent id and a `~` folder; `Folders` asks the node for folder suggestions (claude-sessions'
  `folders.rs`, run where the agents are); `DeletePast` deletes a past session (the driver's CLI, else ACP
  `session/delete`).
- The window: `+` opens a dialog (agent chips, a folder field with recent folders and completions, Enter starts);
  HISTORY lists every agent's past sessions, newest first, with the agent's name once there are several; the
  Trajectory tab, API CALLS and the compaction menu show only for an agent that has them. `--agent ID` picks the
  window's agent; with neither it nor `-- COMMAND`, the node's first (Hermes where it is).
- Not in it: the machine in `+` (phase 2: one window is still one target).
- Checked with `scripts/agents-check.py` (a test node of its own, `AGENT_CLIENT_DIR`; `--cleanup` deletes the
  test session from the agent's history):

  | | Claude Code (Mac) | Hermes (Mac) | OpenClaw (HP) |
  |---|---|---|---|
  | open | ✓ 8.8 s | ✓ 5.8–17.6 s | ✓ 11.7 s (gateway up) |
  | prompt | ✓ | ✓ | ✓ |
  | permission allowed / denied | ✓ / ✓ (`rm -rf`) | ✓ / ✓ (a file edit, `--ask edit`) | – (never asks) |
  | cancel mid-turn | ✓ | ✓ | ✓ |
  | catch-up after a dropped window | ✓ | ✓ | ✓ |
  | opened from History | ✓ | ✓ | ✓ |
  | close | ✓ | ✓ | ✓ |
  | delete from history | ✓ (ACP) | ✓ (CLI) | ✓ (CLI) |

- What the agents do that the window can't change:
  - Hermes asks before an edit (`edit_approval_policy=ask`), not before a shell command, `rm -rf` included.
  - OpenClaw asks nothing: its exec mode defaults to full (`tools.exec.mode`), and `/exec ask=always` in a message
    from the bridge changed nothing. Its approvals reach the window only if its config asks for them.
  - OpenClaw lists a bridge session under its gateway key (`agent:main:acp-bridge:<id>`, its title the same):
    the window matches it to the open session and shows it Untitled. `session/load` takes either id.
  - OpenClaw loads a past session's text only, not its tool calls. Deleting one leaves its transcript archived
    (`*.jsonl.deleted.*`) and its memory entries until `openclaw memory forget --session KEY`, which runs only
    with the gateway stopped.

The plan as written:

- One driver per kind of agent, in a module of its own: its command and its extras.
  - Hermes: the settings and the API trace (moved out of `daemon.rs` and `api.rs`).
  - Claude Code: its past sessions from the adapter's `session/list`. If that falls short, from the transcripts
    in `~/.claude/projects`, which claude-sessions' `cs` crate already reads, sub-tasks included.
  - OpenClaw: nothing more at first.
- The node lists the agents it can run: a config file in its config folder, with defaults found on PATH.
  `Hello` and `SessionInfo` carry what each agent has (API trace, settings, past sessions), so the window shows
  only what applies.
- `+` picks machine, agent and folder (folder suggestions as claude-sessions' new-session field has them).
- Done when: for each of the three agents on this machine, all of these work: prompt; permission allowed and
  denied; cancel mid-turn; window closed mid-turn and opened again (catch-up); opening from History; closing the
  session. No Hermes-specific code is left outside the Hermes driver.

### 2. Nodes (built 2026-12-19)

What was built, and how it differs from the plan below:
- `src/machines.rs`: a node reaches other machines' nodes and passes their sessions on, each `sid` written
  `MACHINE/sid` (a machine's own machines nest: `hp/desk/sid`), `SessionInfo::machine` its machine. The machines:
  `machines.toml` beside `agents.toml` (`[[machine]] name`, `command`, `ssh -T NAME` by default), and any a window
  names (`ToService::Machine`). A link runs `PREFIX agent-client attach` (ssh: `"$HOME/.local/bin/agent-client"`
  there, or `AGENT_CLIENT_REMOTE`; any other prefix: this binary), is made again every 2 s and shows down until it
  is up again (`FromService::Machines`: up, connecting, down with why).
- A session there is **mirrored** in the node, in memory: attached there the first time a window attaches to it,
  then kept attached, from its last seq after the link comes back. The mirror keeps that node's seqs
  (`Log::mirror`: the gaps of its folded part go to the mirror's folded part), so a window's view, the traffic
  panel's lines (asked of that node) and a Reset there all line up. That node resetting the mirror (it folded past
  where the link dropped) resets the windows on it, which attach again from 1. A node that restarted tells a window
  coming back from further than 1 to start again too.
- Protocol v6: `Hello` says the node's name (the host name, `AGENT_CLIENT_NAME`) and its machines; `New`, `Folders`
  take a machine; `Listing` (a session folder and the ones above it, for its icon) is asked of the node, which asks
  the machine's node: the window holds no ssh at all now. What a window says of a mirrored session goes there; the
  answers that aren't events (`Opened`, `Folders`, `Listing`, traffic) come back to the window that asked.
- Window: one connection, to the local node. The tree groups SESSIONS by machine once there are any (this machine
  first, each with a dot: reached, connecting, can't be reached and why); `+` picks the machine, then one of its
  agents, then a folder there. One app per local node (the D-Bus name per target went). `--host HOST` names the
  machine of new sessions; `-- ssh [opts] HOST CMD` still works and reads as `--host HOST -- CMD` with that prefix.
  With `--host` and no `--cwd`, the first session opens in the home there.
- Checked with `scripts/nodes-check.py`:
  - two nodes on the Mac, a turn of 4,000 words 20 ms apart, the link cut 5 s in and kept cut for 60 s: the child's
    session ran on (its own list: Running, last event 0.0 s before), the link came back 0.4 s after it was allowed,
    the child had folded meanwhile so the window was reset once, then had the turn's text complete with no event
    twice and none out of order;
  - the Mac's node to the HP's over the tailnet (ssh), the ssh link killed mid-turn: up again in 2.4 s, the text
    complete, nothing twice, no reset;
  - a live window (`--shot` with `SHOT_LIVE`, `SHOT_HOST=hp`) on a fresh node: it reached the HP, opened the
    session there and showed it under "hp · reached", its folder listed through the nodes (`hp · ~`).
- Not done: a machine's own machines aren't listed in the window (their sessions show, under `hp/desk`); a node
  older than v6 there answers no `Listing` (no icon); a machine is added, not removed, while a node runs.

The plan as written:

- Protocol: the machine on `SessionInfo` and on event lines (or sids written `node/sid`); `Hello` says the
  node's name.
- A node's config lists the machines it connects to, each as a command prefix (`ssh -T hp` by default). Each is
  an adapter: it runs `PREFIX agent-client attach`, connects again every 2 s, attaches from its last seq, and
  passes the sessions on under that machine's name. A prefix such as `env AGENT_CLIENT_DIR=/tmp/x` gives a
  second node on the same machine, for tests.
- Window: one connection, to the local node. The tree groups sessions by machine, each machine reachable or not.
  Folder listing and icons go through the node.
- Command line: `agent-client [--host HOST] [--agent NAME] [--cwd DIR]`, the old `-- ssh -T HOST hermes-acp`
  still accepted (it reads as ACP over ssh, which it isn't).
- One app: the D-Bus name and window per target go.
- Done when: with two nodes on one machine, the child's session keeps running while its link is cut for a
  minute, and after reconnecting the window has every event once, in order (added to the smoke test). Then once
  with a real machine on the tailnet.

### 3. As good as claude-sessions (built 2026-12-20)

What was built, and how it differs from the plan below:
- Protocol v7: `Stats { on }` asks the node for its machine's load, `FromService::Stats { machine, stats }` brings
  it (a node passes on its machines' as `name` and `name/m`); `Guard { sid, off }` lifts the turn guard for a
  session's next turn; `Event::Guarded(why)`. A v7 node sends neither to an older one.
- The turn guard (`src/guard.rs`): limits per turn from `[guard]` in `agents.toml` (150 API calls, 20M input
  tokens, 60 minutes by default), checked as events come (`Api`) and every 5 s (minutes). Past one the node
  cancels the turn and records `Guarded`; the window shows why, with Continue and Continue without limits. API
  calls and tokens come from Hermes's API trace: Claude Code and OpenClaw have only the minutes.
- MACHINE (`src/sysmon.rs`, claude-sessions' without the process list): sampled by each node while wanted, the
  Linux GPU from sysfs rather than sysinfo's Vulkan path (LLVM: 13 → 102 MB in the node).
- ⌘K / Ctrl+Shift+K finds a session (`src/find.rs`); ⌘J / Ctrl+Shift+J goes to the next one waiting. The window
  now focuses the composer of the session it switches to: a second ⌘J had nowhere to go.
- Notifications titled "AGENT on MACHINE"; macOS posts its own (UserNotifications, claude-sessions' code), the
  waiting count on the Dock / launcher icon.
- Window place, size and tree width in `window.json` (`src/winstate.rs`); the tree keeps its width when the
  window is resized (`fixed` panel).
- Memory measured (README: Machines).
- Checked: the guard on a node reached through another (a fake turn stopped at 6.0 s, again after one turn without
  limits); shots of MACHINE with two machines, ⌘K (filtered, ↓, Enter opening the hp session), ⌘J twice, the
  guard's bar and its button; a real window restored at a kept place and size, moved and resized by System
  Events, its file written; `scripts/nodes-check.py` passed between two v7 nodes, and between a v7 node here and
  the HP's v6 one. Not checked: a Mac notification and its click (they need the installed bundle), dragging the
  tree's edge (written by the same code as the window's place).

The plan as written:

- Running / Waiting pills, Ctrl+Shift+J to the next session waiting, Ctrl+Shift+K search across machines.
- A MACHINE panel per node (CPU, RAM, GPU), sampled by each node and sent up.
- Notifications name the machine; a click opens that session, whichever machine it is on.
- Window size and tree width restored. Memory measured the way claude-sessions' README does.
- A turn guard in the node, for every agent: limits per turn (API calls, tokens, minutes); past one, the turn
  pauses and asks. Lesson: Hermes session `local-2352…` made 304 API calls, ~72.8M input tokens, in two turns
  with nothing left to do.
- Done when: each item checked with a screenshot run (`--shot`) and the smoke test.

### v2, only on its signal

| What | Signal |
|---|---|
| A machine dials in to a node (TCP on the tailnet, Tailscale identity) | a machine that can't run sshd |
| A phone, web or Telegram client of the node | permission requests to answer away from the desk |
| The node as an ACP agent upward, Zed as the window | wanting Zed's editor beside the chat |

## Rules carried over

- Tests run beside the user's app and never stop it: their own `AGENT_CLIENT_DIR`
  (`~/research/agent-client-tray/smoke.sh` does it). The user's window is how they talk to the agent.
- gpui: nothing blocking on the UI thread (`cx.spawn` runs there); the app quits only by `cx.quit()`
  (`QuitMode::Explicit`).
