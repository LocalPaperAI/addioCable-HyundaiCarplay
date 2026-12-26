# Sourced only for an installed USB fallback. A oneshot ordered before the
# launcher must never wait for USB, the session bus or AppProjection.

USB_WATCH_LOG=${OM:-/rw_data/om}/iap2-usb-watch.log
USB_WATCH_MAX=${USB_WATCH_MAX:-86400}
# One line per adapter-watch event, with uptime, so a log-collect stick shows what boot saw.
usb_watch(){
    printf '[%s up %ss] %s\n' "$(date +%T)" "$(cut -d. -f1 /proc/uptime 2>/dev/null)" "$*" \
        >> "$USB_WATCH_LOG" 2>/dev/null || :
}

USB_EARLY=0
# The boot unit has a 20 s budget and the launcher waits on it: allow the adapter 3 s to enumerate.
usb_adapter_at_boot(){
    _n=0
    until sh "$USB_WIFI/usb-wifi.sh" present >/dev/null 2>&1; do
        [ "$_n" -lt 3 ] || { usb_watch "boot: no adapter yet - background watcher takes over"; return 1; }
        sleep 1
        _n=$((_n + 1))
    done
    : > "$USB_WATCH_LOG" 2>/dev/null
    usb_watch "boot: supported adapter present - fast start (early binds + bootrun)"
}

# A unit without Wi-Fi of its own needs an adapter, and without one nothing on the screen says why
# wireless projection never starts (#99). Say it once per install: the marker is in the driver folder,
# which every install replaces. Tried again a few times while the session bus is not up yet.
USB_TOLD=$USB_WIFI/no-adapter-told
usb_tell_no_adapter(){
    [ "$1" = none ] && [ ! -e "$USB_TOLD" ] && [ "${_tell_tries:-0}" -lt 3 ] || return 0
    [ -s /tmp/session_appmgr.env ] || return 0
    _tell_tries=$((${_tell_tries:-0} + 1))
    _t="Wireless projection needs a Wi-Fi adapter"
    _b="This car's screen has no Wi-Fi of its own. Plug a supported 5 GHz USB Wi-Fi adapter, such as TP-Link Archer T3U, into the USB port. Wired CarPlay and Android Auto work as before."
    if [ -x /rw_data/ioniqapp/bin/ioniq-popup.sh ]; then
        sh /rw_data/ioniqapp/bin/ioniq-popup.sh "$_t" "$_b" 15000 >/dev/null 2>&1 || return 0
    elif [ -f "$OM/om_popup.sh" ]; then
        OM_POPUP_WAIT=10 sh "$OM/om_popup.sh" "$_t" "$_b" 15000 >/dev/null 2>&1 || return 0
    else
        _tell_tries=3
        return 0
    fi
    : > "$USB_TOLD" 2>/dev/null
    usb_watch "no adapter: told the driver on the screen (once per install)"
}

usb_enabled(){
    [ ! -f "$OM/iap2/wiredboot" ] &&
        { [ -f "$OM/iap2/autostart" ] || [ -f "$OM/iap2/once" ]; }
}

usb_enter(){
    case "$1" in
        hudshimearly|hudshimwait) exit 0 ;;
        boot)
            # After a warm Linux /sbin/reboot, esinit times out waiting for MICOM SPI
            # (/tmp/spi_validation_NOK, pcb_version=0) and micommanager resets the SoC into the
            # real boot a few seconds later: leave /rw_data untouched during that transient pass.
            [ ! -e "${SPI_NOK_FILE:-/tmp/spi_validation_NOK}" ] || exit 0
            usb_enabled || exit 0
            # Adapter already plugged in: the fast start-at-boot path, as for a built-in radio.
            # The early part binds the patched vbtd and the audio shim before vbtd.service and the
            # launcher start, so nothing is restarted and the phone's Bluetooth link is never
            # dropped; bootrun then starts iap2bt at once and brings the AP up from the saved
            # config. Without an adapter at boot, the background worker waits for one instead.
            if usb_adapter_at_boot; then
                USB_EARLY=1
                return
            fi
            setsid sh "$0" usbboot </dev/null >/dev/null 2>&1 &
            exit 0 ;;
        # Started only by the early boot part above, after it found the adapter.
        bootrun) USB_EARLY=1; return ;;
        off|uninstall)
            if [ -d "$USB_LOCK" ]; then
                : > "$USB_LOCK/cancel"
                # Let the worker leave its critical section before teardown.
                remaining=30
                while [ -d "$USB_LOCK" ]; do
                    if [ "$remaining" -le 0 ]; then
                        usb_watch "$1: timed out waiting 30s for $USB_LOCK - proceeding with teardown"
                        break
                    fi
                    sleep 1
                    remaining=$((remaining - 1))
                done
            fi
            return ;;
        usbboot|on) ;;
        *) return ;;
    esac
    mkdir "$USB_LOCK" 2>/dev/null || exit 0
    trap 'rm -f "$USB_LOCK/cancel"; rmdir "$USB_LOCK"' EXIT
    trap 'exit 1' HUP INT TERM
    if [ "$1" = usbboot ]; then
        if [ -f "$OM/iap2/boot.trial" ]; then
            trials=$(tr -d '\r\n ' < "$OM/iap2/boot.trial" 2>/dev/null)
            case "$trials" in ''|*[!0-9]*) trials=3 ;; esac
        else
            trials=0
        fi
        : > "$USB_WATCH_LOG" 2>/dev/null
        [ "$trials" -lt 2 ] || { usb_watch "last $trials boots did not come up - not starting"; exit 0; }
        # Poll every second for the first 30 s (late powered hubs), then every 5 s while start at
        # boot stays on, so an adapter plugged in after boot (single USB port: the install stick
        # came out first) still starts. Reading sysfs this way is cheap.
        waited=0 last=
        until sh "$USB_WIFI/usb-wifi.sh" present >/dev/null 2>&1; do
            now=$(sh "$USB_WIFI/usb-wifi.sh" status 2>/dev/null)
            if [ "$now" != "$last" ] || [ "$waited" = 0 ]; then
                usb_watch "waiting for one supported adapter (sees: ${now:-unknown}) at ${waited}s"
                last=$now
            fi
            if ! usb_enabled || [ -e "$USB_LOCK/cancel" ] || [ "$waited" -ge "$USB_WATCH_MAX" ]; then
                usb_watch "stopped watching at ${waited}s - stock services unchanged"
                exit 0
            fi
            [ "$waited" -lt 60 ] || usb_tell_no_adapter "$now"
            if [ "$waited" -lt 30 ]; then step=1; else step=5; fi
            sleep "$step"
            waited=$((waited + step))
        done
        usb_watch "supported adapter present at ${waited}s - starting"
    fi
    [ ! -e "$USB_LOCK/cancel" ] || exit 0
    sh "$USB_WIFI/usb-wifi.sh" check || { usb_watch "adapter check failed"; exit 1; }
    # Another launch may have completed before this one obtained the lock.
    if usb_worker_alive pid run; then exit 0; fi
}

usb_requested(){
    [ ! -e "$USB_LOCK/cancel" ] || return 1
    [ "$MODE" != usbboot ] || usb_enabled || return 1
    sh "$USB_WIFI/usb-wifi.sh" present >/dev/null 2>&1
}

# A stale PID file or a different service listening on UDP 67 is insufficient.
usb_worker_alive() (
    pid=$(cat "$R/$1" 2>/dev/null) || exit 1
    case "$pid" in ''|*[!0-9]*|0) exit 1 ;; esac
    [ "$(readlink "/proc/$pid/exe" 2>/dev/null)" = "$B/iap2bt" ] &&
        [ "$(tr '\000' '\n' < "/proc/$pid/cmdline" | sed -n '2p')" = "$2" ]
)

usb_active(){
    [ ! -e "$USB_LOCK/cancel" ] || return 1
    [ "$MODE" != usbboot ] || usb_enabled || return 1
    sh "$USB_WIFI/usb-wifi.sh" bound
}

usb_network_ready(){
    usb_active && ap_on_air && [ -n "$(ap_chan)" ] &&
        ip addr show dev wlan0 | grep -Fq 'inet 10.42.0.1/' &&
        dhcp_listening && usb_worker_alive dhcpd.pid dhcpd || return 1
    [ "$WMODE" = aa ] || ip -6 addr show dev wlan0 | grep 'scope link' | grep -qvE 'tentative|dadfailed'
}

# USB boots use the existing live-start helpers after stock startup. Never
# start from cached credentials or stage a receiver before the AP is live.
usb_start(){
    remaining=60
    while [ ! -s /tmp/session_appmgr.env ] || [ -z "$(vbtd_pid)" ] || [ -z "$(ap_pid)" ]; do
        usb_requested && [ "$remaining" -gt 0 ] || return 1
        sleep 1
        remaining=$((remaining - 1))
    done
    [ "$MODE" != usbboot ] || usb_enabled || return 1
    [ ! -e "$USB_LOCK/cancel" ] || return 1
    select_vbtd_profile
    [ "$(sha "/proc/$(vbtd_pid)/exe")" = "$VBTD_STOCK_SHA" ] || return 1
    usb_requested || return 1
    if [ "$MODE" = usbboot ]; then
        printf '%d\n' "$((trials + 1))" > "$TRIAL.tmp" && sync 2>/dev/null && mv -f "$TRIAL.tmp" "$TRIAL" || return 1
    fi
    sh "$USB_WIFI/usb-wifi.sh" load "$AP_COUNTRY" >> "$LOG" 2>&1 || { usb_wifi_failed; return 1; }
    if [ "$MODE" = usbboot ]; then
        printf '%d\n' "$trials" > "$TRIAL.tmp" && sync 2>/dev/null && mv -f "$TRIAL.tmp" "$TRIAL" || return 1
    fi
    usb_active || return 1
    cp "$(dirname "$0")/iap2bt" "$B/iap2bt" && chmod 755 "$B/iap2bt" || return 1
    chsmack -a '_' "$B/iap2bt" 2>/dev/null || true
    mkdir -p "$R" || return 1
    refresh_vbt_name
    WMODE=$(wireless_mode)
    # Do not adopt another projection stack's DHCP server.
    ! dhcp_listening || return 1
    rm -f "$R/aa.env"
    ap_up || return 1
    usb_active && ap_on_air || return 1
    CH=$(ap_chan)
    [ -n "$CH" ] && [ -s "$R/aa.env" ] || return 1
    PORTS=7000
    ensure_ll6
    write_conf || return 1
    append_extra_boot
    dhcp_up
    remaining=10
    until usb_network_ready; do
        [ "$remaining" -gt 0 ] && usb_active || return 1
        sleep 1
        remaining=$((remaining - 1))
    done
    printf '1\n' > "$R/ap.ready" 2>/dev/null && chmod 644 "$R/ap.ready" 2>/dev/null
    chsmack -a '*' "$R/ap.ready" 2>/dev/null || true
    L "USB Wi-Fi ready on channel $CH; starting wireless projection"
    if [ "$MODE" = usbboot ]; then
        printf '%d\n' "$((trials + 1))" > "$TRIAL.tmp" && sync 2>/dev/null && mv -f "$TRIAL.tmp" "$TRIAL" || return 1
    fi
    make_fifo
    stage_mode
    usb_network_ready || return 1
    audio_up || return 1
    usb_network_ready || return 1
    popup_bind
    bt_ui_bind
    usb_network_ready || return 1
    patch_vbtd || return 1
    restart_vbtd
    vbtd_patched || return 1
    usb_network_ready || return 1
    start_iap2bt || return 1
    boot_check && usb_network_ready && usb_worker_alive pid run || return 1
    printf '0\n' > "$TRIAL.tmp" && sync 2>/dev/null && mv -f "$TRIAL.tmp" "$TRIAL" || echo 0 > "$TRIAL"
    rm -f "$OM/iap2/once"
    start_ap_keeper
    if [ -f "$OM/iap2/flight_on" ] || { command -v diag_wanted >/dev/null 2>&1 && diag_wanted; }; then
        start_flight_watch
    fi
}
