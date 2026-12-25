#!/bin/sh
# Build libcpaac.so (with ALSA write hooks disabled and iAP2 socket log cap 2000).
#
# Works with zero proprietary car files using Zig's built-in glibc 2.25 stubs + vendored opus-1.6.1.
# Optionally uses build/iap2-bridge/unit/ and unitlibs/ if present locally.
set -eu
D=$(cd "$(dirname "$0")" && pwd)
B=${BRIDGE_BUILD:-$D/../build/iap2-bridge}
SRC_DIR=${CPAAC_SRC_DIR:-$D/../vendor}
OPUS=${OPUS:-$D/../third_party/ioniq5-mods/iap2-bridge/third_party/opus-1.6.1}
FW=${FW:-$B/unit/libCarPlayAppFramework.so}
LIBS=${LIBS:-$B/unitlibs}
OUT=${OUT:-$B/out/cpaac-sock}

[ -s "$SRC_DIR/cpaac.c" ] || { echo "missing $SRC_DIR/cpaac.c" >&2; exit 1; }
[ -d "$OPUS" ] || { echo "missing opus dir $OPUS" >&2; exit 1; }
[ -s "$B/build_cpaac_zig.sh" ] || { echo "missing $B/build_cpaac_zig.sh" >&2; exit 1; }

CPAAC_CFLAGS="-DCPAAC_ALSA_WRITE_HOOKS=0 -DCPAAC_IAP2_LOG_MAX=2000" \
  FW="$FW" LIBS="$LIBS" OPUS="$OPUS" SRC="$SRC_DIR" OUT="$OUT" \
  bash "$B/build_cpaac_zig.sh"

echo "shim: $OUT/libcpaac.so"
echo "bundle: CPINC=$OUT/cpaac.inc $B/make_bundle.sh"
