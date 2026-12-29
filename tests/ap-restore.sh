#!/bin/sh
# tests/ap-restore.sh - IONIQ Tools could not join a home network and asks for the hotspot back: iap2bt, which it has
# stopped (and whose pid file it removed), must run again too, once. Runs the shipped code from the template.
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
SRC=${1:-$ROOT/templates/iap2_bridge.sh.in}
TMP=$(mktemp -d)
trap 'kill "${live:-}" 2>/dev/null || true; rm -rf "$TMP"' EXIT
fail() { echo "FAIL: $*"; exit 1; }
for f in bootrun_running start_iap2bt iap2bt_back usb_radio_changed ap_keeper; do
	awk -v n="$f" 'index($0, n "(){") == 1 { on = 1 } on { print } on && /^}/ { exit }' "$SRC"
done > "$TMP/fns.sh"
awk '/^ap-restore\)/ { on = 1; next } on && /^  exit 0/ { exit } on { print }' "$SRC" > "$TMP/restore.sh"
[ -s "$TMP/restore.sh" ] || fail "no ap-restore in $SRC"

R=$TMP/run; B=$TMP/b; CONF=$TMP/conf; BLOG=$TMP/blog; APLOG=$TMP/log; LOG=$APLOG; USB_WIFI=$TMP/none; AP_COUNTRY=DK
mkdir -p "$R" "$B"
printf '#!/bin/sh\necho x >> "%s"\n' "$TMP/started" > "$B/iap2bt"; chmod +x "$B/iap2bt"
for f in cap_log ultra_repair_hint sta_pids evict_oem_wifi load_wifi ap_finish ap_back ap_up ensure_ll6 start_vs dhcp_up; do eval "$f() { :; }"; done
L() { echo "$*" >> "$TMP/log"; }
ap_brief() { echo up; }; ap_on_air() { return 0; }; ap_up_saved() { return 0; }; dhcp_listening() { return 0; }
proj_streaming() { return 1; }
hudshim_up() { rm -f "$R/hudshim.off"; }
setsid() { "$@"; }
. "$TMP/fns.sh"
sleep 300 2>/dev/null & live=$!

restore() { # restore <number of starts> <what>: ap-restore, then one round of the keeper
	rm -f "$TMP/started"; : > "$TMP/started"; : > "$R/hudshim.off"
	(	set +e		# like the script itself
		. "$TMP/restore.sh"
		wait
		n=0; sleep() { n=$((n + 1)); [ "$n" -le 1 ] || { wait; exit 0; }; }
		ap_keeper )
	[ "$(grep -c x "$TMP/started" || true)" = "$1" ] || fail "$2: $(grep -c x "$TMP/started" || true) starts of iap2bt, not $1"
}

echo ssid=x > "$CONF"
rm -f "$R/pid"; echo $live > "$R/dhcpd.pid"
# iap2bt of the test ends at once: what is checked here is ap-restore, so the keeper sees a process that lives
start_iap2bt_real=$(awk '/^start_iap2bt\(\)/ { on = 1 } on { print } on && /^}/ { exit }' "$TMP/fns.sh")
eval "$start_iap2bt_real
start_real() $(printf '%s\n' "$start_iap2bt_real" | sed '1s/^start_iap2bt()//')
start_iap2bt() { start_real; echo $live > \"\$R/pid\"; }"
restore 1 "iap2bt was stopped"
[ ! -e "$R/hudshim.off" ] || fail "the cluster filter stays off"
echo $live > "$R/pid"; restore 0 "iap2bt still runs"
rm -f "$R/pid"; echo $live > "$R/bootrun.pid"; restore 0 "bootrun starts it"
[ -e "$R/hudshim.off" ] || fail "bootrun decides about the cluster filter itself"
rm -f "$R/bootrun.pid" "$R/pid" "$CONF"; restore 0 "no configuration yet"

# --- apply_wl_ap_pre: vhtmode -> mimo_bw_cap -> bw_cap 5g ordering (#34) ---
awk 'index($0, "apply_wl_ap_pre(){") == 1 { on = 1 } on { print } on && /^}/ { exit }' "$SRC" > "$TMP/wlpre.sh"
[ -s "$TMP/wlpre.sh" ] || fail "no apply_wl_ap_pre in $SRC"
cat > "$TMP/fake_wl" <<'EOS'
#!/bin/sh
echo "$*" >> "$WL_LOG"
EOS
chmod +x "$TMP/fake_wl"
(
	set +e
	. "$TMP/wlpre.sh"
	wl_native_bin() { echo "$TMP/fake_wl"; }
	apsd_off_wanted() { return 0; }
	ampdu_lowlat_wanted() { return 1; }
	wl() { :; }
	check_wl_order() {
		_mode=$1; _vm=$2; _mimo=$3; _bw=$4
		WL_LOG=$TMP/wl.$_mode; : > "$WL_LOG"; export WL_LOG
		apply_wl_ap_pre 1
		_seq=$(awk '/vhtmode |mimo_bw_cap |bw_cap 5g /{sub(/^-i wlan0 /, ""); printf "%s|", $0}' "$WL_LOG")
		_want="vhtmode $_vm|mimo_bw_cap $_mimo|bw_cap 5g $_bw|"
		[ "$_seq" = "$_want" ] || { echo "FAIL: apply_wl_ap_pre $_mode order: got '$_seq', want '$_want'"; exit 1; }
	}
	no_vht_wanted() { return 1; }; ht40_only_wanted() { return 0; }
	check_wl_order ht40 0 1 0x3
	no_vht_wanted() { return 0; }; ht40_only_wanted() { return 0; }
	check_wl_order novht 0 0 0x1
	no_vht_wanted() { return 1; }; ht40_only_wanted() { return 1; }
	check_wl_order vht80 1 1 0x7
) || exit 1

# --- reload-ap: clears boot-ap.conf; skips ap_up when paused/off; reloads active AP in place ---
awk '/^reload-ap\)/ { on = 1; next } on && /^  exit 0/ { exit } on { print }' "$SRC" > "$TMP/reload.sh"
[ -s "$TMP/reload.sh" ] || fail "no reload-ap in $SRC"
grep -q 'reload-ap' "$SRC" || fail "reload-ap missing from skip-marker list"
(
	set +e
	OM=$TMP/om; BOOTAP=$OM/iap2/boot-ap.conf; BOOTC=$OM/iap2/boot.conf
	mkdir -p "$OM/iap2" "$R"
	sleep() { :; }
	band_note() { echo bn >> "$TMP/rel_calls"; }
	kill_pidfile() { echo "kp:$2" >> "$TMP/rel_calls"; }
	start_ap_keeper() { echo start_keeper >> "$TMP/rel_calls"; }
	ap_on_air() { return 0; }
	ap_chan() { echo 6; }
	ap_up() {
		echo ap_up >> "$TMP/rel_calls"
		printf 'frequency=2437\n' > "$R/24-wpa_ap.conf"
		echo "$R/24-wpa_ap.conf" > "$R/ap_conf"
		return 0
	}
	# Case 1: paused ($R/disabled) -> clears boot-ap.conf without calling ap_up
	printf 'frequency=5745\n' > "$BOOTAP"; : > "$BOOTAP.fell24"; : > "$R/disabled"
	ap_pids() { echo 99999; }
	: > "$TMP/rel_calls"
	( . "$TMP/reload.sh" )
	[ ! -e "$BOOTAP" ] && [ ! -e "$BOOTAP.fell24" ] || { echo "FAIL: reload-ap did not clear boot-ap.conf when disabled"; exit 1; }
	[ ! -s "$TMP/rel_calls" ] || { echo "FAIL: reload-ap ran ap_up while disabled: $(cat "$TMP/rel_calls")"; exit 1; }
	# Case 2: active AP -> clears boot-ap.conf, stops apkeeper + old AP, calls ap_up, saves new boot-ap.conf + boot.conf channel, keeps iap2bt
	rm -f "$R/disabled"
	printf 'frequency=5745\n' > "$BOOTAP"; : > "$BOOTAP.fell24"
	printf 'ssid=EV6-CarPlay\nchannel=149\n' > "$BOOTC"
	echo "$live" > "$R/pid"
	ap_pids() { echo ""; }
	: > "$TMP/rel_calls"
	( . "$TMP/reload.sh" )
	[ ! -e "$BOOTAP" ] && [ ! -s "$TMP/rel_calls" ] || { echo "FAIL: reload-ap ran when no AP pid active"; exit 1; }
	printf 'frequency=5745\n' > "$BOOTAP"; : > "$BOOTAP.fell24"
	sleep 300 2>/dev/null & _fake_ap=$!
	ap_pids() { echo "$_fake_ap"; }
	: > "$TMP/rel_calls"
	( . "$TMP/reload.sh" )
	wait "$_fake_ap" 2>/dev/null || true
	[ "$(tr '\n' ' ' < "$TMP/rel_calls")" = "kp:apkeeper ap_up bn " ] || { echo "FAIL: reload-ap active calls: $(cat "$TMP/rel_calls")"; exit 1; }
	grep -q '^frequency=2437$' "$BOOTAP" || { echo "FAIL: reload-ap did not save new boot-ap.conf"; exit 1; }
	grep -q '^channel=6$' "$BOOTC" || { echo "FAIL: reload-ap did not update boot.conf channel: $(cat "$BOOTC")"; exit 1; }
	kill -0 "$live" 2>/dev/null || { echo "FAIL: reload-ap killed iap2bt"; exit 1; }
	# Case 3: USB Wi-Fi active AP -> also restarts start_ap_keeper (since ap_finish skips it on USB_WIFI)
	mkdir -p "$USB_WIFI"
	sleep 300 2>/dev/null & _fake_ap2=$!
	ap_pids() { echo "$_fake_ap2"; }
	: > "$TMP/rel_calls"
	( . "$TMP/reload.sh" )
	wait "$_fake_ap2" 2>/dev/null || true
	[ "$(tr '\n' ' ' < "$TMP/rel_calls")" = "kp:apkeeper ap_up bn start_keeper " ] || { echo "FAIL: reload-ap USB calls: $(cat "$TMP/rel_calls")"; exit 1; }
	rmdir "$USB_WIFI"
) || exit 1
echo "ap-restore.sh: OK"
