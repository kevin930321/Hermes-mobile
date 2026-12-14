#!/usr/bin/env bash
# Install the APK on the running emulator and start it for real.
#   1. With no demo switch: the app must reach its sign-in screen and stay alive.
#   2. With `debug.hermes.demo` set: each canned scene is started and captured from the device.
# Screens and the app's log go to ./emulator-out for the workflow to upload.
set -uo pipefail

APK="${1:?usage: emulator-smoke.sh <apk>}"
PKG=io.github.kevin930321.hermesmobile
ACTIVITY="$PKG/android.app.NativeActivity"
OUT=emulator-out
mkdir -p "$OUT"
status=0

adb wait-for-device
adb logcat -c || true
adb install -r "$APK" || { echo "::error::The APK did not install"; exit 1; }

launch() { # <scene or empty> <name> <seconds>
  adb shell am force-stop "$PKG" || true
  adb shell setprop debug.hermes.demo "$1"
  adb shell am start -W -n "$ACTIVITY" >/dev/null
  sleep "$3"
  if adb shell pidof "$PKG" >/dev/null; then
    echo "ok: $2 is running"
  else
    echo "::error::The app is not running after starting ($2)"
    status=1
  fi
  adb exec-out screencap -p > "$OUT/$2.png" || true
}

launch ""             01-live-start   20
launch conversation   02-conversation 12
launch work          03-work         10
launch drawer         03-drawer       10
launch new            04-new-chat     10
launch signin         05-sign-in      10
launch light          06-light        10
launch gallery        07-gallery      10
launch attach         08-attach       10
launch tasks          09-tasks        10
launch files          10-files        10
launch preview        11-preview      10
launch skills         12-skills       10
launch files-panel    13-files-panel  10
launch device         14-device       10

adb shell setprop debug.hermes.demo ""
adb logcat -d > "$OUT/logcat-full.txt" || true
grep -E "RustStdoutStderr|slint|hermes|AndroidRuntime|DEBUG|libc|FATAL|$PKG" "$OUT/logcat-full.txt" > "$OUT/logcat-app.txt" || true
tail -60 "$OUT/logcat-app.txt" || true

# Only this app's crashes count: the emulator's own apps (the search widget, say) sometimes die.
if grep -q "panicked at" "$OUT/logcat-app.txt" \
  || grep -E "Fatal signal" "$OUT/logcat-app.txt" | grep -q "hermesmobile" \
  || grep -A2 "FATAL EXCEPTION" "$OUT/logcat-app.txt" | grep -q "Process: $PKG"; then
  echo "::error::The app crashed or panicked; see emulator-out/logcat-app.txt"
  status=1
fi
ls -la "$OUT"
exit $status
