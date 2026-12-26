#!/bin/sh
# tests/ap-conf.sh - wpa_supplicant 2.5 (the version in the car) refuses the whole file for one option it does
# not know at that place, and then there is no Wi-Fi for the phone at all. Every configuration the bridge
# writes may therefore only have known options, and each on the right side of network={}.
# With WPA_SUPPLICANT=/path/to/wpa_supplicant the files are also read by the real program (Linux).
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
SRC=${1:-$ROOT/templates/iap2_bridge.sh.in}
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

OM=$TMP/om; R=$TMP/run; B=$TMP/b; USB_WIFI=$TMP/none; LOG=$TMP/log
WPA_CTRL=$R/ctrl; OWNER_AP_CONF=$TMP/owner.conf; BOOTAP=$OM/iap2/boot-ap.conf
DEFAULT_SSID=Hyundai-CarPlay; SSID=Hyundai-CarPlay; PSK=TestPass-12345; AP_COUNTRY=DK
VBT_CONF=$TMP/VBTConfig.json; WLAN_ADDR_FILE=$TMP/wlan0_address
mkdir -p "$OM/iap2" "$R" "$B"
echo '{"Default Device Name": "Elantra", "Device Name": "", "Device Address": "02:00:00:11:22:33"}' > "$VBT_CONF"
echo 02:00:00:44:55:66 > "$WLAN_ADDR_FILE"
for fn in vbt_name vbt_custom_name vbt_model_ssid refresh_vbt_name p2p_disabled_wanted band_24_wanted no_vht_wanted \
          ht40_only_wanted ap_idle_opt cpie_wanted cpie_str_hex carplay_ie_meta carplay_ie_subtlvs \
          carplay_ap_vendor_elems vehicular_ie_wanted conf_24 conf_5 wireless_mode ap_up_saved; do
    awk -v n="$fn" 'index($0, n "(){") == 1 { on = 1 } on { print } on && /}[[:space:]]*$/ && (/^}/ || index($0, n "(){") == 1) { exit }' "$SRC"
done > "$TMP/fns.sh"
L() { :; }; R_() { :; }; usb_mounts() { :; }; ap_pids() { :; }; ip() { :; }; wl() { echo ok; }
ap_start() { :; }; wait_ap() { return 0; }; ap_brief() { :; }
. "$TMP/fns.sh"

n=0
check() {   # check <what> <file>
    n=$((n + 1))
    bad=$(awk '
        /^[[:space:]]*(#|$)/ { next }
        /^network=\{/ { net = 1; next }
        /^\}/ { net = 0; next }
        { k = $0; sub(/^[[:space:]]*/, "", k); sub(/=.*/, "", k) }
        !net && k !~ /^(country|ctrl_interface|ap_scan|p2p_disabled|ap_vendor_elements|p2p_go_ht40|p2p_go_vht)$/ { print "outside network={}: " k }
        net && k !~ /^(ssid|mode|frequency|key_mgmt|proto|pairwise|group|psk|ap_max_inactivity)$/ { print "in network={}: " k }' "$2")
    [ -z "$bad" ] || fail "$1: $bad"
    [ "$(grep -c '^    ap_max_inactivity=86400$' "$2")" = 1 ] || fail "$1: ap_max_inactivity is not in network={} once"
    if [ -n "${WPA_SUPPLICANT:-}" ]; then
        # The interface does not exist: the file is read first, so only its errors count
        timeout 5 "$WPA_SUPPLICANT" -D wired -i nosuchif0 -c "$2" > "$TMP/wpa.out" 2>&1 || :
        ! grep -E '^Line |Failed to read or parse' "$TMP/wpa.out" || fail "$1: refused by wpa_supplicant"
    fi
}
for mode in both aa; do
    echo "mode=$mode" > "$OM/iap2/mode.conf"
    rm -f "$OWNER_AP_CONF"
    check "2.4 GHz, $mode" "$(conf_24)"
    check "5 GHz, $mode" "$(conf_5 5745 owner)"
    # saved by a version that wrote no such option, by v1.2.60 (wrong place) and by this one
    c=$(conf_5 5745 owner); grep -v ap_max_inactivity "$c" > "$TMP/old"
    cp "$TMP/old" "$BOOTAP"; ap_up_saved; check "saved, old, $mode" "$R/5g-wpa_ap.conf"
    { echo ap_max_inactivity=86400; cat "$TMP/old"; } > "$BOOTAP"; ap_up_saved; check "saved by v1.2.60, $mode" "$R/5g-wpa_ap.conf"
    cp "$R/5g-wpa_ap.conf" "$BOOTAP"; ap_up_saved; check "saved again, $mode" "$R/5g-wpa_ap.conf"
    check "5 GHz alt, $mode" "$(conf_5 5180 alt)"
    printf 'ctrl_interface=/x\nap_scan=2\nnetwork={\n    ssid="Own"\n    mode=2\n    frequency=2437\n    key_mgmt=WPA-PSK\n    proto=RSN\n    pairwise=CCMP\n    psk="TestPass-12345"\n}\n' > "$OWNER_AP_CONF"
    check "owner's file, 2.4 GHz, $mode" "$(conf_24)"
    check "owner's file, 5 GHz, $mode" "$(conf_5 5745 owner)"
done
echo "ap-conf: ok ($n configurations)"
