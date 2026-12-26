#!/bin/sh
# Shared reports must not hold the Wi-Fi password, phone name or VIN in any form the logs use.
# All values are made up.
set -eu
cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
om="$tmp/om"; run="$tmp/run"; usb="$tmp/usb"
mkdir -p "$om/iap2" "$om/history/prev-1/last-session" "$run" "$usb/scripts" "$tmp/log_data/BT"
hex(){ printf '%s' "$1" | od -An -v -tx1 | tr -d ' \n'; }
PSK='MadeUp-Pass42'; OLD='Older pass 77'; NAME='Testers iPhone'
echo "$PSK" > "$om/iap2/ap.psk"
printf 'ssid=IONIQ6-CarPlay\npassphrase=%s\n' "$OLD" > "$om/iap2/boot.conf"
head=ff5a0060400101010040400040"5703"
cat > "$om/iap2bt.log" <<LOG
[    1.000] TX len=96 $head$(hex "IONIQ6-CarPlay")$(hex "MadeUp-Pa")..
[    1.100] RX ch=1 ls=0x0001 ev=0 len=60 $(hex "$NAME")..
[    1.200] TX len=20 ff5a0014400101010040400006ea00..
[    1.300] TX len=9 
SETUP request #1 (90 bytes binary plist):
bplist-hex: 62706c6973743030$(hex "$NAME")
  iap2sock rx len=64 $(hex "$NAME")
AP credentials: ssid='IONIQ6-CarPlay' passphrase 13 chars 'Ma...' from store
other dump $(hex "$PSK") $(hex "$OLD" | tr a-f A-F) $PSK
nav road[Secret Oak St]
vin KM8ABCDEFGH123456 U5YABCDEFGH123456 KMHABCDEFGH123456
12:42:35.2917  TX   0x34  fd ff ff ff ff ff ff ff
12:43:10.0001  TX   0x6e7  10 14 53 65 63 72 65 74
12:43:10.0002  TX   0x49b  10 14 53 65 63 72 65 74
backtrace ip=0x7f1234567890 sp=0x7fff12345678 bt_mac=0xAABBCCDDEEFF Device ID is 0x112233445566
[[BSA][btm_acl.c:510] btm_acl_removed: ACL Removed - RemBdAddr: a1b2c3d4e5f6]
bd_addr=0xA1B2C3D4E5F6 BdAddr a1b2c3d4e5f6
ap_vendor_elements=6b03000a01dd2200a040000200210606aabbccddeeff0706112233445566
    inet6 fe80::1234:56ff:fe78:9abc/64 scope link tentative
link-local: fe80::a34:5ff:fe08:c%wlan0 peer [fe80::aaaa:bbbb:cccc:dddd]:7000
  1: 000080FE00000000FF563412BC9A78FE:1B58 000080FE00000000FF563412BC9A78FE:C001 01
uuid 669A0C20-0008-F4BD-E611-CB52007AE14D BdAddr: a1b2c3d4e5f60718 build_001_260812221718/x
LOG
cp "$om/iap2bt.log" "$om/history/prev-1/last-session/iap2bt.log"
cp "$om/iap2bt.log" "$tmp/log_data/BT/vbt1.log"
echo "$PSK" > "$tmp/log_data/BT/btsnoop_hci.log"
clean(){
    ! grep -rqiE "$PSK|$OLD|$(hex MadeUp)|$(hex Older)|$NAME|$(hex Testers)|Secret Oak|53 65 63 72 65 74|'Ma\.\.\.'|(KM8|U5Y|KMH)ABC" "$@"
}
# The check itself must see the secrets in the raw log.
if clean "$om/iap2bt.log"; then echo "test is blind"; exit 1; fi

export COLLECT_RW_OM="$om" COLLECT_RUN_DIR="$run" COLLECT_LOG_DATA="$tmp/log_data"
sh scripts/collect_logs.sh --redact-stdin < "$om/iap2bt.log" > "$tmp/out"
clean "$tmp/out"
grep -q '^ap_vendor_elements=<CARPLAY-IE-REDACTED>$' "$tmp/out"
# Still useful: message ids, lengths and the car's own AP name.
grep -q "TX len=96 $head<HEX-REDACTED>" "$tmp/out"
grep -q 'TX len=20 ff5a0014400101010040400006ea00\.\.$' "$tmp/out"
grep -q "ssid='IONIQ6-CarPlay' passphrase 13 chars from store" "$tmp/out"
# 48-bit x86_64 pointers must be preserved, while explicit 12-hex MAC/device IDs are masked.
grep -q 'backtrace ip=0x7f1234567890 sp=0x7fff12345678' "$tmp/out"
grep -q 'bt_mac=0xAABBCCxxxxFF Device ID is 0x112233xxxx66' "$tmp/out"
! grep -qiE 'AABBCCDDEEFF|112233445566' "$tmp/out"
# The Bluetooth stack logs the phone's address without separators.
grep -q 'ACL Removed - RemBdAddr: a1b2c3xxxxf6\]$' "$tmp/out"
grep -q '^bd_addr=0xA1B2C3xxxxF6 BdAddr a1b2c3xxxxf6$' "$tmp/out"
grep -q 'E611-CB52007AE14D BdAddr: a1b2c3d4e5f60718 build_001_260812221718/x$' "$tmp/out"
# An IPv6 link-local address made from the MAC gives the whole MAC away; other addresses stay.
grep -q 'inet6 fe80::1234:56ff:fexx:xxxx/64 scope link tentative$' "$tmp/out"
grep -q '^link-local: fe80::a34:5ff:fexx:xxxx%wlan0 peer \[fe80::aaaa:bbbb:cccc:dddd\]:7000$' "$tmp/out"
grep -q '^  1: 000080FE00000000xxxxxxxxxxxxxxxx:1B58 000080FE00000000xxxxxxxxxxxxxxxx:C001 01$' "$tmp/out"
[ "$(wc -l < "$tmp/out")" -eq "$(wc -l < "$om/iap2bt.log")" ]

# flight-box: every file on the stick is filtered, and raw packet captures stay in the car.
sed -e "s|^OM=.*|OM=$om|" -e "s|^R=.*|R=$run|" -e "s|/log_data/|$tmp/log_data/|g" \
    scripts/flight_collect.sh > "$usb/scripts/flight_collect.sh"
cp scripts/collect_logs.sh "$usb/scripts/"
sh "$usb/scripts/flight_collect.sh" "$usb" > /dev/null 2>&1
find "$usb/flight-logs" -path '*/om/iap2bt.log' | grep -q .
find "$usb/flight-logs" -path '*/last-session/iap2bt.log' | grep -q .
find "$usb/flight-logs" -name vbt1.log | grep -q .
[ -z "$(find "$usb/flight-logs" -name '*snoop*')" ]
clean "$usb/flight-logs" "$usb/FLIGHT-SUMMARY.txt"
# Without the filter nothing is written.
rm -rf "$usb/scripts/collect_logs.sh" "$usb/flight-logs"
if sh "$usb/scripts/flight_collect.sh" "$usb" > /dev/null 2>&1; then exit 1; fi
[ ! -e "$usb/flight-logs" ]
echo "redact: ok"
