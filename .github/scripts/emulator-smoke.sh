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
launch effort         07-effort       10
launch attach         08-attach       10
launch tasks          09-tasks        10
launch files          10-files        10
launch preview        11-preview      10
launch skills         12-skills       10
launch files-panel    13-files-panel  10
launch media          14-media        10

# The attach button opens the system's file manager through the Java picker shim; a file picked
# there comes back to the app (the shim's result, read through the content resolver).
adb shell 'echo hermes picker test > /sdcard/Download/hermes-test.txt'
adb shell content call --method scan_volume --uri content://media --arg external_primary >/dev/null 2>&1 || true
launch picker         15-picker       10
# The picker is on top when DocumentsUI is the resumed activity; window focus can lag behind it.
picker_up=false
for _ in 1 2 3 4 5; do
  focus="$(adb shell dumpsys activity activities | grep -E 'ResumedActivity|mFocusedApp' | head -3; adb shell dumpsys window | grep -E 'mCurrentFocus' | head -1)"
  echo "$focus"
  if echo "$focus" | grep -qi documentsui; then picker_up=true; break; fi
  sleep 2
done
if $picker_up; then
  echo "ok: the system file picker opened"
  # Find the test file in the picker and tap it (Recent, else the Downloads root).
  tap_file() {
    adb shell uiautomator dump /sdcard/ui.xml >/dev/null 2>&1 || return 1
    adb pull /sdcard/ui.xml "$OUT/picker-ui.xml" >/dev/null 2>&1 || return 1
    python3 - "$OUT/picker-ui.xml" <<'PY' > "$OUT/tap.txt" || return 1
import re, sys
xml = open(sys.argv[1], encoding="utf-8").read()
m = re.search(r'text="hermes-test\.txt"[^>]*bounds="\[(\d+),(\d+)\]\[(\d+),(\d+)\]"', xml)
if not m:
    sys.exit(1)
x1, y1, x2, y2 = map(int, m.groups())
print((x1 + x2) // 2, (y1 + y2) // 2)
PY
    adb shell input tap $(cat "$OUT/tap.txt")
  }
  tap_file || echo "::warning::The test file was not found in the picker"
  sleep 5
  adb exec-out screencap -p > "$OUT/16-picked.png" || true
  if adb logcat -d | grep -q "hermes-mobile: attached hermes-test.txt"; then
    echo "ok: a picked file came back to the app"
  else
    echo "::warning::The picked file was not seen coming back (the picker UI may differ on this image)"
  fi
else
  echo "::error::The system file picker did not open"
  status=1
fi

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
