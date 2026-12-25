#!/usr/bin/env bash
# make-release.sh - assemble the USB-stick release (install.sh + usb/ + docs)
# AND ready-to-unzip zero-build USB stick packages (addioCable-USB-*.zip).
#
# Usage: make-release.sh [--out DIR] [--zips-dir DIR] [--no-archive] [--no-zips]
set -euo pipefail
D=$(cd "$(dirname "$0")/.." && pwd)
OUT=""; ZIPS_DIR=""; ARCHIVE=1; MAKE_ZIPS=1
while [ $# -gt 0 ]; do
	case "$1" in
		--out) OUT=${2:?}; shift 2 ;;
		--zips-dir) ZIPS_DIR=${2:?}; shift 2 ;;
		--no-archive) ARCHIVE=0; MAKE_ZIPS=0; shift ;;
		--no-zips) MAKE_ZIPS=0; shift ;;
		*) echo "usage: $0 [--out DIR] [--zips-dir DIR] [--no-archive] [--no-zips]"; exit 2 ;;
	esac
done
V=$(cd "$D" && git describe --tags --always --dirty 2>/dev/null || date +%Y-%m-%d)
[ -n "$OUT" ] || OUT="$D/dist/addioCable-HyundaiCarplay-$V"
[ -n "$ZIPS_DIR" ] || ZIPS_DIR="$(dirname "$OUT")"
B="$D/build/iap2-bridge/bundle"
SVC="$D/build/iap2-bridge/out/om-iap2-boot.service"
for f in iap2bt iap2_bridge.sh; do
	[ -s "$B/$f" ] || { echo "missing $B/$f - build the bundle first (build/iap2-bridge/make_bundle.sh)" >&2; exit 1; }
done
[ -s "$SVC" ] || { echo "missing $SVC" >&2; exit 1; }

stale_reasons=()
for f in iap2vs climate_can climate_cmd volume; do
  if [ -s "$B/iap2vs" ] && [ "$D/build/iap2-bridge/$f.rs" -nt "$B/iap2vs" ]; then stale_reasons+=("iap2vs is older than $f.rs"); fi
done
IAP_SHARE="$D/third_party/ioniq5-mods/iap2-bridge"
if [ -n "$(find "$IAP_SHARE/src" "$IAP_SHARE/Cargo.toml" -newer "$B/iap2bt" 2>/dev/null | head -1)" ]; then
	stale_reasons+=("iap2bt is older than Rust sources")
fi
if [ -s "$B/libcpaac.so" ]; then
	for s in "$D/vendor/cpaac.c" "$D/vendor/aawireless.c" "$D/vendor/aawireless.h" "$D/build/iap2-bridge/build_cpaac_zig.sh" "$D/scripts/build-socketonly-shim.sh"; do
		if [ -s "$s" ] && [ "$s" -nt "$B/libcpaac.so" ]; then
			stale_reasons+=("libcpaac.so is older than $(basename "$s")")
			break
		fi
	done
elif [ "${ALLOW_VIDEO_ONLY:-0}" != "1" ]; then
	stale_reasons+=("libcpaac.so is missing from bundle (set ALLOW_VIDEO_ONLY=1 if intentional)")
fi
if [ -s "$IAP_SHARE/hudshim/hudshim.c" ]; then
	if [ ! -s "$B/libhudshim.so" ]; then
		stale_reasons+=("libhudshim.so is missing from bundle")
	else
		for s in "$IAP_SHARE/hudshim/hudshim.c" "$D/build/iap2-bridge/build_hudshim_zig.sh"; do
			if [ -s "$s" ] && [ "$s" -nt "$B/libhudshim.so" ]; then
				stale_reasons+=("libhudshim.so is older than $(basename "$s")")
				break
			fi
		done
	fi
fi
for s in "$D/templates/iap2_bridge.sh.in" "$D/build/iap2-bridge/gen_iap2_bridge.py" \
         "$D/build/iap2-bridge/make_bundle.sh" "$D/build/iap2-bridge/cave.s" \
         "$D/build/iap2-bridge/mkpatch_mac.py" "$B/iap2bt" "$B/libcpaac.so" "$B/libhudshim.so"; do
	if [ -s "$s" ] && [ "$s" -nt "$B/iap2_bridge.sh" ]; then
		stale_reasons+=("iap2_bridge.sh is older than $(basename "$s")")
		break
	fi
done
if [ "${#stale_reasons[@]}" -gt 0 ]; then
	echo "error: stale or incomplete bundle in $B:" >&2
	for r in "${stale_reasons[@]}"; do echo "  - $r" >&2; done
	cat >&2 <<'EOF'
Rebuild the bundle before running make-release.sh:
  OUT=build/iap2-bridge/out/cpaac-sock ./scripts/build-socketonly-shim.sh
  CPINC=build/iap2-bridge/out/cpaac-sock/cpaac.inc ./build/iap2-bridge/make_bundle.sh
EOF
	exit 1
fi

mkdir -p "$OUT/usb/iap2" "$OUT/usb/scripts" "$OUT/docs"
"$D/scripts/package-usb-wifi.sh" "$OUT/usb/iap2/usb-wifi"
install -m 755 "$D/usb-control/payload.sh" "$OUT/usb/payload.sh"
install -m 755 "$D/usb-control/payload.sh" "$OUT/usb/iap2/payload.sh"
install -m 755 "$B/iap2bt" "$OUT/usb/iap2/iap2bt"
install -m 755 "$B/iap2_bridge.sh" "$OUT/usb/iap2/iap2_bridge.sh"
if [ -s "$B/libcpaac.so" ]; then install -m 755 "$B/libcpaac.so" "$OUT/usb/iap2/libcpaac.so"; else echo "warn: no libcpaac.so (video-only bundle)"; fi
if [ -s "$B/libhudshim.so" ]; then install -m 755 "$B/libhudshim.so" "$OUT/usb/iap2/libhudshim.so"; fi
if [ -s "$B/vspi.bplist" ]; then install -m 644 "$B/vspi.bplist" "$OUT/usb/iap2/vspi.bplist"; fi
if [ -s "$B/iap2vs" ]; then install -m 755 "$B/iap2vs" "$OUT/usb/iap2/iap2vs"; fi
install -m 644 "$SVC" "$OUT/usb/iap2/om-iap2-boot.service"
HSVC="$D/build/iap2-bridge/out/om-hudshim-early.service"
if [ -s "$HSVC" ] && [ -s "$B/libhudshim.so" ]; then install -m 644 "$HSVC" "$OUT/usb/iap2/om-hudshim-early.service"; fi
install -m 755 "$D/scripts/capture-cluster.sh" "$OUT/usb/scripts/capture-cluster.sh"
install -m 755 "$D/scripts/collect_logs.sh" "$OUT/usb/scripts/collect_logs.sh"
install -m 755 "$D/scripts/collect_logs.sh" "$OUT/usb/iap2/collect_logs.sh"
install -m 755 "$D/scripts/flight_watch.sh" "$OUT/usb/scripts/flight_watch.sh"
install -m 755 "$D/scripts/flight_collect.sh" "$OUT/usb/scripts/flight_collect.sh"
install -m 755 "$D/scripts/flight_watch.sh" "$OUT/usb/iap2/flight_watch.sh"
install -m 755 "$D/scripts/preflight.sh" "$OUT/usb/scripts/preflight.sh"
install -m 755 "$D/scripts/probe-wifi.sh" "$OUT/usb/scripts/probe-wifi.sh"
install -m 755 "$D/install.sh" "$OUT/install.sh"
install -m 755 "$D/uninstall.sh" "$OUT/uninstall.sh"
for f in docs/INSTALL.md docs/SUPPORTED.md docs/USB-WIFI.md AGENTS.md README.md LICENSE NOTICE.md; do
	if [ -s "$D/$f" ]; then install -m 644 "$D/$f" "$OUT/$f"; else echo "warn: missing $D/$f"; fi
done
OPUS_COPYING="$D/third_party/ioniq5-mods/iap2-bridge/third_party/opus-1.6.1/COPYING"
if [ -s "$OPUS_COPYING" ]; then
	install -m 644 "$OPUS_COPYING" "$OUT/LICENSE.opus"
fi

sha256_run() {
	if command -v shasum >/dev/null 2>&1; then
		shasum -a 256 "$@"
	elif command -v sha256sum >/dev/null 2>&1; then
		sha256sum "$@"
	else
		echo "error: neither 'shasum' nor 'sha256sum' found" >&2
		return 1
	fi
}
( cd "$OUT/usb/iap2" && find . -type f ! -name SHA256SUMS | sed 's|^\./||' | sort | xargs sh -c 'if command -v shasum >/dev/null 2>&1; then shasum -a 256 "$@"; else sha256sum "$@"; fi' _ > SHA256SUMS )
( cd "$OUT/usb/iap2" && sha256_run -c SHA256SUMS >/dev/null )
( cd "$OUT/usb" && find . -type f ! -name SHA256SUMS | sed 's|^\./||' | sort | xargs sh -c 'if command -v shasum >/dev/null 2>&1; then shasum -a 256 "$@"; else sha256sum "$@"; fi' _ > SHA256SUMS )
( cd "$OUT" && find usb -type f | sort | xargs sh -c 'if command -v shasum >/dev/null 2>&1; then shasum -a 256 "$@"; else sha256sum "$@"; fi' _ > SHA256SUMS )
echo "release: $OUT"
( cd "$OUT" && sha256_run -c SHA256SUMS >/dev/null && echo "SHA256SUMS OK" )
if [ "$ARCHIVE" = 1 ]; then
	( cd "$(dirname "$OUT")" && tar -czf "$(basename "$OUT").tar.gz" "$(basename "$OUT")" )
	echo "archive: $OUT.tar.gz"
fi

# ---- Ready-to-unzip zero-build USB stick packages (no local AP.txt secret!) ----------------
if [ "$MAKE_ZIPS" = 1 ]; then
	mkdir -p "$ZIPS_DIR"
	PUBTMP=$(mktemp -d)
	trap 'rm -rf "$PUBTMP"' EXIT

	cp -R "$OUT/usb" "$PUBTMP/usb"

	# Always regenerate iap2_bridge.sh with PSK=__AUTO_PER_CAR_PSK__ so public zips NEVER contain
	# a builder's personal AP.txt Wi-Fi password; each car generates its own /rw_data/om/iap2/ap.psk.
	BD="$D/build/iap2-bridge"
	P260128="$BD/vbtd_patch.inc"; [ -s "$BD/out/vbtd_patch.inc" ] && P260128="$BD/out/vbtd_patch.inc"
	P260820="$BD/vbtd_patch_260820.inc"; [ -s "$BD/out/vbtd_patch_260820.inc" ] && P260820="$BD/out/vbtd_patch_260820.inc"
	PATCH_260820_INC="$P260820" python3 -I "$BD/gen_iap2_bridge.py" \
		"$D/templates/iap2_bridge.sh.in" "$P260128" "$BD/out/cpaac.inc" \
		"$PUBTMP/usb/iap2/iap2_bridge.sh" "Hyundai-CarPlay" "__AUTO_PER_CAR_PSK__" "$BD/out/hudshim.inc" >/dev/null
	chmod 755 "$PUBTMP/usb/iap2/iap2_bridge.sh"
	bash -n "$PUBTMP/usb/iap2/iap2_bridge.sh"
	grep -q '^SSID=Hyundai-CarPlay; PSK=__AUTO_PER_CAR_PSK__$' "$PUBTMP/usb/iap2/iap2_bridge.sh" || {
		echo "error: public zip iap2_bridge.sh missing __AUTO_PER_CAR_PSK__" >&2; exit 1
	}
	if [ -s "$BD/AP.txt" ]; then
		_local_psk=$(tr -d '\r\n' < "$BD/AP.txt")
		if [ -n "$_local_psk" ] && grep -qF "$_local_psk" "$PUBTMP/usb/iap2/iap2_bridge.sh"; then
			echo "SECURITY ERROR: local AP.txt PSK leaked into public zip iap2_bridge.sh!" >&2
			exit 1
		fi
	fi

	# Recompute and verify SHA256SUMS for the clean public usb/ tree (iap2/ first, then root)
	( cd "$PUBTMP/usb/iap2" && find . -type f ! -name SHA256SUMS | sed 's|^\./||' | sort | xargs sh -c 'if command -v shasum >/dev/null 2>&1; then shasum -a 256 "$@"; else sha256sum "$@"; fi' _ > SHA256SUMS )
	( cd "$PUBTMP/usb/iap2" && sha256_run -c SHA256SUMS >/dev/null )
	( cd "$PUBTMP/usb" && find . -type f ! -name SHA256SUMS | sed 's|^\./||' | sort | xargs sh -c 'if command -v shasum >/dev/null 2>&1; then shasum -a 256 "$@"; else sha256sum "$@"; fi' _ > SHA256SUMS )
	( cd "$PUBTMP/usb" && sha256_run -c SHA256SUMS >/dev/null )

	python3 - "$PUBTMP/usb" "$ZIPS_DIR" "$D" "$V" <<'PYEOF'
import os, stat, sys, zipfile

usb_dir, zips_dir, repo_dir, ver = sys.argv[1:5]

INSTALL_README = f"""addioCable ({ver}) — Ready-to-Use USB Stick Package
=====================================================
Wireless Apple CarPlay & Wireless Android Auto for rooted Hyundai/Kia Gen5W_L (260128 or 260820)

HOW TO INSTALL OR UPDATE (NO COMPUTER TOOLS NEEDED):
  1. Copy ALL files and folders from this zip directly onto the main (top) folder
     of your FAT32/exFAT jailbreak USB stick.
     - If asked whether to replace 'payload.sh', click Replace.
     - Make sure 'payload.sh', 'iap2', 'scripts', and 'deploy' sit directly on the
       USB drive (for example E:\\payload.sh), NOT hidden inside a subfolder!
  2. In your car (parked, car ON in READY mode, screen finished loading):
     Plug the USB stick into the front USB data port.
  3. Wait 15-30 seconds:
     - If your car software isn't supported, it changes NOTHING and writes why in INSTALL.log.
     - If supported, it installs automatically and reboots the screen.
  4. Unplug the USB stick while the screen restarts (Hyundai logo).
  5. Pair your iPhone and/or Android phone once via Bluetooth — Wireless CarPlay /
     Wireless Android Auto starts automatically! (Each car generates its own private
     random 5 GHz Wi-Fi password automatically.)

HOW TO UNINSTALL LATER (100% BACK TO FACTORY):
  - Download 'addioCable-USB-Uninstall.zip', copy its files onto your USB stick, and
    plug it into the car (OR just create a file named 'uninstall-carplay.txt' or
    'uninstall.txt' on your USB stick and plug it into the car).

COEXISTENCE WITH IONIQ TOOLS (ioniqApp):
  - If you also use IONIQ Tools (ioniqApp), unzip both packages directly onto the
    same USB stick in either order (click Replace if asked — no file renaming needed!).

Source code & full documentation (GPL-3.0-or-later):
  https://github.com/LocalPaperAI/addioCable-HyundaiCarplay
"""

UNINSTALL_README = f"""addioCable ({ver}) — 1-Step Factory Uninstall USB Package
===========================================================

HOW TO UNINSTALL (BACK TO 100% FACTORY STOCK):
  1. Copy ALL files from this zip ('payload.sh' and 'uninstall-carplay') directly onto
     the main (top) folder of your FAT32/exFAT USB stick (click Replace if asked).
     - Using 'uninstall-carplay' (included) removes ONLY addioCable while keeping
       IONIQ Tools (ioniqApp) intact if you also use it on the same USB stick.
     - To remove everything (both addioCable and IONIQ Tools), create 'uninstall-all.txt'
       (or 'uninstall.txt') instead.
  2. Turn your car ON (parked) and wait for the screen to finish loading.
  3. Plug the USB stick into the car's front USB data port.
  4. Wait 10-20 seconds — the screen will reboot automatically.
  5. Unplug the USB stick while the screen restarts.

Done! addioCable is completely removed and UNINSTALLED.txt is written on the stick.

Source code & documentation:
  https://github.com/LocalPaperAI/addioCable-HyundaiCarplay
"""

COLLECT_README = f"""addioCable ({ver}) — 1-Step Privacy-Safe Log Collector USB Package
====================================================================

HOW TO COLLECT DIAGNOSTIC LOGS (NO REBOOT, CHANGES NOTHING):
  1. Copy ALL files and folders from this zip ('payload.sh', 'scripts', 'collect')
     directly onto the main (top) folder of your FAT32/exFAT USB stick (click Replace if asked).
  2. Turn your car ON (parked) and wait for the screen to finish loading.
  3. Plug the USB stick into the car's front USB data port and wait ~15 seconds
     until the car screen pops up "addioCable - Logs Ready".
  4. Unplug the USB stick, plug it into your computer, and drag-and-drop
     'addioCable-bugreport.txt' directly into your GitHub Issue:
       https://github.com/LocalPaperAI/addioCable-HyundaiCarplay/issues/new/choose

PRIVACY:
  All Wi-Fi passwords, VINs, phone numbers, and unique device MAC addresses are
  automatically redacted before the report is written to the USB stick.
"""

def add_file(zf, arcname, src_path, exec_bit=False):
    st = os.stat(src_path)
    zi = zipfile.ZipInfo.from_file(src_path, arcname)
    zi.compress_type = zipfile.ZIP_DEFLATED
    mode = 0o755 if (exec_bit or (st.st_mode & stat.S_IXUSR)) else 0o644
    zi.external_attr = (stat.S_IFREG | mode) << 16
    with open(src_path, "rb") as f:
        zf.writestr(zi, f.read(), compress_type=zipfile.ZIP_DEFLATED)

def add_text(zf, arcname, text):
    zi = zipfile.ZipInfo(arcname, (2026, 12, 21, 12, 0, 0))
    zi.compress_type = zipfile.ZIP_DEFLATED
    zi.external_attr = (stat.S_IFREG | 0o644) << 16
    zf.writestr(zi, text.encode("utf-8"), compress_type=zipfile.ZIP_DEFLATED)

def build_install_zip(filename, mode_marker=None):
    out_path = os.path.join(zips_dir, filename)
    with zipfile.ZipFile(out_path, "w", compression=zipfile.ZIP_DEFLATED) as zf:
        add_text(zf, "README-FIRST.txt", INSTALL_README)
        for root, dirs, files in os.walk(usb_dir):
            dirs.sort()
            for fn in sorted(files):
                full = os.path.join(root, fn)
                rel = os.path.relpath(full, usb_dir).replace(os.sep, "/")
                add_file(zf, rel, full)
        # Non-empty 2-byte markers avoid 0-byte cluster quirks on FAT32/exFAT drivers
        add_text(zf, "deploy", "1\n")
        if mode_marker:
            add_text(zf, mode_marker, "1\n")
        for doc in ("LICENSE", "NOTICE.md"):
            p = os.path.join(repo_dir, doc)
            if os.path.isfile(p):
                add_file(zf, doc, p)
        opus_copying = os.path.join(repo_dir, "third_party/ioniq5-mods/iap2-bridge/third_party/opus-1.6.1/COPYING")
        if os.path.isfile(opus_copying):
            add_file(zf, "LICENSE.opus", opus_copying)
    print(f"usb-zip: {out_path} ({os.path.getsize(out_path)} B)")

# No control payload or deployment marker in the standalone read-only probe.
with zipfile.ZipFile(os.path.join(zips_dir, "addioCable-USB-WiFi-Probe.zip"), "w") as zf:
    add_file(zf, "payload.sh", os.path.join(repo_dir, "scripts/probe-usb-wifi.sh"), True)
    add_file(zf, "scripts/preflight.sh", os.path.join(usb_dir, "scripts/preflight.sh"))
    for root, dirs, files in os.walk(os.path.join(usb_dir, "iap2/usb-wifi")):
        for name in sorted(files):
            path = os.path.join(root, name)
            add_file(zf, os.path.relpath(path, usb_dir), path)

build_install_zip("addioCable-USB-Install.zip", mode_marker=None)
build_install_zip("addioCable-USB-Install-CarPlay-Only.zip", mode_marker="mode-carplay")
build_install_zip("addioCable-USB-Install-AndroidAuto-Only.zip", mode_marker="mode-aa")

uninst_path = os.path.join(zips_dir, "addioCable-USB-Uninstall.zip")
with zipfile.ZipFile(uninst_path, "w", compression=zipfile.ZIP_DEFLATED) as zf:
    add_text(zf, "README-FIRST.txt", UNINSTALL_README)
    add_file(zf, "payload.sh", os.path.join(usb_dir, "payload.sh"), exec_bit=True)
    add_text(zf, "uninstall-carplay", "1\n")
    for doc in ("LICENSE", "NOTICE.md"):
        p = os.path.join(repo_dir, doc)
        if os.path.isfile(p):
            add_file(zf, doc, p)
print(f"usb-zip: {uninst_path} ({os.path.getsize(uninst_path)} B)")

collect_path = os.path.join(zips_dir, "addioCable-USB-Collect-Logs.zip")
with zipfile.ZipFile(collect_path, "w", compression=zipfile.ZIP_DEFLATED) as zf:
    add_text(zf, "README-FIRST.txt", COLLECT_README)
    add_file(zf, "payload.sh", os.path.join(usb_dir, "payload.sh"), exec_bit=True)
    add_file(zf, "scripts/collect_logs.sh", os.path.join(usb_dir, "scripts", "collect_logs.sh"), exec_bit=True)
    vs_bin = os.path.join(usb_dir, "iap2", "iap2vs")
    if os.path.isfile(vs_bin):
        add_file(zf, "iap2/iap2vs", vs_bin, exec_bit=True)
    add_text(zf, "collect", "1\n")
    for doc in ("LICENSE", "NOTICE.md"):
        p = os.path.join(repo_dir, doc)
        if os.path.isfile(p):
            add_file(zf, doc, p)
print(f"usb-zip: {collect_path} ({os.path.getsize(collect_path)} B)")
PYEOF
fi
