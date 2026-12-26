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
# The first drawing takes long without a real graphics chip.
for _ in $(seq 12); do
  sleep 5
  picture opened
  # A picture of one colour is far smaller than one with text on it.
  [ "$(stat -c %s pictures/opened.png)" -gt 30000 ] && break
done
adb shell pidof "$app" || report "The app closed by itself"

if [ "$(stat -c %s pictures/opened.png)" -le 30000 ]; then
  pid=$(adb shell pidof "$app" | tr -d '\r')
  adb logcat -d --pid="$pid" | tail -n 25 | cut -c1-200 > why.txt || true
  # What each part of the app is waiting for.
  adb root > /dev/null && sleep 4 && adb shell debuggerd -b "$pid" | grep -vE '^$|^ABI|^Build' > threads.txt || true
  grep -A 22 -E 'sysTid=.*|^"' threads.txt | grep -A 22 -iE 'opsdesk|android_main|Thread-' | cut -c1-170 | head -n 60 >> why.txt || true
  lines=$(cat why.txt)
  echo "::error title=The screen stays blank::${lines//$'\n'/%0A}"
  exit 1
fi

# Anywhere on the screen in tenths of a percent, so that the size does not matter.
size=$(adb shell wm size | grep -oE '[0-9]+x[0-9]+' | tail -n 1)
tap() { adb shell input tap $(( ${size%x*} * $1 / 1000 )) $(( ${size#*x} * $2 / 1000 )); sleep 2; }
# The first picture may be of the app still starting.
sleep 10
picture opened
tap 500 410
sleep 5
# "nobody" on the phone's own keyboard, which is how people type.
for key in "699 840" "849 704" "599 840" "849 704" "299 771" "549 704"; do
  tap $key
done
picture typed
adb shell input keyevent KEYCODE_BACK
sleep 2
adb shell pidof "$app" || report "The app closed while typing"
picture end
