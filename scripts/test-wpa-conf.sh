#!/bin/sh
# scripts/test-wpa-conf.sh - run tests/ap-conf.sh with a real wpa_supplicant 2.5, the version in the car, built
# from the official source (Linux, needs a C compiler). v1.2.60 passed every test and had no hotspot, because
# nothing read the configuration with the rules of the real program.
set -eu
cd "$(dirname "$0")/.."
URL=https://w1.fi/releases/wpa_supplicant-2.5.tar.gz
SHA=cce55bae483b364eae55c35ba567c279be442ed8bab5b80a3c7fb0d057b9b316
W=$(mktemp -d)
trap 'rm -rf "$W"' EXIT
if ! curl -fsSL --retry 3 --max-time 120 -o "$W/wpa.tgz" "$URL"; then
    echo "::warning::$URL cannot be downloaded - the hotspot configuration was not checked with the real program"
    exit 0
fi
echo "$SHA  $W/wpa.tgz" | sha256sum -c -
tar -xzf "$W/wpa.tgz" -C "$W"
D=$W/wpa_supplicant-2.5/wpa_supplicant
cat > "$D/.config" <<'EOF'
CONFIG_DRIVER_WIRED=y
CONFIG_CTRL_IFACE=y
CONFIG_BACKEND=file
CONFIG_AP=y
CONFIG_P2P=y
CONFIG_WPS=y
CONFIG_TLS=internal
CONFIG_INTERNAL_LIBTOMMATH=y
CFLAGS += -fcommon -w -Wno-error -std=gnu99
EOF
make -C "$D" -j4 wpa_supplicant > "$W/make.log" 2>&1 || { tail -30 "$W/make.log"; exit 1; }
printf 'not_an_option=1\nnetwork={\n}\n' > "$W/bad.conf"
timeout 5 "$D/wpa_supplicant" -D wired -i nosuchif0 -c "$W/bad.conf" > "$W/bad.out" 2>&1 || :
grep -q 'unknown global field' "$W/bad.out" || { echo "FAIL: the real program did not refuse a bad file"; exit 1; }
WPA_SUPPLICANT=$D/wpa_supplicant sh tests/ap-conf.sh
echo "test-wpa-conf: ok ($("$D/wpa_supplicant" -v | head -n 1))"
