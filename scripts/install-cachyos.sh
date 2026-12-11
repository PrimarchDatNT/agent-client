#!/usr/bin/env bash
# CachyOS (or Arch, Manjaro): installs Hermes Agent and agent-client for this user, so the app menu has
# "Agent Client (Hermes)" chatting with the local Hermes.
#
#   scripts/install-cachyos.sh [options]                  # from a checkout
#   curl -fsSL https://raw.githubusercontent.com/PrimarchDatNT/agent-client/master/scripts/install-cachyos.sh | bash
#   ... | bash -s -- --no-packages                        # options through curl
#
# Steps, each one skippable:
#   1. packages (sudo pacman -S --needed): build tools, rustup (unless rustup or cargo is there), the libraries GPUI
#      uses, Mesa and Vulkan, RobotoMono Nerd Font, Papirus icons, librsvg (for the icon)
#   2. Hermes Agent with its official installer: ~/.hermes, its commands in ~/.local/bin, hermes-acp included.
#      Left alone when `hermes` is installed already (--update-hermes runs `hermes update` then)
#   3. the model: DeepSeek (deepseek-v4-pro), its key in ~/.hermes/.env (mode 600), asked for when it is neither
#      there nor in DEEPSEEK_API_KEY. In .env rather than the shell's rc: hermes-acp started from the app menu
#      or over ssh reads no rc, and its turns would fail with "No usable credentials"
#   4. the api-trace plugin (hermes-plugin/api-trace) in ~/.hermes/plugins, enabled: the client's "API calls"
#      and Trajectory tabs
#   5. agent-client built from source (or --bin FILE) into ~/.local/bin/agent-client, then
#      scripts/install-linux.sh: the icon and the desktop entry. It needs Rust 1.100 or newer: rustup's is
#      updated to the latest stable when older, and Arch's rust package, when older, is replaced by rustup
#
# Options:
#   --no-packages    skip step 1 (no sudo)
#   --no-hermes      skip steps 2 to 4
#   --update-hermes  run `hermes update` when Hermes is installed already
#   --no-model       leave Hermes' model as it is (choose one later: hermes model)
#   --deepseek       set the DeepSeek model even when ~/.hermes/.env has its key already
#   --with-browser   let the Hermes installer add Chromium (skipped by default, it is large;
#                    later: hermes pm install chromium)
#   --no-client      skip step 5
#   --bin FILE       install this agent-client binary instead of building one (built on a faster machine)
#   --jobs N         cargo jobs (default: one per 2 GB of memory, at most one per CPU)
#   --src DIR        where agent-client is cloned when this isn't run from a checkout
#                    (default ~/.local/src/agent-client)
set -euo pipefail

REPO_URL=https://github.com/PrimarchDatNT/agent-client.git
HERMES_INSTALLER=https://hermes-agent.nousresearch.com/install.sh
MODEL=deepseek-v4-pro PROVIDER=deepseek BASE_URL=https://api.deepseek.com/v1
MIN_RUST=1.100.0  # gpui-pre uses std::mem::DropGuard, stable since 1.100 (Cargo.toml's rust-version)

packages=1 hermes=1 update_hermes=0 model=1 deepseek=0 browser=0 client=1 bin="" jobs="" src=""
while [ $# -gt 0 ]; do
    case "$1" in
        --no-packages) packages=0 ;;
        --no-hermes) hermes=0 ;;
        --update-hermes) update_hermes=1 ;;
        --no-model) model=0 ;;
        --deepseek) deepseek=1 ;;
        --with-browser) browser=1 ;;
        --no-client) client=0 ;;
        --bin) bin=${2:?--bin needs a file}; shift ;;
        --jobs) jobs=${2:?--jobs needs a number}; shift ;;
        --src) src=${2:?--src needs a folder}; shift ;;
        -h|--help) sed -n '2,/^set -euo/p' "$0" | sed '$d; s/^# \{0,1\}//'; exit 0 ;;
        *) echo "unknown option: $1 (see --help)" >&2; exit 2 ;;
    esac
    shift
done

say() { printf '\n\033[1;32m==>\033[0m %s\n' "$*"; }
note() { printf '    %s\n' "$*"; }
die() { printf '\033[1;31merror:\033[0m %s\n' "$*" >&2; exit 1; }
rust_version() { rustc --version 2>/dev/null | awk '{print $2}'; }
rust_new_enough() {
    local v; v=$(rust_version)
    [ -n "$v" ] && [ "$(printf '%s\n%s\n' "$MIN_RUST" "$v" | sort -V | head -1)" = "$MIN_RUST" ]
}
# A Rust that builds agent-client: rustup's stable, updated when older than MIN_RUST; Arch's rust package, when
# older, replaced by rustup (which provides rust and cargo, so packages that need them stay satisfied)
ensure_rust() {
    rust_new_enough && return 0
    local have; have=$(rust_version); have=${have:-none}
    if command -v rustup >/dev/null; then
        say "Rust $have is older than $MIN_RUST: rustup update stable"
        rustup update stable
        rustup default stable
    elif command -v cargo >/dev/null; then
        [ "$packages" = 1 ] || die "Rust $have is older than $MIN_RUST, which agent-client needs: replace it with rustup (sudo pacman -S rustup; rustup default stable), or run without --no-packages"
        say "Rust $have (pacman's rust) is older than $MIN_RUST: replacing it with rustup"
        # --ask=4 answers yes to removing the conflicting rust package
        sudo pacman -S --needed --noconfirm --ask=4 rustup
        hash -r
        rustup default stable
    else
        die "no Rust: install rustup (sudo pacman -S rustup; rustup default stable), or run without --no-packages"
    fi
    hash -r
    rust_new_enough || die "Rust $(rust_version) is still older than $MIN_RUST (check which rustc comes first on PATH: $(command -v rustc))"
}

[ "$(id -u)" -ne 0 ] || die "run this as your own user, not root (it asks sudo for pacman only)"
command -v pacman >/dev/null || die "pacman not found: this script is for CachyOS, Arch or Manjaro"
export PATH="$HOME/.local/bin:$HOME/.cargo/bin:$PATH"
HERMES_HOME="${HERMES_HOME:-$HOME/.hermes}"
hermes_cmd="$HOME/.local/bin/hermes"
if [ -n "$bin" ]; then
    [ -f "$bin" ] || die "--bin: no file $bin"
    bin=$(cd "$(dirname "$bin")" && pwd)/$(basename "$bin")
fi

# The checkout this runs from, if any (piped through curl there is none)
repo=""
here=$(cd "$(dirname "${BASH_SOURCE[0]:-.}")" 2>/dev/null && pwd || true)
if [ -n "$here" ] && [ -f "$here/../Cargo.toml" ] && grep -q '^name = "agent-client"' "$here/../Cargo.toml"; then
    repo=$(cd "$here/.." && pwd)
fi

# ---- 1. packages
if [ "$packages" = 1 ]; then
    say "Packages (sudo pacman)"
    pkgs=(base-devel git curl pkgconf libxcb libxkbcommon libxkbcommon-x11 wayland libglvnd mesa vulkan-icd-loader
          fontconfig freetype2 ttf-roboto-mono-nerd noto-fonts papirus-icon-theme librsvg desktop-file-utils)
    # rustup rather than Arch's rust: it gets the latest stable, which agent-client may need before the distro has it
    if [ "$client" = 1 ] && [ -z "$bin" ] && ! command -v cargo >/dev/null && ! command -v rustup >/dev/null; then
        pkgs+=(rustup)
    fi
    # no -Syu here: upgrading the whole system is yours to choose. On a stale package database pacman can't
    # fetch old versions and stops: then upgrade first.
    sudo pacman -S --needed --noconfirm "${pkgs[@]}" ||
        die "pacman failed; if it couldn't fetch packages, run 'sudo pacman -Syu' first, then this again"
fi

# ---- the agent-client source: needed for the plugin (step 4) and the build (step 5)
if { [ "$hermes" = 1 ] || [ "$client" = 1 ]; } && [ -z "$repo" ]; then
    repo=${src:-$HOME/.local/src/agent-client}
    if [ -d "$repo/.git" ]; then
        say "agent-client source: updating $repo"
        git -C "$repo" pull --ff-only
    else
        say "agent-client source: cloning into $repo"
        mkdir -p "$(dirname "$repo")"
        git clone --depth 1 "$REPO_URL" "$repo"
    fi
fi

# ---- 2. Hermes
if [ "$hermes" = 1 ]; then
    if [ -x "$hermes_cmd" ]; then
        say "Hermes is installed already ($("$hermes_cmd" --version 2>/dev/null | head -1))"
        if [ "$update_hermes" = 1 ]; then "$hermes_cmd" update; fi
    else
        say "Hermes Agent: official installer ($HERMES_INSTALLER)"
        args=(--non-interactive --skip-computer-use)
        [ "$browser" = 1 ] || args+=(--skip-browser)
        curl -fsSL "$HERMES_INSTALLER" | bash -s -- "${args[@]}"
    fi
    [ -x "$hermes_cmd" ] || die "the Hermes installer left no $hermes_cmd (its log: $HERMES_HOME/logs/install.log)"
    [ -x "$HOME/.local/bin/hermes-acp" ] || die "no ~/.local/bin/hermes-acp after the Hermes install"

    # ---- 3. the model
    if [ "$model" = 1 ]; then
        env_file=$("$hermes_cmd" config env-path 2>/dev/null | tail -1)
        env_file=${env_file:-$HERMES_HOME/.env}
        key=${DEEPSEEK_API_KEY:-}
        if [ -z "$key" ] && ! grep -q '^DEEPSEEK_API_KEY=.' "$env_file" 2>/dev/null && (exec </dev/tty) 2>/dev/null; then
            printf '\nDeepSeek API key for Hermes (%s), empty to skip: ' "$MODEL" >/dev/tty
            IFS= read -rs key </dev/tty || key=""
            printf '\n' >/dev/tty
        fi
        if [ -n "$key" ]; then
            say "Model: DeepSeek, key in $env_file"
            mkdir -p "$(dirname "$env_file")"
            ( umask 077
              touch "$env_file"
              grep -v '^DEEPSEEK_API_KEY=' "$env_file" > "$env_file.tmp" || true
              printf 'DEEPSEEK_API_KEY=%s\n' "$key" >> "$env_file.tmp"
              mv -f "$env_file.tmp" "$env_file" )
            chmod 600 "$env_file"
            deepseek=1
        fi
        unset key
        if [ "$deepseek" = 1 ]; then
            "$hermes_cmd" config set model.default "$MODEL" >/dev/null
            "$hermes_cmd" config set model.provider "$PROVIDER" >/dev/null
            "$hermes_cmd" config set model.base_url "$BASE_URL" >/dev/null
            note "model: $MODEL via $PROVIDER"
        elif ! grep -q '^DEEPSEEK_API_KEY=.' "$env_file" 2>/dev/null; then
            note "no model key set: choose a model and its key later with: hermes model"
        fi
    fi

    # ---- 4. the api-trace plugin
    say "Hermes plugin api-trace"
    plugins="$HERMES_HOME/plugins"
    mkdir -p "$plugins"
    rm -rf "$plugins/api-trace"
    cp -r "$repo/hermes-plugin/api-trace" "$plugins/api-trace"
    # disable, then enable: a running gateway loads the new code only so
    "$hermes_cmd" plugins disable api-trace >/dev/null 2>&1 || true
    "$hermes_cmd" plugins enable api-trace >/dev/null
    note "enabled; it writes $HERMES_HOME/plugin-data/api-trace/events.jsonl"
fi

# ---- 5. agent-client
if [ "$client" = 1 ]; then
    if [ -z "$bin" ]; then
        ensure_rust
        if [ -z "$jobs" ]; then
            mem_gb=$(awk '/^MemTotal:/ {print int($2 / 1048576)}' /proc/meminfo)
            jobs=$(( mem_gb / 2 )); [ "$jobs" -ge 1 ] || jobs=1
            [ "$jobs" -le "$(nproc)" ] || jobs=$(nproc)
        fi
        say "Building agent-client (Rust $(rust_version), $jobs jobs; the first build takes a while)"
        ( cd "$repo" && nice -n 10 cargo build --release --locked -j "$jobs" )
        bin="$repo/target/release/agent-client"
    fi
    say "Installing agent-client"
    mkdir -p "$HOME/.local/bin"
    # a new file rather than one written over: a running service keeps its old one
    install -m 755 "$bin" "$HOME/.local/bin/agent-client.new"
    mv -f "$HOME/.local/bin/agent-client.new" "$HOME/.local/bin/agent-client"
    note "$HOME/.local/bin/agent-client"
    BIN="$HOME/.local/bin/agent-client" sh "$repo/scripts/install-linux.sh" | sed 's/^/    /'
fi

say "Done"
[ "$client" = 0 ] || note "Open \"Agent Client (Hermes)\" from the app menu, or: agent-client --cwd ~ -- ~/.local/bin/hermes-acp"
[ "$hermes" = 0 ] || note "Hermes in a terminal: hermes (a new shell has ~/.local/bin on PATH)"
fc-list : family 2>/dev/null | grep "Google Sans" >/dev/null ||
    note "Optional: the interface font is Google Sans (not packaged; static instances as \"Google Sans Static\" in ~/.local/share/fonts); Noto Sans is used meanwhile"
