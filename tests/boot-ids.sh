#!/bin/sh
# tests/boot-ids.sh - the receiver files in /run/iap2bt that iap2bt, iap2vs and the shim read live
# (cpaac.vspi, cpaac.ultra, cpaac.ids, ...) must never disappear while write_ids refreshes them, and
# ap.ready must not wait for that refresh when the early boot part has staged the same IDs.
# On 2026-12-26 an iAP2 session started inside the old gap: the phone was told there was no Ultra
# theme (identification 477 bytes, not 492) and closed the session after 130 ms.
# Runs the shipped functions from the template against a fake $R/$OM.
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
SRC=${1:-$ROOT/templates/iap2_bridge.sh.in}
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
fail() { echo "FAIL: $*"; exit 1; }

OM=$TMP/om; R=$TMP/run; B=$TMP/b; USB_WIFI=$TMP/none; CHANMON=$TMP/chanmon; LOG=$TMP/log
mkdir -p "$OM/iap2" "$R" "$B" "$TMP/net" "$TMP/nosys/net/ipv6/conf/wlan0" "$TMP/nosys/net/core"
echo '{"Device Address": "AA:BB:CC:DD:EE:FE"}' > "$TMP/VBTConfig.json"
echo "aa:bb:cc:dd:ee:ff" > "$TMP/net/address"
echo "bplist00 description" > "$OM/iap2/vspi.bplist"
: > "$OM/iap2/vs_listen"; : > "$OM/iap2/vs_ultra"

for f in ids_commit ids_ready write_ids ap_finish aa_env_ready start_iap2bt vs_wait; do
	awk -v n="$f" 'index($0, n "(){") == 1 { on = 1 } on { print } on && /^}/ { exit }' "$SRC"
done | sed "s|/sys/class/net/wlan0/|$TMP/net/|g; s|/app/data/vbt/|$TMP/|g; s|/proc/sys/|$TMP/nosys/|g" > "$TMP/fns.sh"
grep -q '^write_ids' "$TMP/fns.sh" || fail "write_ids not found in $SRC"
grep -q '^ap_finish' "$TMP/fns.sh" || fail "ap_finish not found in $SRC"

STICK=""
L() { echo "$*" >> "$LOG"; }
R_() { :; }
usb_mounts() { [ -z "$STICK" ] || echo "$STICK"; }
chsmack() { :; }
refresh_vbt_name() { _vbt_name=Elantra; _vbt_custom=""; }
# `iap2vs describe` takes over a second on a booting unit: that is what made the gap wide
vs_info() { sleep 1; cp "$OM/iap2/vspi.bplist" "$1"; }
. "$TMP/fns.sh"

# --- 1. first staging ---
write_ids
for f in cpaac.vspi cpaac.ultra cpaac.dock cpaac.ids; do [ -f "$R/$f" ] || fail "$f not staged"; done
grep -qx 'enabledFeatures=iAPChannel,vehicleStateProtocol,altScreen,uiSync' "$R/cpaac.ids" || fail "enabledFeatures: $(cat "$R/cpaac.ids")"
grep -qx 'deviceID=AA:BB:CC:DD:EE:FF' "$R/cpaac.ids" || fail "deviceID"
grep -qx 'bluetoothID=AA:BB:CC:DD:EE:FE' "$R/cpaac.ids" || fail "bluetoothID"

# --- 2. a refresh leaves no gap ---
: > "$TMP/watching"
( while [ -f "$TMP/watching" ]; do
	for f in cpaac.vspi cpaac.ultra cpaac.dock cpaac.ids; do [ -s "$R/$f" ] || [ "$f" = cpaac.ultra ] && [ -f "$R/$f" ] || echo "$f" >> "$TMP/gaps"; done
  done ) &
w=$!
write_ids
rm -f "$TMP/watching"; wait "$w"
[ ! -s "$TMP/gaps" ] || fail "missing during a refresh: $(sort "$TMP/gaps" | uniq -c | tr '\n' ' ')"
[ -z "$(ls -d "$R"/ids.stage.* 2>/dev/null)" ] || fail "staging directory left behind"

# --- 3. what is switched off goes away; the fallback flag is cleared as before ---
: > "$R/cpaac.ultra.backoff"; : > "$OM/iap2/vs_apps"
write_ids
[ ! -e "$R/cpaac.ultra" ] && [ -f "$R/cpaac.apps" ] || fail "Ultra -> Apps switch"
[ ! -e "$R/cpaac.ultra.backoff" ] || fail "cpaac.ultra.backoff kept"
rm -f "$OM/iap2/vs_apps" "$OM/iap2/vs_listen"
write_ids
for f in cpaac.vspi cpaac.ultra cpaac.apps cpaac.dock; do [ ! -e "$R/$f" ] || fail "$f kept with vehicle state off"; done
grep -qx 'enabledFeatures=iAPChannel' "$R/cpaac.ids" || fail "enabledFeatures with vehicle state off"

# --- 4. stick marker iap2_noids: no IDs, the audio markers still apply ---
STICK=$TMP/stick; mkdir -p "$STICK"; : > "$STICK/iap2_noids"; : > "$STICK/iap2_opus48"
write_ids
[ ! -e "$R/cpaac.ids" ] && [ -f "$R/cpaac.opus48" ] || fail "iap2_noids / iap2_opus48"
STICK=""; : > "$OM/iap2/vs_listen"

# --- at boot the hotspot does not wait for iap2vs; the first refresh of the same files does ---
BLOG=$TMP/blog; CONF=$TMP/conf
printf '#!/bin/sh\n' > "$B/iap2bt"; chmod +x "$B/iap2bt"
command -v setsid > /dev/null || setsid() { "$@"; }
start_vs() { sleep 1; echo vs >> "$TMP/vs"; }
: > "$TMP/vs"; BOOT_VS_BG=1; start_iap2bt; BOOT_VS_BG=""
[ ! -s "$TMP/vs" ] || fail "start_iap2bt waited for iap2vs at boot"
vs_wait; [ -s "$TMP/vs" ] || fail "vs_wait did not wait for iap2vs"
vs_wait
: > "$TMP/vs"; start_iap2bt; [ -s "$TMP/vs" ] || fail "outside boot start_iap2bt returns before iap2vs is up"

# --- 5. ap_finish: ready first when the IDs are already right, after write_ids otherwise ---
for f in ap_fw_up ensure_ll6 dhcp_up ap_creds wl_ap_report radio_report power_save_off chanim_apply kill_pidfile start_ap_keeper wpa_st iw ip; do eval "$f() { :; }"; done
diag_wanted() { return 1; }
write_aa_env() { [ -z "${SHOW_ENV:-}" ] || echo env >> "$TMP/order"; }
ap_ready_set() { echo ready >> "$TMP/order"; }
write_ids() { echo ids >> "$TMP/order"; }
order() { : > "$TMP/order"; ap_finish; tr '\n' ' ' < "$TMP/order"; }
ids() { printf 'deviceID=%s\nenabledFeatures=iAPChannel,vehicleStateProtocol\n' "$1" > "$R/cpaac.ids"; }
rm -f "$R/cpaac.ids"
[ "$(order)" = "ids ready " ] || fail "no IDs staged: ready before write_ids"
ids AA:BB:CC:DD:EE:FF; echo x > "$R/cpaac.vspi"
[ "$(order)" = "ready ids " ] || fail "same IDs staged: ap.ready still waits for write_ids"
ids 11:22:33:44:55:66
[ "$(order)" = "ids ready " ] || fail "another adapter's MAC staged: ready before write_ids"
ids AA:BB:CC:DD:EE:FF; rm -f "$R/cpaac.vspi"
[ "$(order)" = "ids ready " ] || fail "no vehicle description: ready before write_ids"

# --- 6. at boot the saved AP config is on air and aa.env was staged from it: ready before both refreshes ---
SHOW_ENV=1; ids AA:BB:CC:DD:EE:FF; echo x > "$R/cpaac.vspi"
printf 'network={\n  ssid="My Car"\n  psk="made up pass"\n}\n' > "$R/5g.conf"; echo "$R/5g.conf" > "$R/ap_conf"
env_file() { printf 'ssid=%s\npsk=%s\nbssid=%s\nip=10.42.0.1\n' "$1" "$2" "$3" > "$R/aa.env"; }
env_file "My Car" "made up pass" aa:bb:cc:dd:ee:ff
AP_SAVED=1; [ "$(order)" = "ready env ids " ] || fail "saved AP, same aa.env: ready waits"
AP_SAVED=""; [ "$(order)" = "env ready ids " ] || fail "AP not from the saved config: ready before aa.env"
AP_SAVED=1
env_file "My Car" "old pass" aa:bb:cc:dd:ee:ff; [ "$(order)" = "env ready ids " ] || fail "other password in aa.env"
env_file "My Ca." "made up pass" aa:bb:cc:dd:ee:ff; [ "$(order)" = "env ready ids " ] || fail "other name in aa.env"
env_file "My Car" "made up pass" 11:22:33:44:55:66; [ "$(order)" = "env ready ids " ] || fail "other adapter in aa.env"
rm -f "$R/aa.env"; [ "$(order)" = "env ready ids " ] || fail "no aa.env"

# --- 7. SoftAP tuning (chanim_apply) runs BEFORE ap.ready, while diagnostic readbacks (wl_ap_report) run AFTER ---
env_file "My Car" "made up pass" aa:bb:cc:dd:ee:ff
chanim_apply() { echo tune >> "$TMP/order"; }
wl_ap_report() { echo report >> "$TMP/order"; }
radio_report() { echo radio >> "$TMP/order"; }
[ "$(order)" = "tune ready env ids radio report " ] || fail "chanim_apply must precede ready, the reports follow ids: $(order)"

# --- 8. before ap.ready the radio is only set, not read back; the CarPlay element built for the beacon is reused ---
for f in chanim_apply radio_report power_save_off usb_mounts; do
	awk -v n="$f" 'index($0, n "(){") == 1 { on = 1 } on { print } on && /^}/ { exit }' "$SRC"
done > "$TMP/radio.sh"
. "$TMP/radio.sh"
cat > "$TMP/wl" <<'EOS'
#!/bin/sh
shift 2; echo "wl $*" >> "${0%/*}/calls"
EOS
chmod +x "$TMP/wl"
wl_native_bin() { echo "$TMP/wl"; }; wl_() { "$TMP/wl" -i wlan0 "$@"; }; wl() { :; }
ampdu_lowlat_wanted() { return 0; }; ampdu_txaggr_off_wanted() { return 0; }; ampdu_tid_off_wanted() { return 1; }
cpie_wanted() { return 0; }; chanim_wanted() { return 0; }; on_5g() { return 0; }
carplay_ie_meta() { _cp_mfg=Hyundai; _cp_model=Elantra; echo meta >> "$TMP/calls"; }
carplay_ie_subtlvs() { echo built >> "$TMP/calls"; echo 00020021aa; }
iw() { case "$*" in *get*) echo "iw get" >> "$TMP/calls" ;; esac; }
_ve_is5=1; _ves=6b03000a01dd0800a04000020021bb
: > "$TMP/calls"; power_save_off; chanim_apply
grep -q '^wl add_ie 7 8 00:A0:40 00020021bb$' "$TMP/calls" || fail "the element of the beacon is not reused: $(cat "$TMP/calls")"
grep -q '^wl chanim_mode 0$' "$TMP/calls" || fail "channel mitigation not turned off"
! grep -E '^(built|meta|iw get|wl chanspec|wl chanim_mode)$' "$TMP/calls" || fail "work for the log before ap.ready"
: > "$TMP/calls"; radio_report
grep -q '^meta$' "$TMP/calls" && grep -q '^wl chanspec$' "$TMP/calls" && grep -q 'carplay_ie: .*len=8,' "$LOG" || fail "radio_report: $(cat "$TMP/calls")"
_ve_is5=0; : > "$TMP/calls"; chanim_apply
grep -q '^wl add_ie 7 8 00:A0:40 00020021aa$' "$TMP/calls" || fail "element for the other band reused"
_ve_is5=1; _ves=6b03000a01; : > "$TMP/calls"; chanim_apply
grep -q '^built$' "$TMP/calls" || fail "no CarPlay element in the beacon, and none built"

# --- 9. sticks are found without starting a process ---
MOUNTS=$TMP/mounts
cat > "$MOUNTS" <<'EOS'
/dev/a / ext4 ro 0 0
/dev/b /media/usb/1/AB\040C vfat rw 0 0
/dev/c /mnt/usb vfat rw 0 0
/dev/d /run/media/x vfat rw 0 0
/dev/e /rw_data/media/usb ext4 rw 0 0
EOS
usb_mounts > "$TMP/found"
printf '%s\n' '/media/usb/1/AB\040C' /mnt/usb /run/media/x > "$TMP/want"
(PATH=/nonexistent; usb_mounts) | cmp -s - "$TMP/want" || fail "usb_mounts: $(cat "$TMP/found")"

echo "boot-ids: receiver files never missing, ap.ready order right"
