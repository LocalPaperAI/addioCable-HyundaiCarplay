#!/bin/sh
# Install and enable the wireless-CarPlay boot unit on the head unit.
# usage: install-boot-unit.sh <ssh-user>@<unit> [port]
#   Prerequisite: the bridge files are already in /rw_data/om/iap2/ (see push_bundle.sh).
set -eu
H=${1:?usage: install-boot-unit.sh <ssh-user>@<unit> [port]}
P=${2:-2222}
D=$(cd "$(dirname "$0")" && pwd)
U="$D/../build/iap2-bridge/out/om-iap2-boot.service"
SSH="ssh -p $P -o StrictHostKeyChecking=accept-new -o ConnectTimeout=8 $H"

$SSH 'mount -o remount,rw / 2>/dev/null || true
mkdir -p /etc/systemd/system/multi-user.target.wants'
$SSH 'cat > /etc/systemd/system/om-iap2-boot.service' < "$U"
$SSH ': > /rw_data/om/iap2/autostart
echo 0 > /rw_data/om/iap2/boot.trial
ln -sf ../om-iap2-boot.service /etc/systemd/system/multi-user.target.wants/om-iap2-boot.service
sync 2>/dev/null || true
mount -o remount,ro / 2>/dev/null || true
systemctl daemon-reload
echo "enabled: $(systemctl is-enabled om-iap2-boot.service 2>&1)"
echo "autostart: $(ls /rw_data/om/iap2/autostart 2>/dev/null || echo MISSING)  trial: $(cat /rw_data/om/iap2/boot.trial 2>/dev/null)"'
