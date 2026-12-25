#!/bin/bash
# make_bundle.sh — assemble the iap2-bridge bundle for the Gen5W_L unit.
#
# Supports both:
#   - Zero-proprietary-input builds (GitHub Actions CI / fresh git clone): uses tracked open-source
#     cave.s patch blobs (vbtd_patch.inc + vbtd_patch_260820.inc), Zig built-in glibc 2.25 stubs,
#     and PUBLIC_RELEASE=1 (__AUTO_PER_CAR_PSK__ -> unique /dev/urandom PSK generated per car).
#   - Local unit-input builds (if vbtd51-stock / AP.txt / unitlibs are present).
set -euo pipefail
D=$(cd "$(dirname "$0")" && pwd)
SHARE=${SHARE:-$D/../../third_party/ioniq5-mods/iap2-bridge}
TPL=${TPL:-$D/../../templates/iap2_bridge.sh.in}
B=${BUNDLE_OUT:-$D/bundle}
STOCK=$D/vbtd51-stock
SSID=${SSID:-Hyundai-CarPlay}
PSK_FILE=$D/AP.txt

sha256_file() {
  if command -v shasum >/dev/null 2>&1; then shasum -a 256 "$1" | cut -d' ' -f1
  else sha256sum "$1" | cut -d' ' -f1; fi
}

if [ "${PUBLIC_RELEASE:-0}" = "1" ]; then
  PSK="__AUTO_PER_CAR_PSK__"
elif [ -n "${PSK_OVERRIDE:-}" ]; then
  PSK="$PSK_OVERRIDE"
elif [ -s "$PSK_FILE" ]; then
  PSK=$(tr -d '\r\n' < "$PSK_FILE")
else
  # Default to per-car random PSK generation on the head unit so no static secret file is needed.
  PSK="__AUTO_PER_CAR_PSK__"
fi

mkdir -p "$B" "$D/out"
PATCH_260128_INC="$D/vbtd_patch.inc"
PATCH_260820_INC="$D/vbtd_patch_260820.inc"
PATCH_VBTD63_INC="$D/vbtd_patch_vbtd63.inc"

if [ -s "$STOCK" ]; then
  sha=$(sha256_file "$STOCK")
  case "$sha" in
    55e21d077082e97f56fb113a1d3b216c0f2e63aa02fc4cd754a6593bc6cec9e0)
      python3 -I "$D/mkpatch_mac.py" "$STOCK" "$D/out/vbtd-51.patched" "$D/out/vbtd_patch.inc" | tail -1
      PATCH_260128_INC="$D/out/vbtd_patch.inc"
      ;;
    36276845dce4d3ff0e7236d30b6e011762f57a3333e22708b37ada248b630b16)
      python3 -I "$D/mkpatch_mac.py" "$STOCK" "$D/out/vbtd-51.patched" "$D/out/vbtd_patch_260820.inc" VBTD_260820 | tail -1
      PATCH_260820_INC="$D/out/vbtd_patch_260820.inc"
      ;;
    c56b68fdd35b16b95688ab54a48ffb9f18034d925c057e86f8b9fe304f8b26b9)
      python3 -I "$D/mkpatch_mac.py" "$STOCK" "$D/out/vbtd-63.patched" "$D/out/vbtd_patch_vbtd63.inc" VBTD_VBTD63 | tail -1
      PATCH_VBTD63_INC="$D/out/vbtd_patch_vbtd63.inc"
      ;;
    *)
      echo "stock vbtd sha mismatch: $sha (expected 260128 55e21d07..., 260820 36276845... or vbtd-63 c56b68fd...)" >&2
      exit 1
      ;;
  esac
else
  [ -s "$PATCH_260128_INC" ] && [ -s "$PATCH_260820_INC" ] && [ -s "$PATCH_VBTD63_INC" ] || {
    echo "missing tracked patch blobs ($PATCH_260128_INC / $PATCH_260820_INC / $PATCH_VBTD63_INC)" >&2
    exit 1
  }
fi

# 2. iap2bt (static musl) — rebuild automatically if missing or older than Rust sources
IAP=$SHARE/target/x86_64-unknown-linux-musl/release/iap2bt
if [ ! -s "$IAP" ] || [ -n "$(find "$SHARE/src" "$SHARE/Cargo.toml" -newer "$IAP" 2>/dev/null | head -1)" ]; then
  echo "building iap2bt..."
  "$D/build_iap2bt.sh" || { echo "iap2bt build failed" >&2; exit 1; }
fi
cp "$IAP" "$B/iap2bt"

# 3. libcpaac.so (builds automatically via build-socketonly-shim.sh if CPINC is not provided)
CPAAC_OUT="$D/out/cpaac-sock"
if [ -z "${CPINC:-}" ] && [ "${ALLOW_VIDEO_ONLY:-0}" != "1" ]; then
  if [ ! -s "$CPAAC_OUT/libcpaac.so" ] || [ ! -s "$CPAAC_OUT/cpaac.inc" ] || \
     [ "$D/../../vendor/cpaac.c" -nt "$CPAAC_OUT/libcpaac.so" ] || \
     [ "$D/../../vendor/aawireless.c" -nt "$CPAAC_OUT/libcpaac.so" ] || \
     [ "$D/../../vendor/aawireless.h" -nt "$CPAAC_OUT/libcpaac.so" ] || \
     [ "$D/build_cpaac_zig.sh" -nt "$CPAAC_OUT/libcpaac.so" ] || \
     [ "$D/../../scripts/build-socketonly-shim.sh" -nt "$CPAAC_OUT/libcpaac.so" ]; then
    echo "building libcpaac.so..."
    OUT="$CPAAC_OUT" "$D/../../scripts/build-socketonly-shim.sh"
  fi
  CPINC="$CPAAC_OUT/cpaac.inc"
fi

if [ -n "${CPINC:-}" ] && [ -s "$CPINC" ]; then
  [ "$CPINC" -ef "$D/out/cpaac.inc" ] || cp "$CPINC" "$D/out/cpaac.inc"
  [ -s "$(dirname "$CPINC")/libcpaac.so" ] && cp "$(dirname "$CPINC")/libcpaac.so" "$B/libcpaac.so"
else
  cat > "$D/out/cpaac.inc" <<'EOF'
# placeholder: video-only bundle
CPAAC_SHA=""
CPAAC_FW_SHA=""
CPAAC_REAL=/rw_data/om/a/libCarPlayAppFramework.real.so
EOF
  rm -f "$B/libcpaac.so"
fi

# 3b. libhudshim.so (builds with zero car files via Zig glibc 2.25 stubs)
HUDSHIM_SRC=$SHARE/hudshim/hudshim.c
if [ -n "${HUDSHIM_INC:-}" ] && [ -s "$HUDSHIM_INC" ]; then
  [ "$HUDSHIM_INC" -ef "$D/out/hudshim.inc" ] || cp "$HUDSHIM_INC" "$D/out/hudshim.inc"
  [ -s "$(dirname "$HUDSHIM_INC")/libhudshim.so" ] && cp "$(dirname "$HUDSHIM_INC")/libhudshim.so" "$B/libhudshim.so"
elif [ -s "$HUDSHIM_SRC" ]; then
  if [ ! -s "$D/out/libhudshim.so" ] || [ ! -s "$D/out/hudshim.inc" ] || \
     [ "$HUDSHIM_SRC" -nt "$D/out/libhudshim.so" ] || [ "$D/build_hudshim_zig.sh" -nt "$D/out/libhudshim.so" ]; then
    echo "building libhudshim.so..."
    LIBS="$D/unitlibs" OUT="$D/out" "$D/build_hudshim_zig.sh"
  fi
  cp "$D/out/libhudshim.so" "$B/libhudshim.so"
else
  cat > "$D/out/hudshim.inc" <<'EOF'
HUDSHIM_SHA=""
HUDSHIM_DLT_SHA=""
HUDSHIM_REAL=/rw_data/om/mm/libdlt.real.so
EOF
  rm -f "$B/libhudshim.so"
fi

# 3c. vehicle state (off unless the stick says vs-on): LIVI's car description vspi.bplist and iap2vs, which
# answers the phone, built from the pinned LIVI source; optional - without them vs-on does nothing
if bash "$D/gen_vspi.sh" "$B/vspi.bplist.new" "$B/iap2vs.new"; then
  mv -f "$B/vspi.bplist.new" "$B/vspi.bplist"; mv -f "$B/iap2vs.new" "$B/iap2vs"
elif [ "${PUBLIC_RELEASE:-0}" = "1" ]; then
  echo "error: PUBLIC_RELEASE=1 requires vspi.bplist and iap2vs from gen_vspi.sh" >&2
  exit 1
else
  echo "warn: vspi.bplist / iap2vs not generated (cargo/LIVI checkout?) - vs-on will have no effect" >&2
  rm -f "$B/vspi.bplist.new" "$B/vspi.bplist" "$B/iap2vs.new" "$B/iap2vs"
fi

# 4. Generate iap2_bridge.sh
PATCH_260820_INC="$PATCH_260820_INC" PATCH_VBTD63_INC="$PATCH_VBTD63_INC" python3 -I "$D/gen_iap2_bridge.py" "$TPL" "$PATCH_260128_INC" "$D/out/cpaac.inc" "$B/iap2_bridge.sh" "$SSID" "$PSK" "$D/out/hudshim.inc"
chmod 755 "$B/iap2_bridge.sh" "$B/iap2bt"
[ -s "$B/libcpaac.so" ] && chmod 755 "$B/libcpaac.so"
[ -s "$B/libhudshim.so" ] && chmod 755 "$B/libhudshim.so"

# 5. Checks
bash -n "$B/iap2_bridge.sh" || { echo "generated script fails bash -n" >&2; exit 1; }
psha_260128=$(sed -n 's/^VBTD_PATCHED_SHA=//p' "$PATCH_260128_INC" | head -1 | cut -c1-16)
psha_260820=$(sed -n 's/^VBTD_260820_PATCHED_SHA=//p' "$PATCH_260820_INC" | head -1 | cut -c1-16)
psha_vbtd63=$(sed -n 's/^VBTD_VBTD63_PATCHED_SHA=//p' "$PATCH_VBTD63_INC" | head -1 | cut -c1-16)
grep -q "VBTD_PATCHED_SHA=${psha_260128}" "$B/iap2_bridge.sh" || { echo "missing 260128 patched vbtd sha" >&2; exit 1; }
grep -q "VBTD_260820_PATCHED_SHA=${psha_260820}" "$B/iap2_bridge.sh" || { echo "missing 260820 patched vbtd sha" >&2; exit 1; }
grep -q "VBTD_VBTD63_PATCHED_SHA=${psha_vbtd63}" "$B/iap2_bridge.sh" || { echo "missing vbtd-63 patched vbtd sha" >&2; exit 1; }
grep -qF "SSID=$SSID;" "$B/iap2_bridge.sh" || grep -qF "SSID='$SSID';" "$B/iap2_bridge.sh" || grep -qE "ssid=\"$SSID\"|SSID=.*$SSID" "$B/iap2_bridge.sh" || { echo "ssid not embedded" >&2; exit 1; }

if [ "${PUBLIC_RELEASE:-0}" = "1" ]; then
  grep -qE "PSK=(')?__AUTO_PER_CAR_PSK__(')?" "$B/iap2_bridge.sh" || { echo "PUBLIC_RELEASE missing __AUTO_PER_CAR_PSK__" >&2; exit 1; }
fi

cat > "$B/DEPLOY.md" <<EOF
# iap2-bridge bundle (Gen5W_L universal 260128 + 260820)

Built $(date '+%Y-%m-%d %H:%M').

| file | sha256 (16) |
|---|---|
| iap2bt | $(sha256_file "$B/iap2bt" | cut -c1-16) |
| iap2_bridge.sh | $(sha256_file "$B/iap2_bridge.sh" | cut -c1-16) |
| patched vbtd 260128 (built on unit) | $psha_260128 |
| patched vbtd 260820 (built on unit) | $psha_260820 |
$( [ -s "$B/libcpaac.so" ] && echo "| libcpaac.so | $(sha256_file "$B/libcpaac.so" | cut -c1-16) |" )
$( [ -s "$B/libhudshim.so" ] && echo "| libhudshim.so | $(sha256_file "$B/libhudshim.so" | cut -c1-16) |" )
$( [ -s "$B/vspi.bplist" ] && echo "| vspi.bplist | $(sha256_file "$B/vspi.bplist" | cut -c1-16) |" )
$( [ -s "$B/iap2vs" ] && echo "| iap2vs | $(sha256_file "$B/iap2vs" | cut -c1-16) |" )

AP: ssid=$SSID  psk=$( [ "$PSK" = "__AUTO_PER_CAR_PSK__" ] && echo "<unique random per car: /rw_data/om/iap2/ap.psk>" || echo "<custom AP.txt>" )
EOF

echo "bundle: $B"
ls -l "$B"
