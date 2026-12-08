# agent-client

A small native chat client for [ACP](https://agentclientprotocol.com) agents, written with
[GPUI](https://www.gpui.rs) (the UI framework of Zed). Hermes Agent comes first: it is the agent it has been tested with.

Beside the chat it shows what the agent does with the model: every API request of a turn, with the messages it
sent (only the new ones), the system prompt, the reasoning and text that came back, token use, timing, and the
tools that ran. The raw ACP traffic is there too.

![agent-client: the session and its API calls on the left, the chat, one call opened on the right](docs/screenshot.png)

- **Left, the tree:** the session as a card (model, effort, context use, last turn's tokens), then the model API
  calls of each turn, then the protocol traffic.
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

The agent command defaults to `hermes-acp`. To run the agent on another machine, put ssh in front of it:

```sh
agent-client --cwd /srv/project -- ssh -T myhost hermes-acp
```

Enter sends, Shift+Enter starts a new line, Esc stops the turn.

| Option | What it does |
| --- | --- |
| `--cwd DIR` | the session's working directory, on the agent's machine |
| `--no-api-trace` | don't follow the model API trace (see below) |
| `--probe PROMPT [--allow] [--trace FILE]` | no window: send one prompt and print every event; with `--trace`, write the raw JSON-RPC lines (and the API trace) to FILE. Permission requests are cancelled unless `--allow` |
| `--shot OUT.png [--replay FILE]` | build with `--features shot`: render the window headless into a PNG, from a `--trace` file or made-up data |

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

Once its session is open, the client follows the file with `tail -F` on the agent's machine. When the agent runs
through ssh, that goes over the same ssh. Only the session's own lines come back, filtered on the agent's side.
The follower stops when the client exits.

## Code

| File | What it holds |
| --- | --- |
| `src/acp.rs` | the ACP connection on a thread of its own |
| `src/thread.rs` | the conversation built from session updates |
| `src/api.rs` | the API trace: following it and folding it into calls |
| `src/ui.rs` | the window |
| `src/style.rs` | palette and fonts |
| `src/icons.rs`, `src/icons.toml` | Papirus icons and claude-sessions' icon rules |
| `src/shot.rs` | the headless render |

## License

GPL-3.0-or-later, see [LICENSE](LICENSE).
