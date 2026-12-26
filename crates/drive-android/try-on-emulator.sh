#!/bin/bash
# usage: try-on-emulator.sh APP.apk
# Installs and opens the app on the running emulator, and fails if it does not stay open. Pictures
# go into annotations, which can be read on GitHub without signing in.
set -euo pipefail
app=com.opsdesk.drive

picture() {
  adb exec-out screencap -p > "$1.png"
  convert "$1.png" -resize 300x -quality 45 "$1.jpg" 2>/dev/null || return 0
  echo "::notice title=picture $1::$(base64 -w0 "$1.jpg")"
}
report() {
  adb logcat -d > logcat.txt || true
  lines=$(grep -E "$app|drive_android|AndroidRuntime|DEBUG  |RustStdoutStderr" logcat.txt | tail -n 45 | cut -c1-240 || true)
  echo "::error title=$1::${lines//$'\n'/%0A}"
  exit 1
}

command -v convert > /dev/null || { sudo apt-get update -qq; sudo apt-get install -y -qq imagemagick > /dev/null; }
timeout 300 adb wait-for-device shell 'while [ "$(getprop sys.boot_completed)" != 1 ]; do sleep 2; done'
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
