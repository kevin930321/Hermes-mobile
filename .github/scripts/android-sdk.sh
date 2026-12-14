#!/usr/bin/env bash
# Prepare the Android SDK on a GitHub runner for the Slint Android backend:
#   * an NDK of r30 or newer (the prebuilt Skia binaries need it; an older one crashes at start),
#   * the platform and build-tools that cargo-apk and Slint's Java helper compile against.
# Exports ANDROID_NDK_ROOT / ANDROID_NDK_HOME for the following steps.
set -euo pipefail

: "${ANDROID_HOME:?ANDROID_HOME is not set on this runner}"
SDKMANAGER="$ANDROID_HOME/cmdline-tools/latest/bin/sdkmanager"
[ -x "$SDKMANAGER" ] || SDKMANAGER="$(command -v sdkmanager)"

available="$("$SDKMANAGER" --list 2>/dev/null | awk '{print $1}' | grep -E '^ndk;[0-9]+\.[0-9]+\.[0-9]+$' || true)"
ndk_pkg="$(printf '%s\n' "$available" | grep -E '^ndk;(3[0-9]|[4-9][0-9])\.' | sort -t';' -k2 -V | tail -1 || true)"
if [ -z "$ndk_pkg" ]; then
  ndk_pkg="$(printf '%s\n' "$available" | sort -t';' -k2 -V | tail -1)"
  echo "::warning::No stable NDK r30+ is offered by sdkmanager; using $ndk_pkg. Prebuilt Skia may not load with it."
fi
echo "Installing $ndk_pkg, platforms;android-35, build-tools;35.0.0"
yes | "$SDKMANAGER" --licenses >/dev/null 2>&1 || true
"$SDKMANAGER" --install "$ndk_pkg" "platforms;android-35" "build-tools;35.0.0" >/dev/null

ndk_dir="$ANDROID_HOME/ndk/${ndk_pkg#ndk;}"
test -d "$ndk_dir"
{
  echo "ANDROID_NDK_ROOT=$ndk_dir"
  echo "ANDROID_NDK_HOME=$ndk_dir"
  echo "ANDROID_NDK=$ndk_dir"
} >> "$GITHUB_ENV"
echo "NDK: $ndk_dir ($(grep Pkg.Revision "$ndk_dir/source.properties" | cut -d= -f2 | tr -d ' '))"
java -version 2>&1 | head -1
