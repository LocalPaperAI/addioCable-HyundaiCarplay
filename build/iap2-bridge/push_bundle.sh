#!/bin/bash
# Push the bundle and start the bridge DETACHED: bringing the AP up takes wlan0 over, so the
# current SSH link drops. Reconnect on the car's own AP afterwards.
# Files are streamed with `ssh cat >` (the unit has no sftp-server, so scp fails).
set -eu
HOST=${HOST:?usage: HOST=<ssh-user>@<unit> PORT=2222 $0}; PORT=${PORT:-2222}
B=$(cd "$(dirname "$0")" && pwd)/bundle
SSH="ssh -p $PORT -o StrictHostKeyChecking=accept-new -o ConnectTimeout=8 $HOST"
SSID=$(sed -n 's/^SSID=\([^;]*\);.*/\1/p' "$B/iap2_bridge.sh" | head -n 1)
[ -n "$SSID" ] || { echo "could not read SSID from $B/iap2_bridge.sh" >&2; exit 1; }
PSK=$(cat "$(dirname "$0")/AP.txt")
$SSH 'mkdir -p /rw_data/om/iap2'
$SSH 'cat > /rw_data/om/iap2/iap2bt' < "$B/iap2bt"
$SSH 'cat > /rw_data/om/iap2/iap2_bridge.sh' < "$B/iap2_bridge.sh"
if [ -s "$B/libcpaac.so" ]; then $SSH 'cat > /rw_data/om/iap2/libcpaac.so' < "$B/libcpaac.so"; fi
$SSH 'cd /rw_data/om/iap2 && chmod 755 iap2_bridge.sh iap2bt libcpaac.so 2>/dev/null; rm -f /rw_data/om/iap2-on.out; setsid nohup sh iap2_bridge.sh on > /rw_data/om/iap2-on.out 2>&1 < /dev/null & echo started-detached'
echo
echo "The AP takes wlan0 over: this SSH link will drop. Then, on the Mac:"
echo "  1. join Wi-Fi '$SSID' (passphrase: $PSK)"
echo "  2. ssh -p $PORT <user>@10.42.0.1"
echo "  3. logs: /rw_data/om/iap2-bridge-*.log, /rw_data/om/iap2bt.log, /rw_data/om/iap2-on.out"
echo "  4. back to stock: sh /rw_data/om/iap2/iap2_bridge.sh off   (or reboot)"
