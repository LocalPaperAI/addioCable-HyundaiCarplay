#!/bin/sh
# tests/cpu-sample.sh - flight_watch.sh names the processes that used the CPU between two looks.
# Runs the shipped cpu_sample on a made-up /proc.
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
fail() { echo "FAIL: $*"; cat "$TMP/cpu-top.log" 2>/dev/null; exit 1; }
awk '/^cpu_sample\(\) \{/ { on = 1 } on { print } on && /^}/ { exit }' "$ROOT/scripts/flight_watch.sh" > "$TMP/f.sh"
grep -q cpu_sample "$TMP/f.sh" || fail "cpu_sample not found"
W=$TMP; CPU_LOG=$TMP/cpu-top.log; PROC=$TMP/proc
. "$TMP/f.sh"
proc() { mkdir -p "$PROC/$1"; echo "$1 ($2) S 1 1 1 0 -1 4194560 9 0 0 0 $3 $4 0 0 20 0 5 0 $5 1000 10" > "$PROC/$1/stat"; }
mkdir -p "$PROC"
echo "100.00 50.00" > "$PROC/uptime"
printf 'cpu  1000 0 500 8000 500 0 0 0 0 0\ncpu0 1 0\ncpu1 1 0\ncpu2 1 0\ncpu3 1 0\nintr 5\n' > "$PROC/stat"
proc 10 AppNavi 1000 500 7; proc 11 'odd) (name' 50 0 8; proc 12 iap2bt 10 10 9; proc 13 gone 900 0 9; proc 14 reused 5000 0 9
cpu_sample
[ ! -s "$CPU_LOG" ] || fail "a line from one look"
# 60 s = 24000 ticks on 4 cores, 6000 of them idle: 75 % busy
echo "160.00 60.00" > "$PROC/uptime"
printf 'cpu  15000 0 4500 13500 1000 0 0 0 0 0\ncpu0 1 0\ncpu1 1 0\ncpu2 1 0\ncpu3 1 0\n' > "$PROC/stat"
rm -r "$PROC/13"
proc 10 AppNavi 3000 1500 7; proc 11 'odd) (name' 650 0 8; proc 12 iap2bt 20 10 9; proc 14 reused 60 0 9999; proc 15 AppNavi 600 0 9998
cpu_sample
want='[up 160] 60 s: CPU 75% of 4 cores busy, percent of one core: AppNavi 60 odd)_(name 10 reused 1'
[ "$(cat "$CPU_LOG")" = "$want" ] || fail "want: $want"
cpu_sample	# at once again: too short to say anything
[ "$(wc -l < "$CPU_LOG")" -eq 1 ] || fail "a line for no time"
echo "cpu-sample: ok"
