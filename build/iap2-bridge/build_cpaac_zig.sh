#!/bin/bash
# build_cpaac_zig.sh — cross-build libcpaac.so for Gen5W_L (glibc 2.25) on macOS/Linux with zig cc.
#
# Works with zero proprietary car files using Zig's built-in clean-room glibc 2.25 stubs
# (-target x86_64-linux-gnu.2.25) + a 1-line SONAME stub for /rw_data/om/a/libCarPlayAppFramework.real.so.
# Optionally honors FW=... and LIBS=... if local unit copies are present.
set -euo pipefail
D=$(cd "$(dirname "$0")" && pwd)
SRC=${SRC:-$D/../../vendor}
OPUS=${OPUS:-$D/../../third_party/ioniq5-mods/iap2-bridge/third_party/opus-1.6.1}
FW=${FW:-$D/unit/libCarPlayAppFramework.so}
LIBS=${LIBS:-$D/unitlibs}
OUT=${OUT:-$D/out}
FW_SONAME=${FW_SONAME:-/rw_data/om/a/libCarPlayAppFramework.real.so}
# Default 260128 stock hash (cpaac_fw_known() in iap2_bridge.sh accepts both 260128 and 260820).
DEFAULT_FW_SHA=e3603e6b0744cf07724cc5cc79ea01ea3d9207d7eaf37c544c7ce26536ecd7a2
ZIG=${ZIG:-zig}
TGT=x86_64-linux-gnu.2.25
CC="$ZIG cc -target $TGT -march=silvermont -mcpu=silvermont -mno-avx -mno-avx2 -mno-fma -mno-bmi -mno-bmi2 -mno-lzcnt"

sha256_file() {
  if command -v shasum >/dev/null 2>&1; then shasum -a 256 "$1" | cut -d' ' -f1
  else sha256sum "$1" | cut -d' ' -f1; fi
}

find_llvm_tool() {
  local name="$1" alt="${2:-}"
  if command -v "$name" >/dev/null 2>&1; then command -v "$name"; return; fi
  local d
  for d in /opt/homebrew/opt/llvm/bin /opt/homebrew/opt/llvm@*/bin /usr/local/opt/llvm/bin /usr/local/opt/llvm@*/bin; do
    if [ -x "$d/$name" ]; then echo "$d/$name"; return; fi
  done
  if [ -n "$alt" ] && command -v "$alt" >/dev/null 2>&1; then command -v "$alt"; return; fi
  echo "missing $name (install llvm/binutils)" >&2
  exit 1
}

NM=${NM:-$(find_llvm_tool llvm-nm nm)}
READELF=${READELF:-$(find_llvm_tool llvm-readelf readelf)}
OBJDUMP=${OBJDUMP:-$(find_llvm_tool llvm-objdump objdump)}

mkdir -p "$OUT"
OBJ="$OUT/opus-obj"
rm -rf "$OBJ"
mkdir -p "$OBJ"
JOBS=${JOBS:-$(sysctl -n hw.ncpu 2>/dev/null || nproc 2>/dev/null || echo 4)}

OPUS_SRCS=$(python3 - "$OPUS" <<'PYEOF'
import os, re, sys
root = sys.argv[1]
wanted = {"CELT_SOURCES", "SILK_SOURCES", "SILK_SOURCES_FLOAT", "OPUS_SOURCES", "OPUS_SOURCES_FLOAT"}
vars_map = {}
for mk in ("celt_sources.mk", "silk_sources.mk", "opus_sources.mk"):
    text = open(os.path.join(root, mk), encoding="utf-8").read()
    text = re.sub(r"\\\n", " ", text)
    for line in text.splitlines():
        m = re.match(r"^\s*([A-Z0-9_]+)\s*=\s*(.*)$", line)
        if m and m.group(1) in wanted:
            vars_map[m.group(1)] = m.group(2).split()
out = []
for k in ("CELT_SOURCES", "SILK_SOURCES", "SILK_SOURCES_FLOAT", "OPUS_SOURCES", "OPUS_SOURCES_FLOAT"):
    out.extend(vars_map.get(k, []))
print(" ".join(out))
PYEOF
)
OPUS_VER=$(sed -n 's/^PACKAGE_VERSION="\(.*\)"/\1/p' "$OPUS/package_version")
OPUS_CFLAGS=(-std=gnu99 -O2 -fPIC -fvisibility=hidden -fstack-protector-strong -D_FORTIFY_SOURCE=2 -DOPUS_BUILD -DUSE_ALLOCA
  -DHAVE_LRINTF -DHAVE_LRINT "-DPACKAGE_VERSION=\"$OPUS_VER\"" -DOPUS_EXPORT=
  -I"$OPUS/include" -I"$OPUS/celt" -I"$OPUS/silk" -I"$OPUS/silk/float")

echo "opus: $(echo "$OPUS_SRCS" | wc -w | tr -d ' ') files, $JOBS jobs"
i=0
for s in $OPUS_SRCS; do
  $CC -c "$OPUS/$s" -o "$OBJ/$(echo "$s" | tr / _).o" "${OPUS_CFLAGS[@]}" &
  i=$((i + 1))
  [ $((i % JOBS)) -eq 0 ] && wait
done
wait
[ "$(ls "$OBJ" | wc -l | tr -d ' ')" = "$(echo "$OPUS_SRCS" | wc -w | tr -d ' ')" ] || { echo "opus: incomplete build" >&2; exit 1; }

echo 'void cpaac_framework_stub(void) {}' > "$OUT/fwstub.c"
$CC -shared -fPIC -nostdlib -Wl,-soname,"$FW_SONAME" -o "$OUT/fwstub.so" "$OUT/fwstub.c"

# shellcheck disable=SC2086
$CC -c -fPIC -O2 -Wall -Wextra -Wno-unused-parameter -fstack-protector-strong -D_FORTIFY_SOURCE=2 \
  -fvisibility=hidden ${CPAAC_CFLAGS:-} -I"$OPUS/include" -o "$OUT/cpaac.o" "$SRC/cpaac.c"
# shellcheck disable=SC2086
$CC -c -fPIC -O2 -Wall -Wextra -Wno-unused-parameter -fstack-protector-strong -D_FORTIFY_SOURCE=2 \
  -fvisibility=hidden ${CPAAC_CFLAGS:-} -I"$OPUS/include" -o "$OUT/aawireless.o" "$SRC/aawireless.c"

if [ -s "$LIBS/libc.so.6" ] && [ -s "$LIBS/libdl.so.2" ] && [ -s "$LIBS/libpthread.so.0" ] && [ -s "$LIBS/libm.so.6" ]; then
  LIBS_ABS=("$LIBS/libc.so.6" "$LIBS/libdl.so.2" "$LIBS/libpthread.so.0" "$LIBS/libm.so.6")
  [ -s "$LIBS/libgcc_s.so.1" ] && LIBS_ABS+=("$LIBS/libgcc_s.so.1")
  $CC -shared -fPIC -nostdlib -Wl,--no-as-needed -Wl,-soname,libcpaac.so -Wl,-z,relro,-z,now,-z,noexecstack -Wl,--no-undefined \
    -o "$OUT/libcpaac.so" "$OUT/cpaac.o" "$OUT/aawireless.o" "$OBJ"/*.o "${LIBS_ABS[@]}" "$OUT/fwstub.so"
else
  # Zero-proprietary-input build using Zig's built-in glibc 2.25 stubs
  $CC -shared -fPIC -Wl,--no-as-needed -Wl,-soname,libcpaac.so -Wl,-z,relro,-z,now,-z,noexecstack -Wl,--no-undefined \
    -o "$OUT/libcpaac.so" "$OUT/cpaac.o" "$OUT/aawireless.o" "$OBJ"/*.o -lc -ldl -lpthread -lm "$OUT/fwstub.so"
fi
rm -rf "$OUT/fwstub.c" "$OUT/fwstub.so" "$OBJ" "$OUT/cpaac.o" "$OUT/aawireless.o"

"$NM" -D --defined-only "$OUT/libcpaac.so" | grep -q ' opus_' && { echo "libopus symbols exported" >&2; exit 1; }
"$NM" -D --defined-only "$OUT/libcpaac.so" | grep -qE ' [Tt] aaw_' && { echo "internal aaw_* symbols exported" >&2; exit 1; }
"$NM" -D -u "$OUT/libcpaac.so" | grep -qE ' fstat(@|$)' && { echo "direct fstat symbol imported (glibc 2.25 incompatible)" >&2; exit 1; }
bad=$("$OBJDUMP" -T "$OUT/libcpaac.so" | grep -oE 'GLIBC_[0-9.]+' | sort -uV | awk -F_ '{split($2,v,"."); if (v[1]>2 || (v[1]==2 && v[2]>25)) print}' || true)
[ -z "$bad" ] || { echo "symbol versions newer than glibc 2.25: $bad" >&2; exit 1; }
"$READELF" -dW "$OUT/libcpaac.so" | grep -qF "Shared library: [$FW_SONAME]" || { echo "$FW_SONAME not NEEDED" >&2; exit 1; }

SIZE=$(wc -c < "$OUT/libcpaac.so" | tr -d ' ')
SHA=$(sha256_file "$OUT/libcpaac.so")
if [ -s "$FW" ]; then
  FWSHA=$(sha256_file "$FW")
else
  FWSHA=$DEFAULT_FW_SHA
fi
echo "built $OUT/libcpaac.so ($SIZE B, sha ${SHA:0:16})"
{ echo "CPAAC_SHA=$SHA"; echo "CPAAC_FW_SHA=$FWSHA"; echo "CPAAC_REAL=$FW_SONAME"; } > "$OUT/cpaac.inc"
cat "$OUT/cpaac.inc"
