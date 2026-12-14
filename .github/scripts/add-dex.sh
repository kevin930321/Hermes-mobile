#!/usr/bin/env bash
# Put the app's one Java class (android/java: the file-picker result shim) into an APK built by
# cargo-apk, then align and sign it again. Usage: add-dex.sh <apk>
set -euo pipefail
APK="$1"
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
BT="$(ls -d "$ANDROID_HOME"/build-tools/* | sort -V | tail -1)"
JAR="$(ls -d "$ANDROID_HOME"/platforms/android-* | sort -V | tail -1)/android.jar"
WORK="$(mktemp -d)"
mkdir -p "$WORK/classes" "$WORK/dex"
javac --release 8 -nowarn -cp "$JAR" -d "$WORK/classes" $(find "$ROOT/android/java" -name '*.java')
"$BT/d8" --release --min-api 26 --lib "$JAR" --output "$WORK/dex" $(find "$WORK/classes" -name '*.class')
cp "$APK" "$WORK/in.apk"
(cd "$WORK/dex" && zip -q -j "$WORK/in.apk" classes.dex)
"$BT/zipalign" -f -p 4 "$WORK/in.apk" "$WORK/aligned.apk"
"$BT/apksigner" sign --ks "$ROOT/android/debug.keystore" --ks-pass pass:android --key-pass pass:android --out "$APK" "$WORK/aligned.apk"
"$BT/apksigner" verify "$APK"
unzip -l "$APK" | grep -E "classes.dex|\.so$"
