# agent-client

A small native chat client for [ACP](https://agentclientprotocol.com) agents, written with
[GPUI](https://www.gpui.rs) (the UI framework of Zed). Hermes Agent comes first: it is the agent it has been tested with.

Beside the chat it shows what the agent does with the model: every API request of a turn, with the messages it
sent (only the new ones), the system prompt, the reasoning and text that came back, token use, timing, and the
tools that ran. The raw ACP traffic is there too.

![agent-client: the session and its API calls on the left, the chat, one call opened on the right](docs/screenshot.png)

- **Left, the tree:** the sessions, the selected one as a card (model, effort, context use, last turn's tokens),
  then its model API calls turn by turn, then its protocol traffic.
- **Middle, the chat:** drawn the way Claude Code draws itself in a terminal. Prompts on a band, `●` replies, one
  line per tool call with its output under `⎿`, thinking folded, permission requests as buttons.
- **Right, the inspector:** opens for the call (or the traffic) picked in the tree.

The look (palette, fonts, tree) is the one of [claude-sessions](https://github.com/PrimarchDatNT/claude-sessions):
Google Sans Medium for the interface and RobotoMono Nerd Font Medium for the chat, its input and code when
installed, the system fonts otherwise. GPUI on Linux draws a variable font at its default weight, so there the
static instances come first: install them as the family "Google Sans Static" (e.g.
`~/.local/share/fonts/google-sans-static/GoogleSansStatic-Medium.ttf`). While the agent works, a braille spinner
(`⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏`, 80 ms a frame) turns beside "Working…", on running tools and on the API call being waited on.

Icons are Papirus, from the installed theme (Papirus-Dark first). The session's is picked by claude-sessions'
rules: the project type of its folder, then words of its title (or first prompt), then the folder's place. The
client reads `~/.config/claude-sessions/icons.toml` when it exists (never writes it, reloads it when saved), and
the same defaults otherwise (`src/icons.toml`). The folder is looked at on the agent's machine, over its ssh when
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
  `AGENT_CLIENT_DIR`. With no session and no window left it leaves after a minute.
- For an agent behind ssh (`-- ssh -T myhost hermes-acp`), the service runs on that host. The window reaches it
  with `ssh -T myhost agent-client attach` (`~/.local/bin/agent-client` there, or the path in
  `AGENT_CLIENT_REMOTE`). So a session goes on while the laptop sleeps or the network drops. The window connects
  again every 2 s and catches up from the last event it has.
- "Close session" ends a session and its agent process. A running turn asks for a second click first.
- The logs are in memory. A service that ends (killed, machine restarted) takes its sessions with it, and Hermes
  keeps the conversations.
- Protocol: one JSON object per line (`src/proto.rs`). Messages and fields are only ever added, so a window and a
  service from different builds keep talking.

## Build

A recent stable Rust (1.88 or newer), then:

```sh
cargo build --release
cargo test
```

macOS and Linux (Wayland or X11). On Linux GPUI draws with Vulkan, or with OpenGL where there is no Vulkan; the
headless render ran on an Intel HD 3000 through OpenGL.

## Run

```sh
agent-client [--cwd DIR] [-- AGENT COMMAND...]
```

The agent command defaults to `hermes-acp`. To run the agent on another machine, put ssh in front of it. That
machine needs agent-client too, for its service:

```sh
agent-client --cwd /srv/project -- ssh -T myhost hermes-acp
```

The window opens the service's most recent session, or one in DIR when there is none. `+` opens another in the
selected session's folder.

Enter sends, Shift+Enter starts a new line, Esc stops the turn.

| Option | What it does |
| --- | --- |
| `--cwd DIR` | the first session's working directory, on the agent's machine |
| `--no-api-trace` | don't follow the model API trace (see below) |
| `--probe PROMPT [--allow] [--trace FILE]` | no window: send one prompt and print every event; with `--trace`, write the raw JSON-RPC lines (and the API trace) to FILE. Permission requests are cancelled unless `--allow` |
| `--shot OUT.png [--replay FILE]` | build with `--features shot`: render the window headless into a PNG, from a `--trace` file or made-up data (`SHOT_SESSIONS=1`: three sessions; `SHOT_LIVE=1`: this machine's real service) |
| `daemon` | the agent service (the window starts it) |
| `attach` | stdin and stdout joined to this machine's service, starting it if needed (what the window runs over ssh) |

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

## Code

| File | What it holds |
| --- | --- |
| `src/daemon.rs` | the agent service: sessions, their logs, `attach` |
| `src/proto.rs` | what the window and the service say to each other |
| `src/hub.rs` | the window's connection to the service, its session list |
| `src/acp.rs` | the ACP connection on a thread of its own |
| `src/thread.rs` | the conversation built from session updates |
| `src/api.rs` | the API trace: following it and folding it into calls |
| `src/ui.rs` | the window |
| `src/style.rs` | palette and fonts |
| `src/icons.rs`, `src/icons.toml` | Papirus icons and claude-sessions' icon rules |
| `src/shot.rs` | the headless render |

## License

GPL-3.0-or-later, see [LICENSE](LICENSE).
