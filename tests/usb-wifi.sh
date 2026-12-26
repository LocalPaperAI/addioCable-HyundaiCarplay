#!/usr/bin/env bash
# Test the packaged scripts with synthetic sysfs, never the host module loader.
set -eu
cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
tmp=$(cd "$tmp" && pwd -P)
trap 'rm -rf "$tmp"' EXIT
export LC_ALL=C
export REAL_SHA256=$(command -v sha256sum || true)
export PATH="$tmp/bin:$PATH"
mkdir -p "$tmp"/{bin,scripts,app/bin,app/lib,rw_data,tmp,sys/class/net,sys/bus/usb/devices}
cp scripts/preflight.sh "$tmp/scripts/"
cp scripts/probe-usb-wifi.sh "$tmp/payload.sh"
pkg=$tmp/iap2/usb-wifi
scripts/package-usb-wifi.sh "$pkg"
cd "$tmp"
export ROOT_PREFIX=$PWD
# Replace absolute paths only in disposable copies. Production has no test load switch.
for f in "$pkg/"*.sh; do
    sed -e "s|/sys|$PWD/sys|g" -e "s|/proc/modules|$PWD/modules|g" "$f" > "$f.tmp"
    mv "$f.tmp" "$f"
done
touch modules app/bin/vbtd-51 app/lib/libCarPlayAppFramework.so
ln -s "$PWD/app/bin/vbtd-51" tmp/vbtd
cat > bin/uname <<'SH'
#!/bin/sh
case "$1" in -m) echo x86_64;; *) echo "${KERNEL:-4.1.27-abl}";; esac
SH
cat > bin/sha256sum <<'SH'
#!/bin/sh
case "$1" in
    */vbtd-51) echo "${BT_HASH:-55e21d077082e97f56fb113a1d3b216c0f2e63aa02fc4cd754a6593bc6cec9e0}" ;;
    */vbtd-63) echo "${BT63_HASH:-c56b68fdd35b16b95688ab54a48ffb9f18034d925c057e86f8b9fe304f8b26b9}" ;;
    */libCarPlayAppFramework.so) echo "${FW_HASH:-e3603e6b0744cf07724cc5cc79ea01ea3d9207d7eaf37c544c7ce26536ecd7a2}" ;;
    */tmp/vbtd) echo "${TMPVBTD_HASH:-unknown}" ;;
    *) if [ -n "${REAL_SHA256:-}" ]; then "$REAL_SHA256" "$@"; else shasum -a 256 "$@"; fi ;;
esac
SH
printf '#!/bin/sh\nexit 1\n' > bin/pidof
printf '#!/bin/sh\nexit 0\n' > bin/modprobe
cat > bin/insmod <<'SH'
#!/bin/sh
echo "$*" >> inserted
mkdir -p sys/class/net/wlan0/phy80211
ln -s "$PWD/sys/bus/usb/devices/1/iface" sys/class/net/wlan0/device
SH
chmod +x bin/*
refuse(){ if "$@" > result 2>&1; then cat result; echo "unexpected success: $*"; exit 1; fi; }
preflight(){ sh scripts/preflight.sh > report && grep -q "$1" report; }
usb=sys/bus/usb/devices
radio(){ mkdir -p "$usb/$1"; echo "$2" > "$usb/$1/idVendor"; echo "$3" > "$usb/$1/idProduct"; }
# No adapter connected: the install proceeds and stages every supported driver family, so an
# adapter plugged in later can start at boot.
ndrivers=$(grep -c '  drivers/' "$pkg/etc/SHA256SUMS")
preflight 'ACTION NEEDED'
preflight 'no supported adapter connected'
preflight 'USB fallback'
sh "$pkg/usb-wifi.sh" status | grep -qx none
sh "$pkg/usb-wifi.sh" stage "$PWD/staged-none" | grep -q 'staged all supported drivers'
[ "$(find staged-none/drivers -type f | wc -l)" -eq "$ndrivers" ]
[ -f staged-none/firmware/rt2870.bin ]
rm -r staged-none
refuse env KERNEL=other sh "$pkg/usb-wifi.sh" stage "$PWD/staged-bad"
[ ! -e staged-bad/drivers/88x2bu.ko ]
# An unsupported adapter counts as none.
radio 1 1234 9999
preflight 'no supported adapter connected'
while read -r id mod drv; do
    radio 1 "${id%:*}" "${id#*:}"
    sh "$pkg/usb-wifi.sh" check | grep -q "$id $mod"
done < "$pkg/etc/usb-wifi"
radio 1 2357 012d
preflight 'USB fallback'
sh "$pkg/usb-wifi.sh" status | grep -qx '2357:012d 88x2bu'
refuse env KERNEL=other sh scripts/preflight.sh
refuse env BT_HASH=bad sh scripts/preflight.sh
rm tmp/vbtd
refuse sh scripts/preflight.sh
ln -s "$PWD/app/bin/vbtd-51" tmp/vbtd
radio 2 2357 012e
preflight 'more than one supported adapter connected'
sh "$pkg/usb-wifi.sh" status | grep -qx multiple
rm -r "$usb/2"
for bus in pci sdio; do
    d=sys/bus/$bus/devices/1
    mkdir -p "$d"
    if [ "$bus" = pci ]; then echo 0x14e4 > "$d/vendor"; echo 0x028000 > "$d/class"; else echo 0x02d0 > "$d/vendor"; fi
    preflight Broadcom
    refuse sh "$pkg/usb-wifi.sh" load DK
    rm -r "$d"
done
# EV6 vbtd-63: preflight accepts it via the ported receive-tap patch.
touch app/bin/vbtd-63
rm -f tmp/vbtd; ln -s "$PWD/app/bin/vbtd-63" tmp/vbtd
preflight 'bluetooth: vbtd-63 patch'
preflight 'USB fallback'
refuse env BT63_HASH=bad sh scripts/preflight.sh
# Update over a running install: the fast boot path left the bridge's patched vbtd-63 as a real file
# at /tmp/vbtd. Accept exactly that copy; refuse any other real file there.
rm -f tmp/vbtd; : > tmp/vbtd
export TMPVBTD_HASH=d5f692199a63c9374b47fa9a63c2277ef873d4b664c9c14cf62ec38d24478818
preflight "patched vbtd-63 is running"
preflight 'bluetooth: vbtd-63 patch'
refuse env BT63_HASH=bad sh scripts/preflight.sh
export TMPVBTD_HASH=7be165556713dcd7529638a597fc735c0e28d00e1d689c388d4b8a397c8a91dc
preflight "patched vbtd-51 is running"
export TMPVBTD_HASH=bad
refuse sh scripts/preflight.sh
grep -q 'requires a supported active Bluetooth daemon' result
unset TMPVBTD_HASH
# EV6 260820 vbtd-63 (8de06ef7...) + FAT32/texfat non-executable iap2/iap2bt (0644, #49) + update over running dynamic-patched vbtd-63:
rm -f tmp/vbtd; ln -s "$PWD/app/bin/vbtd-63" tmp/vbtd
cat > iap2/iap2bt <<'SH'
#!/bin/sh
[ "$1" = "patch-vbtd" ] && [ "$2" = "--verify" ] && [ -f "$3" ] && [ "${MOCK_VERIFY_FAIL:-0}" = "0" ]
SH
chmod 0644 iap2/iap2bt
[ ! -x iap2/iap2bt ]
BT_HASH=36276845dce4d3ff0e7236d30b6e011762f57a3333e22708b37ada248b630b16 \
FW_HASH=ac95ce65edf575d278f8d89ba4b7d054da28b623d83ccc6c745d489288fd1793 \
BT63_HASH=8de06ef7039c7d48c824419df20448e328525ef50f3ecd34b3bd348cbd5ae75b \
preflight 'bluetooth: vbtd-63 patch'
[ -z "$(ls tmp/.preflight-iap2bt.* 2>/dev/null || true)" ]
MOCK_VERIFY_FAIL=1 \
BT_HASH=36276845dce4d3ff0e7236d30b6e011762f57a3333e22708b37ada248b630b16 \
FW_HASH=ac95ce65edf575d278f8d89ba4b7d054da28b623d83ccc6c745d489288fd1793 \
BT63_HASH=8de06ef7039c7d48c824419df20448e328525ef50f3ecd34b3bd348cbd5ae75b \
refuse sh scripts/preflight.sh
grep -q 'failed ELF patch anchor verification' result
rm -f iap2/iap2bt
rm -f tmp/vbtd; : > tmp/vbtd
mkdir -p rw_data/om/iap2
echo 1111222233334444555566667777888899990000aaaabbbbccccddddeeeeffff > rw_data/om/iap2/vbtd63-patched.sha
BT_HASH=36276845dce4d3ff0e7236d30b6e011762f57a3333e22708b37ada248b630b16 \
FW_HASH=ac95ce65edf575d278f8d89ba4b7d054da28b623d83ccc6c745d489288fd1793 \
BT63_HASH=8de06ef7039c7d48c824419df20448e328525ef50f3ecd34b3bd348cbd5ae75b \
TMPVBTD_HASH=1111222233334444555566667777888899990000aaaabbbbccccddddeeeeffff \
preflight 'patched vbtd-63 is running'
rm -rf rw_data/om
rm -f tmp/vbtd; ln -s "$PWD/app/bin/vbtd-51" tmp/vbtd

sh payload.sh "$PWD"
grep -q 'verified 2357:012d 88x2bu' USB-WIFI.log
grep -q 'probe_complete=1' USB-WIFI.log
[ ! -e inserted ]
sh "$pkg/usb-wifi.sh" stage "$PWD/staged"
[ "$(find staged/drivers -type f | wc -l)" -eq "$ndrivers" ]
echo corrupt >> "$pkg/drivers/88x2bu.ko"
refuse sh "$pkg/usb-wifi.sh" load DK
[ ! -e inserted ]
mkdir -p "$usb/1/iface" sys/bus/usb/drivers/rtl88x2bu
ln -s "$PWD/sys/bus/usb/drivers/rtl88x2bu" "$usb/1/iface/driver"
for key in Class SubClass Protocol; do echo ff > "$usb/1/iface/bInterface$key"; done
sh staged/usb-wifi.sh load DK
grep -q '88x2bu.ko rtw_country_code=DK' inserted
sh staged/usb-wifi.sh bound
sh staged/usb-wifi.sh load DK
[ "$(wc -l < inserted)" -eq 1 ]
rm sys/class/net/wlan0/device
rmdir sys/class/net/wlan0/phy80211 sys/class/net/wlan0
sh staged/usb-wifi.sh load DK
[ "$(wc -l < inserted)" -eq 2 ]
rm "$usb/1/iface/driver"
refuse sh staged/usb-wifi.sh bound
echo "USB Wi-Fi checks passed"
