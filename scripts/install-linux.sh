#!/bin/sh
# Linux: the app icon (assets/app-icon.png, the 1024 px master scripts/app-icon.py makes) into the user's hicolor
# theme at the usual sizes, and a desktop entry, so launchers list the app and its window (app_id agent-client)
# gets the icon. PNG only, as claude-sessions installs its own. Needs rsvg-convert (it resizes through a wrapper
# SVG). The entry runs BIN (default ~/.local/bin/agent-client) in $HOME with the local hermes-acp: AGENT, by default
# ~/.local/bin/hermes-acp named in full (a desktop session's PATH may not have ~/.local/bin).
set -e
cd "$(dirname "$0")/.."
BIN="${BIN:-$HOME/.local/bin/agent-client}"
AGENT="${AGENT:-$HOME/.local/bin/hermes-acp}"
[ -x "$AGENT" ] || AGENT=hermes-acp
DATA="${XDG_DATA_HOME:-$HOME/.local/share}"
ICONS="$DATA/icons/hicolor"
T="$(mktemp -d)"
{
  printf '<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="1024" height="1024" viewBox="0 0 1024 1024"><image width="1024" height="1024" xlink:href="data:image/png;base64,'
  base64 <assets/app-icon.png | tr -d '\n'
  printf '"/></svg>\n'
} >"$T/agent-client.svg"
for s in 16 24 32 48 64 128 256 512; do
  mkdir -p "$ICONS/${s}x${s}/apps"
  rsvg-convert -w $s -h $s "$T/agent-client.svg" -o "$ICONS/${s}x${s}/apps/agent-client.png"
done
rm -rf "$T"
command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -qtf "$ICONS" 2>/dev/null || true
mkdir -p "$DATA/applications"
cat >"$DATA/applications/agent-client.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Agent Client (Hermes)
Comment=Chat with Hermes over ACP, beside its model API trace and trajectory
Exec="$BIN" --cwd "$HOME" -- "$AGENT"
Icon=agent-client
Terminal=false
Categories=Development;
StartupWMClass=agent-client
EOF
command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$DATA/applications" 2>/dev/null || true
echo "icon in $ICONS, entry in $DATA/applications/agent-client.desktop"
