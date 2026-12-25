# Source in a subshell. The observer, early startup and AP use the same selector.
usb_wifi_present() {
    [ "$(uname -r)" = 4.1.27-abl ] && [ "$(uname -m)" = x86_64 ] || return 1
    . "$1/radio.sh" || return 1
    select_radio /sys "$1/etc/usb-wifi"
}

# Pin the table and binaries together. Hash only the selected driver's files.
_uw_verify() {
    _sum=$(sha256sum "$1/etc/SHA256SUMS") || return 1
    [ "${_sum%% *}" = b7b52d8355b7b22b32a2a8e2d19f0102b1c4828a34228c03f1702a04cfdcee45 ] || return 1
    _base=$1
    shift
    for _file in etc/usb-wifi "$@"; do
        _sum=$(sha256sum "$_base/$_file") || return 1
        grep -Fxq "${_sum%% *}  $_file" "$_base/etc/SHA256SUMS" || return 1
    done
}

_uw_insert() {
    _dir=$1 _name=$2
    shift 2
    # Linux normalizes hyphens to underscores in /proc/modules.
    _loaded=$_name
    [ "$_name" != crc-ccitt ] || _loaded=crc_ccitt
    grep -q "^$_loaded " /proc/modules || insmod "$_dir/drivers/$_name.ko" "$@"
}

usb_wifi_load() {
    usb_wifi_present "$1" || return 1
    case "$2" in [A-Z][A-Z]) ;; *) return 1;; esac
    case "$_uw_module" in
        rt2800usb)
            _deps="crc-ccitt mac80211 rt2x00lib rt2x00usb rt2800lib rt2800usb"
            _files=firmware/rt2870.bin
            for _dep in $_deps; do _files="$_files drivers/$_dep.ko"; done ;;
        8821au|88x2bu|8851bu) _files="drivers/$_uw_module.ko" ;;
        *) return 1 ;;
    esac
    # All paths come from the fixed lists above. Verify before the first insmod.
    _uw_verify "$1" $_files || { echo "usb-wifi: bad profile or driver digest"; return 1; }
    if [ ! -d /sys/class/net/wlan0 ]; then
        grep -q '^cfg80211 ' /proc/modules || modprobe cfg80211 2>/dev/null || :
        if [ "$_uw_module" = rt2800usb ]; then
            grep -q '^arc4 ' /proc/modules || modprobe arc4 2>/dev/null || :
            for _dep in $_deps; do
                if [ "$_dep" = rt2800usb ]; then
                    _uw_insert "$1" "$_dep" nohwcrypt=1 || return 1
                else
                    _uw_insert "$1" "$_dep" || return 1
                fi
            done
        elif [ "$_uw_module" = 8821au ] || [ "$_uw_module" = 88x2bu ]; then
            _uw_insert "$1" "$_uw_module" "rtw_country_code=$2" rtw_power_mgnt=0 rtw_ips_mode=0 || return 1
        else
            _uw_insert "$1" "$_uw_module" "rtw_country_code=$2" || return 1
        fi
        _n=0
        while [ ! -d /sys/class/net/wlan0 ] && [ "$_n" -lt 15 ]; do
            sleep 1
            _n=$((_n + 1))
        done
    fi
    bound_radio /sys "$_uw_id" "$_uw_driver" || { echo "usb-wifi: wlan0 binding failed for $_uw_id"; return 1; }
    echo "usb-wifi: $_uw_module bound to $_uw_id ($_uw_driver)"
}

# rt2800usb requests firmware at interface-up. Scope the kernel search path
# to that one command, including failure and signal paths.
usb_wifi_ralink_up() (
    . "$1/radio.sh" || exit 1
    bound_radio /sys 148f:5572 rt2800usb || exit 1
    _uw_verify "$1" firmware/rt2870.bin || exit 1
    _path=/sys/module/firmware_class/parameters/path
    _old=$(cat "$_path") || exit 1
    _fwdir=$(cd "$1/firmware" && pwd -P) || exit 1
    trap 'printf "%s\n" "$_old" > "$_path" || exit 1' EXIT
    trap 'exit 1' HUP INT TERM
    printf '%s' "$_fwdir" > "$_path" || exit 1
    ip link set wlan0 up
)
