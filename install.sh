#!/usr/bin/env bash
# install.sh - guided installer & updater for addioCable (Wireless CarPlay & Android Auto).
#
# Usage:
#   ./install.sh                                          (guided: auto-detects USB stick, builds if needed)
#   ./install.sh [--carplay | --aa | --both] [/path/to/USB]
#   ./install.sh --rebuild [/path/to/USB]                 (force rebuild before writing USB stick)
#   ./install.sh --uninstall [/path/to/USB]               (arm full factory uninstall on USB stick)
#
# Works both from a pre-built release folder (contains usb/) and directly from the git repo.
set -euo pipefail

D=$(cd "$(dirname "$0")" && pwd)
MODE=install
WMODE=""
REBUILD=0
WITH_AIO=0
NO_AIO=0
GUIDED=0
ALLOW_DIR=0
IONIQAPP_DIR="${IONIQAPP_DIR:-$D/../ioniqApp}"
V=""

usage() {
	cat <<'EOF'
addioCable installer — Wireless Apple CarPlay & Android Auto for Hyundai/Kia Gen5W_L

Usage:
  ./install.sh                                   Guided install or update (auto-detects USB stick)
  ./install.sh /path/to/USB                      Install or update onto a specific USB stick
  ./install.sh --both /path/to/USB               Choose mode without prompt (--carplay, --aa, or --both)
  ./install.sh --aio [/path/to/USB]              All-in-One: stage BOTH addioCable & IONIQ Tools (ioniqApp)
  ./install.sh --rebuild [/path/to/USB]          Force a fresh build before copying to the USB stick
  ./install.sh --collect [/path/to/USB]          Prepare the USB stick to collect privacy-redacted logs (no reboot)
  ./install.sh --uninstall [/path/to/USB]        Prepare the USB stick to completely uninstall addioCable
  ./install.sh --allow-dir /path/to/dir          Allow staging into a non-USB local directory (testing)

Need to uninstall? You can also run: ./uninstall.sh
EOF
}

norm_mode() {
	case "${1:-}" in
		carplay|cp|CARPLAY|CP) echo "carplay" ;;
		aa|android-auto|android_auto|androidauto|AA|ANDROID-AUTO|ANDROID_AUTO|ANDROIDAUTO) echo "aa" ;;
		both|all|BOTH|ALL) echo "both" ;;
		*) return 1 ;;
	esac
}

sha256_check() {
	if command -v shasum >/dev/null 2>&1; then
		shasum -a 256 -c "$1" >/dev/null
	elif command -v sha256sum >/dev/null 2>&1; then
		sha256sum -c "$1" >/dev/null
	else
		echo "error: neither 'shasum' nor 'sha256sum' is installed" >&2
		return 1
	fi
}

pick_usb_stick() {
	local action_label="$1"
	local candidates=()
	local priority=()
	local root v bn

	for root in /Volumes /media/"${USER:-}" /run/media/"${USER:-}" /mnt; do
		[ -d "$root" ] || continue
		for v in "$root"/*; do
			[ -d "$v" ] && [ -w "$v" ] || continue
			bn=$(basename "$v")
			case "$bn" in
				"Macintosh HD"*|"Preboot"|"Recovery"|"Update"|"VM"|"Data"|"Time Machine"*|".timemachine"|"com.apple."*) continue ;;
			esac
			if [ -f "$v/payload.sh" ] || [ -d "$v/iap2" ] || [ -f "$v/sinon-busybox" ] || [ -f "$v/busybox" ]; then
				priority+=("$v")
			else
				candidates+=("$v")
			fi
		done
	done

	local all=("${priority[@]+"${priority[@]}"}" "${candidates[@]+"${candidates[@]}"}")

	if [ "${#all[@]}" -eq 0 ]; then
		echo "No writable USB stick was detected automatically." >&2
		echo "" >&2
		echo "Plug in your FAT32/exFAT jailbreak USB stick and re-run:" >&2
		echo "  ./install.sh" >&2
		echo "Or pass the USB folder path directly, for example:" >&2
		echo "  ./install.sh /Volumes/YOUR_USB_NAME      (macOS)" >&2
		echo "  ./install.sh /media/$USER/YOUR_USB_NAME  (Linux)" >&2
		exit 1
	fi

	if [ ! -t 0 ]; then
		if [ "${#priority[@]}" -eq 1 ]; then
			V="${priority[0]}"
			echo "Auto-selected USB stick: $V"
			return 0
		fi
		echo "error: pass the USB stick path explicitly in non-interactive mode (e.g. ./install.sh /Volumes/<STICK>)" >&2
		exit 2
	fi

	if [ "${#priority[@]}" -eq 1 ] && [ "${#candidates[@]}" -eq 0 ]; then
		V="${priority[0]}"
		printf 'Found jailbreak USB stick: "%s"\n' "$V"
		printf 'Use this USB stick to %s? [Y/n] ' "$action_label"
		read -r ans
		case "${ans:-y}" in
			[yY]|[yY][eE][sS]|"") return 0 ;;
			*) echo "Cancelled."; exit 1 ;;
		esac
	fi

	echo "Select the USB stick to $action_label:"
	local i=1 tag
	for v in "${all[@]}"; do
		tag=""
		if [ -f "$v/payload.sh" ] || [ -d "$v/iap2" ] || [ -f "$v/sinon-busybox" ] || [ -f "$v/busybox" ]; then
			tag=" (detected jailbreak/addioCable stick)"
		fi
		echo "  $i) $v$tag"
		i=$((i + 1))
	done
	while :; do
		printf "Enter number [1-%d] (or q to quit): " "${#all[@]}"
		read -r sel
		case "$sel" in
			q|Q) echo "Cancelled."; exit 1 ;;
			''|*[!0-9]*) echo "Please enter a number between 1 and ${#all[@]}." ;;
			*)
				if [ "$sel" -ge 1 ] && [ "$sel" -le "${#all[@]}" ]; then
					V="${all[$((sel - 1))]}"
					return 0
				fi
				echo "Please enter a number between 1 and ${#all[@]}."
				;;
		esac
	done
}

bundle_needs_build() {
	local b="$D/build/iap2-bridge/bundle"
	local iap="$D/third_party/ioniq5-mods/iap2-bridge"
	[ "$REBUILD" -eq 1 ] && return 0
	[ -s "$b/iap2bt" ] && [ -s "$b/iap2_bridge.sh" ] && [ -s "$b/libcpaac.so" ] || return 0
	[ -n "$(find "$iap/src" "$iap/Cargo.toml" -newer "$b/iap2bt" 2>/dev/null | head -1)" ] && return 0
	local s
	for s in "$D/vendor/cpaac.c" "$D/vendor/aawireless.c" "$D/vendor/aawireless.h" \
	         "$D/build/iap2-bridge/build_cpaac_zig.sh" "$D/scripts/build-socketonly-shim.sh"; do
		[ -s "$s" ] && [ "$s" -nt "$b/libcpaac.so" ] && return 0
	done
	for s in "$D/templates/iap2_bridge.sh.in" "$D/build/iap2-bridge/gen_iap2_bridge.py" \
	         "$D/build/iap2-bridge/make_bundle.sh" "$D/build/iap2-bridge/cave.s" \
	         "$D/build/iap2-bridge/mkpatch_mac.py" "$b/iap2bt" "$b/libcpaac.so"; do
		[ -s "$s" ] && [ "$s" -nt "$b/iap2_bridge.sh" ] && return 0
	done
	if [ -s "$D/build/iap2-bridge/out/libhudshim.so" ] || [ -s "$iap/hudshim/hudshim.c" ]; then
		[ -s "$b/libhudshim.so" ] || return 0
		for s in "$iap/hudshim/hudshim.c" "$D/build/iap2-bridge/build_hudshim_zig.sh"; do
			[ -s "$s" ] && [ "$s" -nt "$b/libhudshim.so" ] && return 0
		done
	fi
	return 1
}

check_build_tools() {
	local missing=()
	command -v zig >/dev/null 2>&1 || missing+=("zig")
	command -v python3 >/dev/null 2>&1 || missing+=("python3")
	if ! command -v rustup >/dev/null 2>&1 && ! [ -x "/opt/homebrew/opt/rustup/bin/rustup" ]; then
		missing+=("rustup")
	fi
	if [ "${#missing[@]}" -gt 0 ]; then
		echo "error: missing required build tool(s): ${missing[*]}" >&2
		echo "" >&2
		echo "Tip: You don't need to build from source! Download the ready-to-use USB zip" >&2
		echo "straight from GitHub Releases (addioCable-USB-Install.zip) and unzip onto your USB stick:" >&2
		echo "  https://github.com/LocalPaperAI/addioCable-HyundaiCarplay/releases/latest" >&2
		echo "" >&2
		echo "Or to build from source, install once:" >&2
		echo "  macOS (Homebrew): brew install zig llvm rustup python3 && rustup target add x86_64-unknown-linux-musl" >&2
		echo "  Linux: install zig, llvm/clang, python3, and rustup + target x86_64-unknown-linux-musl" >&2
		exit 1
	fi
}

build_bundle_if_needed() {
	bundle_needs_build || return 0
	check_build_tools
	echo ""
	echo "=== Building latest addioCable software (takes ~20-40 seconds, zero car files needed) ==="
	export PATH="/opt/homebrew/opt/rustup/bin:/opt/homebrew/bin:${HOME}/.cargo/bin:${PATH}"
	echo "[1/3] Building wireless bridge (iap2bt)..."
	"$D/build/iap2-bridge/build_iap2bt.sh"
	echo "[2/3] Building audio & Android Auto shim (libcpaac.so)..."
	OUT="$D/build/iap2-bridge/out/cpaac-sock" "$D/scripts/build-socketonly-shim.sh"
	echo "[3/3] Packaging head-unit bundle..."
	CPINC="$D/build/iap2-bridge/out/cpaac-sock/cpaac.inc" "$D/build/iap2-bridge/make_bundle.sh"
	echo "Build complete!"
	echo ""
}

while [ $# -gt 0 ]; do
	case "$1" in
		-h|--help)
			usage; exit 0 ;;
		--uninstall)
			MODE=uninstall; shift ;;
		--collect|--logs)
			MODE=collect; shift ;;
		--rebuild)
			REBUILD=1; shift ;;
		--aio|--with-ioniqtools)
			WITH_AIO=1; shift ;;
		--no-aio)
			NO_AIO=1; shift ;;
		--allow-dir)
			ALLOW_DIR=1; shift ;;
		--carplay)
			WMODE=carplay; shift ;;
		--aa|--android-auto)
			WMODE=aa; shift ;;
		--both)
			WMODE=both; shift ;;
		--mode)
			[ $# -ge 2 ] || { echo "error: --mode requires an argument" >&2; usage >&2; exit 2; }
			WMODE=$(norm_mode "$2") || { echo "error: unknown mode '$2' (expected carplay, aa, or both)" >&2; usage >&2; exit 2; }
			shift 2 ;;
		--mode=*)
			_mv=${1#--mode=}
			WMODE=$(norm_mode "$_mv") || { echo "error: unknown mode '$_mv' (expected carplay, aa, or both)" >&2; usage >&2; exit 2; }
			shift ;;
		-*)
			echo "error: unknown option '$1'" >&2; usage >&2; exit 2 ;;
		*)
			if [ -n "$V" ]; then
				echo "error: unexpected argument '$1'" >&2; usage >&2; exit 2
			fi
			V="$1"; shift ;;
	esac
done

if [ -z "$V" ]; then
	GUIDED=1
	if [ "$MODE" = "uninstall" ]; then
		pick_usb_stick "UNINSTALL addioCable"
	elif [ "$MODE" = "collect" ]; then
		pick_usb_stick "collect diagnostic logs"
	else
		pick_usb_stick "install/update addioCable"
	fi
fi

[ -d "$V" ] || { echo "error: not a mounted folder: $V" >&2; exit 1; }
[ -w "$V" ] || { echo "error: USB folder is not writable: $V" >&2; exit 1; }

validate_target_dir() {
	local vr dr hr
	vr=$(cd "$V" && pwd -P)
	dr=$(cd "$D" && pwd -P)
	hr=""
	[ -n "${HOME:-}" ] && [ -d "$HOME" ] && hr=$(cd "$HOME" && pwd -P)
	case "$vr" in
		/|/System|/System/*|/usr|/usr/*|/etc|/etc/*|/var|/bin|/sbin|/Users|/home|/Volumes|/media|/mnt|/opt|/Library|/Applications)
			echo "error: refusing unsafe target directory: $vr" >&2
			exit 1 ;;
	esac
	if [ -n "$hr" ] && [ "$vr" = "$hr" ]; then
		echo "error: refusing home directory as USB target: $vr" >&2
		exit 1
	fi
	if [ "$vr" = "$dr" ] || [[ "$vr" == "$dr"/* ]] || [[ "$dr" == "$vr"/* ]]; then
		echo "error: refusing repository tree as USB target: $vr" >&2
		exit 1
	fi
	if [ "$ALLOW_DIR" -eq 0 ]; then
		if [ "$(uname -s)" = "Darwin" ]; then
			local di mp
			di=$(diskutil info "$vr" 2>/dev/null || true)
			mp=$(printf '%s\n' "$di" | sed -n 's/^[[:space:]]*Mount Point:[[:space:]]*//p' | head -n 1)
			if [ -z "$mp" ] || [ "$mp" != "$vr" ]; then
				echo "error: '$vr' is not a mounted removable volume root (pass --allow-dir to stage into a regular directory)" >&2
				exit 1
			fi
			if ! printf '%s\n' "$di" | grep -qiE '(File System Personality|Type \(Bundle\)):.*(FAT|MS-DOS|ExFAT|msdos|exfat)|Protocol:.*USB|Removable Media:.*Removable'; then
				echo "error: '$vr' does not look like a FAT/exFAT or USB removable volume (pass --allow-dir to override)" >&2
				exit 1
			fi
		else
			local fstype="" mpt=""
			if command -v findmnt >/dev/null 2>&1; then
				mpt=$(findmnt -n -o TARGET --mountpoint "$vr" 2>/dev/null || true)
				fstype=$(findmnt -n -o FSTYPE --mountpoint "$vr" 2>/dev/null || true)
			else
				if command -v mountpoint >/dev/null 2>&1 && mountpoint -q "$vr"; then
					mpt="$vr"
				fi
				fstype=$(df -T "$vr" 2>/dev/null | awk 'NR==2{print $2}')
			fi
			if [ -z "$mpt" ] || ! printf '%s\n' "$fstype" | grep -qiE '^(vfat|exfat|msdos|fuseblk)$'; then
				echo "error: '$vr' is not a mounted FAT/exFAT removable volume (fstype=${fstype:-unknown}; pass --allow-dir to override)" >&2
				exit 1
			fi
		fi
	fi
}
validate_target_dir

{ [ -f "$V/sinon-busybox" ] || [ -f "$V/busybox" ]; } || echo "Note: no static busybox on the stick (that's fine — the car's built-in busybox will be used)."

ALL_MARKERS=(
	deploy deploy-all uninstall uninstall-carplay uninstall-all
	mode-carplay mode-aa mode-both
	enable-ap disable-ap wiredboot wireless
	collect collect-keep
	diag-on diag-off sniff-on sniff-off chanim-on chanim-off
	ht40-on ht40-off vht80-on vht80-off no-vht vht-on band-24 band-5
	apsd-on apsd-off ampdu-stock ampdu-lowlat ampdu-txaggr-on ampdu-txaggr-off p2p-on p2p-off
	alertpcm-on alertpcm-off altopus48-on altopus48-off
	frames-on frames-off delay-on delay-off aa-precond-on aa-precond-off aa-dhu-on aa-dhu-off aa-gal-latest aa-gal-16 aa-gal-stock
	smooth-off smooth-max3 smooth-max6 smooth-max15 clear-smooth
	margin-on margin-off rt-on rt-off
	set-display clear-display display-stock finalize reboot reboot-hu
	corners-on corners-viewarea corners-mask corners-off
	lang-en lang-de lang-fr lang-it lang-sv lang-tr lang-pl lang-es lang-sk
	theme-vehicle theme-sensor theme-dark theme-light
	hud-demo capture-cluster pull-libs probe-wifi
	hudshim-on hudshim-off flight-box flight-off
	vs-on vs-off vs-classic vs-apps vs-ultra dock-bottom dock-default cmd-temp cmd-all cmd-off
)

clear_markers() {
	local m
	for m in "${ALL_MARKERS[@]}"; do
		rm -f "$V/$m" "$V/$m.done"
	done
	rm -f "$V"/[Uu][Nn][Ii][Nn][Ss][Tt][Aa][Ll][Ll] "$V"/[Uu][Nn][Ii][Nn][Ss][Tt][Aa][Ll][Ll].[Tt][Xx][Tt] "$V/UNINSTALLED.txt"
	rm -f "$V"/[Uu][Nn][Ii][Nn][Ss][Tt][Aa][Ll][Ll]-[Cc][Aa][Rr][Pp][Ll][Aa][Yy].[Tt][Xx][Tt]
	rm -f "$V"/[Uu][Nn][Ii][Nn][Ss][Tt][Aa][Ll][Ll]-[Aa][Ll][Ll].[Tt][Xx][Tt]
	rm -f "$V"/[Dd][Ee][Pp][Ll][Oo][Yy].[Tt][Xx][Tt] "$V"/[Dd][Ee][Pp][Ll][Oo][Yy]-[Aa][Ll][Ll].[Tt][Xx][Tt]
	rm -f "$V"/[Cc][Oo][Ll][Ll][Ee][Cc][Tt].[Tt][Xx][Tt] "$V"/[Cc][Oo][Ll][Ll][Ee][Cc][Tt]-[Kk][Ee][Ee][Pp].[Tt][Xx][Tt]
	rm -f "$V"/[Ll][Oo][Gg][Ss] "$V"/[Ll][Oo][Gg][Ss].[Tt][Xx][Tt] "$V/LOGS-READY.txt"
}

if [ "$MODE" = "collect" ]; then
	if [ -f "$D/usb/payload.sh" ]; then
		cp "$D/usb/payload.sh" "$V/payload.sh"
	elif [ -f "$D/usb-control/payload.sh" ]; then
		cp "$D/usb-control/payload.sh" "$V/payload.sh"
	elif [ ! -f "$V/payload.sh" ]; then
		echo "error: no payload.sh on $V and none found in $D" >&2; exit 1
	fi
	mkdir -p "$V/scripts"
	if [ -f "$D/usb/scripts/collect_logs.sh" ]; then
		cp "$D/usb/scripts/collect_logs.sh" "$V/scripts/collect_logs.sh"
	elif [ -f "$D/scripts/collect_logs.sh" ]; then
		cp "$D/scripts/collect_logs.sh" "$V/scripts/collect_logs.sh"
	else
		echo "error: collect_logs.sh not found in $D" >&2; exit 1
	fi
	clear_markers
	printf '1\n' > "$V/collect"
	sync
	echo ""
	echo "================================================================"
	echo "  USB stick is ready to COLLECT DIAGNOSTIC LOGS ($V)"
	echo "================================================================"
	echo ""
	echo "In your car (parked, car ON — does NOT reboot or change settings):"
	echo "  1. Safely eject this USB stick from your computer."
	echo "  2. Plug the USB stick into the car's front USB data port."
	echo "  3. Wait a minute or two until the car screen pops up 'addioCable - Logs Ready'."
	echo "  4. Unplug the USB stick, plug it into your computer, and attach"
	echo "     'addioCable-bugreport.txt' to your GitHub Issue:"
	echo "       https://github.com/LocalPaperAI/addioCable-HyundaiCarplay/issues/new/choose"
	echo ""
	echo "(Wi-Fi passwords, VINs, phone numbers, and unique MACs are automatically redacted.)"
	exit 0
fi

if [ "$MODE" = "uninstall" ]; then
	# The payload of another tool, or an old one of ours, does not know the marker: the car would do nothing
	if ! grep -q 'uninstall-carplay' "$V/payload.sh" 2>/dev/null; then
		[ -f "$D/usb/payload.sh" ] || [ -f "$D/usb-control/payload.sh" ] || {
			echo "error: no payload.sh in $D that can uninstall addioCable" >&2; exit 1; }
		if [ -f "$V/payload.sh" ]; then
			if grep -q 'deploy-ioniqapp' "$V/payload.sh" && [ -d "$V/ioniqapp" ] && [ ! -f "$V/ioniqapp/payload.sh" ]; then
				cp -p "$V/payload.sh" "$V/ioniqapp/payload.sh"
			elif [ ! -f "$V/ioniqapp/payload.sh" ]; then
				cp -p "$V/payload.sh" "$V/payload.sh.before-carplay"
			fi
		fi
		if [ -f "$D/usb/payload.sh" ]; then
			cp "$D/usb/payload.sh" "$V/payload.sh"
		else
			cp "$D/usb-control/payload.sh" "$V/payload.sh"
		fi
		echo "Copied uninstall payload onto $V"
	fi
	clear_markers
	printf '1\n' > "$V/uninstall-carplay"
	sync
	echo ""
	echo "================================================================"
	echo "  USB stick is ready to UNINSTALL addioCable ($V)"
	echo "================================================================"
	echo ""
	echo "In your car (parked):"
	echo "  1. Safely eject this USB stick from your computer."
	echo "  2. Turn the car ON (READY/Accessory) and wait for the screen to finish loading."
	echo "  3. Plug the USB stick into the car's USB data port."
	echo "  4. Wait ~10-20 seconds — the screen will reboot automatically."
	echo "  5. Unplug the USB stick while the Hyundai logo restarts."
	echo ""
	echo "Done! Your car is 100% back to factory settings (no system partitions were ever changed)."
	exit 0
fi

if [ -z "$WMODE" ]; then
	if [ -t 0 ]; then
		echo ""
		while :; do
			echo "Which wireless mode do you want in your car?"
			echo "  1) Apple CarPlay only"
			echo "  2) Android Auto only"
			echo "  3) Both Apple CarPlay & Android Auto [recommended]"
			printf "Choose 1, 2, or 3 (press Enter for 3): "
			if ! IFS= read -r _sel; then
				echo ""
				WMODE=both
				break
			fi
			case "$_sel" in
				1) WMODE=carplay; break ;;
				2) WMODE=aa; break ;;
				3|"") WMODE=both; break ;;
				*) echo "Please type 1, 2, or 3." ;;
			esac
		done
	else
		WMODE=both
		echo "Wireless mode: both (default; pass --carplay, --aa, or --both to choose explicitly)"
	fi
fi

if [ -d "$D/usb" ]; then
	SRC="$D/usb"
elif [ -x "$D/scripts/make-release.sh" ]; then
	build_bundle_if_needed
	T=$(mktemp -d); trap 'rm -rf "$T"' EXIT
	"$D/scripts/make-release.sh" --out "$T/rel" --no-archive >/dev/null
	SRC="$T/rel/usb"
else
	echo "error: no usb/ folder and no scripts/make-release.sh found in $D" >&2; exit 1
fi
[ -f "$SRC/payload.sh" ] || { echo "broken release: $SRC/payload.sh missing" >&2; exit 1; }
[ -f "$SRC/scripts/preflight.sh" ] || { echo "broken release: $SRC/scripts/preflight.sh missing" >&2; exit 1; }
if [ -f "$SRC/iap2/SHA256SUMS" ]; then
	( cd "$SRC/iap2" && sha256_check SHA256SUMS ) || { echo "error: source bundle failed iap2/SHA256SUMS check" >&2; exit 1; }
fi
if [ -f "$SRC/SHA256SUMS" ]; then
	( cd "$SRC" && sha256_check SHA256SUMS ) || { echo "error: source bundle failed SHA256SUMS check" >&2; exit 1; }
fi

if [ "$GUIDED" -eq 1 ] && [ "$WITH_AIO" -eq 0 ] && [ "$NO_AIO" -eq 0 ] && [ ! -d "$V/ioniqapp" ] && [ -t 0 ] && [ -d "$IONIQAPP_DIR/deploy" ]; then
	echo ""
	printf 'Also detected IONIQ Tools (%s). Install BOTH addioCable & IONIQ Tools (AIO)? [y/N] ' "$IONIQAPP_DIR"
	read -r _aio_ans || _aio_ans=""
	case "$_aio_ans" in
		[yY]|[yY][eE][sS]) WITH_AIO=1 ;;
	esac
fi

if [ -f "$V/payload.sh" ] && ! cmp -s "$V/payload.sh" "$SRC/payload.sh"; then
	if grep -q 'deploy-ioniqapp' "$V/payload.sh" 2>/dev/null && [ ! -f "$V/ioniqapp/payload.sh" ] && [ -d "$V/ioniqapp" ]; then
		cp -p "$V/payload.sh" "$V/ioniqapp/payload.sh"
		echo "Migrated existing IONIQ Tools payload.sh -> ioniqapp/payload.sh (bidirectional coexistence)"
	elif [ ! -f "$V/ioniqapp/payload.sh" ]; then
		cp -p "$V/payload.sh" "$V/payload.sh.before-carplay"
		echo "Backed up your previous payload.sh -> payload.sh.before-carplay"
	fi
fi
rm -rf "$V/iap2" "$V/scripts"
cp -R "$SRC"/. "$V"/

if [ "$WITH_AIO" -eq 1 ]; then
	[ -d "$IONIQAPP_DIR" ] || { echo "error: IONIQ Tools directory not found: $IONIQAPP_DIR" >&2; exit 1; }
	if [ ! -d "$IONIQAPP_DIR/build/release/ioniqapp" ]; then
		echo "Building IONIQ Tools release in $IONIQAPP_DIR..."
		make -C "$IONIQAPP_DIR" release
	fi
	rm -rf "$V/ioniqapp"
	cp -R "$IONIQAPP_DIR/build/release/ioniqapp" "$V/ioniqapp"
	if [ -f "$IONIQAPP_DIR/deploy/payload.sh" ]; then
		cp "$IONIQAPP_DIR/deploy/payload.sh" "$V/ioniqapp/payload.sh"
	fi
	( cd "$V/ioniqapp" && find . -type f ! -name SHA256SUMS ! -name '._*' | sed 's|^\./||' | sort | xargs sh -c 'if command -v shasum >/dev/null 2>&1; then shasum -a 256 "$@"; else sha256sum "$@"; fi' _ > SHA256SUMS )
	echo "Staged IONIQ Tools (ioniqapp/) alongside addioCable!"
fi

clear_markers
if [ "$WITH_AIO" -eq 1 ]; then
	printf '1\n' > "$V/deploy-all"
else
	printf '1\n' > "$V/deploy"
fi
printf '1\n' > "$V/mode-$WMODE"

if [ -f "$SRC/iap2/SHA256SUMS" ]; then
	cmp -s "$SRC/iap2/SHA256SUMS" "$V/iap2/SHA256SUMS" || { echo "error: copied iap2/SHA256SUMS differs from source bundle" >&2; exit 1; }
	( cd "$V/iap2" && sha256_check SHA256SUMS ) || { echo "error: file integrity check (iap2/SHA256SUMS) failed on $V" >&2; exit 1; }
fi
if [ -d "$V/ioniqapp" ]; then
	if [ -f "$IONIQAPP_DIR/build/release/ioniqapp/SHA256SUMS" ] && [ -f "$V/ioniqapp/SHA256SUMS" ]; then
		( cd "$V/ioniqapp" && sha256_check SHA256SUMS ) || { echo "error: file integrity check (ioniqapp/SHA256SUMS) failed on $V" >&2; exit 1; }
	fi
	( cd "$V" && {
		find iap2 scripts ioniqapp -type f ! -name '._*' ! -name '*.log' ! -name '*.done' 2>/dev/null
		[ -f payload.sh ] && echo payload.sh
	} | sort | xargs sh -c 'if command -v shasum >/dev/null 2>&1; then shasum -a 256 "$@"; else sha256sum "$@"; fi' _ > SHA256SUMS )
elif [ -f "$SRC/SHA256SUMS" ]; then
	cmp -s "$SRC/SHA256SUMS" "$V/SHA256SUMS" || { echo "error: copied SHA256SUMS differs from source bundle" >&2; exit 1; }
fi
if [ -f "$V/SHA256SUMS" ]; then
	( cd "$V" && sha256_check SHA256SUMS ) || { echo "error: file integrity check (SHA256SUMS) failed on $V" >&2; exit 1; }
fi
sync

echo ""
echo "================================================================"
echo "  USB stick is ready!  (Mode: $WMODE · Files verified)"
echo "  Location: $V"
echo "================================================================"
echo ""
echo "Next steps in your car (parked, car in READY mode):"
echo "  1. Safely eject the USB stick from your computer."
echo "  2. Start the car and wait until the infotainment screen finishes booting."
echo "  3. Plug the USB stick into the car's front USB data port."
echo "  4. Wait ~15-30 seconds:"
echo "     - The installer checks your car first. If unsupported, it changes NOTHING"
echo "       and writes the reason to INSTALL.log on the stick."
echo "     - If supported, it installs automatically and reboots the screen."
echo "  5. Unplug the USB stick while the screen is rebooting (you don't need to keep it plugged in)."
case "$WMODE" in
	carplay)
		echo "  6. Pair your iPhone once via Bluetooth — Wireless CarPlay will launch automatically." ;;
	aa)
		echo "  6. Make sure 'Wireless Android Auto' is enabled in Android Auto settings on your phone,"
		echo "     then pair your phone once via Bluetooth — Wireless Android Auto will launch automatically." ;;
	both)
		echo "  6. Pair your iPhone and/or Android phone once via Bluetooth:"
		echo "     - iPhone: launches Wireless Apple CarPlay automatically."
		echo "     - Android: enable 'Wireless Android Auto' in phone settings; launches automatically."
		echo "     - To switch phones later: open Settings -> Device Connections -> Phone Connection"
		echo "       on the car screen and tap the projection icon next to the other phone." ;;
esac
echo ""
echo "Good to know:"
echo "  - Updating later? Just run 'git pull && ./install.sh' (no need to re-copy car files)."
echo "  - Want to uninstall? Run './uninstall.sh', OR create an empty 'uninstall.txt' file on"
echo "    this USB stick and plug it into the car."
