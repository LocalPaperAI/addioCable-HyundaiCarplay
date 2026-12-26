#!/bin/sh
# flight_watch.sh - Low-wear omni-telemetry blackbox recorder for Wireless CarPlay on Gen5W_L.
#
# Runs entirely in RAM (/tmp/flight_watch) with ZERO /rw_data writes while idle/healthy:
#   1. Continuous 9 s time-series telemetry (/tmp/flight_watch/telemetry.tsv, 4000-line RAM ring,
#      live-streamed to <usb>/FLIGHT-TELEMETRY.tsv when a flight-box stick is plugged in):
#      CPU load/MHz/temp, MemAvailable, AppProjection/iap2bt/vbtd/micom/dashcam PID/RSS/FDs,
#      Wi-Fi freq/RSSI/TX-RX bitrates/retries/fails/inactive_ms/wlan0 drops, TCP:7000 & UDP RTP
#      socket counts, cpaac exact-frame reads & audio glitches, NowPlaying updates, and TBT
#      om_hud_own + libhudshim dropped/passed frame counters.
#   2. Passive filtered D-Bus tap in RAM (/tmp/flight_watch/dbus-events.log, 512 KB cap):
#      com.lge.car.micom, ApplicationManager/AppCamera (reverse camera preemption), and vbtd/BlueZ.
#      One line a minute with the busiest processes goes to /tmp/flight_watch/cpu-top.log.
#   3. Real-time forensic snapshots on every anomaly or transition -> /rw_data/om/flight-recorder.log
#      (1 MB ring), /rw_data/om/flight-last-session/ (survives power-off), and <usb>/FLIGHT-LIVE.log.
set -u
PATH=/usr/sbin:/sbin:/usr/bin:/bin:$PATH; export PATH

OM=/rw_data/om
R=/run/iap2bt
W=/tmp/flight_watch
FLOG=$OM/flight-recorder.log
LASTD=$OM/flight-last-session
PIDF=$R/flightwatch.pid
DBUS_PIDF=$R/flightwatch-dbus.pid
DBUS_LOG=$W/dbus-events.log
TELEM=$W/telemetry.tsv
CPU_LOG=$W/cpu-top.log
PROC=/proc
wpa_ctrl_dir() {
	if [ -e /var/run/wpa_supplicant/wlan0 ]; then
		echo /var/run/wpa_supplicant
	elif [ -d "$R/usb-wpa" ]; then
		echo "$R/usb-wpa"
	else
		echo /var/run/wpa_supplicant
	fi
}

mkdir -p "$OM" "$R" "$W" 2>/dev/null

# Stop any previous watcher (and its dbus-monitor child) cleanly
if [ -f "$PIDF" ]; then
	oldp=$(cat "$PIDF" 2>/dev/null)
	if [ -n "$oldp" ] && [ "$oldp" != "$$" ] && kill -0 "$oldp" 2>/dev/null; then
		kill "$oldp" 2>/dev/null || true
		sleep 1
	fi
fi
if [ -f "$DBUS_PIDF" ]; then
	olddb=$(cat "$DBUS_PIDF" 2>/dev/null)
	[ -n "$olddb" ] && kill "$olddb" 2>/dev/null || true
	rm -f "$DBUS_PIDF"
fi

cleanup() {
	trap - INT TERM EXIT
	if [ -f "$DBUS_PIDF" ]; then
		dbp=$(cat "$DBUS_PIDF" 2>/dev/null)
		[ -n "$dbp" ] && kill "$dbp" 2>/dev/null || true
		rm -f "$DBUS_PIDF"
	fi
	exit 0
}
trap cleanup INT TERM EXIT

echo $$ > "$PIDF"
chmod 644 "$PIDF" 2>/dev/null
chsmack -a '*' "$PIDF" 2>/dev/null || true

usb_mounts() {
	awk '$2 ~ "^/media/usb" || $2 ~ "^/run/media" || $2 ~ "^/mnt/usb" { print $2 }' /proc/mounts 2>/dev/null
}

# Broadcom bcmdhd SoftAP returns -23 (BCME_UNSUPPORTED) on `iw dev wlan0 station dump` (#61).
is_bcmdhd_ap() {
	[ ! -d "$R/usb-wpa" ] && [ ! -f "$R/usb.active" ] && [ -d /sys/module/bcmdhd ]
}

count_est_tcp() {
	# NB: never use `awk -v` (BusyBox 1.23.2 awk aborts with SIGABRT on -v).
	# Pure in-shell /proc/net/tcp{,6} parse: 0 child forks per poll (#61).
	_hex_port=$1
	_cnt=0
	for _tf in /proc/net/tcp /proc/net/tcp6; do
		[ -r "$_tf" ] || continue
		while read -r _sl _loc _rem _st _rest; do
			[ "$_st" = "01" ] || continue
			case "$_loc" in
				*":$_hex_port") ;;
				*) continue ;;
			esac
			case "$_rem" in
				0100007F:*|0100007f:*|00000000000000000000000001000000:*) continue ;;
			esac
			_cnt=$((_cnt + 1))
		done < "$_tf"
	done
	echo "$_cnt"
}

is_proj_streaming() {
	[ -f "$R/aa.active" ] && return 0
	[ "${cur_tcp:-0}" -gt 0 ] && return 0
	[ "${cur_aa_tcp:-0}" -gt 0 ] && return 0
	return 1
}

wl_bin() {
	for b in "$OM/b/iap2bt" "$OM/iap2/b/iap2bt" "$OM/iap2/iap2bt"; do
		[ -x "$b" ] && { echo "$b"; return 0; }
	done
	return 1
}

wl_q() {
	if [ -x /usr/sbin/wl ]; then
		/usr/sbin/wl -i wlan0 "$@" 2>&1 | tr '\n' ' ' | sed 's/[[:space:]]*$//'
		return 0
	fi
	wb=$(wl_bin) || return 0
	"$wb" wlcmd wlan0 "$@" 2>&1 | sed -n "s/.*reply='\([^']*\)'.*/\1/p" | tr '\n' ' '
}

proc_rss_kb() {
	[ -n "${1:-}" ] && [ -r "/proc/$1/status" ] || { echo 0; return; }
	awk '/^VmRSS:/ { print $2; found=1 } END { if (!found) print 0 }' "/proc/$1/status" 2>/dev/null
}

proc_fds() {
	[ -n "${1:-}" ] && [ -d "/proc/$1/fd" ] || { echo 0; return; }
	ls -1 "/proc/$1/fd" 2>/dev/null | wc -l | tr -d ' '
}

cpu_temp_c() {
	for tf in /sys/class/thermal/thermal_zone*/temp /sys/class/hwmon/hwmon*/temp1_input; do
		[ -r "$tf" ] || continue
		v=$(cat "$tf" 2>/dev/null)
		case "$v" in
			''|*[!0-9-]*) continue ;;
			*) echo $((v / 1000)); return ;;
		esac
	done
	echo "-"
}

cpu_mhz() {
	if [ -r /sys/devices/system/cpu/cpu0/cpufreq/scaling_cur_freq ]; then
		f=$(cat /sys/devices/system/cpu/cpu0/cpufreq/scaling_cur_freq 2>/dev/null)
		case "$f" in ''|*[!0-9]*) ;; *) echo $((f / 1000)); return ;; esac
	fi
	awk '/^cpu MHz/ { printf "%.0f\n", $4; exit }' /proc/cpuinfo 2>/dev/null || echo "-"
}

start_dbus_tap() {
	command -v dbus-monitor >/dev/null 2>&1 || return 0
	if [ -f "$DBUS_PIDF" ]; then
		dbp=$(cat "$DBUS_PIDF" 2>/dev/null)
		[ -n "$dbp" ] && kill -0 "$dbp" 2>/dev/null && return 0
	fi
	(
		sh -c 'echo $$ > "$1"; exec dbus-monitor --system \
			"interface='\''com.lge.car.micom.ihu'\''" \
			"interface='\''com.lge.car.micom.sys'\''" \
			"interface='\''com.lge.car.appmgr'\''" \
			"interface='\''com.lge.avn.appmanager.info'\''" \
			"sender='\''com.lge.car.appmgr'\''" \
			"path_namespace='\''/org/bluez'\''" \
			"interface='\''com.lge.bluetooth.service'\''"' _ "$DBUS_PIDF" 2>/dev/null | \
		while IFS= read -r line; do
			case "$line" in
				*"member=NotifySpeedValueEvent"*|*"member=NotifyETCPeriodicAVNStatusEvent"*) continue ;;
				"method "*|"signal "*|"error "*|*SerialPort*|*ConnectSPP*|*DisconnectSPP*|*AppCamera*|*AppProjection*|*Gear*|*RVC*|*Camera*)
					read -r up _ < /proc/uptime
					printf '[up %s] %s\n' "$up" "$line" >> "$DBUS_LOG"
					;;
			esac
		done
	) < /dev/null > /dev/null 2>&1 &
}

trim_ram_logs() {
	if [ -f "$DBUS_LOG" ]; then
		dsz=$(wc -c < "$DBUS_LOG" 2>/dev/null || echo 0)
		case "$dsz" in ''|*[!0-9]*) dsz=0 ;; esac
		if [ "$dsz" -gt 524288 ]; then
			tail -c 393216 "$DBUS_LOG" > "$DBUS_LOG.tmp" 2>/dev/null && mv -f "$DBUS_LOG.tmp" "$DBUS_LOG" 2>/dev/null
		fi
	fi
	if [ -f "$CPU_LOG" ] && [ "$(wc -c < "$CPU_LOG" 2>/dev/null || echo 0)" -gt 131072 ]; then
		tail -c 98304 "$CPU_LOG" > "$CPU_LOG.tmp" 2>/dev/null && mv -f "$CPU_LOG.tmp" "$CPU_LOG" 2>/dev/null
	fi
	if [ -f "$TELEM" ]; then
		tsz=$(wc -l < "$TELEM" 2>/dev/null || echo 0)
		case "$tsz" in ''|*[!0-9]*) tsz=0 ;; esac
		if [ "$tsz" -gt 4000 ]; then
			{ head -n 1 "$TELEM"; tail -n 3000 "$TELEM"; } > "$TELEM.tmp" 2>/dev/null && mv -f "$TELEM.tmp" "$TELEM" 2>/dev/null
		fi
	fi
}

# Which processes used the CPU since the last call: one line in $CPU_LOG, percent of ONE core each.
# Two small reads of /proc and one awk; nothing goes to flash from here. `cat` and not awk opens the
# stat files, because BusyBox awk stops at a process that has just ended.
cpu_sample() {
	{
		echo "T $(cut -d' ' -f1 "$PROC/uptime" 2>/dev/null)"
		grep '^cpu' "$PROC/stat" 2>/dev/null
		cat "$PROC"/[0-9]*/stat 2>/dev/null
	} | awk '
		$1 == "T" { print; next }
		/^cpu[0-9]/ { cores++; next }
		$1 == "cpu" { for (i = 2; i <= 9; i++) all += $i; print "C", $5 + $6, all; next }
		{ # pid (name, may hold spaces) state ppid ... utime stime ... starttime
			name = $0; sub(/^[0-9]+ \(/, "", name); sub(/\) [A-Za-z] .*$/, "", name); gsub(/[ \t]/, "_", name)
			rest = $0; sub(/^.*\) /, "", rest); split(rest, f, " ")
			print "P", $1 "/" f[20], f[12] + f[13], name
		}
		END { print "N", cores + 0 }' > "$W/cpu.new" 2>/dev/null
	if [ -s "$W/cpu.old" ]; then
		cat "$W/cpu.old" "$W/cpu.new" | awk '
			$1 == "T" { half++; t[half] = $2 }
			$1 == "C" { idle[half] = $2; all[half] = $3 }
			$1 == "N" { cores = $2 }
			$1 == "P" && half == 1 { was[$2] = $3 }
			$1 == "P" && half == 2 && $3 - was[$2] > 0 { use[$4] += $3 - was[$2] }
			END {
				dt = t[2] - t[1]; da = all[2] - all[1]
				if (dt < 2 || da <= 0) exit
				line = sprintf("[up %.0f] %.0f s: CPU %.0f%% of %d cores busy, percent of one core:", t[2], dt, 100 - 100 * (idle[2] - idle[1]) / da, cores)
				for (k = 0; k < 8; k++) {
					top = ""
					for (n in use) if (top == "" || use[n] > use[top]) top = n
					if (top == "" || use[top] / dt < 1) break
					line = line sprintf(" %s %.0f", top, use[top] / dt)
					delete use[top]
				}
				print line
			}' >> "$CPU_LOG" 2>/dev/null
	fi
	mv -f "$W/cpu.new" "$W/cpu.old" 2>/dev/null
}

trim_flog() {
	[ -f "$FLOG" ] || return 0
	sz=$(wc -c < "$FLOG" 2>/dev/null || echo 0)
	case "$sz" in ''|*[!0-9]*) sz=0 ;; esac
	if [ "$sz" -gt 1048576 ]; then
		tail -c 786432 "$FLOG" > "$FLOG.tmp" 2>/dev/null && mv -f "$FLOG.tmp" "$FLOG" 2>/dev/null
		chsmack -a '*' "$FLOG" 2>/dev/null || true
	fi
}

save_session_logs() {
	mkdir -p "$LASTD" 2>/dev/null
	for src in "$R/cpaac.log" "$R/hud-shim.log" "$R/state" "$R/cpaac.display" "$R/cpaac.ids" \
	           "$OM/iap2bt.log" "$OM/iap2-ap.log" "$OM/iap2-bridge-boot.log" "$OM/iap2-hudshim.log" \
	           "$TELEM" "$DBUS_LOG" "$CPU_LOG"; do
		[ -f "$src" ] && cp -f "$src" "$LASTD/$(basename "$src")" 2>/dev/null
	done
	date '+%Y-%m-%d %H:%M:%S' > "$LASTD/saved_at.txt" 2>/dev/null
	cut -d' ' -f1 /proc/uptime >> "$LASTD/saved_at.txt" 2>/dev/null
	chsmack -a '*' "$LASTD" "$LASTD"/* 2>/dev/null || true
}

TELEM_HDR="ts	up_s	load1	cpu_mhz	temp_c	mem_avail_kb	ap_pid	ap_rss_kb	ap_fds	iap2bt_pid	iap2bt_rss_kb	dash_pid	dash_rss_kb	freq	rssi_dbm	tx_mbps	rx_mbps	tx_retries	tx_fail	inact_ms	wlan_rx_drop	wlan_tx_drop	tcp7000	udp_rtp	glitches	hud_own	hud_drops	state"
if [ ! -s "$TELEM" ]; then
	printf '%s\n' "$TELEM_HDR" > "$TELEM" 2>/dev/null
fi

append_telemetry_row() {
	now_ts=$(date '+%Y-%m-%dT%H:%M:%S' 2>/dev/null || echo "-")
	up_s=$(cut -d' ' -f1 /proc/uptime 2>/dev/null || echo 0)
	load1=$(awk '{print $1}' /proc/loadavg 2>/dev/null || echo "-")
	mhz=$(cpu_mhz)
	t_c=$(cpu_temp_c)
	mem_av=$(awk '/^MemAvailable:/ {print $2; f=1} END {if(!f) print 0}' /proc/meminfo 2>/dev/null)
	[ "${mem_av:-0}" -eq 0 ] && mem_av=$(awk '/^MemFree:/ {f=$2} /^Cached:/ {c=$2} END {print f+c+0}' /proc/meminfo 2>/dev/null)

	ap_r=$(proc_rss_kb "$ap_pid")
	ap_fd=$(proc_fds "$ap_pid")
	bt_r=$(proc_rss_kb "$bt_pid")
	dc_p=$(pidof dashcam 2>/dev/null | awk '{print $1}')
	dc_r=$(proc_rss_kb "$dc_p")

	rssi=$(printf '%s\n' "$sdump" | awk '/^[[:space:]]*signal:/ {print $2; exit}')
	tx_b=$(printf '%s\n' "$sdump" | awk '/^[[:space:]]*tx bitrate:/ {print $3; exit}')
	rx_b=$(printf '%s\n' "$sdump" | awk '/^[[:space:]]*rx bitrate:/ {print $3; exit}')
	tx_ret=$(printf '%s\n' "$sdump" | awk '/^[[:space:]]*tx retries:/ {print $3; exit}')
	tx_fl=$(printf '%s\n' "$sdump" | awk '/^[[:space:]]*tx failed:/ {print $3; exit}')
	inact=$(printf '%s\n' "$sdump" | awk '/^[[:space:]]*inactive time:/ {print $3; exit}')
	w_rxd=$(awk '/wlan0:/ {sub(/.*wlan0:/, ""); print $4; f=1} END {if(!f) print 0}' /proc/net/dev 2>/dev/null)
	w_txd=$(awk '/wlan0:/ {sub(/.*wlan0:/, ""); print $12; f=1} END {if(!f) print 0}' /proc/net/dev 2>/dev/null)

	udp_cnt=$(awk 'NR>1 {c++} END {print c+0}' /proc/net/udp /proc/net/udp6 2>/dev/null)
	gl_tot=$(grep 'glitches +' "$R/cpaac.log" 2>/dev/null | tail -n 1 | sed -n 's/.*(\([0-9][0-9]*\) session).*/\1/p')
	h_own=0; [ -f /run/om_hud_own ] && h_own=1
	h_drp=$(sed -n 's/.*] \([0-9][0-9]*\) nav write(s) left out.*/\1/p' "$R/hud-shim.log" 2>/dev/null | tail -n 1)
	[ -n "$h_drp" ] || h_drp=$(grep -c 'left out ' "$R/hud-shim.log" 2>/dev/null || true)
	st_short=$(printf '%s' "${cur_state:-none}" | tr '\t ' '__')

	row=$(printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s' \
		"$now_ts" "$up_s" "${load1:--}" "${mhz:--}" "${t_c:--}" "${mem_av:-0}" \
		"${ap_pid:-0}" "${ap_r:-0}" "${ap_fd:-0}" "${bt_pid:-0}" "${bt_r:-0}" "${dc_p:-0}" "${dc_r:-0}" \
		"${freq:-0}" "${rssi:--}" "${tx_b:-0}" "${rx_b:-0}" "${tx_ret:-0}" "${tx_fl:-0}" "${inact:-0}" \
		"${w_rxd:-0}" "${w_txd:-0}" "${cur_tcp:-0}" "${udp_cnt:-0}" "${gl_tot:-0}" "$h_own" "${h_drp:-0}" "$st_short")

	printf '%s\n' "$row" >> "$TELEM" 2>/dev/null

	for m in $(usb_mounts); do
		if [ -f "$m/flight-box" ]; then
			if [ ! -s "$m/FLIGHT-TELEMETRY.tsv" ]; then
				mount -o remount,rw "$m" 2>/dev/null || true
				printf '%s\n' "$TELEM_HDR" > "$m/FLIGHT-TELEMETRY.tsv" 2>/dev/null
			fi
			printf '%s\n' "$row" >> "$m/FLIGHT-TELEMETRY.tsv" 2>/dev/null
		fi
	done
}

record_event() {
	tag=$1
	msg=$2
	now=$(date '+%Y-%m-%d %H:%M:%S' 2>/dev/null)
	up=$(cut -d' ' -f1 /proc/uptime 2>/dev/null)
	tmp="$W/event.$$"
	{
		echo ""
		echo "================================================================================"
		echo "[$now | up ${up}s] EVENT=$tag | $msg"
		echo "================================================================================"
		echo "-- processes, CPU, thermal & memory --"
		echo "  loadavg: $(cat /proc/loadavg 2>/dev/null)  cpu_mhz: $(cpu_mhz)  temp_c: $(cpu_temp_c)"
		_app=$(pidof AppProjection 2>/dev/null | awk '{print $1}')
		_btp=$(cat "$R/pid" 2>/dev/null)
		_vbp=$(pidof vbtd vbtd-51 2>/dev/null | awk '{print $1}')
		_mmp=$(pidof micommanager_userspace 2>/dev/null | awk '{print $1}')
		_dcp=$(pidof dashcam 2>/dev/null | awk '{print $1}')
		_cam=$(pidof AppCamera 2>/dev/null | awk '{print $1}')
		echo "  AppProjection: ${_app:-NONE} (rss=$(proc_rss_kb "$_app")KB fds=$(proc_fds "$_app"))  iap2bt: ${_btp:-none} (alive=$(kill -0 "${_btp:-0}" 2>/dev/null && echo yes || echo NO) rss=$(proc_rss_kb "$_btp")KB)"
		echo "  vbtd: ${_vbp:-NONE}  micommanager: ${_mmp:-NONE} (hudshim=$([ -n "$_mmp" ] && grep -q 'libdlt.real.so' "/proc/$_mmp/maps" 2>/dev/null && echo ON || echo off))  dashcam: ${_dcp:-none} (rss=$(proc_rss_kb "$_dcp")KB)  AppCamera: ${_cam:-none}"
		tail -n 3 "$CPU_LOG" 2>/dev/null | sed 's/^/  /'
		free 2>/dev/null | sed 's/^/  /'
		echo "-- Wi-Fi (wlan0) & RF --"
		wpa_cli -p "$(wpa_ctrl_dir)" -i wlan0 status 2>/dev/null | grep -E '^(wpa_state|freq|ssid|bssid|ip_address)=' | tr '\n' ' '; echo ""
		if ! is_proj_streaming; then
			echo "  chanspec=$(wl_q chanspec) chanim_mode=$(wl_q chanim_mode) mpc=$(wl_q mpc) wme_apsd=$(wl_q wme_apsd) scansuppress=$(wl_q scansuppress)"
			command -v wl >/dev/null 2>&1 && wl -i wlan0 chanim_stats 2>/dev/null | head -n 5 | sed 's/^/  /'
		else
			echo "  (live wl RF ioctls skipped while projection stream is active)"
		fi
		ip addr show dev wlan0 2>/dev/null | sed 's/^/  /'
		if ! is_bcmdhd_ap && ! is_proj_streaming; then
			iw dev wlan0 station dump 2>/dev/null | grep -E 'Station|signal:|signal avg:|tx bitrate:|rx bitrate:|tx retries:|tx failed:|rx drop|connected time:|inactive time:' | sed 's/^/  /'
		fi
		echo "-- Projection sockets (:7000 AirPlay + :5288 AA TCP + ALSA PCM state) --"
		for tf in /proc/net/tcp /proc/net/tcp6; do
			awk 'NR>1 && ($2 ~ /:(1B58|14A8)$/ || $3 ~ /:(1B58|14A8)$/) { print "  " $2 " <-> " $3 " st=" $4 " tx_rx_q=" $5 }' "$tf" 2>/dev/null
		done
		for as in /proc/asound/card*/pcm*p/sub0/status; do
			[ -r "$as" ] || continue
			st_line=$(head -n 4 "$as" 2>/dev/null | tr '\n' ' ')
			case "$st_line" in *RUNNING*|*XRUN*|*DRAINING*) echo "  $as: $st_line" ;; esac
		done
		echo "-- Cluster / HUD TBT & libhudshim --"
		echo "  om_hud_own=$([ -f /run/om_hud_own ] && echo ACTIVE || echo idle)  hudshim.off=$([ -f "$R/hudshim.off" ] && echo SET || echo clear)"
		tail -n 6 "$R/hud-shim.log" 2>/dev/null | sed 's/^/  /'
		grep 'hud:' "$OM/iap2bt.log" 2>/dev/null | tail -n 8 | sed 's/^/  /'
		echo "-- iap2bt state & log tail --"
		grep -v '^tap_event' "$R/state" 2>/dev/null | tail -n 15 | sed 's/^/  /'
		tail -n 25 "$OM/iap2bt.log" 2>/dev/null | sed 's/^/  /'
		echo "-- cpaac.log tail --"
		grep '^\[' "$R/cpaac.log" 2>/dev/null | tail -n 20 | sed 's/^/  /'
		echo "-- vbt.log SPP/BT tail --"
		newest_vbt=$(ls -1t /log_data/BT/vbt*.log 2>/dev/null | head -n 1)
		if [ -n "$newest_vbt" ] && [ -r "$newest_vbt" ]; then
			tail -c 32768 "$newest_vbt" 2>/dev/null | grep -aE 'BrcmSpp|ListenSPP|ConnectSPP|DisconnectSPP|BSA_DG_|Tx Flow|Authentication|RejectPairing|ACL' 2>/dev/null | tail -n 12 | sed 's/^/  /'
		fi
		if [ -s "$DBUS_LOG" ]; then
			echo "-- D-Bus tap tail --"
			tail -n 15 "$DBUS_LOG" 2>/dev/null | sed 's/^/  /'
		fi
		echo "-- dmesg Wi-Fi/USB/Smack/crash tail --"
		dmesg 2>/dev/null | grep -iE 'WLC_E_|ch_switch|deauth|disassoc|softap|start_ap|bcmdhd|segfault|oom|killed process|backtrace|gpuHang|xhci|smack' | tail -n 20 | sed 's/^/  /'
		if [ -d /log_data/backtrace ]; then
			echo "-- /log_data/backtrace newest --"
			ls -lt /log_data/backtrace 2>/dev/null | head -n 6 | sed 's/^/  /'
		fi
	} > "$tmp" 2>/dev/null

	cat "$tmp" >> "$FLOG" 2>/dev/null
	chmod 666 "$FLOG" 2>/dev/null
	chsmack -a '*' "$FLOG" 2>/dev/null || true
	trim_flog

	for m in $(usb_mounts); do
		if [ -f "$m/flight-box" ] || [ -f "$m/FLIGHT-LIVE.log" ]; then
			mount -o remount,rw "$m" 2>/dev/null || true
			# Same privacy filter as the bug report; without it, nothing goes to the stick.
			for _rf in "$m/scripts/collect_logs.sh" "$OM/iap2/collect_logs.sh"; do
				[ -f "$_rf" ] || continue
				sh "$_rf" --redact-stdin < "$tmp" >> "$m/FLIGHT-LIVE.log" 2>/dev/null
				break
			done
			sync 2>/dev/null || true
		fi
	done
	rm -f "$tmp" 2>/dev/null
}

# Copy the shim's "audio glitch:" lines (one per glitch, with margin / packet age / read gap) that
# came since the last look into $FLOG. Only the lines, not a full snapshot: this runs mid-drive, and
# a glitch with 0 reads below zero gets no AUDIO_GLITCH event. At most 10 lines a time.
note_glitches() {
	_gn=$(grep -c '\] audio glitch: ' "$R/cpaac.log" 2>/dev/null)
	case "$_gn" in ''|*[!0-9]*) _gn=0 ;; esac
	[ "$_gn" -lt "${seen_glitches:-0}" ] && seen_glitches=0	# cpaac.log was started again
	_new=$((_gn - ${seen_glitches:-0}))
	seen_glitches=$_gn
	[ "$_new" -gt 0 ] || return 0
	cpu_sample	# what ran in the seconds around it
	[ "$_new" -gt 10 ] && _more=" (last 10 shown)" && _new=10 || _more=""
	{
		echo ""
		echo "[$(date '+%Y-%m-%d %H:%M:%S' 2>/dev/null) | up $(cut -d' ' -f1 /proc/uptime 2>/dev/null)s] NOTE=GLITCH_LINES$_more | load $(cut -d' ' -f1-3 /proc/loadavg 2>/dev/null)"
		grep '\] audio glitch: ' "$R/cpaac.log" 2>/dev/null | tail -n "$_new" | sed 's/^/  /'
		tail -n 1 "$CPU_LOG" 2>/dev/null | sed 's/^/  /'
		grep 'vbtd: AutoConnectable drifted' "$OM/iap2bt.log" 2>/dev/null | tail -n 1 | sed 's/^/  last: /'
	} >> "$FLOG" 2>/dev/null
	chmod 666 "$FLOG" 2>/dev/null
	chsmack -a '*' "$FLOG" 2>/dev/null || true
	trim_flog
}

start_dbus_tap
cpu_sample

# Seed initial baseline state in RAM
prev_ap_pid=$(pidof AppProjection 2>/dev/null | awk '{print $1}')
prev_bt_pid=$(cat "$R/pid" 2>/dev/null); [ -n "$prev_bt_pid" ] && ! kill -0 "$prev_bt_pid" 2>/dev/null && prev_bt_pid=""
prev_vbtd_pid=$(pidof vbtd vbtd-51 vbtd-63 2>/dev/null | awk '{print $1}')
prev_dc_pid=$(pidof dashcam 2>/dev/null | awk '{print $1}')
prev_state=$(grep -v '^tap_event' "$R/state" 2>/dev/null | tail -n 1)
prev_wpa=$(wpa_cli -p "$(wpa_ctrl_dir)" -i wlan0 status 2>/dev/null)
prev_wpa_state=$(printf '%s\n' "$prev_wpa" | sed -n 's/^wpa_state=//p' | head -n 1)
prev_freq=$(printf '%s\n' "$prev_wpa" | sed -n 's/^freq=//p' | head -n 1)
prev_ll6=$(ip -6 addr show dev wlan0 2>/dev/null | grep -c 'scope link' || true)
if is_bcmdhd_ap; then
	prev_sta=""
else
	prev_sta=$(iw dev wlan0 station dump 2>/dev/null | awk '/^Station /{print $2}' | tr '\n' ' ')
fi
prev_sig=""
prev_rate=""
weak_rssi_logged=0
cur_tcp=$(count_est_tcp 1B58)
cur_aa_tcp=$(count_est_tcp 14A8)
prev_tcp=$cur_tcp
prev_bt_cnt=$(ls -1 /log_data/backtrace 2>/dev/null | wc -l | tr -d ' ')
prev_kline=$(dmesg 2>/dev/null | grep -iE 'WLC_E_|ch_switch|segfault|oom-killer|Out of memory|Killed process|gpuHang' | tail -n 1)
prev_smack=$(dmesg 2>/dev/null | grep -E 'lsm=SMACK.*action=denied' | tail -n 1)
prev_glitch=$(grep 'glitches +' "$R/cpaac.log" 2>/dev/null | grep -v 'glitches +0 ' | tail -n 1)
prev_hud_own=0; [ -f /run/om_hud_own ] && prev_hud_own=1
newest_vbt=$(ls -1t /log_data/BT/vbt*.log 2>/dev/null | head -n 1)
prev_vbt_alert=""
[ -n "$newest_vbt" ] && prev_vbt_alert=$(tail -c 16384 "$newest_vbt" 2>/dev/null | grep -aE 'UIPC Tx Flow On|Authentication Failure|RejectPairingProjection' 2>/dev/null | tail -n 1)

fw_ver=$(cat /etc/version.txt 2>/dev/null | tr '\n' ' ')
record_event "WATCH_START" "flight_watch omni-logger active (pid $$, fw=${fw_ver:-?}, ap=${prev_ap_pid:-none}, iap2bt=${prev_bt_pid:-none}, freq=${prev_freq:-none}, state=${prev_state:-none})"

ticks=0
while :; do
	sleep 3
	ticks=$((ticks + 1))

	# 1. AppProjection crash / restart (note if reverse camera / AppCamera was active)
	ap_pid=$(pidof AppProjection 2>/dev/null | awk '{print $1}')
	if [ "$ap_pid" != "$prev_ap_pid" ]; then
		cam_note=""
		[ -s "$DBUS_LOG" ] && cam_note=$(tail -n 8 "$DBUS_LOG" 2>/dev/null | grep -iE 'Camera|RVC|Gear' | tail -n 1)
		if [ -n "$prev_ap_pid" ] && [ -z "$ap_pid" ]; then
			save_session_logs
			record_event "APP_PROJECTION_DOWN" "AppProjection exited (was pid $prev_ap_pid)${cam_note:+ | dbus: $cam_note}"
		elif [ -n "$prev_ap_pid" ] && [ -n "$ap_pid" ]; then
			save_session_logs
			record_event "APP_PROJECTION_RESTART" "AppProjection PID changed $prev_ap_pid -> $ap_pid${cam_note:+ | dbus: $cam_note}"
		elif [ -z "$prev_ap_pid" ] && [ -n "$ap_pid" ]; then
			record_event "APP_PROJECTION_UP" "AppProjection started (pid $ap_pid)"
		fi
		prev_ap_pid=$ap_pid
	fi

	# 2. iap2bt daemon health
	bt_pid=$(cat "$R/pid" 2>/dev/null)
	[ -n "$bt_pid" ] && ! kill -0 "$bt_pid" 2>/dev/null && bt_pid=""
	if [ "$bt_pid" != "$prev_bt_pid" ]; then
		if [ -n "$prev_bt_pid" ] && [ -z "$bt_pid" ]; then
			save_session_logs
			record_event "IAP2BT_DOWN" "iap2bt exited (was pid $prev_bt_pid)"
		elif [ -n "$bt_pid" ] && [ -n "$prev_bt_pid" ]; then
			record_event "IAP2BT_RESTART" "iap2bt PID changed $prev_bt_pid -> $bt_pid"
		fi
		prev_bt_pid=$bt_pid
	fi

	# 3. vbtd & dashcam health (+ one-shot trial self-heal once shim + bridge stabilize after multi-stage EV6 startup)
	vbtd_p=$(pidof vbtd vbtd-51 vbtd-63 2>/dev/null | awk '{print $1}')
	if [ "${trial_healed:-0}" -eq 0 ] && [ "$ticks" -ge 3 ] && [ -n "$ap_pid" ] && [ -n "$bt_pid" ]; then
		if grep -q "loaded into pid $ap_pid " "$R/cpaac.log" 2>/dev/null || \
		   grep -q 'libCarPlayAppFramework\.real\.so' "/proc/$ap_pid/maps" 2>/dev/null; then
			trial_healed=1
			if [ -f "$OM/iap2/boot.trial" ] && [ "$(tr -d '\r\n ' < "$OM/iap2/boot.trial" 2>/dev/null)" != "0" ]; then
				echo 0 > "$OM/iap2/boot.trial" 2>/dev/null || true
				record_event "BOOT_TRIAL_RESET" "AppProjection pid $ap_pid stabilized with libcpaac.so + iap2bt pid $bt_pid -> reset boot.trial to 0"
			fi
			_mmp=$(pidof micommanager_userspace 2>/dev/null | awk '{print $1}')
			if [ -n "$_mmp" ] && grep -q 'libdlt\.real\.so' "/proc/$_mmp/maps" 2>/dev/null && \
			   [ -f "$OM/iap2/hudshim.trial" ] && [ "$(tr -d '\r\n ' < "$OM/iap2/hudshim.trial" 2>/dev/null)" != "0" ]; then
				echo 0 > "$OM/iap2/hudshim.trial" 2>/dev/null || true
			fi
		fi
	fi
	if [ "$vbtd_p" != "$prev_vbtd_pid" ]; then
		if [ -n "$prev_vbtd_pid" ]; then
			record_event "VBTD_CHANGE" "vbtd PID changed ${prev_vbtd_pid:-none} -> ${vbtd_p:-NONE}"
		fi
		prev_vbtd_pid=$vbtd_p
	fi

	dc_pid=$(pidof dashcam 2>/dev/null | awk '{print $1}')
	if [ "$dc_pid" != "$prev_dc_pid" ]; then
		if [ -n "$prev_dc_pid" ] || [ -n "$dc_pid" ]; then
			record_event "DASHCAM_CHANGE" "dashcam PID changed ${prev_dc_pid:-none} -> ${dc_pid:-NONE}"
		fi
		prev_dc_pid=$dc_pid
	fi

	# 4. Tunnel & session milestones (/run/iap2bt/state) + TBT guidance transitions (/run/om_hud_own)
	cur_state=$(grep -v '^tap_event' "$R/state" 2>/dev/null | tail -n 1)
	if [ "$cur_state" != "$prev_state" ] && [ -n "$cur_state" ]; then
		case "$cur_state" in
			*tunnel_start*)
				save_session_logs
				record_event "SESSION_UP" "CarPlay tunnel started ($cur_state)"
				;;
			*tunnel_end*)
				save_session_logs
				record_event "TUNNEL_DROP" "CarPlay tunnel ended ($prev_state -> $cur_state)"
				;;
			*ui_switch*|*connect_after_bt*|*connect_early*|*tx_fail*)
				record_event "RECONNECT_TRY" "Bridge milestone: $cur_state (was ${prev_state:-none})"
				;;
		esac
		prev_state=$cur_state
	fi

	cur_hud_own=0; [ -f /run/om_hud_own ] && cur_hud_own=1
	if [ "$cur_hud_own" != "$prev_hud_own" ]; then
		# Do NOT trigger heavy record_event (which runs wl ioctls + disk writes) during active
		# navigation/rerouting transitions (#61); telemetry.tsv already records hud_own every 9 s.
		prev_hud_own=$cur_hud_own
	fi

	# 5. AirPlay (:7000) and Wireless AA (:5288) TCP socket counts from /proc (zero radio ioctls)
	cur_tcp=$(count_est_tcp 1B58)
	cur_aa_tcp=$(count_est_tcp 14A8)

	# 6. Wi-Fi AP, autonomous channel switch, IPv6 link-local, and station RF link
	# While audio/video projection is actively streaming and wlan0 operstate is UP, skip periodic
	# wpa_cli / iw / ip subprocesses so we never stall bcmdhd's PCIe control ring mid-stream (#61).
	wlan_oper=$(cat /sys/class/net/wlan0/operstate 2>/dev/null || echo down)
	sdump=""
	if is_proj_streaming && [ "$wlan_oper" = "up" ] && [ $((ticks % 20)) -ne 0 ]; then
		wpa_state=${prev_wpa_state:-COMPLETED}
		freq=${prev_freq:-0}
	else
		wpa=$(wpa_cli -p "$(wpa_ctrl_dir)" -i wlan0 status 2>/dev/null)
		wpa_state=$(printf '%s\n' "$wpa" | sed -n 's/^wpa_state=//p' | head -n 1)
		freq=$(printf '%s\n' "$wpa" | sed -n 's/^freq=//p' | head -n 1)
		if [ "$wpa_state" != "$prev_wpa_state" ]; then
			if [ "$prev_wpa_state" = "COMPLETED" ] || [ "$prev_wpa_state" = "ENABLED" ]; then
				if [ "$wpa_state" != "COMPLETED" ] && [ "$wpa_state" != "ENABLED" ]; then
					save_session_logs
					record_event "WIFI_AP_DOWN" "wlan0 AP left $prev_wpa_state -> ${wpa_state:-DOWN} (was freq=${prev_freq:-?})"
				fi
			elif [ "$wpa_state" = "COMPLETED" ] || [ "$wpa_state" = "ENABLED" ]; then
				[ -n "$prev_wpa_state" ] && record_event "WIFI_AP_UP" "wlan0 AP back $wpa_state on freq=${freq:-?}"
			fi
			prev_wpa_state=$wpa_state
		fi
		if [ -n "$prev_freq" ] && [ -n "$freq" ] && [ "$freq" != "$prev_freq" ]; then
			save_session_logs
			record_event "WIFI_FREQ_CHANGED" "AP frequency shifted $prev_freq -> $freq MHz (Broadcom channel switch)"
		fi
		[ -n "$freq" ] && prev_freq=$freq

		ll6=$(ip -6 addr show dev wlan0 2>/dev/null | grep -c 'scope link' || true)
		if [ "${prev_ll6:-0}" -gt 0 ] && [ "${ll6:-0}" -eq 0 ]; then
			record_event "WLAN0_LL6_LOST" "wlan0 lost IPv6 link-local fe80:: address"
		fi
		prev_ll6=$ll6
	fi

	if ! is_bcmdhd_ap && ! is_proj_streaming; then
		sdump=$(iw dev wlan0 station dump 2>/dev/null)
		cur_sta=$(printf '%s\n' "$sdump" | awk '/^Station /{print $2}' | tr '\n' ' ')
		if [ -n "$cur_sta" ]; then
			sig=$(printf '%s\n' "$sdump" | sed -n 's/^[[:space:]]*signal:[[:space:]]*\(.*\)/\1/p' | head -n 1)
			rate=$(printf '%s\n' "$sdump" | sed -n 's/^[[:space:]]*tx bitrate:[[:space:]]*\(.*\)/\1/p' | head -n 1)
			[ -n "$sig" ] && prev_sig=$sig
			[ -n "$rate" ] && prev_rate=$rate
			sig_num=$(printf '%s' "${sig:-0}" | awk '{print $1}')
			case "$sig_num" in
				-[0-9]*)
					if [ "$sig_num" -le -78 ] && [ "$weak_rssi_logged" -eq 0 ]; then
						weak_rssi_logged=1
						record_event "WIFI_RSSI_WEAK" "Wi-Fi RSSI dropped to ${sig_num} dBm (tx='${rate:-?}')"
					elif [ "$sig_num" -ge -72 ]; then
						weak_rssi_logged=0
					fi
					;;
			esac
		else
			weak_rssi_logged=0
		fi
		if [ "$cur_sta" != "$prev_sta" ]; then
			if [ -n "$prev_sta" ] && [ -z "$cur_sta" ]; then
				save_session_logs
				record_event "WIFI_STA_DISASSOC" "Wi-Fi disassociated (${prev_sta% }) last_signal='${prev_sig:-?}' last_tx='${prev_rate:-?}'"
			elif [ -z "$prev_sta" ] && [ -n "$cur_sta" ]; then
				record_event "WIFI_STA_ASSOC" "Wi-Fi associated (${cur_sta% }) signal='${prev_sig:-?}'"
			fi
			prev_sta=$cur_sta
		fi
	fi

	if [ "${prev_tcp:-0}" -gt 0 ] && [ "${cur_tcp:-0}" -eq 0 ]; then
		save_session_logs
		record_event "AIRPLAY_TCP_CLOSED" "All established TCP :7000 AirPlay connections closed (was $prev_tcp)"
	elif [ "${prev_tcp:-0}" -eq 0 ] && [ "${cur_tcp:-0}" -gt 0 ]; then
		record_event "AIRPLAY_TCP_OPEN" "AirPlay TCP :7000 connection established ($cur_tcp active)"
	fi
	prev_tcp=$cur_tcp

	# 7. Every 9 s: append telemetry row + check audio glitches, BT SPP flow stalls, Smack, crashes & kernel alerts
	if [ $((ticks % 3)) -eq 0 ]; then
		start_dbus_tap
		append_telemetry_row
		[ $((ticks % 21)) -eq 0 ] && cpu_sample
		trim_ram_logs

		cur_glitch=$(grep 'glitches +' "$R/cpaac.log" 2>/dev/null | grep -v 'glitches +0 ' | grep -v ', 0 below zero,' | tail -n 1)
		if [ -n "$cur_glitch" ] && [ "$cur_glitch" != "$prev_glitch" ]; then
			save_session_logs
			record_event "AUDIO_GLITCH" "$cur_glitch"
			prev_glitch=$cur_glitch
		fi
		note_glitches

		newest_vbt=$(ls -1t /log_data/BT/vbt*.log 2>/dev/null | head -n 1)
		if [ -n "$newest_vbt" ] && [ -r "$newest_vbt" ]; then
			vbt_al=$(tail -c 16384 "$newest_vbt" 2>/dev/null | grep -aE 'UIPC Tx Flow On|Authentication Failure|RejectPairingProjection' 2>/dev/null | tail -n 1)
			if [ -n "$vbt_al" ] && [ "$vbt_al" != "$prev_vbt_alert" ]; then
				record_event "BT_SPP_ALERT" "$vbt_al"
				prev_vbt_alert=$vbt_al
			fi
		fi

		bt_cnt=$(ls -1 /log_data/backtrace 2>/dev/null | wc -l | tr -d ' ')
		if [ "$bt_cnt" != "$prev_bt_cnt" ] && [ "${bt_cnt:-0}" -gt "${prev_bt_cnt:-0}" ]; then
			save_session_logs
			record_event "NEW_CRASH_BACKTRACE" "New crash dump appeared in /log_data/backtrace ($prev_bt_cnt -> $bt_cnt)"
		fi
		prev_bt_cnt=$bt_cnt

		kline=$(dmesg 2>/dev/null | grep -iE 'WLC_E_|ch_switch|segfault|oom-killer|Out of memory|Killed process|gpuHang' | tail -n 1)
		if [ -n "$kline" ] && [ "$kline" != "$prev_kline" ]; then
			record_event "KERNEL_ALERT" "$kline"
			prev_kline=$kline
		fi

		smline=$(dmesg 2>/dev/null | grep -E 'lsm=SMACK.*action=denied' | tail -n 1)
		if [ -n "$smline" ] && [ "$smline" != "$prev_smack" ]; then
			record_event "SMACK_DENIAL" "$smline"
			prev_smack=$smline
		fi
	fi

	# 8. Every 10 minutes (200 * 3 s) while CarPlay or Wireless AA TCP is active: persist tmpfs session logs across ignition-off
	if [ $((ticks % 200)) -eq 0 ] && is_proj_streaming; then
		save_session_logs
	fi
done
