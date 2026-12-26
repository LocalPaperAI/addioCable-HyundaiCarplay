#!/bin/sh
# Run shell tests with sh and awk from BusyBox 1.23.2, the version in the car (Linux x86_64). Only these two:
# other commands in the car are not BusyBox's, e.g. its tr reads '\40-\176', which BusyBox 1.23.2 does not.
# Usage: test-busybox.sh TEST...
set -eu
# Layer of the official image busybox:1.23.2; its format is too old for `docker pull`
SHA=9d7588d3c0635b53bd9a7dcd40bdf5d2d32cd3fb919c3a29ec2febbc2449eb19
CACHE_FILE=${BUSYBOX_LAYER_CACHE:-${HOME:-/tmp}/.cache/busybox-1.23.2/layer-$SHA.tgz}
bin=$(mktemp -d)
trap 'rm -rf "$bin"' EXIT
if [ -f "$CACHE_FILE" ] && echo "$SHA  $CACHE_FILE" | sha256sum -c - >/dev/null 2>&1; then
    cp "$CACHE_FILE" "$bin/layer.tgz"
else
    token=$(curl -fsS --retry 3 'https://auth.docker.io/token?service=registry.docker.io&scope=repository:library/busybox:pull' |
        sed -n 's/.*"token":"\([^"]*\)".*/\1/p')
    curl -fsSL --retry 3 -H "Authorization: Bearer $token" -o "$bin/layer.tgz" \
        "https://registry-1.docker.io/v2/library/busybox/blobs/sha256:$SHA"
    echo "$SHA  $bin/layer.tgz" | sha256sum -c - >/dev/null
    mkdir -p "$(dirname "$CACHE_FILE")" 2>/dev/null || true
    cp "$bin/layer.tgz" "$CACHE_FILE.tmp.$$" 2>/dev/null && mv -f "$CACHE_FILE.tmp.$$" "$CACHE_FILE" 2>/dev/null || rm -f "$CACHE_FILE.tmp.$$" 2>/dev/null || true
fi
echo "$SHA  $bin/layer.tgz" | sha256sum -c - >/dev/null
mkdir "$bin/root"
tar -xzf "$bin/layer.tgz" -C "$bin/root" bin
cp -L "$bin/root/bin/busybox" "$bin/busybox"
for a in sh awk; do ln -s busybox "$bin/$a"; done
"$bin/busybox" | head -n 1
failed=""
for t in "$@"; do
    echo "== $t"
    PATH="$bin:$PATH" "$bin/sh" "$t" || failed="$failed $t"
done
[ -z "$failed" ] || { echo "FAILED with BusyBox:$failed" >&2; exit 1; }
