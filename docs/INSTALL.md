# Step-by-Step Install, Update & Uninstall Guide

This guide walks you through installing, updating, or removing **addioCable** (Wireless Apple CarPlay & Wireless Android Auto) on a rooted **Hyundai/Kia Linux Gen5W_L** head unit (`260128` or `260820`).

> [!IMPORTANT]
> **Safety first:** Always plug in the USB stick while **parked** with the car in **READY** mode (engine/EV system ON — not just Accessory, which can drain the 12 V battery). Never modify the head unit while driving.

---

> **No built-in Wi-Fi?** Run the [USB Wi-Fi probe](USB-WIFI.md) before installation. Stop if preflight refuses the unit.

## 1. What You Need

1. **A supported, already-rooted car** (software version ending in `260128` or `260820` — check in **Settings -> General -> Version Info**; see [SUPPORTED.md](SUPPORTED.md)).
2. **Your FAT32/exFAT jailbreak USB stick** (the same USB stick your jailbreak/SINON uses).
3. **Any computer or phone** (Windows, Mac, Linux, Chromebook, Android, or iPhone/iPad) — **no compiling and no terminal required!**

---

## 2. Easy Install (Ready-to-Use Zip — Recommended)

### Step A — Copy the Zip Contents Onto Your USB Stick

1. Go to [**GitHub Releases (Latest)**](https://github.com/LocalPaperAI/addioCable-HyundaiCarplay/releases/latest) and download **one** package:
   - **`addioCable-USB-Install.zip`** *(Recommended — Both Wireless CarPlay & Wireless Android Auto)*
   - **`addioCable-USB-Install-CarPlay-Only.zip`** *(Apple CarPlay only)*
   - **`addioCable-USB-Install-AndroidAuto-Only.zip`** *(Android Auto only)*
2. Unzip the file and copy **everything inside** directly onto the **top (root) folder** of your USB stick:
   - If asked whether to replace `payload.sh`, click **Replace**.
   - Your USB stick's top folder should look like this (do **not** put them inside an extra subfolder):
     ```text
     USB Stick (e.g. E:\ or /Volumes/USB)
     ├── payload.sh
     ├── deploy
     ├── SHA256SUMS
     ├── iap2/
     └── scripts/
     ```
3. Safely **eject** the USB stick.

### Step B — Plug Into Your Car (~20 Seconds)

1. Turn your car **ON (READY)** and wait until the infotainment home screen is completely loaded.
2. Plug the USB stick into the **front USB data port** (the same port you use for wired CarPlay).
3. Wait **15–30 seconds** without touching anything:
   - First, the installer runs a **safety preflight check** (`scripts/preflight.sh`) and verifies `SHA256SUMS`. If your car's firmware or Wi-Fi hardware doesn't match, it stops immediately without changing a single file and explains why in `INSTALL.log` on the stick.
   - If your car matches, it generates a unique private 5 GHz Wi-Fi password for your car (`/rw_data/om/iap2/ap.psk`), installs addioCable, enables autostart, and **reboots the screen automatically**.
4. **Unplug the USB stick** while the screen is restarting (Hyundai logo). You do **not** leave the USB stick in the car!

### Step C — Pair Your Phone Once

1. On the car screen, go to **Settings -> Device Connections -> Bluetooth -> Add New**.
2. Pair your phone over Bluetooth:
   - **iPhone:** Tap **"Use CarPlay"** when iOS prompts you. Wireless CarPlay launches automatically over the 5 GHz Wi-Fi hotspot — named after your custom vehicle name in **Settings -> Device Connections -> Bluetooth -> Vehicle Name** if you set one, or auto-named from the head unit's model (`IONIQ5-CarPlay`, `IONIQ6-CarPlay`, `Inster-CarPlay`, `EV6-CarPlay`, `Elantra-CarPlay`; `Hyundai-CarPlay` fallback).
   - **Android:** Make sure **Wireless Android Auto** is enabled in your phone's Android Auto settings, then accept the prompt. Wireless Android Auto launches automatically over the 5 GHz hotspot.
3. Next time you start the car, it connects automatically in a few seconds.

### Switching Between Two Phones in the Car

If both an iPhone and an Android phone (or two iPhones / two Android phones) are paired:
1. Open **Settings -> Device Connections -> Phone Connection** on the car screen.
2. Tap the **projection icon** next to the phone you want to switch to.
3. addioCable cleanly disconnects the active phone and starts wireless projection on the phone you tapped (even if its Bluetooth wasn't connected yet).

---

## 3. How to Update Later

**You do NOT need to uninstall or re-pair Bluetooth.**

1. Download the latest **`addioCable-USB-Install.zip`** from [**Releases**](https://github.com/LocalPaperAI/addioCable-HyundaiCarplay/releases/latest) and copy its contents onto your USB stick (click **Replace** when asked).
2. Plug the stick into your parked car (car ON, screen booted), wait ~20 seconds for the automatic screen reboot, and unplug it.

Your paired phones, wireless mode, and per-car Wi-Fi password are kept intact.

---

## 4. How to Switch Wireless Mode Later (CarPlay / Android Auto / Both)

- **No terminal (any OS):** Create an empty file named `mode-carplay`, `mode-aa`, or `mode-both` at the top level of your USB stick (or unzip the matching `-CarPlay-Only.zip` / `-AndroidAuto-Only.zip`) and plug it into the car. It updates `/rw_data/om/iap2/mode.conf` and reboots automatically.
- **With Mac/Linux script:** `./install.sh --carplay`, `./install.sh --aa`, or `./install.sh --both`.

---

## 5. How to Uninstall (100% Back to Factory)

addioCable **never touches your car's factory firmware partitions**. Pick whichever method is easiest:

### Method 1 — 1-Step Uninstall Zip *(Easiest — Windows, Mac, Linux, or Phone)*

1. Download **`addioCable-USB-Uninstall.zip`** from [**Releases**](https://github.com/LocalPaperAI/addioCable-HyundaiCarplay/releases/latest).
2. Unzip and copy its files (`payload.sh` and `uninstall`) onto the top folder of your USB stick (click **Replace** if asked).
3. Plug it into your parked car (car ON, screen fully booted), wait **10–20 seconds** for the automatic screen reboot, and unplug the stick.

addioCable removes itself completely, writes **`UNINSTALLED.txt`** onto the stick, and reboots your screen **100% back to factory stock**.

### Method 2 — Create an Empty `uninstall.txt` File

Create an empty file named **`uninstall.txt`** (or **`uninstall`**) at the top level of your existing addioCable USB stick and plug it into the car.

### Method 3 — Script or SSH

- **Mac / Linux script:** `./uninstall.sh`
- **Over SSH (no USB stick needed):** `sh /rw_data/om/iap2/iap2_bridge.sh uninstall`

---

## 6. Temporarily Boot Stock (To Use Home Wi-Fi & SSH Again)

1. Create an empty file named **`disable-ap`** on the USB stick and plug it into the car -> reboots into stock mode (home Wi-Fi + SSH active).
2. When finished, create an empty file named **`enable-ap`** on the USB stick and plug it into the car -> reboots back into Wireless CarPlay / Android Auto.

---

## 7. Building From Source (Developers / Advanced Users)

Zero proprietary car files are needed to build from source (uses Zig's clean-room glibc 2.25 stubs and tracked `cave.s` patch blobs):

```sh
# One-time toolchain setup (macOS Homebrew example):
brew install zig llvm rustup python3
rustup default stable
rustup target add x86_64-unknown-linux-musl

# Clone & guided build + USB write:
git clone https://github.com/LocalPaperAI/addioCable-HyundaiCarplay.git
cd addioCable-HyundaiCarplay
./install.sh

# Or build the 4 public ready-to-unzip USB .zip packages in dist/:
./scripts/build-socketonly-shim.sh
PUBLIC_RELEASE=1 CPINC=/tmp/cpaac-sock/cpaac.inc ./build/iap2-bridge/make_bundle.sh
./scripts/make-release.sh
```

---

## 8. Quick Troubleshooting

- **Nothing happened when I plugged in the USB stick:**
  Check that `payload.sh` is at the top level of the USB drive (not inside a subfolder), and inspect `INSTALL.log` and `CONTROL.log` on the stick. If preflight refused the unit, `INSTALL.log` explains why (and nothing on your car was modified).
- **Want to share logs to get help?**
  Download **`addioCable-USB-Collect-Logs.zip`** from [**Releases**](https://github.com/LocalPaperAI/addioCable-HyundaiCarplay/releases/latest) (or create an empty file named **`collect.txt`** / **`collect`** on your USB stick) and plug it into your parked car (does **not** reboot). Wait **10–15 seconds** until **"addioCable - Logs Ready"** pops up on the car screen, unplug the stick, and drag **`addioCable-bugreport.txt`** into a [**New GitHub Issue**](https://github.com/LocalPaperAI/addioCable-HyundaiCarplay/issues/new/choose) (Wi-Fi passwords, VINs, phone numbers, and unique MACs are removed automatically — see [REPORTING-ISSUES.md](REPORTING-ISSUES.md)).
- **Community software notice:** addioCable is a community mod for rooted head units provided with no warranty — use at your own risk.
