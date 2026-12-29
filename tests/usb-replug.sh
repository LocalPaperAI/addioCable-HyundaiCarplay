#!/bin/sh
# tests/usb-replug.sh - a USB Wi-Fi adapter whose chip does not answer (#168): wpa_supplicant has the hotspot up,
# but the adapter stays on 2412 MHz. The start gives up soon and saves what the kernel said, and doing what the
# screen asks for (unplug, plug in again) brings the hotspot back, with the right data for the phone.
# Runs the shipped code from the template with stand-ins for the car's tools.
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
SRC=${1:-$ROOT/templates/iap2_bridge.sh.in}
TMP=$(mktemp -d); TMP=$(cd "$TMP" && pwd -P)
trap 'rm -rf "$TMP"' EXIT
fail() { echo "FAIL: $*"; cat "$TMP/log" 2>/dev/null; exit 1; }
for f in usb_wifi_failed usb_kernel_lines driver_popup ap_on_air wait_ap ap_up ap_freq on_5g ap_chan ap_ssid ap_creds \
	usb_replug_wait usb_ifindex usb_radio_changed usb_new_radio usb_conf_sync ap_back ap_keeper; do
	awk -v n="$f" 'index($0, n "(){") == 1 { on = 1 } on { print } on && (/^}/ || /^[a-z_0-9]+\(\)\{.*}$/) { exit }' "$SRC"
done | sed -e "s|/sys/class/net|$TMP/net|g" -e "s|/rw_data/ioniqapp|$TMP/ioniqapp|g" > "$TMP/fns.sh"

OM=$TMP/om; R=$TMP/run; B=$TMP/b; USB_WIFI=$OM/iap2/usb-wifi; USB_LOCK=$TMP/lock; UPTIME_FILE=$TMP/uptime
LOG=$TMP/log; APLOG=$LOG; BLOG=$TMP/blog; WPA5=$TMP/wpa5; CONF=$TMP/iap2bt.conf; PSK='s3cret"\ x'; PSK_STORE=x; AP_COUNTRY=DK
mkdir -p "$USB_WIFI" "$R" "$B" "$TMP/net/wlan0" "$TMP/ioniqapp/bin"
printf '#!/bin/sh\necho "$1 | $2" >> "%s/popups"\n' "$TMP" > "$TMP/ioniqapp/bin/ioniq-popup.sh"; chmod +x "$TMP/ioniqapp/bin/ioniq-popup.sh"
cat > "$USB_WIFI/usb-wifi.sh" <<SH
case "\$1" in
	present|load|bound) [ -e "$TMP/adapter" ] ;;
	where) cat "$TMP/where" ;;
	*) exit 2 ;;
esac
SH
# The car's clock only moves when something waits; every look at a silent chip costs 0.9 s, as in the car.
cs=3000
tick() { cs=$((cs + $1)); echo "$((cs / 100)).$((cs % 100 / 10))$((cs % 10)) 1.00" > "$UPTIME_FILE"; }
tick 0
sleep() { case "$1" in 0.*) tick 25 ;; *) tick $(($1 * 100)) ;; esac; hook; }
hook() { :; }
L() { echo "$*" >> "$LOG"; }; R_() { L "$*"; }
usb_active() { [ -e "$TMP/adapter" ]; }
wpa_st() { [ ! -s "$TMP/wpa" ] || printf 'mode=AP\nwpa_state=COMPLETED\nssid=EV6-CarPlay\nfreq=%s\n' "$(cat "$TMP/wpa")"; }
iw() {	# a chip that works follows wpa_supplicant, the other one stays on channel 1
	_f=2412; [ -e "$TMP/silent" ] || _f=$(cat "$TMP/wpa")
	printf 'Interface wlan0\n\ttype AP\n\tchannel 1 (%s MHz), width: 20 MHz\n' "$_f"
}
ap_pids() { [ ! -s "$TMP/wpa" ] || echo 999999; }
ap_brief() { echo "iw_mhz=$([ -e "$TMP/silent" ] && echo 2412 || cat "$TMP/wpa")"; }
start() { [ ! -e "$TMP/silent" ] || tick 100; case "$1" in *5g-*) echo 5180 ;; *) echo 2437 ;; esac > "$TMP/wpa"; }
ap_probe() { start "$1"; }; ap_start() { start "$(cat "$R/ap_conf")"; }; probe_stop() { : > "$TMP/wpa"; }; probe_why() { :; }
conf_24() { echo net > "$R/wpa_ap.conf"; echo "$R/wpa_ap.conf"; }; conf_5() { echo net > "$R/5g-wpa_ap.conf"; echo "$R/5g-wpa_ap.conf"; }
pick_5g() { echo "5180 5745"; }
kill_pidfile() { [ ! -e "$1" ] || { echo "stop $2" >> "$TMP/calls"; rm -f "$1"; }; }
dhcp_listening() { [ -e "$R/dhcpd.pid" ]; }
dhcp_up() { dhcp_listening || { echo "dhcpd on $(cat "$TMP/net/wlan0/ifindex")" >> "$TMP/calls"; echo 1 > "$R/dhcpd.pid"; }; }
stop_bridge() { echo "stop iap2bt" >> "$TMP/calls"; }; start_iap2bt() { echo "start iap2bt" >> "$TMP/calls"; }
ap_ready_set() { echo ready >> "$TMP/calls"; : > "$R/ap.ready"; }
band_24_wanted() { return 1; }; proj_streaming() { return 1; }; bootrun_running() { return 1; }
for f in capture_ap_recipe usb_mounts sta_pids pidof ip ap_finish cap_log ultra_repair_hint evict_oem_wifi ap_fw_up ensure_ll6 write_aa_env chanim_apply radio_report; do eval "$f() { :; }"; done
kill() { :; }
dmesg() { cat "$TMP/dmesg"; }
. "$TMP/fns.sh"
set +e	# like the script itself

cat > "$TMP/dmesg" <<'LOG'
[    1.000000] MICOM I> Boot Reason : Power init
[    3.200000] usb 1-1.3: New USB device found, idVendor=2357, idProduct=012e
[    3.200010] usb 1-1.3: SerialNumber: 00e04c000001
[   21.100000] RTW: hw mac 11:22:33:aa:bb:cc
[   22.000000] [FTS] touch
LOG
: > "$TMP/wpa"; echo 13 > "$TMP/net/wlan0/ifindex"; echo "1-1.3, 480 Mb/s, behind hub 1a40:0101" > "$TMP/where"

# --- 1. an adapter that works: first try, nothing given up ---
: > "$TMP/adapter"
ap_up || fail "a working adapter did not start"
[ "$(cat "$TMP/wpa")" = 5180 ] && [ ! -e "$R/usb-failed-popup" ] || fail "working adapter: $(cat "$TMP/wpa")"

# --- 2. an adapter that does not answer: soon over, one more try on 2.4 GHz, and the reasons are in the log ---
: > "$TMP/silent"; : > "$TMP/wpa"; : > "$LOG"; t0=$cs
if ap_up; then fail "the hotspot of a silent chip counts as up"; fi
command sleep 1
[ $((cs - t0)) -le 4000 ] || fail "it took $(((cs - t0) / 100)) s to give up"
[ "$(grep -c 'probing a 5 GHz' "$LOG")" = 1 ] && grep -q 'falling back to 2.4' "$LOG" || fail "tries on a silent chip"
grep -q 'behind hub 1a40:0101' "$LOG" && grep -q 'idVendor=2357, idProduct=012e' "$LOG" && grep -q 'hw mac xx:xx' "$LOG" || fail "no kernel lines in the log"
! grep -qE '00e04c|11:22:33|MICOM|FTS' "$LOG" || fail "lines that do not belong in the log"
grep -q 'different USB hub' "$TMP/popups" && ! grep -q 'or connect it through' "$TMP/popups" || fail "text on the screen: $(cat "$TMP/popups")"

# --- 3. the driver replugs it: a new wlan0, a chip that works ---
cat > "$CONF" <<'EOC'
ssid=
passphrase=
channel=6
mode=both
EOC
keeper() { # <what happens at each wait>: the keeper until it stops by itself or 200 waits are over
	: > "$TMP/calls"; : > "$LOG"; echo 1 > "$R/dhcpd.pid"; echo "$R/wpa_ap.conf" > "$R/ap_conf"; n=0
	eval "hook() { n=\$((n + 1)); [ \$n -lt 200 ] || exit 7; $1; }"
	( ap_keeper ); rc=$?
	hook() { :; }
}
replug='case $n in 2) rm -f "$TMP/adapter" "$TMP/net/wlan0/ifindex"; : > "$TMP/wpa" ;; 20) rm -f "$TMP/silent"; echo 14 > "$TMP/net/wlan0/ifindex"; : > "$TMP/adapter" ;; esac'
keeper "$replug"
[ "$rc" = 7 ] || fail "the keeper gave up after the adapter was unplugged as asked"
[ "$(cat "$TMP/wpa")" = 5180 ] || fail "not on 5 GHz after the replug: $(cat "$TMP/wpa")"
[ "$(tr '\n' ' ' < "$TMP/calls")" = "stop dhcpd dhcpd on 14 stop iap2bt start iap2bt ready " ] || fail "after the replug: $(cat "$TMP/calls")"
[ "$(cat "$CONF")" = 'ssid=EV6-CarPlay
passphrase=s3cret"\ x
channel=36
mode=both' ] || fail "data for the phone: $(cat "$CONF")"

# --- 4. so quick that the keeper never saw it gone ---
: > "$TMP/silent"; : > "$TMP/wpa"; echo 14 > "$TMP/net/wlan0/ifindex"
keeper 'case $n in 6) rm -f "$TMP/silent"; echo 15 > "$TMP/net/wlan0/ifindex" ;; esac'
[ "$(cat "$TMP/wpa")" = 5180 ] && grep -q 'dhcpd on 15' "$TMP/calls" || fail "quick replug: $(cat "$TMP/wpa") $(cat "$TMP/calls")"
! grep -q 'iap2bt' "$TMP/calls" || fail "iap2bt restarted although it has the right data"

# --- 5. it waits for the adapter; an adapter that had worked stops the keeper at once, as before ---
keeper 'rm -f "$TMP/adapter"'; [ "$rc" = 7 ] || fail "it did not wait for the adapter"
rm -f "$R/usb-failed-popup"
keeper 'rm -f "$TMP/adapter"'; [ "$rc" = 1 ] && [ "$n" -le 1 ] || fail "adapter lost in a session: rc $rc"

# --- 6. usb-wifi.sh where: a hub or the car's own port ---
mkdir -p "$TMP/pkg/etc" "$TMP/sys/bus/usb/devices/1-1" "$TMP/sys/bus/usb/devices/1-1.2" "$TMP/bin"
cp "$ROOT/scripts/usb-wifi.sh" "$ROOT"/third_party/usb-wifi/package/*.sh "$TMP/pkg/"; cp "$ROOT/third_party/usb-wifi/package/etc/usb-wifi" "$TMP/pkg/etc/"
for f in "$TMP/pkg"/*.sh; do sed "s|/sys|$TMP/sys|g" "$f" > "$f.new"; mv "$f.new" "$f"; done
printf '#!/bin/sh\ncase "$1" in -m) echo x86_64 ;; *) echo 4.1.27-abl ;; esac\n' > "$TMP/bin/uname"; chmod +x "$TMP/bin/uname"
usb() { echo "$2" > "$TMP/sys/bus/usb/devices/$1/idVendor"; echo "$3" > "$TMP/sys/bus/usb/devices/$1/idProduct"; echo 480 > "$TMP/sys/bus/usb/devices/$1/speed"; }
where() { PATH="$TMP/bin:$PATH" sh "$TMP/pkg/usb-wifi.sh" where; }
usb 1-1 1a40 0101; usb 1-1.2 2357 012e
[ "$(where)" = "1-1.2, 480 Mb/s, behind hub 1a40:0101" ] || fail "behind a hub: $(where)"
rm -r "$TMP/sys/bus/usb/devices/1-1.2"; usb 1-1 2357 012e
[ "$(where)" = "1-1, 480 Mb/s, directly in the car's port" ] || fail "without a hub: $(where)"
echo "usb-replug.sh: OK"
