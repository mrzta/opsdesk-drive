#!/bin/bash
# usage: try-on-emulator.sh APP.apk
# Installs and opens the app on the running emulator, and fails if it does not stay open. Leaves
# pictures of it in the folder "pictures".
set -euo pipefail
app=com.opsdesk.drive

mkdir -p pictures
picture() {
  adb exec-out screencap -p > "pictures/$1.png"
}
report() {
  adb logcat -d > logcat.txt || true
  lines=$(grep -E "$app|drive_android|AndroidRuntime|DEBUG  |RustStdoutStderr" logcat.txt | tail -n 45 | cut -c1-240 || true)
  echo "::error title=$1::${lines//$'\n'/%0A}"
  exit 1
}

if ! timeout 480 adb wait-for-device shell 'while [ "$(getprop sys.boot_completed)" != 1 ]; do sleep 2; done'; then
  lines=$(tail -n 25 emulator.log | cut -c1-240 || true)
  echo "::error title=The emulator did not start::${lines//$'\n'/%0A}"
  exit 1
fi
adb install "$1"
adb logcat -c
adb shell am start -W -n "$app/.OpsDeskDriveBridge"
sleep 12
picture opened
adb shell pidof "$app" || report "The app closed by itself"

# Anywhere on the screen in tenths of a percent, so that the size does not matter.
size=$(adb shell wm size | grep -oE '[0-9]+x[0-9]+' | tail -n 1)
tap() { adb shell input tap $(( ${size%x*} * $1 / 1000 )) $(( ${size#*x} * $2 / 1000 )); sleep 2; }
tap 500 390
adb shell input text nobody@example.com
picture typed
adb shell input keyevent KEYCODE_BACK
sleep 2
adb shell pidof "$app" || report "The app closed while typing"
picture end
