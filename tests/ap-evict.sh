#!/bin/sh
# evict_oem_wifi stops the OEM station supplicant on a built-in radio and never touches our own AP
# supplicant. With a USB adapter it leaves the OEM supplicant alone: the car's Wi-Fi scan needs it.
# Runs the template's functions against stubbed process tools.
set -eu
cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/proc/3997" "$tmp/proc/5161" "$tmp/usb-wifi"
printf 'wpa_supplicant\0-u\0-e\0/rw_data/wifi/entropy.bin\0' > "$tmp/proc/3997/cmdline"
printf '/usr/sbin/wpa_supplicant\0-B\0-i\0wlan0\0-c\0/run/iap2bt/5g-wpa_ap.conf\0' > "$tmp/proc/5161/cmdline"
awk '/^sta_pids\(\)/ {print} /^(evict_oem_wifi|oem_wifi_stop)\(\)\{/ {f=1} f {print} f && /^\}/ {f=0}' \
    templates/iap2_bridge.sh.in | sed "s|/proc/|$tmp/proc/|g" > "$tmp/fns.sh"
grep -q '^evict_oem_wifi' "$tmp/fns.sh"
cat > "$tmp/run.sh" <<EOF
USB_WIFI=\${USB_WIFI_DIR:-$tmp/none}
pidof(){ echo 3997 5161; }
systemctl(){ echo "systemctl \$*" >> $tmp/calls; case "\$*" in show*) echo "ActiveState=\${SM_STATE:-inactive}" ;; esac; }
pkill(){ echo "pkill \$*" >> $tmp/calls; }
kill(){ echo "kill \$*" >> $tmp/calls; }
connmanctl(){ echo "connmanctl \$*" >> $tmp/calls; }
. $tmp/fns.sh
[ "\$(sta_pids)" = 3997 ]
evict_oem_wifi
EOF
# Built-in radio: evicted, our AP supplicant untouched.
sh "$tmp/run.sh"
grep -qx 'kill 3997' "$tmp/calls"
! grep -q 'kill 5161' "$tmp/calls"
grep -q 'systemctl mask --runtime supplicantmanager.service' "$tmp/calls"
# Stopped before it is masked: the mask reloads systemd, which aborts on a service caught in its ExecStartPre.
order=$(grep -nE '^systemctl (stop|show|mask)' "$tmp/calls" | awk '{print $2}' | tr '\n' ' ')
[ "$order" = "stop stop show mask " ] || { echo "FAIL: order $order"; exit 1; }
# Still starting (or systemd does not answer): not masked.
for st in activating active deactivating ''; do
  rm -f "$tmp/calls"; SM_STATE="${st:- }" sh "$tmp/run.sh"
  if grep -q 'systemctl mask' "$tmp/calls"; then echo "FAIL: masked while '$st'"; exit 1; fi
  grep -qx 'kill 3997' "$tmp/calls"
done
# USB adapter: nothing stopped or masked.
rm -f "$tmp/calls"
USB_WIFI_DIR="$tmp/usb-wifi" sh "$tmp/run.sh"
[ ! -e "$tmp/calls" ]
echo "AP eviction checks passed"
