#!/usr/bin/env bash
# gen_vspi.sh — the vehicle-state (CarPlay climate, Car Page, Car Volume & Notices) parts from LIVI:
#   vspi.bplist  LIVI's vehicleStateProtocolInfo, the /info entry that describes the car to iOS
#   iap2vs       the program that answers the phone's requests with the car's climate, telemetry,
#                volumes, notices, and interactive controls (iap2vs.rs, climate_can.rs,
#                climate_cmd.rs, volume.rs)
# Built on the host from LIVI's own source at the revision iap2bt already pins
# (livi-cp/src/{vehicle_state*,bplist,opack,image_archive}.rs from the cargo git checkout), so nothing
# is copied into this repository. Based on LIVI by Lasse Heitgres (https://github.com/f-io/LIVI),
# GPL-3.0-or-later.
#   usage: gen_vspi.sh <out.bplist> [<out iap2vs, static x86_64 for the unit>]
set -euo pipefail
OUT=${1:?usage: gen_vspi.sh <out.bplist> [<out iap2vs>]}
BIN=${2:-}
D=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$D/../.." && pwd)
REV=$(sed -n 's/^livi-helper-stack = .*rev = "\([0-9a-f]*\)".*/\1/p' "$ROOT/third_party/ioniq5-mods/iap2-bridge/Cargo.toml")
[ -n "$REV" ] || { echo "gen_vspi: LIVI rev not found in iap2-bridge/Cargo.toml" >&2; exit 1; }
CH=${CARGO_HOME:-$HOME/.cargo}
export PATH="/opt/homebrew/opt/rustup/bin:/opt/homebrew/bin:$CH/bin:$PATH"
CARGO=(rustup run "${TOOLCHAIN:-stable}" cargo)
SRC=""
for c in "$CH"/git/checkouts/livi-*/"${REV:0:7}"/native/crates/livi-cp/src; do
  [ -f "$c/vehicle_state.rs" ] && SRC=$c && break
done
if [ -z "$SRC" ]; then
  echo "gen_vspi: LIVI $REV not checked out yet - fetching via iap2-bridge" >&2
  ( cd "$ROOT/third_party/ioniq5-mods/iap2-bridge" && "${CARGO[@]}" fetch -q )
  for c in "$CH"/git/checkouts/livi-*/"${REV:0:7}"/native/crates/livi-cp/src; do
    [ -f "$c/vehicle_state.rs" ] && SRC=$c && break
  done
fi
[ -n "$SRC" ] || { echo "gen_vspi: livi-cp source for $REV not found under $CH/git/checkouts" >&2; exit 1; }

W=$D/out/vspi-gen
rm -rf "$W/src"; mkdir -p "$W/src"
# (vehicle_state.rs declares its tests module under #[cfg(test)] only: tests.rs is left out)
cp "$SRC/vehicle_state.rs" "$SRC/ui_sync.rs" "$SRC/bplist.rs" "$SRC/opack.rs" "$SRC/image_archive.rs" "$W/src/"
cp -R "$SRC/vehicle_state" "$W/src/vehicle_state"
: > "$W/src/vehicle_state/tests.rs"

python3 "$D/patch_livi_vs.py" "$W/src"

cat > "$W/Cargo.toml" <<'EOF'
[package]
name = "iap2vs"
version = "0.2.0"
edition = "2024"
publish = false
[dependencies]
serde_json = "1"
livi-base = { path = "@LIVI_BASE@" }
[target.'cfg(unix)'.dependencies]
libc = "0.2"
[workspace]
[profile.release]
opt-level = "s"
lto = true
codegen-units = 1
strip = true
panic = "abort"
EOF
sed -i.bak "s|@LIVI_BASE@|$SRC/../../livi-base|" "$W/Cargo.toml" && rm -f "$W/Cargo.toml.bak"
if [ -f "$D/vspi-Cargo.lock" ]; then
  cp "$D/vspi-Cargo.lock" "$W/Cargo.lock"
fi
cp "$D/iap2vs.rs" "$W/src/main.rs"
cp "$D/climate_can.rs" "$D/climate_cmd.rs" "$D/volume.rs" "$W/src/"
( cd "$W" && "${CARGO[@]}" run -q --locked --release -- describe 2>"$W/stderr.txt" ) > "$OUT.tmp" || { cat "$W/stderr.txt" >&2; rm -f "$OUT.tmp"; exit 1; }
grep -q '^key vehicleStateProtocolInfo$' "$W/stderr.txt" || { echo "gen_vspi: unexpected key" >&2; cat "$W/stderr.txt" >&2; exit 1; }
head -c 8 "$OUT.tmp" | grep -q '^bplist00' || { echo "gen_vspi: output is not a binary plist" >&2; exit 1; }
mv -f "$OUT.tmp" "$OUT"
echo "vspi.bplist: $(wc -c < "$OUT" | tr -d ' ') bytes (LIVI $REV)"

[ -n "$BIN" ] || exit 0
# static, non-PIE, like build_iap2bt.sh
T=x86_64-unknown-linux-musl
CARGO_ENCODED_RUSTFLAGS="-Clinker=$D/zig-ld.sh"$'\x1f'-Clink-self-contained=yes$'\x1f'-Crelocation-model=static$'\x1f'-Ctarget-feature=+crt-static$'\x1f'-Clink-arg=-static \
  "${CARGO[@]}" build -q --locked --release --manifest-path "$W/Cargo.toml" --target $T
file "$W/target/$T/release/iap2vs" | grep -q "ELF 64-bit LSB executable" || { echo "gen_vspi: iap2vs is not a static ET_EXEC" >&2; exit 1; }
cp "$W/target/$T/release/iap2vs" "$BIN" && chmod 755 "$BIN"
echo "iap2vs: $(wc -c < "$BIN" | tr -d ' ') bytes"
