#!/bin/sh
# macOS: builds the release and installs it for this user as "Agent Client.app" (in /Applications, or
# ~/Applications when that isn't writable), so Spotlight, Launchpad and the Dock have it, with
# ~/.local/bin/agent-client a symlink to the binary inside (the command line and the app run one copy).
# The app opens a window on the local Hermes (AGENT, default ~/.local/bin/hermes-acp) in $HOME.
set -e
cd "$(dirname "$0")/.."
cargo build --release

APPS=/Applications
[ -w "$APPS" ] || APPS="$HOME/Applications"
APP="$APPS/Agent Client.app"
AGENT="${AGENT:-$HOME/.local/bin/hermes-acp}"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
# a new file rather than one written over: a window or service still running keeps its old one (macOS kills a
# process whose signed code changes under it), and the window sees the new build and offers a restart
rm -f "$APP/Contents/MacOS/agent-client"
cp target/release/agent-client "$APP/Contents/MacOS/agent-client"

# Finder starts an app in / with launchd's PATH: the launcher goes through a login shell for the user's PATH
# (the agent's tools need it), puts ~/.local/bin first, and names the folder and the agent
cat >"$APP/Contents/MacOS/agent-client-app" <<EOF
#!/bin/sh
exec /bin/zsh -lc 'export PATH="\$HOME/.local/bin:\$PATH"; exec "\$@"' zsh "\$(dirname "\$0")/agent-client" --cwd "\$HOME" -- "$AGENT"
EOF
chmod +x "$APP/Contents/MacOS/agent-client-app"

SET="$(mktemp -d)/AppIcon.iconset"
mkdir -p "$SET"
for s in 16 32 128 256 512; do
  sips -z $s $s assets/app-icon.png --out "$SET/icon_${s}x${s}.png" >/dev/null
  sips -z $((s * 2)) $((s * 2)) assets/app-icon.png --out "$SET/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$SET" -o "$APP/Contents/Resources/AppIcon.icns"
rm -rf "$(dirname "$SET")"

VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
cat >"$APP/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Agent Client</string>
  <key>CFBundleDisplayName</key><string>Agent Client</string>
  <key>CFBundleIdentifier</key><string>local.agent-client</string>
  <key>CFBundleExecutable</key><string>agent-client-app</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
EOF
codesign --force --sign - "$APP" >/dev/null 2>&1 || true
touch "$APP"
# refresh Launch Services so Spotlight and Launchpad show the name and icon
/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$APP" >/dev/null 2>&1 || true

mkdir -p "$HOME/.local/bin"
ln -sf "$APP/Contents/MacOS/agent-client" "$HOME/.local/bin/agent-client"
echo "installed: $APP, ~/.local/bin/agent-client → its binary; open it with: open -a 'Agent Client'"
