#!/bin/bash
# usage: try-on-emulator.sh APP.apk
# Installs the app on the running emulator, opens it, and signs in as bob@mail.test with the password
# "hunterhunter" to the server on port 18080 of this computer. Then makes a folder. Fails if the app
# does not stay open or a step does not work. Leaves pictures in the folder "pictures".
set -euo pipefail
app=com.opsdesk.drive

mkdir -p pictures
picture() {
  adb exec-out screencap -p > "pictures/$1.png"
}
fail() {
  picture failed || true
  adb logcat -d > logcat.txt || true
  lines=$(grep -E "$app|AndroidRuntime|DEBUG  |RustStdoutStderr" logcat.txt | tail -n 45 | cut -c1-240 || true)
  echo "::error title=$1::${lines//$'\n'/%0A}"
  exit 1
}
screen() {
  adb shell 'uiautomator dump /sdcard/screen.xml > /dev/null 2>&1; cat /sdcard/screen.xml' 2> /dev/null | tr '>' '\n' || true
}
# Where the first part of the screen that matches is, or nothing.
place() {
  screen | grep -m 1 -E "$1" | sed -E 's/.*bounds="\[([0-9]+),([0-9]+)\]\[([0-9]+),([0-9]+)\]".*/\1 \2 \3 \4/' || true
}
# The emulator is slow without a real graphics chip, so waits for up to two minutes.
wait_for() {
  local found
  for _ in $(seq 40); do
    found=$(place "$1")
    if [ -n "$found" ]; then echo "$found"; return; fi
    sleep 3
  done
  return 1
}
tap() {
  local at
  at=$(wait_for "$1") || fail "Not on the screen: $1"
  # shellcheck disable=SC2086
  set -- $at
  adb shell input tap $((($1 + $3) / 2)) $((($2 + $4) / 2))
  sleep 2
}
# The fields have no text of their own yet, so they are counted from the top.
type_into() {
  local at
  at=$(screen | grep EditText | sed -n "$1p" | sed -E 's/.*bounds="\[([0-9]+),([0-9]+)\]\[([0-9]+),([0-9]+)\]".*/\1 \2 \3 \4/')
  [ -n "$at" ] || fail "Field $1 is not on the screen"
  local text=$2
  # shellcheck disable=SC2086
  set -- $at
  adb shell input tap $((($1 + $3) / 2)) $((($2 + $4) / 2))
  sleep 2
  adb shell input text "$text"
  sleep 1
}
# Not in a dialog, as that would close too.
close_keyboard() {
  adb shell input keyevent 111
  sleep 2
}

if ! timeout 480 adb wait-for-device shell 'while [ "$(getprop sys.boot_completed)" != 1 ]; do sleep 2; done'; then
  lines=$(tail -n 25 emulator.log | cut -c1-240 || true)
  echo "::error title=The emulator did not start::${lines//$'\n'/%0A}"
  exit 1
fi
adb install "$1"
if [ -f checks/https-check ]; then
  adb push checks/https-check /data/local/tmp/ > /dev/null
  if ! result=$(adb shell 'chmod 755 /data/local/tmp/https-check && /data/local/tmp/https-check' 2>&1); then
    echo "::error title=Signing in over HTTPS does not work on a phone::${result//$'\n'/%0A}"
    exit 1
  fi
  echo "::notice title=HTTPS on a phone::${result//$'\n'/%0A}"
fi
# Plain http is only accepted on the phone itself, so pass its port 18080 on to this computer.
adb reverse tcp:18080 tcp:18080
adb logcat -c
adb shell am start -W -n "$app/.OpsDeskDriveBridge"
wait_for 'text="Welcome back"' > /dev/null || fail "The sign-in screen did not open"
picture opened
type_into 1 http://127.0.0.1:18080
close_keyboard
type_into 2 bob@mail.test
close_keyboard
type_into 3 hunterhunter
close_keyboard
picture typed
tap 'text="Sign in"'
wait_for 'content-desc="Add"' > /dev/null || fail "Signing in did not work"
picture signed-in
name="Test$RANDOM"
tap 'content-desc="Add"'
tap 'text="New folder"'
type_into 1 "$name"
tap 'text="Create"'
wait_for "text=\"$name\"" > /dev/null || fail "The new folder is not in the list"
picture folder
adb shell pidof "$app" > /dev/null || fail "The app closed by itself"
echo "Signed in and made a folder."
