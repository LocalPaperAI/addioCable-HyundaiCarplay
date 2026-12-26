#!/bin/sh
# tests/carplay-ie.sh - Verify Apple MFi Wireless CarPlay Vendor IE (OUI 00:A0:40) + IEEE 802.11u
# Vehicular Interworking IE (0x6B = 6b:03:00:0a:01) generation across 5 GHz (0x0021), 2.4 GHz
# (0x0022), Kia EV6 vs Hyundai IONIQ 6 sub-TLVs, saved boot-ap.conf upgrades, Broadcom AssocResp
# add_ie 4 injection, no_cpie opt-out, and Android-Auto-only omission (#34).
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
SRC=${1:-$ROOT/templates/iap2_bridge.sh.in}
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

OM=$TMP/om; R=$TMP/run; B=$TMP/b; USB_WIFI=$TMP/none
WPA_CTRL=$R/wpa_ctrl; OWNER_AP_CONF=$TMP/no_owner_ap.conf
BOOTAP=$OM/iap2/boot-ap.conf; LOG=$TMP/log
DEFAULT_SSID=Hyundai-CarPlay; SSID=Hyundai-CarPlay; PSK=TestPass-12345; AP_COUNTRY=DK
IAP2_VBT_CONF=$TMP/VBTConfig.json
IAP2_WLAN_ADDR_FILE=$TMP/wlan0_address
VBT_CONF=$IAP2_VBT_CONF
WLAN_ADDR_FILE=$IAP2_WLAN_ADDR_FILE
export IAP2_VBT_CONF IAP2_WLAN_ADDR_FILE
mkdir -p "$OM/iap2" "$R" "$B"

for fn in vbt_name vbt_custom_name vbt_model_ssid refresh_vbt_name \
          mode_of cpie_plain mac_hex p2p_disabled_wanted band_24_wanted no_vht_wanted ht40_only_wanted \
          ap_idle_opt cpie_wanted cpie_str_hex carplay_ie_meta carplay_ie_subtlvs carplay_ap_vendor_elems \
          conf_24 conf_5 wireless_mode ap_up_saved chanim_apply radio_report; do
  awk -v n="$fn" 'index($0, n "(){") == 1 { on = 1 } on { print } on && /^}/ { exit }' "$SRC"
done > "$TMP/fns.sh"

for fn in carplay_ap_vendor_elems conf_24 conf_5 ap_up_saved chanim_apply radio_report; do
  grep -q "^${fn}()" "$TMP/fns.sh" || fail "missing $fn in extracted functions"
done

STICK=""
L() { printf '%s\n' "$*" >> "$LOG"; }
R_() { :; }
usb_mounts() { [ -z "$STICK" ] || echo "$STICK"; }
ap_pids() { :; }
ip() { :; }
wl() { :; }
wl_() { echo "ok"; }
ap_start() { :; }
wait_ap() { return 0; }
ap_brief() { echo "mode=AP state=COMPLETED"; }
ampdu_lowlat_wanted() { return 1; }
chanim_wanted() { return 1; }
on_5g() { return 0; }

MOCK_WL=$TMP/mock_wl
cat > "$MOCK_WL" <<'EOF'
#!/bin/sh
echo "$*" >> "${MOCK_WL_CALLS:?}"
case "$*" in
  *" vndr_ie")
    cat "${MOCK_VNDR_OUT:?}" 2>/dev/null || true
    ;;
  *" add_ie "*)
    echo "00:a0:40 added" > "${MOCK_VNDR_OUT:?}"
    ;;
esac
EOF
chmod +x "$MOCK_WL"
wl_native_bin() { echo "$MOCK_WL"; }

. "$TMP/fns.sh"

# --- 1. Kia EV6 on 5 GHz (flags 0x0021, Kia, EV6, OUI 6c:d6:8a, BT + Wi-Fi MACs) ---
cat > "$VBT_CONF" <<'EOF'
{"Default Device Name": "EV6", "Device Name": "EV6", "Device Address": "28:0F:EB:11:22:33"}
EOF
echo "a4:c3:f0:44:55:66" > "$WLAN_ADDR_FILE"

c5=$(conf_5 5745 owner)
ve5=$(sed -n 's/^ap_vendor_elements=//p' "$c5")
[ -n "$ve5" ] || fail "5g-wpa_ap.conf missing ap_vendor_elements"

python3 - "$ve5" <<'PY'
import sys
raw = bytes.fromhex(sys.argv[1])
# 1) 802.11u Vehicular Interworking IE: 6b 03 00 0a 01
assert raw[:5] == bytes([0x6B, 0x03, 0x00, 0x0A, 0x01]), f"bad 802.11u IE: {raw[:5].hex()}"
# 2) Apple MFi CarPlay Vendor IE: dd <len> 00 a0 40 <sub-TLVs>
assert raw[5] == 0xDD, f"expected 0xDD vendor IE, got {raw[5]:#x}"
dd_len = raw[6]
assert dd_len == len(raw) - 7, f"0xDD len mismatch: {dd_len} vs {len(raw) - 7}"
assert raw[7:10] == bytes([0x00, 0xA0, 0x40]), f"bad Apple CarPlay OUI: {raw[7:10].hex()}"
sub = raw[10:]
tlvs = {}
i = 0
while i < len(sub):
    t, l = sub[i], sub[i + 1]
    tlvs[t] = sub[i + 2 : i + 2 + l]
    i += 2 + l
assert i == len(sub), "trailing bytes in sub-TLVs"
assert tlvs[0x00] == b"\x00\x21", f"expected 5 GHz CarPlay flags 0x0021, got {tlvs.get(0x00)}"
assert tlvs[0x01] == b"EV6", f"bad dev name: {tlvs.get(0x01)}"
assert tlvs[0x02] == b"Kia", f"bad manufacturer: {tlvs.get(0x02)}"
assert tlvs[0x03] == b"EV6", f"bad model: {tlvs.get(0x03)}"
assert tlvs[0x04] == bytes([0x6C, 0xD6, 0x8A]), f"bad HU OUI: {tlvs.get(0x04)}"
assert tlvs[0x06] == bytes.fromhex("280feb112233"), f"bad BT MAC: {tlvs.get(0x06)}"
assert tlvs[0x07] == bytes.fromhex("a4c3f0445566"), f"bad Wi-Fi MAC: {tlvs.get(0x07)}"
PY

# --- 2. Hyundai IONIQ 6 on 2.4 GHz (flags 0x0022, Hyundai, IONIQ 6, custom BT name) ---
cat > "$VBT_CONF" <<'EOF'
{"Default Device Name": "IONIQ 6", "Device Name": "My IONIQ 6", "Device Address": "AA:BB:CC:12:34:56"}
EOF
c24=$(conf_24)
ve24=$(sed -n 's/^ap_vendor_elements=//p' "$c24")
[ -n "$ve24" ] || fail "wpa_ap.conf missing ap_vendor_elements"

python3 - "$ve24" <<'PY'
import sys
raw = bytes.fromhex(sys.argv[1])
assert raw[:5] == bytes([0x6B, 0x03, 0x00, 0x0A, 0x01])
assert raw[6] == len(raw) - 7
assert raw[7:10] == bytes([0x00, 0xA0, 0x40])
sub = raw[10:]
tlvs, i = {}, 0
while i < len(sub):
    t, l = sub[i], sub[i + 1]
    tlvs[t] = sub[i + 2 : i + 2 + l]
    i += 2 + l
assert tlvs[0x00] == b"\x00\x22", f"expected 2.4 GHz CarPlay flags 0x0022, got {tlvs.get(0x00)}"
assert tlvs[0x01] == b"My IONIQ 6", f"bad custom dev name: {tlvs.get(0x01)}"
assert tlvs[0x02] == b"Hyundai", f"bad manufacturer: {tlvs.get(0x02)}"
assert tlvs[0x03] == b"IONIQ 6", f"bad model: {tlvs.get(0x03)}"
PY

# --- 3. Upgrade path: legacy boot-ap.conf without ap_vendor_elements gets refreshed on fast boot ---
cat > "$BOOTAP" <<'EOF'
country=DK
p2p_disabled=1
ctrl_interface=/var/run/wpa_supplicant
ap_scan=2
network={
    ssid="IONIQ6-CarPlay"
    mode=2
    frequency=5745
    key_mgmt=WPA-PSK
    proto=RSN
    pairwise=CCMP
    psk="TestPass-12345"
}
EOF
ap_up_saved || fail "ap_up_saved failed"
grep -q '^ap_vendor_elements=6b03000a01dd' "$R/5g-wpa_ap.conf" || fail "ap_up_saved did not inject 5 GHz ap_vendor_elements"
[ "$(grep -c '^ap_vendor_elements=' "$R/5g-wpa_ap.conf")" -eq 1 ] || fail "duplicate ap_vendor_elements lines"

# --- 4. Broadcom chanim_apply injects AssocResp (pktflag 4) when Beacon/ProbeRsp already have 00:a0:40 ---
export MOCK_WL_CALLS=$TMP/wl.calls MOCK_VNDR_OUT=$TMP/vndr.out
echo "00:a0:40 present in beacon/prbrsp" > "$MOCK_VNDR_OUT"
: > "$MOCK_WL_CALLS"; : > "$LOG"
chanim_apply
radio_report
grep -q 'add_ie 4 [0-9][0-9]* 00:A0:40 00020021' "$MOCK_WL_CALLS" || fail "expected add_ie 4 for AssocResp: $(cat "$MOCK_WL_CALLS")"
grep -q 'carplay_ie: 802.11u vehicular (6b03000a01) + Apple CarPlay (00:A0:40, flags=0x0021(5G), mfg=Hyundai' "$LOG" || fail "missing carplay_ie log"
! grep -qiE 'aabbcc123456|a4c3f0445566' "$LOG" || fail "raw MAC leaked into boot log"

# --- 5. Opt-out marker (no_cpie) and Android-Auto-only mode omit ap_vendor_elements ---
: > "$OM/iap2/no_cpie"
c5_off=$(conf_5 5745 owner)
! grep -q '^ap_vendor_elements=' "$c5_off" || fail "no_cpie did not suppress ap_vendor_elements"
ap_up_saved || fail "ap_up_saved with no_cpie failed"
! grep -q '^ap_vendor_elements=' "$R/5g-wpa_ap.conf" || fail "no_cpie did not strip ap_vendor_elements from saved conf"
rm -f "$OM/iap2/no_cpie"

echo "mode=aa" > "$OM/iap2/mode.conf"
c5_aa=$(conf_5 5745 owner)
grep -q '^ap_vendor_elements=6b03000a01$' "$c5_aa" || fail "mode=aa should emit 802.11u vehicular IE (6b03000a01) without Apple CarPlay 00a040 IE: $(grep '^ap_vendor_elements=' "$c5_aa" || true)"
grep -q '^    ap_max_inactivity=86400$' "$c5_aa" || fail "missing ap_max_inactivity=86400 in 5g-wpa_ap.conf"
rm -f "$OM/iap2/mode.conf"

# --- names: the shell's own conversion and the filter for other characters give the same bytes ---
hex_of() { printf '%s' "$1" | od -An -v -tx1 | tr -d ' \n\t'; }
for n in "IONIQ 5" "EV6" "i30" "My-Car_1.0" "ABCDEFGHIJKLMNOPQRSTUVWXYZ abcde"; do
  [ "$(cpie_str_hex "$n")" = "$(hex_of "$n")" ] || fail "cpie_str_hex '$n': $(cpie_str_hex "$n")"
done
[ "$(cpie_str_hex 'A*[b]"$c')" = "$(hex_of 'A*[b]"$c')" ] || fail "cpie_str_hex, punctuation"
[ "$(cpie_str_hex '1234567890123456789012345678901234567890')" = "$(hex_of 12345678901234567890123456789012)" ] || fail "cpie_str_hex, more than 32 characters"
[ -z "$(cpie_str_hex '')" ] || fail "cpie_str_hex, empty"
mac_hex "AA:0b:CC:1d:EE:ff"; [ "$_mh" = aa0bcc1deeff ] || fail "mac_hex: $_mh"
mac_hex ""; [ -z "$_mh" ] || fail "mac_hex, empty"

# --- wireless mode: line ends, spaces, first value wins, no newline at the end ---
for m in 'mode=both' ' mode= both ' '# x\nmode=both\r\nmode=aa' 'x=1\nmode=ALL\n'; do
  printf "$m" > "$OM/iap2/mode.conf"; [ "$(wireless_mode)" = both ] || fail "wireless_mode '$m': $(wireless_mode)"
done
printf 'nomode=both\n' > "$OM/iap2/mode.conf"; [ "$(wireless_mode)" = carplay ] || fail "wireless_mode without a mode line"
rm -f "$OM/iap2/mode.conf"; [ "$(wireless_mode)" = carplay ] || fail "wireless_mode without a file"

# --- processes started to build the element at boot: each costs ~60 ms there and the phone waits ---
cat > "$VBT_CONF" <<'EOF'
{"Default Device Name": "Elantra", "Device Name": "SOUL", "Device Address": "AA:BB:CC:DD:EE:FE"}
EOF
echo "aa:bb:cc:dd:ee:ff" > "$WLAN_ADDR_FILE"; echo "mode=both" > "$OM/iap2/mode.conf"
refresh_vbt_name; want=$(carplay_ap_vendor_elems 1)
mkdir "$TMP/count"
for c in tr sed cut head od cat awk grep; do
  printf '#!/bin/sh\necho %s >> "%s"\nexec %s "$@"\n' "$c" "$TMP/execs" "$(command -v "$c")" > "$TMP/count/$c"; chmod +x "$TMP/count/$c"
done
: > "$TMP/execs"; _vbt_fresh=1
got=$(PATH=$TMP/count:$PATH; carplay_ap_vendor_elems 1)
[ "$got" = "$want" ] || fail "element with the names already read: $got, not $want"
n=$(wc -l < "$TMP/execs" | tr -d ' ')
[ "$n" -le 5 ] || fail "$n processes to build the CarPlay element"

echo "carplay-ie: ok"
