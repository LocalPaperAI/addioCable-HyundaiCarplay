#!/bin/sh
# tests/staged-libs.sh - an update must not write into the cluster filter's files while micommanager has them loaded.
# Runs stage_lib from usb-control/payload.sh. A program that has the old file open stands in for micommanager.
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
SRC=${1:-$ROOT/usb-control/payload.sh}
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
fail() { echo "FAIL: $*"; exit 1; }
awk '/^stage_lib\(\)/ { on = 1 } on { print } on && /^}/ { exit }' "$SRC" > "$TMP/fn.sh"
[ -s "$TMP/fn.sh" ] || fail "no stage_lib in $SRC"
. "$TMP/fn.sh"
chsmack() { echo "$*" >> "$TMP/labels"; }   # only the car has it
new=$TMP/new.so; lib=$TMP/lib.so
inode() { ls -i "$lib" | awk '{ print $1 }'; }

echo one > "$new"
stage_lib "$new" "$lib" && [ "$(cat "$lib")" = one ] || fail "first install"

exec 3< "$lib"
i=$(inode)
stage_lib "$new" "$lib" && [ "$(inode)" = "$i" ] || fail "the same file was written again"
echo two > "$new"
stage_lib "$new" "$lib" && [ "$(cat "$lib")" = two ] || fail "update"
[ -x "$lib" ] && grep -qx -- "-a _ $lib.new" "$TMP/labels" || fail "put in place without its mode or label"
[ "$(cat <&3)" = one ] || fail "the file a running program has loaded was changed"

if stage_lib "$TMP/missing" "$lib" 2>/dev/null; then fail "a missing file counts as installed"; fi
echo three > "$new"
if ( mv() { return 1; }; stage_lib "$new" "$lib" ); then fail "a failed move counts as installed"; fi
[ "$(cat "$lib")" = two ] && [ ! -e "$lib.new" ] || fail "a failed update left something behind"

! grep -nE '(^|[^_a-z])cp [^|]*/rw_data/om/mm/lib' "$SRC" || fail "copied in place"
echo "staged-libs.sh: OK"
