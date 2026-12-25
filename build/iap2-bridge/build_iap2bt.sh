#!/bin/bash
# build_iap2bt.sh — build iap2bt for the unit on macOS.
#
# musl + static, non-PIE. rustc's musl target picks rcrt1.o (static-pie startup) by default, which
# produced a binary that segfaults at startup on a real kernel; forcing static relocation + -static
# switches it to crt1.o and the result runs (verified in QEMU: banner prints, config error as expected).
set -eu
D=$(cd "$(dirname "$0")" && pwd)
SHARE=${SHARE:-$D/../../third_party/ioniq5-mods/iap2-bridge}
CARGO_ENCODED_RUSTFLAGS="-Clinker=$D/zig-ld.sh"$'\x1f'-Clink-self-contained=yes$'\x1f'-Crelocation-model=static$'\x1f'-Ctarget-feature=+crt-static$'\x1f'-Clink-arg=-static \
  rustup run "${TOOLCHAIN:-stable}" cargo build --locked --release --manifest-path "$SHARE/Cargo.toml" --target x86_64-unknown-linux-musl
BIN=$SHARE/target/x86_64-unknown-linux-musl/release/iap2bt
file "$BIN"
file "$BIN" | grep -q "ELF 64-bit LSB executable" || { echo "not a static ET_EXEC build: $BIN"; exit 1; }
echo "iap2bt: $BIN ($(shasum -a 256 "$BIN" | cut -c1-16))"
