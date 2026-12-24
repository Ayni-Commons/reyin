#!/usr/bin/env bash
# Runs the JVM tests of the Android host's Bluetooth logic (../ReyinHost/Ble.kt) against a fake
# radio. Needs a JDK (JAVA_HOME, or the system default on macOS) and an installed Flutter SDK,
# whose cache holds the Gradle wrapper; nothing else is installed. Gradle then fetches its own
# distribution (checked against distributionSha256Sum) and the dependencies listed in README.md.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)

# The wrapper jar Flutter ships, as Gradle publishes it (gradle.org/release-checksums, the
# wrapper of Gradle 2.10). A different jar is refused: it is the code that downloads Gradle.
wrapper_sha256=16caeaf66d57a0d1d2087fef6a97efa62de8da69afa5b908f40db35afc4342da

if [ -z "${FLUTTER_ROOT:-}" ]; then
    flutter=$(command -v flutter) || { echo "test.sh: flutter is not on PATH; set FLUTTER_ROOT" >&2; exit 1; }
    FLUTTER_ROOT=$(cd "$(dirname "$(readlink -f "$flutter")")/.." && pwd)
fi
source_dir="$FLUTTER_ROOT/bin/cache/artifacts/gradle_wrapper"
if [ ! -f "$source_dir/gradle/wrapper/gradle-wrapper.jar" ]; then
    echo "test.sh: no Gradle wrapper in $source_dir (run 'flutter precache' once)" >&2
    exit 1
fi

actual=$(shasum -a 256 "$source_dir/gradle/wrapper/gradle-wrapper.jar" | cut -d' ' -f1)
if [ "$actual" != "$wrapper_sha256" ]; then
    echo "test.sh: the Gradle wrapper jar has SHA-256 $actual, expected $wrapper_sha256" >&2
    exit 1
fi
cp "$source_dir/gradle/wrapper/gradle-wrapper.jar" "$here/gradle/wrapper/gradle-wrapper.jar"
cp "$source_dir/gradlew" "$here/gradlew"
chmod +x "$here/gradlew"

if [ -z "${JAVA_HOME:-}" ] && [ -x /usr/libexec/java_home ]; then
    JAVA_HOME=$(/usr/libexec/java_home)
    export JAVA_HOME
fi

cd "$here"
exec ./gradlew --no-daemon --console=plain check "$@"
