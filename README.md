<div align="center">

# addioCable

### Wireless Apple CarPlay & Wireless Android Auto for Hyundai/Kia Gen5W_L (No Dongle Required)

[![Status](https://img.shields.io/badge/status-stable-2ea44f?style=flat-square)](docs/SUPPORTED.md)
[![Firmware](https://img.shields.io/badge/software-260128%20%7C%20260820-0969da?style=flat-square)](docs/SUPPORTED.md)
[![Audio](https://img.shields.io/badge/audio-glitch--free-2ea44f?style=flat-square)](docs/fixAudio.md)
[![Uninstall](https://img.shields.io/badge/uninstall-100%25%20reversible-6f42c1?style=flat-square)](#how-to-uninstall-back-to-100-factory)
[![License](https://img.shields.io/badge/license-GPL--3.0--or--later-blue?style=flat-square)](LICENSE)
[![Ko-fi](https://img.shields.io/badge/Ko--fi-Support%20Development-FF5E5B?style=flat-square&logo=ko-fi&logoColor=white)](https://ko-fi.com/iannedev)

*Get in your car and drive: CarPlay and Android Auto start automatically over 5 GHz Wi-Fi.*
*No external adapter box. No cable. No permanent firmware changes. Reversible in 20 seconds.*

[Safety & Architecture](#safety--architecture) · [Will It Work on My Car?](#will-it-work-on-my-car) · [**Settings Guide (Plain English)**](docs/SETTINGS-GUIDE.md) · [IONIQ Tools App](#optional-on-screen-companion-app-ioniq-tools) · [Install Guide](#how-to-install-no-building--no-terminal-needed) · [How to Update](#how-to-update-later) · [How to Uninstall](#how-to-uninstall-back-to-100-factory) · [Get Help & Logs](#troubleshooting--reporting-an-issue) · [FAQ](#frequently-asked-questions) · [For Developers](#for-developers--advanced-users) · [Support](#support-the-project)

</div>

---

## Safety & Architecture

- Stock OEM binaries and libraries under `/app` and `/usr` are never modified on disk; runtime shims and patched `vbtd` run via `/tmp` and `/run` RAM bind mounts, with persistent state under `/rw_data/om` and boot unit files in `/etc/systemd/system` (removed on uninstall).
- `scripts/preflight.sh` checks exact firmware build (`260128` / `260820`), stock binary SHA-256 digests, and `SHA256SUMS` before deploying, failing closed without altering the unit if anything differs.
- A boot-trial counter (`boot.trial`) automatically skips early boot binds after repeated incomplete starts so a bad build cannot trap `AppProjection` in a restart loop.
- Verbose diagnostics and packet captures are off by default and run in tmpfs when enabled to avoid eMMC flash wear.
- One-step USB uninstall (`addioCable-USB-Uninstall.zip` / `IONIQ-AIO-USB-Uninstall.zip` or `disable-ap` marker) removes hooks and restores stock boot cleanly.

---

## Will It Work on My Car?

Check **3 things** before you start (takes 30 seconds in your car):

1. **Supported car model (Linux Gen5W_L infotainment - *not* ccNC):**
   - **Hyundai IONIQ 6**: Verified
   - **Hyundai IONIQ 5** *(`NE`, incl. EU MY21–MY22 `260820` - Wireless CarPlay, Wireless Android Auto, CarPlay Ultra, Windscreen HUD + Cluster TBT & Apple Maps EV routing)* - Verified
   - **Hyundai Inster**: Verified
   - **Kia EV6** *(Wi-Fi-equipped trims, plus non-Wi-Fi `260128` `vbtd-63` trims via [USB Wi-Fi fallback](docs/USB-WIFI.md) + USB hub)* - Verified
   - **Hyundai i30 Sedan / i30 Sedan N / Elantra (`CN7_PE` / `CN7N_PE`)**: Verified
   - **Hyundai Tucson (`NX4` ICE & HEV, EU, `260820`)**: Verified
   - [Experimental USB Wi-Fi fallback](docs/USB-WIFI.md) for units without built-in Wi-Fi (`vbtd-51` or `260128` `vbtd-63` + supported USB Wi-Fi adapter; test with `addioCable-USB-WiFi-Probe.zip` first).
   - *Not supported:* Android-based Gen5W and ccNC screens.
2. **Software version ends in `260128` or `260820`:**
   - In your car, open **Settings -> General -> Version Info** and check the last 6 digits of **Software Version** (e.g., `...S5W_L.001.001.260128` or `...260820`).
3. **Your head unit is already rooted/jailbroken** (e.g. `SINON` or `ERIS`) so it can run a `payload.sh` script from a USB stick.

> [!TIP]
> **Built-in safety check:** Before installing anything, the USB stick checks your exact car software and Wi-Fi hardware. If your car isn't supported, it stops immediately, writes why to `INSTALL.log` on the stick, and **changes nothing**.

See [docs/SUPPORTED.md](docs/SUPPORTED.md) for the full compatibility table.

---

## What Works

| Feature | Status | Notes |
|---|:---:|---|
| **Wireless Apple CarPlay** | **Working** | Connects automatically when you start the car (verified on IONIQ 6, IONIQ 5, Inster, Kia EV6, EU Elantra `CN7_PE`, AU i30 Sedan N `CN7N_PE` & EU Tucson `NX4` ICE/HEV) |
| **Wireless Android Auto** | **Working (new)** | 5 GHz Wi-Fi & 60 FPS video; choose CarPlay, Android Auto, or **Both** during setup (verified on IONIQ 5, Kia EV6, AU i30 Sedan N `CN7N_PE` & EU Tucson `NX4`) |
| **Switching between multiple phones** | **Working** | Tap the projection icon next to any paired phone in **Settings -> Device Connections -> Phone Connection** |
| **Music & audio quality** | **Working** | Glitch-free AAC-LC 48 kHz media, 48 kHz stereo Siri / Nav TTS / AltAudio prompts, and phone calls. `Classic`, `Apps` and `Ultra` use the same audio path; `Ultra` is car-verified, `Apps` not yet ([details](docs/VEHICLE-STATE.md#audio-in-the-classic-apps-and-ultra-styles)) |
| **Dashboard & HUD turn-by-turn directions** | **Working** | **CarPlay** (Apple Maps & Google Maps; iOS Waze does not send TBT) and **Android Auto** (Google Maps & Waze), in **km/m** or **miles/yards** |
| **Apple Maps & Google Maps EV Routing** | **Working** | **CarPlay (Apple Maps)** & **Android Auto (Google Maps)**: automatic charging-stop planning, arrival battery %, live BMS `Wh` / SoC / outside & battery temp / HVAC load / charging state straight from SocketCAN (`can0`/`can1`; auto CCS2/CCS1 by region; custom `ev_battery_kwh` / `ev_plugs` supported) |
| **CarPlay Climate Bar, Car Page, Volume & Notices** | **Opt-in** | Bottom climate bar in Full-Screen (`1920×720`) + automatic Side dock in Split-Screen (`1280×720`), live **Vehicle / Car Page** (`English`, `Deutsch`, `Français`, `Italiano`, `Svenska`, `Türkçe`, `Polski`, `Español`, `Slovenčina` - Battery/Range/Temps/12 V/Odometer, Rear Defogger, Heated Steering Wheel, Pre-conditioning, SLI Mute, Car Home & IONIQ Tools shortcuts), **Car Volume** sliders, and live Car Notices (`vs-on`, `cmd-temp`, `cmd-all`, or 1-tap in **IONIQ Control**; optional Full CarPlay Ultra `Climate` & `Vehicle` apps via `vs-ultra` after a one-time *Forget This Car* + re-pair with mobile data on; see [docs/VEHICLE-STATE.md](docs/VEHICLE-STATE.md)) |
| **Vehicle Light / Dark Theme Sync & Square Corners** | **Working** | Live CarPlay Day/Night appearance synced with the car's own GUI theme (`theme-vehicle` default), plus optional edge-to-edge square display corners (`corners-on` or 1-tap in **IONIQ Control**) |
| **Now Playing & album art** | **Working** | Shows track info and album cover on the head unit and dashboard across **CarPlay & Wireless Android Auto** |
| **Screen sharpness / layout** | **Working** | Matches wired CarPlay scaling (including iPhone Smart Display Zoom) |
| **Wired USB CarPlay / Android Auto** | **Working** | Still works normally whenever you plug in a cable |
| **Bluelink / Kia Connect** | **Untouched** | Uses the car's cellular modem - addioCable never touches Bluelink |

---

## Optional On-Screen Companion App: IONIQ Tools

Every release also publishes **`IONIQ-AIO-USB-Install.zip`**, an All-in-One USB package that installs **addioCable** together with [**IONIQ Tools (`ioniqApp`)**](https://github.com/LocalPaperAI/ioniqApp): a native `1920×720` control suite integrated straight into your car's Home screen (Hyundai `eco3.0` & `new2.0`, Kia `new2.0`, and Genesis `qml_genesis`, automatic Day/Night theme, **8 languages**: English, Italiano, Français, Deutsch, Svenska, Türkçe, Polski, Español).

<p align="center">
  <img src="docs/screenshots/ioniq-tools/00-control-dark.jpg" alt="IONIQ Control - Night Theme on Hyundai Gen5W" width="100%">
</p>

### What IONIQ Tools Adds on Your Car Screen

- **1-Tap Wireless CarPlay & Android Auto Settings**: Pause/resume the 5 GHz hotspot live without rebooting, switch modes (`Both` / `CarPlay` / `Android Auto`), configure **CarPlay Climate & Car Page** (`Off` | `View` | `Temp` | `Full`) and **Climate Style** (`Classic` bottom bar | `Apps` | `Ultra`), **Dock Position**, **Square Display Corners**, **EV Routing Battery (`42`–`84 kWh`) & Charging Plugs (`CCS2` / `CCS1` / `NACS` / `CHAdeMO`)**, and **Auto-open CarPlay / Android Auto** on startup.
- **Live EV Power & Efficiency Split-Screen Dashboard**: Upgrades one of the right-hand Split-Screen cards (**Energy**, **Compass**, **Clock**, or **EV**) alongside CarPlay, Android Auto, Navigation, Radio, or Media with a live **`kW` Power & Regenerative Braking 5-minute graph**, a **30-km per-km Efficiency graph** (`kWh/100 km`, `km/kWh`, `Wh/km`, `mi/kWh`), and **6 customizable tiles** across **15 live EV metrics** (SoC, Range, Battery min/max `°C`, 12 V battery, Climate kW, Regen kWh, Fast-charge time, and more).
- **Boot & Safety Quality-of-Life**: **Auto-confirm** the startup safety disclaimer with zero flash, **Fast Boot** (*Navigation later*, making the Home screen responsive ~10–18 s sooner on cold start), and **Block Hyundai OTA Updates** while keeping Bluelink & eCall/SOS working normally.
- **Automatic Cabin Comfort (`Ignition & °C` + `Bluelink Climate`)**: Automatically turn on **heated or ventilated seats & heated steering wheel** at ignition based on outside `°C` and passenger/rear door boarding; add **`Smart` Summer Vent-Only** (fresh-air cabin flush with A/C & heater off), **Fresh Air / Recirculate** intake control, **`Auto °C`** seat comfort, and **15 min – 24 h** runtime to Bluelink remote climate.
- **Vehicle Shortcuts & Diagnostics**: **EU Speed Limit Info (`SLI`)** chime mute on ignition (`OEM` | `Mute 2s` | `CAN`), **Manual Battery Pre-conditioning** without setting a nav charger, independent **Console `★` & Steering-Wheel `★` Button Mappers**, persistent **Top Status Bar** CarPlay & Battery icons, **Custom Boot Logo** (`.mp4` presets or USB `.mp4`), **1-Tap Privacy-Redacted USB Log Export**, Wi-Fi Manager, Dropbear SSH (`:2222`), and a standalone **Linux PTY Terminal**.

<table>
  <tr>
    <td width="50%">
      <img src="docs/screenshots/ioniq-tools/01-home-grid.jpg" alt="Home Grid & Status Bar Shortcuts" width="100%">
      <p align="center"><sub><b>Home Screen & Status Bar</b>: Native Home tiles + persistent top-bar CarPlay & Battery Pre-conditioning shortcuts</sub></p>
    </td>
    <td width="50%">
      <img src="docs/screenshots/ioniq-tools/04-split-ev-power.jpg" alt="Live EV Split-Screen Dashboard (Power)" width="100%">
      <p align="center"><sub><b>Live EV Split-Screen (Power)</b>: Real-time kW draw & green regen 5-min bar graph + 6 customizable EV tiles</sub></p>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="docs/screenshots/ioniq-tools/05-split-ev-efficiency.jpg" alt="Live EV Split-Screen Dashboard (Efficiency)" width="100%">
      <p align="center"><sub><b>Live EV Split-Screen (Efficiency)</b>: Tap the graph to switch to 30-km per-km consumption & Night theme</sub></p>
    </td>
    <td width="50%">
      <img src="docs/screenshots/ioniq-tools/02-carplay-climate-ev.jpg" alt="CarPlay Climate Style & EV Routing" width="100%">
      <p align="center"><sub><b>CarPlay Climate Style & EV Routing</b>: 1-tap EV battery/plug presets & Classic / Apps / Ultra CarPlay styles</sub></p>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="docs/screenshots/ioniq-tools/03-boot-autoproj-ota.jpg" alt="Auto-Confirm, Auto-Open CarPlay, Fast Boot & OTA Blocker" width="100%">
      <p align="center"><sub><b>Boot, Auto-Open & OTA Guard</b>: Dock, Square Corners, Auto-Confirm, Auto-Open CarPlay, Fast Boot & OTA Blocker</sub></p>
    </td>
    <td width="50%">
      <img src="docs/screenshots/ioniq-tools/06-climate-ignition.jpg" alt="Ignition Auto-Heated & Ventilated Seats" width="100%">
      <p align="center"><sub><b>Ignition Auto-Heat & Seat Cool</b>: Per-seat & wheel auto-heat, door detection, summer seat cooling & °C thresholds</sub></p>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="docs/screenshots/ioniq-tools/07-climate-bluelink.jpg" alt="Bluelink Smart Vent-Only & 24h Climate" width="100%">
      <p align="center"><sub><b>Bluelink Remote Climate</b>: Smart Summer Vent-Only, Fresh Air intake, Auto °C front seats & 15m–24h runtime</sub></p>
    </td>
    <td width="50%">
      <img src="docs/screenshots/ioniq-tools/08-vehicle-controls.jpg" alt="Vehicle & Controls - Pre-conditioning, Star Buttons & EU SLI" width="100%">
      <p align="center"><sub><b>Vehicle & Controls</b>: Manual Battery Pre-conditioning, Console & Wheel ★ Mapper, EU SLI Mute & Split-Screen slot</sub></p>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="docs/screenshots/ioniq-tools/09-boot-logo.jpg" alt="Custom Boot Logo & Splash Animation" width="100%">
      <p align="center"><sub><b>Tools, Logs & Custom Boot Logo</b>: Built-in Hyundai / N / Genesis / Kia `.mp4` presets, USB `.mp4` & 1-tap log export</sub></p>
    </td>
    <td width="50%">
      <img src="docs/screenshots/ioniq-tools/11-settings-languages.jpg" alt="6-Language Settings & Vehicle Type" width="100%">
      <p align="center"><sub><b>6 Languages & Powertrain Detection</b>: Instant EN / IT / FR / DE / SV / TR switch & Electric / Hybrid / Petrol filter</sub></p>
    </td>
  </tr>
</table>

---

## How to Install (No Building · No Terminal Needed)

Works on **Windows, Mac, Linux, Chromebook, Android, or iPhone**. You do **not** leave the USB stick plugged into your car - you only plug it in once (~20 seconds) to install, then unplug it and put it in your glovebox.

### Step 1: Download the Ready-to-Use USB Zip

Go to [**Releases (Latest)**](https://github.com/LocalPaperAI/addioCable-HyundaiCarplay/releases/latest) and download **one** file:

- **`IONIQ-AIO-USB-Install.zip`** *(All-in-One: **addioCable** Wireless CarPlay & Android Auto + the [**IONIQ Tools**](#optional-on-screen-companion-app-ioniq-tools) on-screen companion app)*
- **`addioCable-USB-Install.zip`** *(Wireless CarPlay & Android Auto bridge standalone, without the IONIQ Tools app)*
- *Or pick `*-CarPlay-Only.zip` / `*-AndroidAuto-Only.zip` if you only want one wireless protocol.*

### Step 2: Copy Onto Your Jailbreak USB Stick

1. Plug your FAT32/exFAT jailbreak USB stick into your computer (or phone).
2. Unzip the `.zip` file and **copy all files inside directly onto the main (top) folder of your USB stick**:
   - Click **Replace** if asked whether to replace `payload.sh`.
   - Make sure `payload.sh`, `iap2`, `scripts`, and `deploy` sit directly on the USB drive (for example `E:\payload.sh`), **not** inside a subfolder!
3. Safely **eject** the USB stick.

### Step 3: Plug Into Your Car (2–4 Minutes)

> [!NOTE]
> Always do this **parked** with the car in **READY** mode (not just Accessory, so your 12 V battery doesn't drain).

1. Turn the car **ON** and wait until the home screen finishes loading.
2. Plug the USB stick into the car's **front USB data port**.
3. Wait **2–4 minutes** (a message on the screen says that the installation is running): the installer checks your car, generates a unique private 5 GHz Wi-Fi password for your car, installs addioCable, and **reboots the screen automatically**.
4. **Unplug the USB stick** while the screen is restarting (Hyundai logo).

### Step 4: Pair Your Phone Once

1. On your car screen, open **Settings -> Device Connections -> Bluetooth -> Add New** and pair your phone as usual.
   - **iPhone:** Tap **"Use CarPlay"** when prompted on your phone. Done!
   - **Android:** Make sure **Wireless Android Auto** is turned ON in your phone's Android Auto settings, then accept the prompt. Done!
2. Next time you get in the car, it connects automatically in a few seconds.

> **Have two phones in the car?**
> Open **Settings -> Device Connections -> Phone Connection** on the car screen and tap the **projection icon** next to whichever phone you want to switch to (works between iPhone and Android too!).

<details>
<summary><strong>Alternative: Build & install from source (Mac / Linux CLI)</strong></summary>

Zero car files or SSH are needed to build from source either:
```sh
git clone https://github.com/LocalPaperAI/addioCable-HyundaiCarplay.git
cd addioCable-HyundaiCarplay
./install.sh
```
*(Requires `zig`, `llvm`, `rustup` with target `x86_64-unknown-linux-musl`, and `python3`.)*

</details>

---

## How to Update Later

**You do NOT need to uninstall first or re-pair Bluetooth.**

1. Download the newest **`addioCable-USB-Install.zip`** from [**Releases**](https://github.com/LocalPaperAI/addioCable-HyundaiCarplay/releases/latest) and copy its contents onto your USB stick (click **Replace** when asked).
2. Plug the USB stick into your parked car (car ON, screen loaded), wait ~20 seconds for the automatic screen reboot, and unplug the stick.

Your paired phones, chosen wireless mode, and per-car Wi-Fi password stay intact. *(If using Git on Mac/Linux: `git pull && ./install.sh`.)*

---

## How to Uninstall (Back to 100% Factory)

addioCable **never modifies your car's factory firmware partitions**. Pick **whichever method is easiest**:

### Option A: Download the 1-Step Uninstall Zip *(Easiest: Windows, Mac, Linux, or Phone)*

1. Download **`addioCable-USB-Uninstall.zip`** from [**Releases**](https://github.com/LocalPaperAI/addioCable-HyundaiCarplay/releases/latest).
2. Unzip and copy its files (`payload.sh` and `uninstall`) directly onto the top folder of your USB stick (click **Replace** if asked).
3. Plug the USB stick into your parked car (car ON, screen loaded), wait **10–20 seconds** for the screen to reboot automatically, and unplug the stick.

Your car reboots **100% back to factory stock** and writes `UNINSTALLED.txt` on the USB stick to confirm.

### Option B: Create an Empty `uninstall.txt` File *(No Download Needed)*

If you already have your addioCable USB stick, just create a blank file named **`uninstall.txt`** on the top folder of the USB stick and plug it into the car.

### Option C: Command Line or SSH

- **Mac / Linux script:** Run `./uninstall.sh` and plug the USB stick into the car.
- **Over SSH (no USB stick needed):** Run `sh /rw_data/om/iap2/iap2_bridge.sh uninstall` on the head unit.

### Want to Temporarily Pause It Without Uninstalling? *(e.g. to use Home Wi-Fi / SSH)*

Create an empty file named **`disable-ap`** on the USB stick and plug it into the car -> it reboots into stock mode (normal home Wi-Fi & SSH).
Whenever you want Wireless CarPlay/Android Auto back, create an empty file named **`enable-ap`** on the stick and plug it in.

---

## Frequently Asked Questions

<details>
<summary><strong>Can I use addioCable together with IONIQ Tools (ioniqApp) on the same USB stick?</strong></summary>

**Yes - zero file renaming required!** Both projects support bidirectional coexistence: unzip `addioCable-USB-Install.zip` and `IONIQ-Tools-USB-Install.zip` onto the same USB stick in **either order** (click **Replace** if asked), or use the combined **All-in-One (`IONIQ-AIO-USB-Install.zip`)** package (or `./install.sh --aio`).
</details>

<details>
<summary><strong>Do I have to keep the USB stick plugged into my car?</strong></summary>

**No!** Once the screen finishes rebooting after installation, unplug the USB stick and store it in your glovebox. addioCable runs straight from the car's internal storage (`/rw_data`). Keep the USB stick handy in case you ever want to update, switch modes, grab logs, or uninstall.
</details>

<details>
<summary><strong>Does this break Bluelink / Kia Connect?</strong></summary>

**No.** Bluelink uses the car's built-in cellular modem, which addioCable never touches. (Only the car's *home Wi-Fi* client shares the Wi-Fi chip with the CarPlay/AA hotspot, so leave the car's Wi-Fi client turned off while using wireless projection.)
</details>

<details>
<summary><strong>Does wired USB CarPlay / Android Auto still work?</strong></summary>

**Yes.** If you ever plug in a USB cable, wired CarPlay / Android Auto still works normally.
</details>

<details>
<summary><strong>Can I switch between CarPlay-only, Android Auto-only, or Both later?</strong></summary>

**Yes!** Either run `./install.sh --carplay`, `./install.sh --aa`, or `./install.sh --both`, **or** without a terminal just create an empty file named `mode-carplay`, `mode-aa`, or `mode-both` at the top level of your USB stick and plug it into the car (it updates the setting and reboots).
</details>

<details>
<summary><strong>How do I set up Apple Maps EV Routing (charging stops & arrival battery %)?</strong></summary>

1. **Important if your iPhone was already paired before updating:** iOS caches a CarPlay car's EV capability when first paired. If your iPhone auto-connected from an older pairing and **Apple Maps** shows no arrival SoC or `Vehicles` menu, go to **iPhone Settings -> General -> CarPlay -> your car -> Forget This Car**, reconnect CarPlay once, and tap **Connect / Set Up** on the Apple Maps EV Routing prompt *(also remove any old `(null)` / `0%` vehicle card under **Apple Maps -> your profile picture -> Vehicles -> Remove Vehicle** if you tested `v1.1.0`)*.
2. Once CarPlay is connected, open **Apple Maps** on your iPhone -> tap your **profile picture / initials -> Vehicles -> Connect** and choose your preferred charging networks *(if `Vehicles` doesn't appear right away after re-pairing, restart the car screen once using the tiny pinhole button)*.
3. **Platform note:** On **iPhone (CarPlay)**, iOS restricts the iAP2 EV Routing protocol (`0xA101`) exclusively to **Apple Maps** (Google Maps and Waze on iOS cannot read CarPlay EV battery telemetry on any car). On **Android (Wireless or Wired Android Auto)**, **Google Maps EV Routing** (live battery %, arrival SoC forecast, and automatic DC fast-charging stop planning) works automatically out of the box!
4. **Battery capacity & connector presets (Apple Maps + Google Maps):** Defaults are automatic (`77.4 kWh` / `235 kW` CCS2 + Type 2 on E-GMP IONIQ 6/5 & EV6; `49.0 kWh` / `85 kW` CCS2 + Type 2 on Inster). On the IONIQ 6 the size is then learned from the car above 60 % charge and kept for the next drives. If your car has a different battery pack (e.g. **53 kWh** Standard Range, **58 kWh**, **64 kWh** Kona/Niro EV, **72.6 kWh**, **84 kWh**) or North American **CCS1 / NACS** plugs:
   - **1-Tap on the car screen (recommended):** If you installed the **All-in-One (`IONIQ-AIO-USB-Install.zip`)** or **IONIQ Tools**, open **IONIQ Control -> CarPlay & SSH** and tap your battery size under **EV Routing Battery (kWh)** and connector under **EV Charging Plugs**: it updates `/rw_data/om/iap2/extra.conf` and reloads live without rebooting.
   - **Via USB stick (`iap2/extra.conf`):** Or edit/create `iap2/extra.conf` on your addioCable USB stick before installing *(stored at `/rw_data/om/iap2/extra.conf` on the car)* using one of the presets below (setting `ev_battery_kwh` automatically scales the DC fast-charging curve to match):

     | Vehicle / Pack | `iap2/extra.conf` battery line | Auto peak DC curve |
     | :--- | :--- | :--- |
     | **Inster Standard Range (42 kWh)** | `ev_battery_kwh=42.0` | `85 kW` |
     | **Inster Long Range (49 kWh)** | `ev_battery_kwh=49.0` *(auto on Inster)* | `85 kW` |
     | **IONIQ 6 Standard Range (53 kWh)** | `ev_battery_kwh=53.0` | `180 kW` |
     | **IONIQ 5 / EV6 Standard Range (58 kWh)** | `ev_battery_kwh=58.0` | `180 kW` |
     | **Kona Electric / Niro EV (64 kWh)** | `ev_battery_kwh=64.0` | `100 kW` |
     | **2021–2022 IONIQ 5 Long Range (72.6 kWh)** | `ev_battery_kwh=72.6` | `235 kW` |
     | **IONIQ 6 / IONIQ 5 / EV6 Long Range (77.4 kWh)** | `ev_battery_kwh=77.4` *(auto on E-GMP)* | `235 kW` |
     | **2025+ E-GMP Long Range (84 kWh)** | `ev_battery_kwh=84.0` | `235 kW` |

     On the **IONIQ 5** the presets `58.0`, `72.6`, `77.4` and `84.0` follow the battery's state of health (SoH) that the car reports, so an aged pack is not planned with the capacity of a new one (94 % until the car has reported it). Any other number is used as entered.

     Optional regional plug override (omit in Europe/UK/AU where CCS2 + Type 2 is default):
     - **North America (CCS1 + J1772):** `ev_plugs=Combo1:235000,J1772:10900` *(or `180000` on 53/58 kWh)*
     - **North America (NACS / Supercharger):** `ev_plugs=TeslaSupercharger:235000,J1772:10900` *(alias `NACS` also works)*
     - **CHAdeMO:** `ev_plugs=Chademo:62500,J1772:7400`
5. Note on charging indicators: Apple Maps' **Vehicles** list card on iPhone only displays battery `%` and *Last connected* (Apple's `VehicleBatteryView` has no charging bolt icon even on factory EV Routing vehicles); iOS uses the live charging & connector status during active EV charging-stop navigation (target-charge progress) and Siri battery queries.
</details>

<details>
<summary><strong>Does the downloadable zip contain any proprietary Hyundai/LG files or shared Wi-Fi passwords?</strong></summary>

**No - zero!** All pre-built binaries in the zip are compiled strictly from open-source code (`GPL-3.0-or-later`) against clean-room glibc 2.25 stubs, and patch your car's own stock files in memory/tmp at runtime. Each car also generates its own unique 96-bit random WPA2 Wi-Fi password from `/dev/urandom` on first boot (`/rw_data/om/iap2/ap.psk`), so no two cars ever share a Wi-Fi password.
</details>

<details>
<summary><strong>What if something goes wrong or the screen freezes?</strong></summary>

1. addioCable has a built-in **boot safety guard**: if the system ever fails to start cleanly twice in a row, it automatically falls back to stock mode on the next boot.
2. You can also press the tiny **pinhole reset button** next to the climate/media controls (using a paperclip/SIM ejector) to restart the infotainment screen immediately, or use **`uninstall.txt`** on the USB stick to revert to 100% factory stock.
</details>

---

## Troubleshooting & Reporting an Issue

Running into a connection snag, Android Auto hang, or missing Turn-by-Turn on a new car model? Please open a [**GitHub Issue**](https://github.com/LocalPaperAI/addioCable-HyundaiCarplay/issues/new/choose) (rather than Discord chat, where logs get buried) and attach **`addioCable-bugreport.txt`**:

1. **Prepare your USB stick:** Download **`addioCable-USB-Collect-Logs.zip`** from [**Releases**](https://github.com/LocalPaperAI/addioCable-HyundaiCarplay/releases/latest) and unzip it onto your USB stick - **or** simply create an empty file named **`collect.txt`** *(or `collect`)* on your existing addioCable USB stick *(Mac/Linux CLI: `./install.sh --collect`)*.
2. **Plug into your car (a minute or two, no reboot):** Right after the issue happens (car **ON** and parked), plug the USB stick in and wait until **"addioCable - Logs Ready"** pops up on the car screen, then unplug it.
3. **Open a GitHub Issue:** Go to [**New Issue**](https://github.com/LocalPaperAI/addioCable-HyundaiCarplay/issues/new/choose) and drag **`addioCable-bugreport.txt`** from your USB stick directly into the issue box.

> [!TIP]
> **Safe to share publicly:** Wi-Fi passwords (`ap.psk`), VINs, phone numbers, and unique device MAC addresses are **automatically removed on the car** before writing `addioCable-bugreport.txt`. You can double-click `addioCable-bugreport.txt` in Notepad/TextEdit to review it yourself before uploading! Full guide: [docs/REPORTING-ISSUES.md](docs/REPORTING-ISSUES.md).

---

## For Developers & Advanced Users

Everything under the hood is preserved and documented in full:

- **Detailed Guides:**
  - [docs/INSTALL.md](docs/INSTALL.md): Full step-by-step install, update, mode switching, and troubleshooting guide
  - [docs/REPORTING-ISSUES.md](docs/REPORTING-ISSUES.md): How to grab auto-redacted logs (`addioCable-bugreport.txt`) and open a GitHub Issue
  - [docs/SUPPORTED.md](docs/SUPPORTED.md): Supported vehicles, firmware builds, and exact SHA-256 preflight hashes
  - [docs/REPRODUCE.md](docs/REPRODUCE.md): Manual from-scratch build commands & verification hashes
  - [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md): Data path, boot sequence, and OEM integration
  - [docs/fixAudio.md](docs/fixAudio.md): Root cause and fix for the wireless AirPlay audio stutter (`frames=1`, `ema_ms=500`)
  - [docs/RUNBOOK.md](docs/RUNBOOK.md) & [docs/TESTING.md](docs/TESTING.md): Operations runbook & car verification checklists
  - [usb-control/README.md](usb-control/README.md): Offline USB stick markers & log collection
  - [CONTRIBUTING.md](CONTRIBUTING.md): Build requirements, target constraints, and testing
  - [CHANGELOG.md](CHANGELOG.md): Full release history

<details>
<summary><strong>How It Works (Architecture Diagram)</strong></summary>

```mermaid
flowchart LR
  subgraph Phone["Phone (iOS / Android)"]
    ios["CarPlay (iAP2 + AirPlay)"]
    aa["Android Auto (BT WPP + TCP :5288)"]
  end

  subgraph HU["Head Unit (Linux Gen5W_L)"]
    vbtd["patched vbtd<br/>(/tmp/vbtd)"]
    iap2bt["iap2bt (LIVI + WPP)<br/>MFi + HUD + Switcher :7099"]
    wlan["wlan0 · 5 GHz VHT80 AP<br/>IONIQ5/6-CarPlay · Inster/EV6-CarPlay"]
    app["AppProjection<br/>(stock AirPlay + AA receiver)"]
    shim["libcpaac.so<br/>(bind-mounted shim)"]
    alsa["DeviceALSA<br/>plug:main_mixer"]
  end

  ios -- "BT RFCOMM · iAP2" --> vbtd
  aa -- "BT RFCOMM · WPP" --> vbtd
  vbtd -- "RX/TX FIFOs" --> iap2bt
  iap2bt -- "5 GHz Wi-Fi creds + StartSession" --> ios
  iap2bt -- "5 GHz Wi-Fi creds (WPP)" --> aa
  ios -- "5 GHz Wi-Fi · AirPlay :7000" --> wlan --> app
  aa -- "5 GHz Wi-Fi · AA TCP :5288" --> wlan --> app
  app -. "AAC/Opus · playout fix · TCP 6MB + VideoSink · iAP2/AA ctrl" .-> shim
  app -- "PCM" --> alsa
```

- **Bluetooth bootstrap:** A runtime-patched copy of `vbtd` taps SPP bytes to `iap2bt`, which authenticates CarPlay via the car's MFi chip and routes Android Auto Bluetooth WPP frames to `libcpaac.so`.
- **In-process shim (`libcpaac.so`):** Bind-mounted over `/app/lib/libCarPlayAppFramework.so` *before* `AppProjection` starts (keeping `AppProjection` signature-intact). Handles AAC-LC 102 / Opus audio, exact-frame playout (`frames=1`) + per-handle EMA (`ema_ms=500`), in-session iAP2 & NowPlaying bridging, native `liblinux-head-unit.so` WPP injection, 6 MB TCP autotuning + WMM `AC_VI` QoS on `:5288`, `VideoSink` `maxUnacked=8`, and clean cross-protocol switch teardown.

</details>

<details>
<summary><strong>All Offline USB Control Markers</strong></summary>

Drop an empty file with any of these names at the root of the USB stick and plug it into the car (renamed to `<marker>.done` after running so it never loops):

| Marker | Reboot? | Effect |
|---|:---:|---|
| `uninstall` or `uninstall.txt` | Yes | Complete removal + reboot to 100% factory stock (writes `UNINSTALLED.txt`) |
| `mode-carplay` / `mode-aa` / `mode-both` | Yes | Switch wireless mode offline |
| `disable-ap` / `enable-ap` | Yes | Temporarily pause addioCable (stock home Wi-Fi + SSH) or re-enable it |
| `collect` / `collect-keep` | No | Copy logs & diagnostics to `collected/` and `diag/` on the USB stick; `00-index.txt` in `addioCable-logs.tar.gz` says what each file is |
| `ampdu-default` | Yes | Built-in Wi-Fi back to its defaults after a test with `ampdu-lowlat`, `ampdu-stock` or `ampdu-txaggr-on` |
| `hudshim-off` / `hudshim-on` | No / Yes | Disable or re-enable the early `libhudshim.so` cluster compass filter (on by default) |
| `flight-box` / `flight-off` | No | Start or stop the low-wear in-drive anomaly recorder. It ends by itself after 10 starts of the car; the marker again starts anew |
| `diag-on` / `diag-off` | No | Toggle heavy diagnostics (off by default: they cost CPU and eMMC wear); goes off by itself after 10 starts |
| `sniff-on` / `sniff-off` | Yes | Toggle 15-minute UDP pcap capture on `wlan0` at boot (off by default) |
| `frames-on` / `frames-off` | No | Live A/B toggle for exact-frame playout timeline (default: on) |
| `delay-on` / `delay-off` | No | Live A/B toggle for `snd_pcm_delay` 500 ms EMA (default: on) |
| `aa-precond-on` / `aa-precond-off` | No | Start HV battery preconditioning automatically on the way to a DC fast charger (50 kW+) in **Google Maps (Android Auto)** and **Apple Maps EV Routing (CarPlay)**; can also be toggled directly on screen in **IONIQ Control -> Vehicle & Controls** (needs IONIQ Tools; default: off) |
| `aa-dpi-<80..400>` / `aa-dpi-stock` | No | Live Android Auto display DPI / UI scale override (e.g. `aa-dpi-160` for smaller UI & Coolwalk split-screen, `aa-dpi-stock` restores stock 240 DPI; also accepts `aa-dpi.txt` with `80..400` or `aa_dpi=` in `display.conf`) |
| `aa-dhu-on` / `aa-dhu-off` | No | Experimental: report the car to Android Auto as Google's Desktop Head Unit, for official parked apps such as YouTube and Layby **while stationary or charging only**. Off by default; driving restrictions are not touched; works only while Google accepts these names. If an app does not appear, forget the car in Android Auto on the phone and pair again. |
| `aa-gal-latest` / `aa-gal-16` / `aa-gal-stock` | No | Android Auto protocol version the car asks the phone for: `6.2` (experimental, off by default; adds parked video apps such as YouTube **while stationary**, if the phone allows them), `1.6` (**default**; rich cluster directions) or the car's own `1.5`. If Android Auto does not start or misbehaves at `6.2`, use `aa-gal-16`. |
| `ht40-on` / `vht80-on` / `no-vht` | Yes | Pin 5 GHz AP width to 40 MHz `HT40`, 80 MHz `VHT80`, or 20 MHz single-channel (`no-vht`, `vht-on` clears; 20 MHz is the default on EU units). Each one replaces the others |
| `band-24` / `band-5` | Yes | Pin the Wi-Fi AP to 2.4 GHz (`ch 6`) or restore 5 GHz (`ch 36/149`, default) |
| `corners-on` / `corners-off` | No | Edge-to-edge square CarPlay video without black rounded corner triangles (default: off; reconnect CarPlay; see [docs/CORNERS.md](docs/CORNERS.md)) |
| `theme-vehicle` / `theme-sensor` / `theme-dark` / `theme-light` | No | Sync CarPlay Light/Dark mode with the car's own Day/Night GUI theme (`theme-vehicle`, default), stock ambient sensor, or pinned Dark/Light |
| `vs-on` / `vs-off` | No | Enable or disable CarPlay Climate Bar, live Car Page telemetry, Car Volume & Car Notices (read-only unless `cmd-temp` or `cmd-all` is set; see [docs/VEHICLE-STATE.md](docs/VEHICLE-STATE.md)) |
| `cmd-temp` / `cmd-all` / `cmd-off` | No | Controls permitted with `vs-on`: `cmd-temp` allows dual-zone set temperatures; `cmd-all` enables full HVAC, blower, AUTO, A/C, SYNC, defrost, vents, seat heating/ventilation, heated steering wheel & Car Volume sliders; `cmd-off` returns to read-only |
| `vs-classic` / `vs-ultra` | No | `vs-classic` (default): bottom-dock Climate & Car Page with rock-solid session setup (no re-pairing, no theme download); `vs-ultra`: opt-in Full CarPlay Ultra theme (`Climate` & `Vehicle` apps; requires *Forget This Car* once on first activation). The audio path is the same in every style |
| `vs-radio` / `vs-radio-read` / `vs-radio-off` | No | Experimental, off by default, needs `vs-ultra` or `vs-apps`: the FM stations the car receives, the tuned one and its RDS text in CarPlay's Radio app, with the station logos the car has. A tap on a station starts it in the car (not with `vs-radio-read`), Next / Previous go through the list. DAB: only the station that is on, with its text and logo, and Next. Pause sets the media volume to 0 until Play, another station or another source. Connect the phone again afterwards |
| `dock-bottom` / `dock-default` | No | Pin the CarPlay dock along the bottom edge or restore the classic vertical side dock (reconnect CarPlay) |
| `lang-en` / `lang-de` / `lang-fr` / `lang-it` / `lang-sv` / `lang-tr` / `lang-pl` / `lang-es` / `lang-sk` | No | Set language (**English**, **Deutsch**, **Français**, **Italiano**, **Svenska**, **Türkçe**, **Polski**, **Español**, **Slovenčina**) for CarPlay's Vehicle / Car Page, Car Notices, and on-screen diagnostic pop-ups (automatically synced with **IONIQ Control**) |
| `reboot` | Yes | Clean head-unit reboot without pressing the pinhole button |

See [usb-control/README.md](usb-control/README.md) for details.

</details>

<details>
<summary><strong>Manual Build Commands & Repository Map</strong></summary>

```sh
# Manual build equivalent of ./install.sh:
HOST=<ssh-user>@<unit> PORT=2222 build/iap2-bridge/collect_from_unit.sh
build/iap2-bridge/build_iap2bt.sh
scripts/build-socketonly-shim.sh
CPINC=/tmp/cpaac-sock/cpaac.inc build/iap2-bridge/make_bundle.sh
scripts/make-release.sh
./install.sh --both /Volumes/<STICK>
```

| Path | Role |
|---|---|
| [install.sh](install.sh) / [uninstall.sh](uninstall.sh) | Guided installer/updater and auto-detecting uninstaller |
| [vendor/cpaac.c](vendor/cpaac.c) / [vendor/aawireless.c](vendor/aawireless.c) | `libcpaac.so` shim (audio, playout fix, NowPlaying, Android Auto WPP + TCP/VideoSink acceleration, AA Nav TBT hook, switch teardown) |
| [templates/iap2_bridge.sh.in](templates/iap2_bridge.sh.in) | Head-unit orchestration (`boot`, `bootrun`, `on`, `status`, `off`, 5 GHz VHT80 AP, UI overlays) |
| [usb-control/payload.sh](usb-control/payload.sh) | Offline USB stick controller (preflight, deploy, rollback, markers) |
| [build/iap2-bridge/](build/iap2-bridge/) | Host build toolchain (`collect_from_unit.sh`, `mkpatch_mac.py`, `cave.s`, `build_cpaac_zig.sh`, `make_bundle.sh`) |
| [scripts/](scripts/) | `preflight.sh`, `make-release.sh`, `build-socketonly-shim.sh`, `flight_watch.sh`, `probe-wifi.sh` |
| [third_party/ioniq5-mods/](third_party/ioniq5-mods/) | Vendored GPL-3.0 upstream base (`iap2bt` Rust daemon + `opus-1.6.1`) |

</details>

<details>
<summary><strong>Hardware Specs & Roadmap</strong></summary>

| | |
|---|---|
| **Vehicles** | **Hyundai IONIQ 6** (verified), **Hyundai IONIQ 5** (verified), **Hyundai Inster** (verified), **Kia EV6** (verified), **Hyundai Elantra / i30 Sedan `CN7_PE` / `CN7N_PE`** (verified), **Hyundai Tucson `NX4` ICE/HEV** (verified): Linux Gen5W_L |
| **Firmware** | `S5W_L.001.001.260128` / `S5W_L.001.001.260820` (universal bundle) |
| **SoC / OS** | Intel Atom A3930 · Linux 4.1 · glibc 2.25 |
| **Wi-Fi / BT** | Broadcom BCM4359 (`bcmdhd` PCIe/SDIO, 5 GHz VHT80) · `vbtd-51` |

**Architecture & deep-dive docs:**
- [CarPlay Climate, Car Page, Volume & Ultra (`iap2vs`)](docs/VEHICLE-STATE.md)
- [Square Display Corners (`cornerMasks`)](docs/CORNERS.md)
- [Exact-Frame Audio Playout & Delay Smoothing](docs/fixAudio.md)
- [Vehicle CAN / D-Bus Mapping Reference](docs/TODO-VEHICLE-MAPPING.md)

</details>

### CarPlay Climate, Car Page, Display Corners & Theme Sync

With **`IONIQ-AIO-USB-Install.zip`** (bundling **addioCable** + **IONIQ Tools**), you can toggle **CarPlay Climate & Car Page** (`Off` | `View` | `Temp` | `Full`), **CarPlay Dock Position** (`Auto` | `Bottom` | `Side`), **CarPlay Display Corners** (`Rounded` | `Square`), **EV Routing Battery / Plugs**, and **Display Language** (`English` | `Deutsch` | `Français` | `Italiano`) directly on the car's touchscreen in **IONIQ Control → CarPlay & SSH**: no USB markers or terminal needed.

If you use **addioCable standalone**, you can configure the same options offline by placing empty marker files on your USB stick and plugging it into the car for ~5 seconds (no reboot required - just reconnect CarPlay):

| Empty file on USB stick | What it configures |
|---|---|
| `vs-on` / `vs-off` | Enable or disable CarPlay bottom climate bar, live **Vehicle / Car Page** telemetry, **Car Volume** sliders, and **Car Notices** |
| `cmd-temp` / `cmd-all` / `cmd-off` | `cmd-temp`: driver/passenger temperature control · `cmd-all`: full HVAC, blower, A/C, AUTO, SYNC, defrost, vents, heated/ventilated seats, heated steering wheel & Car Volume · `cmd-off`: read-only |
| `vs-ultra` / `vs-classic` | `vs-classic` *(default)*: bottom-dock climate + Car Page with zero re-pairing · `vs-ultra`: opt-in Full CarPlay Ultra (`Climate` & `Vehicle` apps; requires *Forget This Car* once on iPhone with mobile data active) |
| `corners-on` / `corners-off` | Edge-to-edge square CarPlay corners (removes the 4 black rounded corner triangles) or stock iOS rounded corners |
| `dock-bottom` / `dock-default` | Pin horizontal bottom dock or classic vertical side dock |
| `theme-vehicle` / `theme-sensor` / `theme-dark` / `theme-light` | Sync CarPlay Day/Night mode with the car's GUI theme *(default)*, stock ambient light sensor, or pinned Dark / Light |
| `lang-de` / `lang-fr` / `lang-it` / `lang-sv` / `lang-tr` / `lang-pl` / `lang-es` / `lang-sk` / `lang-en` | Localize CarPlay's Vehicle / Car Page, Car Notices, and head-unit diagnostic pop-ups into **Deutsch**, **Français**, **Italiano**, **Svenska**, **Türkçe**, **Polski**, **Español**, **Slovenčina**, or **English** |

Full protocol and CAN/D-Bus documentation: [docs/VEHICLE-STATE.md](docs/VEHICLE-STATE.md).

---

## Support the Project

**addioCable** is 100% free and open-source. If it saved you from buying a wireless dongle or made your daily drives better, you can support the project on Ko-fi:

[![Support me on Ko-fi](https://ko-fi.com/img/githubbutton_sm.svg)](https://ko-fi.com/iannedev)

- Every € donated goes straight to active development (AI subscriptions, test hardware, and devices).
- Once the project reaches stable, donations go directly to an **Italian Diabetes Research Lab**.

---

## Credits & License

Built on `ioniq5-mods` by **cloudpapi**: Based on LIVI by Lasse Heitgres (https://github.com/f-io/LIVI) (**GPL-3.0-or-later**):
- **Hyundai Inster `2D` cluster CAN layout:** informed by [cohaolain/ndg](https://github.com/cohaolain/ndg), road-tested on Inster by **Keevy**
- **Early zero-restart `libhudshim.so` compass filter, Gen3 next-maneuver & `< 1 km` cluster TBT distance fixes, `Gen3`/`2d` profile diagnosis, and IONIQ 6 EV routing & CAN-FD captures:** **[Kelyaenn](https://github.com/kelyaenn)**
- **Imperial miles/yards Gen3 cluster TBT support & per-model AP SSID auto-naming (verified on IONIQ 5):** **[Will Wilson (@thewillwilson)](https://github.com/thewillwilson)**
- **Linux host build support & Wireless Android Auto / multi-device feedback:** **[Lucy (@GooseyTheLucy)](https://github.com/GooseyTheLucy)**
- **First-boot `dhcp_up` / `write_conf` ordering diagnosis & EU 2024 Hyundai Elantra (`CN7_PE`, `260820`) verification:** **[@Adrixop95](https://github.com/Adrixop95)**
- **EU 2023 Hyundai Tucson (`NX4` HEV, `260820`) Wireless CarPlay & cluster TBT verification:** **[@brightsider](https://github.com/brightsider)**
- **EU Hyundai Tucson (`NX4` ICE, `260820`, `NX4AS.S5BLC.ARU`, `ERIS 1.0.1`) Wireless CarPlay, Wireless Android Auto, cluster TBT & IONIQ Tools verification:** **[@niz93](https://github.com/niz93)**
- **EU MY22 Hyundai IONIQ 5 (`NE` AWD Long Range, `260820`) Wireless CarPlay, CarPlay Ultra, Windscreen HUD + cluster TBT & Apple Maps EV routing verification:** **[@sbabaff](https://github.com/sbabaff)**

See [LICENSE](LICENSE) and [NOTICE.md](NOTICE.md). Proprietary Hyundai/LG binaries, Wi-Fi passwords (`AP.txt`), and unit logs are strictly excluded and never committed.
