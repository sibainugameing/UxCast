#!/bin/sh
# 画面なしで replay と send→mirror を通しで確認する
set -eu
cargo build --release -q
BIN=target/release/airplay-rs
T=$(mktemp -d)
PID=
trap 'kill $PID 2>/dev/null || true; rm -rf "$T"' EXIT
gst-launch-1.0 -q videotestsrc num-buffers=60 ! video/x-raw,format=I420,width=640,height=480 ! openh264enc ! video/x-h264,stream-format=byte-stream ! filesink location="$T/t.h264"
export AIRPLAY_SINK=fakesink
$BIN replay "$T/t.h264" 30
AIRPLAY_LISTEN=127.0.0.1:17100 $BIN mirror 2>"$T/log" &
PID=$!
sleep 1
$BIN send "$T/t.h264" 127.0.0.1:17100 30
sleep 2
cat "$T/log"
grep -q "session end: 6[0-9] packets" "$T/log"
echo "e2e OK"
