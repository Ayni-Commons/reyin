#!/bin/bash
# Builds the Reyin editor as a debug APK for the Android emulator (arm64).
#
#   packaging/android/build.sh [--write-verification | --bridge-stress]
#
# --write-verification builds without the Gradle dependency checks and saves the checksums it sees
# to gradle/verification-metadata.xml (after a dependency change; read the diff before committing).
# --bridge-stress builds a test app that sends 10,000 requests through the native bridge at launch
# (feature `bridge-stress` of reyin-mobile-host); never install it as the app.
# Development only: the APK is signed with Android's debug key. Prints the path of the APK.
# Needs the Android SDK and NDK and a JDK (paths below, override by exporting them first), the
# aarch64-linux-android target of the pinned toolchain, and `dx`.
set -euo pipefail

mode="${1:-}"
features="mobile"
[[ "$mode" == "--bridge-stress" ]] && features="mobile reyin-mobile-host/bridge-stress"
root="$(cd "$(dirname "$0")/../.." && pwd)"
here="$root/packaging/android"
export PATH="$HOME/.rustup/toolchains/1.99.1-aarch64-apple-darwin/bin:$PATH"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$root/target}"
export ANDROID_HOME="${ANDROID_HOME:-/opt/homebrew/share/android-commandlinetools}"
export ANDROID_SDK_ROOT="$ANDROID_HOME"
export ANDROID_NDK_HOME="${ANDROID_NDK_HOME:-$ANDROID_HOME/ndk/28.2.13676358}"
export JAVA_HOME="${JAVA_HOME:-$(/usr/libexec/java_home)}"
# No SDK part is fetched by itself: a missing one is yours to install. (The name has dots, so
# it can only be set with `env`.)
no_sdk_download='ORG_GRADLE_PROJECT_android.builder.sdkDownload=false'

# `dx` pins this Gradle. Its checksum is from Gradle's published list (gradle.org/release-checksums),
# so a swapped download fails instead of running.
gradle_url="https://services.gradle.org/distributions/gradle-9.1.0-bin.zip"
gradle_sha256="a17ddd85a26b6a7f5ddb71ff8b05fc5104c0202c6e64782429790c933686c806"

# `dx` reads `Dioxus.toml` from the crate's folder. Put the Android one there for this build only.
# The original (your own untracked local file) is moved aside and put back on exit. If a
# hard kill left the moved-aside copy behind, stop: starting again would overwrite the original.
crate="$root/crates/reyin-editor-ui"
config="$crate/Dioxus.toml"
kept="$config.before-android-build"
if [[ -e "$kept" ]]; then
  echo "Found $kept, left by an interrupted build." >&2
  echo "It holds your own Dioxus.toml. Move it back to $config (or delete it), then run again." >&2
  exit 1
fi
had_config=0
cleaned=0
# Runs once, from the EXIT trap only. INT and TERM just exit, which runs it; a second run would
# delete the Dioxus.toml the first run put back.
cleanup() {
  ((cleaned)) && return 0
  cleaned=1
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
cp "$here/Dioxus.android.toml" "$config"

# The directory name Gradle's wrapper gives a distribution: the md5 of its URL in base 36.
wrapper_hash() {
  python3 -I -c 'import hashlib,sys
n=int(hashlib.md5(sys.argv[1].encode()).hexdigest(),16);d="0123456789abcdefghijklmnopqrstuvwxyz";s=""
while n: n,r=divmod(n,36);s=d[r]+s
print(s)' "$1"
}

# Puts a download that matches the pinned checksum where the wrapper looks first, so it never
# fetches an unchecked one. The wrapper deletes the zip once it has unpacked it, so an unpacked
# version is trusted only when it carries our marker (written after a checked download); any other
# one, such as an earlier unchecked download, is removed and fetched again.
seed_gradle() {
  local dir zip
  dir="${GRADLE_USER_HOME:-$HOME/.gradle}/wrapper/dists/gradle-9.1.0-bin/$(wrapper_hash "$gradle_url")"
  zip="$dir/gradle-9.1.0-bin.zip"
  [[ "$(cat "$dir/checked-sha256" 2>/dev/null)" == "$gradle_sha256" ]] && return 0
  rm -rf "$dir"
  mkdir -p "$dir"
  curl -fsSL -o "$zip.part" "$gradle_url"
  if [[ "$(shasum -a 256 "$zip.part" | cut -d' ' -f1)" != "$gradle_sha256" ]]; then
    rm -f "$zip.part"
    echo "The Gradle download does not match the pinned SHA-256." >&2
    exit 1
  fi
  mv "$zip.part" "$zip"
  echo "$gradle_sha256" > "$dir/checked-sha256"
}

project="$CARGO_TARGET_DIR/dx/reyin-editor-ui/debug/android/app"

# The dependency checksums go in before `dx` runs, so its own Gradle run is checked too.
place_verification() {
  mkdir -p "$project/gradle"
  if [[ "$mode" != "--write-verification" ]]; then
    cp "$here/gradle/verification-metadata.xml" "$project/gradle/"
  fi
}

# Our manifest, network files and icons replace the template's, once `dx` has written it, and the
# Kotlin host is added beside `dx`'s own Kotlin (which is not edited).
place_app_files() {
  local res="$project/app/src/main/res" icons="$root/packaging/icons/android" d
  mkdir -p "$res/xml" "$res/values" "$res/drawable-nodpi" "$res/mipmap-anydpi-v26"
  cp "$here/AndroidManifest.xml" "$project/app/src/main/AndroidManifest.xml"
  cp "$here/res/xml/"*.xml "$res/xml/"
  cp "$here/res/values/"*.xml "$res/values/"
  # The Kotlin host Rust calls (`reyin-mobile-host`, `android.rs`), in its own package.
  local kotlin
  kotlin="$project/app/src/main/kotlin/net/reyin/host"
  rm -rf "$kotlin"
  mkdir -p "$kotlin"
  cp "$here/ReyinHost/"*.kt "$kotlin/"
  for d in mdpi hdpi xhdpi xxhdpi xxxhdpi; do
    mkdir -p "$res/mipmap-$d"
    rm -f "$res/mipmap-$d"/ic_launcher.*
    cp "$icons/mipmap-$d/ic_launcher.png" "$res/mipmap-$d/"
  done
  # The adaptive icon (API 26 and up; every supported phone): background colour, foreground, and
  # the single-colour layer for themed icons (API 33).
  cp "$icons/adaptive/ic_launcher_foreground.png" "$icons/adaptive/ic_launcher_monochrome.png" "$res/drawable-nodpi/"
  # The launcher name (the template uses the crate's name).
  printf '<resources>\n    <string name="app_name">Reyin</string>\n</resources>\n' > "$res/values/strings.xml"
  # The template's own vector foreground (API 24 and up) would win over our picture.
  rm -f "$res/drawable-v24/ic_launcher_foreground.xml"
  # The brand file holds the colour as text. A drawable file with that root draws black (it reads
  # an attribute), so the colour goes in as a colour resource.
  printf '<resources>\n    <color name="ic_launcher_background">%s</color>\n</resources>\n' \
    "$(sed -n 's/.*>\(#[0-9A-Fa-f]*\)<.*/\1/p' "$icons/adaptive/ic_launcher_background.xml")" \
    > "$res/values/ic_launcher_background.xml"
  cat > "$res/mipmap-anydpi-v26/ic_launcher.xml" <<'XML'
<?xml version="1.0" encoding="utf-8"?>
<adaptive-icon xmlns:android="http://schemas.android.com/apk/res/android">
    <background android:drawable="@color/ic_launcher_background" />
    <foreground android:drawable="@drawable/ic_launcher_foreground" />
    <monochrome android:drawable="@drawable/ic_launcher_monochrome" />
</adaptive-icon>
XML
}

seed_gradle
rm -rf "$project"
place_verification

cd "$root"
env "$no_sdk_download" dx build --android --package reyin-editor-ui --no-default-features --features "$features" --target aarch64-linux-android

# `dx` ran Gradle with its own template: build again with ours, and with the dependency checks.
place_verification
place_app_files
# The wrapper checks the distribution only when it downloads it; keep the checksum in the file too.
props="$project/gradle/wrapper/gradle-wrapper.properties"
grep -q '^distributionSha256Sum=' "$props" || echo "distributionSha256Sum=$gradle_sha256" >> "$props"
cd "$project"
if [[ "$mode" == "--write-verification" ]]; then
  # After a dependency change: records the checksums Gradle sees. Read the diff before committing.
  env "$no_sdk_download" ./gradlew --write-verification-metadata sha256 assembleDebug
  cp "$project/gradle/verification-metadata.xml" "$here/gradle/verification-metadata.xml"
else
  env "$no_sdk_download" ./gradlew assembleDebug
fi

apk="$project/app/build/outputs/apk/debug/app-debug.apk"
[[ -f "$apk" ]] || { echo "no APK at $apk" >&2; exit 1; }
echo "$apk"
