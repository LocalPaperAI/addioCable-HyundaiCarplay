#!/bin/sh
# USB payload for the head unit's jailbreak listener (SINON or any listener that runs payload.sh
# as root from the USB stick). Drives CarPlay deployment, offline AP/stock toggling, live audio
# A/B switches, log collection, and clean rollback.
#
# Key markers (empty files at the stick root; renamed to <marker>.done after running):
#   deploy         preflight gate -> install bundle + boot units + autostart -> reboot
#   mode-carplay   set wireless projection mode to Apple CarPlay only (with deploy or standalone reboot)
#   mode-aa        set wireless projection mode to Android Auto only (with deploy or standalone reboot)
#   mode-both      set wireless projection mode to Both CarPlay & Android Auto (with deploy or standalone reboot)
#   hudshim-off    disable the early cluster TBT filter (live pass-through + stock on next boot)
#   hudshim-on     re-enable the early cluster TBT filter (default on)
#   flight-box     persistent non-rebooting in-drive blackbox + snapshotter
#   flight-off     stop and remove the in-drive blackbox watcher (no reboot)
#   uninstall      (or uninstall.txt) remove boot unit, autostart, bundle & logs -> reboot to stock
#   disable-ap     remove autostart -> reboot to stock (home Wi-Fi + SSH)
#   enable-ap      enable autostart + reset trial -> reboot to wireless CarPlay AP
#   collect        copy logs + system diagnostics to collected/ and diag/ (no reboot)
#   collect-keep   same as collect, stays armed across inserts
#   flight-box     persistent crash/disconnect blackbox: dumps past + live logs to flight-logs/ & keeps watcher running for 10 starts (no reboot)
#   flight-off     stop and remove the in-drive flight recorder watcher (no reboot)
#   finalize       reset audio config to compiled defaults, re-arm autostart, dump state
#   diag-on/off    enable/disable heavy DLT/channel/shim diagnostics (off by default)
#   sniff-on/off   enable/disable 15-min UDP pcap capture at boot (off by default)
#   vs-on/off      vehicle state (climate in CarPlay), test: describe the car to iOS, log what the phone
#                  sends and answer it with the car's own climate (heard on CAN; nothing is sent to the car without cmd-*); live from
#                  the next phone connection, kept across boots (off by default)
#   cmd-temp       with vs-on: the two set temperatures changed in CarPlay go to the car, as the stock
#                  climate screen's own commands (off by default; kept across boots)
#   cmd-all        same, plus blower, AUTO, A/C, SYNC, vents and seat heating
#   cmd-off        nothing goes to the car any more (at once + next boots)
#   dock-bottom    CarPlay dock at the bottom of the screen (iOS shows the climate there); same rules
#   dock-default   back to the stock dock
#   rhd-right/left/auto  force CarPlay right-hand drive (dock right), left-hand drive (dock left), or auto (default)
#   max20037-sdp-on/off  experimental (USB Wi-Fi only): switch front port MAX20037 from BC1.2 CDP (0x4c) to SDP (0x0c) + 1 s VBUS cycle at boot (off by default)
#   frames-on/off  live exact-frame playout timeline toggle (default: on)
#   delay-on/off   live snd_pcm_delay EMA smoothing toggle (default: 500 ms)
#   aa-precond-on/off  live: battery preconditioning on the way to a fast charger in Google Maps / Apple Maps EV Routing (default: off)
#   aa-precond-soc-<10..50>  live: minimum SoC % for auto battery preconditioning (default: 20; e.g. aa-precond-soc-17)
#   set-display    install custom iap2_display.conf -> reboot
#   clear-display  remove display.conf/display_stock (restore panel default) -> reboot
#   display-stock  opt into framework 243x91 default on 12.3" panels -> reboot
#   aa-dpi-<80..400> / aa-dpi (file with N)  live Android Auto display DPI override (e.g. aa-dpi-160)
#   aa-dpi-stock / aa-dpi-default / aa-dpi-off  restore stock Android Auto DPI (240) -> live reconnect
#   aa-dhu-on/off  experimental: report the car to Android Auto as Google's Desktop Head Unit, for official parked apps
#                  (YouTube, Layby) while stationary; driving restrictions are not touched (off by default; kept across
#                  boots) -> live reconnect.
#   aa-gal-latest / aa-gal-16 / aa-gal-stock  Android Auto protocol version to ask the phone for: 6.2 (experimental; parked
#                  video apps such as YouTube, if the phone allows them), 1.6 (default; rich cluster directions) or the
#                  car's 1.5 -> live reconnect.
#   corners-on     live: ask the phone for a square CarPlay picture, no black rounded corners (cornerMasks)
#   corners-viewarea / corners-mask  live: the same plus a view area / plus the phone's mask feature
#   corners-off    live: back to the phone's own rounded corners (default)
#   probe-wifi     read-only Wi-Fi hardware/bus/driver probe -> WIFI-PROBE.log (no reboot)
#   ampdu-default  built-in Wi-Fi back to its defaults after ampdu-lowlat, ampdu-stock or ampdu-txaggr-on -> reboot
#   reboot         reboot the head unit cleanly (no pinhole)

usb_root=$1
if [ -z "$usb_root" ] || [ ! -d "$usb_root" ]; then
	case "$0" in */*) usb_root=${0%/*} ;; *) usb_root=. ;; esac
fi
if [ ! -f "$usb_root/payload.sh" ]; then
	for d in /media/usb/*/* /media/usb/* /mnt/*; do
		[ -f "$d/payload.sh" ] && { usb_root=$d; break; }
	done
fi

usb_is_ignored() {
	[ -n "${1:-}" ] || return 1
	[ -e "$1/.ioniqapp-ignore" ] || [ -e "$1/ioniqapp-ignore" ] || \
	[ -e "$1/.ioniqapp-ignore.txt" ] || [ -e "$1/ioniqapp-ignore.txt" ]
}

# Opt-out marker (ioniqApp#199): leave permanent music/media USB drives completely untouched.
if usb_is_ignored "$usb_root"; then
	exit 0
fi

# exFAT has no execute bit; stage static busybox into /tmp if provided on the stick.
if [ -f "$usb_root/sinon-busybox" ]; then BB="$usb_root/sinon-busybox"
elif [ -f "$usb_root/busybox" ]; then BB="$usb_root/busybox"
else BB=/bin/busybox; fi
if [ -f "$BB" ]; then
	cp "$BB" /tmp/.ctlbb 2>/dev/null && chmod 755 /tmp/.ctlbb && BB=/tmp/.ctlbb
fi

usb_fsync() {
	"$BB" sync 2>/dev/null || sync 2>/dev/null || true
	_used_fs=0
	for _fsb in "$usb_root/iap2/iap2vs" /rw_data/om/b/iap2vs /rw_data/om/iap2/iap2vs "$usb_root/iap2/iap2bt" /rw_data/om/b/iap2bt /rw_data/om/iap2/iap2bt; do
		[ -f "$_fsb" ] || continue
		_run_fs="$_fsb"
		case "$_fsb" in
			"$usb_root"/*)
				cp -f "$_fsb" /tmp/.ctlfs.$$ 2>/dev/null && chmod 755 /tmp/.ctlfs.$$ 2>/dev/null && _run_fs="/tmp/.ctlfs.$$" || continue
				;;
			*)
				[ -x "$_fsb" ] || continue
				;;
		esac
		if "$_run_fs" fsync "$@" >/dev/null 2>&1; then
			_used_fs=1
		fi
		case "$_run_fs" in /tmp/.ctlfs.*) rm -f "$_run_fs" 2>/dev/null || true ;; esac
		[ "$_used_fs" = "1" ] && break
	done
	if [ "$_used_fs" != "1" ]; then
		for _p in "$@"; do
			[ -f "$_p" ] && dd if=/dev/null of="$_p" conv=notrunc,fsync >/dev/null 2>&1 || true
		done
	fi
	"$BB" sync 2>/dev/null || sync 2>/dev/null || true
}
log() { echo "$(date 2>/dev/null) $*" >> "$usb_root/CONTROL.log"; "$BB" sync 2>/dev/null || sync; }
# Copy a library that a running program can have loaded: micommanager keeps the cluster filter's two files mapped, also
# after umount -l, and writing into a mapped file can crash it. Same content: left alone. Else a new file takes its place.
stage_lib() {
	cmp -s "$1" "$2" 2>/dev/null && return 0
	if cp "$1" "$2.new" && chmod 755 "$2.new"; then
		chsmack -a '_' "$2.new" 2>/dev/null
		mv -f "$2.new" "$2" && return 0
	fi
	rm -f "$2.new"
	return 1
}
reboot_hu() {
	if [ "${MARKER_RO:-0}" = "1" ]; then
		log "reboot_hu: skipped because USB stick is read-only (MARKER_RO=1) - remove stick and reboot manually"
		return 0
	fi
	"$BB" sync 2>/dev/null || sync
	# Detach reboot into /tmp and exit payload.sh immediately so synchronous USB listeners
	# (SINON usbautomount / ERIS) release open handles on $usb_root and never deadlock
	# systemd's umount.target -> systemd-reboot.service on a black screen.
	cat > /tmp/.hu-reboot.sh <<'EOF'
#!/bin/sh
cd /tmp || exit 0
BB_BIN=${1:-/bin/busybox}
USB_MNT=${2:-}
sleep 1
"$BB_BIN" sync 2>/dev/null || sync 2>/dev/null || true
if [ -n "$USB_MNT" ]; then
	umount -l "$USB_MNT" 2>/dev/null || "$BB_BIN" umount -l "$USB_MNT" 2>/dev/null || true
fi
# Request the native reset before trying the existing reboot fallbacks.
if dbus-send --system --print-reply --reply-timeout=3000 \
	--dest=com.lge.car.micom \
	/Ihu \
	com.lge.car.micom.ihu.SetHWPeripheralReset \
	array:byte:0,0 > /tmp/.hu-reboot-dbus.log 2>&1; then
	# A method reply confirms delivery; allow time for the actual reset.
	sleep 3
fi
/bin/systemctl --no-block reboot 2>/dev/null || systemctl --no-block reboot 2>/dev/null || true
sleep 3
"$BB_BIN" sync 2>/dev/null || sync 2>/dev/null || true
/bin/systemctl --force reboot 2>/dev/null || /sbin/reboot -f 2>/dev/null || "$BB_BIN" reboot -f 2>/dev/null || reboot -f 2>/dev/null
EOF
	chmod 755 /tmp/.hu-reboot.sh 2>/dev/null || true
	if command -v setsid >/dev/null 2>&1; then
		( cd /tmp && setsid /bin/sh /tmp/.hu-reboot.sh "$BB" "$usb_root" </dev/null >/dev/null 2>&1 & )
	elif "$BB" setsid true >/dev/null 2>&1; then
		( cd /tmp && "$BB" setsid /bin/sh /tmp/.hu-reboot.sh "$BB" "$usb_root" </dev/null >/dev/null 2>&1 & )
	else
		( cd /tmp && nohup /bin/sh /tmp/.hu-reboot.sh "$BB" "$usb_root" </dev/null >/dev/null 2>&1 & )
	fi
	exit 0
}
open_smack() {
	chmod 666 "$1" 2>/dev/null
	chsmack -a '*' "$1" 2>/dev/null
}
# Is this file the marker (any case, also with ".txt")? basename and tr for every file and marker were some 3000 processes
# for a stick with nothing to do, 2 minutes in the car while CarPlay connects: only a name in capitals needs them.
is_marker() {	# <file> <marker>
	_im_b=${1##*/}
	case "$_im_b" in "$2"|"$2.txt") return 0 ;; esac
	[ ${#_im_b} -eq ${#2} ] || [ ${#_im_b} -eq $((${#2} + 4)) ] || return 1
	case "$_im_b" in *.[tT][xX][tT]) ;; *.*) return 1 ;; esac
	case "$_im_b" in *[ABCDEFGHIJKLMNOPQRSTUVWXYZ]*) ;; *) return 1 ;; esac
	_im_b=$(printf '%s' "$_im_b" | tr 'A-Z' 'a-z')
	[ "$_im_b" = "$2" ] || [ "$_im_b" = "$2.txt" ]
}
find_marker() {
	for _fm_f in "$usb_root"/*; do
		is_marker "$_fm_f" "$1" && [ -f "$_fm_f" ] || continue
		printf '%s\n' "$_fm_f"
		return 0
	done
	return 1
}
has_marker() { find_marker "$1" > /dev/null; }
# All markers, except those for the flight recorder itself.
MARKERS="deploy deploy-all mode-carplay mode-aa mode-both collect collect-keep reboot reboot-hu hudshim-off hudshim-on aa-precond-on aa-precond-off swrc-swap-on swrc-swap-off tune-up-next tune-up-prev tune-off dual-nav-on dual-nav-off tbt-onboard tbt-phone aa-dpi-stock aa-dpi-default aa-dpi-off aa-dpi aa-dhu-on aa-dhu-off aa-gal-latest aa-gal-16 aa-gal-stock disable-ap enable-ap wiredboot wireless diag-on diag-off alertpcm-on alertpcm-off altopus48-on altopus48-off ht40-on ht40-off vht80-on vht80-off no-vht vht-on band-24 band-5 apsd-on apsd-off ampdu-stock ampdu-lowlat ampdu-default ampdu-txaggr-on ampdu-txaggr-off p2p-on p2p-off max20037-sdp-on max20037-sdp-off sniff-on sniff-off vs-on vs-off vs-classic vs-apps vs-ultra dock-bottom dock-default cmd-temp cmd-all cmd-off probe-wifi hud-demo capture-cluster vs-radio vs-radio-read vs-radio-off pull-libs set-display clear-display display-stock corners-on corners-viewarea corners-mask corners-off theme-vehicle theme-sensor theme-either theme-dark theme-light rhd-right rhd-left rhd-auto chanim-off chanim-on clear-smooth corners-maskonly delay-off delay-on finalize frames-off frames-on lang-de lang-en lang-es lang-fr lang-it lang-pl lang-sk lang-sv lang-tr logs margin-off margin-on rt-off rt-on smooth-max15 smooth-max3 smooth-max6 smooth-off lane-release lane-off lane-warn lane-assist lane-info"
# Windows hides ".txt", so a file made as "diag-on" is often "diag-on.txt". Many markers are looked up by their exact
# name; give them that one.
plain_markers() {
	for _pm_f in "$usb_root"/*.[tT][xX][tT]; do
		[ -f "$_pm_f" ] || continue
		_pm_n=$(basename "$_pm_f" | tr 'A-Z' 'a-z'); _pm_n=${_pm_n%.txt}
		case " $MARKERS flight-off " in *" $_pm_n "*) ;; *) continue ;; esac
		[ -e "$usb_root/$_pm_n" ] || mv "$_pm_f" "$usb_root/$_pm_n" 2>/dev/null || log "marker $_pm_n.txt: cannot be renamed, the stick may be read-only"
	done
}
# What the phone may do in the car, set by a marker. Written whole or not at all: an empty vs_radio means full
# control, and a file that could not be removed still counts. When it did not work, the marker stays for the next try.
keep_setting() {	# <file> <text>
	if printf '%s\n' "$2" 2>/dev/null > "$1.new" && mv -f "$1.new" "$1" 2>/dev/null; then open_smack "$1"; return 0; fi
	rm -f "$1.new" 2>/dev/null
	return 1
}
drop_setting() { rm -f "$1" 2>/dev/null; [ ! -e "$1" ]; }
set_radio() {	# all, read or off
	_sr_f=/rw_data/om/iap2/vs_radio
	if [ "$1" = off ]; then drop_setting "$_sr_f"; else keep_setting "$_sr_f" "$1"; fi && return 0
	log "vs-radio: NOT saved, storage full or read-only - nothing changed"
	return 1
}
# After a setting: an install on the same stick still has to run.
end_unless_deploy() { has_marker deploy || has_marker deploy-all || exit 0; }
MARKER_RO=0
# The wireless mode, written whole or not at all, with a line on who changed it and when: a car that
# starts only Android Auto looks like a broken CarPlay. IONIQ Tools writes the same file.
set_wireless_mode() {	# <mode> <by>
	_sw_d=${WMODE_DIR:-/rw_data/om}
	_sw_old=$(sed -n 's/^mode=//p' "$_sw_d/iap2/mode.conf" 2>/dev/null | head -n 1)
	printf 'mode=%s\n' "$1" > "$_sw_d/iap2/mode.conf.new" && mv -f "$_sw_d/iap2/mode.conf.new" "$_sw_d/iap2/mode.conf"
	open_smack "$_sw_d/iap2/mode.conf"
	[ "$_sw_old" = "$1" ] && return 0
	{ tail -n 49 "$_sw_d/mode-changes.log" 2>/dev/null
	  echo "$(date '+%Y-%m-%d %H:%M:%S') up $(cut -d. -f1 /proc/uptime 2>/dev/null)s ${_sw_old:-none} -> $1 by $2"
	} > "$_sw_d/mode-changes.log.new" && mv -f "$_sw_d/mode-changes.log.new" "$_sw_d/mode-changes.log"
	open_smack "$_sw_d/mode-changes.log"
}

# A message on the car's screen about the install: start, done or failed (texts in collect_logs.sh)
install_popup() {
	[ "$1" = start ] || wait	# for the first message, which is sent in the background
	for _ip in "$usb_root/iap2/collect_logs.sh" "$usb_root/scripts/collect_logs.sh"; do
		[ -f "$_ip" ] || continue
		sh "$_ip" --install-popup "$1" "$_dep_ver" "$usb_root" < /dev/null > /dev/null 2>&1
		return 0
	done
}
# IONIQ Tools has its own messages for the start and for a refusal when it runs this script.
install_end() {	# <exit status>
	[ "$1" -eq 0 ] || [ "${IONIQAIO_FROM_IQ:-0}" = "1" ] || install_popup failed
	usb_export_unlock
}

consume_marker() {
	for _cm_f in "$usb_root"/*; do
		if is_marker "$_cm_f" "$1" && [ -f "$_cm_f" ]; then
			mv -f "$_cm_f" "$usb_root/$1.done" 2>/dev/null || rm -f "$_cm_f" 2>/dev/null || true
			if [ -f "$_cm_f" ]; then
				MARKER_RO=1
				: > /run/iap2_usb_done 2>/dev/null || true
				log "WARNING: stick appears read-only (could not consume marker $_cm_f) - skipping reboot to prevent reboot loop"
			fi
		fi
	done
}

USB_EXPORT_LOCK="${USB_EXPORT_LOCK:-/tmp/ioniq-usb-export.lock}"
_USB_EXPORT_LOCK_HELD=0
usb_export_unlock() {
	[ "${_USB_EXPORT_LOCK_HELD:-0}" = "1" ] || return 0
	_USB_EXPORT_LOCK_HELD=0
	rm -rf "$USB_EXPORT_LOCK" 2>/dev/null || true
	trap - EXIT INT TERM HUP
}
usb_export_lock() {
	_uel_max=${USB_EXPORT_LOCK_WAIT:-90}
	_uel_w=0
	_uel_empty=0
	while [ "$_uel_w" -lt "$_uel_max" ]; do
		if mkdir "$USB_EXPORT_LOCK" 2>/dev/null; then
			printf '%s\n' "$$" > "$USB_EXPORT_LOCK/pid" 2>/dev/null || true
			_uel_now=""
			if [ -r "${UPTIME_FILE:-/proc/uptime}" ]; then
				read -r _uel_now _ < "${UPTIME_FILE:-/proc/uptime}" 2>/dev/null || true
				_uel_now=${_uel_now%%.*}
			fi
			case "$_uel_now" in ''|*[!0-9]*) _uel_now=$(date '+%s' 2>/dev/null || echo 0) ;; esac
			case "$_uel_now" in ''|*[!0-9]*) _uel_now=0 ;; esac
			printf '%s\n' "$_uel_now" > "$USB_EXPORT_LOCK/started" 2>/dev/null || true
			chmod 777 "$USB_EXPORT_LOCK" 2>/dev/null || true
			chsmack -a '_' "$USB_EXPORT_LOCK" "$USB_EXPORT_LOCK/pid" "$USB_EXPORT_LOCK/started" 2>/dev/null || true
			_USB_EXPORT_LOCK_HELD=1
			trap 'usb_export_unlock' EXIT
			trap 'usb_export_unlock; exit 130' INT
			trap 'usb_export_unlock; exit 143' TERM
			trap 'usb_export_unlock; exit 129' HUP
			return 0
		fi
		_uel_pid=$(cat "$USB_EXPORT_LOCK/pid" 2>/dev/null | tr -dc '0-9')
		if [ -n "$_uel_pid" ]; then
			_uel_empty=0
			if ! kill -0 "$_uel_pid" 2>/dev/null && { [ ! -d "/proc/$$" ] || [ ! -d "/proc/$_uel_pid" ]; }; then
				rm -rf "$USB_EXPORT_LOCK" 2>/dev/null || true
				continue
			fi
		else
			_uel_empty=$((_uel_empty + 1))
			if [ "$_uel_empty" -ge 2 ]; then
				rm -rf "$USB_EXPORT_LOCK" 2>/dev/null || true
				_uel_empty=0
				continue
			fi
		fi
		sleep 1
		_uel_w=$((_uel_w + 1))
	done
	log "collect: timed out waiting ${_uel_max}s for $USB_EXPORT_LOCK (pid ${_uel_pid:-?}) - proceeding"
	return 1
}

log "=== control start usb_root=[$usb_root] bb=[$BB]"
plain_markers

if [ "${IONIQAIO_FROM_IQ:-0}" != "1" ] && [ -f "$usb_root/ioniqapp/payload.sh" ]; then
	log "coexistence: running ioniqapp/payload.sh before addioCable handlers"
	IONIQAIO_NO_CHAIN=1 /bin/sh "$usb_root/ioniqapp/payload.sh" "$usb_root"
fi

# ---- Uninstall (top priority: works even if deploy/collect is still on the stick) ----------
# Accepts `uninstall-carplay`, `uninstall-all`, or `uninstall` (with optional .txt, any case).
# Does NOT fire on `uninstall-ioniqapp`.
if has_marker uninstall-carplay || has_marker uninstall-all || has_marker uninstall; then
	mount -o remount,rw / 2>/dev/null || true
	rm -f /etc/systemd/system/multi-user.target.wants/om-iap2-boot.service
	rm -f /etc/systemd/system/om-iap2-boot.service
	rm -f /etc/systemd/system/multi-user.target.wants/om-hudshim-early.service
	rm -f /etc/systemd/system/om-hudshim-early.service
	sync 2>/dev/null || true
	mount -o remount,ro / 2>/dev/null || true
	systemctl daemon-reload 2>/dev/null || true
	umount -l /app/lib/libCarPlayAppFramework.so 2>/dev/null || true
	umount -l /usr/lib/libdlt.so.2.17.0 2>/dev/null || true
	rm -rf /rw_data/om/iap2 /rw_data/om/a /rw_data/om/b /rw_data/om/mm /rw_data/om/audio /rw_data/om/history /rw_data/om/flight-last-session
	rm -f /rw_data/om/mode-changes.log /rw_data/om/deploy.running /rw_data/om/aa-precond /rw_data/om/aa-precond-min-soc /rw_data/om/iap2-udp.pcap
	rm -f /rw_data/om/ev-soc /rw_data/om/ev-soh /rw_data/om/ev-capacity /rw_data/om/vbt-capture.log /rw_data/om/cpaac-live.log /rw_data/om/iap2bt.log /rw_data/om/flight-recorder.log /rw_data/om/iap2-*.log
	rmdir /rw_data/om 2>/dev/null || true
	rm -f "$usb_root/deploy" "$usb_root/deploy-all" "$usb_root/collect" "$usb_root/collect-keep" "$usb_root/flight-box" 2>/dev/null
	consume_marker uninstall-carplay
	consume_marker uninstall-all
	consume_marker uninstall
	for _um in "$usb_root"/[Uu][Nn][Ii][Nn][Ss][Tt][Aa][Ll][Ll] "$usb_root"/[Uu][Nn][Ii][Nn][Ss][Tt][Aa][Ll][Ll].[Tt][Xx][Tt]; do
		[ -f "$_um" ] && mv -f "$_um" "$usb_root/uninstall.done" 2>/dev/null
	done
	echo "addioCable uninstalled cleanly at $(date 2>/dev/null) - rebooting to stock." > "$usb_root/UNINSTALLED.txt" 2>/dev/null
	log "uninstall: boot unit + autostart + bundle + logs removed (UNINSTALLED.txt written) - rebooting to stock"
	if [ ! -f "$usb_root/ioniqapp/payload.sh" ] && [ -f "$usb_root/payload.sh.before-carplay" ]; then
		mv -f "$usb_root/payload.sh.before-carplay" "$usb_root/payload.sh" 2>/dev/null || true
	fi
	reboot_hu; exit 0
fi

# Optional read-only reverse-engineering probes (only if placed on the stick).
[ -f "$usb_root/probes.sh" ] && . "$usb_root/probes.sh"

# ---- Flight recorder blackbox (persistent across inserts, zero reboot) ----------------------
if [ -f "$usb_root/flight-off" ]; then
	for p in $(cat /run/iap2bt/flightwatch.pid /run/iap2bt/flightwatch-dbus.pid 2>/dev/null); do kill "$p" 2>/dev/null; done
	rm -f /run/iap2bt/flightwatch.pid /run/iap2bt/flightwatch-dbus.pid /rw_data/om/iap2/flight_watch.sh /rw_data/om/iap2/flight_on "$usb_root/flight-box"
	consume_marker flight-off
	log "flight-off: flight recorder watcher stopped and removed (no reboot)"
	exit 0
fi

if [ -f "$usb_root/flight-box" ]; then
	if [ -f "$usb_root/scripts/flight_watch.sh" ] && [ -d /rw_data/om/iap2 ]; then
		_fw_ok=0
		if command -v sha256sum >/dev/null 2>&1; then
			if [ -f "$usb_root/SHA256SUMS" ]; then
				grep ' scripts/flight_watch.sh$' "$usb_root/SHA256SUMS" > /tmp/fw.sum 2>/dev/null || true
				if [ -s /tmp/fw.sum ] && ( cd "$usb_root" && sha256sum -c /tmp/fw.sum >/dev/null 2>&1 ); then
					_fw_ok=1
				fi
			elif [ -f "$usb_root/iap2/SHA256SUMS" ] && [ -f "$usb_root/iap2/flight_watch.sh" ]; then
				grep ' flight_watch.sh$' "$usb_root/iap2/SHA256SUMS" > /tmp/fw.sum 2>/dev/null || true
				if [ -s /tmp/fw.sum ] && ( cd "$usb_root/iap2" && sha256sum -c /tmp/fw.sum >/dev/null 2>&1 ) && \
				   cmp -s "$usb_root/scripts/flight_watch.sh" "$usb_root/iap2/flight_watch.sh"; then
					_fw_ok=1
				fi
			fi
			rm -f /tmp/fw.sum
		fi
		_fw_changed=0
		if [ "$_fw_ok" -eq 1 ]; then
			if ! cmp -s "$usb_root/scripts/flight_watch.sh" /rw_data/om/iap2/flight_watch.sh 2>/dev/null; then
				_fw_changed=1
				if cp "$usb_root/scripts/flight_watch.sh" /rw_data/om/iap2/flight_watch.sh.new 2>/dev/null; then
					chmod 755 /rw_data/om/iap2/flight_watch.sh.new 2>/dev/null
					chsmack -a '_' /rw_data/om/iap2/flight_watch.sh.new 2>/dev/null || true
					mv -f /rw_data/om/iap2/flight_watch.sh.new /rw_data/om/iap2/flight_watch.sh
				fi
			fi
		else
			log "flight-box: scripts/flight_watch.sh failed SHA256SUMS verification - keeping installed watcher"
		fi
		: > /rw_data/om/iap2/flight_on
		open_smack /rw_data/om/iap2/flight_on
		fwp=$(cat /run/iap2bt/flightwatch.pid 2>/dev/null)
		if [ -f /rw_data/om/iap2/flight_watch.sh ] && { [ "$_fw_changed" -eq 1 ] || [ -z "$fwp" ] || ! kill -0 "$fwp" 2>/dev/null; }; then
			if command -v setsid >/dev/null 2>&1; then
				setsid sh /rw_data/om/iap2/flight_watch.sh < /dev/null > /dev/null 2>&1 &
			else
				sh /rw_data/om/iap2/flight_watch.sh < /dev/null > /dev/null 2>&1 &
			fi
			sleep 1
			log "flight-box: live watcher active (pid $(cat /run/iap2bt/flightwatch.pid 2>/dev/null || echo '?'))"
		fi
	fi
	if [ -f "$usb_root/scripts/flight_collect.sh" ]; then
		snap=$(sh "$usb_root/scripts/flight_collect.sh" "$usb_root" 2>/dev/null)
		log "flight-box: snapshot saved -> ${snap:-flight-logs} (stays armed, no reboot)"
	fi
	_more=0
	for _m in $MARKERS; do
		has_marker "$_m" && { _more=1; break; }
	done
	for _m in "$usb_root"/aa-dpi-[0-9]* "$usb_root"/aa-precond-soc-[0-9]*; do
		case "$_m" in *.done) ;; *) [ ! -f "$_m" ] || _more=1 ;; esac
	done
	[ "$_more" -eq 1 ] || exit 0
fi

# ---- Read-only Wi-Fi hardware probe (no reboot) --------------------------------------------
if [ -f "$usb_root/probe-wifi" ]; then
	if [ -f "$usb_root/scripts/probe-wifi.sh" ]; then
		sh "$usb_root/scripts/probe-wifi.sh" "$usb_root"
		log "probe-wifi done -> WIFI-PROBE.log (no reboot)"
	else
		log "probe-wifi: missing scripts/probe-wifi.sh on the stick"
	fi
	mv "$usb_root/probe-wifi" "$usb_root/probe-wifi.done" 2>/dev/null
	usb_fsync "$usb_root/WIFI-PROBE.log" "$usb_root/CONTROL.log" "$usb_root/probe-wifi.done" "$usb_root"
	exit 0
fi

# ---- HUD demo & cluster D-Bus capture (no reboot) ------------------------------------------
if [ -f "$usb_root/hud-demo" ]; then
	BIN=/rw_data/om/iap2/iap2bt
	if [ -x "$BIN" ]; then
		C=/tmp/hud-demo.conf
		printf 'ssid=hud-demo\npassphrase=hud-demo-0\nhud_tty=%s\n' "${OM_TTY:-/dev/ttyS1}" > "$C"
		: > "$usb_root/HUD-DEMO.log"
		"$BIN" hud-demo "$C" >> "$usb_root/HUD-DEMO.log" 2>&1
		rc=$?
		rm -f "$C"
		log "hud-demo finished rc=$rc (see HUD-DEMO.log)"
	else
		log "hud-demo: no $BIN (deploy the bundle first)"
	fi
	mv "$usb_root/hud-demo" "$usb_root/hud-demo.done" 2>/dev/null
	log "hud-demo done (no reboot)"
	exit 0
fi

# The car's FM stations in CarPlay Ultra's Radio app (#147). The phone reads the description of the car when it connects.
if { [ -f "$usb_root/vs-radio" ] || [ -f "$usb_root/vs-radio-read" ] || [ -f "$usb_root/vs-radio-off" ]; } && ! has_marker deploy && ! has_marker deploy-all; then
	mkdir -p /rw_data/om/iap2
	if [ -f "$usb_root/vs-radio-off" ]; then
		set_radio off && log "vs-radio-off: no Radio app from the car"
	elif [ -f "$usb_root/vs-radio-read" ]; then
		set_radio read && log "vs-radio-read: FM stations for CarPlay Ultra's Radio app, without tuning (experimental)"
	else
		set_radio all && log "vs-radio: FM stations for CarPlay Ultra's Radio app (experimental)"
	fi && {
		for m in vs-radio vs-radio-read vs-radio-off; do mv "$usb_root/$m" "$usb_root/$m.done" 2>/dev/null; done
		[ -f /rw_data/om/iap2/vs_listen ] && [ -f /rw_data/om/iap2/iap2_bridge.sh ] && sh /rw_data/om/iap2/iap2_bridge.sh vs-start
	}
	sync 2>/dev/null
	_did_marker=1
fi

if [ -f "$usb_root/capture-cluster" ]; then
	if has_marker deploy || has_marker deploy-all; then
		log "capture-cluster: deploy pending - starts after the deploy reboot"
	else
		if [ -f "$usb_root/scripts/capture-cluster.sh" ]; then
			cp "$usb_root/scripts/capture-cluster.sh" /tmp/.cluster-cap.sh 2>/dev/null && chmod 755 /tmp/.cluster-cap.sh
			if command -v setsid >/dev/null 2>&1; then
				setsid sh /tmp/.cluster-cap.sh "${CLUSTER_CAPTURE_SECS:-600}" "$usb_root" > /tmp/cluster-capture.out 2>&1 < /dev/null &
			else
				sh /tmp/.cluster-cap.sh "${CLUSTER_CAPTURE_SECS:-600}" "$usb_root" > /tmp/cluster-capture.out 2>&1 < /dev/null &
			fi
			log "capture-cluster started (DBus ${CLUSTER_CAPTURE_SECS:-600}s, no reboot)"
		else
			log "capture-cluster: missing scripts/capture-cluster.sh on the stick"
		fi
		mv "$usb_root/capture-cluster" "$usb_root/capture-cluster.done" 2>/dev/null
		exit 0
	fi
fi

# ---- Pull receiver libraries for offline RE (no reboot) ------------------------------------
if [ -f "$usb_root/pull-libs" ]; then
	OUT="$usb_root/libtake"
	rm -rf "$OUT"; mkdir -p "$OUT"
	C="cp -Lf"
	[ -f /app/bin/AppProjection ] && $C /app/bin/AppProjection "$OUT"/ 2>/dev/null && log "libtake: AppProjection"
	for f in /app/lib/libCarPlayMediaFramework.so /app/lib/libAirPlay.so /app/lib/libCarPlayAppFramework.so; do
		[ -f "$f" ] && $C "$f" "$OUT"/ && log "libtake: $(basename "$f")"
	done
	[ -f /rw_data/om/a/libCarPlayAppFramework.real.so ] && $C /rw_data/om/a/libCarPlayAppFramework.real.so "$OUT"/libCarPlayAppFramework.real.so && log "libtake: genuine framework copy"
	for f in /app/lib/*CarPlay*.so* /app/lib/*AirPlay*.so* /app/lib/*Media*.so* /app/lib/*Audio*.so* /app/lib/libasound*; do
		[ -f "$f" ] && [ ! -f "$OUT/$(basename "$f")" ] && $C "$f" "$OUT"/ 2>/dev/null
	done
	{
		echo "== uname =="; uname -a
		echo "== cpu =="; head -20 /proc/cpuinfo 2>/dev/null
		echo "== /app/lib =="; ls -l /app/lib 2>/dev/null
		echo "== /app/bin (carplay/projection) =="; ls -l /app/bin 2>/dev/null | grep -iE 'projection|carplay|airplay|media|audio'
		echo "== ldd AppProjection =="; ldd /app/bin/AppProjection 2>&1
		echo "== carplay.conf =="; cat /etc/carplay.conf 2>/dev/null
		echo "== ld.so.preload / env =="; cat /etc/ld.so.preload 2>/dev/null
	} > "$OUT/manifest.txt" 2>&1
	( cd "$OUT" && sha256sum * > SHA256SUMS 2>/dev/null )
	mv "$usb_root/pull-libs" "$usb_root/pull-libs.done" 2>/dev/null
	log "libtake done: $(ls "$OUT" | wc -l) files, $(du -sk "$OUT" | cut -f1) KB"
	exit 0
fi

# ---- Log & diagnostics collection (no reboot) ----------------------------------------------
has_other_control_marker() {
	for _om in $MARKERS; do
		case "$_om" in collect|collect-keep|logs) continue ;; esac
		has_marker "$_om" && return 0
	done
	for _om in "$usb_root"/aa-dpi-[0-9]* "$usb_root"/aa-precond-soc-[0-9]*; do
		case "$_om" in *.done) ;; *) [ -f "$_om" ] && return 0 ;; esac
	done
	return 1
}

_want_collect=0
if ( has_marker collect || has_marker logs || has_marker collect-keep ) && ! has_marker deploy && ! has_marker deploy-all; then
	_want_collect=1
	if ! has_marker collect && ! has_marker logs; then
		_ckf=$(find_marker collect-keep || true)
		_ck_val=""
		[ -n "$_ckf" ] && _ck_val=$(tr -d '\r\n ' < "$_ckf" 2>/dev/null || true)
		# Armed by an install, not by a person: a stick that stays in the car is not a request at every start,
		# when CarPlay connects and the unit is busy anyway. Put in later, it is.
		if [ "$_ck_val" = "auto-post-deploy" ] || [ "$_ck_val" = "auto" ]; then
			[ "$_ck_val" = "auto" ] || printf 'auto\n' > "$_ckf" 2>/dev/null || true
			_ck_val="auto"
			_up_s=$(awk '{print int($1)}' "${UPTIME_FILE:-/proc/uptime}" 2>/dev/null || echo 999)
			case "$_up_s" in ''|*[!0-9]*) _up_s=999 ;; esac
			if [ "$_up_s" -lt 75 ]; then
				log "collect: skipped, the stick was in while the car started (uptime ${_up_s}s < 75s; collect-keep stays armed)"
				usb_fsync "$_ckf" "$usb_root/CONTROL.log" "$usb_root"
				_want_collect=0
				has_other_control_marker || _did_marker=1
			fi
		fi
		if [ "$_want_collect" = 1 ] && [ "$_ck_val" = "auto" ] && has_other_control_marker; then
			_want_collect=0
		fi
	fi
fi
if [ "$_want_collect" = 1 ]; then
	usb_export_lock || true
	_collector=""; _collect_bad=0
	if [ -f "$usb_root/scripts/collect_logs.sh" ]; then
		_collector="$usb_root/scripts/collect_logs.sh"
	elif [ -f /rw_data/om/iap2/collect_logs.sh ]; then
		_collector="/rw_data/om/iap2/collect_logs.sh"
	fi
	if [ -n "$_collector" ] && [ "${IONIQAIO_FROM_IQ:-0}" != "1" ] && [ "${IONIQAIO_COLLECT_POPUP_SHOWN:-0}" != "1" ]; then
		sh "$_collector" --collect-start-popup "$usb_root" >/dev/null 2>&1 &
	fi
	if [ -n "$_collector" ]; then
		if COLLECT_DEFER_POPUP=1 sh "$_collector" "$usb_root"; then
			log "collect: ran $_collector (bugreport + archive + LOGS-READY.txt)"
		else
			_collect_bad=1
			log "collect: FAILED - no report written (is the stick full, or was it removed?)"
		fi
	else
		if [ -d "$usb_root/collected" ]; then
			rm -rf "$usb_root/collected-prev"
			mv "$usb_root/collected" "$usb_root/collected-prev"
		fi
		mkdir -p "$usb_root/collected"
		for f in cpaac-live.log iap2bt.log iap2-bridge-boot.log iap2-hudshim.log iap2-on.out cluster-dbus.log iap2-ap.log; do
			[ -f "/rw_data/om/$f" ] && { cp "/rw_data/om/$f" "$usb_root/collected/$f" && log "collected $f"; }
		done
		[ -f /run/iap2bt/cpaac.log ] && { cp /run/iap2bt/cpaac.log "$usb_root/collected/cpaac-run.log"; log "collected cpaac-run.log"; }
		[ -f /run/iap2bt/cpaac-prev.log ] && { cp /run/iap2bt/cpaac-prev.log "$usb_root/collected/cpaac-prev.log"; log "collected cpaac-prev.log"; }
		[ -f /run/iap2bt/cpaac-ultra.log ] && { cp /run/iap2bt/cpaac-ultra.log "$usb_root/collected/cpaac-ultra.log"; log "collected cpaac-ultra.log"; }
		[ -f /log_data/backtrace/aprojection_backtrace.txt ] && { tail -c 65536 /log_data/backtrace/aprojection_backtrace.txt > "$usb_root/collected/aprojection_backtrace.txt" 2>/dev/null; log "collected aprojection_backtrace.txt"; }
		[ -f /run/iap2bt/hud-shim.log ] && { cp /run/iap2bt/hud-shim.log "$usb_root/collected/hud-shim.log"; log "collected hud-shim.log"; }
		for f in /run/iap2bt/vs-0.bin /run/iap2bt/vs-1.bin; do
			[ -f "$f" ] && { cp "$f" "$usb_root/collected/${f##*/}"; log "collected ${f##*/}"; }
		done
		for f in /run/iap2bt/iap2-chanmon.log /rw_data/om/iap2-chanmon.log; do
			[ -f "$f" ] && { cp "$f" "$usb_root/collected/chanmon.log"; log "collected chanmon.log"; break; }
		done
		for f in settings-capture.log settings-capture-sys.log settings-capture.done; do
			[ -f "/rw_data/om/$f" ] && { cp "/rw_data/om/$f" "$usb_root/collected/$f"; log "collected $f"; }
		done
		[ -f /tmp/cluster-capture.out ] && { cp /tmp/cluster-capture.out "$usb_root/collected/cluster-capture.out"; log "collected cluster-capture.out"; }
		for f in mode.conf phones.cache; do
			[ -f "/rw_data/om/iap2/$f" ] && { cp "/rw_data/om/iap2/$f" "$usb_root/collected/$f"; log "collected $f"; }
		done
		mkdir -p "$usb_root/diag"
		{
			echo "== drm =="; ls /sys/class/drm 2>/dev/null
			for st in /sys/class/drm/*/status; do [ -f "$st" ] && echo "$st: $(cat "$st" 2>/dev/null)"; done
			echo "== connectors/modes =="; for m in /sys/class/drm/*/modes; do [ -f "$m" ] && echo "$m: $(head -3 "$m" 2>/dev/null | tr '\n' ' ')"; done
			echo "== fb/graphics =="; ls -l /dev/fb* 2>/dev/null; ls /sys/class/graphics 2>/dev/null
			echo "== dri =="; ls -l /dev/dri 2>/dev/null
			echo "== wayland =="; command -v wayland-info >/dev/null 2>&1 && wayland-info 2>/dev/null | head -80
			echo "== weston =="; command -v weston-info >/dev/null 2>&1 && weston-info 2>/dev/null | head -40
			echo "== cmdline =="; cat /proc/cmdline 2>/dev/null
			echo "== drm log =="; dmesg 2>/dev/null | grep -iE 'drm|display|cluster|dsi|panel|hdmi' | tail -40
			echo "== procs =="; ps 2>/dev/null | grep -iE 'cluster|display|weston|wayland|qt' | head -20
		} > "$usb_root/diag/display.txt" 2>&1
		{
			echo "== loadavg =="; cat /proc/loadavg 2>/dev/null
			echo "== top =="; top -bn1 2>/dev/null | head -30
			echo "== ps =="; ps 2>/dev/null | head -40
			echo "== free =="; free 2>/dev/null
			echo "== thermal/errors =="; dmesg 2>/dev/null | grep -iE 'thermal|throttl|watchdog|soft lockup|hung|oom|killed' | tail -40
			echo "== wifi wl =="; command -v wl >/dev/null 2>&1 && { wl -i wlan0 status 2>&1; wl -i wlan0 rate 2>&1; wl -i wlan0 counters 2>&1; wl -i wlan0 assoclist 2>&1; }
			echo "== wifi iw =="; command -v iw >/dev/null 2>&1 && { iw dev wlan0 info 2>&1; iw dev wlan0 link 2>&1; iw dev wlan0 station dump 2>&1; }
			echo "== wifi chanspec =="; command -v wl >/dev/null 2>&1 && { wl -i wlan0 chanspec 2>&1; wl -i wlan0 chanim_mode 2>&1; wl -i wlan0 chanim_stats 2>&1; wl -i wlan0 interference 2>&1; }
			echo "== chanim switch =="; ls -l /rw_data/om/iap2/chanim_on 2>&1; grep -a 'CIM ' /rw_data/om/iap2-ap.log 2>/dev/null | tail -4
			echo "== boot service =="; cat /rw_data/om/iap2/boot.trial 2>&1; ls -l /rw_data/om/iap2/autostart /rw_data/om/iap2/once 2>&1
			systemctl is-enabled om-iap2-boot.service 2>&1; systemctl is-active om-iap2-boot.service 2>&1
			echo "-- failed units --"; systemctl --failed --no-legend 2>&1 | head -10
			echo "-- boot time --"; uptime 2>&1; cat /proc/uptime 2>&1; dmesg 2>/dev/null | grep -iE 'watchdog|soft lockup|oom|killed process|reboot' | tail -10
			echo "== display override =="; ls -l /rw_data/om/iap2/display.conf /rw_data/om/iap2/display_stock 2>&1; cat /rw_data/om/iap2/display.conf 2>&1; echo "-- staged --"; cat /run/iap2bt/cpaac.display 2>&1
			echo "== display corners =="; cat /rw_data/om/iap2/corners.conf 2>&1; echo "-- staged --"; cat /run/iap2bt/cpaac.corners 2>&1; grep -a 'corners:' /run/iap2bt/cpaac.log 2>/dev/null | tail -3
			echo "== aa dpi =="; ls -l /rw_data/ioniqapp/aa_dpi /rw_data/om/iap2/aa_dpi /run/iap2bt/aa.dpi 2>&1; cat /rw_data/ioniqapp/aa_dpi /rw_data/om/iap2/aa_dpi /run/iap2bt/aa.dpi 2>&1; grep -a 'aaw-dpi:' /run/iap2bt/cpaac.log 2>/dev/null | tail -3
			echo "== aa dhu =="; ls -l /rw_data/om/iap2/aa_dhu /run/iap2bt/aa.dhu 2>&1; grep 'aaw-dhu:' /run/iap2bt/cpaac.log 2>/dev/null | tail -3
			echo "== aa gal =="; cat /rw_data/om/iap2/aa_gal /run/iap2bt/aa.gal 2>&1; grep 'aaw-gal:' /run/iap2bt/cpaac.log 2>/dev/null | tail -20
			echo "== tune key =="; cat /rw_data/ioniqapp/tunekey_mode /rw_data/om/iap2/tunekey_mode 2>/dev/null; grep 'tune:' /run/iap2bt/cpaac.log 2>/dev/null | tail -5
			echo "-- descriptor --"; grep -a 'screenDisplay' /run/iap2bt/cpaac.log 2>/dev/null | tail -3; grep -a 'display override' /rw_data/om/iap2-bridge-boot.log 2>/dev/null | tail -2
			echo "== wifi ch_switch =="; dmesg 2>/dev/null | grep -iE 'ch_switch|WLC_E_|deauth|disassoc|AP/GO' | tail -30
			echo "== hostapd chanspec =="; grep -aE 'chanspec|obss|glitch|badplcp|knoise' /rw_data/om/iap2-ap.log 2>/dev/null | tail -20
			echo "== wireless mode & aa =="
			echo "-- /rw_data/om/iap2/mode.conf --"; cat /rw_data/om/iap2/mode.conf 2>&1
			echo "-- /run/iap2bt/mode --"; cat /run/iap2bt/mode 2>&1
			echo "-- aa state --"; ls -l /run/iap2bt/aa.ready /run/iap2bt/aa.active /run/iap2bt/aa_spp.sock 2>&1
			echo "-- /run/iap2bt/aa.env (redacted) --"; [ -f /run/iap2bt/aa.env ] && sed 's/^psk=.*/psk=<redacted>/' /run/iap2bt/aa.env 2>&1 || echo "absent"
		} > "$usb_root/diag/system.txt" 2>&1
	fi
	if [ "$_collect_bad" = 1 ]; then
		log "collect stays armed for the next insert"
	elif has_marker collect-keep; then
		log "collect done (collect-keep stays armed for the next insert)"
	else
		consume_marker collect
		consume_marker logs
		log "collect done (no reboot)"
	fi
	usb_fsync "$usb_root/addioCable-bugreport.txt" "$usb_root/addioCable-logs.tar.gz" "$usb_root/LOGS-READY.txt" "$usb_root/CONTROL.log" "$usb_root/collect.done" "$usb_root/logs.done" "$usb_root/diag/system.txt" "$usb_root/collected" "$usb_root/diag" "$usb_root"
	if [ -n "$_collector" ] && [ "$_collect_bad" = 0 ]; then
		sh "$_collector" --popup-only "$usb_root" >/dev/null 2>&1 || true
	fi
	usb_export_unlock
	if has_marker deploy || has_marker deploy-all; then
		log "collect done - deploy follows in this insert"
	fi
fi

# ---- Live audio A/B switches (no reboot) ---------------------------------------------------
if [ -f "$usb_root/rt-on" ] || [ -f "$usb_root/rt-off" ]; then
	tid=$(grep -a 'jump: sample' /run/iap2bt/cpaac.log 2>/dev/null | tail -1 | sed -n 's/.*tid \([0-9]*\).*/\1/p')
	[ -n "$tid" ] || tid=$(grep -a 'decode ran on tid' /run/iap2bt/cpaac.log 2>/dev/null | tail -1 | sed -n 's/.*tid \([0-9]*\).*/\1/p')
	if [ -z "$tid" ]; then
		log "rt: no audio thread tid in cpaac.log yet (play something first) - marker kept"
	elif ! command -v chrt >/dev/null 2>&1; then
		log "rt: chrt not present on the unit - cannot change the scheduler"
	else
		if [ -f "$usb_root/rt-on" ]; then chrt -f -p 30 "$tid" 2>/dev/null; else chrt -o -p 0 "$tid" 2>/dev/null; fi
		log "rt: $( [ -f "$usb_root/rt-on" ] && echo FIFO-30 || echo other-0 ) on tid $tid -> $(chrt -p "$tid" 2>&1 | tr '\n' ' ')"
		mv "$usb_root/rt-on" "$usb_root/rt-on.done" 2>/dev/null
		mv "$usb_root/rt-off" "$usb_root/rt-off.done" 2>/dev/null
		[ -f "$usb_root/rt-on.done" ] && printf '1\n' > "$usb_root/collect" && log "rt: collect armed for next insert"
	fi
	end_unless_deploy
fi

if [ -f "$usb_root/frames-on" ] || [ -f "$usb_root/frames-off" ]; then
	if [ -f "$usb_root/frames-on" ]; then FV=1; else FV=0; fi
	mkdir -p /rw_data/om/iap2 /run/iap2bt
	printf 'max_ms=0\nframes=%s\n' "$FV" > /rw_data/om/iap2/smooth.conf
	cp /rw_data/om/iap2/smooth.conf /run/iap2bt/cpaac.smooth
	open_smack /rw_data/om/iap2/smooth.conf
	open_smack /run/iap2bt/cpaac.smooth
	log "frames: $FV written live (run + persistent)"
	for m in frames-on frames-off; do mv "$usb_root/$m" "$usb_root/$m.done" 2>/dev/null; done
	end_unless_deploy
fi

if [ -f "$usb_root/delay-off" ] || [ -f "$usb_root/delay-on" ]; then
	if [ -f "$usb_root/delay-off" ]; then DV=0; else DV=500; fi
	mkdir -p /rw_data/om/iap2 /run/iap2bt
	printf 'ema_ms=%s\n' "$DV" > /rw_data/om/iap2/delay.conf
	printf 'ema_ms=%s\n' "$DV" > /run/iap2bt/cpaac.delay
	open_smack /rw_data/om/iap2/delay.conf
	open_smack /run/iap2bt/cpaac.delay
	log "delay: ema_ms=$DV written live (run + persistent)"
	for m in delay-off delay-on; do mv "$usb_root/$m" "$usb_root/$m.done" 2>/dev/null; done
	end_unless_deploy
fi

if has_marker aa-precond-on || has_marker aa-precond-off; then
	if has_marker aa-precond-on; then
		mkdir -p /rw_data/om; : > /rw_data/om/aa-precond; open_smack /rw_data/om/aa-precond
		log "aa-precond: on (needs IONIQ Tools)"
	else
		rm -f /rw_data/om/aa-precond /rw_data/ioniqapp/auto_precond	# or IONIQ Tools switches it on again at the next start
		log "aa-precond: off"
	fi
	consume_marker aa-precond-on; consume_marker aa-precond-off
	end_unless_deploy
fi

# Configurable minimum SoC % for auto battery preconditioning (#140): aa-precond-soc-<10..50>
_apsoc_val=""; _apsoc_dyn=""
for _dir in "$usb_root/usb" "$usb_root"; do
	[ -d "$_dir" ] || continue
	for _p in "$_dir"/*; do
		[ -f "$_p" ] || continue
		_bn=$(basename "$_p" | tr 'A-Z' 'a-z')
		case "$_bn" in
			*.done) continue ;;
			aa-precond-soc-*.txt) _num=${_bn#aa-precond-soc-}; _num=${_num%.txt} ;;
			aa-precond-soc-*)     _num=${_bn#aa-precond-soc-} ;;
			*) continue ;;
		esac
		case "$_num" in
			''|*[!0-9]*) continue ;;
		esac
		if [ "$_num" -ge 10 ] 2>/dev/null && [ "$_num" -le 50 ] 2>/dev/null; then
			_apsoc_val="$_num"; _apsoc_dyn="$_p"
			break 2
		else
			log "aa-precond-soc: ignored out-of-range marker $_bn (valid: 10..50)"
		fi
	done
done
if [ -n "$_apsoc_val" ]; then
	mkdir -p /rw_data/om
	printf '%s\n' "$_apsoc_val" > /rw_data/om/aa-precond-min-soc
	open_smack /rw_data/om/aa-precond-min-soc
	if [ -d /rw_data/ioniqapp ]; then
		printf '%s\n' "$_apsoc_val" > /rw_data/ioniqapp/auto_precond_min_soc
		open_smack /rw_data/ioniqapp/auto_precond_min_soc
	fi
	[ -n "$_apsoc_dyn" ] && mv -f "$_apsoc_dyn" "${_apsoc_dyn}.done" 2>/dev/null
	log "aa-precond-soc: minimum SoC set to ${_apsoc_val}% (live, no reboot)"
	end_unless_deploy
fi

if has_marker swrc-swap-on || has_marker swrc-swap-off; then
	if has_marker swrc-swap-on; then
		mkdir -p /rw_data/om/iap2; : > /rw_data/om/iap2/swrc_swap; open_smack /rw_data/om/iap2/swrc_swap
		log "swrc-swap: on (live in <500 ms, no reboot)"
	else
		rm -f /rw_data/om/iap2/swrc_swap /rw_data/ioniqapp/swrc_swap
		log "swrc-swap: off (live in <500 ms, no reboot)"
	fi
	consume_marker swrc-swap-on; consume_marker swrc-swap-off
	end_unless_deploy
fi

if has_marker tune-up-next || has_marker tune-up-prev || has_marker tune-off; then
	if has_marker tune-off; then
		rm -f /rw_data/om/iap2/tunekey_mode /rw_data/ioniqapp/tunekey_mode
		log "tune-key: off (live in <=1 s, no reboot)"
	else
		_tm="up_next"
		has_marker tune-up-prev && _tm="up_prev"
		mkdir -p /rw_data/om/iap2
		printf '%s\n' "$_tm" > /rw_data/om/iap2/tunekey_mode
		open_smack /rw_data/om/iap2/tunekey_mode
		if [ -d /rw_data/ioniqapp ]; then
			printf '%s\n' "$_tm" > /rw_data/ioniqapp/tunekey_mode
			open_smack /rw_data/ioniqapp/tunekey_mode
		fi
		log "tune-key: $_tm (live in <=1 s, no reboot)"
	fi
	consume_marker tune-up-next; consume_marker tune-up-prev; consume_marker tune-off
	end_unless_deploy
fi

if has_marker dual-nav-on || has_marker dual-nav-off; then
	if has_marker dual-nav-on; then
		mkdir -p /rw_data/om/iap2 /run/iap2bt
		: > /rw_data/om/iap2/dual_nav; open_smack /rw_data/om/iap2/dual_nav
		: > /run/iap2bt/cpaac.dual_nav; open_smack /run/iap2bt/cpaac.dual_nav
		log "dual-nav: on (live in <=1 s, no reboot)"
	else
		rm -f /rw_data/om/iap2/dual_nav /rw_data/ioniqapp/dual_nav /run/iap2bt/cpaac.dual_nav
		log "dual-nav: off (live in <=1 s, no reboot)"
	fi
	consume_marker dual-nav-on; consume_marker dual-nav-off
	end_unless_deploy
fi

if has_marker tbt-onboard || has_marker tbt-phone; then
	if has_marker tbt-onboard; then
		mkdir -p /rw_data/om/iap2 /run/iap2bt
		: > /rw_data/om/iap2/tbt_onboard; open_smack /rw_data/om/iap2/tbt_onboard
		: > /run/iap2bt/tbt_onboard; open_smack /run/iap2bt/tbt_onboard
		log "tbt-source: onboard nav (live in <=500 ms, no reboot)"
	else
		rm -f /rw_data/om/iap2/tbt_onboard /rw_data/ioniqapp/tbt_onboard /run/iap2bt/tbt_onboard
		log "tbt-source: phone CarPlay/AA (live in <=500 ms, no reboot)"
	fi
	consume_marker tbt-onboard; consume_marker tbt-phone
	end_unless_deploy
fi

# Android Auto display DPI override (#148): aa-dpi-stock / aa-dpi-default / aa-dpi-off,
# aa-dpi-<80..400> (e.g. aa-dpi-160), or aa-dpi / aa-dpi.txt containing an integer 80..400.
_aadpi_action=""; _aadpi_val=""; _aadpi_dyn=""
if has_marker aa-dpi-stock || has_marker aa-dpi-default || has_marker aa-dpi-off; then
	_aadpi_action="stock"
fi
if [ -z "$_aadpi_action" ]; then
	for _dir in "$usb_root/usb" "$usb_root"; do
		[ -d "$_dir" ] || continue
		for _p in "$_dir"/*; do
			[ -f "$_p" ] || continue
			_bn=$(basename "$_p" | tr 'A-Z' 'a-z')
			case "$_bn" in
				*.done|aa-dpi-stock|aa-dpi-stock.txt|aa-dpi-default|aa-dpi-default.txt|aa-dpi-off|aa-dpi-off.txt) continue ;;
				aa-dpi-*.txt) _num=${_bn#aa-dpi-}; _num=${_num%.txt} ;;
				aa-dpi-*)     _num=${_bn#aa-dpi-} ;;
				*) continue ;;
			esac
			case "$_num" in
				''|*[!0-9]*) continue ;;
			esac
			if [ "$_num" -ge 80 ] 2>/dev/null && [ "$_num" -le 400 ] 2>/dev/null; then
				_aadpi_action="set"; _aadpi_val="$_num"; _aadpi_dyn="$_p"
				break 2
			else
				log "aa-dpi: ignored out-of-range marker $_bn (valid: 80..400)"
			fi
		done
	done
fi
if [ -z "$_aadpi_action" ] && has_marker aa-dpi; then
	_mf=$(find_marker aa-dpi)
	_num=$(tr -d '\r' < "$_mf" | sed 's/#.*//; s/^[ 	]*//; s/[ 	]*$//' | head -n 1)
	case "$_num" in ''|*[!0-9]*) _num="" ;; esac
	if [ "$_num" = "0" ]; then
		_aadpi_action="stock"
	elif [ -n "$_num" ] && [ "$_num" -ge 80 ] 2>/dev/null && [ "$_num" -le 400 ] 2>/dev/null; then
		_aadpi_action="set"; _aadpi_val="$_num"
	else
		log "aa-dpi: ignored invalid value in $_mf (expected 0 or 80..400)"
		consume_marker aa-dpi
	fi
fi
if [ -n "$_aadpi_action" ]; then
	if [ "$_aadpi_action" = "stock" ]; then
		rm -f /rw_data/om/iap2/aa_dpi /rw_data/ioniqapp/aa_dpi /run/iap2bt/aa.dpi
		if [ -d /run/iap2bt ]; then
			printf '0\n' > /run/iap2bt/aa.reconn; open_smack /run/iap2bt/aa.reconn
		fi
		log "aa-dpi: restored stock (240 DPI; live wireless AA reconnect triggered)"
	else
		mkdir -p /rw_data/om/iap2
		printf '%s\n' "$_aadpi_val" > /rw_data/om/iap2/aa_dpi; open_smack /rw_data/om/iap2/aa_dpi
		if [ -d /rw_data/ioniqapp ]; then
			printf '%s\n' "$_aadpi_val" > /rw_data/ioniqapp/aa_dpi; open_smack /rw_data/ioniqapp/aa_dpi
		fi
		if [ -d /run/iap2bt ]; then
			printf '%s\n' "$_aadpi_val" > /run/iap2bt/aa.dpi; open_smack /run/iap2bt/aa.dpi
			printf '%s\n' "$_aadpi_val" > /run/iap2bt/aa.reconn; open_smack /run/iap2bt/aa.reconn
		fi
		log "aa-dpi: set to $_aadpi_val DPI (live wireless AA reconnect triggered)"
	fi
	consume_marker aa-dpi-stock; consume_marker aa-dpi-default; consume_marker aa-dpi-off; consume_marker aa-dpi
	if [ -n "$_aadpi_dyn" ] && [ -f "$_aadpi_dyn" ]; then
		mv "$_aadpi_dyn" "${_aadpi_dyn}.done" 2>/dev/null || rm -f "$_aadpi_dyn" 2>/dev/null || true
	fi
	end_unless_deploy
fi

# Android Auto: the names of Google's Desktop Head Unit instead of the car's (vendor/aawireless.c)
if has_marker aa-dhu-on || has_marker aa-dhu-off; then
	if has_marker aa-dhu-off; then
		rm -f /rw_data/om/iap2/aa_dhu /run/iap2bt/aa.dhu
		log "aa-dhu: off (live wireless AA reconnect triggered)"
	else
		mkdir -p /rw_data/om/iap2
		: > /rw_data/om/iap2/aa_dhu; open_smack /rw_data/om/iap2/aa_dhu
		if [ -d /run/iap2bt ]; then : > /run/iap2bt/aa.dhu; open_smack /run/iap2bt/aa.dhu; fi
		log "aa-dhu: on (live wireless AA reconnect triggered)"
	fi
	if [ -d /run/iap2bt ]; then echo dhu > /run/iap2bt/aa.reconn; open_smack /run/iap2bt/aa.reconn; fi
	consume_marker aa-dhu-on; consume_marker aa-dhu-off
	end_unless_deploy
fi

# Android Auto: the protocol version to ask the phone for (vendor/aawireless.c); no file = 1.6
if has_marker aa-gal-latest || has_marker aa-gal-16 || has_marker aa-gal-stock; then
	_aagal=""
	if has_marker aa-gal-stock; then _aagal=1.5; elif has_marker aa-gal-16; then :; else _aagal=latest; fi
	if [ -z "$_aagal" ]; then
		rm -f /rw_data/om/iap2/aa_gal /run/iap2bt/aa.gal
	else
		mkdir -p /rw_data/om/iap2
		echo "$_aagal" > /rw_data/om/iap2/aa_gal; open_smack /rw_data/om/iap2/aa_gal
		if [ -d /run/iap2bt ]; then echo "$_aagal" > /run/iap2bt/aa.gal; open_smack /run/iap2bt/aa.gal; fi
	fi
	log "aa-gal: ${_aagal:-1.6} (live wireless AA reconnect triggered)"
	if [ -d /run/iap2bt ]; then echo gal > /run/iap2bt/aa.reconn; open_smack /run/iap2bt/aa.reconn; fi
	consume_marker aa-gal-latest; consume_marker aa-gal-16; consume_marker aa-gal-stock
	end_unless_deploy
fi

# Vehicle state and CarPlay dock, standalone (with deploy it is handled in the deploy block): kept in
# /rw_data/om/iap2/vs_listen for the next boots and applied live for the next phone connection
# (/run/iap2bt/cpaac.vspi = on for the shim; enabledFeatures in cpaac.ids for the SETUP reply; iap2vs
# answers the phone)
VSB=/rw_data/om/iap2/iap2_bridge.sh
if { [ -f "$usb_root/dock-bottom" ] || [ -f "$usb_root/dock-default" ]; } && ! has_marker deploy && ! has_marker deploy-all; then
	mkdir -p /rw_data/om/iap2
	if [ -f "$usb_root/dock-default" ]; then
		if [ -f /rw_data/om/iap2/vs_listen ] || [ -f "$usb_root/vs-on" ]; then
			echo stock > /rw_data/om/iap2/dock.conf; open_smack /rw_data/om/iap2/dock.conf
			if [ -d /run/iap2bt ]; then echo 2 > /run/iap2bt/cpaac.dock; open_smack /run/iap2bt/cpaac.dock; fi
		else
			rm -f /rw_data/om/iap2/dock.conf /run/iap2bt/cpaac.dock
		fi
		log "dock-default: stock CarPlay dock (from the next phone connection + next boots)"
	else
		echo 1 > /rw_data/om/iap2/dock.conf; open_smack /rw_data/om/iap2/dock.conf
		if [ -d /run/iap2bt ]; then echo 1 > /run/iap2bt/cpaac.dock; open_smack /run/iap2bt/cpaac.dock; fi
		log "dock-bottom: CarPlay dock at the bottom (from the next phone connection + next boots)"
	fi
	for m in dock-bottom dock-default; do mv "$usb_root/$m" "$usb_root/$m.done" 2>/dev/null; done
	[ -f "$usb_root/vs-on" ] || [ -f "$usb_root/vs-off" ] || [ -f "$usb_root/cmd-temp" ] || [ -f "$usb_root/cmd-all" ] || [ -f "$usb_root/cmd-off" ] || exit 0
fi
# CarPlay's climate taps to the car (the vehicle state must be on): cmd-temp = the two set temperatures
# only, cmd-all = also blower, AUTO, A/C, SYNC, vents, seat heating; cmd-off = read only again, at once.
set_cmd() {
	_c=""
	[ -f "$usb_root/cmd-temp" ] && _c=temp
	[ -f "$usb_root/cmd-all" ] && _c=all
	[ -f "$usb_root/cmd-off" ] && _c=off
	[ -n "$_c" ] || return 1
	mkdir -p /rw_data/om/iap2
	if [ "$_c" = off ]; then
		rm -f /run/iap2bt/vs-cmd
		drop_setting /rw_data/om/iap2/vs_cmd || { log "cmd-off: NOT saved, storage read-only - commands go to the car again when the vehicle state starts the next time"; _did_marker=1; return 1; }
		log "cmd-off: nothing goes to the car any more (at once + next boots)"
	else
		keep_setting /rw_data/om/iap2/vs_cmd "$_c" || { log "cmd-$_c: NOT saved, storage full or read-only - nothing changed"; _did_marker=1; return 1; }
		log "cmd-$_c: CarPlay climate commands to the car allowed ($_c)"
	fi
	for m in cmd-temp cmd-all cmd-off; do mv "$usb_root/$m" "$usb_root/$m.done" 2>/dev/null; done
	return 0
}
if ! has_marker deploy && ! has_marker deploy-all && set_cmd; then
	[ "$_c" != off ] && [ -f "$VSB" ] && sh "$VSB" vs-start
	[ -f "$usb_root/vs-on" ] || [ -f "$usb_root/vs-off" ] || [ -f "$usb_root/vs-classic" ] || [ -f "$usb_root/vs-apps" ] || [ -f "$usb_root/vs-ultra" ] || exit 0
fi
if { [ -f "$usb_root/vs-classic" ] || [ -f "$usb_root/vs-apps" ] || [ -f "$usb_root/vs-ultra" ]; } && ! has_marker deploy && ! has_marker deploy-all; then
	mkdir -p /rw_data/om/iap2
	if [ -f "$usb_root/vs-classic" ]; then
		rm -f /rw_data/om/iap2/vs_ultra /rw_data/om/iap2/vs_apps /run/iap2bt/cpaac.ultra /run/iap2bt/cpaac.ultra.backoff /run/iap2bt/cpaac.apps
		: > /rw_data/om/iap2/vs_classic; open_smack /rw_data/om/iap2/vs_classic
		[ -f /run/iap2bt/cpaac.ids ] && sed -i -e 's/,altScreen//g' -e 's/,uiSync//g' /run/iap2bt/cpaac.ids
		log "vs-classic: Classic CarPlay Climate & Car Page mode set (Ultra theme off)"
	elif [ -f "$usb_root/vs-apps" ]; then
		rm -f /rw_data/om/iap2/vs_classic /rw_data/om/iap2/vs_ultra /run/iap2bt/cpaac.ultra /run/iap2bt/cpaac.ultra.backoff
		: > /rw_data/om/iap2/vs_apps; open_smack /rw_data/om/iap2/vs_apps
		[ -f /run/iap2bt/cpaac.ids ] && sed -i -e 's/,altScreen//g' -e 's/,uiSync//g' /run/iap2bt/cpaac.ids
		if [ -f /rw_data/om/iap2/vs_listen ] && [ -d /run/iap2bt ]; then
			: > /run/iap2bt/cpaac.apps && open_smack /run/iap2bt/cpaac.apps
		fi
		log "vs-apps: CarPlay Apps ('Ultra Light') mode enabled (Climate & Vehicle apps + wallpapers, no sidebar)"
	else
		rm -f /rw_data/om/iap2/vs_classic /rw_data/om/iap2/vs_apps /run/iap2bt/cpaac.apps /run/iap2bt/cpaac.ultra.backoff
		: > /rw_data/om/iap2/vs_ultra; open_smack /rw_data/om/iap2/vs_ultra
		if [ -f /rw_data/om/iap2/vs_listen ] && [ -d /run/iap2bt ]; then
			: > /run/iap2bt/cpaac.ultra && open_smack /run/iap2bt/cpaac.ultra
		fi
		log "vs-ultra: Experimental CarPlay Ultra DBX cluster theme mode enabled"
	fi
	for m in vs-classic vs-apps vs-ultra; do mv "$usb_root/$m" "$usb_root/$m.done" 2>/dev/null; done
	[ -f /rw_data/om/iap2/vs_listen ] && [ -f "$VSB" ] && sh "$VSB" vs-start
	[ -f "$usb_root/vs-on" ] || [ -f "$usb_root/vs-off" ] || exit 0
fi
if { [ -f "$usb_root/vs-on" ] || [ -f "$usb_root/vs-off" ]; } && ! has_marker deploy && ! has_marker deploy-all; then
	mkdir -p /rw_data/om/iap2
	if [ -f "$usb_root/vs-off" ]; then
		rm -f /rw_data/om/iap2/vs_listen /run/iap2bt/cpaac.vspi /run/iap2bt/cpaac.ultra /run/iap2bt/cpaac.ultra.backoff /run/iap2bt/cpaac.apps
		[ ! -f /rw_data/om/iap2/dock.conf ] && rm -f /run/iap2bt/cpaac.dock
		[ -f /run/iap2bt/cpaac.ids ] && sed -i -e 's/,vehicleStateProtocol//g' -e 's/,altScreen//g' -e 's/,uiSync//g' /run/iap2bt/cpaac.ids
		[ -f "$VSB" ] && sh "$VSB" vs-stop
		log "vs-off: vehicle state off (live + next boots)"
	elif [ ! -s /rw_data/om/iap2/vspi.bplist ] && [ ! -x /rw_data/om/iap2/iap2vs ]; then
		log "vs-on: /rw_data/om/iap2/vspi.bplist missing (deploy a bundle that has it) - nothing changed"
	else
		: > /rw_data/om/iap2/vs_listen; open_smack /rw_data/om/iap2/vs_listen
		if [ -d /run/iap2bt ]; then
			rm -f /run/iap2bt/cpaac.ultra.backoff
			if [ -f /rw_data/om/iap2/vs_ultra ] && [ ! -f /rw_data/om/iap2/vs_classic ] && [ ! -f /rw_data/om/iap2/vs_apps ]; then
				rm -f /run/iap2bt/cpaac.apps
				: > /run/iap2bt/cpaac.ultra && open_smack /run/iap2bt/cpaac.ultra
			elif [ -f /rw_data/om/iap2/vs_apps ] && [ ! -f /rw_data/om/iap2/vs_classic ]; then
				rm -f /run/iap2bt/cpaac.ultra
				: > /run/iap2bt/cpaac.apps && open_smack /run/iap2bt/cpaac.apps
			else
				rm -f /run/iap2bt/cpaac.ultra /run/iap2bt/cpaac.apps
			fi
			[ ! -s /run/iap2bt/cpaac.vspi ] && [ -s /rw_data/om/iap2/vspi.bplist ] && cp /rw_data/om/iap2/vspi.bplist /run/iap2bt/cpaac.vspi && open_smack /run/iap2bt/cpaac.vspi
			if [ ! -s /rw_data/om/iap2/dock.conf ]; then
				echo 0 > /run/iap2bt/cpaac.dock && open_smack /run/iap2bt/cpaac.dock
			fi
			if [ -f /run/iap2bt/cpaac.ids ] && grep -q '^enabledFeatures=..*' /run/iap2bt/cpaac.ids && \
			   ! grep -q 'vehicleStateProtocol' /run/iap2bt/cpaac.ids; then
				sed -i 's/^\(enabledFeatures=..*\)$/\1,vehicleStateProtocol/' /run/iap2bt/cpaac.ids
			fi
		fi
		[ -f "$VSB" ] && sh "$VSB" vs-start
		log "vs-on: CarPlay Climate & Car Page vehicle state on (bottom dock auto-enabled)"
	fi
	for m in vs-on vs-off; do mv "$usb_root/$m" "$usb_root/$m.done" 2>/dev/null; done
	exit 0
fi

if [ -f "$usb_root/smooth-off" ] || [ -f "$usb_root/smooth-max3" ] || [ -f "$usb_root/smooth-max6" ] || [ -f "$usb_root/smooth-max15" ]; then
	if   [ -f "$usb_root/smooth-off" ];   then SMV=0
	elif [ -f "$usb_root/smooth-max3" ];  then SMV=3
	elif [ -f "$usb_root/smooth-max6" ];  then SMV=6
	else SMV=15; fi
	mkdir -p /rw_data/om/iap2 /run/iap2bt
	printf 'max_ms=%s\n' "$SMV" > /rw_data/om/iap2/smooth.conf
	printf 'max_ms=%s\n' "$SMV" > /run/iap2bt/cpaac.smooth
	open_smack /rw_data/om/iap2/smooth.conf
	open_smack /run/iap2bt/cpaac.smooth
	log "smooth: max_ms=$SMV written live (run + persistent)"
	for m in smooth-off smooth-max3 smooth-max6 smooth-max15; do mv "$usb_root/$m" "$usb_root/$m.done" 2>/dev/null; done
	end_unless_deploy
fi

if [ -f "$usb_root/margin-off" ] || [ -f "$usb_root/margin-on" ]; then
	if [ -f "$usb_root/margin-off" ]; then MV=0; else MV=300; fi	# 300: the default in cpaac.c
	mkdir -p /rw_data/om/iap2 /run/iap2bt
	printf 'extra_ms=%s\n' "$MV" > /rw_data/om/iap2/margin.conf
	printf 'extra_ms=%s\n' "$MV" > /run/iap2bt/cpaac.margin
	open_smack /rw_data/om/iap2/margin.conf
	open_smack /run/iap2bt/cpaac.margin
	log "margin: extra_ms=$MV written live (run + persistent)"
	for m in margin-off margin-on; do mv "$usb_root/$m" "$usb_root/$m.done" 2>/dev/null; done
	end_unless_deploy
fi

if [ -f "$usb_root/alertpcm-on" ] || [ -f "$usb_root/alertpcm-off" ]; then
	mkdir -p /rw_data/om/iap2 /run/iap2bt
	if [ -f "$usb_root/alertpcm-on" ]; then
		rm -f /rw_data/om/iap2/altopus48 /run/iap2bt/cpaac.altopus48
		_alertpcm_now=1	# the marker is used up when a deploy on the same stick looks for it
		: > /rw_data/om/iap2/alertpcm
		: > /run/iap2bt/cpaac.alertpcm
		open_smack /rw_data/om/iap2/alertpcm
		open_smack /run/iap2bt/cpaac.alertpcm
		log "alertpcm-on: 100/alert + 101/default (AltAudio prompts) set to 48 kHz stereo PCM only (persistent; reconnect CarPlay or reboot)"
	else
		rm -f /rw_data/om/iap2/alertpcm /run/iap2bt/cpaac.alertpcm
		log "alertpcm-off: restored default Opus advertisement on 100/alert + 101/default"
	fi
	for m in alertpcm-on alertpcm-off; do mv "$usb_root/$m" "$usb_root/$m.done" 2>/dev/null; done
	end_unless_deploy
fi

# CarPlay's rounded display corners (docs/CORNERS.md). Live and persistent: the shim reads
# /run/iap2bt/cpaac.corners at every /info and session SETUP, so it applies at the next CarPlay
# connection. corners-off wins over the others; corners-mask over corners-viewarea over corners-on.
if has_marker corners-on || has_marker corners-maskonly || has_marker corners-viewarea || has_marker corners-mask || has_marker corners-off; then
	mkdir -p /rw_data/om/iap2 /run/iap2bt
	rm -f /run/iap2bt/cpaac.ultra.backoff
	if has_marker corners-off; then
		rm -f /rw_data/om/iap2/corners.conf /rw_data/om/iap2/corners_feature_force /run/iap2bt/cpaac.corners
		log "corners-off: removed (run + persistent) - the phone draws its own rounded corners again; reconnect CarPlay"
	else
		CV="masks=1 viewarea=1"
		rm -f /rw_data/om/iap2/corners_feature_force
		has_marker corners-maskonly && CV="masks=1 viewarea=0"
		has_marker corners-viewarea && CV="masks=1 viewarea=1"
		if has_marker corners-mask; then
			CV="masks=1 viewarea=1 feature=1"
			: > /rw_data/om/iap2/corners_feature_force
			open_smack /rw_data/om/iap2/corners_feature_force
		fi
		# shellcheck disable=SC2086
		printf '%s\n' $CV > /rw_data/om/iap2/corners.conf
		cp /rw_data/om/iap2/corners.conf /run/iap2bt/cpaac.corners
		open_smack /rw_data/om/iap2/corners.conf
		open_smack /run/iap2bt/cpaac.corners
		log "corners: $CV written live (run + persistent) - reconnect CarPlay to apply"
	fi
	for m in corners-on corners-maskonly corners-viewarea corners-mask corners-off; do consume_marker "$m"; done
	# with a deploy on the same stick the setting is in place for the first boot; carry on to it
	if has_marker deploy || has_marker deploy-all; then log "corners: a deploy is pending - continuing"; else exit 0; fi
fi

if has_marker lang-en || has_marker lang-de || has_marker lang-fr || has_marker lang-it || has_marker lang-sv || has_marker lang-tr || has_marker lang-pl || has_marker lang-es || has_marker lang-sk; then
	mkdir -p /rw_data/om/iap2
	LV="en"
	has_marker lang-de && LV="de"
	has_marker lang-fr && LV="fr"
	has_marker lang-it && LV="it"
	has_marker lang-sv && LV="sv"
	has_marker lang-tr && LV="tr"
	has_marker lang-pl && LV="pl"
	has_marker lang-es && LV="es"
	has_marker lang-sk && LV="sk"
	printf '%s\n' "$LV" > /rw_data/om/iap2/lang.conf
	open_smack /rw_data/om/iap2/lang.conf
	if [ -d /rw_data/ioniqapp ]; then
		# the car type, brand, service reminder and drive history are in this file too
		_sc=/rw_data/ioniqapp/settings.conf
		{ printf 'LANG=%s\nLANG_MODE=%s\n' "$LV" "$LV" && { [ ! -f "$_sc" ] || sed '/^LANG=/d; /^LANG_MODE=/d' "$_sc"; }; } > "$_sc.new" &&
			mv -f "$_sc.new" "$_sc" || { rm -f "$_sc.new"; log "lang: IONIQ Tools settings not changed (write failed)"; }
		open_smack "$_sc"
	fi
	for m in lang-en lang-de lang-fr lang-it lang-sv lang-tr lang-pl lang-es lang-sk; do consume_marker "$m"; done
	log "lang: CarPlay Car Page / pop-up language set to '$LV' (reconnect CarPlay to refresh Car Page)"
	[ -f /rw_data/om/iap2/vs_listen ] && [ -f "$VSB" ] && sh "$VSB" vs-start
	if has_marker deploy || has_marker deploy-all; then log "lang: deploy pending - continuing"; else exit 0; fi
fi

if has_marker theme-vehicle || has_marker theme-sensor || has_marker theme-either || has_marker theme-dark || has_marker theme-light; then
	mkdir -p /rw_data/om/iap2 /run/iap2bt
	TV="vehicle"
	has_marker theme-sensor && TV="sensor"
	has_marker theme-either && TV="either"
	has_marker theme-dark && TV="dark"
	has_marker theme-light && TV="light"
	_th_ok=0
	if [ "$TV" = "vehicle" ]; then
		rm -f /rw_data/om/iap2/theme.conf /run/iap2bt/cpaac.theme
		[ ! -e /rw_data/om/iap2/theme.conf ] && _th_ok=1
		[ "$_th_ok" = "1" ] && log "theme-vehicle: CarPlay and Android Auto light/dark theme synced to vehicle GUI (/tmp/GUI_THEME_DAY vs /tmp/GUI_THEME_NIGHT)"
	else
		if printf 'theme=%s\n' "$TV" > /rw_data/om/iap2/theme.conf.tmp && mv /rw_data/om/iap2/theme.conf.tmp /rw_data/om/iap2/theme.conf; then
			open_smack /rw_data/om/iap2/theme.conf
			if printf 'theme=%s\n' "$TV" > /run/iap2bt/cpaac.theme.tmp && mv /run/iap2bt/cpaac.theme.tmp /run/iap2bt/cpaac.theme; then
				open_smack /run/iap2bt/cpaac.theme
			fi
			_th_ok=1
			log "theme-$TV: CarPlay and Android Auto light/dark theme set to $TV (live + persistent)"
		else
			rm -f /rw_data/om/iap2/theme.conf.tmp /run/iap2bt/cpaac.theme.tmp
			log "theme-$TV: failed to write /rw_data/om/iap2/theme.conf (marker kept)"
		fi
	fi
	if [ "$_th_ok" = "1" ]; then
		for m in theme-vehicle theme-sensor theme-either theme-dark theme-light; do consume_marker "$m"; done
	fi
	if has_marker deploy || has_marker deploy-all; then log "theme: a deploy is pending - continuing"; else exit 0; fi
fi

if has_marker rhd-right || has_marker rhd-left || has_marker rhd-auto; then
	mkdir -p /rw_data/om/iap2 /run/iap2bt
	RV="auto"
	has_marker rhd-left && RV="left"
	has_marker rhd-right && RV="right"
	_rhd_ok=0
	if [ "$RV" = "auto" ]; then
		rm -f /rw_data/om/iap2/rhd.conf
		[ ! -e /rw_data/om/iap2/rhd.conf ] && _rhd_ok=1
		[ "$_rhd_ok" = "1" ] && log "rhd-auto: CarPlay RHD/LHD mode returned to automatic detection (from next CarPlay connect)"
	else
		if printf '%s\n' "$RV" > /rw_data/om/iap2/rhd.conf.tmp && mv /rw_data/om/iap2/rhd.conf.tmp /rw_data/om/iap2/rhd.conf; then
			open_smack /rw_data/om/iap2/rhd.conf
			if [ "$RV" = "right" ]; then
				printf '1\n' > /run/iap2bt/cpaac.rhd.tmp 2>/dev/null && mv /run/iap2bt/cpaac.rhd.tmp /run/iap2bt/cpaac.rhd && open_smack /run/iap2bt/cpaac.rhd
			else
				printf '0\n' > /run/iap2bt/cpaac.rhd.tmp 2>/dev/null && mv /run/iap2bt/cpaac.rhd.tmp /run/iap2bt/cpaac.rhd && open_smack /run/iap2bt/cpaac.rhd
			fi
			_rhd_ok=1
			log "rhd-$RV: CarPlay driver side forced to $RV (persistent; reconnect CarPlay to apply)"
		else
			rm -f /rw_data/om/iap2/rhd.conf.tmp /run/iap2bt/cpaac.rhd.tmp
			log "rhd-$RV: failed to write /rw_data/om/iap2/rhd.conf (marker kept)"
		fi
	fi
	if [ "$_rhd_ok" = "1" ]; then
		for m in rhd-right rhd-left rhd-auto; do consume_marker "$m"; done
	fi
	if has_marker deploy || has_marker deploy-all; then log "rhd: a deploy is pending - continuing"; else exit 0; fi
fi

if [ -f "$usb_root/altopus48-on" ] || [ -f "$usb_root/altopus48-off" ]; then
	mkdir -p /rw_data/om/iap2 /run/iap2bt
	if [ -f "$usb_root/altopus48-on" ]; then
		rm -f /rw_data/om/iap2/alertpcm /run/iap2bt/cpaac.alertpcm
		: > /rw_data/om/iap2/altopus48
		: > /run/iap2bt/cpaac.altopus48
		open_smack /rw_data/om/iap2/altopus48
		open_smack /run/iap2bt/cpaac.altopus48
		log "altopus48-on: 100/alert + 101/default (AltAudio prompts) set to 48 kHz Opus + 48 kHz PCM only (no 16/24 kHz Opus; persistent)"
	else
		rm -f /rw_data/om/iap2/altopus48 /run/iap2bt/cpaac.altopus48
		log "altopus48-off: restored default Opus advertisement on 100/alert + 101/default"
	fi
	for m in altopus48-on altopus48-off; do mv "$usb_root/$m" "$usb_root/$m.done" 2>/dev/null; done
	end_unless_deploy
fi

if [ -f "$usb_root/diag-on" ] || [ -f "$usb_root/diag-off" ]; then
	mkdir -p /rw_data/om/iap2 /run/iap2bt
	if [ -f "$usb_root/diag-on" ]; then
		: > /rw_data/om/iap2/diag
		: > /run/iap2bt/cpaac.diag
		open_smack /run/iap2bt/cpaac.diag
		mv "$usb_root/diag-on" "$usb_root/diag-on.done" 2>/dev/null
		log "diag-on: enabled (takes full effect on next boot; shim diag live now)"
	else
		rm -f /rw_data/om/iap2/diag /run/iap2bt/cpaac.diag
		mv "$usb_root/diag-off" "$usb_root/diag-off.done" 2>/dev/null
		log "diag-off: disabled"
	fi
	end_unless_deploy
fi

# ---- Finalize: normalize persistent config to compiled defaults ----------------------------
if [ -f "$usb_root/finalize" ]; then
	O="$usb_root/finalize-out"; rm -rf "$O"; mkdir -p "$O"
	{
		echo "== boot log (this boot)"; for bl in /rw_data/om/iap2-bridge-boot.log /run/iap2bt/iap2-bridge-boot.log; do [ -s "$bl" ] && { echo "-- $bl"; grep -aE 'media audio fix|shim bound|play-position|delay smoothing|preflight|failed' "$bl" | head -12; }; done
		echo "== persistent shim"; sha256sum /rw_data/om/iap2/libcpaac.so 2>&1
		echo "== bound framework file"; sha256sum /app/lib/libCarPlayAppFramework.so 2>&1
		echo "== genuine framework"; sha256sum /rw_data/om/a/libCarPlayAppFramework.real.so 2>&1
		echo "== unit"; ls -l /etc/systemd/system/om-iap2-boot.service /etc/systemd/system/multi-user.target.wants/om-iap2-boot.service 2>&1
		echo "== enabled"; systemctl is-enabled om-iap2-boot.service 2>&1
		echo "== autostart / trial"; ls -l /rw_data/om/iap2/autostart /rw_data/om/iap2/boot.trial 2>&1; echo -n "trial="; cat /rw_data/om/iap2/boot.trial 2>&1
		echo "== config"
		for f in /rw_data/om/iap2/*.conf; do
			[ -f "$f" ] || continue
			echo "-- $f"
			if [ -f "$usb_root/scripts/collect_logs.sh" ]; then
				sh "$usb_root/scripts/collect_logs.sh" --redact-stdin < "$f"
			elif [ -f /rw_data/om/iap2/collect_logs.sh ]; then
				sh /rw_data/om/iap2/collect_logs.sh --redact-stdin < "$f"
			else
				sed -e 's/\([[:space:]]*wpa_passphrase[[:space:]]*=\).*/\1<redacted>/g' \
				    -e 's/\([[:space:]]*passphrase[[:space:]]*=\).*/\1<redacted>/g' \
				    -e 's/\([[:space:]]*wpa_psk[[:space:]]*=\).*/\1<redacted>/g' \
				    -e 's/\([[:space:]]*psk[[:space:]]*=\).*/\1<redacted>/g' "$f"
			fi
		done 2>&1
	} > "$O/state.txt" 2>&1
	rm -f /rw_data/om/iap2/smooth.conf /rw_data/om/iap2/delay.conf
	: > /rw_data/om/iap2/autostart
	echo 0 > /rw_data/om/iap2/boot.trial
	systemctl enable om-iap2-boot.service >/dev/null 2>&1
	log "finalize: config reset to compiled defaults, autostart re-armed, trial 0 (see finalize-out/state.txt)"
	mv "$usb_root/finalize" "$usb_root/finalize.done" 2>/dev/null
fi

# ---- ADAS indicator byte via micom (opt-in, parked use only) -------------------------------
LANE_N=""; LANE_MARK=""
for m in lane-release:0 lane-off:1 lane-warn:2 lane-assist:3 lane-info:4; do
	f=${m%:*}; n=${m#*:}
	[ -f "$usb_root/$f" ] && { LANE_N=$n; LANE_MARK="$usb_root/$f"; break; }
done
if [ -n "$LANE_N" ]; then
	if has_marker deploy || has_marker deploy-all; then
		log "lane: a deploy is pending - marker kept for the next insert"
	else
		cp /usr/bin/busctl /tmp/AppHomeScreen 2>/dev/null && chmod 755 /tmp/AppHomeScreen
		if /tmp/AppHomeScreen call com.lge.car.micom /Can com.lge.car.micom.can SetCANMicomRecv ay 11 4 174 8 0 2 8 32 0 0 0 "$LANE_N" > /tmp/lane.out 2>&1; then
			log "lane: CAN 0x04AE last byte -> $LANE_N, micom accepted"
		else
			log "lane: CAN 0x04AE -> $LANE_N FAILED: $(tail -1 /tmp/lane.out 2>/dev/null)"
		fi
		rm -f /tmp/AppHomeScreen
		mv "$LANE_MARK" "$LANE_MARK.done" 2>/dev/null
	fi
	end_unless_deploy
fi

# ---- Deploy (preflight-gated, integrity-checked) -------------------------------------------
if ( has_marker deploy || has_marker deploy-all ) && [ -d "$usb_root/iap2" ]; then
	_dep_ver=$(sed -n 's/^ADDIO_VERSION=\([A-Za-z0-9._-]*\).*/\1/p' "$usb_root/iap2/iap2_bridge.sh" 2>/dev/null | head -n 1)
	trap 'install_end $?' EXIT
	[ "${IONIQAIO_FROM_IQ:-0}" = "1" ] || install_popup start &
	if [ ! -f "$usb_root/scripts/preflight.sh" ]; then
		log "deploy: REFUSED - missing scripts/preflight.sh on the stick (fail-closed)"
		exit 1
	fi
	sh "$usb_root/scripts/preflight.sh" > "$usb_root/INSTALL.log" 2>&1
	if [ $? -ne 0 ]; then
		if [ "${IONIQAIO_FROM_IQ:-0}" = "1" ]; then
			log "deploy: wireless projection preflight FAILED - addioCable skipped (see IONIQAPP-INSTALL.log for IONIQ Tools status)"
		else
			log "deploy: preflight FAILED - unit untouched (see INSTALL.log)"
		fi
		exit 1
	fi
	log "deploy: preflight OK (INSTALL.log)"
	install_popup start &	# again: the check took up to a minute
	# The unit can restart in the middle of a deploy (seen in a car log): the marker is still on the
	# stick then, and the deploy runs again from the start. Say so instead of leaving a gap in the log.
	_dep_run=/rw_data/om/deploy.running
	[ -e "$_dep_run" ] && log "deploy: the one before did not finish (the unit restarted, or the stick was removed) - running it again from the start"
	mkdir -p /rw_data/om 2>/dev/null; : > "$_dep_run"

	# Verify bundle integrity (fail closed: prefer self-contained iap2/SHA256SUMS, fall back to root SHA256SUMS).
	if ! command -v sha256sum >/dev/null 2>&1; then
		log "deploy: REFUSED - missing sha256sum on unit (fail-closed)"
		exit 1
	fi
	_iap2_bom=$(printf '\357\273\277')
	# Built-in Broadcom Wi-Fi units never stage or load iap2/usb-wifi/ (staged only on 'wifi: USB fallback').
	# Skip unused usb-wifi/ checksums only when preflight confirmed built-in Broadcom Wi-Fi and not USB fallback,
	# keeping SHA256SUMS 100% fail-closed for every file that is actually deployed.
	_skip_usb_wifi_sums=0
	if grep -q '^wifi: Broadcom radio present' "$usb_root/INSTALL.log" 2>/dev/null && \
	   ! grep -qx 'wifi: USB fallback' "$usb_root/INSTALL.log" 2>/dev/null; then
		_skip_usb_wifi_sums=1
	fi
	if [ -s "$usb_root/iap2/SHA256SUMS" ]; then
		tr -d '\r' < "$usb_root/iap2/SHA256SUMS" 2>/dev/null | sed "1s/^$_iap2_bom//" > /tmp/iap2.sums.$$ 2>/dev/null || true
		_skipped_uw=0
		if [ "$_skip_usb_wifi_sums" = 1 ] && grep -q '^[0-9a-fA-F]*[ 	][ 	*]*usb-wifi/' /tmp/iap2.sums.$$ 2>/dev/null; then
			grep -v '^[0-9a-fA-F]*[ 	][ 	*]*usb-wifi/' /tmp/iap2.sums.$$ > /tmp/iap2.sums.f.$$ 2>/dev/null || true
			mv -f /tmp/iap2.sums.f.$$ /tmp/iap2.sums.$$
			_skipped_uw=1
		fi
		if [ ! -s /tmp/iap2.sums.$$ ]; then
			rm -f /tmp/iap2.sums.$$
			log "deploy: REFUSED - no verifiable entries in iap2/SHA256SUMS (fail-closed)"
			exit 1
		fi
		if ! ( cd "$usb_root/iap2" && sha256sum -c /tmp/iap2.sums.$$ >> "$usb_root/INSTALL.log" 2>&1 ); then
			rm -f /tmp/iap2.sums.$$
			log "deploy: iap2/SHA256SUMS verification FAILED - unit untouched (see INSTALL.log)"
			exit 1
		fi
		rm -f /tmp/iap2.sums.$$
		if [ "$_skipped_uw" = 1 ]; then
			log "deploy: iap2/SHA256SUMS verified (skipped unused usb-wifi/ on built-in Broadcom Wi-Fi)"
		else
			log "deploy: iap2/SHA256SUMS verified"
		fi
	elif [ -s "$usb_root/SHA256SUMS" ]; then
		tr -d '\r' < "$usb_root/SHA256SUMS" 2>/dev/null | sed "1s/^$_iap2_bom//" | grep ' iap2/' > /tmp/iap2.sums.$$ 2>/dev/null || true
		_skipped_uw=0
		if [ "$_skip_usb_wifi_sums" = 1 ] && grep -q '^[0-9a-fA-F]*[ 	][ 	*]*iap2/usb-wifi/' /tmp/iap2.sums.$$ 2>/dev/null; then
			grep -v '^[0-9a-fA-F]*[ 	][ 	*]*iap2/usb-wifi/' /tmp/iap2.sums.$$ > /tmp/iap2.sums.f.$$ 2>/dev/null || true
			mv -f /tmp/iap2.sums.f.$$ /tmp/iap2.sums.$$
			_skipped_uw=1
		fi
		if [ ! -s /tmp/iap2.sums.$$ ]; then
			rm -f /tmp/iap2.sums.$$
			log "deploy: REFUSED - no iap2/ entries in SHA256SUMS (fail-closed)"
			exit 1
		fi
		if ! ( cd "$usb_root" && sha256sum -c /tmp/iap2.sums.$$ >> "$usb_root/INSTALL.log" 2>&1 ); then
			rm -f /tmp/iap2.sums.$$
			log "deploy: SHA256SUMS verification FAILED - unit untouched (see INSTALL.log)"
			exit 1
		fi
		rm -f /tmp/iap2.sums.$$
		if [ "$_skipped_uw" = 1 ]; then
			log "deploy: SHA256SUMS verified (root fallback; skipped unused usb-wifi/ on built-in Broadcom Wi-Fi)"
		else
			log "deploy: SHA256SUMS verified (root fallback)"
		fi
	else
		log "deploy: REFUSED - missing or empty iap2/SHA256SUMS and SHA256SUMS on the stick (fail-closed)"
		exit 1
	fi

	for f in iap2_bridge.sh iap2bt libcpaac.so; do
		if [ ! -f "$usb_root/iap2/$f" ]; then
			log "deploy: missing required $f - aborting"
			exit 1
		fi
	done
	mkdir -p /rw_data/om/iap2 || { log "deploy: FAILED creating /rw_data/om/iap2 - aborting"; exit 1; }
	chsmack -a '_' /rw_data/om /rw_data/om/iap2 2>/dev/null || true
	uw=/rw_data/om/iap2/usb-wifi
	if grep -qx 'wifi: USB fallback' "$usb_root/INSTALL.log"; then
		rm -rf "$uw.new"
		if ! sh "$usb_root/iap2/usb-wifi/usb-wifi.sh" stage "$uw.new" >> "$usb_root/INSTALL.log" 2>&1; then
			rm -rf "$uw.new"
			log "deploy: USB Wi-Fi staging failed"
			exit 1
		fi
		chsmack -a '_' "$uw.new" "$uw.new"/* "$uw.new"/*/* 2>/dev/null || true
		rm -rf "$uw.old"
		[ ! -d "$uw" ] || mv "$uw" "$uw.old" || exit 1
		mv "$uw.new" "$uw" || { mv "$uw.old" "$uw"; exit 1; }
		rm -rf "$uw.old"
	elif [ -d "$uw" ]; then
		rm -rf "$uw"
	fi
	rm -f /rw_data/om/iap2/hudshim_on
	for f in iap2_bridge.sh iap2bt iap2vs libcpaac.so libhudshim.so flight_watch.sh collect_logs.sh; do
		[ -f "$usb_root/iap2/$f" ] || continue
		if ! ( cp "$usb_root/iap2/$f" "/rw_data/om/iap2/$f.new" && chmod 755 "/rw_data/om/iap2/$f.new" && mv -f "/rw_data/om/iap2/$f.new" "/rw_data/om/iap2/$f" ); then
			rm -f "/rw_data/om/iap2/$f.new"
			log "deploy: FAILED copying $f - aborting"
			exit 1
		fi
		chsmack -a '_' "/rw_data/om/iap2/$f" 2>/dev/null || true
		log "deployed $f"
	done
	if [ ! -f /rw_data/om/iap2/collect_logs.sh ] && [ -f "$usb_root/scripts/collect_logs.sh" ]; then
		if cp "$usb_root/scripts/collect_logs.sh" /rw_data/om/iap2/collect_logs.sh.new 2>/dev/null && \
		   chmod 755 /rw_data/om/iap2/collect_logs.sh.new 2>/dev/null && \
		   mv -f /rw_data/om/iap2/collect_logs.sh.new /rw_data/om/iap2/collect_logs.sh 2>/dev/null; then
			chsmack -a '_' /rw_data/om/iap2/collect_logs.sh 2>/dev/null || true
			log "deployed collect_logs.sh (from scripts/)"
		fi
	fi
	# Clear legacy alertpcm/altopus48 diagnostic flags on fresh deploy unless explicitly requested on the stick;
	# v1.2.4+ defaults 100/alert + 101/default to 48 kHz Opus with mono->stereo ALSA upmixing.
	if [ ! -f "$usb_root/iap2/alertpcm" ] && [ -z "${_alertpcm_now:-}" ]; then
		rm -f /rw_data/om/iap2/alertpcm /run/iap2bt/cpaac.alertpcm
	fi
	for f in mode.conf display.conf display_stock margin.conf alsa.conf extra.conf sniff nosniff diag chanim_on lane_default smooth.conf delay.conf scale.conf corners.conf theme.conf nohudshim ht40 vht80 no_vht band_24 apsd_on p2p_on max20037_sdp alertpcm altopus48 altopusall no_aa_ev aa_audio.conf aa_ping_log_ms model_ssid vspi.bplist; do
		[ -f "$usb_root/iap2/$f" ] || continue
		if [ "$f" = display.conf ] && [ ! -s "$usb_root/iap2/$f" ]; then
			log "deploy: iap2/display.conf is empty - keeping the unit's override (clear-display removes it)"
			continue
		fi
		if ! cp "$usb_root/iap2/$f" "/rw_data/om/iap2/$f"; then
			log "deploy: FAILED copying $f - aborting"
			exit 1
		fi
		open_smack "/rw_data/om/iap2/$f"
		log "installed $f"
	done
	if [ -f "$usb_root/sniff-on" ]; then : > /rw_data/om/iap2/sniff; open_smack /rw_data/om/iap2/sniff; rm -f /rw_data/om/iap2/nosniff; mv "$usb_root/sniff-on" "$usb_root/sniff-on.done"; log "sniff-on with deploy"; fi
	if [ -f "$usb_root/sniff-off" ]; then rm -f /rw_data/om/iap2/sniff; : > /rw_data/om/iap2/nosniff; open_smack /rw_data/om/iap2/nosniff; mv "$usb_root/sniff-off" "$usb_root/sniff-off.done"; log "sniff-off with deploy"; fi
	if has_marker ht40-on; then rm -f /rw_data/om/iap2/vht80 /rw_data/om/iap2/no_vht; : > /rw_data/om/iap2/ht40; open_smack /rw_data/om/iap2/ht40; consume_marker ht40-on; log "ht40-on with deploy (5 GHz 40 MHz ch 149+153)"; fi
	if has_marker ht40-off; then rm -f /rw_data/om/iap2/ht40; consume_marker ht40-off; log "ht40-off with deploy"; fi
	if has_marker vht80-on; then rm -f /rw_data/om/iap2/ht40 /rw_data/om/iap2/no_vht; : > /rw_data/om/iap2/vht80; open_smack /rw_data/om/iap2/vht80; consume_marker vht80-on; log "vht80-on with deploy (5 GHz 80 MHz ch 149/80)"; fi
	if has_marker vht80-off; then rm -f /rw_data/om/iap2/vht80; consume_marker vht80-off; log "vht80-off with deploy"; fi
	if has_marker no-vht; then rm -f /rw_data/om/iap2/ht40 /rw_data/om/iap2/vht80; : > /rw_data/om/iap2/no_vht; open_smack /rw_data/om/iap2/no_vht; consume_marker no-vht; log "no-vht with deploy (5 GHz 20 MHz single-channel ch 149)"; fi
	if has_marker vht-on; then rm -f /rw_data/om/iap2/no_vht; consume_marker vht-on; log "vht-on with deploy (cleared 20 MHz cap)"; fi
	if has_marker band-24; then : > /rw_data/om/iap2/band_24; open_smack /rw_data/om/iap2/band_24; rm -f /rw_data/om/iap2/boot-ap.conf /rw_data/om/iap2/boot-ap.conf.fell24; consume_marker band-24; log "band-24 with deploy (2.4 GHz AP ch 6)"; fi
	if has_marker band-5; then rm -f /rw_data/om/iap2/band_24 /rw_data/om/iap2/boot-ap.conf /rw_data/om/iap2/boot-ap.conf.fell24; consume_marker band-5; log "band-5 with deploy (5 GHz AP)"; fi
	if [ ! -f /rw_data/om/iap2/band_24 ] && [ -f /rw_data/om/iap2/boot-ap.conf ] && ! grep -q '^[[:space:]]*frequency=5' /rw_data/om/iap2/boot-ap.conf 2>/dev/null; then
		rm -f /rw_data/om/iap2/boot-ap.conf /rw_data/om/iap2/boot-ap.conf.fell24
		log "deploy: cleared cached 2.4 GHz boot-ap.conf so next boot probes 5 GHz"
	fi
	if has_marker apsd-on; then : > /rw_data/om/iap2/apsd_on; open_smack /rw_data/om/iap2/apsd_on; consume_marker apsd-on; log "apsd-on with deploy"; fi
	if has_marker apsd-off; then rm -f /rw_data/om/iap2/apsd_on; consume_marker apsd-off; log "apsd-off with deploy"; fi
	if has_marker ampdu-stock; then rm -f /rw_data/om/iap2/ampdu_lowlat; : > /rw_data/om/iap2/ampdu_stock; open_smack /rw_data/om/iap2/ampdu_stock; consume_marker ampdu-stock; log "ampdu-stock with deploy (bulk 48/64 A-MPDU & TXBF)"; fi
	if has_marker ampdu-lowlat; then rm -f /rw_data/om/iap2/ampdu_stock /rw_data/om/iap2/ampdu_txaggr_on; : > /rw_data/om/iap2/ampdu_lowlat; open_smack /rw_data/om/iap2/ampdu_lowlat; consume_marker ampdu-lowlat; log "ampdu-lowlat with deploy (opt-in low-latency RX A-MPDU + TX A-MPDU off)"; fi
	if has_marker ampdu-default; then rm -f /rw_data/om/iap2/ampdu_lowlat /rw_data/om/iap2/ampdu_stock /rw_data/om/iap2/ampdu_txaggr_on; consume_marker ampdu-default; log "ampdu-default with deploy (ampdu-lowlat, ampdu-stock and ampdu-txaggr-on are off)"; fi
	if has_marker ampdu-txaggr-on; then : > /rw_data/om/iap2/ampdu_txaggr_on; open_smack /rw_data/om/iap2/ampdu_txaggr_on; consume_marker ampdu-txaggr-on; log "ampdu-txaggr-on with deploy"; fi
	if has_marker ampdu-txaggr-off; then rm -f /rw_data/om/iap2/ampdu_txaggr_on; consume_marker ampdu-txaggr-off; log "ampdu-txaggr-off with deploy"; fi
	if has_marker p2p-on; then : > /rw_data/om/iap2/p2p_on; open_smack /rw_data/om/iap2/p2p_on; consume_marker p2p-on; log "p2p-on with deploy"; fi
	if has_marker p2p-off; then rm -f /rw_data/om/iap2/p2p_on; consume_marker p2p-off; log "p2p-off with deploy"; fi
	if has_marker max20037-sdp-on; then : > /rw_data/om/iap2/max20037_sdp; open_smack /rw_data/om/iap2/max20037_sdp; consume_marker max20037-sdp-on; log "max20037-sdp-on with deploy (USB Wi-Fi SDP 0x0c + VBUS cycle at boot)"; fi
	if has_marker max20037-sdp-off; then rm -f /rw_data/om/iap2/max20037_sdp; consume_marker max20037-sdp-off; log "max20037-sdp-off with deploy (restored stock MAX20037 CDP)"; fi
	if [ -f "$usb_root/vs-classic" ]; then rm -f /rw_data/om/iap2/vs_ultra /rw_data/om/iap2/vs_apps; : > /rw_data/om/iap2/vs_classic; open_smack /rw_data/om/iap2/vs_classic; mv "$usb_root/vs-classic" "$usb_root/vs-classic.done"; log "vs-classic with deploy (Classic CarPlay Climate & Car Page)"; fi
	if [ -f "$usb_root/vs-apps" ]; then rm -f /rw_data/om/iap2/vs_classic /rw_data/om/iap2/vs_ultra; : > /rw_data/om/iap2/vs_apps; open_smack /rw_data/om/iap2/vs_apps; mv "$usb_root/vs-apps" "$usb_root/vs-apps.done"; log "vs-apps with deploy (CarPlay Apps 'Ultra Light' mode)"; fi
	if [ -f "$usb_root/vs-ultra" ]; then rm -f /rw_data/om/iap2/vs_classic /rw_data/om/iap2/vs_apps; : > /rw_data/om/iap2/vs_ultra; open_smack /rw_data/om/iap2/vs_ultra; mv "$usb_root/vs-ultra" "$usb_root/vs-ultra.done"; log "vs-ultra with deploy (Experimental CarPlay Ultra theme)"; fi
	if [ -f "$usb_root/vs-radio" ]; then set_radio all && mv "$usb_root/vs-radio" "$usb_root/vs-radio.done" && log "vs-radio with deploy"; fi
	if [ -f "$usb_root/vs-radio-read" ]; then set_radio read && mv "$usb_root/vs-radio-read" "$usb_root/vs-radio-read.done" && log "vs-radio-read with deploy"; fi
	if [ -f "$usb_root/vs-radio-off" ]; then set_radio off && mv "$usb_root/vs-radio-off" "$usb_root/vs-radio-off.done" && log "vs-radio-off with deploy"; fi
	if [ -f "$usb_root/vs-on" ]; then : > /rw_data/om/iap2/vs_listen; open_smack /rw_data/om/iap2/vs_listen; mv "$usb_root/vs-on" "$usb_root/vs-on.done"; log "vs-on with deploy (CarPlay Ultra vehicle state, read only)"; fi
	if [ -f "$usb_root/vs-off" ]; then rm -f /rw_data/om/iap2/vs_listen; mv "$usb_root/vs-off" "$usb_root/vs-off.done"; log "vs-off with deploy"; fi
	set_cmd
	if [ -f "$usb_root/dock-bottom" ]; then echo 1 > /rw_data/om/iap2/dock.conf; open_smack /rw_data/om/iap2/dock.conf; mv "$usb_root/dock-bottom" "$usb_root/dock-bottom.done"; log "dock-bottom with deploy"; fi
	if [ -f "$usb_root/dock-default" ]; then
		if [ -f /rw_data/om/iap2/vs_listen ]; then echo stock > /rw_data/om/iap2/dock.conf; open_smack /rw_data/om/iap2/dock.conf; else rm -f /rw_data/om/iap2/dock.conf; fi
		mv "$usb_root/dock-default" "$usb_root/dock-default.done"; log "dock-default with deploy"
	fi
	if [ -f "$usb_root/wiredboot" ]; then : > /rw_data/om/iap2/wiredboot; open_smack /rw_data/om/iap2/wiredboot; mv "$usb_root/wiredboot" "$usb_root/wiredboot.done" 2>/dev/null; log "wiredboot flag set (deploy)"; fi
	if [ -f "$usb_root/wireless" ]; then rm -f /rw_data/om/iap2/wiredboot; mv "$usb_root/wireless" "$usb_root/wireless.done" 2>/dev/null; log "wiredboot flag removed (deploy)"; fi
	if [ -f "$usb_root/clear-display" ]; then rm -f /rw_data/om/iap2/display.conf /rw_data/om/iap2/display_stock; mv "$usb_root/clear-display" "$usb_root/clear-display.done" 2>/dev/null; log "clear-display with deploy: default size again"; fi
	if [ -f "$usb_root/display-stock" ]; then rm -f /rw_data/om/iap2/display.conf; : > /rw_data/om/iap2/display_stock; open_smack /rw_data/om/iap2/display_stock; mv "$usb_root/display-stock" "$usb_root/display-stock.done" 2>/dev/null; log "display-stock flag set (deploy)"; fi
	if [ -f "$usb_root/hudshim-off" ]; then
		: > /rw_data/om/iap2/nohudshim; open_smack /rw_data/om/iap2/nohudshim
		mv "$usb_root/hudshim-off" "$usb_root/hudshim-off.done" 2>/dev/null
		log "hudshim-off with deploy"
	elif [ -f "$usb_root/hudshim-on" ]; then
		rm -f /rw_data/om/iap2/nohudshim
		mv "$usb_root/hudshim-on" "$usb_root/hudshim-on.done" 2>/dev/null
		log "hudshim-on with deploy"
	fi
	_wmode=""
	if has_marker mode-both; then _wmode=both
	elif has_marker mode-aa; then _wmode=aa
	elif has_marker mode-carplay; then _wmode=carplay
	fi
	if [ -n "$_wmode" ]; then
		set_wireless_mode "$_wmode" "a marker on the USB stick"
		for _mm in mode-carplay mode-aa mode-both; do
			consume_marker "$_mm"
		done
		log "deploy: wireless mode set to $_wmode"
	elif [ ! -f /rw_data/om/iap2/mode.conf ]; then
		set_wireless_mode both "the first install"
		log "deploy: wireless mode defaulted to both"
	fi
	if [ -f "$usb_root/iap2/om-iap2-boot.service" ]; then
		if ! mount -o remount,rw / 2>/dev/null; then
			log "deploy: warning - mount -o remount,rw / failed"
		fi
		if ! mkdir -p /etc/systemd/system/multi-user.target.wants || \
		   ! cp "$usb_root/iap2/om-iap2-boot.service" /etc/systemd/system/om-iap2-boot.service || \
		   ! ln -sf ../om-iap2-boot.service /etc/systemd/system/multi-user.target.wants/om-iap2-boot.service; then
			sync 2>/dev/null || true
			mount -o remount,ro / 2>/dev/null || true
			log "deploy: FAILED installing om-iap2-boot.service - aborting"
			exit 1
		fi
		chsmack -a '_' /etc/systemd/system/om-iap2-boot.service 2>/dev/null || true
		# Early cluster TBT filter (om-hudshim-early.service, Before=dbus-com.lge.car.micom.service):
		# enabled by default when libhudshim.so is in the bundle unless nohudshim is set.
		rm -f /etc/systemd/system/multi-user.target.wants/om-hudshim-early.service /etc/systemd/system/om-hudshim-early.service
		if [ ! -f /rw_data/om/iap2/nohudshim ] && [ -f "$usb_root/iap2/om-hudshim-early.service" ] && [ -f /rw_data/om/iap2/libhudshim.so ]; then
			grep -q ' /usr/lib/libdlt.so.2.17.0 ' /proc/mounts 2>/dev/null && umount -l /usr/lib/libdlt.so.2.17.0 2>/dev/null || true
			if mkdir -p /rw_data/om/mm && stage_lib /usr/lib/libdlt.so.2.17.0 /rw_data/om/mm/libdlt.real.so && \
			   stage_lib /rw_data/om/iap2/libhudshim.so /rw_data/om/mm/libhudshim.so && \
			   cp "$usb_root/iap2/om-hudshim-early.service" /etc/systemd/system/om-hudshim-early.service && \
			   ln -sf ../om-hudshim-early.service /etc/systemd/system/multi-user.target.wants/om-hudshim-early.service; then
				chmod 755 /rw_data/om/mm /rw_data/om/mm/libdlt.real.so /rw_data/om/mm/libhudshim.so
				chsmack -a '_' /rw_data/om/mm /rw_data/om/mm/libdlt.real.so /rw_data/om/mm/libhudshim.so /etc/systemd/system/om-hudshim-early.service 2>/dev/null || true
				echo 0 > /rw_data/om/iap2/hudshim.trial
				chsmack -a '_' /rw_data/om/iap2/hudshim.trial 2>/dev/null || true
				log "deploy: cluster TBT filter ON - om-hudshim-early.service installed (loads before micommanager)"
			else
				rm -f /etc/systemd/system/multi-user.target.wants/om-hudshim-early.service /etc/systemd/system/om-hudshim-early.service
				log "deploy: cluster TBT filter staging FAILED - left off"
			fi
		fi
		# AIO safeguard: if ioniqapp/payload.sh's earlier remount,rw hit a transient EBUSY
		# (seen on 2023 EV6 GT), repair/confirm ioniqapp.service while / is rw here.
		_iq_svc=""
		if [ -f "$usb_root/ioniqapp/systemd/ioniqapp.service" ]; then
			_iq_svc="$usb_root/ioniqapp/systemd/ioniqapp.service"
		elif [ -f /rw_data/ioniqapp/systemd/ioniqapp.service ]; then
			_iq_svc="/rw_data/ioniqapp/systemd/ioniqapp.service"
		fi
		if [ -n "$_iq_svc" ] && [ -d /rw_data/ioniqapp/bin ]; then
			if ! cmp -s "$_iq_svc" /etc/systemd/system/ioniqapp.service 2>/dev/null || \
			   [ ! -L /etc/systemd/system/multi-user.target.wants/ioniqapp.service ]; then
				if cp "$_iq_svc" /etc/systemd/system/ioniqapp.service && \
				   chmod 644 /etc/systemd/system/ioniqapp.service && \
				   ln -sf ../ioniqapp.service /etc/systemd/system/multi-user.target.wants/ioniqapp.service; then
					chsmack -a '_' /etc/systemd/system/ioniqapp.service 2>/dev/null || true
					log "deploy: repaired/confirmed ioniqapp.service in AIO rootfs pass"
				else
					log "deploy: warning - failed repairing ioniqapp.service in AIO rootfs pass"
				fi
			fi
		fi
		sync 2>/dev/null || true
		mount -o remount,ro / 2>/dev/null || true
		systemctl daemon-reload 2>/dev/null || true
		if ! : > /rw_data/om/iap2/autostart || ! echo 0 > /rw_data/om/iap2/boot.trial; then
			log "deploy: FAILED writing autostart/boot.trial - aborting"
			exit 1
		fi
		chsmack -a '_' /rw_data/om/iap2/autostart /rw_data/om/iap2/boot.trial 2>/dev/null || true
		log "boot unit installed + autostart on (trial 0)"
	fi
	consume_marker deploy
	consume_marker deploy-all
	rm -f "$usb_root/collect" "$usb_root/collect.txt" 2>/dev/null || true
	printf 'auto-post-deploy\n' > "$usb_root/collect-keep"
	rm -f "$_dep_run"
	log "deploy done - rebooting (collect-keep armed for future inserts)"
	[ "${MARKER_RO:-0}" = "1" ] || install_popup done
	reboot_hu
	exit 0
fi

# ---- Cluster TBT filter toggles -------------------------------------------------------------
if [ -f "$usb_root/hudshim-off" ]; then
	mkdir -p /rw_data/om/iap2 /run/iap2bt
	: > /rw_data/om/iap2/nohudshim; open_smack /rw_data/om/iap2/nohudshim
	: > /run/iap2bt/hudshim.off; open_smack /run/iap2bt/hudshim.off
	mount -o remount,rw / 2>/dev/null || true
	rm -f /etc/systemd/system/multi-user.target.wants/om-hudshim-early.service /etc/systemd/system/om-hudshim-early.service
	sync 2>/dev/null || true
	mount -o remount,ro / 2>/dev/null || true
	systemctl daemon-reload 2>/dev/null || true
	consume_marker hudshim-off
	log "hudshim-off: live pass-through active + om-hudshim-early.service removed (stock micommanager from next boot, no reboot)"
	exit 0
fi

if [ -f "$usb_root/hudshim-on" ]; then
	mkdir -p /rw_data/om/iap2
	rm -f /rw_data/om/iap2/nohudshim /run/iap2bt/hudshim.off
	echo 0 > /rw_data/om/iap2/hudshim.trial
	chsmack -a '_' /rw_data/om/iap2/hudshim.trial 2>/dev/null || true
	if [ -f "$usb_root/iap2/om-hudshim-early.service" ] && [ -f /rw_data/om/iap2/libhudshim.so ]; then
		grep -q ' /usr/lib/libdlt.so.2.17.0 ' /proc/mounts 2>/dev/null && umount -l /usr/lib/libdlt.so.2.17.0 2>/dev/null || true
		mount -o remount,rw / 2>/dev/null || true
		if mkdir -p /rw_data/om/mm /etc/systemd/system/multi-user.target.wants && \
		   stage_lib /usr/lib/libdlt.so.2.17.0 /rw_data/om/mm/libdlt.real.so && \
		   stage_lib /rw_data/om/iap2/libhudshim.so /rw_data/om/mm/libhudshim.so && \
		   cp "$usb_root/iap2/om-hudshim-early.service" /etc/systemd/system/om-hudshim-early.service && \
		   ln -sf ../om-hudshim-early.service /etc/systemd/system/multi-user.target.wants/om-hudshim-early.service; then
			chmod 755 /rw_data/om/mm /rw_data/om/mm/libdlt.real.so /rw_data/om/mm/libhudshim.so
			chsmack -a '_' /rw_data/om/mm /rw_data/om/mm/libdlt.real.so /rw_data/om/mm/libhudshim.so /etc/systemd/system/om-hudshim-early.service 2>/dev/null || true
			sync 2>/dev/null || true
			mount -o remount,ro / 2>/dev/null || true
			systemctl daemon-reload 2>/dev/null || true
		else
			sync 2>/dev/null || true
			mount -o remount,ro / 2>/dev/null || true
		fi
	fi
	consume_marker hudshim-on
	log "hudshim-on: om-hudshim-early.service armed - rebooting to load before micommanager"
	reboot_hu; exit 0
fi

# ---- Rebooting mode toggles ----------------------------------------------------------------
if has_marker mode-both || has_marker mode-aa || has_marker mode-carplay; then
	if has_marker mode-both; then _wmode=both
	elif has_marker mode-aa; then _wmode=aa
	else _wmode=carplay; fi
	mkdir -p /rw_data/om/iap2
	set_wireless_mode "$_wmode" "a marker on the USB stick"
	echo 0 > /rw_data/om/iap2/boot.trial
	for _mm in mode-carplay mode-aa mode-both; do
		consume_marker "$_mm"
	done
	log "mode-$_wmode: wireless mode switched to $_wmode - rebooting"
	reboot_hu; exit 0
fi

if [ -f "$usb_root/sniff-on" ]; then
	mkdir -p /rw_data/om/iap2; : > /rw_data/om/iap2/sniff; rm -f /rw_data/om/iap2/nosniff
	consume_marker sniff-on
	log "sniff-on: 15-min UDP capture enabled for next boot - rebooting"
	reboot_hu; exit 0
fi

if [ -f "$usb_root/sniff-off" ]; then
	mkdir -p /rw_data/om/iap2; rm -f /rw_data/om/iap2/sniff; : > /rw_data/om/iap2/nosniff
	consume_marker sniff-off
	log "sniff-off: UDP capture disabled - rebooting"
	reboot_hu; exit 0
fi

if has_marker chanim-off; then
	rm -f /rw_data/om/iap2/chanim_on /rw_data/om/iap2/chanim_off
	consume_marker chanim-off
	log "chanim-off: CIM disabled (default) - rebooting"
	reboot_hu; exit 0
fi

if has_marker chanim-on; then
	mkdir -p /rw_data/om/iap2; rm -f /rw_data/om/iap2/chanim_off; : > /rw_data/om/iap2/chanim_on; open_smack /rw_data/om/iap2/chanim_on
	consume_marker chanim-on
	log "chanim-on: firmware CIM re-enabled (chanim_on) - rebooting"
	reboot_hu; exit 0
fi

if has_marker ht40-on; then
	mkdir -p /rw_data/om/iap2; rm -f /rw_data/om/iap2/vht80 /rw_data/om/iap2/no_vht; : > /rw_data/om/iap2/ht40; open_smack /rw_data/om/iap2/ht40
	consume_marker ht40-on
	log "ht40-on: 5 GHz AP pinned to 40 MHz HT40 (ch 149+153, clear of 5.8 GHz DSRC) - rebooting"
	reboot_hu; exit 0
fi

if has_marker ht40-off; then
	rm -f /rw_data/om/iap2/ht40
	consume_marker ht40-off
	log "ht40-off: cleared explicit HT40 pin - rebooting"
	reboot_hu; exit 0
fi

if has_marker vht80-on; then
	mkdir -p /rw_data/om/iap2; rm -f /rw_data/om/iap2/ht40 /rw_data/om/iap2/no_vht; : > /rw_data/om/iap2/vht80; open_smack /rw_data/om/iap2/vht80
	consume_marker vht80-on
	log "vht80-on: 5 GHz AP pinned to 80 MHz VHT80 (ch 149/80) - rebooting"
	reboot_hu; exit 0
fi

if has_marker vht80-off; then
	rm -f /rw_data/om/iap2/vht80
	consume_marker vht80-off
	log "vht80-off: cleared explicit VHT80 pin - rebooting"
	reboot_hu; exit 0
fi

if has_marker no-vht; then
	mkdir -p /rw_data/om/iap2; rm -f /rw_data/om/iap2/ht40 /rw_data/om/iap2/vht80; : > /rw_data/om/iap2/no_vht; open_smack /rw_data/om/iap2/no_vht
	consume_marker no-vht
	log "no-vht: 5 GHz AP pinned to 20 MHz single-channel (ch 149) - rebooting"
	reboot_hu; exit 0
fi

if has_marker vht-on; then
	rm -f /rw_data/om/iap2/no_vht
	consume_marker vht-on
	log "vht-on: cleared 20 MHz single-channel cap - rebooting"
	reboot_hu; exit 0
fi

if has_marker band-24; then
	mkdir -p /rw_data/om/iap2; : > /rw_data/om/iap2/band_24; open_smack /rw_data/om/iap2/band_24
	rm -f /rw_data/om/iap2/boot-ap.conf
	consume_marker band-24
	log "band-24: Wi-Fi AP pinned to 2.4 GHz (ch 6) - rebooting"
	reboot_hu; exit 0
fi

if has_marker band-5; then
	rm -f /rw_data/om/iap2/band_24 /rw_data/om/iap2/boot-ap.conf
	consume_marker band-5
	log "band-5: Wi-Fi AP restored to 5 GHz - rebooting"
	reboot_hu; exit 0
fi

if has_marker apsd-on; then
	mkdir -p /rw_data/om/iap2; : > /rw_data/om/iap2/apsd_on; open_smack /rw_data/om/iap2/apsd_on
	consume_marker apsd-on
	log "apsd-on: SoftAP WMM U-APSD restored to firmware default - rebooting"
	reboot_hu; exit 0
fi

if has_marker apsd-off; then
	rm -f /rw_data/om/iap2/apsd_on
	consume_marker apsd-off
	log "apsd-off: SoftAP WMM U-APSD disabled (default) - rebooting"
	reboot_hu; exit 0
fi

if has_marker max20037-sdp-on; then
	mkdir -p /rw_data/om/iap2; : > /rw_data/om/iap2/max20037_sdp; open_smack /rw_data/om/iap2/max20037_sdp
	consume_marker max20037-sdp-on
	log "max20037-sdp-on: enabled experimental MAX20037 SDP (0x0c) + VBUS cycle for direct-plugged USB Wi-Fi - rebooting"
	reboot_hu; exit 0
fi

if has_marker max20037-sdp-off; then
	rm -f /rw_data/om/iap2/max20037_sdp
	consume_marker max20037-sdp-off
	log "max20037-sdp-off: disabled MAX20037 SDP reconfiguration (back to stock CDP) - rebooting"
	reboot_hu; exit 0
fi

if has_marker ampdu-stock; then
	mkdir -p /rw_data/om/iap2; rm -f /rw_data/om/iap2/ampdu_lowlat; : > /rw_data/om/iap2/ampdu_stock; open_smack /rw_data/om/iap2/ampdu_stock
	consume_marker ampdu-stock
	log "ampdu-stock: Broadcom A-MPDU/TXBF restored to bulk firmware defaults (48/64, txbf=1) - rebooting"
	reboot_hu; exit 0
fi

if has_marker ampdu-lowlat; then
	mkdir -p /rw_data/om/iap2; rm -f /rw_data/om/iap2/ampdu_stock /rw_data/om/iap2/ampdu_txaggr_on; : > /rw_data/om/iap2/ampdu_lowlat; open_smack /rw_data/om/iap2/ampdu_lowlat
	consume_marker ampdu-lowlat
	log "ampdu-lowlat: Broadcom opt-in low-latency projection profile enabled (ampdu_txaggr=0, ampdu_rxaggr=1, 8/16, txbf=0) - rebooting"
	reboot_hu; exit 0
fi

if has_marker ampdu-default; then
	rm -f /rw_data/om/iap2/ampdu_lowlat /rw_data/om/iap2/ampdu_stock /rw_data/om/iap2/ampdu_txaggr_on
	consume_marker ampdu-default
	log "ampdu-default: ampdu-lowlat, ampdu-stock and ampdu-txaggr-on are off - rebooting"
	reboot_hu; exit 0
fi

if has_marker ampdu-txaggr-on; then
	mkdir -p /rw_data/om/iap2; : > /rw_data/om/iap2/ampdu_txaggr_on; open_smack /rw_data/om/iap2/ampdu_txaggr_on
	consume_marker ampdu-txaggr-on
	log "ampdu-txaggr-on: SoftAP TX A-MPDU initiator re-enabled - rebooting"
	reboot_hu; exit 0
fi

if has_marker ampdu-txaggr-off; then
	rm -f /rw_data/om/iap2/ampdu_txaggr_on
	consume_marker ampdu-txaggr-off
	log "ampdu-txaggr-off: SoftAP TX A-MPDU initiator disabled while keeping RX A-MPDU on (default) - rebooting"
	reboot_hu; exit 0
fi

if has_marker p2p-on; then
	mkdir -p /rw_data/om/iap2; : > /rw_data/om/iap2/p2p_on; open_smack /rw_data/om/iap2/p2p_on
	consume_marker p2p-on
	log "p2p-on: wpa_supplicant P2P module re-enabled - rebooting"
	reboot_hu; exit 0
fi

if has_marker p2p-off; then
	rm -f /rw_data/om/iap2/p2p_on
	consume_marker p2p-off
	log "p2p-off: wpa_supplicant P2P module disabled (default) - rebooting"
	reboot_hu; exit 0
fi

if has_marker reboot || has_marker reboot-hu; then
	consume_marker reboot
	consume_marker reboot-hu
	log "reboot marker: restarting head unit"
	reboot_hu; exit 0
fi

if [ -f "$usb_root/clear-smooth" ]; then
	rm -f /rw_data/om/iap2/smooth.conf /run/iap2bt/cpaac.smooth
	consume_marker clear-smooth
	log "clear-smooth: removed - rebooting"
	reboot_hu; exit 0
fi

if [ -f "$usb_root/clear-display" ]; then
	rm -f /rw_data/om/iap2/display.conf /rw_data/om/iap2/display_stock /run/iap2bt/cpaac.display
	consume_marker clear-display
	log "clear-display: removed display.conf/display_stock - rebooting"
	reboot_hu; exit 0
fi

if [ -f "$usb_root/set-display" ] && [ -f "$usb_root/iap2_display.conf" ]; then
	mkdir -p /rw_data/om/iap2 /run/iap2bt
	rm -f /rw_data/om/iap2/display_stock
	cp "$usb_root/iap2_display.conf" /rw_data/om/iap2/display.conf
	cp "$usb_root/iap2_display.conf" /run/iap2bt/cpaac.display
	open_smack /rw_data/om/iap2/display.conf
	open_smack /run/iap2bt/cpaac.display
	consume_marker set-display
	log "set-display: applied from stick - rebooting"
	reboot_hu; exit 0
fi

if [ -f "$usb_root/display-stock" ]; then
	mkdir -p /rw_data/om/iap2
	rm -f /rw_data/om/iap2/display.conf /run/iap2bt/cpaac.display
	: > /rw_data/om/iap2/display_stock
	open_smack /rw_data/om/iap2/display_stock
	consume_marker display-stock
	log "display-stock: opting into framework 243x91 default (display.conf removed) - rebooting"
	reboot_hu; exit 0
fi

if has_marker disable-ap; then
	rm -f /rw_data/om/iap2/autostart
	consume_marker disable-ap
	log "disable-ap: autostart removed -> rebooting to stock (home Wi-Fi + SSH)"
	reboot_hu; exit 0
fi

if has_marker enable-ap; then
	mkdir -p /rw_data/om/iap2
	: > /rw_data/om/iap2/autostart
	echo 0 > /rw_data/om/iap2/boot.trial
	[ -f /rw_data/om/iap2/hudshim.trial ] && echo 0 > /rw_data/om/iap2/hudshim.trial
	consume_marker enable-ap
	log "enable-ap: autostart set, trial reset -> rebooting to CarPlay AP"
	reboot_hu; exit 0
fi

if [ -f "$usb_root/wiredboot" ]; then
	mkdir -p /rw_data/om/iap2; : > /rw_data/om/iap2/wiredboot
	consume_marker wiredboot
	log "wiredboot: log-only shim, no AP - rebooting"
	reboot_hu; exit 0
fi

if [ -f "$usb_root/wireless" ]; then
	rm -f /rw_data/om/iap2/wiredboot
	consume_marker wireless
	log "wireless: wiredboot cleared - rebooting to AP"
	reboot_hu; exit 0
fi

[ "${_did_marker:-0}" -eq 1 ] && exit 0

# ---- Fallback: stock-mode SSH handover -----------------------------------------------------
if [ ! -f /rw_data/om/iap2/autostart ] && [ -f "$usb_root/payload.wifi.sh" ]; then
	log "no marker, autostart off - handing over to payload.wifi.sh"
	rm -rf /tmp/sinon-wifi-client 2>/dev/null
	exec /bin/sh "$usb_root/payload.wifi.sh" "$usb_root"
fi
log "no marker - nothing to do"
