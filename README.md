# agent-client

A small native chat client for [ACP](https://agentclientprotocol.com) agents, written with
[GPUI](https://www.gpui.rs) (the UI framework of Zed). It runs Hermes Agent, Claude Code (through its ACP adapter) and
OpenClaw (its ACP bridge), side by side; Hermes is the one it shows the most of (below: Agents).

Beside the chat it shows what the agent does with the model: every API request of a turn, with the messages it
sent (only the new ones), the system prompt, the reasoning and text that came back, token use, timing, and the
tools that ran. The raw ACP traffic is there too.

![agent-client: the session and its API calls on the left, the chat, one call opened on the right](docs/screenshot.png)

- **Left, the tree:** on top, **MACHINE**: each machine's CPU (and its temperature), RAM, swap and GPU, a bar each
  going yellow at 60 % and red at 85 %, as claude-sessions shows its own machine; folded, a line a machine
  ("CPU 23% · RAM 78%"). Each machine's service samples its own, every 2 s while a window wants it, and sends it
  up (below: Machines). Then the sessions, the selected one as a card (model, effort, context use, last turn's tokens),
  the agent's past sessions, then the selected one's model API calls turn by turn (the newest turn first, its
  calls in order; "N earlier calls" reveals 10 more), then its protocol traffic. A click on a section's
  header folds it, a click on the card's row folds its details, and `«` above the chat (Ctrl+Shift+B) hides the
  whole tree. Under the sessions, **HISTORY** lists the agents' other sessions, newest first, every agent's
  together (ACP `session/list`, asked again after turns and by Refresh). An agent with no session open (the
  window's own, or one whose sessions are all closed) is listed by its machine's service, which starts it for that
  alone (`initialize`, `session/list`) and stops it: no session is opened, so none is left behind in the agent's
  history (Hermes: about 1.5 s on the Mac). A click opens one again with its whole
  conversation (`session/load`, which the agent answers by replaying it), to go on with it. Its trash button (on
  hover) deletes one for good after asking, as claude-sessions deletes a recent session: Hermes and OpenClaw
  through their CLI on the agent's machine (`hermes sessions delete`, `openclaw sessions delete`), Claude Code
  over ACP (`session/delete`), by an agent started for that alone when none of its sessions is open. None of them
  can restore one.
- **Middle, the chat:** drawn the way Claude Code draws itself in a terminal. Prompts on a band, `●` replies, one
  line per tool call with its output under `⎿`, thinking folded, permission requests as buttons; a turn ends with
  `✻ Cooked for 2m 17s · done 9:56 PM` (from the times of its prompt and its end, also in a window opened later)
  and a rule above the next prompt. Code blocks are at the chat's size, highlighted with tree-sitter in Zed's Frog
  Green (`assets/frog-green.json`, a copy of the Zed theme; the grammars are listed in Cargo.toml). Under the
  prompt, in its box, the session's pickers (model, effort, edits) and the context used with auto compact
  (below). Its other tab is the session's **trajectory** (below). Replies, prompts, unfolded thinking and a tool's
  whole output can be selected with the mouse; the right-click menu's Copy (or ⌘C, Ctrl+C) copies the selection.
- **Right, the inspector:** opens for the call (or the traffic) picked in the tree, or the record picked in the
  trajectory, on tabs.

Keys, as claude-sessions has them:

| macOS | Linux | |
| --- | --- | --- |
| ⌘K | Ctrl+Shift+K | find a session on any machine: the open ones and the agents' past ones listed so far, by any words of the title, first prompt, folder, machine or agent; ↑ ↓ pick, Enter opens (a past one opens again), Esc closes |
| ⌘J | Ctrl+Shift+J | the next session waiting for an answer, whichever machine it is on (the longest waiting first, round again) |
| Ctrl+Shift+B | Ctrl+Shift+B | the tree hidden or shown |
| ⌘Q | the tray icon's Quit | the app quits (the sessions go on in the service) |

A session that starts waiting for an answer, or finishes a turn, while the window is closed or not in front, sends
a notification titled with its agent and machine ("Hermes on hp"); a click shows the window on that session,
whichever machine it runs on. macOS: the app posts its own (UserNotifications; macOS asks once whether to allow
them), and the Dock icon carries the number of sessions waiting; the bare binary, without its bundle, notifies
through osascript and a click doesn't reach it. Linux: notify-send with a click action, and the count on the
launcher (the Unity launcher entry, which KDE's task manager and Dash to Dock show).

Closing the window keeps the app running while its icon shows: in the menu bar on macOS, with the number of
sessions waiting beside it, and in the panel's tray on Linux (a StatusNotifierItem; with no tray there, closing the
window quits). A click on the icon brings the window back, as do the Dock icon and opening the app again on macOS;
its menu (right click) has Show and Quit.

The window comes back where it was left, at its size (maximized if it was), and the tree at the width it was
dragged to: `window.json` beside the sessions' logs. A window resized gives or takes the room from the chat.

The look (palette, fonts, tree) is the one of [claude-sessions](https://github.com/PrimarchDatNT/claude-sessions):
Google Sans Medium for the interface and RobotoMono Nerd Font Medium for code when installed, the system fonts
otherwise. The chat looks like a terminal: the "Materia Manjaro" profile (`#282828` behind `#EDF0F5`, its 16
colors, the ones Claude Code's Dark Green theme prints with) and RobotoMono Nerd Font Propo Medium at 16. Its
background, text and size are claude-sessions' terminal ones when its `~/.config/claude-sessions/terminal.toml`
sets them (`background`, `foreground`, `font-size`; read, never written, and followed within 2 s when saved; a
bad value or an unknown key keeps the look as it was and says why in the status bar), and the prompt box has a
`#41c77c` border. GPUI on Linux draws a variable font at its default weight, so there the
static instances come first: install them as the family "Google Sans Static" (e.g.
`~/.local/share/fonts/google-sans-static/GoogleSansStatic-Medium.ttf`). While the agent works, a braille spinner
(`⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏`, 80 ms a frame) turns beside "Working…", on running tools and on the API call being waited on, in
green as the text that says something is still going on.

Icons are Papirus, from the installed theme (Papirus-Dark first). The session's is picked as claude-sessions
picks its own: every clue is a candidate and the strongest wins: a topic word in the title (or first prompt), an
installed app's name in it, an icon pinned in claude-sessions on another session of the same project, a word in
the folder's name, the project type (a marker file up to the git root), general topics, then the folder's place.
The client reads `~/.config/claude-sessions/icons.toml` and claude-sessions' pins when they exist (never writes
them, reloads them when saved; an error in the rules keeps the ones before and shows in the status bar), and the
same defaults otherwise (`src/icons.toml`). The folders are looked at on the agent's machine, over its ssh when
remote. An API call shows its tool's icon (terminal, file, web…), the answer a chat icon, a failed call an error
icon, and a dot marks a call one of whose tools failed. Without Papirus the glyph icons stay.

## Sessions live in a service, the window is a client

As in claude-sessions, closing the window doesn't end what runs in it. A small background process, the agent
service (`agent-client daemon`, `src/daemon.rs`), runs on the agent's machine and holds every session: the agent
process, its ACP connection, permission requests waiting for an answer, and a log of all the session's events.
The window only draws. It connects to the service, lists its sessions in the tree (Running, Waiting, Closed as
claude-sessions' pills, `+` for a new one), and shows the selected one from its log, then live.

- Closing the window, updating the app or a crash leave a turn running. The next window shows it as it is, mid-turn
  included, with everything that happened meanwhile. Several windows can follow the same session.
- The window starts the service when none runs. One per user, with a lock. The socket and its log, `agentd.log`,
  are in `$XDG_RUNTIME_DIR/agent-client` (Linux) or `~/Library/Caches/agent-client` (macOS), or in
  `AGENT_CLIENT_DIR`. With no running session and no window left it leaves after a minute.
- A session on another machine (`--host myhost`) runs in that machine's service, which the service here reaches
  with `ssh -T myhost agent-client attach` (`~/.local/bin/agent-client` there, or the path in
  `AGENT_CLIENT_REMOTE`) and mirrors (see Machines). So a session goes on while the laptop sleeps or the network
  drops. The window connects again every 2 s and catches up from the last event it has.
- "Close session" ends a session and its agent process. A running turn asks for a second click first.
- The prompt box's bottom row, as Zed's composer has it (each opens a menu above it; Esc or a click elsewhere
  closes it):
  - **Model, effort and edits** on the left are the session's own options, as the agent lists them (ACP
    `session/set_config_option`), picked between turns. Hermes offers `default` effort only while no level is set.
  - **The context** on the right: used / window once the agent reports it (after the first turn), and **compact**,
    Hermes's automatic compaction: Off, or the share of the window at which it sums up the conversation. The
    bar's mark shows where that falls. Under a 512k window Hermes never compacts below 75%. This is Hermes's
    config on the agent's machine (`hermes config set compression.*`, run by the service beside the agent
    command), so it holds for every session there. "Compact now" in that menu sends `/compress`.
  - A service from an older build can't set these. It is replaced when it restarts.
- The logs are on disk (`src/log.rs`), one folder per session (0700) in `~/.local/state/agent-client/sessions`
  (Linux, or `$XDG_STATE_HOME`), `~/Library/Application Support/agent-client/sessions` (macOS), or
  `AGENT_CLIENT_DIR/sessions`. A service that ends (killed, machine restarted) has its sessions again when it
  starts: closed, with their history. **Continue** under a closed session's chat opens the agent's session again
  with its history (ACP `session/load`) in a new session that takes its place. "Close session" deletes the
  folder; one not used for 14 days is deleted when the service starts (Hermes keeps the conversation: History).
- When a turn ends, its log is folded: the streamed pieces of each message become one message, and the traffic's
  raw `session/update` lines (a copy of each piece) go to a file of their own. A window opening a long session gets
  a few thousand lines instead of hundreds of thousands. Measured with `scripts/bench-log.py` (one turn of 250,000
  streamed pieces, M4): 502,009 lines and 125 MB became 2,257 lines and 3.8 MB; the window opened it in 0.86 s
  instead of 6.4 s (0.26 s of CPU instead of 2.2 s); the service's heap after the turn went from 153 MB to 4.6 MB.
  The traffic panel loads those raw lines from disk when it opens ("the earlier ones coming…"); 250,000 pieces
  are about 80 MB there.
- Protocol: one JSON object per line (`src/proto.rs`). Messages and fields are only ever added, so a window and a
  service from different builds keep talking.
- **The turn guard** (`src/guard.rs`): the service stops a turn that runs past a limit and asks whether to go on.
  A Hermes session once made 304 API calls, about 72.8M input tokens, in two turns with nothing left to do. The
  limits, per turn, in `agents.toml` (read again at each turn's start; 0 is no limit):

  ```toml
  [guard]
  api_calls = 150          # model API requests (Hermes: its API trace)
  tokens = 20000000        # input tokens sent, the cached ones included (Hermes: its API trace)
  minutes = 60             # any agent
  ```

  Past one, the service cancels the turn (as Stop does) and the window says which limit it passed, with
  **Continue** (a new turn, its limits counted anew) and **Continue without limits** (none for that one turn).
  Claude Code and OpenClaw give no API trace: for them only the minutes count.

## Build

A recent stable Rust (1.100 or newer: gpui-pre uses `std::mem::DropGuard`), then:

```sh
cargo build --release
cargo test
```

macOS and Linux (Wayland or X11). On Linux GPUI draws with Vulkan, or with OpenGL where there is no Vulkan; the
headless render ran on an Intel HD 3000 through OpenGL.

To install it as an app:

- macOS: `scripts/install-macos.sh` builds the release and installs **Agent Client.app** in /Applications (or
  ~/Applications), so Spotlight, Launchpad and the Dock have it, with `~/.local/bin/agent-client` a symlink to its
  binary. The app opens a window on the local Hermes in your home folder (`AGENT=...` for another command). It goes
  through a login shell for your PATH, since Finder starts apps with launchd's.
- Linux: copy the binary to `~/.local/bin/agent-client`, then run `scripts/install-linux.sh` (below).
- CachyOS, Arch, Manjaro, from nothing: `scripts/install-cachyos.sh` installs the packages (pacman), Hermes Agent
  (its official installer), the DeepSeek model with its key in `~/.hermes/.env` (asked for), the api-trace plugin,
  and agent-client built from source with its icon and app menu entry. Without a checkout:
  `curl -fsSL https://raw.githubusercontent.com/PrimarchDatNT/agent-client/master/scripts/install-cachyos.sh | bash`.
  `--help` lists the steps it can skip; `--bin FILE` installs a binary built elsewhere instead of building.

### The icon

<img src="assets/app-icon-128.png" width="64" alt="">

On macOS the binary sets its own Dock icon (`assets/app-icon-512.png`, built in). On Linux the window's app id is
`agent-client`: `scripts/install-linux.sh` puts the icon in your hicolor theme and writes a desktop entry for
`~/.local/bin/agent-client` (`BIN=...` for another path) with `~/.local/bin/hermes-acp` named in full (`AGENT=...`),
so launchers list it and its window gets the icon.

The icon is drawn in code, in one set with tre-term's and Claude Sessions': `scripts/app-icon.py` writes it as SVG
and renders the three PNGs in `assets/` with `rsvg-convert`, and the menu bar's (`menubar-icon.png`, `@2x`): the
badge's speech bubble alone, a template image macOS draws in the menu bar's colour.

## Agents

The service runs the agents it finds where it runs (on PATH, `~/.local/bin`, `~/.npm-global/bin`,
`/opt/homebrew/bin`, `/usr/local/bin`):

| Agent | Command | Install, login | What the window shows beyond ACP |
| --- | --- | --- | --- |
| Hermes | `hermes-acp` | Hermes Agent's installer; its model keys in `~/.hermes/.env` | the API trace and Trajectory (its plugin, below), automatic compaction, deleting a past session |
| Claude Code | `claude-agent-acp` | `npm install -g @agentclientprotocol/claude-agent-acp`; Claude Code's own login (`claude auth login`), no API key | its model, effort and permission mode as pickers; deleting a past session |
| OpenClaw | `openclaw acp` | OpenClaw, with its gateway running (or started by a wrapper) | deleting a past session |

Another agent, or another command for one of these, goes in `agents.toml` in the service's config folder
(`~/.config/agent-client/`, or `AGENT_CLIENT_DIR`):

```toml
[[agent]]
id = "claude"                      # an existing id replaces that agent; a new one adds an agent
label = "Claude Code"
kind = "claude"                    # hermes, claude, openclaw, or none: ACP alone
command = ["/opt/homebrew/bin/claude-agent-acp"]

[[agent]]
id = "openclaw"
command = []                       # no command: not offered
```

`+` opens a dialog: the agent, then the folder where it runs (`~` is the home there), with its recent folders
and completions from the disk as you type; Enter starts. What the agents do with permissions is theirs: Hermes
asks before a file edit (not before a shell command), Claude Code by its permission mode, OpenClaw only if its
config asks (`tools.exec.mode`). OpenClaw's past sessions come back as text, without their tool calls.

A Claude Code started from inside a Claude Code session would run as that session's child: agent-client drops
the parent's environment markers (`CLAUDECODE`, `CLAUDE_CODE_*`…) when it starts.

## Machines

The service on this machine also reaches the services of other machines, over ssh, and shows their sessions as
its own: the window talks only to the service here. Those machines need agent-client in `~/.local/bin` (its
service starts when the link asks for it). The machines it reaches: `machines.toml` in the same folder as
`agents.toml`, and the one a window names with `--host`:

```toml
[[machine]]
name = "hp"                                    # reached with `ssh -T hp`

[[machine]]
name = "box"
command = ["ssh", "-p", "2222", "me@box"]      # the prefix that reaches it
```

A session there runs there: the link can drop, the laptop can sleep, and the turn goes on. The link is made again
every 2 s; the session then catches up from where it was, nothing twice. The tree lists the sessions by machine,
each with how it is reached, and `+` picks the machine first, then one of its agents and a folder there.

MACHINE (`src/sysmon.rs`): each service samples its own machine on a thread of its own, only while some window,
or a service that reaches it, asks (`Stats`), and passes on the numbers of the machines it reaches. sysinfo reads
CPU, memory, swap, temperatures and, on macOS, the GPU. On Linux the GPU comes from sysfs instead: sysinfo opens
the Vulkan driver for an Intel GPU, and Mesa's brings LLVM, ~90 MB that stayed in the service (13 MB → 102 MB
measured on the desktop). There its name is the PCI ID list's, an AMD GPU's load and memory are its sysfs files,
and an Intel GPU's load is the engine time in the DRM fdinfo of this user's processes (intel_gpu_top's way); i915
before Gen 8 (the HP's Sandy Bridge) gives none, and no GPU row shows. NVIDIA's still go through sysinfo (NVML).
A service older than v7 there sends no numbers, and is asked none.

Memory, measured 2026-12-20:

| | macOS (M4) | Linux (desktop i5-14400, UHD 730) | Linux (HP i5-2450M) |
| --- | --- | --- | --- |
| the service, idle | 3.2 MB footprint | 12.6 MB RSS | 13.2 MB RSS |
| the service, sampling MACHINE | 4.1 MB | 13.9 MB | 14.1 MB |
| the window, 4 sessions on two machines | 99 MB footprint: 67 MB of it Metal's (drawables, textures), 21 MB heap | | |

(`footprint PID` on macOS, VmRSS on Linux. The window's GPU part is most of it: GPUI's Metal drawables at 2× on a
1440×900 window.)

## Run

```sh
agent-client [--host HOST] [--agent ID] [--cwd DIR] [-- AGENT COMMAND...]
```

New sessions run on HOST (default: this machine), with the agent its service lists as ID (`hermes`, `claude`,
`openclaw`), else AGENT COMMAND, else that service's first agent. On HOST new sessions open in the home there
unless `--cwd` says where. The form of earlier versions still works, and reads as `--host myhost --
hermes-acp` reached with that ssh prefix:

```sh
agent-client --cwd /srv/project -- ssh -T myhost hermes-acp
```

The window shows the most recent session of its machine (else of any machine); opening it starts no session.
With none at all it shows the tree beside "No session open.": MACHINE, the empty SESSIONS with its `+`, HISTORY
(listed without a session, above) to open a past one again, and ⌘K; its New session… button opens the `+`
dialog, the window's agent and DIR picked. `+` opens another, on any machine, of any of its agents.

Enter sends, Shift+Enter starts a new line, Esc stops the turn.

| Option | What it does |
| --- | --- |
| `--host HOST` | new sessions run on HOST, which the service reaches over ssh (see Machines) |
| `--cwd DIR` | new sessions' working directory, on the agent's machine |
| `--agent ID` | new sessions run this agent of the service's (`hermes`, `claude`, `openclaw`, or an id from `agents.toml`) |
| `--no-api-trace` | don't follow the model API trace (see below) |
| `--probe PROMPT [--allow] [--trace FILE]` | no window: send one prompt and print every event; with `--trace`, write the raw JSON-RPC lines (and the API trace) to FILE. Permission requests are cancelled unless `--allow` |
| `--shot OUT.png [--replay FILE]` | build with `--features shot`: render the window headless into a PNG, from a `--trace` file or made-up data (`SHOT_SESSIONS=1`: three sessions; `SHOT_LIVE=1`: this machine's real service; `SHOT_TRAJ=1`: the Trajectory tab, `SHOT_PICK=N` its Nth record (or the first whose label has that text) opened on tab `SHOT_TAB=N`, `SHOT_NOTOOLS=1` tool runs hidden; `SHOT_CLICK=X,Y[;X,Y…]` clicks there before the PNG, a step `key:cmd-k` presses a key, `find:TEXT` types in ⌘K's field, `drag:X,Y-X,Y` drags the left button (a selection), `right:X,Y` right-clicks, `wheel:X,Y,DY` scrolls; `SHOT_CLIPBOARD=1` prints what was copied; `SHOT_AGENT=CMD` the agent of `SHOT_LIVE`'s new sessions; `SHOT_HISTORY=1` two agents' past sessions; `SHOT_NEW=FOLDER` the new-session dialog; `SHOT_MACHINES=1` sessions on two machines; `SHOT_HOST=HOST` the machine of `SHOT_LIVE`'s sessions) |
| `daemon` | the agent service (the window starts it) |
| `attach` | stdin and stdout joined to this machine's service, starting it if needed (what another machine's service runs over ssh) |

## The model API trace (Hermes)

ACP carries the agent's output, not its requests to the model. These come from a Hermes plugin in
[`hermes-plugin/api-trace`](hermes-plugin/api-trace). It registers observer hooks and writes one JSON line per
turn, model request, response, error and tool run to `<hermes home>/plugin-data/api-trace/events.jsonl`.

- The file is mode 0600. Past 64 MB it is renamed to `events.1.jsonl`, so at most two files are kept.
- Text goes through Hermes's secret redaction (`security.redact_secrets` decides).
- A request line carries only the messages that changed since the session's previous request. It carries the
  system prompt only when that changed.

Install it on the machine where Hermes runs:

```sh
cp -r hermes-plugin/api-trace ~/.hermes/plugins/
hermes plugins doctor ~/.hermes/plugins/api-trace --ci
hermes plugins enable api-trace          # the running gateway picks it up
```

The plugin records every Hermes session on that machine, not only this client's. `hermes plugins disable
api-trace` stops it.

Once a session is open, the service follows the file with `tail -F` beside it, on the agent's machine, and logs
the session's own lines with its other events. The follower stops with the session.

## The trajectory

The Trajectory tab, beside Chat, lays the API trace out after the Trajectory view of
[deepseek-harness](https://github.com/deepseek-ai/deepseek-harness):

![The Trajectory tab: the timing overview, the ledger turn by turn, a request's timing in the inspector](docs/trajectory.png)

- **The ledger:** a header per turn (requests, tool runs and how many failed, time, tokens), then the turn's
  records in log order: the user's prompt, then for each model request what went into it and what it did. The
  system prompt and tools where they first show or change (SYSTEM: "Initial system prompt", "System prompt
  updated", which parts changed, tools added or removed); anything else that came into the prompt, a steering
  message the user sent mid-turn or text Hermes put around the prompt (CONTEXT); the request (`Request #n`,
  numbered across the session; what came back and its tokens); under it the tool runs it asked for (arguments →
  result, duration). Failed records are red.
- **The timing overview:** the same records on a time axis. Requests on one lane, each split into the wait for
  its first token and the decoding; tool runs below, parallel ones stacked. Turns start at a rule. Idle time over
  2 s (mostly the user away between turns) is cut down to a sliver, unless Real time is on. Hover a bar for its
  exact timing, click it to open its record.
- **The toolbar:** Real time, fold every turn (or click a turn's header), hide the tool runs (a request then
  counts them), and search. The search goes through everything a record holds, not only what its row shows.
- **The inspector** opens a record on tabs. A request: Response (reasoning, text, tool calls, error), Request
  (the messages new since the request before it, the tools on offer), System (the prompt and tools in force, what
  changed), Timing (sent at, time to first token, decoding, tokens per second, token use and cache hit, the
  session's tokens so far). A tool run: Result and Timing. A CONTEXT record: the message and its raw JSON.
- **A SYSTEM record**, as harness shows one. The prompt is read by source: it is cut at its headings (and at
  Hermes's profile and timestamp lines), each part under its name in code type. Update (not for the first
  prompt) lists the parts that changed, each as a line diff, added green and removed red, then the tools added
  and removed. System prompt shows every part in force; Tools the catalog, a row per tool that opens to its whole
  description and parameters (traces from before the plugin recorded `tool_defs` have the names only).

A record still in flight has a start and no end: the overview marks where it started and the ledger says
"running", with no duration made up. The ledger follows new records until you scroll up.

## Code

| File | What it holds |
| --- | --- |
| `src/daemon.rs` | the agent service: sessions, `attach` |
| `src/agents/` | the agents it runs: found or in `agents.toml`, what each has; a driver per kind (`hermes.rs`, `claude.rs`, `openclaw.rs`) |
| `src/folders.rs` | folder suggestions for `+`, run where the agents are |
| `src/machines.rs` | the other machines' services: the links, their sessions mirrored here |
| `src/log.rs` | a session's log: on disk, folded at the end of each turn |
| `src/guard.rs` | the turn guard: a turn's limits, counted in the service |
| `src/sysmon.rs` | a machine's load for MACHINE, sampled by its service |
| `src/proto.rs` | what the window and the service say to each other |
| `src/hub.rs` | the window's connection to the service, its session list |
| `src/acp.rs` | the ACP connection on a thread of its own |
| `src/thread.rs` | the conversation built from session updates |
| `src/api.rs` | the API trace: following it and folding it into calls |
| `src/trajectory.rs` | the trace as a ledger of records, the time axis, the inspector's tabs |
| `src/ui.rs` | the window |
| `src/find.rs` | ⌘K's search and ⌘J's next waiting session |
| `src/winstate.rs` | the window's place, size and tree width, kept |
| `src/notify.rs` | notifications and the waiting count on the app's icon |
| `src/tray.rs` | the tray icon (Linux) and the menu bar icon (macOS): the window shown again, quit |
| `src/ui/ledger.rs` | the Trajectory tab: toolbar, timing overview, ledger |
| `src/style.rs` | palette and fonts |
| `src/icons.rs`, `src/icons.toml` | Papirus icons and claude-sessions' icon rules |
| `src/shot.rs` | the headless render |
| `scripts/app-icon.py`, `assets/` | the app icon: how it is made, the PNGs |
| `scripts/install-macos.sh` | Agent Client.app, on macOS |
| `scripts/install-linux.sh` | the icon and a desktop entry, on Linux |
| `scripts/install-cachyos.sh` | Hermes and agent-client on CachyOS/Arch/Manjaro, packages included |
| `scripts/nodes-check.py` | a session on another service: the link cut mid-turn (a minute, two services here; or ssh to a real machine), then every event once, in order |
| `scripts/history-check.py` | HISTORY with no session open: two services here (one as another machine), each lists a stand-in agent's past sessions and deletes one, no session opened, no agent left running |
| `scripts/agents-check.py` | each agent checked through a service of its own: prompt, permission allowed and denied, cancel, catch-up, History, close, deleting the test session |
| `scripts/bench-log.py`, `scripts/fake-agent.py` | the log measured: a service of its own (`AGENT_CLIENT_DIR`), a stand-in agent streaming N pieces (`slow N` for a long turn, `ask …` for a permission request; `FAKE_AGENT_STORE=FILE` keeps its sessions there, listed and deleted), the window opening it, a restart |

## License

GPL-3.0-or-later, see [LICENSE](LICENSE).
