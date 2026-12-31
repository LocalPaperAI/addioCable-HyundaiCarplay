# USB Stick Quick Actions (Offline Control)

You can control addioCable **without SSH and without a terminal** just by creating an empty file (a "marker") on the main folder of your addioCable USB stick and plugging it into your parked car.

After the car runs your action, it automatically renames the file to `<name>.done` so leaving the stick plugged in can never cause a reboot loop.

---

## Everyday Actions (For Everyone)

| What you want to do | Empty file name to create on USB stick | Reboots screen? |
|---|---|:---:|
| **Uninstall completely (back to 100% factory)** | `uninstall.txt` *(or `uninstall`)* | Yes |
| **Switch to Apple CarPlay only** | `mode-carplay` | Yes |
| **Switch to Android Auto only** | `mode-aa` | Yes |
| **Switch to Both CarPlay & Android Auto** | `mode-both` | Yes |
| **Pause addioCable (boot stock for home Wi-Fi / SSH)** | `disable-ap` | Yes |
| **Turn addioCable back on** | `enable-ap` | Yes |
| **Grab safe, redacted logs (`addioCable-bugreport.txt`)** | `collect.txt` *(or `collect` / `logs.txt`)* | No *(shows on-screen popup)* |
| **Restart the head unit cleanly (no pinhole needed)** | `reboot` | Yes |

### How to Create a Marker File (No Terminal)
- **Windows:** Open the USB drive -> right-click empty space -> **New -> Text Document** -> name it e.g. `collect.txt`, `uninstall.txt`, or `disable-ap.txt` *(both with and without `.txt` are accepted automatically!)*.
- **macOS / Linux:** In Terminal, run `./install.sh --collect` / `./uninstall.sh` (or `touch /Volumes/<YOUR_USB>/collect.txt`).
- **Or download a 1-step zip:** `addioCable-USB-Collect-Logs.zip` and `addioCable-USB-Uninstall.zip` on [**Releases**](https://github.com/LocalPaperAI/addioCable-HyundaiCarplay/releases/latest) require zero file creation.

> [!NOTE]
> Always plug in the USB stick while **parked** with the car in **READY** mode and the infotainment screen fully booted. For actions that reboot, wait ~10–20 seconds for the screen to restart, then unplug the stick. For `collect.txt`, wait ~10–15 seconds until **"addioCable - Logs Ready"** pops up on the car screen, then unplug and attach **`addioCable-bugreport.txt`** to a [GitHub Issue](https://github.com/LocalPaperAI/addioCable-HyundaiCarplay/issues/new/choose) (see [`docs/REPORTING-ISSUES.md`](../docs/REPORTING-ISSUES.md)).

---

## Advanced & Diagnostic Markers (For Developers)

<details>
<summary><strong>Stick layout & full marker reference</strong></summary>

```
/ (USB root)
├── payload.sh          offline USB controller script
├── probes.sh           optional read-only UI/rootfs/D-Bus probes (not required for CarPlay/AA)
├── SHA256SUMS          verified by deploy before overwriting binaries
├── busybox             optional static busybox (on SINON sticks: sinon-busybox; falls back to /bin/busybox)
├── deploy              preflight-gated install/update + autostart -> reboot
├── uninstall           (or uninstall.txt) remove boot unit, autostart, bundle & logs -> reboot to stock
├── mode-carplay / mode-aa / mode-both   switch wireless projection mode -> reboot
├── disable-ap          next boot = stock (home Wi-Fi + SSH)
├── enable-ap           next boot = addioCable AP (also resets boot.trial to 0)
├── collect / collect-keep  copy logs + diagnostics to collected/ and diag/ (no reboot)
├── hudshim-off / -on   disable or re-enable early cluster TBT compass filter (on by default)
├── flight-box / -off   persistent non-rebooting in-drive blackbox + snapshotter (off by default)
├── diag-on / diag-off  toggle heavy DLT/channel/shim diagnostics (off by default, off again after 10 starts)
├── sniff-on / sniff-off toggle 15-min UDP pcap capture on wlan0 at boot (off by default)
├── frames-on / -off    live A/B toggle for exact-frame playout timeline (default: on)
├── delay-on / -off     live A/B toggle for snd_pcm_delay 500 ms EMA (default: on)
├── aa-precond-on / -off  live: battery preconditioning on the way to a fast charger in Google Maps (default: off)
├── aa-dhu-on / -off    live, experimental: Desktop Head Unit names for official Android Auto parked apps, stationary only (default: off)
├── aa-gal-latest / -16 / -stock   live: Android Auto protocol version to ask for: 6.2 (experimental), 1.6 (default) or the car's 1.5
├── ht40-on / -off      pin 5 GHz AP to 40 MHz HT40 ch 149+153 (default on .EUR. units; avoids 5.8 GHz DSRC toll beacons)
├── vht80-on / -off     pin 5 GHz AP to 80 MHz VHT80 ch 149/80
├── corners-on / -off   live: square CarPlay picture, no black rounded corners (default: off)
├── corners-viewarea / corners-mask   follow-up steps of corners-on (docs/CORNERS.md)
├── theme-vehicle / -sensor / -dark / -light   live: sync CarPlay theme with car GUI (default) or pin mode
├── vs-on / vs-off      live: CarPlay Climate Bar, Vehicle/Car Page, Volume & Notices (default: off)
├── cmd-temp / cmd-all / cmd-off   live: CarPlay climate/seat/wheel/volume write permission
├── vs-classic / vs-ultra          live: Classic bottom-dock climate (default) vs Full CarPlay Ultra apps
├── lang-en / lang-de / lang-fr / lang-it / lang-sv / lang-tr / lang-pl / lang-es / lang-sk   live: localize CarPlay Car Page, Notices & diagnostic pop-ups
├── probe-wifi          read-only Wi-Fi hardware/bus/driver probe -> WIFI-PROBE.log (no reboot)
└── iap2/               bundle files for deploy
```

### Stock-Mode SSH Workflow

1. Create an empty `disable-ap` file on the stick root and plug it into the car -> reboots into stock mode, joins your home Wi-Fi, and allows SSH (if `payload.wifi.sh` is present on the stick with no active marker, `payload.sh` hands over to it automatically when `autostart` is off).
2. When done, create an empty `enable-ap` file on the stick root and plug it in -> re-enables autostart, resets `boot.trial` to `0`, and reboots back to Wireless CarPlay / Android Auto.

### Read-Only Live Probe (`probe-live`)

Requires optional `usb-control/probes.sh` placed next to `payload.sh`. Insert with an empty `probe-live` marker (no reboot) to dump read-only snapshots under `live/` (`system.txt`, `app.txt`, `threads.txt`, `display.txt`).

### Technical Notes
- `CONTROL.log` on the stick records every payload action (synced before reboot).
- `INSTALL.log` records the preflight verdict on `deploy`.
- The jailbreak listener is single-slot (`SINON.log` says `Running.` while active and `Finished successfully.` when done).
- exFAT has no execute bit; `payload.sh` copies static busybox (if present) to `/tmp/.ctlbb` with `chmod 755`.

</details>
