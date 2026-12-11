#!/bin/sh
# Install + launch on a connected Android device:  sh install.sh [device_id]
APK="$(cd "$(dirname "$0")" && pwd)/remotex.apk"
ADB="adb"
[ -n "$1" ] && ADB="adb -s $1"

$ADB install -r "$APK" || exit 1
$ADB shell am start -n ro.nobus.remotex/.TvRemoteActivity
