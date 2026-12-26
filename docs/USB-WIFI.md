# Experimental USB Wi-Fi fallback

Use the probe first. The installer requires the [supported firmware pair](SUPPORTED.md) (no adapter needs to be connected during the install)
and an active `vbtd-51` or supported `vbtd-63` (`260128` or `260820`; see the receive-tap
section below).

## Read-only test

1. Use a separate FAT32 or exFAT stick with your existing payload runner.
   Extract **addioCable-USB-WiFi-Probe.zip** at its root. Check for
   `payload.sh`, `scripts/` and `iap2/`. There must be no `deploy` marker.
   Keep other projection sticks disconnected and start from a fresh boot.
2. While parked in READY, let the head unit finish booting. Connect the
   adapter to a powered USB data hub, then insert the probe stick in the same hub.
3. Allow about a minute. Read `USB-WIFI.log` on the stick. Look for
   `USB Wi-Fi: verified 2357:012d 88x2bu` for the Archer T3U v1 and
   `probe_complete=1`. The verification covers the ID and driver files.
   It does not insert a module, start an AP, pair a phone, install or reboot.
   A separate `Installation refused` means stop here, even if the radio passed.
4. Repeat without the adapter. On a USB-only unit the probe should now report
   `USB Wi-Fi check failed`. Neither run should interrupt wired projection.

## vbtd-63 receive-tap patch (EV6)

The tested `vbtd-51` SPP receive-tap patch is also built for the EV6's
`vbtd-63` daemon (`260128` rootfs stock sha `c56b68fd…` -> patched sha
`d5f69219…`, and `260820` rootfs stock sha `8de06ef7…` patched on-unit by
`iap2bt patch-vbtd`'s self-verifying ELF64 `.dynsym` + instruction-anchor
patcher). All patch points are resolved from the binary's own dynamic
symbol table and verified against prologue and call-site anchors before
patching (`VBTSppReceivedDataCfm` >= 818 bytes, `BrcmSpp_uipc_cback` prologue,
and the unique `UIPC_Open_Client` call inside `BrcmSpp::BrcmSppRxOpenEvt`).

On an EV6 (active `vbtd-63`) `preflight.sh` verifies the stock `vbtd-63` hash
and reports `bluetooth: vbtd-63 patch`. The bridge then runs the same path as
`vbtd-51`: `patch_vbtd` installs the patched daemon at `/tmp/vbtd` (before
`vbtd.service` starts on the fast boot path), and `iap2bt` reads the RX/TX FIFOs
with Android Auto routed to the receiver socket. `unbind_vbtd` restores
`/tmp/vbtd -> /app/bin/vbtd-63` on `off` and uninstall. Car-verified on a 260128
PCB 12 EV6 with an Archer T3U through a USB hub (2026-12-23): wireless Android Auto
with media audio, wireless Apple CarPlay (iPhone XS, iOS 17), and a live `off` that
restored the `/tmp/vbtd` symlink and restarted Bluetooth on the stock `vbtd-63` (`c56b68fd…`).

## Kia EV6: connect the adapter through a USB hub

On the EV6 an Archer T3U plugged straight into the car's USB port is not
reliable. It enumerates (2357:012d, 480 Mb/s), but often its chip never
answers the driver: the first register read (chip id, `0xfc`) times out
(`-110`) and the driver gives up without creating `wlan0`. Other times `wlan0`
appears but the chip never runs: `wpa_supplicant` reports the AP on air on
5180 MHz while `iw` stays stuck on channel 1 (2412 MHz) or the RF stays
completely silent on 5180 MHz (the phone answers Bluetooth WPP, scans for
~36 s, and sends back `WifiConnectStatus` `status=-11`), the traffic counters
stay at 0 and `iw scan` fails with `Operation not permitted (-1)`. Once stuck,
only a power cut revives the chip; a driver reload or a USB port reset does
not. The same adapter started 25 times out of 25 on another host, so it is not
faulty.

Why a hub fixes it (even an unpowered one): the front USB-A data port does not
wire straight to the SoC's xHCI root port. It sits behind an automotive USB
host charger emulator and High-Speed data switch (`usb_ctl.ko` -> Maxim
`MAX20037` at `i2c-7` `0x30`, configured in BC1.2 CDP handshake mode `SETUP_3 =
0x4C` with cable-drop compensation, plus `lge_usb_adapter.ko` USB2 PHY SBI
pre-emphasis tuning for the dashboard harness and CarPlay OTG dual-role mux).
Plugged straight in, the T3U's dual-mode USB 3.0/2.0 `RTL8812BU` combo PHY
negotiates across the `MAX20037` CDP `D+`/`D-` handshake switch and wedges its
internal 8051 MAC/RF bring-up. A USB hub terminates the car's CDP link once on
its upstream port and presents a clean, short-trace Standard Downstream Port
(SDP) to the adapter.

Put a USB hub between the car and the adapter (powered is best, and an
unpowered passive hub also works because the `MAX20037` buck rail itself
supplies up to 2.4 A). With the hub the EV6 came up every time. When the
adapter is connected directly and fails to bind, gets stuck on the wrong
channel, or stays invisible on RF (`WifiConnectStatus` failure with 0
associated stations), addioCable logs it and shows a pop-up ("Wi-Fi adapter
did not start") asking to replug it or use a hub. The hub also lets the
install or log stick share the car's single USB port with the adapter.

## Supported-unit test plan

Only after a successful preflight, keep an uninstall stick handy and follow
[INSTALL.md](INSTALL.md) with the adapter and installer on the hub. Installation
changes the unit and reboots it. Remove only the installer during reboot.
Keep the adapter connected. Do not run two projection stacks.

* Check `INSTALL.log` for `wifi: USB fallback`. In `iap2-bridge-boot.log`,
  expect a driver binding and `USB Wi-Fi ready` before the audio shim and
  Bluetooth bridge. Verify pairing, audio and reconnect after a cold boot.
* Cold boot without a dongle, with an unknown dongle, then with two supported
  dongles. Verify stock Bluetooth and wired projection, no bridge, no early HUD
  filter and unchanged `boot.trial`. A previous boot log can remain on disk.
* Reconnect a single adapter before a fresh boot. Also try connecting it
  during the first 30 seconds. Test each projection mode separately.
  Use the standard uninstall stick for rollback.

## Scope and build

The [pinned profile table](../third_party/usb-wifi/package/etc/usb-wifi)
covers 8821au, 88x2bu, 8851bu and rt2800usb on x86-64 Linux 4.1.27-abl.
These are driver matches. End-to-end projection needs vehicle testing.
Built-in Wi-Fi takes priority. On a unit without built-in Wi-Fi the installer
does not need an adapter connected: it verifies and stages every supported driver
family (about 14 MB in `/rw_data/om/iap2/usb-wifi`), so you can install with only
the stick in the car's single USB port. Preflight reports
`usb wifi: no supported adapter connected` in that case. After each boot the worker
watches for exactly one supported adapter: every second for 30 s, then every 5 s
while start at boot stays on. Until one appears the unit keeps its stock services and
the boot-trial counter is untouched, so an adapter plugged in after boot starts
within about 5 s. Each change it sees goes to `/rw_data/om/iap2-usb-watch.log`
(with uptime), which the log-collect stick copies. Switching to another supported
adapter needs no reinstall.

If no adapter shows up within a minute, the screen says once per install that wireless
projection needs one. `INSTALL.log` has the same as `ACTION NEEDED`.

The USB worker waits in the background without delaying the stock launcher.
It skips the early HUD filter and saved bridge startup, then uses the live
receiver and Bluetooth restart helpers after AP, addressing and DHCP checks.
The AP uses the bridge's existing country setting. The USB path never tries
other country codes. A missing adapter leaves stock services alone.
Unplugging mid-session stops AP recovery. Reboot to return to stock.

### Drivers and corresponding source

The kernel modules are built from source, never downloaded prebuilt.
[`third_party/usb-wifi`](../third_party/usb-wifi) holds the recipe (Dockerfile,
`build.sh`, `compat.py`, the Linux 4.1.27 config) and `fetch.sh`, which
downloads the hash-pinned upstream driver sources, Linux 4.1.27 and the
unmodified RT5572 firmware. `package/` holds the loader and selector that go on
the stick, the profile table and `etc/SHA256SUMS`, the manifest the loader checks
on the car before inserting any module.

```sh
scripts/build-usb-wifi-drivers.sh dist/usb-wifi-drivers   # Docker; checks every file against the manifest
scripts/make-release.sh                                   # packages them (USB_WIFI_DRIVERS overrides the path)
```

The build fails unless every module matches the manifest byte for byte, so a
release carries exactly the modules that were tested in the car. The release
workflow runs the same build, then publishes `usb-wifi-source.tar.gz` (recipe
plus source archives) with the USB packages. For manual redistribution run
`scripts/package-usb-wifi.sh dist/wifi-check dist/usb-wifi-source.tar.gz` after
the build. Run `tests/usb-wifi.sh`, `tests/usb-startup.sh` and
`tests/usb-workers.sh` on the host. See [NOTICE.md](../NOTICE.md).
