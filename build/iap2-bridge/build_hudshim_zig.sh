#!/bin/bash
# build_hudshim_zig.sh - cross-build libhudshim.so for Gen5W_L (glibc 2.25) with zig cc.
#
# Works with zero proprietary car files using Zig's built-in glibc 2.25 stubs
# (-target x86_64-linux-gnu.2.25) + a 1-line SONAME stub for /rw_data/om/mm/libdlt.real.so.
# Exports ONLY `hudshim_filter` and `write`.
set -euo pipefail
D=$(cd "$(dirname "$0")" && pwd)
SRC=${SRC:-$D/../../third_party/ioniq5-mods/iap2-bridge/hudshim/hudshim.c}
LIBS=${LIBS:-$D/unitlibs}
OUT=${OUT:-$D/out}
DLT_SONAME=${DLT_SONAME:-/rw_data/om/mm/libdlt.real.so}
DLT_SHA=${DLT_SHA:-f40763fb5019fe36bc2f42dc3c706e690776ee0fcb199d7bb012943986f02325}
DLT_260820_SHA=${DLT_260820_SHA:-476a413decce0430a6a81e53ec4c375ee34532d6ccbfdcb60e59aebedf4ba144}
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

[ -s "$SRC" ] || { echo "missing $SRC" >&2; exit 1; }

mkdir -p "$OUT"
echo 'void hudshim_dlt_stub(void) {}' > "$OUT/dltstub.c"
$CC -shared -fPIC -nostdlib -Wl,-soname,"$DLT_SONAME" -o "$OUT/dltstub.so" "$OUT/dltstub.c"

$CC -c -fPIC -O2 -Wall -Wextra -fstack-protector-strong -D_FORTIFY_SOURCE=2 \
  -fvisibility=hidden -o "$OUT/hudshim.o" "$SRC"

if [ -s "$LIBS/libc.so.6" ] && [ -s "$LIBS/libdl.so.2" ]; then
  $CC -shared -fPIC -nostdlib \
    -Wl,--no-as-needed -Wl,-soname,libdlt.so.2 -Wl,-z,relro,-z,now,-z,noexecstack -Wl,--no-undefined \
    -o "$OUT/libhudshim.so" "$OUT/hudshim.o" \
    "$OUT/dltstub.so" "$LIBS/libc.so.6" "$LIBS/libdl.so.2"
else
  # Zero-proprietary-input build using Zig's built-in glibc 2.25 stubs
  $CC -shared -fPIC \
    -Wl,--no-as-needed -Wl,-soname,libdlt.so.2 -Wl,-z,relro,-z,now,-z,noexecstack -Wl,--no-undefined \
    -o "$OUT/libhudshim.so" "$OUT/hudshim.o" \
    "$OUT/dltstub.so" -ldl -lc
fi

rm -f "$OUT/dltstub.c" "$OUT/dltstub.so" "$OUT/hudshim.o"

"$NM" -D -u "$OUT/libhudshim.so" | grep -qE ' fstat(@|$)' && { echo "direct fstat symbol imported (glibc 2.25 incompatible)" >&2; exit 1; }

bad=$("$OBJDUMP" -T "$OUT/libhudshim.so" | grep -oE 'GLIBC_[0-9.]+' | sort -u | awk -F_ '{split($2,v,"."); if (v[1]>2 || (v[1]==2 && v[2]>25)) print}' || true)
[ -z "$bad" ] || { echo "symbol versions newer than glibc 2.25: $bad" >&2; exit 1; }

exp=$("$NM" -D --defined-only "$OUT/libhudshim.so" | awk '{print $NF}' | sort | tr '\n' ' ')
[ "$exp" = "hudshim_filter write " ] || { echo "unexpected exports: [$exp]" >&2; exit 1; }

"$READELF" -dW "$OUT/libhudshim.so" | grep -E 'NEEDED|SONAME'

SHA=$(sha256_file "$OUT/libhudshim.so")
cat > "$OUT/hudshim.inc" <<EOF
HUDSHIM_SHA=$SHA
HUDSHIM_DLT_SHA=$DLT_SHA
HUDSHIM_DLT_260820_SHA=$DLT_260820_SHA
HUDSHIM_REAL=$DLT_SONAME
EOF
echo "built $OUT/libhudshim.so ($(wc -c < "$OUT/libhudshim.so" | tr -d ' ') B, sha ${SHA:0:16})"
