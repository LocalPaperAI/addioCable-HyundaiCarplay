#!/bin/sh
# flight_collect.sh - Comprehensive omni-diagnostic snapshot collector for Gen5W_L Wireless CarPlay.
#
# Captures:
#   - Live RAM time-series telemetry (/tmp/flight_watch/telemetry.tsv) & filtered D-Bus tap (dbus-events.log)
#   - Real-time anomaly log (/rw_data/om/flight-recorder.log), last-session tmpfs backup, 3-boot history
#   - All bridge, cpaac audio/display/iAP2, NowPlaying, and libhudshim cluster TBT logs (everything is redacted by collect_logs.sh)
#   - Decoded ASCII DLT extracts via `dlt-convert -a`:
#       1) dlt-carplay-bt-wifi.txt (AppProjection, iAP2, vbtd, Wi-Fi, AppCamera, Watchdog, crashes)
#       2) dlt-micom-nav-can.txt   (MMUS CAN/IPC writes 0x4CC/0x4E8/0x63E/0x640/0x641/0x680/0x681/0x6E7/Inster)
#   - Persistent /log_data/{backtrace,ramoops,TroubleShoot,connection,BT,kernel} + dashcam text logs
#   - Deep live-state.txt: firmware, boot blame, systemd units, bind mounts, Smack labels, process maps/RSS/FDs,
#     Wi-Fi RF spectrum/chanim/counters, BlueZ paired/connected/UUID state, ALSA PCM hardware params,
#     iAp2Socket/TCP/UDP sockets, DRM/display modes, iptables, top, and full dmesg.
# Safe to run at any time (parked or right after an issue); does NOT reboot or interrupt CarPlay.
set -u
PATH=/usr/sbin:/sbin:/usr/bin:/bin:$PATH; export PATH

USB=${1:-}
[ -n "$USB" ] && [ -d "$USB" ] || exit 1

OM=/rw_data/om
R=/run/iap2bt
W=/tmp/flight_watch
BASE="$USB/flight-logs"

# Everything written to the stick goes through the same privacy filter as the bug report.
FILTER="$(dirname "$0")/collect_logs.sh"
[ -f "$FILTER" ] || FILTER="$OM/iap2/collect_logs.sh"
if [ ! -f "$FILTER" ]; then
	echo "No snapshot: scripts/collect_logs.sh (privacy filter) is missing on this stick." > "$USB/FLIGHT-SUMMARY.txt"
	exit 1
fi
redact() { sh "$FILTER" --redact-stdin; }
copy_redacted() { redact < "$1" > "$2" 2>/dev/null; }
copy_redacted_dir() {
	( cd "$1" && find . -type f ) 2>/dev/null | while IFS= read -r _f; do
		mkdir -p "$(dirname "$2/$_f")" 2>/dev/null
		copy_redacted "$1/$_f" "$2/$_f"
	done
}

mkdir -p "$BASE" 2>/dev/null

# If the stick was left plugged in across a cold boot (uptime < 25 s), refresh boot-latest/
# instead of burning numbered snap-NNN history slots on every ignition cycle.
up_int=$(cut -d. -f1 /proc/uptime 2>/dev/null || echo 999)
case "$up_int" in ''|*[!0-9]*) up_int=999 ;; esac
if [ "$up_int" -lt 25 ]; then
	OUT="$BASE/boot-latest"
	rm -rf "$OUT" 2>/dev/null
else
	# Pick next monotonic snapshot slot snap-001..snap-999 so pre-GPS 1970 clocks still sort cleanly
	last_n=$(ls -1 "$BASE" 2>/dev/null | sed -n 's/^snap-\([0-9][0-9][0-9]\).*$/\1/p' | sort | tail -n 1)
	case "$last_n" in
		''|*[!0-9]*) next_n=1 ;;
		*) next_n=$(expr "$last_n" + 1 2>/dev/null || echo 1) ;;
	esac
	slot=$(printf '%03d' "$next_n")
	ts=$(date '+%Y%m%d-%H%M%S' 2>/dev/null || echo "unknown")
	OUT="$BASE/snap-${slot}-${ts}"
fi
mkdir -p "$OUT/om" "$OUT/run" "$OUT/log_data" "$OUT/history" 2>/dev/null

# Prune snapshots older than the newest 20 so the USB stick never fills up
cnt=$(ls -1d "$BASE"/snap-* 2>/dev/null | wc -l | tr -d ' ')
case "$cnt" in ''|*[!0-9]*) cnt=0 ;; esac
if [ "$cnt" -gt 20 ]; then
	drop=$((cnt - 20))
	for old in $(ls -1d "$BASE"/snap-* 2>/dev/null | sort | head -n "$drop"); do
		rm -rf "$old" 2>/dev/null
	done
fi

# 1. Flight recorder, preserved last-session tmpfs logs, RAM telemetry/D-Bus tap, and 3-boot history
for f in flight-recorder.log iap2bt.log iap2-bridge-boot.log iap2-hudshim.log iap2-bridge-on.log iap2-bridge-status.log \
         iap2-ap.log iap2-dhcp.log iap2-wpa5.log iap2-ap-recipe.log vbt-capture.log cpaac-live.log cluster-dbus.log \
         settings-capture.log settings-capture-sys.log; do
	[ -f "$OM/$f" ] && copy_redacted "$OM/$f" "$OUT/om/$f"
done
{
	echo "=== /rw_data/om inventory (redacted PSK files) ==="
	ls -la "$OM" "$OM/iap2" "$OM/a" "$OM/b" "$OM/mm" 2>&1
	for cf in "$OM/iap2"/*.conf "$OM/iap2"/*.trial; do
		[ -f "$cf" ] || continue
		case "$cf" in *wpa5.conf*|*AP.txt*) continue ;; esac
		echo "--- $cf ---"
		sed -e 's/^\([[:space:]]*psk=\).*/\1<redacted>/' -e 's/^\([[:space:]]*passphrase=\).*/\1<redacted>/' "$cf" 2>/dev/null
	done
} 2>&1 | redact > "$OUT/om/config-inventory.txt"

if [ -d "$OM/flight-last-session" ]; then
	copy_redacted_dir "$OM/flight-last-session" "$OUT/flight-last-session"
fi
if [ -d "$OM/history" ]; then
	copy_redacted_dir "$OM/history" "$OUT/history"
fi
for f in cpaac.log cpaac-prev.log cpaac-ultra.log state cpaac.ids cpaac.pk cpaac.display cpaac.smooth cpaac.delay cpaac.margin \
         iap2-chanmon.log hud-shim.log pid apkeeper.pid dhcpd.pid flightwatch.pid; do
	[ -f "$R/$f" ] && copy_redacted "$R/$f" "$OUT/run/$f"
done
for wf in telemetry.tsv dbus-events.log; do
	[ -f "$W/$wf" ] && copy_redacted "$W/$wf" "$OUT/run/$wf"
done
ls -la "$R" /run/om_hud_own "$W" 2>&1 | redact > "$OUT/run/_inventory.txt"

# Copy text-only dashcam logs if present (never video recordings)
for dl in /rw_data/dashcam/*.log /rw_data/gen5w_dashcam/*.log /tmp/dashcam*.log /run/dashcam*.log; do
	[ -f "$dl" ] || continue
	mkdir -p "$OUT/dashcam" 2>/dev/null
	tail -c 262144 "$dl" 2>/dev/null | redact > "$OUT/dashcam/$(basename "$dl")"
done

# 2. Persistent head-unit logs across past reboots (/log_data/* - captures issues from earlier drives!)
copy_capped_dir() {
	src_dir=$1
	dst_name=$2
	max_files=$3
	max_bytes=$4
	[ -d "$src_dir" ] || return 0
	mkdir -p "$OUT/log_data/$dst_name" 2>/dev/null
	ls -la "$src_dir" 2>&1 | redact > "$OUT/log_data/$dst_name/_index.txt"
	for f in $(ls -1t "$src_dir" 2>/dev/null | head -n "$max_files"); do
		[ -f "$src_dir/$f" ] || continue
		case "$f" in *snoop*|*.pcap*|*.cfa) continue ;; esac # raw packet captures cannot be redacted
		if [ "$(wc -c < "$src_dir/$f")" -gt "$max_bytes" ]; then
			tail -c "$max_bytes" "$src_dir/$f" 2>/dev/null | sed 1d | redact > "$OUT/log_data/$dst_name/$f"
		else
			copy_redacted "$src_dir/$f" "$OUT/log_data/$dst_name/$f"
		fi
	done
}

copy_capped_dir /log_data/backtrace    backtrace    15 524288
copy_capped_dir /log_data/ramoops      ramoops      10 524288
copy_capped_dir /log_data/TroubleShoot TroubleShoot 10 524288
copy_capped_dir /log_data/connection   connection   10 524288
copy_capped_dir /log_data/BT           BT            6 1048576
copy_capped_dir /log_data/kernel       kernel        4 524288

# Decode readable ASCII DLT extracts via `dlt-convert -a` (fallback to binary grep if unavailable)
dlt_dump_one() {
	dfile=$1
	if command -v dlt-convert >/dev/null 2>&1; then
		dlt-convert -a "$dfile" 2>/dev/null
	else
		cat "$dfile" 2>/dev/null
	fi
}

{
	for dd in /log_data/dltlog /log_data/standarddlt; do
		[ -d "$dd" ] || continue
		echo "=== $dd ==="
		ls -lt "$dd" 2>&1 | head -n 15
		for df in $(ls -1t "$dd" 2>/dev/null | head -n 2); do
			[ -f "$dd/$df" ] || continue
			echo "--- CarPlay / BT / Wi-Fi / System extract from $dd/$df ---"
			dlt_dump_one "$dd/$df" | grep -aE ' APPR | IAP2 | VBT | BTUI | APPM | WIFM | CONN |AppProjection|CarPlay|AirPlay|iAP2|vbtd|wlan0|bcmdhd|wpa_supplicant|SigNum|segfault|backtrace|Watchdog|oom|AppCamera|dashcam' 2>/dev/null | tail -n 600
		done
	done
} 2>&1 | redact > "$OUT/log_data/dlt-carplay-bt-wifi.txt"

{
	for dd in /log_data/dltlog /log_data/standarddlt; do
		[ -d "$dd" ] || continue
		for df in $(ls -1t "$dd" 2>/dev/null | head -n 2); do
			[ -f "$dd/$df" ] || continue
			echo "--- Micom / Cluster TBT / HUD CAN extract from $dd/$df ---"
			dlt_dump_one "$dd/$df" | grep -aE 'MMUS.*WRITE Data|04 cc|04 e8|06 3e|06 40|06 41|06 80|06 81|06 e7|01 15|01 23|01 e7|04 9b|sendTurnData|sendCluster|PE02|AppNavi' 2>/dev/null | tail -n 450
		done
	done
} 2>&1 | redact > "$OUT/log_data/dlt-micom-nav-can.txt"

# 3. Deep live system, boot, Smack, Wi-Fi RF, BlueZ, ALSA audio, sockets, DRM, and Dashcam snapshot
proc_summary() {
	pname=$1
	pids=$(pidof "$pname" 2>/dev/null || true)
	if [ -z "$pids" ]; then
		echo "  $pname: NONE"
		return
	fi
	for p in $pids; do
		rss=$(awk '/^VmRSS:/ {print $2; f=1} END {if(!f) print 0}' "/proc/$p/status" 2>/dev/null)
		fds=$(ls -1 "/proc/$p/fd" 2>/dev/null | wc -l | tr -d ' ')
		exe=$(readlink "/proc/$p/exe" 2>/dev/null || echo "?")
		smk=$(cat "/proc/$p/attr/current" 2>/dev/null || echo "?")
		echo "  $pname: pid=$p rss=${rss}KB fds=$fds smack=$smk exe=$exe"
	done
}

{
	echo "=== FLIGHT OMNI-SNAPSHOT $(date 2>/dev/null) ==="
	echo "version: $(cat /etc/version.txt 2>/dev/null | tr '\n' ' ')"
	echo "uptime:  $(cat /proc/uptime 2>/dev/null) ($(uptime 2>/dev/null))"
	echo "uname:   $(uname -a 2>/dev/null)"
	echo "cmdline: $(cat /proc/cmdline 2>/dev/null)"
	echo "load:    $(cat /proc/loadavg 2>/dev/null)"
	for z in /sys/class/thermal/thermal_zone* /sys/class/hwmon/hwmon*; do
		[ -e "$z" ] || continue
		echo "thermal $(basename "$z"): type=$(cat "$z/type" "$z/name" 2>/dev/null | tr '\n' ' ') temp=$(cat "$z/temp" "$z/temp1_input" 2>/dev/null | tr '\n' ' ')"
	done
	for c in /sys/devices/system/cpu/cpu[0-9]*/cpufreq; do
		[ -d "$c" ] || continue
		echo "cpu $(basename "$(dirname "$c")"): cur=$(cat "$c/scaling_cur_freq" 2>/dev/null) gov=$(cat "$c/scaling_governor" 2>/dev/null)"
	done
	echo ""

	echo "=== MEMORY, STORAGE & ACTIVE BIND MOUNTS ==="
	free 2>&1
	df -h / /app /rw_data /log_data /tmp /run 2>&1
	echo "-- Relevant mounts (/app, /usr/lib, /rw_data, /tmp, usb) --"
	grep -E '/app|/usr/lib|/rw_data|/tmp/vbtd|/media/|/run/media' /proc/mounts 2>/dev/null
	echo "-- Smack labels --"
	chsmack /rw_data/om /rw_data/om/iap2/* /rw_data/om/mm/* /run/iap2bt /run/iap2bt/* /run/om_hud_own 2>/dev/null
	echo ""

	echo "=== BOOT TIMING & SYSTEMD SERVICES ==="
	command -v systemd-analyze >/dev/null 2>&1 && {
		systemd-analyze time 2>&1
		systemd-analyze blame 2>&1 | head -n 30
	}
	echo "-- Failed units --"
	systemctl --failed --no-legend 2>&1
	echo "-- Core service statuses --"
	systemctl status om-hudshim-early.service om-iap2-boot.service dbus-com.lge.car.micom.service ApplicationLauncher.service vbtd.service dashcam.service 2>&1 | head -n 140
	echo ""

	echo "=== KEY PROCESSES & SHIM MEMORY MAPS ==="
	for p in AppProjection iap2bt vbtd vbtd-51 micommanager_userspace wpa_supplicant dhcpd dashcam AppCamera AppNavi BluetoothHMI ApplicationManager; do
		proc_summary "$p"
	done
	echo "  flight_watch pidfile: $(cat "$R/flightwatch.pid" 2>/dev/null || echo none)  dbusmon pidfile: $(cat "$R/flightwatch-dbus.pid" 2>/dev/null || echo none)"
	ap_p=$(pidof AppProjection 2>/dev/null | awk '{print $1}')
	if [ -n "$ap_p" ] && [ -r "/proc/$ap_p/maps" ]; then
		echo "-- AppProjection shim maps (pid $ap_p) --"
		grep -E 'CarPlay|AirPlay|cpaac' "/proc/$ap_p/maps" 2>/dev/null
	fi
	mm_p=$(pidof micommanager_userspace 2>/dev/null | awk '{print $1}')
	if [ -n "$mm_p" ] && [ -r "/proc/$mm_p/maps" ]; then
		echo "-- micommanager_userspace libdlt/hudshim maps (pid $mm_p) --"
		grep -E 'libdlt|hudshim' "/proc/$mm_p/maps" 2>/dev/null
	fi
	echo ""

	echo "=== WI-FI, BROADCOM RF SPECTRUM & FIREWALL ==="
	_wctrl=/var/run/wpa_supplicant
	[ -e "$_wctrl/wlan0" ] || { [ -d "$R/usb-wpa" ] && _wctrl="$R/usb-wpa"; }
	wpa_cli -p "$_wctrl" -i wlan0 status 2>&1
	wpa_cli -p "$_wctrl" -i wlan0 all_sta 2>&1
	iw dev wlan0 info 2>&1
	iw dev wlan0 station dump 2>&1
	command -v wl >/dev/null 2>&1 && {
		echo "-- wl status / rate / rssi / assoclist / chanim_stats / counters --"
		wl -i wlan0 status 2>&1
		wl -i wlan0 rate 2>&1
		wl -i wlan0 rssi 2>&1
		wl -i wlan0 assoclist 2>&1
		wl -i wlan0 chanim_stats 2>&1
		wl -i wlan0 counters 2>&1 | head -n 35
	}
	for wb in "$OM/b/iap2bt" "$OM/iap2/b/iap2bt" "$OM/iap2/iap2bt"; do
		if [ -x "$wb" ]; then
			"$wb" wlcmd wlan0 chanspec 2>&1
			"$wb" wlcmd wlan0 chanim_mode 2>&1
			"$wb" wlcmd wlan0 interference 2>&1
			break
		fi
	done
	ip addr show dev wlan0 2>&1
	ip -6 neigh show dev wlan0 2>&1
	cat /proc/net/dev 2>&1
	echo "-- iptables / ip6tables INPUT --"
	iptables -L INPUT -v -n 2>&1 | head -n 30
	ip6tables -L INPUT -v -n 2>&1 | head -n 30
	echo ""

	echo "=== BLUETOOTH & BLUEZ D-BUS OBJECTS ==="
	[ -f /etc/carplay.conf ] && { echo "-- /etc/carplay.conf --"; cat /etc/carplay.conf 2>/dev/null; }
	command -v dbus-send >/dev/null 2>&1 && {
		echo "-- org.bluez ManagedObjects (Adapter/Device/SerialPort summary) --"
		dbus-send --system --dest=org.bluez --print-reply / org.freedesktop.DBus.ObjectManager.GetManagedObjects 2>&1 | \
			grep -E 'object path|org\.bluez\.(Adapter1|Device1|SerialPort|Profile)|"(Name|Alias|Paired|Connected|Trusted|Powered|Discoverable|UUIDs)"|string "[0-9a-fA-F]{8}-' | head -n 160
	}
	echo ""

	echo "=== AIRPLAY SOCKETS, NOWPLAYING PROXY & ALSA AUDIO HARDWARE ==="
	echo "-- TCP :7000 / :7099 / all active --"
	for tf in /proc/net/tcp /proc/net/tcp6; do
		echo "[$tf]"
		awk 'NR>1 { print "  " $2 " <-> " $3 " st=" $4 " q=" $5 }' "$tf" 2>/dev/null | head -n 40
	done
	echo "-- UDP sockets --"
	for uf in /proc/net/udp /proc/net/udp6; do
		echo "[$uf]"
		awk 'NR>1 { print "  " $2 " <-> " $3 " st=" $4 " drops=" $13 }' "$uf" 2>/dev/null | head -n 40
	done
	echo "-- NowPlaying UNIX sockets & AlbumArt cache --"
	ls -la /tmp/iAp2Socket* /app/data/AppProjection/CP-AlbumArt 2>&1
	grep -i 'iAp2' /proc/net/unix 2>/dev/null
	echo "-- ALSA cards & PCM streams --"
	cat /proc/asound/cards /proc/asound/pcm 2>&1
	for sub in /proc/asound/card*/pcm*/sub*; do
		[ -r "$sub/status" ] || continue
		st_head=$(head -n 1 "$sub/status" 2>/dev/null)
		case "$st_head" in
			closed*) ;;
			*)
				echo "[$sub]"
				cat "$sub/status" 2>/dev/null | sed 's/^/  status: /'
				cat "$sub/hw_params" 2>/dev/null | sed 's/^/  hw: /'
				;;
		esac
	done
	echo ""

	echo "=== DISPLAY / DRM / SCREEN OVERRIDE ==="
	for st in /sys/class/drm/*/status; do [ -f "$st" ] && echo "  $st: $(cat "$st" 2>/dev/null)"; done
	for md in /sys/class/drm/*/modes; do [ -f "$md" ] && echo "  $md: $(head -n 3 "$md" 2>/dev/null | tr '\n' ' ')"; done
	grep -a 'screenDisplay' "$R/cpaac.log" 2>/dev/null | tail -n 5
	echo ""

	echo "=== DMESG (Wi-Fi / USB / Smack / OOM / CRASH) ==="
	dmesg 2>/dev/null | grep -iE 'WLC_E_|ch_switch|deauth|disassoc|softap|start_ap|bcmdhd|segfault|oom|killed|backtrace|gpuHang|xhci|usb|Smack' | tail -n 140
	echo ""

	echo "=== TOP ==="
	top -bn1 2>/dev/null | head -n 45
} 2>&1 | redact > "$OUT/live-state.txt"
dmesg 2>/dev/null | redact > "$OUT/dmesg-full.txt"

# 4. Update top-level FLIGHT-SUMMARY.txt on the USB stick for instant reading on Mac
{
	echo "addioCable Omni-Logger Summary"
	echo "=============================="
	echo "Latest snapshot : flight-logs/$(basename "$OUT")"
	echo "Captured at     : $(date 2>/dev/null) (uptime $(cut -d' ' -f1 /proc/uptime 2>/dev/null)s)"
	echo "Firmware        : $(cat /etc/version.txt 2>/dev/null | tr '\n' ' ')"
	fw_pid=$(cat "$R/flightwatch.pid" 2>/dev/null)
	db_pid=$(cat "$R/flightwatch-dbus.pid" 2>/dev/null)
	t_rows=$(wc -l < "$W/telemetry.tsv" 2>/dev/null | tr -d ' ')
	if [ -n "$fw_pid" ] && kill -0 "$fw_pid" 2>/dev/null; then
		echo "Live watcher    : RUNNING (pid $fw_pid, dbus-tap=${db_pid:-none}, telemetry_rows=${t_rows:-0})"
	else
		echo "Live watcher    : NOT RUNNING"
	fi
	mm_p=$(pidof micommanager_userspace 2>/dev/null | awk '{print $1}')
	hs_loaded="off"
	[ -n "$mm_p" ] && grep -q 'libdlt.real.so' "/proc/$mm_p/maps" 2>/dev/null && hs_loaded="ACTIVE (pid $mm_p)"
	hs_last=$(tail -n 1 "$R/hud-shim.log" 2>/dev/null)
	echo "Cluster hudshim : $hs_loaded${hs_last:+ | $hs_last}"
	echo "AppProjection   : $(pidof AppProjection 2>/dev/null || echo NONE)"
	echo "iap2bt          : $(cat "$R/pid" 2>/dev/null || echo NONE) | state: $(grep -v '^tap_event' "$R/state" 2>/dev/null | tail -n 1)"
	echo "Dashcam         : $(pidof dashcam 2>/dev/null || echo none)"
	_wctrl=/var/run/wpa_supplicant
	[ -e "$_wctrl/wlan0" ] || { [ -d "$R/usb-wpa" ] && _wctrl="$R/usb-wpa"; }
	echo "Wi-Fi AP        : $(wpa_cli -p "$_wctrl" -i wlan0 status 2>/dev/null | grep -E '^(wpa_state|freq|ssid)=' | tr '\n' ' ')"
	echo "iPhone RF       : $(iw dev wlan0 station dump 2>/dev/null | grep -E 'Station|signal:|tx bitrate:' | tr '\n' ' ')"
	_ah=$(grep 'glitches +' "$R/cpaac.log" 2>/dev/null | tail -n 1)
	echo "Audio health    : ${_ah:-(no audio session yet)}"
	echo "Crash dumps     : $(ls -1 /log_data/backtrace 2>/dev/null | wc -l | tr -d ' ') file(s) in /log_data/backtrace"
	if [ -d /log_data/backtrace ] && [ -n "$(ls -A /log_data/backtrace 2>/dev/null)" ]; then
		ls -lt /log_data/backtrace 2>/dev/null | head -n 6 | sed 's/^/  /'
	fi
	echo ""
	if [ -s "$W/telemetry.tsv" ]; then
		echo "Latest Telemetry (9 s intervals):"
		head -n 1 "$W/telemetry.tsv" 2>/dev/null | sed 's/^/  /'
		tail -n +2 "$W/telemetry.tsv" 2>/dev/null | tail -n 8 | sed 's/^/  /'
		echo ""
	fi
	echo "Recent Flight Recorder Events (/rw_data/om/flight-recorder.log):"
	if [ -s "$OM/flight-recorder.log" ]; then
		grep 'EVENT=' "$OM/flight-recorder.log" 2>/dev/null | tail -n 30 | sed 's/^/  /'
	else
		echo "  (none recorded yet - watcher starts recording from this insert onward)"
	fi
	echo ""
	echo "Saved boot history slots (/rw_data/om/history):"
	ls -la "$OM/history" 2>/dev/null | sed 's/^/  /' || echo "  (none yet)"
} 2>&1 | redact > "$USB/FLIGHT-SUMMARY.txt"

sync 2>/dev/null || true
for _fsb in "$OM/b/iap2vs" "$OM/iap2/iap2vs" "$OM/b/iap2bt" "$OM/iap2/iap2bt"; do
	if [ -x "$_fsb" ]; then
		"$_fsb" fsync "$USB/FLIGHT-SUMMARY.txt" "$OUT/live-state.txt" "$OUT/dmesg-full.txt" "$OUT" "$BASE" "$USB" >/dev/null 2>&1 && break
	fi
done
for _ff in "$USB/FLIGHT-SUMMARY.txt" "$OUT/live-state.txt" "$OUT/dmesg-full.txt"; do
	[ -f "$_ff" ] && dd if=/dev/null of="$_ff" conv=notrunc,fsync >/dev/null 2>&1 || true
done
sync 2>/dev/null || true
echo "$OUT"
