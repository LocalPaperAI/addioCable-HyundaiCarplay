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
          ht40_only_wanted ap_idle_opt ap_conf_plain ap_start cpie_wanted cpie_str_hex carplay_ie_meta carplay_ie_subtlvs \
          carplay_ap_vendor_elems vehicular_ie_wanted mode_of cpie_plain mac_hex conf_24 conf_5 wireless_mode ap_up_saved; do
    awk -v n="$fn" 'index($0, n "(){") == 1 { on = 1 } on { print } on && /}[[:space:]]*$/ && (/^}/ || index($0, n "(){") == 1) { exit }' "$SRC"
done | sed "s|/usr/sbin/wpa_supplicant|$TMP/wpa|" > "$TMP/fns.sh"
L() { :; }; R_() { :; }; usb_mounts() { :; }; ap_pids() { :; }; ip() { :; }; wl() { echo ok; }
wait_ap() { return 0; }; ap_brief() { :; }; apply_wl_ap_pre() { :; }
. "$TMP/fns.sh"
# stands in for wpa_supplicant: like the real one it refuses a file with a line it does not know
cat > "$TMP/wpa" <<'EOS'
#!/bin/sh
for a; do f=$a; done
echo "$f" >> "${0%/*}/started"
! grep -q '^new_option=' "$f" || { echo "Line 1: unknown global field 'new_option=1'."; exit 255; }
EOS
chmod +x "$TMP/wpa"

real_check() {   # real_check <what> <file>
    if [ -n "${WPA_SUPPLICANT:-}" ]; then
        # The interface does not exist: the file is read first, so only its errors count
        timeout 5 "$WPA_SUPPLICANT" -D wired -i nosuchif0 -c "$2" > "$TMP/wpa.out" 2>&1 || :
        ! grep -E '^Line |Failed to read or parse' "$TMP/wpa.out" || fail "$1: refused by wpa_supplicant"
    fi
}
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
    real_check "$1" "$2"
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
# A config that is refused: the hotspot starts without the extras, with the same name, password and channel
c=$(conf_5 5745 owner); echo "$c" > "$R/ap_conf"
: > "$TMP/started"; ap_start > /dev/null
[ "$(cat "$TMP/started")" = "$c" ] || fail "a good config is not started exactly once: $(cat "$TMP/started")"
{ echo new_option=1; cat "$c"; } > "$TMP/bad" && mv "$TMP/bad" "$c"
: > "$TMP/started"; ap_start > "$TMP/out"
[ "$(tail -n 1 "$TMP/started")" = "$R/plain-wpa_ap.conf" ] || fail "no second try with a plain config"
grep -q 'unknown global field' "$TMP/out" || fail "the reason is not in the log"
[ "$(cat "$R/ap_conf")" = "$c" ] || fail "the plain config became the chosen one"
for k in ssid psk frequency mode key_mgmt; do
    [ "$(grep "^    $k=" "$c")" = "$(grep "^    $k=" "$R/plain-wpa_ap.conf")" ] || fail "plain config: $k differs"
done
! grep -E 'new_option|vendor|p2p|inactivity' "$R/plain-wpa_ap.conf" || fail "the plain config still has extras"
real_check "plain" "$R/plain-wpa_ap.conf"
echo "ap-conf: ok ($n configurations)"
