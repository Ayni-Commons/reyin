#!/bin/zsh
# Builds the Reyin editor for the iOS simulator (or, with --device, unsigned for a device).
#
#   packaging/ios/build.sh [--device]
#
# Development only: no Apple account, certificate or key is used. The app gets an ad hoc
# signature (identity "-"), which the simulator accepts. Prints the path of the .app.
#
# Needs rustup's toolchain first on PATH (Homebrew's rustc has no iOS targets), `dx`, Xcode.
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
export PATH="$HOME/.rustup/toolchains/1.99.1-aarch64-apple-darwin/bin:$PATH"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$root/target}"

target=aarch64-apple-ios-sim
sdk=iphonesimulator
if [[ "${1:-}" == "--device" ]]; then
  target=aarch64-apple-ios
  sdk=iphoneos
fi

# `dx` reads `Dioxus.toml` from the crate's folder. Put the iOS one there for this build only.
# The original (an untracked local file of the owner) is moved aside and put back on exit. If a
# hard kill left the moved-aside copy behind, stop: starting again would overwrite the original.
crate="$root/crates/reyin-editor-ui"
config="$crate/Dioxus.toml"
kept="$config.before-ios-build"
if [[ -e "$kept" ]]; then
  echo "Found $kept, left by an interrupted build." >&2
  echo "It holds your own Dioxus.toml. Move it back to $config (or delete it), then run again." >&2
  exit 1
fi
had_config=0
work=""
cleaned=0
# Runs once, from the EXIT trap only. INT and TERM just exit, which runs it; a second run would
# delete the Dioxus.toml the first run put back.
cleanup() {
  (( cleaned )) && return 0
  cleaned=1
  if [[ -n "$work" ]]; then rm -rf "$work"; fi
  if [[ -e "$kept" ]]; then
    rm -f "$config"
    mv "$kept" "$config"
  elif [[ "$had_config" == 0 ]]; then
    rm -f "$config"
  fi
  return 0
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
if [[ -e "$config" ]]; then
  mv "$config" "$kept"
  had_config=1
fi
cp "$root/packaging/ios/Dioxus.ios.toml" "$config"

# Remove an older .app first, so a stale simulator or device build is never picked up.
apps_dir="$CARGO_TARGET_DIR/dx/reyin-editor-ui"
rm -rf "$apps_dir"/*/ios/*.app(N)

cd "$root"
dx build --ios --package reyin-editor-ui --no-default-features --features mobile --target "$target"

# The newest .app of this crate (no pipe, so no SIGPIPE under pipefail).
apps=("$apps_dir"/*/ios/*.app(N/om))
app="${apps[1]:-}"
[[ -n "$app" ]] || { echo "no .app found under $apps_dir" >&2; exit 1; }

# The icons: one asset catalog built from the brand files in packaging/icons/ios.
work="$(mktemp -d)"
catalog="$work/Assets.xcassets/AppIcon.appiconset"
mkdir -p "$catalog"
icons="$root/packaging/icons/ios"
cp "$icons/AppIcon-1024.png" "$icons/AppIcon-1024-dark.png" "$icons/AppIcon-1024-tinted.png" "$catalog/"
cat > "$catalog/Contents.json" <<'JSON'
{
  "images": [
    { "filename": "AppIcon-1024.png", "idiom": "universal", "platform": "ios", "size": "1024x1024" },
    { "appearances": [{ "appearance": "luminosity", "value": "dark" }], "filename": "AppIcon-1024-dark.png", "idiom": "universal", "platform": "ios", "size": "1024x1024" },
    { "appearances": [{ "appearance": "luminosity", "value": "tinted" }], "filename": "AppIcon-1024-tinted.png", "idiom": "universal", "platform": "ios", "size": "1024x1024" }
  ],
  "info": { "author": "xcode", "version": 1 }
}
JSON
echo '{ "info": { "author": "xcode", "version": 1 } }' > "$work/Assets.xcassets/Contents.json"
xcrun actool "$work/Assets.xcassets" --compile "$app" --platform "$sdk" \
  --minimum-deployment-target 17.0 --app-icon AppIcon --target-device iphone --target-device ipad \
  --output-partial-info-plist "$work/icons.plist" > "$work/actool.log" 2>&1 \
  || { cat "$work/actool.log" >&2; exit 1; }
/usr/libexec/PlistBuddy -c "Merge $work/icons.plist" "$app/Info.plist"

# Ad hoc signature (no identity, no certificate): the bundle changed after `dx` signed it.
codesign --force --sign - --timestamp=none "$app"
echo "$app"
