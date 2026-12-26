# Changelog

All notable updates to **`addioCable`** (Wireless Apple CarPlay & Wireless Android Auto for Hyundai/Kia Gen5W_L) are listed below in plain language, newest first. Low-level engineering notes are tucked into expandable **Technical details** sections under each release.

---

## v1.2.64-beta1 — 2026-12-26 — Faster Cold-Boot Phone Dialling (`ap.ready` Before Radio Readbacks, `#102`)

- **Faster cold-boot CarPlay & Android Auto dialling (`#102`, contributed by `@Adrixop95`):**
  - Reuses the already-built CarPlay Beacon IE in `chanim_apply()`, replaces ~20 early-boot `awk` invocations in `usb_mounts()` with an in-shell `/proc/mounts` reader, and defers diagnostic read-back logging (`power save`, `carplay_ie`, `CIM after`) to `radio_report()` *after* `ap.ready` opens — keeping every radio setting applied in the exact same order before `ap.ready` while shaving ~3–4 seconds off cold-boot `ConnectSPP` timing.

<details>
<summary>Technical details</summary>

- `templates/iap2_bridge.sh.in`, `tests/boot-ids.sh`, `tests/carplay-ie.sh` (`#102`):
  - Adds zero-fork `usb_mounts()` (`while read -r ... < "$MOUNTS"`), reuses `_ves` (`6b03000a01dd??00a040*`) across `ap_up_saved` -> `chanim_apply`, moves read-only `iw`/`wl` status logging to `radio_report()` after `ap.ready` (with standalone `_wln` fallback), and verifies `ap_finish` ordering + BusyBox `/bin/sh` execution on the Gen5W_L VM.
</details>

---

## v1.2.63 — 2026-12-26 — 0% Idle CPU on Non-EV Cars, Persistent Fast `/info` CarPlay Handshake & Bundled `IONIQ Tools v2.8.33` (`#100`, `#101`, `ioniqApp#41`)

- **Eliminates 100%-of-one-core CPU spin in `iap2bt` on petrol/hybrid cars and `ev=0` setups (`#100`, found on Elantra CN7 `260820` & fixed by `@Adrixop95`):**
  - **What happened:** When Apple Maps EV routing was inactive (on petrol/hybrid vehicles or when `ev=0` was set), `iap2bt` passed `VehicleFeed::quiet()` into the CarPlay session loop. Because `VehicleFeed::quiet()` immediately dropped its internal sender, `changed().await` returned an error without waiting on every iteration — keeping one of the head unit's two CPU cores pinned near 100% for the entire Wireless CarPlay session.
  - **How it is fixed:** Keeps a silent `Vehicle` instance alive so the CarPlay accessory loop sleeps at ~0% CPU when EV routing is off, without sending any EV messages to the iPhone.
- **Keeps the fast 26 ms CarPlay `/info` handshake active across reconnects (`#101`, contributed by `@Adrixop95`):**
  - Consumes the marked `/info` dictionary address once (`fp_marked()` atomic compare-and-clear) and clears it again on `startSession`, preventing small post-`startSession` `SETUP` plists that reuse the freed heap address from being miscounted as failed `/info` attempts and turning off the fast 26 ms binary-plist serializer (`1.3 s → 26 ms`) for subsequent reconnections in the same drive.
- **Bundled `IONIQ Tools v2.8.33` in All-in-One (`IONIQ-AIO-USB-*.zip`) packages (`ioniqApp#41`, contributed by `@Gust3n`, reviewed by `@Adrixop95`):**
  - **Automatic Kia (`Kia Control`) & Hyundai (`IONIQ Control`) Neon Dark / Night themes:** Automatically detects Kia vs Hyundai head units and adapts the app name (**Kia Control** / **Kia Tools** vs **IONIQ Control** / **IONIQ Tools**), **Kia Connect** vs **Bluelink** labels, purple/magenta Neon Dark palette, Home Screen tiles & icons, split-screen widgets, Terminal header, and system pop-ups across all 8 languages (with a manual **Auto / Hyundai / Kia** selector in Settings).
  - **Automatic vehicle language detection (`Auto (Car)`):** Automatically syncs with the car's active infotainment language (**DE**, **EN**, **ES**, **FR**, **IT**, **PL**, **SV**, **TR**) on install, at boot, and on live language changes, plus lighter tab-aware background polling and atomic `settings.conf` writes.

<details>
<summary>Technical details</summary>

- `third_party/ioniq5-mods/iap2-bridge/src/main.rs` (`#100`):
  - Replaces `VehicleFeed::quiet()` (whose dropped `tokio::sync::watch::Sender` caused `Receiver::changed().await` inside `livi_helper_stack::bringup::run_accessory` to return `Err(RecvError)` immediately on every loop turn) with `let silent = Vehicle::default(); silent.feed()` (+ async regression test `feed_without_ev_routing_waits`).
- `vendor/cpaac.c`, `tests/fast-info.sh` (`#101`):
  - Adds `fp_marked()` (`__atomic_compare_exchange_n(&g_vs_info, &want, NULL, 0, __ATOMIC_ACQ_REL, __ATOMIC_RELAXED)`) and clears `g_vs_info = NULL` in `fp_confirmed()` so recycled `CFDictionary` pointers after `CFRelease(info)` never re-enter `fp_info()` / `fp_count()`, with heap-reuse regression tests in `tests/fast-info.sh`.
- `.github/workflows/release.yml`:
  - Pins `IONIQAPP_REF` to `7badc3bbd648aeed4ddc8f3231dec072b63f450b` (`LocalPaperAI/ioniqApp` `v2.8.33`).
</details>

---

## v1.2.62 — 2026-12-26 — Split-Screen Climate Bar Overlap Fix (`Classic + VS`), Plain Hotspot Safety Net + Real `wpa_supplicant 2.5` CI Verification, and Post-Pairing Bluetooth Settle Guard (`#95`, `#96`, `#97`, `#98`)

- **Fixes CarPlay climate bar overlapping navigation & media controls in Hyundai `1280×720` Split-Screen (`#95`, `#96`, reported by `@MMMZZZZ`, `SETUP` sync contributed by `@Adrixop95`):**
  - **What happened:** When **Classic** CarPlay style was combined with **CarPlay Climate & Radio (`vs_listen`)** and **Square Corners** (`corners.conf`), `corners_apply()` bypassed `dock_info()` (`viewAreas` with `safeArea` and `viewAreaStatusBarEdge`) and the session `SETUP` reply only enabled `"viewAreas"` for themed `Apps`/`Ultra` sessions. In Hyundai's `1280×720` Split-Screen layout, iOS kept rendering a bottom dock + climate bar directly on top of CarPlay app buttons instead of reserving safe padding and switching to a Side dock.
  - **How it is fixed:** `libcpaac.so` now always emits the full `dock_info()` `viewAreas` (`safeArea` inset + `viewAreaStatusBarEdge: 2` Side dock in `1280×720` Split-Screen, bottom dock with `safeArea` in `1920×720` Full-Screen) and enables `"viewAreas"` in the `SETUP` reply whenever `/info` describes `viewAreas`, backed by a 16-configuration automated CI layout matrix (`tests/display-layout.sh`).
- **Plain WPA2-PSK hotspot fallback & real `wpa_supplicant 2.5` CI verification (`#97`, contributed by `@Adrixop95`):**
  - If `wpa_supplicant` ever rejects a generated hotspot configuration on any firmware build, `ap_start()` now automatically retries with a minimal plain WPA2-PSK configuration (same SSID, password, and Wi-Fi channel, keeping the full config saved for the next start) so the car's Wi-Fi hotspot always comes on air.
  - CI and Release builds now compile the exact official `wpa_supplicant 2.5` source (`scripts/test-wpa-conf.sh`) and parse every generated 2.4 GHz, 5 GHz, saved-boot, and fallback hotspot configuration with the real daemon before any release can ship.
- **Post-pairing Bluetooth settle guard during phone clearing & re-pairing (`#98`, reported by `@MMMZZZZ`):**
  - Holds off unsolicited car-side `ConnectSPP` calls for 12 seconds after `BluetoothHMI`'s `"Add New"` pairing mode finishes (`Discoverable: true → false`), re-verifies `Discoverable` and `Paired + Connected` state right before any scheduled `ConnectSPP` fires, and immediately refreshes paired-device protocol icons after pairing — preventing `iap2bt` from colliding with `vbtd` and `BluetoothHMI` post-bonding profile/contact-sync popups while still accepting phone-initiated CarPlay/Android Auto connections with zero delay.

<details>
<summary>Technical details</summary>

- `vendor/cpaac.c`, `tests/display-layout.sh` (`#95`, `#96`):
  - `corners_apply()` delegates `viewAreas` generation to `dock_info()` whenever `vs` (`VSPI_FILE`) or `dock_edge() > 0` is active (instead of writing a `safeArea`-less `corners_view_areas()` entry), `AirPlayCopyServerInfo()` unconditionally calls `dock_info()` for all `vs` sessions even when `cva` (`viewarea=1`) is set, and `enable_features()` enables `"viewAreas"` in `SETUP` on `(cva || has_dock || vs)` (matching `/info` across both `uiSync=0` and `uiSync=1`, `#96`).
  - `tests/display-layout.sh` compiles the real `vendor/cpaac.c` display/feature functions (`-rdynamic`) against an in-memory CoreFoundation stand-in and asserts `/info` ↔ `SETUP` `viewAreas`, `safeArea`, `statusBarEdge`, and `cornerMasks` invariants across all 16 `{1920×720, 1280×720} × {Stock, Classic+VS, Apps, Ultra} × {Stock Corners, Square Corners}` combinations.
- `templates/iap2_bridge.sh.in`, `tests/ap-conf.sh`, `scripts/test-wpa-conf.sh`, `.github/workflows/{ci,release}.yml` (`#97`):
  - Adds `ap_conf_plain()` + automatic `_wrc != 0` fallback to `$R/plain-wpa_ap.conf` in `ap_start()`, includes `$R/plain-wpa_ap.conf` in `ap_pids()` for USB Wi-Fi mode, and validates all 16 generated configs + plain fallback against compiled `wpa_supplicant 2.5` (`SHA256 cce55bae483b364eae55c35ba567c279be442ed8bab5b80a3c7fb0d057b9b316`).
- `third_party/ioniq5-mods/iap2-bridge/src/main.rs` (`#98`):
  - Adds `PAIRING_SETTLE_SECS = 12` (`BtReconnectWatch::on_pairing_active` / `in_pairing_settle`), immediate post-pairing `bt_devs` + `refresh_paired_device_protos` discovery when `Discoverable` transitions `true -> false`, and `adapter_is_discoverable` + `device_ready_for_auto_spp` re-validation inside `bt_due`, `early`, and `connect_tick` (+ unit test `bt_reconnect_pairing_settle_holds_off_outbound_spp_until_settled_unless_ui_switched`).
</details>

---

## v1.2.61 — 2026-12-26 — Hotfix: Restore Wi-Fi Hotspot Startup (`wpa_supplicant 2.5`) & Bundle `IONIQ Tools v2.8.32` (`#94`, `ioniqApp#24`, `ioniqApp#40`)

- **Urgent Wi-Fi hotspot startup fix (`#94`, found on Elantra CN7 `260820` & fixed by `@Adrixop95`):**
  - **What happened:** `v1.2.60` placed `ap_max_inactivity=86400` at the top of the generated `wpa_supplicant` AP configuration files. In `wpa_supplicant 2.5` (the version shipped on Gen5W_L head units), `ap_max_inactivity` is only valid *inside* the `network={ ... }` block, causing `wpa_supplicant` to reject the configuration file and preventing the Wi-Fi hotspot from starting. (`v1.2.60` was immediately demoted to `Pre-release` so users downloading `Latest` stayed on `v1.2.59`.)
  - **How it is fixed:** Moves `ap_max_inactivity=86400` inside `network={ ... }` across the 5 GHz, 2.4 GHz fallback, and saved fast-boot AP configurations (and automatically migrates any `boot-ap.conf` written by `v1.2.60`), widens `wpa_supplicant` startup failure log capture so configuration errors are visible in `iap2-bridge-boot.log`, and adds automated CI tests validating all 16 hotspot configuration permutations against `wpa_supplicant 2.5`.
- **Resilient USB checksum fallback on FAT32/exFAT sticks (`ioniqApp#40`):**
  - Both `addioCable` and `IONIQ Tools` USB installers now strip Windows `CRLF` / UTF-8 BOM line endings and automatically fall back to the root `SHA256SUMS` manifest if `iap2/SHA256SUMS` or `ioniqapp/SHA256SUMS` was left `0`-byte by an un-ejected USB copy (while remaining 100% fail-closed).
- **Bundles [`IONIQ Tools v2.8.32`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.32)** in all `IONIQ-AIO-USB-*.zip` All-in-One packages:
  - Continuous 30-second live CAN `0x382` **`AUTO OFF` / `A/C OFF` / `HEAT OFF`** watchdog throughout active **Summer Vent-Only Mode (`BETA`)** sessions (`ioniqApp#24`) and on-screen `"USB Copy Incomplete"` notifications + `IONIQAPP-INSTALL-FAILED.txt` diagnostics when a USB stick has missing or corrupted files (`ioniqApp#40`).

<details>
<summary>Technical details</summary>

- `templates/iap2_bridge.sh.in`, `tests/ap-conf.sh`, `tests/carplay-ie.sh`, `.github/workflows/{ci,release}.yml` (`#94`):
  - Adds `ap_idle_opt()` returning `ap_max_inactivity=86400` inside `network={}` for `conf_24()`, `conf_5()`, and `ap_up_saved()`, strips any legacy top-level `ap_max_inactivity=` line from `/rw_data/om/iap2/boot-ap.conf` while ensuring `ap_max_inactivity=86400` is present inside its `network={}` block, widens `ap_start()` failure output from `tail -2` to `tail -8`, and verifies all 16 `{5 GHz, 2.4 GHz, saved, owner} × {CarPlay/Both, AA} × {IEs on, no_cpie}` permutations in `tests/ap-conf.sh`.
- `usb-control/payload.sh`, `IONIQAPP_REF` (`6f8347d916a0750000753b8d5d245fcbcf3fbfd4` = `v2.8.32`):
  - Checks `[ -s "$usb_root/iap2/SHA256SUMS" ]` (instead of `-f`) before falling back to `[ -s "$usb_root/SHA256SUMS" ]` and strips `\r` + UTF-8 BOM into `/tmp/iap2.sums.$$`.
</details>

---

## v1.2.60 — 2026-12-26 — Fix CarPlay `Apps` Mode Black Screen with Square Corners, Self-Healing Wireless Android Auto Audio Cushion, Bridge & Climate Hardening, and `IONIQ Tools v2.8.31` (`#90`, `#61`, `#86`, `#87`, `#88`, `#89`, `ioniqApp#37`, `ioniqApp#36`, `ioniqApp#24`)

- **Fixes CarPlay screen staying black when CarPlay Style is set to `Apps` ("Ultra Light") while Square Corners is enabled (`#90`, reported with diagnostic logs by `@MMMZZZZ`):**
  - **What happened:** In `v1.2.49` (`#75`), we discovered that Apple's `44C9FA31EC` Automaker-themed CarPlay UI freezes after video stream setup (`[AirPlay] ### Idle for 50 seconds`) whenever `cornerMasks: true` is sent without a `safeArea` dictionary. However, `v1.2.49` only disabled Square Corners for full dual-display `Ultra` mode — leaving single-display **`Apps` mode** (and `Ultra` when stepped down by Hyundai `1280×720` Split-Screen), which *also* runs under `44C9FA31EC`, sending `cornerMasks: true` with no `safeArea`.
  - **How it is fixed:** `libcpaac.so` now automatically keeps `cornerMasks: false` and guarantees a full `safeArea` dictionary on the display entry across **all** `44C9FA31EC` sessions (`Ultra`, `Apps`, and `Ultra` Split-Screen step-down), while preserving Square Corners in `Classic` mode. Rapid-teardown backoff (`cpaac.ultra.backoff`) is also synchronized across `Apps` mode in `libcpaac.so`, `iap2bt`, and `iap2vs`.
- **Self-healing 1.2-second audio buffer recovery for Wireless Android Auto (`#61`, reported by `@Neekaulth`):**
  - **What happened:** Gen5W_L's stock `libAAPMediaFramework.so` leaves its internal `AudioPlayer` GStreamer `GstQueue` at a 1.0 s cap and keeps the pipeline in `PLAYING` across Spotify pauses and 500 ms track-skip silence gaps — permanently draining both `GstQueue` and the 120 ms ALSA `aa_mixer` ringbuffer down to **0 ms of cushion** for the rest of the drive, so every 150–600 ms Android background Wi-Fi scan caused an audible micro-stutter.
  - **How it is fixed:** `aawireless.c` now widens `AudioPlayer`'s `GstQueue` to 2 MB (`max-size-buffers=0`, `max-size-time=0`) and hooks `GstQueue`'s `"underrun"` signal + `AudioPlayer::dequeueEncodedFrame` on the 48 kHz stereo media channel to automatically rebuild a 28-frame (~1.20 s) Wi-Fi cushion after every pause, track skip, or deep Wi-Fi scan (with an instant 350 ms tail flush on pause and zero added latency on 16 kHz Google Maps voice guidance). Also emits the IEEE 802.11u Vehicular Interworking IE (`6b03000a01`) in Android-Auto-only mode and raises `ap_max_inactivity=86400`.
- **Lock-free CarPlay audio callback hot path (`#86`, contributed by `@Adrixop95`):**
  - Keeps the real-time ALSA/AirPlay audio thread completely off mutexes held during tunnel socket sends or configuration file reads, preventing priority-inversion audio hiccups.
- **Full Wi-Fi join budget, `vbtd` restart recovery & short-drive boot-trial protection (`#87`, contributed by `@Adrixop95`):**
  - Preserves the full Wi-Fi join window for phones connecting after Bluetooth bootstrap, automatically retries when `vbtd` restarts, and ensures short drives or quick power cuts before the head unit settles never count as failed boot trials.
- **Accurate Hyundai Inster (`2D`) climate profile sync & single-pulse `AUTO` (`#88`, contributed by `@Adrixop95`):**
  - Keeps `iap2vs` 2D climate controls aligned with the detected vehicle profile and sends a single clean `AUTO` button press instead of double-toggling.
- **Stricter EUI-64 MAC-derived IPv6 redaction & accurate USB `"Logs Ready"` pop-ups (`#89`, contributed by `@Adrixop95`):**
  - Masks link-local IPv6 addresses derived from hardware MACs in exported diagnostic logs and shows the `"Logs Ready"` popup only when a non-empty bug report was written to the USB stick.
- **Bundles [`IONIQ Tools v2.8.31`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.31)** in all `IONIQ-AIO-USB-*.zip` All-in-One packages:
  - Short-drive boot-guard resilience (`ioniqApp#37`), instant zero-delay Wi-Fi hardware detection & localized notice on Wi-Fi-less Kia EV6 units (`ioniqApp#36`), Smart Vent-Only `26.5 °C` `TMU11` hold escalation to keep A/C off when the parked cabin is warmer than `17.5 °C` (`ioniqApp#24`), and atomic `cpaac.vspi` staging.

<details>
<summary>Technical details</summary>

- `vendor/cpaac.c`, `third_party/ioniq5-mods/iap2-bridge/src/main.rs`, `build/iap2-bridge/iap2vs.rs` (`#90`):
  - Adds `APPS_FLAG` (`/run/iap2bt/cpaac.apps`) and `apps_effective()` (`vs_effective() && !ultra_backoff_active() && (access(APPS_FLAG, R_OK) == 0 || (ultra_on() && ultra_split_stepdown()))`), skips `corners_apply()` (`cornerMasks = false`) whenever `ultra_effective() || apps_effective()`, always emits `safeArea` in `dock_info()` when `vs != 0` (`!has_cm || vs`), defaults `edge = 0` in `AirPlayCopyServerInfo()` when `edge < 0 && apps_effective()`, tracks `g_setup_was_ultra = ultra || apps`, honors `!cpaac.ultra.backoff` for `cpaac.apps` in `main.rs` (`current_ultra_theme`) and `iap2vs.rs` (`raw_apps_configured`), and fixes `uint8_t (*num)(const void *, long, void *)` in `struct fp_cf` / `struct cfl` to match `libCoreUtils.so` `CFNumberGetValue`'s `sete al` return ABI.
- `vendor/aawireless.c`, `templates/iap2_bridge.sh.in`, `tests/carplay-ie.sh` (`#61`):
  - In `aaw_hook_ap_startPipeline()`, configures `AudioPlayer` `GstQueue` (`+0x108`) with `max-size-bytes=2097152, max-size-buffers=0, max-size-time=0` (leaving `min-threshold-bytes=0` to avoid `gst_queue_is_empty` deadlock) and connects `GstQueue`'s `"underrun"` signal on 48 kHz 2-ch Media `AudioPlayer`s (`+0x08 == 48000`, `+0x0c == 2`).
  - Binds `_ZN11AudioPlayer19dequeueEncodedFrameERNSt6vectorIhSaIhEEE` in `libAAPMediaFramework.so`'s GOT (`aaw_hook_ap_dequeueEncodedFrame`) to accumulate `rebuf_frames = 28` (`~1.20 s`, configurable via `rebuf_frames=` in `aa_audio.conf` / `/run/iap2bt/aa.audio`) under `m_frameListMutex` (`+0x18`) after any `GstQueue` underrun, with immediate EOS/stop/teardown bypass (`+0xe8`, `+0xe9`, `+0xea`, `+0x128`, `+0x13b`, `+0x175`, front node `+0x28`), 350 ms stagnant-queue flush on pause, and slot cleanup on `GST_STATE_NULL`/`READY`.
  - Emits `ap_vendor_elements=6b03000a01` (IEEE 802.11u Vehicular Interworking IE without `00:A0:40`) in `mode=aa` unless `no_cpie` is set, and sets `ap_max_inactivity=86400` across `conf_24`, `conf_5`, and `ap_up_saved`.
- Merged PRs `#86`, `#87`, `#88`, `#89` (`@Adrixop95`) and bumped `IONIQAPP_REF` to `b2046c9bb8dce2b695c9b287e5088d1c800c47d0` (`v2.8.31`).
</details>

---

## v1.2.59 — 2026-12-26 — Spanish (`Español`) Language Support & `IONIQ Tools v2.8.30` (`ioniqApp#34`)

- **Spanish (`Español`) language support across CarPlay & `IONIQ Tools v2.8.30` (`ioniqApp#34`, contributed by `@zako-devops`):**
  - CarPlay's **Vehicle / Car Page**, live seat/battery status lines, **Car Notices** (battery pre-conditioning & speed-limit mute), and head-unit diagnostic pop-ups are now localized into **Español** (`lang-es` USB marker or automatically synced when **Español** is selected in **IONIQ Control → Settings**).
  - **Bundles [`IONIQ Tools v2.8.30`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.30)** in all `IONIQ-AIO-USB-*.zip` All-in-One packages — adding full **Español** (`es`) translation across **IONIQ Control**, the **Live EV Split-Screen Dashboard**, touch keyboard, and system pop-ups (`8` languages total, all visible in the 3-column language selector without scrolling).

<details>
<summary>Technical details</summary>

- `build/iap2-bridge/iap2vs.rs`, `build/iap2-bridge/climate_can.rs`, `scripts/collect_logs.sh`, `usb-control/payload.sh`, `install.sh`, `.github/workflows/release.yml` (`ioniqApp#34`):
  - Adds `Lang::Es` (`"es"` / `"español"` / `"spanish"`) across `iap2vs.rs` (`car_rows`, `comfort_labels`, SLI & pre-conditioning `Notice`s) and `climate_can.rs` (`car_lines_lang("es")`), `es*` D-Bus `"Logs Ready"` pop-ups in `scripts/collect_logs.sh`, `lang-es` USB marker support in `usb-control/payload.sh` / `install.sh`, and bumps `IONIQAPP_REF` to `98a9ee89243c800e9285682b8bc5f535f8765f6b` (`v2.8.30`).
</details>

---

## v1.2.58 — 2026-12-26 — Faster Cold-Boot Wi-Fi Startup & Earlier Phone Dialing (~3–5 s Sooner, `#85`)

- **Brings the 5 GHz CarPlay / Android Auto Wi-Fi hotspot up and dials your paired phone ~3–5 seconds sooner after a cold start (`#85`, contributed by `@Adrixop95`):**
  - **Parallel Wi-Fi driver load at boot:** `bcmdhd.ko` now loads in the background while the head unit is still starting Bluetooth (`vbtd`) and the session bus, instead of waiting sequentially after both finish — with the original driver load step kept intact as a fallback (and skipped automatically when a USB Wi-Fi package is installed).
  - **Immediate `ap.ready` dial gate when saved credentials match:** When the cached `boot-ap.conf` hotspot comes on air and `aa.env` + receiver IDs are already pre-staged for `wlan0`, `ap.ready` opens immediately after applying low-latency SoftAP tuning (`PM 0`, `ampdu_ba_wsize 16`, and the `00:A0:40` CarPlay Association Response IE) so `iap2bt` dials your phone right away instead of waiting 5–7 seconds for background credential/ID refreshes and `wl` diagnostic readbacks.
  - **250 ms AP readiness polling & leaner boot firewall setup:** `wait_ap` checks 4 times per second instead of once per second, and `ap_fw_up` skips redundant `iptables -D` cleanup calls on a fresh boot when no `wlan0` rules exist yet.

<details>
<summary>Technical details</summary>

- `templates/iap2_bridge.sh.in`, `tests/boot-wifi.sh`, `tests/boot-ids.sh`, `tests/ap-evict.sh`, `.github/workflows/{ci,release}.yml` (`#85`):
  - Splits `oem_wifi_stop` out of `evict_oem_wifi` (omitting `connmanctl` during early boot before `connmand` is guaranteed up; rootfs audit of `supplicantmanager.path` / `connman.service` confirms masking `supplicantmanager.{service,path}` prevents `fi.w1.wpa_supplicant1` from spawning on `wlan0`), launches `{ oem_wifi_stop; load_wifi; } &` during `bootrun`'s `vbtd`/session-bus wait when `USB_EARLY != 1` and `[ ! -d "$USB_WIFI" ]`, and `wait`s + retries if `wlan0` is still absent.
  - Adds `aa_env_ready()` (`AP_SAVED=1` + matching `bssid`, `ssid`, `psk` in `$R/aa.env`), runs fast write-only `power_save_off` + `chanim_apply` before `ap_ready_set` (so `ampdu_ba_wsize 16` and `add_ie 4 ... 00:A0:40` are live before iPhone association / BlockAck `ADDBA`), and defers all `wl` diagnostic readbacks (`wl_ap_report`, including `chanspec` / `chanim_mode` / `PM`) after `ap_ready_set` & `write_ids`.
  - Polls `ap_on_air` every `0.25 s` in `wait_ap` (with `1 s` fallback), skips `-D INPUT` loops in `ap_fw_up` when `$t -S INPUT` contains no `wlan0` rules, and adds `tests/boot-wifi.sh` + expanded `tests/boot-ids.sh` assertions to CI.
</details>

---

## v1.2.57 — 2026-12-26 — Fix Kia EV6 `260820` (`vbtd-63`) USB Installer Preflight on FAT32 / exFAT Sticks, Polish (`Polski`) Language Support & `IONIQ Tools v2.8.29` (`#49`, `ioniqApp#32`, `ioniqApp#33`)

- **Fixes `FAIL: iap2bt missing or not executable for vbtd-63 verify` when installing from a FAT32 or exFAT USB drive on Kia EV6 `260820` units (`#49`, reported with diagnostic logs by `@mad-it`):**
  - **What happened:** On Gen5W_L Linux, the head unit mounts FAT32 and exFAT (`texfat`) USB flash drives under `/media/usb/*` without Unix `+x` execute permissions. On `260820` Kia EV6 units running `vbtd-63`, `scripts/preflight.sh` previously checked `[ -x ../iap2/iap2bt ]` and tried to run `iap2bt patch-vbtd --verify` directly from the USB drive before touching `/rw_data`, causing preflight to refuse the install with `FAIL: iap2bt missing or not executable for vbtd-63 verify`.
  - **How it is fixed:** `scripts/preflight.sh` now checks `[ -f ../iap2/iap2bt ]`, stages a temporary executable copy into `/tmp` (`tmpfs`) just like the log collector's `fsync` helper, runs `iap2bt patch-vbtd --verify /app/bin/vbtd-63`, and cleans up the temporary copy immediately.
- **Polish (`Polski`) language support across CarPlay & `IONIQ Tools v2.8.29` (`ioniqApp#32`, `ioniqApp#33`, contributed by `@Adrixop95`):**
  - CarPlay's **Vehicle / Car Page**, live seat/battery status lines, **Car Notices** (battery pre-conditioning & speed-limit mute), and head-unit diagnostic pop-ups are now localized into **Polski** (`lang-pl` USB marker or automatically synced when **Polski** is selected in **IONIQ Control → Settings**).
  - **Bundles [`IONIQ Tools v2.8.29`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.29)** in all `IONIQ-AIO-USB-*.zip` All-in-One packages — adding full **Polski** (`pl`) translation across **IONIQ Control**, the **Live EV Split-Screen Dashboard**, touch keyboard, and system pop-ups (`ioniqApp#32`), plus multi-core parallel privacy redaction for faster **Export All to USB** log exports (`ioniqApp#33`).

<details>
<summary>Technical details</summary>

- `scripts/preflight.sh`, `tests/usb-wifi.sh` (`#49`):
  - Stages `$(dirname "$0")/../iap2/iap2bt` to `${ROOT:-}/tmp/.preflight-iap2bt.$$` (`chmod 755`), runs `patch-vbtd --verify "$ROOT/app/bin/vbtd-63"`, removes the temporary binary unconditionally, and adds `0644` non-executable `iap2/iap2bt` pass + bad-anchor fail-closed regression tests in `tests/usb-wifi.sh`.
- `build/iap2-bridge/iap2vs.rs`, `build/iap2-bridge/climate_can.rs`, `scripts/collect_logs.sh`, `usb-control/payload.sh`, `install.sh`, `.github/workflows/release.yml` (`ioniqApp#32`, `ioniqApp#33`):
  - Adds `Lang::Pl` (`"pl"` / `"polski"` / `"polish"`) across `iap2vs.rs` (`car_rows`, `comfort_labels`, SLI & pre-conditioning `Notice`s) and `climate_can.rs` (`car_lines_lang("pl")`), `pl*` D-Bus `"Logs Ready"` pop-ups in `scripts/collect_logs.sh`, `lang-pl` USB marker support in `usb-control/payload.sh` / `install.sh`, and bumps `IONIQAPP_REF` to `d231211b1c78ec08135fab1a41859908e2d540e0` (`v2.8.29`).
</details>

---

## v1.2.56 — 2026-12-26 — Automatic Self-Disabling Safety Net for the Fast CarPlay Ultra `/info` Serializer (`#84`)

- **Adds an automatic fallback safety net for the fast CarPlay Ultra `/info` plist writer (`#84`, contributed by `@Adrixop95`):**
  - While disassembly of Gen5W_L's stock `/app/lib/libAirPlay.so` (`0xc878`) and `/app/lib/libCoreUtils.so` (`0x3a6f6`, `0x3b5b4`, `0x2a450`) confirms exact ABI compatibility with `CFBinaryPlistV0Create`, `libcpaac.so` now also tracks every fast-written `/info` response in `/run/iap2bt/cpaac.fastinfo` until the iPhone proceeds to `startSession`.
  - If two consecutive `/info` replies ever fail to reach `startSession` (or if `echo 9 > /run/iap2bt/cpaac.fastinfo` is set manually), `libcpaac.so` automatically falls back to `libCoreUtils.so`'s stock plist serializer for the rest of the boot and forwards all 6 x86-64 register arguments across all hooked entry points.

<details>
<summary>Technical details</summary>

- `vendor/cpaac.c`, `tests/fast-info.sh` (`#84`):
  - Adds `fp_count()`, `fp_allowed()`, and `fp_confirmed()` (armed on `fp_info()`, cleared on `session_command("startSession")`) backed by `/run/iap2bt/cpaac.fastinfo` (`O_CLOEXEC` + `pwrite()`, surviving `AppProjection` restarts within the same boot), forwards all 6 register arguments in `CFBinaryPlistV0Create` and `CFBinaryPlistV0CreateData`, and adds multi-process crash/fallback tests in `tests/fast-info.sh`.
</details>

---

## v1.2.55 — 2026-12-26 — Stop Periodic iOS Wi-Fi Off-Channel Audio Dropouts While Navigating (`#34`), Faster Cold-Boot & Ultra `/info` Startup (`#79`, `#80`, `#82`), Faster USB Log Collection & CPU/Glitch Diagnostics (`#81`, `#83`) & Bundled `IONIQ Tools v2.8.28` (`ioniqApp#31`)

- **Stops periodic ~1–2 s Wireless CarPlay audio dropouts every ~65–80 s while driving with Google Maps + music (`#34`, reported with 13 exact stopwatch timestamps and a 15-minute driving log by `@Fikatje` on 2021 Kia EV6 EU `260128` + iPhone 15 Pro `iOS 27.3`):**
  - **What the 13 stopwatch timestamps proved:** Correlating every stopwatch timestamp against the head unit's monotonic clocks showed zero Broadcom Wi-Fi driver errors, zero channel switches, and zero ALSA/CPU hiccups on `v1.2.52` — yet at every single dropout (`8:08`, `9:19`, `10:24` + `10:26`, `11:48`, `13:02`, `13:58`), **both** UDP AirPlay audio and the iPhone's 1-Hz TCP Google Maps route-guidance stream paused simultaneously over the air for **2.18 s** (or two back-to-back 2.18 s scans = **3.9–4.2 s**), followed by all queued packets arriving in a 1–3 ms burst.
  - **Why the iPhone scanned off-channel while navigating:** Firmware disassembly of Gen5W_L's OEM `/usr/sbin/connmand` (`wifi_apply_carplay`), `/usr/sbin/wpa_supplicant` (`AddCarPlayIE`), and `bcmdhd.ko` revealed two official Wi-Fi beacon tags that Hyundai/Kia's wireless stack broadcasts on CarPlay networks and that our SoftAP config was missing:
    1. **IEEE 802.11u Vehicular Interworking tag (`0x6B` = `6b:03:00:0a:01`):** explicitly marks the Wi-Fi network as a **Vehicular / Automobile** private network with `Internet = 0`.
    2. **Apple MFi Wireless CarPlay Vendor tag (`0xDD`, Apple OUI `00:A0:40`):** identifies the access point to iOS at the 802.11 MAC layer as an official in-car Wireless CarPlay receiver (5 GHz `0x0021` / 2.4 GHz `0x0022`, vehicle manufacturer `Kia`/`Hyundai`, model, LG head-unit OUI `6C:D6:8A`, and paired Bluetooth/Wi-Fi IDs).
    Without those beacon tags, iOS treated `EV6-CarPlay` at the Wi-Fi MAC layer as an ordinary stationary no-internet router and triggered ~2.18 s full-band off-channel Wi-Fi positioning/roam scans across 2.4 GHz + 5 GHz DFS channels every ~65–75 s whenever Google Maps requested high-accuracy navigation positioning — draining CarPlay's 830 ms audio buffer.
  - **How it is fixed:** The CarPlay SoftAP now broadcasts both the **IEEE 802.11u Vehicular Interworking IE** and the **Apple MFi CarPlay `00:A0:40` Vendor IE** in Beacons, Probe Responses, and Association Responses on both 5 GHz and 2.4 GHz (including existing installs upgrading from a saved `boot-ap.conf`, and external USB Wi-Fi adapters).
- **Faster cold-boot connection (~4–6 s sooner), linear-time CarPlay Ultra `/info` serializer, atomic Ultra startup, and 1-second Bluetooth paging guard (`#79`, `#80`, `#82`, contributed by `@Adrixop95`):**
  - Keeps CarPlay Ultra / receiver identity files in `/run/iap2bt` atomically in place during boot refreshes, opens the `ap.ready` dial gate ~4 s earlier when early-boot IDs already match `wlan0`, logs `/info` before attaching the 68 KB vehicle description (`~1.27 s` saved on the first connection), serializes the `/info` binary plist in linear time without CF-lite's quadratic dictionary comparison (`~1.2 s` saved on every CarPlay Ultra / Vehicle State connection), and tightens the Bluetooth `AutoConnectable` paging guard from 5 s to 1 s (`#79`, `#80`, `#82`).
- **Per-glitch audio + CPU diagnostics & 4–5× smaller `iap2bt.log` with faster multi-core USB log export (`#80`, `#81`, `#83`, contributed by `@Adrixop95`):**
  - Logs an immediate diagnostic line (`audio glitch: count X -> Y, margin ..., newest packet ... ms ago, read gap ...`) + per-process CPU usage sample (`/tmp/flight_watch/cpu-top.log`, zero radio ioctls or idle flash writes) whenever an audio glitch occurs (`#80`, `#83`), summarizes high-rate 0.45 s / 1 s iAP2 status frames once per minute (including `longest silence` tracking) so `iap2bt.log` covers multi-hour drives, and parallelizes USB log privacy filtering across cores while exiting cleanly if interrupted (`#81`).
- **Bundles [`IONIQ Tools v2.8.28`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.28) in all `IONIQ-AIO-USB-*.zip` All-in-One packages (`ioniqApp#31`, contributed by `@Adrixop95`):**
  - Atomic USB bug-report writing, a 300-second export window for multi-MB CAN captures on slower USB sticks, localized timeout/error reporting across all 6 languages, and privacy redaction for raw CarPlay beacon vendor-element hex lines.

<details>
<summary>Technical details</summary>

- **IEEE 802.11u Vehicular Interworking IE (`0x6B`) + Apple MFi CarPlay Vendor IE (`00:A0:40`) (`templates/iap2_bridge.sh.in`, `scripts/collect_logs.sh`, `tests/carplay-ie.sh`, `tests/redact.sh`, `#34`):**
  - Reconstructs the exact byte-for-byte IE payload generated by Gen5W_L `/usr/sbin/connmand` (`wifi_apply_carplay` @ `0x31cb0..0x3203f`) and `/usr/sbin/wpa_supplicant` (`AddCarPlayIE` @ `0xe8d30`): `6b 03 00 0a 01` (Element ID `0x6B` Interworking, Access Network Type `0` Private with `Internet=0`, Venue Group `0x0A` Vehicular, Venue Type `0x01` Automobile) + `dd <len> 00 a0 40` with sub-TLVs `0x00` (`0x0021` 5 GHz / `0x0022` 2.4 GHz), `0x01` (`CarPlayDeviceName`), `0x02` (`Kia` / `Hyundai`), `0x03` (`CarPlayModelName`), `0x04` (`6c d6 8a` LG Head Unit OUI), `0x06` (6-byte BT MAC from `VBTConfig.json`), and `0x07` (6-byte `wlan0` MAC).
  - Injects `ap_vendor_elements=<hex>` into `conf_24()`, `conf_5()`, and `ap_up_saved()` (refreshing cached `boot-ap.conf` across upgrades; opt-out via `/rw_data/om/iap2/no_cpie` or USB `iap2_no_cpie`, omitted automatically when `wireless_mode == aa`).
  - In `chanim_apply()` on `bcmdhd.ko`, checks `/usr/sbin/wl -i wlan0 vndr_ie` and idempotently pushes `wl -i wlan0 add_ie 4 <len> 00:A0:40 <subtlvs>` (`Bit 2` = Assoc/Reassoc Rsp, or `7` = Beacon+ProbeRsp+AssocRsp fallback), and redacts `ap_vendor_elements=` / `add_ie` across `ap_probe()`, `capture_ap_recipe()`, `copy_usb()`, and `scripts/collect_logs.sh`.
- **Atomic `write_ids`, Fast `ap.ready` & Linear-Time `CFBinaryPlistV0Create` `/info`, Glitch + Per-Process CPU Logger, and `FrameLog` + Parallel Collector (`#79`, `#80`, `#81`, `#82`, `#83`):**
  - Stages `/run/iap2bt/cpaac.*` in `ids.stage.$$` (`ids_commit`, `ids_ready`, `tests/boot-ids.sh`), lowers `BT_DEFER_MS` (`500 ms`) and `BT_PAUSE_GUARD_TICKS` (`5` = `1 s`) in `src/main.rs` (`#79`).
  - Moves `dump_plist("/info reply")` ahead of `vs_info()` (`#80`) and interposes `CFBinaryPlistV0Create` / `CFBinaryPlistV0CreateData` / `CFPropertyListCreateData` for `g_vs_info` in `vendor/cpaac.c` (`fp_write()`, verified against Gen5W_L `/app/lib/libAirPlay.so` `0xc878` PLT call and `/app/lib/libCoreUtils.so` `0x3a6f6` / `CFLNumberIsFloatType` / `CFLNumberGetByteSize` / `CFNumberGetValue` / `CFStringGetCStringPtr` ABIs; `tests/fast-info.sh`, `#82`).
  - Adds `glitch_line()` (`#80`) + `note_glitches()` and `/proc` per-process `cpu_sample()` (`/tmp/flight_watch/cpu-top.log`, `tests/cpu-sample.sh`, `#83`) in `scripts/flight_watch.sh` (`tests/glitch-log.sh`).
  - Adds `src/framelog.rs` (`FrameLog` 60 s summary with `longest silence`) and multi-core `redact_bg` + single-pass FIFO DLT decode + `INT`/`TERM` exit traps in `scripts/collect_logs.sh` (`tests/collect-logs.sh`, `#81`).
- **Bundled `IONIQ Tools v2.8.28` (`.github/workflows/release.yml`, `ioniqApp#31`):**
  - Bumps `IONIQAPP_REF` to `a81cb88cfaba1ef4a3ab9a6649500099a97523ca` (`v2.8.28`).
</details>

---

## v1.2.54 — 2026-12-26 — Fix Wireless CarPlay Split-View When the iPhone Connects Fast During Cold-Boot Standby (`ioniqApp#30`)

- **Fixes Wireless CarPlay staying in Full-Screen (`1920×720`) without Split-View when your iPhone connects during early head-unit startup (`ioniqApp#30`, reported with diagnostic logs by `@tacjazo` on IONIQ 6 `260820`):**
  - **Why fast cold-boot connections still missed Split-View on `v1.2.50`:** On `v1.2.50` (`#78`), `libcpaac.so` triggered a Split-View reconnect whenever Hyundai's `AppProjection` updated CarPlay's display width from `1920` to `1280` (`CarPlayAppFrameworkSetConfig`). However, when the iPhone connects very fast (~15 s after the bridge starts, while the head unit is still on the boot Standby screen before `onStandbyStatus` finishes), stock `AppProjection` sees that a CarPlay session is already active (`m_bSessionActive == 1`) and **skips** reading your saved `Use Apple CarPlay Split Screen` preference (`APP_SETTING_CONNECTIVITY_APPLE_CARPLAY_SS`) until that session disconnects — leaving CarPlay stuck at `1920×720` until you manually disconnected and reconnected.
  - **How it is fixed:** Once startup finishes and `AppProjection` leaves boot Standby (either on its background post-Standby `SetConfig` tick or as soon as CarPlay UI is opened), `libcpaac.so` checks Hyundai's saved `APP_SETTING_CONNECTIVITY_APPLE_CARPLAY_SS` setting directly via `libpersistence_client_library` (`pclKeyReadData`). If Split-Screen is enabled in your car settings while the early cold-boot wireless session is still locked at `1920×720`, `libcpaac.so` triggers a single fast automatic wireless refresh (`sessionDied`), allowing `AppProjection` to immediately apply `1280×720` video, the `1280×720` touch digitizer map, and Hyundai's right-side Split-View panel as `iap2bt` reconnects automatically.

<details>
<summary>Technical details</summary>

- **Post-Standby PCL Split-Screen Reconnect (`vendor/cpaac.c`, `tests/split-coldboot.sh`, `ioniqApp#30`):**
  - Disassembly of `/app/bin/AppProjection` (`260128`/`260820`) showed `CCarPlayCtrl::onStandbyStatus(11)` (`0xd06a0`) guards `pclKeyReadData(0, "APP_SETTING_CONNECTIVITY_APPLE_CARPLAY_SS", 0, 0, ...)` behind `if (engine->m_bSessionActive == 0)` (`0xd0bf8`) while unconditionally arming `engine->m_bSplitConfigDirty = 1` (`0xd0cb0`). When Session T1 starts during Standby (`~15.3 s`), `onCarplaySessionCreated` (`0xe234b`) sets `m_bSessionActive = 1` early, so `onStandbyStatus(11)` leaves `m_bSplitScreenEnabled = 0` (`1920×720`, `/run/iap2bt/cpaac.split == 0`) until `onCarplaySessionFinalized` (`0xe5d28`) runs on teardown.
  - Hooks `_Z24CarPlayAppFrameworkStartP26CarPlayAppFrameworkPrivate` (`g_cp_started = 1`), keeps `allow_pcl = 0` during `"startSession"` (avoiding premature reconnects while still in Standby before `0xd0cb0` sets `m_bSplitConfigDirty = 1`), and enables `allow_pcl = 1` on post-`Start` `CarPlayAppFrameworkSetConfig` (`0xec064`), `CarPlayAppFrameworkRequestUI`, and `CarPlayAppFrameworkChangeModes(Screen=Untake/Unborrow)`.
  - `resolve_reconnect_target_width()` queries `pclKeyReadData(0, "APP_SETTING_CONNECTIVITY_APPLE_CARPLAY_SS", 0, 0, ...)` via `dlsym(RTLD_DEFAULT, "pclKeyReadData")` with a one-shot guard (`g_pcl_split_reconn_done`, reset once `SetConfig(<= 1360)` is observed) and honors `cpaac.display` `n3=`, `cpaac.noresize_reconn`, and `session_is_wireless()` guards.
  - Adds host unit & concurrency regression suite `tests/split-coldboot.sh` to `.github/workflows/release.yml`.
</details>

---

## v1.2.53 — 2026-12-26 — Reliable Cold-Boot Auto-Open CarPlay / Android Auto Across Initial Session Resets (`#76`) via Bundled `IONIQ Tools v2.8.27`

- **Bundles [`IONIQ Tools v2.8.27`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.27) in all `IONIQ-AIO-USB-*.zip` All-in-One packages (`#76`, reported with cold-boot logs by `@laserranger3000`):**
  - **Why cold-boot Auto-Open occasionally missed the final CarPlay connection:** On a cold boot (`~60–64 s` uptime), wireless CarPlay Session #1 connects right as `AppProjection` and `UserProfileManager` finish loading your saved driver profile (including Split-View display geometry sync `#78`), which briefly tears down Session #1 (`48.3 tunnel_end` → returning the display to the Home Screen) before Session #2 reconnects permanently ~8 seconds later (`~71.7 s` uptime). Previously, `ioniq-autoproj.sh` read the first line of `/run/iap2bt/state` instead of the latest timestamped line and exited immediately after its first foreground request, so it did not re-open Session #2 after the cold-boot reset.
  - **How it is fixed:** `ioniq-autoproj.sh` now parses the latest timestamped milestone in `/run/iap2bt/state`, widens the cold-boot watch window to ~120 s, and monitors ~15 s after opening projection so if a cold-boot session reset drops the screen back to the Home Screen, it automatically opens Session #2 once the Wi-Fi tunnel stabilizes — while standing down immediately if you manually return to **Home** while projection is active or open any other app.

<details>
<summary>Technical details</summary>

- **Bundled `IONIQ Tools v2.8.27` (`.github/workflows/release.yml`, `#76`):**
  - Bumps `IONIQAPP_REF` to `0a9cf2a18f60f6b726ef70e7364ca5cb3820d00b` (`v2.8.27`): `latest_iap2_stage()` parses `tail -n 1 /run/iap2bt/state` (stripping leading `<elapsed_s> ` timestamps), `cp_session_ready()` whitelists active `tunnel_*` stages (excluding `tunnel_end*` / `tunnel_session_closed*`), and `stabilize_after_open()` re-arms foreground open across cold-boot Session #1 teardowns while honoring manual user navigation back to `APP_HOME (11)`.
</details>

---

## v1.2.52 — 2026-12-26 — Non-Bluelink IONIQ 6 `can0` 12V Battery Fallback (`%`) & Bundled `IONIQ Tools v2.8.26` (`ioniqApp#28`)

- **Adds `can0` 12V auxiliary battery fallback (`0x410` `ICU_BS2SoC` `%`) for non-Bluelink IONIQ 6 trims (`ioniqApp#28`, reported with CAN captures by `@formalistanbul`):**
  - On non-Bluelink regional IONIQ 6 trims (such as Turkey) where `can1` is unwired (`0` RX packets) and MICOM zeroes `0x09425502` byte 1 (`12V` voltage) on `can0`, `iap2bt` now listens for `0x410` (`ICU_BS2SoC`, the 11-bit 12V auxiliary battery `%` frame decoded by `AppHomeScreen::onCAN_data_received3DHigh` on `260820`) on raw SocketCAN `can0` and exports `/run/iap2bt/ev-12v-soc` (alongside a `0x0BC2FA02` byte 6 voltage fallback if non-zero) so the Split-Screen EV Dashboard displays live `12V` charge (`%`) instead of `--`.
  - Cars with `can1` active continue displaying live `12V` voltage in `V` (`0x09425502` byte 1) unchanged.
- **Bundles [`IONIQ Tools v2.8.26`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.26) in all `IONIQ-AIO-USB-*.zip` All-in-One packages (`ioniqApp#28`):**
  - Decodes `AppHomeModel::slotICU_BS2SoC(int)` directly from DLT + `/run/iap2bt/ev-12v-soc`, and adds a built-in privacy-redacted **Raw SocketCAN ID Inventory** (`ioniq-autoheat candump`) to **CAN Bus Logger** and **Export Logs to USB** (no external `candump` binary needed).

<details>
<summary>Technical details</summary>

- **Raw SocketCAN `can0` `0x410` (`ICU_BS2SoC`) & `0x0BC2_FA02` byte 6 fallback (`third_party/ioniq5-mods/iap2-bridge/src/ev.rs`, `ioniqApp#28`):**
  - Adds `0x410` to `can_filter_ids()` on non-2D vehicles, decodes `0x410` `data[2]` (`1..=100 %`) inside `AuxPower::apply_can_frame()` for both IONIQ 5 and IONIQ 6 (`3DHigh`) without emitting redundant CarPlay `0xA101` vehicle-status updates, exports `/run/iap2bt/ev-12v-soc` (`TMP_12V_SOC_FILE`), and accepts non-zero `0x0BC2_FA02` `data[6]` (`60..=160` -> `6.0..16.0 V`) whenever `0x0942_5502` `data[1]` has not been seen (`!aux_v_from_ldc`).
- **Bundled `IONIQ Tools v2.8.26` (`.github/workflows/release.yml`, `ioniqApp#28`):**
  - Bumps `IONIQAPP_REF` to `3b14d4ab09cc2a96665a67b0dc0100a44ffeaaba` (`v2.8.26`).
</details>

---

## v1.2.51 — 2026-12-26 — Fix `IONIQ Control` Showing "Service Offline" / Blank Switch States (`ioniqApp#20`, `ioniqApp#29`) via Bundled `IONIQ Tools v2.8.25`

- **Bundles [`IONIQ Tools v2.8.25`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.25) in all `IONIQ-AIO-USB-*.zip` All-in-One packages (`ioniqApp#20`, `ioniqApp#29`, reported with screenshots and logs by `@blfarkas` and `@laserranger3000`):**
  - **What happened on `v1.2.49`–`v1.2.50`:** All wireless CarPlay, wireless Android Auto, and background **IONIQ Tools** features (Auto-Open CarPlay / Android Auto, Auto-Heated & Ventilated Seats, Remote Climate, Fast Boot, Star Button, Speed-Limit Assist, EV Split-Screen Dashboard) continued working normally in the background, and saving settings still wrote to disk — **but** opening **IONIQ Control** displayed *"Service offline"*, showed all toggles in their default OFF position, and did not visually update switches when tapped.
  - **How it is fixed:** `IONIQ Tools v2.8.25` fixes the `/run/ioniqapp` cache-path bug in the live status endpoint when `addioCable` is installed, restoring instant live status display and toggle feedback in **IONIQ Control** while preserving all of your existing saved settings.

<details>
<summary>Technical details</summary>

- **Bundled `IONIQ Tools v2.8.25` (`.github/workflows/release.yml`, `ioniqApp#20`, `ioniqApp#29`):**
  - Bumps `IONIQAPP_REF` to `eaae418a82315ac29231266e3dc3be4c2f841056` (`v2.8.25`), fixing `RUNDIR: unbound variable` under `set -u` in `ioniqapp-ctl.sh` `check_carplay_ultra_ready_into()` / `check_carplay_split_screen_into()` during non-mock `GET /api/status` calls when `/rw_data/om/iap2/libcpaac.so` + `vspi.bplist` or `/Data/mnt-wt/shared/public/wt.itz` are present.
</details>

---

## v1.2.50 — 2026-12-26 — Cold-Boot & Live CarPlay Split-View Resolution Update (`#78`) and Bundled `IONIQ Tools v2.8.24` (`ioniqApp#26`, `ioniqApp#27`)

- **Fixes Wireless CarPlay starting in Full-Screen (`1920×720`) without Split-View on a cold boot (`#78`)** *(reported with full logs by `@MMMZZZZ` on 2021 Hyundai IONIQ 5 `260820`)*:
  - **Why Split-View was missing on cold boots:** On a cold boot, `AppProjection` starts Apple's CarPlay receiver early (`~19 s` uptime) with its default `1920×720` full-screen display geometry before `UserProfileManager` finishes loading your saved driver profile (`Use Apple CarPlay Split Screen = ON`, around `~50–54 s` uptime). Because wireless CarPlay already connects at `~39 s` uptime, iOS reads `1920×720` during initial `GET /info`, and when `AppProjection` updates the CarPlay display config to `1280×720` (`CarPlayAppFrameworkSetConfig`) once your profile loads, stock `libCarPlayAppFramework.so` only stores the new width in memory for *future* connections without refreshing the active session.
  - **How it is fixed:** Whenever `AppProjection` changes CarPlay's display width (`1920 → 1280` when your cold-boot driver profile loads, or `1280 ↔ 1920` when you toggle **Use Split Screen** live in Hyundai's Phone Projection settings) during an active wireless CarPlay session, `libcpaac.so` waits `200 ms` for `AppProjection` to finish updating its touchscreen HID descriptor (`CarPlayAppFrameworkSetHIDInfoList`) and cleanly requests a fast automatic wireless session reconnect (`AirPlayReceiverServerControl("sessionDied")`). `iap2bt` redials immediately so CarPlay comes right back in `1280×720` Split-View without needing a manual disconnect/reconnect — and without triggering any rapid-teardown fallback counter.
- **Bundles [`IONIQ Tools v2.8.24`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.24) in all `IONIQ-AIO-USB-*.zip` All-in-One packages (`ioniqApp#26`, `ioniqApp#27`)**:
  - **Keeps the Split-Screen EV Dashboard selected (`ioniqApp#26`, reported by `@MMMZZZZ`):** Fixes 4 GB Gen5W_L `QHMI_RingList4G.qml` resetting Split-Screen back to widget `0` whenever CarPlay toggles Audio or Turn-by-Turn Navigation cards after a manual swipe, and blocks ghost touch forwarding to replaced stock C++ widgets (`EV` / `PHEVWidget` slot).
  - **Fixes Fast Boot ("Navigation in background") on `/navi2` OTA navigation partitions (`ioniqApp#27`, reported by `@MMMZZZZ`):** Supports both `/navi` and `/navi2` A/B navigation slots via `/update/activeNaviPath` so cars updated over OTA get the full ~15–20 s cold-boot speedup and dimmed **Navigation** boot-progress indicator.

<details>
<summary>Technical details</summary>

- **Cold-boot & live Split-Screen display-width change reconnect (`vendor/cpaac.c`, `#78`):**
  - Tracks negotiated session display width `g_sess_display_width` in `AirPlayInfoArrayAddScreenDisplay` (cleared on session end in `end_tracked_session()`).
  - In `_Z28CarPlayAppFrameworkSetConfigP26CarPlayAppFrameworkPrivateP25CarPlayAppFrameworkConfig` (and `startSession` in case `SetConfig` occurred between `GET /info` and `startSession`), `maybe_schedule_resize_reconnect()` checks whether `effective_display_width()` differs from `g_sess_display_width` on an active wireless session (`*(void **)(priv + 0x240)` verified via `session_is_wireless()`; wired USB sessions are untouched; opt-out `/run/iap2bt/cpaac.noresize_reconn`).
  - Spawns detached `resize_reconn_thread`, sleeps `200 ms` so `AppProjection` completes `CarPlayAppFrameworkSetHIDInfoList` (`0xec136`) and `iap2vs` observes `/run/iap2bt/cpaac.split`, sets `g_resize_reconnect = 1` (preventing `end_tracked_session()` from counting an intentional resize teardown toward `g_ultra_rapid_fails`, `g_corners_rapid_fails`, or `g_vs_rapid_fails`), and invokes `AirPlayReceiverServerControl(*(void **)(priv + 0x238), 1, CFSTR("sessionDied"), sess, NULL, NULL)` from the helper pthread (`0xf0e9 -> 0xc931 -> dispatch_sync_f(server->httpQueue, ...)`), whereupon `end_tracked_session()` emits `tun_send(3)` (`tunnel::Up::End`) and `iap2bt` immediately redials via `bt_watch.arm_redial()`.
- **Bundled `IONIQ Tools v2.8.24` (`.github/workflows/release.yml`, `ioniqApp#26`, `ioniqApp#27`):**
  - Bumps `IONIQAPP_REF` to `e08efa2c4ca4ebd6dc8b0b01801e0d0ae7265fbe` (`v2.8.24`).
</details>

---

## v1.2.49 — 2026-12-26 — CarPlay Ultra Climate Quick-Access Stability & Automatic Classic Recovery (`#75`), Auto-Open CarPlay Fix (`#76`), and Bundled `IONIQ Tools v2.8.23`

- **Fixes CarPlay Ultra crashing after opening the Climate Quick Access Menu and failing to reconnect / showing a black screen (`#75`)** *(reported with full logs by `@laserranger3000` on 2023 Hyundai IONIQ 6 `260820`)*:
  - **Why CarPlay Ultra crashed and got stuck on a black screen:**
    1. A `v1.2.47` Square-Corners display change accidentally applied single-display `cornerMasks: true` and omitted the `safeArea` layout dictionary on CarPlay Ultra's `Center_Display` and `Cluster_Display` (where Apple's `44C9FA31EC` Ultra theme expects `cornerMasks: false` and a full `safeArea` rectangle when laying out overlays like the Climate Quick Access Menu).
    2. After iOS's CarPlay Ultra UI agent crashed on the iPhone, every reconnect attempt offering `altScreen, uiSync` timed out inside iOS after 5.0 seconds. Because `v1.2.47` spent the first 2 retries stepping down Square Corners and the next 2 retries stepping down CarPlay Ultra, the automatic fallback to Classic CarPlay triggered on **attempt 4** — the exact moment `iap2bt` hit its 4-attempt Bluetooth retry limit (`BT_RETRY_MAX = 4`) and stopped dialing! Tapping the CarPlay icon during those stalled 5-second setup attempts then landed on a black screen before video had started.
  - **How it is fixed:**
    1. **Restores canonical CarPlay Ultra display & `safeArea` descriptors:** When CarPlay Ultra is active, `Center_Display` and `Cluster_Display` always report `cornerMasks: false` with full LIVI-compliant `safeArea` dictionaries (keeping Square Corners strictly on single-display non-Ultra sessions).
    2. **Fast, guaranteed automatic recovery if iOS's Ultra agent ever wedges:** CarPlay Ultra now steps down in **2** rapid teardowns (~10 s) instead of 4, and `iap2bt` automatically resets its Bluetooth retry budget whenever Ultra steps down to Classic (`cpaac.ultra.backoff`) so the Classic fallback session connects immediately instead of stopping after 4 retries.
    3. **Live restart consistency:** Clearing `cpaac.ultra.backoff` when toggling CarPlay off/on in **IONIQ Control** now also clears `AppProjection`'s in-memory backoff flag so `libcpaac.so`, `iap2bt`, and `iap2vs` always stay in sync.
- **Bundles [`IONIQ Tools v2.8.23`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.23) in all `IONIQ-AIO-USB-*.zip` All-in-One packages (`#76`, `ioniqApp#24`)**:
  - **Fixes "Auto-Open CarPlay / Android Auto" not switching away from the Home Screen after boot (`#76`, reported by `@laserranger3000`):** Queries `ApplicationManager`'s active front-screen application with the required display-plane argument (`int32:1`) and waits until wireless CarPlay stream startup (`tunnel_start`) has completed before switching, while standing down immediately if you have already opened another screen.
  - **CarPlay `Ultra` Setup Checklist Dialog & Hot-Weather `Smart` Summer Vent-Only CAN Readback (`ioniqApp#24`, `#74`):** Adds pre-flight `addioCable` version + Split-Screen checks when enabling CarPlay `Ultra` in **IONIQ Control**, and verifies live `A/C OFF` + `AUTO OFF` status over CAN (`0x382`) during Bluelink Summer Vent-Only sessions.

<details>
<summary>Technical details</summary>

- **Canonical LIVI `Center_Display` & `Cluster_Display` `safeArea` / `cornerMasks` in CarPlay Ultra (`vendor/cpaac.c`, `#75`):**
  - Verified against LIVI `livi-cp/src/info.rs` (`display()` & `area()`) and `livi-core/src/projection/carplay.rs` (`insets(0, 0, 0, 0)`): `corners_apply()` now skips setting `cornerMasks = true` whenever `ultra_effective()` is true; `ultra_info()` forces `Center_Display["cornerMasks"] = false`, ensures `Center_Display.viewAreas[0]` carries `safeArea` (`{widthPixels, heightPixels, originXPixels: 0, originYPixels: 0, drawUIOutsideSafeArea: false}`), `viewAreaTransitionControl: false`, and `viewAreaSupportsFocusTransfer: false`, and builds `Cluster_Display.viewAreas[0]` with `safeArea` (`{widthPixels, heightPixels, originXPixels: 0, originYPixels: 0}`), `viewAreaTransitionControl: false`, and `viewAreaSupportsFocusTransfer: false` instead of `corners_view_areas()`.
- **2-strike Ultra step-down, `BtReconnectWatch::on_protocol_stepdown()`, and `ULTRA_BACKOFF_FLAG` sync (`vendor/cpaac.c`, `third_party/ioniq5-mods/iap2-bridge/src/main.rs`, `#75`):**
  - `g_setup_was_corners` is now `(!ultra && cm != 0)` and `end_tracked_session()` checks `was_ultra` before `was_corners`, cutting Ultra backoff from 4 failed `SETUP` attempts to 2.
  - Added `ultra_backoff_active()` with `g_ultra_backoff_file_written` in `vendor/cpaac.c` so external removal of `/run/iap2bt/cpaac.ultra.backoff` across live `iap2_bridge.sh` restarts re-enables Ultra cleanly inside `AppProjection` without process restart, and extended `AirPlayReceiverSessionTearDown` logging to `TearDown (rtsp=%d, reason=%d)`.
  - In `iap2bt` (`src/main.rs`), `tunnel::Up::SetupFailed` (and `end_rx` / `sess_deadline`) tracks `ultra_backoff_seen` via `ultra_backoff_present(&c.shim_identity)` and calls `bt_watch.on_protocol_stepdown(now)` (clearing `attempts` with a 2 s cooldown) whenever `cpaac.ultra.backoff` newly appears, preventing `BT_RETRY_MAX = 4` starvation before the Classic fallback dial.
- **Bundled `IONIQ Tools v2.8.23` (`.github/workflows/release.yml`, `#76`):**
  - Bumps `IONIQAPP_REF` to `1a5cc1721992f8e295efe31c5bcf4247e34098ee` (`v2.8.23`).
</details>

---

## v1.2.48 — 2026-12-26 — Automatic Split-Screen Adaptation in CarPlay Ultra (`#74`) & Bundled `IONIQ Tools v2.8.20` (`ioniqApp#24`)

- **Fixes CarPlay not adapting its layout when Hyundai's right-side Split Screen (`1280×720` + `640×720`) is open in CarPlay `Ultra` mode (`#74`)** *(reported by `@MMMZZZZ` on 2021 Hyundai IONIQ 5 `260820`)*:
  - **Why CarPlay Ultra didn't adapt to Split Screen:** Apple's signed CarPlay Ultra theme bundle (`44C9FA31EC:985:19.0`, `Center_Display`) hardcodes a `1920×720` display canvas (`"size": [1920, 720]`, `"primaryContentArea": [[0, 0], [1920, 720]]`) with `"hasDualStatusBar": true` (left rail + wide horizontal bottom climate bar). When Hyundai's **Use Split Screen** (`1280×720` CarPlay + `640×720` Hyundai widget panel on the right) is enabled, iOS's `Center_Display` Ultra layout ignores `1280×720` Split-View adaptation instead of collapsing into a narrow-friendly layout.
  - **How it is fixed:** Whenever Hyundai's **Use Split Screen** (`1280×720`) is enabled while CarPlay Climate Style is set to **`Ultra`**, `addioCable` now **automatically adapts** the session to single-display **`Apps`** mode (`1280×720` 1:1 square pixels + vertical **Side** dock + Square Corners + user wallpapers) while keeping the `Ultra` iAP2 pairing active:
    - **CarPlay fits `1280×720` cleanly** right beside Hyundai's `640×720` Split Screen widget with zero bottom-bar overlap or clipping.
    - **Native `Climate` and `Vehicle` CarPlay apps stay unlocked** on the CarPlay Home Screen (with all Car Page comfort, seat, and air-direction controls).
    - **Zero Bluetooth re-pairing needed:** Unchecking **Use Split Screen** in Hyundai's CarPlay settings and reconnecting CarPlay automatically brings back the full `1920×720` CarPlay Ultra chrome (`Center_Display` + `Settings -> Themes`), and checking **Use Split Screen** automatically adapts back to `1280×720` Split View.
  - Also preserves the **`Auto`** Split-View-aware dock (`0`) across live **CarPlay Climate & Car Page** permission toggles (`View` / `Temp` / `Full`), even when invoked from older **IONIQ Control** builds.
- **Bundles [`IONIQ Tools v2.8.20`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.20) in all `IONIQ-AIO-USB-*.zip` All-in-One packages (`LocalPaperAI/ioniqApp#24`)**:
  - **Reliable `Smart` Summer Vent-Only Bluelink Max-Heat threshold matching (`ioniqApp#24`):** Matches the exact integer outside temperature shown on the instrument cluster (`CLU_02` `0x226`, cached across `IGN OFF → Bluelink` wakeups so a `14.0 °C` raw bumper sensor vs `15 °C` cluster display no longer misses a `15 °C` threshold), re-probes live CAN outside temperature on `DoorState[0]` whenever Bluelink woke from deep sleep, and waits `5 s` so `TmsRemoteApp`'s `+4 s` Max-Heat hold command finishes before Vent-Only overrides are applied.
  - **Preserves `Auto` CarPlay dock on live permission switches:** Tapping `View` / `Temp` / `Full` in **IONIQ Control** with **Dock Position = Auto** now writes `0` (`Auto` Split-View dock) instead of `1` (`Bottom` dock).

<details>
<summary>Technical details</summary>

- **`44C9FA31EC` `Center_Display` layout verification & automatic Split-Screen step-down (`vendor/cpaac.c`, `build/iap2-bridge/iap2vs.rs`, `templates/iap2_bridge.sh.in`, `#74`):**
  - Inspection of `AssetData/CarPlayPhone.assets/package.json` inside `44C9FA31EC` (`v985`, `v986`, and `44C9FA31EC-Single` `v547`) confirms `Center_Display` hardcodes `"size": [1920, 720]`, `"density": 157`, `"systemUILayout": { "hasDualStatusBar": true, "primaryContentArea": { "frame": [[0, 0], [1920, 720]] } }`, and `Settings`/`Camera` zones at `[[135, 0], [1650, 720]]`.
  - Disassembly of `AppProjection` (`0xec169`/`0xec267`) and `libCarPlayAppFramework.so` (`getScreenDisplays` `0x1377d`, `CarPlayAppFrameworkSetConfig` `0x8800`) confirms `CarPlayAppFrameworkConfig::inWidthPixels` (`uint32_t` at `cfg + 0x08`) is populated with `1280` (`0x500`) or `1920` (`0x780`) at boot (`t ≈ 25.8 s`) and whenever `APP_SETTING_CONNECTIVITY_APPLE_CARPLAY_SS` is toggled while disconnected — prior to RTSP `SETUP #1`.
  - `libcpaac.so` captures `g_cp_cfg_width` in `CarPlayAppFrameworkSetConfig` (and `AirPlayInfoArrayAddScreenDisplay`, honoring any `cpaac.display` `n3` override), mirrors Split-Screen state (`w <= 1360`) atomically to `/run/iap2bt/cpaac.split`, and steps `ultra_cfg` / `ultra_effective()` down to single-display `Apps` mode whenever `w <= 1360` (opt-out: `/rw_data/om/iap2/ultra_split_force` → `/run/iap2bt/cpaac.ultra.split_force`), while `iap2bt` keeps advertising `44C9FA31EC:985:19.0` over iAP2.
  - Added `cfl_vspi_holder()` (resolving `pluginConfigs[0]` inside `vehicleStateProtocolInfo`, also fixing in-memory RHD layout-key patching on `pluginConfigs[0].accessories`) and `vs_patch_single_display_plist()` in `vendor/cpaac.c` so `!ultra` sessions always strip `Cluster_Display` accessories (`3072`/`3328`) and `DBX` variant characteristics (`771`/`772`, resetting `770` `interiorStyle` to `"5Seater"`) in-memory even before `iap2vs` refreshes `cpaac.vspi`.
  - `iap2vs` (`resolve_style_flags` / `detect_split_screen`) reads `/run/iap2bt/cpaac.split` (caching `/rw_data/om/iap2/vs_split` on change), maps `(raw_ultra=true, split=true)` to `(ultra=false, apps=true)` with `goals.set_ultra(ultra || apps)`, and `start_vs()` in `templates/iap2_bridge.sh.in` refreshes `/run/iap2bt/cpaac.dock` from `dock.conf` (`0` when absent).
</details>

---

## v1.2.47 — 2026-12-26 — CarPlay Ultra + Square Corners Pairing Fix, Head-Unit Menu Freeze Loop Fix (`#74`) & Bundled `IONIQ Tools v2.8.19` (`ioniqApp#24`)

- **Fixes head-unit menu buttons (`CarPlay`, `Settings`, etc.) freezing or ignoring taps in 10-second cycles when CarPlay hasn't started video yet (`#74`)** *(reported with full car & UI logs by `@MMMZZZZ` on 2021 Hyundai IONIQ 5 `260820`)*:
  - **Why the head unit menus froze:** Right after a fresh Bluetooth pairing (while iOS is still waiting for you to unlock the iPhone or tap **"Allow / Use CarPlay"** on the phone screen), the AirPlay control session is connected in background `accessory` mode without a video stream yet. When **CarPlay** was tapped on the car's Home Screen, Hyundai's `ApplicationManager` waited 10 seconds for video (blocking all other menu switches during those 10 seconds), aborted (`rollbackTransition`), and called `RequestUI`. Because 10 seconds exceeded our 0.75-second first-tap retry timer, `libcpaac.so` re-promoted `RequestUI` into a new screen-take request 2 milliseconds after every abort — locking `ApplicationManager` in a repeating 10-second transition freeze loop!
  - **How it is fixed:** Replaces the 0.75-second timer with a strict **one-shot screen-take guard**: `RequestUI` promotes at most once per non-video episode and automatically skips Hyundai's 10-second rollback retries, so `ApplicationManager` returns cleanly to the Home Screen and every menu icon (`Settings`, `Radio`, `Map`, `CarPlay`) responds immediately.
- **Fixes CarPlay Ultra failing 4 times right after `startSession` and falling back to Classic when Square Corners is enabled (`#74`)**:
  - **Why Ultra tore down in 7–16 ms with Square Corners ON:** `v1.2.44` auto-added `feature=1` (`"cornerMasks"` in RTSP `SETUP` `enabledFeatures`). Echoing `"cornerMasks"` in `SETUP` tells iOS to upload corner-mask PNGs immediately after `startSession`, which Hyundai's stock 2017 `libAirPlay.so` (`320.17.6`) rejects with HTTP `404` — causing iOS to tear the session down and falsely trip the 2-strike CarPlay Ultra fallback before the Square Corners fallback could step in.
  - **How it is fixed:**
    1. Uses the `/info`-only Square Corners negotiation (`masks=1` + `viewarea=1`, omitting `safeArea` on `displays[0].viewAreas[0]` so iOS never clips outer corners, and omitting `feature=1` from `SETUP` `enabledFeatures`), and **automatically migrates** any existing `v1.2.44`–`v1.2.46` `corners.conf` on boot so you don't need to reset settings manually.
    2. Re-orders the rapid-teardown safety guard so opt-in **Square Corners** always steps down *before* **CarPlay Ultra**, preventing a display-corner tweak from ever poisoning Ultra's fallback flag.
- **Bundles [`IONIQ Tools v2.8.19`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.19) in all `IONIQ-AIO-USB-*.zip` All-in-One packages (`LocalPaperAI/ioniqApp#24`)**:
  - **Refined `Smart` mode for Summer Vent-Only Bluelink Climatization (`ioniqApp#24`):** Normal Bluelink Climate starts and Max Cooling now always run normal A/C cooling/heating untouched, while starting **Max Heating** over Bluelink when outside temperature is at or above your **`Seat Cool Low °C`** threshold automatically converts the session into **Vent-Only** cabin airing (cancelling Front Defrost, Rear Defogger, Heated Steering Wheel, A/C, and PTC Heater while blowing fresh air + optional Front Seat Ventilation).
  - **CarPlay Square Corners & Rear Seat `Med °C` fixes:** Writes `masks=1 + viewarea=1` when selecting **Square** in **IONIQ Control** and fixes Rear Left/Right `Med °C` threshold saving.

<details>
<summary>Technical details</summary>

- **One-shot `CarPlayAppFrameworkRequestUI` screen-take latch (`vendor/cpaac.c`, `#74`):**
  - Verified against `AppProjection` (`0xa99d0` `CCarPlayCtrl::requestFG`, `0xb6cb0` `onCarplayRequestScreen`) and `libCarPlayAppFramework.so` (`0xc35f` `RequestUI`, `0x6fec` `updateScreenMode`, `0xe327` `ChangeModes`) paired with `AppManager_info.txt` (`23:05:03.327` → `23:05:13.399 rollbackTransition [1][11][110]` → `.405 RequestUI` → `.407 screentransition.request(110)`).
  - Tracks `g_untake_promoted_priv`, `g_saw_screen_controller` (`*(priv + 0x1f0) == 1`), and `g_last_untake_or_requi_ms` under `g_mode_mu`. `ChangeModes(Take/Borrow)` only clears `g_untake_promoted_priv` if `cur_screen == 1` was actually reached, and `RequestUI` updates `g_last_untake_or_requi_ms` on every call while requiring `>= 15000 ms` of quiet before re-promoting — guaranteeing Hyundai's `+10000 ms` `rollbackTransition` `RequestUI` never triggers a second doomed transition.
- **Square Corners `/info` `safeArea` omission, `feature=1` migration & circuit-breaker ordering (`vendor/cpaac.c`, `templates/iap2_bridge.sh.in`, `usb-control/payload.sh`, `docs/CORNERS.md`, `#74`):**
  - Disassembly of `libAirPlay.so` (`0x1094d..0x10b53`, `0x1091a` HTTP `404`) and `DiPlay` PR `#596` confirm legacy `/info` square-corner mode requires `displays[0].cornerMasks = true`, `displays[0].viewAreas[0]` **without** `safeArea` (keeping `viewAreaStatusBarEdge`), and `"viewAreas"` (not `"cornerMasks"`) in `SETUP` `enabledFeatures`.
  - `dock_info()` omits `safeArea` whenever `cornerMasks == true`; `iap2_bridge.sh` strips legacy `feature=1` from `corners.conf` unless `$OM/iap2/corners_feature_force` is set; and `end_tracked_session()` evaluates `was_corners` before `was_ultra` before `was_vs_dock`.
</details>

---

## v1.2.46 — 2026-12-26 — Faster Post-Session CarPlay Reconnect (`#2`, PR `#73`) & Separator-Free Bluetooth MAC Privacy Masking (PR `#72`)

- **Faster ~4–6 second CarPlay reconnect right after a session ends (`#2`, PR `#73`)** *(contributed by `@Adrixop95`, verified against `vbtd-51` disassembly)*:
  - **Why reconnecting after an ended CarPlay session took ~10–12 seconds:** Whenever a CarPlay session ends, stock `vbtd` cancels active auto-connect (`StopAutoConnect`) and waits a full 5 seconds (`StartAutoConnectByProjection ... in 5000 ms`) before paging the phone's Bluetooth link again, and `iap2bt` previously waited for `vbtd` to bring Bluetooth back before dialing SPP.
  - **How it is improved:** Right after `iap2bt`'s 3-second session cooldown, if the iPhone from that session is not back on Bluetooth yet (and matches the single device last seen on Bluetooth), `iap2bt` dials `ConnectSPP` directly **once** (saving ~3–5 seconds per reconnect; if the phone already walked away, `vbtd`'s normal 5-second `VBTTimer` expires and standard `StartAutoConnect` continues as before; opt-out: `/rw_data/om/iap2/no_redial` or `/run/iap2bt/no_redial`).
- **Stronger privacy masking in collected diagnostic logs (PR `#72`)** *(contributed by `@Adrixop95`)*:
  - Masks 12-digit Bluetooth addresses logged without colons by Broadcom's BSA stack (such as `btm_acl_removed: ACL Removed - RemBdAddr: a1b2c3d4e5f6` → `a1b2c3xxxxf6`) in `scripts/collect_logs.sh`, while leaving UUIDs, firmware build timestamps, and longer hex strings intact (`tests/redact.sh`).

<details>
<summary>Technical details</summary>

- **Post-session `ConnectSPP` redial (`third_party/ioniq5-mods/iap2-bridge/src/main.rs`, PR `#73` by `@Adrixop95`):**
  - Disassembly of `vbtd-51` confirms `StackDeviceStub::ConnectSPP` (`0x63b710`) → `VBTSppManager::Connect` (`0x492270`) does **not** require `RemoteDevice::IsConnected()`; it checks only `DeviceManager::GetSerialPortConnectionStatus` and `AdapterManager::GetPowerOffMode()/GetPowerMode()`, sets a `5000 ms` (`0x1388`) `VBTTimer` (`0x1902`), and dispatches `VBTSppHandler::VBTSppConnectReq` (`0x729ea0`) → `BrcmSpp::BrcmSppOpenCmd` (`0x7839c0`) → Broadcom `BSA_DgOpen` (`0x93b570`), which pages the target `BD_ADDR` over baseband ACL directly.
  - `BtReconnectWatch::arm_redial()` fires at most once per `on_tunnel_end` after the 3 s cooldown when `last_seen` and `active_bt_mac` agree and `*connected == Some(false)`.
- **Separator-less `BdAddr` redaction (`scripts/collect_logs.sh`, `tests/redact.sh`, PR `#72` by `@Adrixop95`):**
  - Extends `mask_hex12_macs()` to match `[Bb][Dd]_?[Aa][Dd][Dd][Rr]([Ee][Ss][Ss])?[[:space:]]*[:=]?[[:space:]]*(0x)?` followed by exactly 12 hex digits, verified across `mawk`, `gawk`, `busybox awk`, and BSD `awk`.
</details>

---

## v1.2.45 — 2026-12-26 — Keep CarPlay Ultra Connected When Leaving the CarPlay Screen (`#2`, PR `#70`) & CI Test Isolation

- **Fixes CarPlay Ultra disconnecting ~30 seconds after switching back to the car's native Home / menus (`#2`, PR `#70`)** *(root-caused and contributed by `@Adrixop95`, verified against `libAirPlay.so` disassembly)*:
  - **Why CarPlay Ultra dropped 30.7 seconds after pressing `"Car home screen"`:** Because `libcpaac.so` handles CarPlay Ultra's virtual `Cluster_Display` stream (`type 111`) directly outside stock `libAirPlay.so` (`320.17.6`), `libAirPlay.so` considers the session completely idle whenever the main CarPlay screen stream pauses (`tearDownStreams`) and starts its 30-second UDP `keepAlivePort` timer (`[AirPlay] Keep alive thread timeout`) — while the iPhone does not send idle UDP keepalives because its `Cluster_Display` video stream is still active.
  - **How it is fixed:** While the iPhone's `Cluster_Display` (`type 111`) TCP stream is connected, `libcpaac.so` sends a 5-second local UDP heartbeat (`8` zero bytes, verified safe against `libAirPlay.so` `_IdleStateKeepAliveReceiveBeacon` `0x13c85..0x13cca`) to `keepAlivePort` across both IPv6 (`::1`, `/proc/net/udp6`) and IPv4 (`127.0.0.1`, `/proc/net/udp`), with TCP keepalive (`5 s + 3×5 s`) on `type 111` so genuine phone disconnects still time out normally (opt-out: `/run/iap2bt/cpaac.noaltka`; diagnostic log: `cpaac-ultra.log`).
- **Pre-`startSession` teardown safety & `iap2vs` parallel CI test isolation (`#2`, PR `#71`):**
  - Guards `Up::SetupFailed` (`tun_send(4)`) on `g_session == NULL` under `g_sess_mu` so a late `Finalize` from an earlier failed setup never disturbs an already-started session, and isolates `SEATS` and `IS_RHD` into thread-local storage under `#[cfg(test)]` in `climate_can.rs` so parallel `cargo test` runs are 100% deterministic.

<details>
<summary>Technical details</summary>

- **CarPlay Ultra idle keepalive (`vendor/cpaac.c`, `tests/ultra-keepalive.sh`, `scripts/collect_logs.sh`, `scripts/flight_collect.sh`, `usb-control/payload.sh`, PR `#70` by `@Adrixop95`):**
  - Disassembly of `libAirPlay.so` confirms `_IdleStateKeepAliveInitialize` (`0x19b92..0x19bd2`) opens an unconnected `SOCK_DGRAM` socket (`[session+0x1950]`) in `inSession->peerAddr.sa_family` (`AF_INET6` or `AF_INET`), and `_IdleStateKeepAliveThread` (`0x13a50..0x13cca`) resets its `30.0 s` `select()` timeout on any datagram where `!((buf[0] >> 6) == 0 && (buf[0] & 0x20) != 0)`.
  - `alt_ka_socket()` detects whether `keepAlivePort` is bound in `/proc/net/udp6` (`AF_INET6` -> `::1`) or `/proc/net/udp` (`AF_INET` -> `127.0.0.1`), `alt_tcp_keepalive()` enables `SO_KEEPALIVE` (`idle=5, intvl=5, cnt=3`) on `type 111`, and `tests/ultra-keepalive.sh` verifies both IPv6 and IPv4 listeners in CI.
- **Test & session teardown hardening (`vendor/cpaac.c`, `build/iap2-bridge/climate_can.rs`):**
  - Incorporates PR `#71`'s `never_started = had_setup && !ended && g_session == NULL` check under `g_sess_mu`, and adds `SEATS_TLS` + `IS_RHD_TLS` under `#[cfg(test)]`.
</details>

---

## v1.2.44 — 2026-12-26 — Navigation Prompt Stereo Audio Fix (`#2`, `#69`), Smooth 60-Second Wi-Fi 6E/7 Scan Streaming in Wireless AA (`#61`), CarPlay Split-Screen Dock & Square Corners Fix (`#68`), Fast Ultra Fallback (`#2`), Custom Bluetooth Vehicle Name (`ioniqApp#25`) & Bundled `IONIQ Tools v2.8.17`

- **Fixes high-pitched / silent navigation voice prompts & alert chimes introduced in `v1.2.43` (`#2`, PR `#69`)** *(diagnosed and contributed by `@Adrixop95` on EU Hyundai Elantra `CN7_PE` `260820`)*:
  - **What happened:** `v1.2.43` added a runtime `dlsym(RTLD_DEFAULT, "_ZTV10DeviceALSA")` check before converting mono navigation/Siri/alert audio streams to stereo. On the real head unit, `libCarPlayMediaFramework.so` is loaded with `RTLD_LOCAL`, so `dlsym` returned `NULL` and turned mono-to-stereo conversion off — causing navigation prompts to play twice as fast ("chipmunk" voice) or cut out.
  - **How it is fixed:** Restores reliable mono-to-stereo conversion for every ALSA playback handle tracked by our own `hw_params` hooks and adds an automated ASan/UBSan regression test (`tests/alsa-upmix.sh`) in CI.
- **Eliminates periodic ~60-second audio & video stutters on Wi-Fi 6E / Wi-Fi 7 Android phones in Wireless Android Auto (`#61`)** *(diagnosed from a `v1.2.43` Hyundai IONIQ 5 `260128` + Samsung Galaxy S25 Ultra capture by `@pellz0r`)*:
  - **Why Galaxy S25 Ultra still stuttered every ~60 seconds even with `0` TCP RTO spikes:** `v1.2.43`'s thin-stream TCP fix eliminated Linux kernel 4.1's `4.8 s` exponential retransmission tail (`0` pings `> 3000 ms`), exposing the raw **`~1.98 s` tri-band (`2.4 + 5 + 6 GHz`) background Wi-Fi scan** performed every 60 seconds by One UI / Android when connected to a no-internet hotspot. During that `1.98 s` off-channel pause, the phone ran out of unacknowledged media delivery credits (`AudioSink maxUnacked = 48`, `VideoSink maxUnacked = 16`) and paused audio/video generation — permanently shifting `AudioPlayer::writeAudioLog()`'s 201-frame (`8.576 s`) cadence by `+1.98 s` (`10.551 s`) while the head unit's `0.97 s` audio buffer ran dry.
  - **How it is fixed:** Raises `AudioSink maxUnacked` (`48 → 128`) and `VideoSink maxUnacked` (`16 → 64`) so the phone never runs out of delivery credits during a 2-second tri-band scan, widens the head unit's playback cushion to **`~2.04 s`** (`36` `AudioPlayer` frames + `500 ms` `alsasink` ringbuffer + `2 MB` `appsrc`, user-tunable via `/rw_data/om/iap2/aa_audio.conf` `prebuf_frames=4..120`), and adds **`>= 200 ms` ping RTT + `>= 400 ms` `:5288` RX-gap diagnostic logging** with full kernel `TCP_INFO` metrics completely independent of the 15 s disconnect timeout.
- **Fixes CarPlay Climate bottom-bar overlap in Hyundai Split-Screen (`1280×720`) & black rounded outer corners when Square Corners is enabled (`#68`)** *(reported with photo & logs by `@MMMZZZZ` on 2021 Hyundai IONIQ 5 `260820`)*:
  - **Automatic Side Dock in Split-Screen (`1280×720`), Bottom Climate Bar in Full-Screen (`1920×720`):** iOS's horizontal dual-zone climate bottom dock requires `> 1380 px` of width and overlaps inside Hyundai's `1280×720` Split-Screen view. With **Dock Position = Auto** (the default), `addioCable` now automatically selects the **Bottom** climate dock on `1920×720` Full-Screen and switches cleanly to the **Side** vertical dock whenever Hyundai Split-Screen (`1280×720`) is open.
  - **True edge-to-edge Square Corners (`corners-on` / IONIQ Control):** Enables the full `masks=1 + viewarea=1 + feature=1` negotiation automatically and sets `safeArea.drawUIOutsideSafeArea = true` whenever `cornerMasks` is active so iOS stops drawing black rounded corner triangles when Climate / dock `viewAreas` are active.
- **Fast ~3-second CarPlay Ultra fallback & reconnect when an iPhone hasn't been re-paired yet (`#2`)** *(diagnosed from a `v1.2.43` EU Hyundai Elantra `CN7_PE` `260820` capture by `@Adrixop95`)*:
  - **Why Ultra disconnected twice with 20-second waits before connecting:** Switching an existing Classic CarPlay pairing to `vs-ultra` without doing a one-time **"Forget This Car" + re-pair** causes iOS to abort RTSP `SETUP` before `startSession`. Previously, `iap2bt` wasn't notified of pre-`startSession` RTSP teardowns (waiting out two 20 s timers and deauthenticating Wi-Fi), and `libcpaac.so`'s 2-strike Ultra backoff wasn't shared with `iap2bt` or `iap2vs`.
  - **How it is fixed:** `libcpaac.so` now notifies `iap2bt` immediately on pre-`startSession` `SETUP` teardown (`Up::SetupFailed` — retrying in ~3 s without kicking the iPhone off Wi-Fi), shares `/run/iap2bt/cpaac.ultra.backoff` across `libcpaac.so`, `iap2bt`, and `iap2vs` so all three switch cleanly to Classic `vehicleStateProtocol` in unison, and persists `/rw_data/om/iap2/wlan0.mac` so early-boot `/info` always carries the real `wlan0` `deviceID`.
- **Uses your car's custom Bluetooth Vehicle Name automatically across Wi-Fi, CarPlay & Android Auto (`LocalPaperAI/ioniqApp#25`)** *(requested by `@MMMZZZZ`)*:
  - If you set a custom **Vehicle Name** in Hyundai's **Settings -> Device Connections -> Bluetooth** menu (`"Device Name"` in `/app/data/vbt/VBTConfig.json`), `addioCable` now automatically uses it for your **5 GHz Wi-Fi hotspot SSID**, **CarPlay accessory & AirPlay `/info` name**, and **Wireless Android Auto** — while preserving the underlying hardware model (`"Default Device Name"`) for CAN, HUD, EV battery profile, and screen DPI detection (opt-out marker: `/rw_data/om/iap2/model_ssid`).
- **Bundles [`IONIQ Tools v2.8.17`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.17) in all `IONIQ-AIO-USB-*.zip` All-in-One packages:**
  - **Reliable Auto-Heated Seats & Steering Wheel across lock/unlock cycles + `"Driver Only"` climate sync (`ioniqApp#20`):** Runs `ioniq-autoheat` outside `AppNavi`'s process-name sweep, remembers door state across watcher restarts, retries CAN ACKs on `Test`, and adds a new **"Auto-open CarPlay / Android Auto"** toggle on boot.
  - **Dedicated `Climate` tab & Summer `"Vent-only"` Bluelink Remote Climatization (`ioniqApp#24`):** Adds a dedicated **Climate** tab in **IONIQ Control** with **Smart / Always Vent-Only** summer Bluelink cabin airing (overriding unwanted AC heating when outside temp `< 22 °C`), automatic **Front Seat Ventilation** (summer) & **Front Seat Heating** (winter), **Fresh / Recirculation** air intake override, and **Min / Max run-time (`5–45 min`)** controls.

<details>
<summary>Technical details</summary>

- **Prompt audio mono→stereo conversion (`vendor/cpaac.c`, `tests/alsa-upmix.sh`, PR `#69` by `@Adrixop95`):**
  - Removes `probe_media_alsa_abi()` (`dlsym(RTLD_DEFAULT, "_ZTV10DeviceALSA")` returned `NULL` under `RTLD_LOCAL` on the head unit), relying on `g_pcm_ch` tracking + pointer validation + `cpaac.noupmix`, and runs `tests/alsa-upmix.sh` (ASan/UBSan) in `ci.yml` and `release.yml`.
- **Wireless Android Auto 60 s tri-band scan immunity & diagnostics (`vendor/aawireless.c`, `templates/iap2_bridge.sh.in`, `#61`):**
  - Verified in `libAAPMediaFramework.so` (`AudioPlayer::writeAudioLog` @ `0xab40`, `pushFrame` @ `0xe9a9`): `"Audio Playing OK"` fires every `201` pushed `2048`-sample frames (`8.576 s`), proving the `+1.975 s` phase shift (`10.551 s`) is a `1.98 s` phone-side `MediaAck`-starvation pause during S25 Ultra 60 s off-channel scans.
  - Raises `AudioSink maxUnacked` `48 → 128`, `VideoSink maxUnacked` `16 → 64`, `AudioPlayer` `appsrc` `max-bytes` `1 MB → 2 MB`, `alsasink` (`[self+0x100]`, verified @ `0xb4e9`) `"buffer-time"` `200 ms → 500 ms`, and `AudioPlayer::queueMediaFrame` default pre-buffer `18 → 36` frames (`0x23`, configurable `4..120` via `prebuf_frames=` and `100..1000` via `alsabuf_ms=` in `/rw_data/om/iap2/aa_audio.conf` or `/run/iap2bt/aa.audio`).
  - Logs `PeriodicPingChecker::checkTimeout` RTTs `>= 200 ms` (`AAW_PING_DIAG_LOG_MS`, configurable via `/run/iap2bt/aa.ping_log_ms` without affecting the `3000/15000 ms` timeout clamp) and `poll_aa_rx_heartbeat` `:5288` `tcpi_last_data_recv >= 400 ms` / `+retrans` events with full `TCP_INFO` (`retrans`, `total_retrans`, `lost`, `sacked`, `unacked`, `backoff`, `rto_ms`, `srtt_ms`, `rttvar_ms`, `cwnd`, `last_data_rx_ms`, `last_ack_rx_ms`).
- **Split-Screen dock, Square Corners & Ultra backoff (`vendor/cpaac.c`, `src/{tunnel,main}.rs`, `build/iap2-bridge/iap2vs.rs`, `templates/iap2_bridge.sh.in`, `usb-control/payload.sh`, `#68`, `#2`):**
  - `dock_info(info, edge, vs)`: resolves `edge == 0` (`Auto`) with `vs` active to `2` (`Side`) when `widthPixels <= 1360` (`1280×720` Split-Screen) and `1` (`Bottom`) when `widthPixels > 1360` (`1920×720` Full-Screen), and sets `safeArea.drawUIOutsideSafeArea = true` when `cornerMasks == true`; defaults unstaged `cpaac.dock` (when `vs_listen` is on) to `0` (`auto`), expands bare `masks=1` in `cpaac.corners` / `corners-on` to `masks=1 + viewarea=1 + feature=1`, and caps `hexlog` previews to `64 B`.
  - Adds `tunnel::Up::SetupFailed` (`kind = 4`) on pre-`startSession` `end_tracked_session()` (`had_setup && !ended`) so `iap2bt` closes the BT session and schedules a 3 s retry without `disassociate_ap_clients()`, synchronizes `/run/iap2bt/cpaac.ultra.backoff` across `cpaac.c`, `iap2bt`, and `iap2vs`, and persists/falls back to `/rw_data/om/iap2/wlan0.mac` in `write_ids()`.
- **Custom Bluetooth Vehicle Name & AIO bump (`src/conf.rs`, `src/main.rs`, `templates/iap2_bridge.sh.in`, `.github/workflows/release.yml`, `ioniqApp#25`):**
  - Adds `conf::vbt_display_name()` / `parse_vbt_custom_name()` preferring `"Device Name"` over `"Default Device Name"` for user-visible `Identity::name` while keeping `"Default Device Name"` for `Conf::detected_name` / `vbt_device_name()` (`hud.rs` / `ev.rs`), auto-sets AP `$SSID` and `cpaac.ids` `name=` from sanitized `"Device Name"` (`1..32` printable ASCII chars), and pins `IONIQAPP_REF` to **`v2.8.17`** (`72bcbca5ac38902b7857b03ea460e2d0ee93f9b1`).
</details>

---

## v1.2.43 — 2026-12-25 — Fast Cold-Boot CarPlay Connect (`#2`), Wireless AA Periodic Scan Recovery (`#61`), CarPlay Ultra Climate & Side-Dock Fixes (`#62`, `#63`, `#65`), HV Preconditioning Protection (`#66`) & Full Security/Safety Hardening

- **Fast first-try Wireless CarPlay startup on cold boot (`#2`)** *(diagnosed from a `v1.2.42` EU Hyundai Elantra `CN7_PE` `260820` cold-boot capture by `@Adrixop95`)*:
  - **Why cold starts could sit for ~2 minutes before CarPlay appeared:** On cold boot, `iap2bt` could send `CarPlayStartSession` the instant `wpa_supplicant` started beaconing (`~19 s`), several seconds **before** `wlan0` firewall rules (`~26 s`), IPv6 Duplicate Address Detection (`fe80::`), and DHCP (`~31 s`) were live — causing iOS's initial `:7000` connection and DHCP requests to be dropped and burning two 60-second timeouts before connecting on the 3rd try.
  - **How it is fixed:** Opens `wlan0` IPv6 + firewall rules and starts DHCP immediately at the top of AP bring-up (`/run/iap2bt/ap.ready`), verifies non-tentative `fe80::` link-local IPv6 + live `:7000` listener + `cpaac.pk` before advertising CarPlay readiness or sending `CarPlayStartSession`, shortens the no-tunnel retry timeout from `60 s → 20 s`, and resets any half-open receiver/Wi-Fi station state on retry so attempt #1 connects within seconds.
- **Eliminates periodic ~1-minute Spotify + Google Maps freeze stutters in Wireless Android Auto (`#61`)** *(diagnosed from a `v1.2.42` EU Hyundai IONIQ 5 `260128` capture by `@pellz0r`)*:
  - **Why a ~0.8 s phone background Wi-Fi scan froze playback for ~4.8 seconds:** When an Android phone connected to the car's no-internet hotspot performs a periodic (~68 s) background Wi-Fi scan, outbound `MediaAck` and `PingRequest` packets on `:5288` hit Linux kernel 4.1's exponential TCP retransmission backoff (`0.3 → 0.6 → 1.2 → 2.4 s = ~4.8 s`), starving the phone of audio/video delivery credits even after the phone returned to channel 149.
  - **How it is fixed:** Enables Linux thin-stream linear TCP retransmissions (`TCP_THIN_LINEAR_TIMEOUTS` + `TCP_THIN_DUPACK`) and periodic `TCP_QUICKACK` re-arming on `:5288` so `MediaAck` delivery recovers in `< 200 ms` instead of `4.8 s`, and widens `AudioSink maxUnacked` (`16 → 48`), `VideoSink maxUnacked` (`8 → 16`), and `AudioPlayer` startup pre-buffer (`10 → 18` frames) to ride smoothly across off-channel phone scans.
- **CarPlay Ultra & Apps Climate ON/OFF, Seat & Airflow Controls on the Car Page, and IONIQ 6 HV Battery Temperature (`#62`, `#63`, `#64`, `#65`, `#67`)** *(reported by `@laserranger3000` on 2023 EU IONIQ 6 `260820`; Car Page comfort controls & vent-overlap fix contributed and car-verified on EU IONIQ 6 by `@kelyaenn` in `#67`)*:
  - **No more Heated Seat button overlapping the front-window vent button + full Climate & Seat controls on the `Car` (`Vehicle`) page (`#62`, `#64`, `#67`):** In CarPlay **Ultra** and **Apps** styles, Apple's iOS Climate card pins the Heated/Ventilated Seat button directly onto the 3rd column (overlapping the first vent button). On cars with heated or ventilated seats, `iap2vs` now omits the overlapping vent column from the Climate card (`without_vents()`) so the Seat button sits cleanly with zero overlap, and exposes **Climate On/Off**, **Front Defrost (MAX)**, **Air Directions**, and **Driver/Passenger Heated & Ventilated Seat buttons (`3 → 2 → 1 → off`)** right on CarPlay's **`Car` (`Vehicle`)** page across all 6 languages (**English**, **Deutsch**, **Français**, **Italiano**, **Svenska**, **Türkçe**), plus explicit `Center_Display` `viewAreaStatusBarEdge = 2` when **Side** dock is selected and full 7-mode front vent decoding in Classic bottom-dock mode.
  - **Climate ON/OFF & waking from OFF (`#63`):** Maps CarPlay Ultra's `fanOn` (`524 → 525`) toggle, turns HVAC **OFF** when `fanLevel` reaches `0`, and wakes HVAC directly from **OFF** when tapping **Fan `1–8`**, **`AUTO`**, **`A/C`**, or **`MAX A/C`**.
  - **HV Battery Temperature on 29-bit CAN-FD vehicles (`#65`):** Subscribes `iap2vs` to 29-bit BMS `0x0541_5002` + `0x0BC2_FA02` (with `can0` zero-omission guards) so CarPlay Ultra's **Vehicle** page displays live HV battery temperature on **IONIQ 6** alongside 11-bit **IONIQ 5 / EV6 / Inster**.
- **Manual HV Battery Pre-conditioning stays active without stock Navigation cancelling it (`#66`, bundled `IONIQ Tools v2.8.16`):**
  - While manual battery pre-conditioning is active (`/run/om_precond_own`), `libhudshim.so` blocks stock `AppNavi`'s idle `0x04ED` / `0x00C7` route-cancel frames inside `micommanager_userspace` while passing stock charger-navigation pre-conditioning 100% untouched when manual mode is off.
- **Comprehensive codebase audit hardening (safety, flash wear, privacy, C/Rust/Shell resilience & CI):**
  - **Fail-closed cluster & vehicle bus safety:** Unknown vehicle models no longer inherit a synthetic `"Ioniq 5"` profile for cluster TBT (`Profile::Unknown` transmits zero `/dev/ttyS1` frames and automatically upgrades once `CANService` / HMI finishes booting); `iap2vs` separates live SocketCAN frames (`live_mask`) from flash-cached `vs_kept` state, executes CAN press+release pairs atomically (`call-pair`), gates Car Page actions on write permissions, and cuts `vs_kept` / flight-recorder eMMC flash wear.
  - **C shim, Rust daemon & Wi-Fi hardening:** Stack protector + `_FORTIFY_SOURCE=2` + Full RELRO across `libcpaac.so` and `libhudshim.so`, 64-bit overflow-safe linear resampler, build-agnostic `DeviceALSA` / `AudioPlayer` / `VideoPlayer` vtable & opcode validation, wired USB CarPlay & wired USB Android Auto teardown isolation, automatic `vbtd` restart + `txlock` recovery, tunnel exit cleanup, 24-hour DHCP lease expiry, MFi I2C rate limiting, targeted `wlan0` management-port firewalling (`22, 23, 8787, 8788, 7099`, plus `2222` unless SSH is enabled), USB Wi-Fi power-save disable (`88x2bu`/`8821au`) & `rt2800usb` `nohwcrypt=1`, read-only USB reboot-loop prevention, `install.sh` mount-point protection, pointer-safe log redaction, full GNU `GPL-3.0` `LICENSE` + Opus/musl/LIVI attribution, and SHA-pinned `.github/workflows/{ci.yml,release.yml}` bundling **`IONIQ Tools v2.8.16`** (including context-aware per-seat Auto-Heat thresholds & instant 5 s-debounced temperature stepping from `ioniqApp#20` and French EV power label polish from `ioniqApp#23`).

<details>
<summary>Technical details</summary>

- **Cold-boot CarPlay readiness (`templates/iap2_bridge.sh.in`, `scripts/usb-projection.sh`, `src/main.rs`, `#2`):**
  - Moves IPv6 sysctl, `ap_fw_up()`, `ensure_ll6()` (polling `/proc/net/if_inet6` up to 2.5 s until `(flags & 0x40) == 0` `!IFA_F_TENTATIVE`), and `dhcp_up()` to the start of `ap_finish()`, publishing `/run/iap2bt/ap.ready` only after AP + firewall + non-tentative `fe80::` + DHCP + IDs are live (cleared on AP down/restart).
  - Updates `iface_has_ll6()` to reject tentative/deprecated (`0x40`/`0x20`) IPv6 addresses, gates both `cp_ready` and `CpConfig::ap_on_air` (`ap_on_air_for_carplay`) on `ap.ready` + non-tentative `ll6` + `cpaac.pk` + `:7000` `TCP_LISTEN`, lowers `BT_POST_START_TIMEOUT_SECS` `60 → 20`, and issues `cp_ctrl.sock` `DISCONNECT` + station deauth on post-`CarPlayStartSent` stall.
- **Wireless Android Auto scan recovery & shim hardening (`vendor/aawireless.c`, `#61`):**
  - Enables `TCP_THIN_LINEAR_TIMEOUTS` (`16`) and `TCP_THIN_DUPACK` (`17`) in `apply_aa_tcp_tuning()`, re-arms one-shot `TCP_QUICKACK` in `poll_aa_rx_heartbeat()`, logs kernel `TCP_INFO` metrics on ping spikes, and raises `AudioSink maxUnacked` `16 → 48`, `VideoSink maxUnacked` `8 → 16`, and `AudioPlayer::queueMediaFrame` startup pre-buffer `10 → 18` (`0x11`).
  - Adds `_ZTV11AudioPlayer`/`_ZTV11VideoPlayer` vtable validation, wired `AA_DEV_TYPE_USB` guard in `force_teardown_aa`, direct `cpaac.off` check, `:5288`-strict `setsockopt`/`shutdown` checks, PTY `POLLHUP` spin prevention, 1 Hz flag caching, 32-slot zero-returning dummy nav vtable, thread-local EV reentry guard, nested `PbBuf.oom` propagation, and `DISCONNECT`-strict `0660` control socket handling.
- **CarPlay shim & `libhudshim.so` (`vendor/cpaac.c`, `hudshim/hudshim.c`, `build_cpaac_zig.sh`, `build_hudshim_zig.sh`, `#62`, `#66`):**
  - Defaults `Center_Display` dock edge to `2` (`Side`) whenever `ultra` is active and `cpaac.dock` is unset (`#62`); fixes 32-bit resampler interpolation overflow (`int64_t`), adds build-agnostic `DeviceALSA` ABI probe, `g_session_wireless` / `g_torn_session` lifecycle locking, 1 Hz `HotCfg` caching + per-stream upmix latching, `DlySlot` cleanup on `snd_pcm_close`, fail-closed `session_is_wireless()`, `HTTPHeader_AddFieldF` stub fallback, `Conv::pipe_mu` + buffer clamps, 4 MB log rotation, and `-fstack-protector-strong -D_FORTIFY_SOURCE=2 -Wl,-z,relro,-z,now,-z,noexecstack` (keeping Opus free of `abort()`-inducing `-DENABLE_HARDENING`).
  - Filters `micommanager_userspace`'s `0x04ED` and `0x00C7` CAN frames in `hudshim.c` while `/run/om_precond_own` is fresh (`<= 10 s`, `#66`), with new desk unit tests in `hudshim/test/run.sh`.
- **Rust daemons (`src/*.rs`, `build/iap2-bridge/{iap2vs,climate_can,climate_cmd,volume,patch_livi_vs}.rs/.py`, `#62`, `#63`, `#65`):**
  - Separates `Conf::detected_name` from display fallback `"Ioniq 5"`, adds fail-closed `hud::Profile::Unknown` with continuous `redetect_profile()`, subscribes `ev.rs` to 2D+3Gen EV CAN IDs when profile is unknown at boot, fixes `ev.rs` `follow_live` sliding push deadline & 3 s disk-SoC fallback starvation, preserves HUD maneuver tables across 30 s pauses (`blank_display`), adds lenient `0x5202`/`0x5204` decoders, MFi signature rate limiting, non-panicking `writeln!` logging, `vbtd` PID restart + `/run/iap2bt/txlock` recovery, `tun_end_rx` cleanup, `KNOWN_TARGETS` `vbtd_patch` SHA checks, `SIGTERM`/`SIGINT` cleanup, 24 h DHCP lease expiry, and `--locked` builds.
  - Adds 3DHigh 7-mode vents (`1,2,3,4,7,9,10` + `11..14` feedback canonicalization, `#62`), `524 → 525` `fanOn` mapping + `fanLevel == 0 → ("on", false)` + waking HVAC from OFF on `fanLevel 1..8`/`auto`/`ac`/`maxAc` (`#63`), 29-bit `0x0541_5002` + `0x0BC2_FA02` HV battery temp in `climate_can.rs` (`#65`), `Frames::live_mask`, atomic `call-pair` press+release, `sli_mode` tile gating, and 60 s `vs_kept` flash throttling.
- **Shell, USB Wi-Fi loader, host tools, licensing & CI:**
  - Adds targeted `wlan0` management-port `DROP` rules (`SHL-01`), opt-in `flight_on` gating (`SHL-03`), atomic `boot.trial` + `boot_check` rollback + read-only USB `MARKER_RO` guard, `remount,ro /` after `systemd` unit edits, `hudshim.off` preservation on `off`, `_car_load.sh` `nohwcrypt=1` (`rt2800usb`) & `rtw_power_mgnt=0 rtw_ips_mode=0` (`8821au|88x2bu`), `install.sh` target mount validation, pointer-preserving MAC redaction, full GNU GPL-3.0 `LICENSE` + `NOTICE.md` + LIVI GPL 7(b) notice, `.github/workflows/ci.yml`, and SHA-pinned `.github/workflows/release.yml` bundling **`IONIQ Tools v2.8.16`** (`fb1ca21bb5ccdf414fff727563aa57e62a2d9f5c`).
</details>

---

## v1.2.42 — 2026-12-25 — Keep CarPlay Climate Setpoints Live Across Mode Switches & Surface Rear Window Defogger in CarPlay (`#2`)

- **Fixes CarPlay Climate temperatures, fan speed, and toggles freezing / desyncing from the physical HVAC panel after switching Climate Control permissions live in IONIQ Control (`#2`)** *(diagnosed from a `v1.2.37` EU Hyundai Elantra `CN7_PE` `260820` capture + photo by `@Adrixop95`)*:
  - **Why CarPlay showed `21.5 / 21.5` while the physical panel was at `20.0 / Lo`:** When CarPlay connected while Climate Control was in **View** (`read`) mode, iOS sent its one-time characteristic subscription list (`registerRequest`) to `iap2vs` (receiving the car's initial `21.5 / 21.5` state). Four seconds later, switching **IONIQ Control** to **Full Control** (`cmd-all`) restarted `iap2vs` mid-session while CarPlay stayed connected — leaving the new `iap2vs` instance with an empty subscription set (`self.followed = {}`). Commands still reached the car, and `iap2vs` still decoded every CAN frame (`0x131`, `0x132`, `0x134`, `0x135`), but zero `updateNotify` packets were sent back to the iPhone until CarPlay reconnected.
  - **Two-layer fix:**
    1. **Zero-restart live permission switching (`iap2_bridge.sh`):** Toggling between **View**, **Temp Only**, and **Full Control** in **IONIQ Control** now updates `/run/iap2bt/vs-cmd` in place without restarting `iap2vs` (and keeps `vspi.bplist` identical across all three permission levels).
    2. **Persistent subscription recovery (`iap2vs`):** Even if `iap2vs` ever restarts mid-session, it now persists the active session's `registerRequest` subscriptions in `/run/iap2bt/vs-followed`, restores them automatically, and immediately pushes a full catch-up `updateNotify` so CarPlay's displayed temperatures, fan bar, and toggles always match the physical panel.
  - **Clean `LO` (`16.0 °C`) / `HI` (`28.0 °C`) boundary stepping:** Snaps non-existent `16.5 °C` and `27.5 °C` CarPlay step values on EU Type B panels (`16.0 LO ↔ 17.0..27.0 ↔ 28.0 HI`) in the direction of travel so tapping `▲` from `LO` or `▼` from `HI` steps cleanly without bouncing.
- **Surfaces a live two-way `Rear window defogger` switch in CarPlay's `Vehicle` (`Car`) app (`#2`):**
  - Apple's CarPlay **Climate** app caps its left vertical button rail at 6 slots on `1920×720` widescreen displays (`AUTO`, `A/C`, `MAX A/C`, `Recirculation`, `SYNC`, `Front Defrost`), hiding the 7th rail button (`rearWindowHeatingLevel`).
  - `iap2vs` now exposes a localized **`Rear window defogger`** toggle under **`Controls`** in CarPlay's **`Vehicle` (`Car`)** app on **all `2D` (`0x038` TX / `0x15E` RX) and `3DHigh` (`0x4A1` TX / `0x414` RX) vehicles** — allowing two-way Rear Defogger control from CarPlay under `Full Control` (`cmd-all`) and live dashboard-button status sync in all modes.

<details>
<summary>Technical details</summary>

- `templates/iap2_bridge.sh.in` (`start_vs`, `stop_vs`): Tracks `$R/vs.style` (`classic` | `apps` | `ultra`); when `iap2vs` is already running with matching style and binary (`cmp -s "$_vs" "$B/iap2vs"`), hot-updates `$R/vs-cmd` in place without killing `iap2vs`.
- `build/iap2-bridge/patch_livi_vs.py`, `build/iap2-bridge/iap2vs.rs`:
  - Adds `VehicleState::followed_iids()` and `VehicleState::restore_followed()` + `/run/iap2bt/vs-followed` persistence keyed by 32-bit session tag, plus a fallback climate-subscription guard inside `VehicleState::write()` and clearer `[cpVehicle] CAN set <name> to <val> (notify=<bool>)` logging.
  - Adds `climate_can::Frames::rear_defog()` (`0x414` on `3DHigh`, `0x15E` on `2D`) and a 6-language `"rear_defog"` (`RowKind::Switch`, `"windshield.rear.and.heat.waves"`) row in `car_rows()` driving `rearWindowHeating` (`0x038` on `2D`, `0x4A1` on `3DHigh`), while making `car_rows()` invariant with respect to `cmd_all`.
- `build/iap2-bridge/climate_can.rs`, `build/iap2-bridge/climate_cmd.rs`: Adds `Frames::is_2d_type_a()` and snaps `16.5 °C` / `27.5 °C` EU Type B gap values in `Commands::ask()`.
</details>

---

## v1.2.41 — 2026-12-25 — Eliminate Wireless Android Auto `0.5–1.0 s` Spotify & Google Maps Stutters (`#61`)

- **Fixes intermittent `0.5–1.0 s` audio & map stutters every `5–60 seconds` in Wireless Android Auto during Spotify + Google Maps navigation (`#61`)** *(diagnosed from a `v1.2.39` Hyundai IONIQ 5 `260128` + Galaxy S24 Ultra flight-recorder bundle by `@Neekaulth`, and verified live on a `260128` Gen5W_L VM)*:
  - **What was happening:** While **`v1.2.39`** eliminated full Wireless Android Auto session drops, Spotify audio and Google Maps video could still briefly stutter or cut out together for half a second to a second every `5–60 seconds` while navigating and streaming music.
  - **Why it happened (two head-unit bottlenecks):**
    1. **Wired-USB audio buffer traps inside stock `libAAPMediaFramework.so`:** Stock `AppProjection` was tuned exclusively for a steady wired USB cable:
       - It started playing audio after buffering only **4 packets (`~60 ms`)**, leaving almost no cushion whenever an Android phone briefly paused 5 GHz Wi-Fi TX for a background scan or Bluetooth coexistence slot.
       - Worse, whenever the Wi-Fi burst that followed delivered more than **40 queued audio packets (`~0.5–0.8 s`)**, stock `AudioPlayer::dequeueAudioFrame()` treated the burst as an overflow and **deleted the entire queued audio list at once**, creating an instant `0.5–0.9 s` silence gap.
       - In addition, `AudioPlayer::queueMediaFrame()` was missing a guard around `m_bIsGSTPlayStartCalled`, causing it to repeatedly re-issue synchronous GStreamer `GST_STATE_PLAYING` state transitions on Android Auto's **single shared Video + Audio TCP reader thread** — momentarily stalling both Google Maps video and Spotify audio together.
    2. **Background Wi-Fi radio polling & telemetry overhead while streaming:** While projection was active, background health checks were querying the Broadcom Wi-Fi driver ~136 times per minute (`wl assoclist`, `wpa_cli`, and `iw station dump` returning `-23 BCME_UNSUPPORTED` over PCIe), triggering RF/log snapshots on routine turn-by-turn guidance updates, and hitting a BusyBox 1.23.2 `awk -v` crash inside `flight_watch.sh`'s 3-second TCP socket counter.
  - **How it is fixed:**
    - **Wi-Fi-ready Android Auto media pipeline (`libcpaac.so`):** Pre-buffers **10 audio frames (`~150 ms`)** before starting playback, raises the burst-drop ceiling from **40 → 127 frames (`~2.0 s`)** so post-scan Wi-Fi bursts play smoothly instead of being wiped, widens GStreamer `appsrc` (`200 KB → 1 MB`) and `videoqueue` (`1 MB → 4 MB`), and deduplicates redundant `GST_STATE_PLAYING` calls off the shared Video + Audio reader thread (while keeping ultra-short `< 10`-frame notification chimes crisp on EOS).
    - **Zero background Wi-Fi driver polling during active streaming (`iap2bt`, `iap2_bridge.sh`, `flight_watch.sh`):** Uses a zero-ioctl kernel `TCP_INFO` receive heartbeat (`/run/iap2bt/aa.rx_seq`) and pure `/proc` + `/sys` link checks so `wl assoclist`, `iw station dump`, and `wpa_cli` polls drop to **0/min** during active streaming, skips heavy RF snapshots on routine HUD turn-by-turn transitions, and replaces `flight_watch.sh`'s `awk -v` TCP counter with a zero-fork pure POSIX shell reader.

<details>
<summary>Technical details</summary>

- `vendor/aawireless.c` (`#61`):
  - Publishes `/run/iap2bt/aa.rx_seq` (8-byte monotonic `u64` via `pwrite` once per second from kernel `getsockopt(TCP_INFO)` while `tcpi_state == TCP_ESTABLISHED && tcpi_retransmits == 0 && tcpi_backoff == 0 && tcpi_last_data_recv < 2800 ms`; unlinked on session teardown).
  - Extends `install_lhu_got_hooks()` (`def_dso` + `patch_dso` aware across `liblinux-head-unit.so` and `libAAPMediaFramework.so`, opt-out `/run/iap2bt/aa.stock_gst`) to hook:
    - `_ZN11AudioPlayer13startPipelineEv`: widens `appsrc` (`[self+0xf8]`) `"max-bytes"` from `200,000` → `1,048,576` (`1 MB`) and tracks `AudioPlayer` pipeline `[self+0xf0]` in `g_aap_audio_pipes[4]`.
    - `_ZN11VideoPlayer13startPipelineEv`: widens `videoqueue` (`[self+0x88]`) `"max-size-bytes"` from `1,000,000` → `4,194,304` (`4 MB`).
    - `gst_element_set_state` (patched strictly in `libAAPMediaFramework.so`'s GOT): suppresses redundant `GST_STATE_PLAYING -> GST_STATE_PLAYING` calls on tracked `AudioPlayer` pipelines already in `PLAYING`, preventing `AudioPlayer::queueMediaFrame` (`0xd581`, which checks `m_bIsPlayStartCalled` `[rbx+0x169]` without checking `!m_bIsGSTPlayStartCalled` `[rbx+0x168]`) from blocking GAL's shared `:5288` TCP reader thread on GStreamer's pipeline state lock.
    - `_ZN23MediaFrameworkInterface13queueEOSFrameEil`: starts `GST_STATE_PLAYING` before `queueEOSFrame` when `m_bIsPlayStartCalled && !m_bIsGSTPlayStartCalled && qlen > 0` so `< 10`-frame chimes never discard queued frames at `0xf8c1`.
  - Adds `install_aap_audio_patches()` (verifying full 27-byte and 17-byte x86-64 instruction signatures before `mprotect` patching; fails closed on any byte mismatch):
    - `AudioPlayer::queueMediaFrame + 0x145` (`0xd581`): startup pre-buffer `cmp $0x3, %rax` (`4` frames) → `cmp $0x9, %rax` (`10` frames).
    - `AudioPlayer::dequeueAudioFrame + 0xdd` (`0xe08a`): `_M_clear()` queue-wipe threshold `cmp $0x28, %rax` (`40` frames) → `cmp $0x7f, %rax` (`127` frames).
- `third_party/ioniq5-mods/iap2-bridge/src/aa.rs`, `src/main.rs` (`#61`):
  - Adds `aa::read_aa_rx_seq()` and `aa::AaRxHeartbeat`; gates the 1 Hz `:5288` orphan-station check while `aa.rx_seq` advances (4 s freshness window, 3 s poll interval only when RX goes silent), offloads `ap_has_no_stations()` onto `tokio::task::spawn_blocking`, and skips `iw dev <iface> station dump` on Broadcom `bcmdhd` (`!usb_wifi_active && /sys/module/bcmdhd`).
- `templates/iap2_bridge.sh.in`, `scripts/flight_watch.sh` (`#61`):
  - Adds zero-ioctl, zero-fork pure POSIX shell `/proc/net/tcp{,6}` checks (`proj_streaming`, `ap_link_fast_ok`, `count_est_tcp` — also fixing BusyBox 1.23.2 `awk -v` `SIGABRT` in `flight_watch.sh`), stops calling `iw dev wlan0 station dump` on Broadcom `bcmdhd`, suppresses `wpa_cli` / `wl` RF ioctls during active streaming, skips `record_event` RF dumps on routine `HUD_GUIDANCE_START`/`END`, tightens Smack denial detection to `lsm=SMACK.*action=denied`, and bounds `/log_data/BT/vbt.log` scans with `tail -c`.
- Verified live on `260128` `gen5w-vm` (`UNECE=1`, 0 Smack denials, Silvermont ISA clean, 122/122 Rust unit tests green): `AppProjection` logs `aaw: bound 11 GOT slot(s) across 2 module(s) for LHU + AAPMediaFramework` and `aaw-gst: AudioPlayer Wi-Fi buffer tuning prebuf_4_to_10=1 drop_cap_40_to_127=1`, and `flight_watch.sh` records clean telemetry rows with 0 `awk` errors.
</details>

---

## v1.2.40 — 2026-12-25 — Bundle [`IONIQ Tools v2.8.13`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.13) (Instant IONIQ Control Backend Loading)

- **Bundles [`IONIQ Tools v2.8.13`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.13)** in all `IONIQ-AIO-USB-*.zip` All-in-One USB packages:
  - **Instant backend loading when opening IONIQ Control (~1–2 ms instead of 2–4 seconds):** `ioniqappd` now starts earlier during head-unit boot and maintains a pre-warmed in-memory snapshot of vehicle, CarPlay/Android Auto, Auto-Heat, and Wi-Fi status (with automatic invalidation and background refresh on any toggle), so **IONIQ Control** populates immediately on open without waiting on *"Service offline"*.
  - **~10× faster live status refreshes & button toggles:** Eliminates ~250+ per-poll child script/helper process forks (`systemctl`, 25 `ioniq-*.sh` launches, 27 `awk` escapes, repeated `/proc/mounts` scans, `DMClient.log` scans, 40 MB CAN log `wc -l` counts, and idle USB `.mp4` probes) in `ioniqapp-ctl.sh`.

<details>
<summary>Technical details</summary>

- Updates All-in-One CI packaging (`IONIQ-AIO-USB-*.zip`) to bundle [`LocalPaperAI/ioniqApp` `v2.8.13`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.13) (`ioniqappd` `MAP_SHARED` `SharedCache` with `GET /api/status?fast=1` stale-while-revalidate and post-`POST` atomic invalidation, plus in-process `build_tier12_status_json` / `fast_read_carplay_settings` in `ioniqapp-ctl.sh`).
</details>

---

## v1.2.39 — 2026-12-25 — Stop Wireless Android Auto ~2–3 Minute Spotify & Session Cuts on GPS/DAB Clock Updates (`#34`)

- **Fixes Wireless Android Auto briefly dropping and reconnecting every ~2–3 minutes during Spotify / music playback (`#34`)** *(diagnosed from a `v1.2.37` Hyundai IONIQ 5 `260128` + Galaxy S25 Ultra bugreport by `@pellz0r`, and verified live on a `260128` Gen5W_L VM)*:
  - **What was happening:** Even when the 5 GHz Wi-Fi connection remained 100% solid (zero Wi-Fi disconnects and zero Broadcom radio errors), Wireless Android Auto could briefly cut out back to the Home screen for ~2 seconds and immediately reconnect every couple of minutes, pausing Spotify mid-song.
  - **Why it happened:** Stock `AppProjection` loads its built-in Android Auto library (`liblinux-head-unit.so`) ahead of `libCarPlayAppFramework.so` in Linux's library lookup order. Because of that load order, our monotonic-clock and 15-second Wi-Fi ping protections (and 8-frame 60 FPS video buffer) were being shadowed by `liblinux-head-unit.so`'s built-in wired-USB functions — leaving a strict **3-second wall-clock (`gettimeofday`) USB ping check** active. Whenever the car's GPS or DAB radio updated the system clock (`systemd: Time has been changed`, which occurs every ~2–3 minutes while driving) or a transient 3-second Wi-Fi scan occurred, `AppProjection` falsely declared *"USB ping lost"* (`onCBNoPingUSB`) and restarted the session.
  - **How it is fixed:** `libcpaac.so` now explicitly rebinds `liblinux-head-unit.so`'s own runtime relocation table (`GOT/PLT`) at startup (and hooks `VideoSink` directly in `libreceiver-lib.so`), ensuring Wireless Android Auto always uses **`CLOCK_MONOTONIC`** (completely immune to GPS/DAB clock jumps), the **15-second Wi-Fi ping tolerance**, and **8-frame Wi-Fi video buffering** alongside the **16-packet audio buffer**.

<details>
<summary>Technical details</summary>

- `vendor/aawireless.c` (`#34`):
  - Root cause from `@pellz0r`'s `v1.2.37` `ioniqApp-bugreport.txt` (`IONIQ 5`, `260128`, `mode=aa`, Galaxy S25 Ultra): `dmesg` confirmed 0 Broadcom `CYW88359` `EVENT_LOG_BUF` / AMPDU TX errors and 0 `wlan0` disassociations (`HT40 ch 149l`, `ampdu_tx=0`, `manual_mode=1` completely stable), while `systemd[1]: Time has been changed` fired repeatedly (`44.9 s`, `56.9 s`, `70.9 s`, `190.9 s`, `293.8 s`) and `AppManager_info.txt` logged `requestShow AppId[APP_HOME][11] reason[30]` (`CAAPCtrl::onCBNoPingUSB()`) at `225.9 s` (`16:00:05 UTC`).
  - In `/app/bin/AppProjection`'s ELF `DT_NEEDED` table, `liblinux-head-unit.so` is slot `#5` while `libCarPlayAppFramework.so` (`libcpaac.so`) is slot `#8` (and `libreceiver-lib.so` loads after `#8` as a child of `#5`). As a result, exported interposers for symbols defined inside `liblinux-head-unit.so` (`PeriodicPingChecker::getTimestamp`, `Timer::set_timer`, `PeriodicPingChecker::checkTimeout`, `LinuxVideoSinkBase::addSupportedConfigurations`, `DeviceManager::setByeByeReason`, `TransportBase::setIOErrorStatus`, `CAndroidAutoMain::deinit`) were shadowed by `#5` — and taking their default-visibility function pointers inside `libcpaac.so` also resolved via `R_X86_64_GLOB_DAT` back to `#5`.
  - Moves all 7 hook bodies into `static` internal functions (`aaw_hook_*`, direct PC-relative `lea rip` addresses immune to `R_X86_64_GLOB_DAT` shadowing), adds `install_lhu_got_hooks()` (2-pass `dl_iterate_phdr()` GOT/PLT binder resolving real implementations from `liblinux-head-unit.so` in pass 1 and rebinding `R_X86_64_JUMP_SLOT` / `R_X86_64_GLOB_DAT` slots with `RELRO`-safe `mprotect` in pass 2), and adds direct `libreceiver-lib.so` PLT interposition on `_ZN9VideoSink25addSupportedConfigurationEiiiiiiii` (`VideoSink+0x20` `max_unacked: 1 -> 8`).
  - Verified live on `260128` `gen5w-vm` (`UNECE=1`, 0 Smack denials): `AppProjection` logs `aaw: bound 7 GOT slot(s) across 1 module(s) for liblinux-head-unit.so`, calling `liblinux-head-unit.so`'s `PeriodicPingChecker::getTimestamp()@plt` (`0x1f380`) returns `CLOCK_MONOTONIC + 1e9` (`0 ms` drift), and calling `Timer::set_timer@plt` (`0x1ec50`) with `(3000, pingTimerHandler)` widens the timer inside `liblinux-head-unit.so` to `15000 ms`.
</details>

---

## v1.2.38 — 2026-12-25 — Bundle [`IONIQ Tools v2.8.12`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.12) (Per-Seat Auto-Heat Temperature Thresholds & Full-Trip Passenger Pickup)

- **Bundles [`IONIQ Tools v2.8.12`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.12)** in all `IONIQ-AIO-USB-*.zip` All-in-One USB packages (`ioniqApp#20`, requested by `@blfarkas`):
  - **Per-seat Auto-Heat temperature thresholds (`All Seats` | `Driver` | `Passenger` | `Rear L` | `Rear R`):** Set shared **Low / Med / High** outside-temperature thresholds for all seats at once, or customize separate thresholds for each individual seat (for example, Driver `< 10 / 5 / 0 °C` and Passenger `< 7 / 3 / -2 °C`, plus independent Rear Left, Rear Right, and Steering Wheel thresholds).
  - **Full-trip passenger pickup (no 60-second cutoff):** Opening a passenger or rear door at any point during a drive — even 15 minutes into a trip — now automatically heats that seat (when set to **`Door`**) and switches **`Driver Only` (`Solo`)** cabin climate back **OFF** at **0% idle CPU**.
  - **Hardware seat-sensor (`SBR`) & seatbelt support on wired-`can1` models:** Automatically reads `can1` seat-pressure-mat and seatbelt occupancy signals alongside per-door events on models where `can1` is wired to the head unit.

<details>
<summary>Technical details</summary>

- Updates All-in-One CI packaging (`IONIQ-AIO-USB-Install.zip`, `IONIQ-AIO-USB-Update.zip`, `IONIQ-AIO-USB-Collect-Logs.zip`, `IONIQ-AIO-USB-Uninstall.zip`) to bundle [`LocalPaperAI/ioniqApp` `v2.8.12`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.12) (`ioniq-autoheat` per-zone `drv_t1..3` / `pas_t1..3` / `rl_t1..3` / `rr_t1..3` thresholds, full-trip `0x834B` passenger boarding without `BOARDING_WINDOW_MS`, interface-aware `can0` door vs `can1` `ValetModeCommon` SBR/seatbelt decoding, and 6-language QML threshold scope selector).
</details>

---

## v1.2.37 — 2026-12-25 — Smooth `2D` CarPlay Climate Full Control (`#2`), Cold-Boot Wireless Android Auto Screen Opening (`#42`), HV Battery Heater Power While Parked (`#59`), and Bundle [`IONIQ Tools v2.8.11`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.11)

- **Fixes `2D` CarPlay Climate Full Control (`cmd-all`) temperature slider runaway and toggle fighting on Hyundai Elantra `CN7_PE` & Inster (`#2`)** *(diagnosed from a live `v1.2.36` Full Control CAN & `iap2vs` trace on a 2024 EU Hyundai Elantra `CN7_PE` `260820` by `@Adrixop95`)*:
  - **Settled temperature slider drags (no chasing intermediate numbers):** On `2D` cars, temperature changes step `0.5 °C` at a time (`0x034`). Dragging CarPlay's temperature slider now waits **350 ms** for your finger to settle on your final target temperature before stepping smoothly straight to that value — eliminating overshoot and runaway stepping.
  - **`AUTO`, `A/C`, `Front Defrost`, `SYNC`, and `MAX A/C` stay completely in sync with the car:**
    - When **`AUTO`** is active and the car automatically adjusts its own fan speed or vents (or uses Auto Intensity levels `1–5`), CarPlay no longer drops the **AUTO** highlight or flips **`SYNC`** off.
    - Tapping **`Front Defrost`** or **`AUTO`** sends a single clean command (never double-pressing or cycling Auto Intensity), and **`Front Defrost`** now recognizes `CN7_PE`'s `0x132` defrost status immediately instead of snapping back off.
    - Tapping **`A/C`** in CarPlay Ultra never accidentally triggers **`AUTO`**, and **`MAX A/C`** on `2D` cars now matches CarPlay's exact **`LO` (`16.0 °C`) + Recirculation ON + A/C ON + Fan 8** state without fighting **Recirculation**.
- **Fixes cold-boot Wireless Android Auto sometimes staying hidden behind the Home screen or closing `"Starting"` mid-connection (`#42`)** *(diagnosed from a 2021 Hyundai IONIQ 5 `260128` cold-boot log by `@blfarkas`)*:
  - **Why `"Starting"` sometimes closed back to Home (cutting Spotify):** Right after starting the car, the head unit's app launcher gives `AppProjection` a strict 10-second startup deadline. Starting the Android Auto engine 40 milliseconds into `AppProjection`'s constructor while cold-boot storage was busy (especially alongside **Fast Boot** releasing built-in Navigation) could delay startup registration past 10 seconds, causing the head unit to restart `AppProjection` mid-connection.
  - **Why Android Auto sometimes connected in the background without opening on screen:** Whenever `AppProjection` respawned after the head unit's initial boot disclaimer signal had already fired, its internal `IsAgreed` flag stayed `0`, causing stock `AppProjection` to hold Android Auto's video screen transition *"pending"* behind the Home screen until you tapped the Android Auto icon manually.
  - **Two-part fix:** Gives `AppProjection` clean startup breathing room on cold boot so it finishes registering with the head unit before starting Wireless Android Auto (paired with [`IONIQ Tools v2.8.11`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.11) deferring Navigation launch during `AppProjection`'s startup/handover window), and automatically calls `AppProjection`'s built-in **`goToPPScreen()`** transition once Wireless Android Auto connects after boot (respecting reverse-camera, phone-call, and popup guards).
- **Shares HV Battery Heater power with IONIQ Tools while parked (`#59`)** *(contributed by `@Kobe-Wulteputte` in PR #59, paired with [`IONIQ Tools v2.8.11`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.11) PR #22)*:
  - Publishes live HV battery heater draw (`can1` `0x0EC3_B001` → `/run/iap2bt/ev-heater-w`) so the Split-Screen EV Dashboard's **Power now** view displays battery heater kW while parked or pre-conditioning as well as while driving.
- **Bundles [`IONIQ Tools v2.8.11`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.11)** in all `IONIQ-AIO-USB-*.zip` All-in-One packages:
  - Fixes **Auto-Heat on Ignition** on 11-bit CAN cars (IONIQ 5, EV6), adds **`Driver Only` (`Off` | `Solo`)** automatic solo-driver cabin climate mode, shows HV battery heater power while parked, protects `AppProjection`'s startup window in **Fast Boot**, and makes CAN Logger **`MARK`** buttons instant.

<details>
<summary>Technical details</summary>

- `build/iap2-bridge/climate_can.rs`, `build/iap2-bridge/patch_livi_vs.py`, `build/iap2-bridge/climate_cmd.rs`, `build/iap2-bridge/iap2vs.rs`, `docs/VEHICLE-STATE.md` (`#2`):
  - `climate_can.rs`: Preserves `d[1] & 0x07` (`DATC_AutoDisp` intensity `0=Off`, `1..=5=Low/Med/High/LO-Max`) and `d[4] & 0x10` (Front Defrost indicator) in `0x132` slot 20; decodes `2D` `auto` as `(1..=5).contains(&v)`, `maxDefrost` as `(d[4] & 0x10) != 0 || matches!(mode, 5 | 0x0A)`, `ventsAuto` as `(auto == Some(true) && !defrost) || matches!(mode, 0 | 8)`, and `2D` `maxAc` against `LO` (`16.0 °C`).
  - `patch_livi_vs.py`: Widens LIVI `fanLevel` characteristic range and `run_max_ac` target from `7` to `8`, and replaces `self.settle(&written, &mut Vec::new())` in `VehicleState::set_climate` with `self.switch_by_level(&written, &mut Vec::new())` so authoritative car CAN updates never trigger phone-side `follow_auto` / `keep_zones_synced` / `run_max_ac` side-effects that clobbered `autoClimateOn`, `fanAutoMode`, `zonesSynced`, and `maxACOn`.
  - `climate_cmd.rs`, `iap2vs.rs`: Disables the 3DHigh Classic-dock `ac -> true => AUTO (Siri)` heuristic when CarPlay Ultra (`Commands::set_ultra(true)`), `2D`, or `MAX A/C` is active; aligns `2D` `maxAc` to `16.0 °C` (`LO`) + `recirculation = true` + `ac = true` + `fanLevel = 8` (and restores `recirculation` on `maxAc -> false`); adds `SLIDER_SETTLE_2D = 350 ms` debounce (`Goal.asked`) on `2D` `0x034` temperature slider drags before stepping at `240 ms`; and caps `2D` `auto -> true` / `maxDefrost -> true` to single-shot (`max_tries = 1`, `1600 ms` confirm window).
- `vendor/aawireless.c` (`#42`):
  - Captures `CEngineMain*` alongside `CAAPCtrl*` via `_ZN6QTimerC1EP7QObject` + `QObject::parent()` fallback (`_ZNK7QObject6parentEv`), waits `1.8 s` after `CAAPCtrl` capture (`>= 3.5 s` process age, `>= 4.5 s` before WPP socket ready) on cold boots (`uptime < 75 s`) so `CEngineMain::sendLaunched()` clears `AppLauncher`'s 10.0 s `appLoadTimeoutSlot` timer before GAL starts, publishes `/run/iap2bt/aa.handover` during active WPP->TCP handovers, and invokes `QMetaObject::invokeMethod(CEngineMain, "goToPPScreen", Qt::QueuedConnection)` upon `ESTABLISHED (:5288)` (and `+1.8 s` settle) whenever `uptime >= 45 s` (opt-out `/run/iap2bt/aa.no_autofg`).
- `third_party/ioniq5-mods/iap2-bridge/src/ev.rs` (PR #59 by `@Kobe-Wulteputte`): Publishes live `battery_heater_w` from `can1` `0x0EC3_B001` to `/run/iap2bt/ev-heater-w`.
</details>

---

## v1.2.36 — 2026-12-25 — CarPlay Climate Write-Control for `2D` Vehicles (Elantra `CN7_PE` & Inster, `#2`) & Bundle [`IONIQ Tools v2.8.10`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.10)

- **Full CarPlay Climate write-control (`cmd-temp` / `cmd-all`) on `2D` Gen5W_L vehicles — Hyundai Elantra `CN7_PE` & Hyundai Inster (`#2`)** *(captured & verified on a 2024 EU Hyundai Elantra `CN7_PE` `260820` by `@Adrixop95`)*:
  - Previously, CarPlay climate on `2D` (`SecondeLow`) cars was read-only (live temperatures, fan speed, vents, A/C, AUTO, SYNC, recirculation, and seat status worked, while tapping controls in CarPlay snapped back to the car's current settings because `3DHigh` commands `0x49F..0x4A2` were safely refused on `2D` buses).
  - With **`cmd-temp`** (**Temp Only** in **IONIQ Control**) or **`cmd-all`** (**Full Control** in **IONIQ Control**), CarPlay's dock temperature steppers and Full CarPlay Ultra **Climate** app can now adjust your `2D` car's real climate system directly:
    - **Driver & Passenger target temperatures** (`±0.5 °C` stepping to any target, `LO`..`HI`, matching the stock `2D` climate screen where both slider drags and arrow taps step via `0x034`),
    - **Fan speed (`1–8`)**, **Climate ON / OFF**, **AUTO**, **A/C**, **SYNC**, **Vent direction** (face, face + feet, feet, feet + windshield), **MAX A/C**, **Recirculation**, **Front Defrost**, **Rear Window Defogger**, and **Front Heated / Ventilated Seats**.
  - Remains **off (read-only) by default** until you explicitly enable **Temp Only** (`cmd-temp`) or **Full Control** (`cmd-all`) in **IONIQ Control** or via a USB marker.
- **Bundles [`IONIQ Tools v2.8.10`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.10)** in all `IONIQ-AIO-USB-*.zip` All-in-One packages:
  - Fixes **Export CAN Captures & Logs to USB** showing a false `"Backend unreachable (HTTP 0)"` message or leaving a `0-byte` `can-*.txt` capture file on USB during multi-capture exports, flushes active CAN recordings immediately before export, and speeds up CAN capture privacy redaction by over **100×** (`< 0.1 s`).

<details>
<summary>Technical details</summary>

- `build/iap2-bridge/climate_cmd.rs`, `build/iap2-bridge/iap2vs.rs`, `docs/VEHICLE-STATE.md` (`#2`):
  - Cross-verified `@Adrixop95`'s live EU Elantra `CN7_PE` (`260820`) `SetCANMicomRecv` TX/RX capture against `AppHomeScreen` (`AppClimateModel::mmusSetUSMCANMicomRecv2D`, `setCanTempFrontDrDrag`/`UpDown`, `setCanFrontBlowerOff`, `setCanSeatHeatVentFrontDr`/`Ps`) and `AppVH` (`VH_SecondLowVehicleManager` `0x034`/`0x036`/`0x038`/`0x03D` bit tables):
    - `0x034`: `d0` temp step (`FD`/`FE` driver up/down, `F7`/`FB` passenger up/down), `d1` blower `0xF0 | (step + 1)` (`F2..F9`), climate OFF (`d1 = F0` + 20 ms `d4 = F7`), `d3` vent mode (`F1..F4`), `d4` AUTO (`FC`/`FD`) & recirculation (`CF`/`DF` + 300 ms `FF`), `d5` A/C (`FC`/`FD`) & front defrost (`DF` + 300 ms `FF`).
    - `0x036`: `d3` SYNC (`DF` off, `EF` on).
    - `0x038`: `d1` rear window defogger (`FC` off, `FD` on + 300 ms `FF`; `d0` and `d3` side-window bytes strictly rejected by `known()`).
    - `0x03D`: `[00, FF, FF, FF, FF, d5, FF, FF]` (`d5` low nibble `0xF0 | state` driver, high nibble `(state << 4) | 0x0F` passenger) + 120 ms `[00, C0, 30, 03, FF, FF, 00, 00]` neutral release.
  - Hides the `3DHigh`-only `0x4CA` Car Page steering-wheel switch when `Profile.is_2d` is true (`CN7_PE` / `Inster` use a physical latching steering-wheel heater button), and adds `cn7_pe_2d_climate_commands_match_firmware_and_live_capture` unit test covering every `2D` command, `known()` whitelist rejection, multi-notch temperature walk, and `OpSts=2` off-to-on recovery.
- `scripts/collect_logs.sh`, `tests/redact.sh`: Syncs the `ioniqApp v2.8.10` fast-path for pure spaced-hex `CAN / MCU` trace lines (preserving CAN-TP `0x6E7` / `0x49B` road-name redaction and `index()` secret checks).
</details>

---

## v1.2.35 — 2026-12-25 — Opt-In Automatic Battery Preconditioning for Google Maps Fast Chargers on Android Auto (`#58`, `#21`)

- **Automatic HV battery preconditioning on the way to a DC fast charger in Google Maps on Android Auto (`aa-precond-on`)** *(contributed & road-verified on a 2024 Hyundai IONIQ 6 `260820` driving to a 300 kW fast charger by `@Kobe-Wulteputte` in PR #58, addressing `#21`)*:
  - **What it does:** Normally, E-GMP cars (IONIQ 5, IONIQ 6, Kia EV6) only warm the high-voltage battery automatically when navigating with the built-in Hyundai/Kia navigation. With **`aa-precond-on`** enabled, `addioCable` watches your active Android Auto Google Maps route and automatically starts [`IONIQ Tools`](https://github.com/LocalPaperAI/ioniqApp)'s battery preconditioning when your **next stop** is a DC fast charger (**`50 kW` or higher**), battery charge is **`≥ 20%`**, and the coldest battery module is **`< 20 °C`**.
  - **Temperature-adaptive lead time (`10–45 minutes` before arrival):** Starts earlier for colder batteries (~`0.4 °C/min` warm-up rate toward `21 °C` — e.g. ~`38 min` out at `6 °C`, ~`16 min` out at `15 °C`, `10 min` out at `19 °C`), re-triggers once if a deep-winter drive needs longer than the car's 30-minute heater cycle, and automatically stops once the coldest battery module reaches **`21 °C`** or if you cancel/reroute away from the charger for more than 30 seconds.
  - **Works seamlessly with the IONIQ Tools Preconditioning button:** Uses the exact same **IONIQ Tools** preconditioning service (`/rw_data/ioniqapp/bin/ioniq-precond.sh`), so the split-screen / status-bar Preconditioning button lights up, shows the on-screen toast, and remains in full manual control (if you turn preconditioning off with the button, `addioCable` will not turn it back on for that stop; if you started it manually, `addioCable` leaves it alone).
  - **Opt-in by default (`aa-precond-on` / `aa-precond-off`):** Off by default. To enable it on an **IONIQ-AIO** / **IONIQ Tools** install, place an empty file named **`aa-precond-on`** on a USB stick and plug it in once (takes effect live without a reboot; **`aa-precond-off`** turns it back off).
- **Fixes Google Maps charging-station power decoding in Android Auto navigation metadata (`#58`):**
  - Previously, field `2` of Android Auto's `ChargingStationDetails` protobuf was misread as a connector count instead of rated station power in Watts (logging a `300 kW` charger as `max_power_kw=-1`). `iap2bt` now decodes rated charger power (`W → kW`) and per-stop arrival time (`destination_distances[0]`) accurately for the upcoming stop.

<details>
<summary>Technical details</summary>

- `third_party/ioniq5-mods/iap2-bridge/src/precond.rs`, `src/ev.rs`, `src/main.rs` (PR #58):
  - New state machine `Precond` (`Idle` / `On { since, again }` / `Done`) polled every 5 s (`25 × 200 ms` `hud_tick`) with `hud.next_charger()` and `ev::battery_now()` (`(soc_pct, battery_temp_c)`).
  - Gated by `/rw_data/om/aa-precond` + executable `/rw_data/ioniqapp/bin/ioniq-precond.sh` presence, `kw >= 50`, `soc >= 20.0%`, `temp_c < 20.0 °C`, and `secs <= lead_secs(temp_c)` (`((21.0 - temp_c) * 2.5 + 1.0).clamp(10.0, 45.0) * 60.0`), verifying `/run/ioniqapp/precond.pid` against `/proc/<pid>/cmdline` (`ioniq-precond`) to match `ioniq-precond.sh`'s `is_running()` check and ignore stale PID files.
- `third_party/ioniq5-mods/iap2-bridge/src/hud.rs` (PR #58):
  - Decodes `ChargingStationDetails` field `2` as Watts (`v / 1000` kW, `> 0`) on the first destination (`stops == 1`), records `aa_next_stop_s` from `destination_distances.first().time_to_arrival_seconds`, clears `aa_next_stop_s` whenever the first stop (`aa_next_stop`) changes or `charging_station` clears so stale ETAs cannot carry across route changes before `N7` arrives, and exposes `Hud::next_charger()`.
- `usb-control/payload.sh`, `templates/iap2_bridge.sh.in`, `install.sh`, `README.md`, `usb-control/README.md` (PR #58):
  - Live `aa-precond-on` / `aa-precond-off` USB stick markers (`/rw_data/om/aa-precond` with `open_smack`, cleaned up on `uninstall`).
</details>

---

## v1.2.34 — 2026-12-25 — Accurate Apple Maps EV Arrival Battery % (`#57`) & Multi-Recycle Kia EV6 FastBoot Startup Tolerance (`#56`)

- **Fixes Apple Maps predicting an arrival battery percentage 1–2% higher than the car's actual current battery level (`#57`)** *(diagnosed from Kia EV6 `260820` drive logs and cluster/CarPlay comparison photo by `@sjepper`)*:
  - **What happened:** Near the end of a trip (1.1 km remaining with the instrument cluster and CarPlay Ultra Vehicle app both at **57%**), Apple Maps predicted **59% on arrival** — 2 percentage points higher than the car's actual battery charge.
  - **Why it happened:** While the CarPlay Ultra Vehicle app reads the cluster battery percentage directly (`vehicleStateProtocol`), Apple Maps EV routing calculates arrival percentage from Watt-hours (`0xA101`). Two mismatches compounded on short and medium drives:
    1. The 21-point `[0%, 5%, ..., 100%]` SoC-to-energy lookup table (`energy_w_per_h` in the charging contract) still carried non-linear Porsche Taycan curve offsets (~1.3% lower Wh per % around 50–70% SoC) while addioCable reported linear `batteryWh = SoC × capacity`, inflating every Apple Maps arrival estimate by ~1.3–1.5% even with 0 km left.
    2. Continuous `2 Wh` BMS energy updates against `0.5%` stepped Display SoC caused the auto-learned usable pack capacity to bounce back and forth across `500 Wh` rounding boundaries mid-drive (`70,000 ↔ 69,500 Wh` 14 times in 12 minutes), intermittently jumping `batteryWh` *upwards* by `+285 Wh` while driving.
  - **What changed:**
    - Aligned `energy_w_per_h` to exact linear `0%..100%` `5%` energy steps matching `batteryWh` and `vehicle_energy_axis_wh`, so `57%` with `1.1 km` remaining now predicts **`57%`** (`56.7%`) instead of `59%`.
    - Stabilized auto-learned usable battery capacity (`stable_capacity_wh`) by sampling only on `0.5%` Display SoC step transitions with a `±750 Wh` hysteresis deadband, eliminating mid-drive `batteryMaxWh` chatter and upward `batteryWh` jumps.
    - Added live ambient temperature (`outsideTemperature` in `0xA101`) and temperature/HVAC-compensated auxiliary power (`vehicle_auxiliary_power_w`, e.g. `600 W` at `12 °C`, `1,200 W` at `0 °C`, or live measured HVAC + 12 V watts on IONIQ 5/6) to CarPlay's consumption model for realistic cold-weather predictions.
- **Prevents Kia EV6 units with FastBoot enabled from falsely tripping the 2-boot stock fallback (`#56`)** *(diagnosed from a 3-boot Kia EV6 `260820` + FastBoot archive by `@sjepper`)*:
  - **What happened:** On Kia EV6 (`260128` and `260820`) with **FastBoot** enabled, `ApplicationManager` routinely recycles `AppProjection` with `SIGTERM` up to **3 times ~10.5 seconds apart** (`~28 s`, `~38 s`, `~49 s` uptime) while the Home screen finishes initializing, before the 4th `AppProjection` instance stabilizes and runs wireless CarPlay cleanly for the entire drive.
  - Because `boot_check()` previously exited on the first recycle (and `v1.2.33` handled a single recycle), a multi-stage recycle sequence could still leave `boot.trial` (and `hudshim.trial`) incremented — causing the 3rd boot to skip loading the audio and cluster-TBT shims (*"the last 2 boots did not come up - starting stock this time"*), even though wireless CarPlay had worked throughout the previous two drives.
  - **Three-layer fix:**
    1. **Multi-recycle `boot_check()`:** Follows `AppProjection` across up to **4 consecutive `SIGTERM` recycles** during startup until the active `AppProjection` process with `libcpaac.so` stays alive across a full 5-second settle check.
    2. **Independent `hudshim.trial` reset:** `om-hudshim-early` now resets `hudshim.trial` to `0` immediately (~5.6 seconds into boot) as soon as `micommanager_userspace` maps `libhudshim.so`, so cluster/HUD Turn-by-Turn filtering can never be disabled by a later `AppProjection` timing check.
    3. **Runtime self-healing (`flight_watch.sh`):** Once `AppProjection` + `libcpaac.so` and `iap2bt` are confirmed stable after startup, any non-zero `boot.trial` / `hudshim.trial` counter is automatically cleared to `0` once — guaranteeing that a working wireless session can never leave a stale failure count behind.

<details>
<summary>Technical details</summary>

- `third_party/ioniq5-mods/iap2-bridge/src/ev.rs`, `src/main.rs` (`#57`):
  - Replaced the inherited non-linear `BASE_ENERGY_W_PER_H` array in `CHARGING` and `charging_axes()` with exact linear `5%` breakpoints `(b_wh * i + 10) / 20` (`i = 0..=20`, `last = battery_wh`), matching `effective_energy_wh()` (`cap_wh * e3 / 100_000`) and `BASE_ENERGY_AXIS_WH` (`50% = 38,700`, `80% = 61,920`, `90% = 69,660`, `100% = 77,400`).
  - Updated `EvTelemetry::refresh_learned_capacity()` to re-sample `bms_energy_wh * 100 / soc_pct` only on initial fix or `0.5%` `soc_pct` step transitions (`1/8` EMA) and added `stable_capacity_wh` with a `750 Wh` hysteresis deadband around `500 Wh` buckets so intra-step `0x25C` drain never oscillates `batteryMaxWh` (`70,000 <-> 69,500 Wh`) or steps `batteryWh` upwards while discharging.
  - Populated `outsideTemperature` (`0xA101` param `4`, rounded `°C`) in `status_value()`, added `carplay_aux_power_w()` + `consumption_model_json()` (`100 W`-quantised live `aux_w + battery_heater_w` or `aux_curve_w(outside_temp_c)` in `0xA101` param `27`), and refreshed `EvChannel`'s 10 s heartbeat frames via `with_models_for(&self.models, prev)`.
  - Added unit test `ev6_issue57_linear_energy_w_per_h_stabilized_capacity_and_ambient_aux_power` replaying the `59.0% -> 57.5%` EV6 drive trace.
- `templates/iap2_bridge.sh.in`, `scripts/flight_watch.sh`, `tests/boot-recycle.sh` (`#56`):
  - Replaced `boot_check()`'s single post-settle retry with a bounded 4-recycle loop (`while [ -n "$ok_a" ] && [ "$_recycles" -lt 4 ]`, 5 s settle check + up to 15 s `shim_pid` wait per `SIGTERM` recycle, preserving fail-closed rollback on genuine `>= 4` crash loops), and reset `$OM/iap2/hudshim.trial` to `0` directly inside `hudshim_wait()`.
  - Added `vbtd-63` to `flight_watch.sh` `pidof` checks, a one-shot (`trial_healed=1`) `BOOT_TRIAL_RESET` check once `ticks >= 3` when `AppProjection` maps `libcpaac.so` alongside a live `iap2bt`, and `tests/boot-recycle.sh` regression tests.
</details>

---

## v1.2.33 — 2026-12-25 — Keep Built-In Wi-Fi Outbound Packet Bundling Disabled After SoftAP Startup (`#34`), Share Warmest IONIQ 6 Battery Temperature (`#55`), and Bundle [`IONIQ Tools v2.8.9`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.9)

- **Fixes outbound Wi-Fi packet bundling turning back ON after hotspot startup & eliminates false boot-failure counts on Kia EV6 (`#34`)** *(diagnosed from a `v1.2.27` Kia EV6 `260128` + iPhone 15 Pro / iOS 27.3 bug report by `@Fikatje`)*:
  - **What `v1.2.27`'s logs revealed:** In `v1.2.27`, narrowing the European 5 GHz hotspot to **40 MHz (`chanspec 149l`)** and holding Bluetooth auto-scan paused both worked as expected — yet the built-in Broadcom `CYW88359` Wi-Fi chip still suffered 2.5–3.8 second freezes every few minutes (`margin -1964 ms` and `-3084 ms`). The boot log caught why: `v1.2.27` turned outbound car-to-phone packet bundling off (`ampdu_txaggr 0` → `tid:0..7 status:0`) before starting `wpa_supplicant`, **but `wpa_supplicant`'s hotspot bring-up reinitialized the virtual AP interface and flipped outbound bundling right back ON (`tid:0..7 status:1`)**, and the post-startup `ampdu_txaggr 0` command was ignored because Broadcom's per-BSS setting cannot be changed once the hotspot is live.
  - **Fix (outbound car-to-phone bundling stays OFF across hotspot startup):** We now disable chip-global outbound TX aggregation (`ampdu_tx 0`) while the radio is down **and** assert `ampdu_manual_mode 1` both before and live after `wpa_supplicant` brings the hotspot up — stopping the `CYW88359` firmware from ever opening outbound car-to-phone TX Block-Ack sessions (the exact state machine that stalled for 2.5–3.8 s in `dmesg`) while keeping inbound phone-to-car RX aggregation (`ampdu_rx 1`) 100 % enabled for smooth 60 fps CarPlay video and lossless audio.
  - **Fix for EV6 startup recycling (`boot.trial`):** On the Kia EV6, `ApplicationManager` routinely recycles `AppProjection` once around ~38 seconds uptime when the Home screen finishes loading. If that happened during `boot_check()`'s 5-second settle check, the bridge falsely logged *"did NOT fully come up (boot 1 without)"* even though the newly respawned `AppProjection` loaded the audio shim cleanly a moment later. `boot_check()` now waits up to 15 seconds for the respawned `AppProjection` instance so wireless startup never trips the 2-boot safety fallback unnecessarily.
- **Shares both the coldest and warmest HV battery temperatures on the Hyundai IONIQ 6 (`18 / 25 °C`)** *(contributed & motorway-verified on Hyundai IONIQ 6 by `@Kobe-Wulteputte` in PR #55, paired with [`IONIQ Tools v2.8.9`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.9) PR #21)*:
  - During highway driving, DC fast charging, or winter battery pre-conditioning, one module of the HV pack warms up faster than the rest. `iap2bt` now reads the warmest battery-pack temperature from `can1` (`0x0BC2FA02` byte 3, which is omitted from the head unit's `can0` trace) and shares it live with the **IONIQ Tools** Split-Screen EV Dashboard (**Battery temp: `18 / 25 °C`**).
- **Bundles [`IONIQ Tools v2.8.9`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.9)** in all `IONIQ-AIO-USB-*.zip` All-in-One packages:
  - Displays **`coldest / warmest °C`** in the Split-Screen EV Dashboard's **Battery temp** tile whenever there is a temperature spread across the pack.

<details>
<summary>Technical details</summary>

- `templates/iap2_bridge.sh.in` (`#34`): Disassembly of Gen5W_L `bcmdhd.ko` (`wl_cfg80211_bcn_bringup_ap` at `0x3e197`: `WLC_DOWN` → `apsta 0` → `WLC_SET_AP 1` → `WLC_UP`) and `/usr/sbin/wl` (`wl_ampdu_txrxaggr` at `0xe8a43` and `.data.rel.ro` `wlu_iovars[]`) confirmed that `START_AP` reinitializes `bsscfg[0]` (resetting per-BSS `ampdu_txaggr` to `AUTO tid:0..7 status:1`) and rejects `ampdu_txaggr 0` while `UP` (`IOVF_BSS_SET_DOWN`), causing `4359b1` `9.40.112.10` (`rtecdc.bin`) to keep opening outbound TX BA initiator sessions and hitting `wlc_ampdu_dotxstatus: bail: bad ini or ba_state (-1)` (`fmt=35a4` `0x001d6ffc`) → `wlc_ampdu_cleanup_tid_ini` DELBA `0x27` (`fmt=0d40` `0x000bb83b`) even on 40 MHz HT40 (`chanspec 149l`). `apply_wl_ap_pre()` now sets chip-global `ampdu_tx 0`, `ampdu_rx 1`, `ampdu_manual_mode 1`, and `ampdu_txaggr 0` while `wlan0` is `DOWN`, `chanim_apply()` re-asserts live-settable `ampdu_manual_mode 1` (`IOVT_BOOL`, no `IOVF_SET_DOWN`) after `START_AP` (plus optional `ampdu_tid_off` per-TID `ampdu_tid 0..7 0` override) and logs live `ampdu_tx`/`ampdu_rx`/`manual_mode`/`txaggr` readbacks, and `boot_check()` re-polls `shim_pid` for up to 15 s (`30 × 0.5 s`) + 2 s settle if `ApplicationManager` recycles `AppProjection` with `SIGTERM` during boot.
- `third_party/ioniq5-mods/iap2-bridge/src/ev.rs` (PR #55): Parses signed `data[3] as i8` (`-40..=85`) on 29-bit `0x0BC2_FA02` when `data[7] > 0`, `data[7] <= 200`, and `data[..2] != [0, 0]` (checksum non-zero, skipping stripped `can0` copies and unpopulated startup frames) into `EvTelemetry::battery_temp_max_c`, publishes `/run/iap2bt/ev-temp-max` atomically via `write_soc_atomic`, clears/removes it on `forget_live_climate()` (`BUS_QUIET`), and adds unit test `real_ioniq6_warmest_battery_part`.
</details>

---

## v1.2.32 — 2026-12-25 — Bundle [`IONIQ Tools v2.8.8`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.8) (Auto-Heated Seats & Steering Wheel on Ignition)

- **Bundles [`IONIQ Tools v2.8.8`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.8)** in all `IONIQ-AIO-USB-*.zip` All-in-One packages *(`ioniqApp#20`, requested by `@blfarkas` on 2021 Hyundai IONIQ 5 `260128`)*:
  - **Auto-Heated Seats & Steering Wheel on Ignition**: adds **Auto-Heat on Ignition** under **IONIQ Control → Vehicle & Controls** to automatically warm your heated seats (**Low / Med / High**) and heated steering wheel once per cold startup based on the car's live outside temperature.
  - **Smart door-based passenger detection & custom temperature thresholds**: includes 1-tap presets (**`Off`** | **`Driver + Wheel`** | **`All Doors`**), per-zone controls (**Driver**, **Steering Wheel**, **Passenger**, **Rear Left**, **Rear Right** with **`Off` | `Door` | `Always`**), **`−` / `+` °C** threshold steppers (**Low `< 10 °C`**, **Med `< 5 °C`**, **High `< 0 °C`**, **Wheel `< 10 °C`**), and a live **`Test`** button — while never overriding heaters already turned on by Bluelink Remote Climate or by hand.
  - Translated across all 6 languages (**English**, **Deutsch**, **Français**, **Italiano**, **Svenska**, **Türkçe**).

<details>
<summary>Technical details</summary>

- `IONIQ-AIO-USB-*.zip` (`ioniqApp` `v2.8.8` `backend/ioniq-autoheat.c`, `backend/ioniq-autoheat.sh`, `backend/ioniqappd.c`, `backend/ioniqapp-ctl.sh`, `ui/IoniqControlApp.qml`): Event-driven Silvermont-clean static C daemon (`/run/ioniqapp/CANService`) watching `com.lge.car.micom.tmu` `NotifyTMUPowerConditionEvent` (`0x8340` `IGN`) + `NotifyTMUBCANCARIFEvent` (`0x834B` per-door open/lock bits with lock-reset, 90 s exit cooldown, 10 min pre-ignition expiry, and 60 s post-ignition passenger boarding window) and Session D-Bus `ign_status`. At `IGN ON + 5 s`, primes `SetDATCInitialRequest` + `SetUSMInitialRequest`, reads SocketCAN `0x31C`/`0x0C431A02` (`0.5 °C`) & `0x226`/`0x08822501` outside temp, 4-seat SHVU `0x496`/`0x475`/`0x438`/`0x453` options & live states (`state == 2` Off, 2-step vs 3-step heat aware), and `0x418` steering-wheel heat (`(d[1] & 0x04) == 0`), refuses `2D` platforms, and pulses `AppHomeScreen`'s exact 3DHigh `SetCANMicomRecv` `0x04A2` (120 ms neutral) and `0x04CA` (300 ms release) frames once per startup.
</details>

---

## v1.2.31 — 2026-12-25 — Live Climate & Battery-Heater Power for Google Maps EV Routing and Steady AC Charging Status on Hyundai IONIQ 6

- **More accurate Google Maps EV arrival-charge predictions on the Hyundai IONIQ 6** *(contributed & verified against 4 IONIQ 6 CAN captures by `@Kobe-Wulteputte` in PR #54)*:
  - Previously, EV routing on the IONIQ 6 estimated cabin climate and 12 V power use from an outside-temperature curve, and battery temperature only updated when the state of charge moved by 0.5 %.
  - `iap2bt` now reads the IONIQ 6's live 29-bit CAN measurements for **cabin climate power** (`400–1,000 W` combined with **12 V converter power**), **battery pre-conditioning heater power** (`5.3–5.5 kW`), **0.5 °C outside temperature**, and **2-second battery temperature**, giving Google Maps live measured auxiliary and battery-heater consumption right from the start of a drive.
- **Fixes AC charging status flickering on and off on the Hyundai IONIQ 6** *(contributed & verified against a 5.5-minute AC charging capture by `@Kobe-Wulteputte` in PR #53)*:
  - During AC charging on the IONIQ 6, one battery-management frame (`0x0C832001`) reported AC charging on a separate byte (`data[6]` bit 0) while leaving `data[4]` at `0`, causing the charging state to flip between *"charging"* and *"not charging"* ~10 times per second (`3,360` times over a 5.5-minute AC session).
  - The charging status now stays steady at **"charging" (AC)** from plug-in start to charge stop without flickering or briefly reporting DC at the start of the next AC session.

<details>
<summary>Technical details</summary>

- `third_party/ioniq5-mods/iap2-bridge/src/ev.rs` (PR #54): Extended `AuxPower::apply_can_frame()`, `EvTelemetry::apply_can_frame()`, and `open_can_socket()` (`!is_2d`) with the IONIQ 6 29-bit equivalents of the IONIQ 5 power & temperature frames: `0x0240_9002` (`0x092` climate power in 20 W steps), `0x0942_5502` (`0x257` 12 V DC/DC converter power in 10 W steps), `0x0942_5A03` (`0x25D` battery heater power in 100 W steps, matching the frame's 0.1 kWh counter within 2 %), `0x0C43_1A02` (`0x31C` outside temperature in 0.5 °C steps), and `0x0541_5002` (`data[0]` minimum battery temperature every ~2 s on `can1` with `data[6..8] != [0, 0]` `can0` filtering, 2 °C step hysteresis, and `battery_temp()` near-zero `0 °C` guard).
- `third_party/ioniq5-mods/iap2-bridge/src/ev.rs` (PR #53): Updated `0x0C83_2001` active-charge check to `(data[4] & 0x04) != 0 || (data[6] & 0x01) != 0`, added `EvTelemetry::bms_idle()` (`self.has_bms_200ms && self.charging == Some(false)`) to gate `0x0EC3_B501`, `0x0EC3_B502`, `0x0C83_2501` (`ac == 1`), and `0x0942_5A02` (`dc == 1`) during the 3 s pre-charge / 0.5 s post-charge OBC overlap, and cleared `has_obc_status` when `!bms_chg`.
</details>

---

## v1.2.30 — 2026-12-25 — Stronger Privacy Protection in Shared Logs & `flight-box` Snapshots, Plus [`IONIQ Tools v2.8.7`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.7)

- **Keeps CarPlay Wi-Fi passwords, phone names, and song titles out of shared diagnostic logs and `flight-box` snapshots** *(contributed by `@Kobe-Wulteputte` in PR #52)*:
  - **No packet payloads in bridge logs:** Previously, `iap2bt` logged the first 48 bytes of each iAP2 packet as hex, which included the start of the `0x5703` Wi-Fi credential message (the CarPlay Wi-Fi name and start of the CarPlay Wi-Fi password), and `iap2_bridge.sh` logged a 2-character password prefix (`'Ma...'`). `iap2bt` now logs only the 15-byte iAP2 packet header and message ID (`ff5a...5703..`) — never packet contents — and `iap2_bridge.sh` logs only the password length.
  - **Hex password scrubbing & raw dump trimming in `collect_logs.sh`:** For logs recorded on older releases, the log collector now removes known CarPlay passwords in hex as well as plain text, trims raw `TX len=`, `RX ch=`, `iap2sock`, and `bplist-hex` dumps down to the message ID (`<HEX-REDACTED>`), and recognizes additional Hyundai/Kia VIN prefixes (`KM8`, `KND`, `U5Y`, `U6Y`, `NLH`, `NLJ`, `3KP`, `7YA`, `LBE`, `Z94`, and more).
  - **Full privacy filtering for `flight-box`:** Every text log, config inventory file, and live `FLIGHT-LIVE.log` written by `flight-box` now passes through the exact same privacy filter as `addioCable-bugreport.txt` (skipping binary packet captures such as `*snoop*` / `*.pcap*`, and refusing to write unredacted snapshots if `collect_logs.sh` is missing).
- **Bundles [`IONIQ Tools v2.8.7`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.7)** in all `IONIQ-AIO-USB-*.zip` All-in-One packages *(`ioniqApp#19`, contributed by `@Kobe-Wulteputte`)*:
  - Applies the same hex password & raw dump redaction to `ioniqApp-bugreport.txt` and hides saved and connected home/hotspot Wi-Fi network names (`<SSID-REDACTED>`).

<details>
<summary>Technical details</summary>

- `third_party/ioniq5-mods/iap2-bridge/src/main.rs` & `templates/iap2_bridge.sh.in`: Added `packet_head()` (caps `0xFF 0x5A` / `0xFF 0x55` frames at 15 bytes = 9-byte link header + 6-byte control header through the 2-byte `msg_id`, returning `""` for mid-packet reads) and removed the 2-char `cut -c1-2` PSK preview from `ap_creds()`.
- `scripts/collect_logs.sh`, `scripts/flight_collect.sh`, `scripts/flight_watch.sh`, `tests/redact.sh`, `.github/workflows/release.yml`: Discovers `boot.conf` / `boot-ap.conf` PSKs via portable POSIX BRE `sed` rules, encodes secrets in lower/upper hex (`to_hex`), truncates raw iAP2 / `iap2sock` / `bplist-hex` dumps via `mask_hex_dump()`, fixes `mask_nav` bracketed-field regexes (`"\\[[^]]+\\]"`) for Gen5W_L `BusyBox v1.23.2` `awk` (`regcomp` POSIX ERE), pipes all `flight_collect.sh` outputs and `FLIGHT-LIVE.log` through `collect_logs.sh --redact-stdin`, and adds `tests/redact.sh` to CI (verified against Gen5W_L `BusyBox v1.23.2` `awk`, `gawk --posix`, `mawk`, and BSD `awk`).
</details>

---

## v1.2.29 — 2026-12-25 — Bundle [`IONIQ Tools v2.8.6`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.6) (Remote Climate Duration Auto-Extend: `1x` | `2x` | `3x` Cycles)

- **Bundles [`IONIQ Tools v2.8.6`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.6)** in all `IONIQ-AIO-USB-*.zip` All-in-One packages *(`#51`, requested & captured on 2023 Hyundai IONIQ 6 `260820` by `@rsingh1987`)*:
  - **Extend Bluelink / Kia Connect Remote Climate beyond a single 10–15 minute cycle (`1x` | `2x` | `3x`)**: adds a new **Remote Climate: Duration** selector in **IONIQ Control → Vehicle & Controls** so you can keep cabin heating, defrost, or A/C (plus **Remote Climate: Front Seats**, if enabled) running for **2 cycles (~20–30 min)** or **3 cycles (~30–45 min)** after starting Remote Climate once in Bluelink.
  - **Automatic safety stops**: only starts an extra cycle while the car stays **parked and locked** with HV battery **≥ 20%**, and immediately stops if you **cancel climate in Bluelink**, **open any door, trunk, or hood**, or **turn the car ON (`ACC` / `IGN` / `READY`)**.
  - Translated across all 6 languages (**English**, **Deutsch**, **Français**, **Italiano**, **Svenska**, **Türkçe**).

<details>
<summary>Technical details</summary>

- `IONIQ-AIO-USB-*.zip` (`ioniqApp` `v2.8.6` `backend/ioniq-rclimate.sh`, `backend/ioniqappd.c`, `backend/ioniqapp-ctl.sh`, `ui/IoniqControlApp.qml`): Captures `TmsRemoteApp`'s Cycle-1 non-zero `TMU11` C-CAN `0x039B` (`0x0596` on 2GEN) start & hold frames verbatim from DLT and replays `TmsRemoteApp`'s Micom D-Bus wakeup + hold sequence (`SetTMUServiceControl`, `SetTMUOBCWakeUp`, `SetCANFixedMicomRecv` `0x04F1` `12`, `SetCCANMicomRecv`) 3 s after natural `IGN3: 1 -> 0` expiry (`>= 120 s` cycle duration, `Open[0000]`, `Unlock[0000]`, `ACC[0]`, `IGN[0]`, `EvRdy[0]`, `SoC >= 20%`), with immediate `0x039B` `d6=0x04` -> `00..00` cancel + `0x4A2` neutral teardown on `/evc/startFATC/stop`, door/trunk/hood open, `ACC`/`IGN`/`READY`, VCU `IGN3` refusal, or 16-minute per-cycle deadline.
</details>

---

## v1.2.28 — 2026-12-24 — Bundle [`IONIQ Tools v2.8.5`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.5) (Fix Split-Screen EV Dashboard Not Loading Since `v2.8.3`)

- **Bundles [`IONIQ Tools v2.8.5`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.5)** in all `IONIQ-AIO-USB-*.zip` All-in-One packages *(`ioniqApp#18`, diagnosed & reported by `@MMMZZZZ` on 2021 Hyundai IONIQ 5 `260820`)*:
  - **Fixes the Split-Screen EV Dashboard staying black on `Energy` or stuck on Hyundai's loading spinner on `Compass`, `Clock`, and `EV`** since `v2.8.3` (`v1.2.26` / `v1.2.27` AIO bundles) by replacing the 9 remaining `QHMI_PHEVText` references with self-contained Qt Quick `Text` labels using `AssistantWindow`'s universal brand font (`AW_FONT_R_NORMAL` / `HKMC_FONT_R`).
  - **Fixes live power & full-height vertical centering on `Compass`, `Clock`, and `EV`** by guarding both remaining `ElectricityUseWidgetModelAW` lookups when `ElectricityUseWidgetModelAW` is absent on non-**Energy** cards and falling back cleanly to the live CAN values.

<details>
<summary>Technical details</summary>

- `IONIQ-AIO-USB-*.zip` (`ioniqApp` `v2.8.5` `ui/IoniqSplitPanel.qml`): Replaced all 9 `QHMI_PHEVText` instances (`fontSize:`) with plain `Text` (`font.family: root.fontR; font.pixelSize:`), guarded `ElectricityUseWidgetModelAW` in `tick()` and `fullSize` / `area.y`, added strict numeric guard in `kw(v, w)` + immediate `root.tick()` on `read()`, and live-verified rendering and polling on the Gen5W_L VM across `Compass` and `Clock`.
</details>

---

## v1.2.27 — 2026-12-24 — Eliminate Remaining 3–4s `CYW88359` Wi-Fi Freezes (TX-Only A-MPDU Off, Full RX A-MPDU Kept), Instant First-Boot CarPlay Opening & [`IONIQ Tools v2.8.4`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.4)

- **Eliminates remaining 3–4 second Wireless CarPlay audio & screen freezes on built-in Broadcom `CYW88359` Wi-Fi radios** *(`#34`, reported with follow-up `v1.2.24` log by `@Fikatje` on 2021 Kia EV6 `260128` + iPhone 15 Pro / iOS 27.3)*:
  - Follow-up kernel logs on `v1.2.24` showed that even with the smaller 8-frame burst window, the Broadcom `CYW88359` chip's **outgoing (`Car → Phone` TX)** frame-bundling engine (`wlc_ampdu_tx`) still periodically deadlocked its Block-Ack state (`wlc_ampdu_dotxstatus: bail: bad ini or ba_state (-1)`), freezing CarPlay for ~3.9 seconds until the chip's watchdog reset the queue.
  - Because `Phone → Car` (**RX**) carries 99%+ of Wireless CarPlay & Android Auto traffic (10–20 Mbps 60 fps H.264 video, 48 kHz lossless audio, Siri/navigation audio, and album art), while `Car → Phone` (**TX**) is tiny (< 150 kbps of touch taps, audio clock sync, TCP acknowledgements, and call microphone audio), `addioCable` now turns **off outgoing (`TX`) frame bundling (`wl ampdu_txaggr 0`)** while keeping **incoming (`RX`) frame bundling at full 5 GHz speed (`wl ampdu_rxaggr 1`)**.
  - Sending `Car → Phone` packets individually prevents the `CYW88359` chip from ever opening the buggy outgoing Block-Ack sessions and delivers touch & audio-clock packets immediately with zero bundling delay.
- **Keeps classic Bluetooth phonebook/message sync paused throughout Wireless CarPlay & Android Auto** *(`#34`)*:
  - If the head unit's `BluetoothHMI` app restarted or refreshed in the background after CarPlay had already connected, it silently re-enabled Bluetooth auto-connect (`setAutoConnectable(true)`) and dialed classic Bluetooth `HFP` + `PBAP` phonebook + `MAP` messages over the shared Wi-Fi/Bluetooth antenna mid-drive.
  - `iap2bt` now checks `vbtd`'s `AutoConnectable` state every 5 seconds during active wireless projection and immediately re-locks it (`setAutoConnectableAttribute(false)` + `StartAutoConnect(0)`) if `BluetoothHMI` ever flips it back on.
- **Bundles [`IONIQ Tools v2.8.4`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.4)** in all `IONIQ-AIO-USB-*.zip` All-in-One packages *(`#34`, `ioniqApp#17`)*:
  - **Fixes a 5–10 second delay opening CarPlay right after starting the car when Fast Boot is ON**: prevents `Fast Boot` from starving background head-unit apps past `ApplicationManager`'s 10-second watchdog (which previously caused background app restarts that delayed CarPlay's screen switch and restarted `BluetoothHMI` ~70 s after boot).
  - **Richer CAN & battery pre-conditioning diagnostics** in `IONIQ-Tools-USB-Collect-Logs` (`ioniqApp#17`, `@sarukeevy`).

<details>
<summary>Technical details</summary>

- `templates/iap2_bridge.sh.in` (`ampdu_txaggr_off_wanted`, `apply_wl_ap_pre`, `chanim_apply`), `usb-control/payload.sh`, `scripts/collect_logs.sh`: Verified via disassembly of Gen5W_L `/usr/sbin/wl` (`wl_ampdu_aggr` at `0x0e8a43`) that `wl -i wlan0 ampdu_txaggr 0` (`ampdu_aggr` `{ conf_TID_bmap=0x00ff, enab_TID_bmap=0x0000 }`) disables SoftAP TX A-MPDU initiator (`ADDBA` TX / `wlc_ampdu_cleanup_tid_ini`) across `TID 0..7` independently of RX responder aggregation (`wl -i wlan0 ampdu_rxaggr 1`). Applied both pre-SoftAP and post-SoftAP (surviving `dhd_open -> dhd_preinit_ioctls`), logged `txaggr`/`rxaggr` in `iap2-bridge-boot.log` and `collect_logs.sh`, and added `ampdu-txaggr-on` / `ampdu-txaggr-off` USB A/B markers.
- `third_party/ioniq5-mods/iap2-bridge/src/main.rs`: Added `vbtd_autoconnect_needs_reenforce()` and `ensure_vbtd_autoconnect_paused()` polled every 5 s (`25 * 200 ms` on `hud_tick`) while `tun.is_some() || aa_was_active` across all wireless modes (`CarPlay`, `AndroidAuto`, `Both`) so `UiFlowGap.qml:4486` (`BluetoothManagerQML.setAutoConnectable(true)`) or a restarted `BluetoothHMI` cannot re-enable Classic BT `StartAutoConnect` / `PBAP` / `MAP` paging mid-projection.
</details>

---

## v1.2.26 — 2026-12-24 — `260820` Kia EV6 USB Wi-Fi (`vbtd-63`) Support, Right-Hand-Drive Motorway Exit TBT Fix & [`IONIQ Tools v2.8.3`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.3)

- **Supports non-Wi-Fi Kia EV6 units running `260820` firmware (`vbtd-63` `8de06ef7…`) with a USB Wi-Fi adapter** *(`#49`, reported with preflight log by `@mad-it` on Kia EV6 MY24 `260820`)*:
  - Previously, the USB Wi-Fi fallback only knew the `260128` build of the EV6's `vbtd-63` Bluetooth service (`c56b68fd…`), so `260820` EV6 cars refused installation during the preflight check without modifying anything.
  - `iap2bt` now includes a self-verifying on-car ELF64 `.dynsym` patcher (`iap2bt patch-vbtd`) that checks every required function symbol, size, prologue, and call site directly inside the car's stock `260820` `vbtd-63` binary during preflight and builds the patched Bluetooth service right on the head unit — no proprietary firmware files ever need to leave your car.
- **Fixes motorway exit & highway junction Turn-by-Turn arrows pointing to the right instead of the left in right-hand-drive (left-hand traffic) countries** *(`#50`, reported with photos by `@sarukeevy` on 2025 Hyundai Inster in Ireland)*:
  - For standard motorway exits (like `"Exit 4 — N52 to Mullingar"`), Apple Maps sends a generic `RampOff` maneuver with `driving_side = Left` rather than an explicit `RampOffLeft` code. Previously, generic `RampOff` was grouped with `RampOffRight`, drawing a right-hand exit arrow on the dashboard instead of a left-hand exit arrow in UK, Ireland, Australia, New Zealand, Japan, and other left-hand-traffic regions.
  - Generic motorway exits (`RampOff`) and highway interchanges (`ChangeHighway`) now follow the maneuver's signed `exit_angle` first and `driving_side` (including a route-level left-hand-traffic fallback) when no angle is given, showing the proper left-side exit icon (`0xAE` / `0x24`) on left-hand-traffic roads while keeping right-side exits (`0xAD` / `0x0C`) on right-hand-traffic roads.
- **Bundles [`IONIQ Tools v2.8.3`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.3)** in all `IONIQ-AIO-USB-*.zip` All-in-One packages *(`ioniqApp#16`, reported by `@formalistanbul`)*:
  - Adds a **5-way Split-Screen EV Dashboard card selector** (**`Off` | `Energy` | `Compass` | `Clock` | `EV`**) in **IONIQ Control → Quick Controls** across all 6 languages (**English**, **Deutsch**, **Français**, **Italiano**, **Svenska**, **Türkçe**) so regional Gen5W_L trims that omit Hyundai's stock **Electricity Use** split-screen widget (such as Turkish-market IONIQ 6 `260820`) can host the live EV Dashboard on **Compass**, **Clock**, or **EV** instead — with live EV power telemetry enabled automatically.

<details>
<summary>Technical details</summary>

- `third_party/ioniq5-mods/iap2-bridge/src/vbtd_patch.rs`, `src/main.rs`: Added `iap2bt patch-vbtd [--verify <stock_elf> | <stock_elf> <out_elf>]`, parsing ELF64 `.text`, `.dynsym`, `.dynstr`, `.rela.plt` (`R_X86_64_JUMP_SLOT`), and `.plt` (`ff 25 <disp32>` GOT match) to relocate the 817-byte `cave.s` template (10 `rel32` slots + `open_kick` at `+302`) after verifying `VBTSppReceivedDataCfm` (`st_size >= 818`, prologue `0x41`), `BrcmSpp_uipc_cback` (`41 57 41 56 41 55`), and the unique `lea rsi, [rip + BrcmSpp_uipc_cback]; call UIPC_Open_Client; test al, al` site inside `BrcmSpp::BrcmSppRxOpenEvt`. Verified bit-for-bit SHA-256 parity against `mkpatch_mac.py` on both `vbtd-51` (`7be16555…`) and `vbtd-63` (`d5f69219…`).
- `scripts/preflight.sh`, `templates/iap2_bridge.sh.in`, `tests/usb-wifi.sh`: Added `VBTD63_SHA_260820` (`8de06ef7039c7d48c824419df20448e328525ef50f3ecd34b3bd348cbd5ae75b`), run `iap2bt patch-vbtd --verify` during on-unit preflight, build `/rw_data/om/b/vbtd-51.patched` via `iap2bt patch-vbtd` when `VBTD_NPATCH=0`, and persist `vbtd63-patched.sha` once so `bootrun` and subsequent in-place updates recognize the running patched daemon.
- `third_party/ioniq5-mods/iap2-bridge/src/hud.rs`: Split `maneuver_type` `8` (`RampOff`) from `23` (`RampOffRight`) and updated `51` (`ChangeHighway`) / `9` (`RampOn`) in `look_for_profile_with_side()`, adding `Route::route_left_hand()` fallback across primary and TBT-list maneuver lookups.
</details>

---

## v1.2.25 — 2026-12-24 — Live Battery Temperature & 12V System Voltage on Hyundai IONIQ 6 & [`IONIQ Tools v2.8.2`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.2)

- **Live HV battery temperature & 12V system voltage on the Hyundai IONIQ 6** *(contributed & car-verified by `@Kobe-Wulteputte` in PR #48)*:
  - Decodes the IONIQ 6's 29-bit CAN-FD battery temperature (`0x0BC2FA02` byte 2) and feeds it to both Apple Maps / Android Auto EV telemetry and the Split-Screen EV Dashboard, while filtering out zeroed gateway copies on `can0` so genuine temperatures never flicker to `0 °C`.
  - Decodes the IONIQ 6's live 12V DC/DC converter voltage (`0x09425502` byte 1 on `can1`, e.g. `14.2 V`) and publishes `/run/iap2bt/ev-12v` while the CAN bus is active (removing it automatically when the bus goes quiet).
- **Bundles [`IONIQ Tools v2.8.2`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.2)** *(contributed & car-verified by `@Kobe-Wulteputte` in `ioniqApp#15`)* in all `IONIQ-AIO-USB-*.zip` All-in-One packages:
  - Populates all previously blank (`--`) **Split-Screen EV Dashboard** tiles on the **Hyundai IONIQ 6** (**Battery temp**, **Power & live graph**, **Energy left**, **Climate**, **Electronics**, **Trip distance & energy**, **Regen braking**, **Range at target `%`**, **Fast-charge time**, **Climate-off gain**, and live **12V battery** voltage in `V`).
  - Suppresses false parked charging detection from BMS energy rebound after hard driving on the IONIQ 6 and improves trip-start capture when the odometer frame arrives after initial trip counters.

<details>
<summary>Technical details</summary>

- `third_party/ioniq5-mods/iap2-bridge/src/ev.rs`: Subscribes `open_can_socket` to `0x0942_5502` (29-bit CAN-FD mask `0x1FFF_FFFF`), decodes `aux_battery_v` (`0.1 V` steps in `6.0..=16.0 V`) to `/run/iap2bt/ev-12v` (`TMP_12V_FILE`, unlinked on `forget_live_climate()` / `BUS_QUIET`), decodes `battery_temp_c` on `0x0BC2_FA02` as well as `0x2FC` while requiring a prior reading within `-2..+2 °C` before accepting `0 °C` (protecting against zeroed `can0` gateway copies), and adds `real_ioniq6_battery_temp_and_12v` (`107/107` unit tests pass).
</details>

---

## v1.2.24 — 2026-12-24 — Fix 3–8s Wireless CarPlay Audio/Screen Stalls from Broadcom `CYW88359` A-MPDU Block-Ack Watchdog Deadlocks

- **Fixes periodic 3–8 second Wireless CarPlay audio dropouts & screen freezes during music playback on built-in Broadcom Wi-Fi head units** *(`#34`, reported with kernel trace by `@Fikatje` on 2021 Kia EV6 + iPhone 15 Pro / iOS 27.3)*:
  - By default, the head unit's stock Broadcom Wi-Fi driver (`bcmdhd.ko`) tunes the built-in `CYW88359` radio for large background map/OTA downloads (bundling up to **48 Wi-Fi frames** per burst in a **64-frame** acknowledgement window with 5 GHz TX Beamforming enabled, and leaving the chip's internal roaming scanner active on `wlan0`).
  - When a brief RF fade or phone Wi-Fi/Bluetooth/UWB coexistence slot drops a single acknowledgement, that deep 48/64-frame queue can stall inside the chip until its internal hardware watchdog tears down and resets the queue 3–5 seconds later — freezing CarPlay audio and video for several seconds at a time.
  - `addioCable` now switches the `CYW88359` hotspot into Broadcom's **low-latency real-time projection profile** (8-frame bursts, 16-frame Block-Ack window, TX Beamforming & frameburst off, constantly-awake `PM 0`, and firmware roaming disabled both before and after hotspot startup) so brief RF hiccups recover in milliseconds instead of stalling for 3–8 seconds.
- **Fixes 20 MHz (`no-vht`) / 40 MHz bandwidth cap ordering on `CYW88359` radios** *(`#34`)*: Applies `vhtmode` before `bw_cap 5g` (and `mimo_bw_cap 0` for `no-vht`) so single-channel 20 MHz fallback (`no-vht`) applies cleanly when requested.

<details>
<summary>Technical details</summary>

- Root cause verified directly in `@Fikatje`'s `dmesg` (`EVENT_LOG_TAG_WL_ERROR` `tag=56` at exact stall timestamps `397.65 s`, `482.71..485.65 s` -> `cpaac` `margin -2720 ms`, and `523.74..523.85 s` -> `AirPlayReceiverSessionScreen Late frame 2743 ms`): `CYW88359` (`4359b1`, FW `9.40.112.10`) logged `wlc_ampdu_cleanup_tid_ini` (`0x000bb4d9`, `fmt=0d48`) + `wlc_send_delba(..., DOT11_RC_TIMEOUT = 0x27)` (`0x000bb83b`, `fmt=0d40`) + `wlc_ampdu_dotxstatus: bail: bad ini or ba_state (-1)` (`0x001d6ffc`, `fmt=35a4`) across `TID 0`, `TID 4`, and `TID 6` with 24–36 MPDUs in flight (`fmt=0d08`).
- Disassembly of Gen5W_L `bcmdhd.ko` (`dhd_preinit_ioctls` `0x13324..0x1359c` vs `wl_android_set_miracast` `0x22887..0x22ac8` and `wl_android_set_roam_mode` `0x20856`) showed that `dhd_open -> dhd_preinit_ioctls` resets `ampdu_ba_wsize=64`, `ampdu_mpdu=48`, `ampdu_release=32`, `txbf=1`, and leaves `roam_off=0` on primary `wlan0` (`roam_off=1` was only set on virtual `p2p-*` interfaces at `0x4172a`), whereas Broadcom's own real-time projection mode sets `ampdu_mpdu=8`, `roam_off=1`, and `WLC_SET_PM=0`.
- `templates/iap2_bridge.sh.in` (`apply_wl_ap_pre`, `chanim_apply`), `usb-control/payload.sh`, `scripts/collect_logs.sh`: Apply `ampdu_mpdu 8`, `ampdu_ba_wsize 16`, `ampdu_release 8`, `txbf 0`, `txbf_bfe_cap 0`, `txbf_bfr_cap 0`, `frameburst 0`, `PM 0`, and `SETROAMMODE 1` / `roam_off 1` both pre-SoftAP and post-SoftAP (surviving `dhd_preinit_ioctls` and taking effect prior to station `ADDBA`), order `vhtmode` before `bw_cap 5g`, add `ampdu-stock` / `ampdu-lowlat` A/B markers, and collect the new `wl` parameters in diagnostic reports.
</details>

---

## v1.2.23 — 2026-12-24 — Add "Apps" ("Ultra Light") CarPlay Climate Style (`Classic` | `Apps` | `Ultra`) & [`IONIQ Tools v2.8.1`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.1)

- **New middle CarPlay Climate Style option: `Apps` ("Ultra Light")** *(`#40`, requested & verified by `@Th0masDB` on Hyundai IONIQ 6)*:
  - You can now choose between **three** CarPlay climate styles right on screen in **IONIQ Control → CarPlay & SSH → CarPlay Climate Style** (or via the `vs-classic` / `vs-apps` / `vs-ultra` USB markers):
    1. **`Classic`** *(default)* — Standard CarPlay Home Screen with climate temperatures in the bottom dock; works immediately on existing CarPlay pairings without re-pairing.
    2. **`Apps`** *(new — "Ultra Light")* — Standard CarPlay Home Screen **with your custom CarPlay wallpapers & widgets**, **no persistent right-hand climate sidebar** (giving Maps and media the full widescreen width), and standalone **`Climate`** (including airflow direction buttons directly inside the app) & **`Vehicle`** apps on the Home Screen.
    3. **`Ultra`** — Full CarPlay Ultra multi-panel shell with persistent right-hand climate sidebar and Ultra Light/Dark theme.
  - If your iPhone is already paired with **`Ultra`**, switching between **`Ultra`** and **`Apps`** takes effect on the very next CarPlay reconnect without forgetting or re-pairing your car! *(Only switching away from **`Classic`** for the first time needs a one-time Forget This Car re-pair so iOS downloads the app icons.)*
- **Bundles [`IONIQ Tools v2.8.1`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.1)** in all `IONIQ-AIO-USB-*.zip` All-in-One packages (adding the 3-way **`Classic` | `Apps` | `Ultra`** selector localized across **English**, **Deutsch**, **Français**, **Italiano**, **Svenska**, and **Türkçe**).

<details>
<summary>Technical details</summary>

- `third_party/ioniq5-mods/iap2-bridge/src/main.rs`: `current_ultra_theme()` now advertises the iAP2 Automaker theme `44C9FA31EC:985:19.0` when `(cpaac.ultra || cpaac.apps) && cpaac.vspi` are present in `/run/iap2bt`. While `cpaac.apps` is active without `cpaac.ultra`, `libcpaac.so` and `iap2vs` keep single-display `vehicleStateProtocol` (stripping `themeInfo`, omitting `Cluster_Display` / `DBX` / `altScreen` / `uiSync`), which causes iOS to render standalone **`Climate`** & **`Vehicle`** CAF apps on the standard single-display CarPlay Home Screen with user wallpapers and no persistent sidebar.
- `templates/iap2_bridge.sh.in`, `usb-control/payload.sh`, `scripts/collect_logs.sh`: Added `/rw_data/om/iap2/vs_apps` -> `/run/iap2bt/cpaac.apps` staging (`0644`, Smack `*`), `vs-apps` live and deploy-time USB marker support, `style=ultra|apps|classic` bridge logging, and diagnostic log collection.
</details>

---

## v1.2.22 — 2026-12-24 — Fix Early-Boot `2D` & Petrol/Hybrid CarPlay Climate Detection (`Elantra CN7_PE`), Improved `vbtd-63` Preflight Diagnostics & [`IONIQ Tools v2.8.0`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.0)

- **Fixes live CarPlay Climate staying stuck on `21.0°` and showing EV-only rows after cold boot on `Hyundai Elantra CN7_PE` & `2D` cars** *(`#2`, reported by `@Adrixop95`)*:
  - At cold start (`~14 s`), the CarPlay Vehicle State service (`iap2vs`) starts fractions of a second before the head unit's home screen (`AppHomeScreen` / `AppVH`) has finished launching, while `ApplicationManager` is already running. Because `v1.2.21` only checked `AppHomeScreen` and `AppVH`, cold boots fell back to the default `EV / 3DHigh` profile (`ev=true, 2d=false`) and missed the car's `2D` climate updates (`0x131..0x19E`).
  - `iap2vs` now reads powertrain (`-et:`) and CAN platform generation (`CANService` / `-dt:`) directly from `ApplicationManager` and all early-boot head-unit services, keeps all `2D` climate CAN IDs subscribed at the kernel socket layer from startup, caches the detected vehicle profile across reboots, refreshes automatically when your iPhone connects, and also protects `Kia EV6` (`-pvv:0x1D`) from ever being misidentified as a `2D` platform.
- **Clearer `vbtd-63` preflight hash checks & diagnostic logs on non-Wi-Fi `Kia EV6` firmware builds** *(`#46`, reported by `@mad-it`)*:
  - `preflight.sh` and `addioCable-USB-Collect-Logs` now always record `/app/bin/vbtd-63`'s SHA-256 hash on `260820` as well as `260128` units (and accept matching `vbtd-63` builds across firmware pairs automatically).
- **Bundles [`IONIQ Tools v2.8.0`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.8.0)** *(contributed by `@baiileyp` in `ioniqApp#14`)* in all `IONIQ-AIO-USB-*.zip` All-in-One packages:
  - Automatically detects **petrol, diesel, and hybrid** Gen5W_L cars (`-et:0` / `-et:16` / `-et:24`) and hides electric-only controls (**Battery Pre-conditioning**, **EV Routing Battery/Plugs**, **Split-Screen EV Dashboard**, and the top-bar battery pre-conditioning icon), plus adds a manual **Settings → Vehicle Type** override.
  - Automatically enlarges small text on **10.25" Gen5W_L screens** (`-pitch:0.1269x0.1269`, such as `Elantra CN7_PE` / `i30 Sedan N`) while keeping 12.3" screens unchanged, arranges the 6 languages into two columns so **Settings** fits on one screen without scrolling, fixes localized `★` button pop-ups, and adds optional Home-screen **Add-on** tile support (`docs/ADDONS.md`).

<details>
<summary>Technical details</summary>

- `build/iap2-bridge/iap2vs.rs`: Replaced `parse_pvv_is_2d()` (`-pvv:` is `AppLauncher`'s sequential Parent Vehicle Code where Kia EV6 `CV` `3DHigh` uses `-pvv:0x1D` and Tucson `NX4` `2D` uses `-pvv:0x22`) with `parse_oem_cmdline()` + `scan_oem_platform()`, matching `ApplicationManager` (running at `~6 s` before `iap2vs`), `CANService` (`argv[2] == 0` for `VH_SecondeLowCanParser` vs `2`/`3` for `ThirdHigh`/`ThirdExtend`), and `-dt:3` vs `-dt:4`. Persists `/rw_data/om/iap2/vs_et` & `vs_2d` across reboots, honors `/rw_data/ioniqapp/settings.conf` (`vehicle=`) & `vehicle_et`, marks `ELANTRA`/`CN7`/`AVANTE`/`I30` as `2D` in `iap2bt.conf` as well as `VBTConfig.json`, and updates `climate_can::set_is_2d()` live when `Profile::detect()` refreshes on new phone sessions.
- `build/iap2-bridge/climate_can.rs`: `socket::Listener::open()` now subscribes unconditionally to `FILTER_2D_IDS` alongside `FILTER_IDS` (36 CAN IDs total) so early-boot socket creation never filters out `0x131..0x19E` at the kernel layer prior to `set_is_2d(true)`.
- `scripts/preflight.sh`, `scripts/collect_logs.sh`, `build/iap2-bridge/collect_from_unit.sh`: Hashes and logs `/app/bin/vbtd-63` before checking `$VBTD63_SHA_260128` (without gating on `FW_BUILD=260128` when the daemon binary matches), logs stock `vbtd-51`/`vbtd-63`/framework hashes in `01-summary.txt`, and collects `vbtd63-stock` when present.
</details>

---

## v1.2.21 — 2026-12-24 — Fix Wireless Android Auto Drop After 2–3 Seconds (`v1.2.18` Regression), Live `2D` CarPlay Climate (`Elantra CN7_PE` / `Inster`) & `IONIQ Tools v2.7.7`

- **Fixes Wireless Android Auto disconnecting 2–3 seconds after connecting on built-in Wi-Fi head units** *(`#42`, reported by `@blfarkas` & `@AragornZH` on Hyundai IONIQ 5)*:
  - `v1.2.18` added a background check to detect when an Android phone turned off Wi-Fi without closing its previous session. On head units with built-in Broadcom Wi-Fi (`IONIQ 5`, `IONIQ 6`, `Inster`, `Elantra`, `Kona`), Linux's generic `iw station dump` returns an empty station list in hotspot mode even while your phone is actively connected — causing `v1.2.18`–`v1.2.20` to think the phone had left the hotspot after 2 seconds and disconnect Wireless Android Auto.
  - `addioCable` now checks Broadcom's native hotspot station table (`wl assoclist`) first (falling back to `iw station dump` only on external USB Wi-Fi adapters), and also requires a client to have been observed on the hotspot before treating `0 stations` as a disconnect — keeping Wireless Android Auto rock-solid while preserving instant 1st-try reconnects when you toggle Bluetooth/Wi-Fi.
- **Live CarPlay Climate status on `2D` CAN platform vehicles (`Hyundai Elantra CN7_PE`, `Hyundai Inster` & 2nd-gen Gen5W_L models)** *(`#2`, verified with live CAN capture from `@Adrixop95` on 2024 EU Hyundai Elantra `CN7_PE` `260820`)*:
  - Automatically detects `2D` platform head units (`-pvv:0x12`) and decodes live driver & passenger target temperatures, HVAC power, AUTO, A/C, fan speed, `SYNC`, fresh air / recirculation, vent directions (including Auto Defog), rear defroster, steering-wheel heat, and heated/ventilated seat options & levels in CarPlay (`Ultra` Climate app & `Classic` Car Page).
  - Automatically hides CarPlay's seat-heating controls on trims without CAN-controlled seat heaters (`0x19E` option `0`).
- **Bundles [`IONIQ Tools v2.7.7`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.7.7)** in all `IONIQ-AIO-USB-*.zip` All-in-One packages (matching `wl assoclist` fix for the top-bar Android Auto shortcut).

<details>
<summary>Technical details</summary>

- `src/main.rs`: Broadcom's `bcmdhd` `1.363.68-bp16` driver does not implement `cfg80211_ops.dump_station` in SoftAP mode (`iw dev wlan0 station dump` exits `0` with empty stdout while `wl -i wlan0 assoclist` queries `WLC_GET_ASSOCLIST` and prints `assoclist <MAC>`). Added `parse_ap_no_stations()` querying `wl -i <iface> assoclist` first and falling back to `iw dev <iface> station dump` only when `wl` exits non-zero (`cfg80211` USB Wi-Fi), plus `aa_sta_seen` session gating so background station-loss teardown only arms after positive station visibility.
- `build/iap2-bridge/climate_can.rs`, `climate_cmd.rs`, `iap2vs.rs`: Decoded OEM `AppVH` (`VH_SecondeLowCanParser`) & `AppHomeScreen` (`QHMI_TextTempSliderBar.qml`, `QHMI_WindDirection_Btn_Display.qml`) `2D` HVAC/body frames (`0x131` `DATC_PE_02`, `0x132` `DATC_PE_03`, `0x134` `DATC_PE_05`, `0x135` `DATC_PE_06`, `0x15E` `GW_HU_PE_01`, `0x19E` `GW_HU_PE_08`), auto-enabled via `-pvv:0x10..0x1f` (`detect_2d_platform_pvv()`), with `3DHigh`/`3DExtend` precedence and `has_3dhigh_climate_frames()` write-command gating.
</details>

---

## v1.2.20 — 2026-12-24 — Turkish (`Türkçe`) Language Support & `IONIQ Tools v2.7.6`

- **Turkish (`Türkçe`) language support** *(requested by `@formalistanbul` in `ioniqApp#13`)*:
  - CarPlay's **Vehicle / Car Page**, live battery/seat status labels, **Car Notices** (battery pre-conditioning & speed-limit mute), and on-screen diagnostic pop-ups are now localized into **Türkçe** (`lang-tr` USB marker or automatically synced when **Türkçe** is selected in **IONIQ Control → Settings**).
- **Bundles [`IONIQ Tools v2.7.6`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.7.6)** in all `IONIQ-AIO-USB-*.zip` All-in-One packages (adding full **Türkçe** translation across **IONIQ Control**, the **Split-Screen EV Dashboard**, the touch keyboard, and system pop-ups).

<details>
<summary>Technical details</summary>

- `build/iap2-bridge/iap2vs.rs`, `build/iap2-bridge/climate_can.rs`: Added `Lang::Tr` (`"tr"` / `"türkçe"`) localization for `car_rows()`, `car_lines_lang("tr")`, and `Notice` messages.
- `scripts/collect_logs.sh`, `usb-control/payload.sh`: Added `tr*` D-Bus `"Logs Ready"` pop-up localization and `lang-tr` offline USB marker syncing `/rw_data/om/iap2/lang.conf` and `/rw_data/ioniqapp/settings.conf`.
</details>

---

## v1.2.19 — 2026-12-24 — Reliable USB Log Saving on exFAT Drives, CN7_PE Climate CAN Cleanup & `IONIQ Tools v2.7.5`

- **Fixes empty / zero-filled diagnostic log files when unplugging an exFAT USB stick** *(`#2`, reported by `@Adrixop95` on 2024 EU Hyundai Elantra `CN7_PE` `260820`)*:
  - Previously, on exFAT-formatted USB drives, the head unit could display the **"Logs Ready — You can unplug the USB stick now"** notification before finishing its internal USB flash write-out, leaving large files (`addioCable-bugreport.txt`, `addioCable-logs.tar.gz`, and `collected/*`) filled with zeroes if the stick was unplugged right away.
  - Log collection (and `probe-wifi` / `flight-box`) now forces a full per-file and USB-controller flash flush (`fsync`) and finishes all marker renames **before** showing the *"Logs Ready"* message, so your report is 100% saved to the USB stick the moment the pop-up appears.
- **CarPlay Climate & Car Page improvements on non-E-GMP cars (`CN7_PE` Elantra & 2nd/3rd-gen Low CAN vehicles)** *(`#2`)*:
  - Ignores unrelated 11-bit `0x383`/`0x384` chassis frames on non-`3DHigh` vehicles (which previously lit up `SYNC` falsely in CarPlay on the `CN7_PE` Elantra when no `0x380`/`0x382` HVAC frames were present, and clears any stale cached entry automatically).
  - Adds a built-in, read-only 1.4-second **Climate CAN family snapshot** to `addioCable-USB-Collect-Logs` so a single bug report automatically identifies whether a car uses `2D` (`0x131..0x135`), `3DLow` (`0x30D..0x310`), `3DHigh` (`0x380..0x384`), or `3DExtend` (`0x0E038*`) climate frames.
- **Bundles `IONIQ Tools v2.7.5`** in all `IONIQ-AIO-USB-*.zip` packages (with the matching exFAT `fsync` fix for `ioniqApp-bugreport.txt`).

<details>
<summary>Technical details</summary>

- Disassembly of Gen5W_L's Tuxera `/lib/modules/4.1.27-abl/kernel/fs/texfat.ko` confirmed that `exfat_sync_filesystem` (invoked by `sync(2)`) ignores `wait`, does not lock `truncate_lock` to commit per-inode exFAT `ValidDataLength` (`0xC0` Stream Extension directory entry), and never calls `exfat_io_barrier` (`blkdev_issue_flush` / USB SCSI `SYNCHRONIZE CACHE`), whereas `exfat_fsync` (`fsync(2)`) performs `filemap_write_and_wait_range` + `sync_inode_metadata(inode, 1)` + `exfat_io_barrier`.
- `src/main.rs`, `scripts/collect_logs.sh`, `usb-control/payload.sh`, `scripts/probe-wifi.sh`, `scripts/flight_collect.sh`: Added `iap2bt fsync <path>...` (`File::sync_all()` on files and directories) with a `/bin/dd.coreutils` `conv=notrunc,fsync` fallback (`usb_fsync`), deferred `"Logs Ready"` (`COLLECT_DEFER_POPUP=1` / `--popup-only`) until after `CONTROL.log` and `*.done` markers are `fsync`'d, and switched `collect_logs.sh`'s D-Bus toast to touch-dismissible `keyID 2001`.
- `build/iap2-bridge/climate_can.rs` & `iap2vs.rs`: Requires a `3DHigh` DATC anchor (`0x380` or `0x382`) before accepting 11-bit `0x383`/`0x384` (and drops unanchored non-HVAC `E038301` entries on `load()`), and adds read-only `iap2vs can-probe [ms]` across `AppVH`'s `SecondeLow`, `ThirdLow`, `ThirdHigh`, and `ThirdExtend` HVAC IDs.
</details>

---

## v1.2.18 — 2026-12-24 — Instant Android Auto Reconnect After Phone BT/Wi-Fi Toggle, 1-Tap Top-Bar Connect & `IONIQ Tools v2.7.4`

- **Reconnects on the first try after toggling Bluetooth & Wi-Fi off and on** *(`#42`, reported by `@blfarkas` on 2021 Hyundai IONIQ 5)*:
  - Previously, turning off Wi-Fi and Bluetooth on an Android phone during an active session left the car's previous wireless connection open in the background for up to 15 seconds. If you turned Bluetooth and Wi-Fi back on right away, the car thought the old session was still running and ignored the phone's first reconnect attempt (leaving the phone stuck on the Android Auto connecting bar until a second toggle).
  - `addioCable` now detects immediately when your phone leaves the car's Wi-Fi hotspot or stops acknowledging packets, closes the stale connection right away, and accepts the phone's first reconnect attempt cleanly.
- **1-tap wireless connect & no more 1-second screen freeze on the top-bar shortcut** *(`#42`, bundled **`IONIQ Tools v2.7.4`** in `IONIQ-AIO-USB-*.zip`)*:
  - Tapping `IONIQ Tools`' top status-bar (or `★` button) CarPlay / Android Auto shortcut while disconnected no longer blocks touches on the screen, and now **automatically initiates Wireless CarPlay or Android Auto** on your paired phone!
- **Google Maps EV charging-stop metadata logging for future auto-preconditioning** *(`#42`, suggested by `@blfarkas`)*:
  - Decodes and logs non-personal EV charger power (`max_power_kw` & stall count) when Google Maps sends charging-station details over Android Auto, laying the groundwork for opt-in automatic battery preconditioning.

<details>
<summary>Technical details</summary>

- `vendor/aawireless.c` & `src/aa.rs`: Added `PROBE\n` (`probe_aa_tcp_alive` -> `ALIVE\n` / `DEAD\n`) on `/run/iap2bt/aa_ctrl.sock` using `getsockopt(IPPROTO_TCP, TCP_INFO)` (`tcpi_state`, `tcpi_retransmits`, `tcpi_backoff`, `tcpi_unacked`/`tcpi_last_ack_recv`, `tcpi_last_data_recv`) to detect and tear down zombie `:5288` sockets left behind without `FIN`/`RST`.
- `src/main.rs`: Added `ap_has_no_stations()` (`iw dev <iface> station dump`) to tear down orphaned `:5288` sessions immediately during `aa_same_peer_verify` (or after 2 s with `0` associated stations) and added `GET /connect` on `127.0.0.1:7099` for 1-tap wireless dial.
- `src/hud.rs`: Decodes `NavigationDestination.charging_station` (`ChargingStationDetails`: `connector_count`, `available_count`, `max_power_kw`) in GAL `0x8006` `NavigationNotification`.
- Bundled [`IONIQ Tools v2.7.4`](https://github.com/LocalPaperAI/ioniqApp/releases/tag/v2.7.4) (`keyID 2001` touch-dismissible `closePopupWhenPressOut = true` toasts + zombie `:5288` transition guard + `:7099/connect` trigger).
</details>

---

## v1.2.17 — 2026-12-24 — Clearer USB Hub Warning & Better Reconnects on Non-Wi-Fi Kia EV6

- **On-screen reminder when a USB Wi-Fi adapter needs a USB hub on Kia EV6** *(`#46`, reported by `@Blittz98` on 2023 Kia EV6 UK + Pixel 10 Pro XL)*:
  - Confirmed why adapters like the TP-Link Archer T3U fail or freeze when plugged straight into the Kia EV6 front USB port, even though the port has plenty of power: the EV6 data port's built-in smart-charging switch interferes with the adapter's startup handshake, leaving its 5 GHz Wi-Fi signal silent or stuck on the wrong channel. Plugging the adapter into **any compact USB 2.0 or USB 3.0 hub** (even an unpowered one) isolates that handshake so wireless projection starts reliably in ~24 seconds.
  - If an adapter gets stuck on the wrong channel or its Wi-Fi signal stays silent so your phone cannot join, `addioCable` now detects it automatically and shows a clear on-screen message: *"Wi-Fi adapter did not start — connect it through a USB hub (needed on the Kia EV6)"*.
- **Smoother Android Auto retry handling in `Both` mode**: When an Android phone takes ~35 seconds searching for a silent Wi-Fi network and reports a failed Wi-Fi join, `addioCable` no longer mistakes that late message for an iPhone connection attempt.
- **Safer warm reboots on Kia EV6**: Prevents an extra intermediate hardware reset right after a software reboot from temporarily overwriting the cached EV6 Bluetooth patch.

<details>
<summary>Technical details</summary>

- Disassembly of `usb_ctl.ko` (Maxim `MAX20037` at `i2c-7` `0x30`, BC1.2 CDP `SETUP_3 = 0x4C`) and `lge_usb_adapter.ko` (`0x4100 = 0xfc09f891`) + `@Blittz98`'s 3-attempt trace confirmed the direct-port `RTL8812BU` PHY/RF wedge.
- `templates/iap2_bridge.sh.in` & `tests/usb-failed.sh`: `ap_on_air()` cross-checks `iw dev wlan0 info` MHz against `wpa_cli` `freq=`, and `ap_keeper()` raises `usb_wifi_failed` when `aa_wifi_join_failed` arrives with `0` stations ever associated.
- `src/main.rs` & `src/aa.rs`: Classifies late WPP `WifiConnectStatus` (`status != 0`) in `Both` mode before falling through to iAP2 detect retries.
- `scripts/usb-projection.sh` & `templates/iap2_bridge.sh.in`: Skips transient warm-reboot boots when `/tmp/spi_validation_NOK` is set before MICOM resets the SoC.
</details>

---

## v1.2.16 — 2026-12-24 — Android Auto Dashboard Destination, ETA, Multi-Turn Preview & Lane Arrows

- **Full destination & arrival info on the instrument cluster for Android Auto** *(`#45`, reported by `@AragornZH` on 2022 Hyundai IONIQ 5 + Galaxy S25+)*:
  - Previously, the car's stock Android Auto receiver requested an older protocol version (`1.5`), so Android phones never sent destination details and the dashboard's **"Target Information" / "Zielinformationen"** screen stayed blank.
  - Android Auto now populates the **destination name**, **remaining distance to destination**, and **estimated arrival time (ETA)** in your car's local time zone, plus **upcoming multi-turn previews**, **multi-lane guidance arrows** (on IONIQ 5, IONIQ 6, and EV6), and the **rerouting indicator**.

<details>
<summary>Technical details</summary>

- `vendor/aawireless.c`: Upgrades outgoing GAL control-channel `VERSION_REQUEST` from `1.5` to `1.6` (opt-out `/run/iap2bt/aa.pdk15`) and hooks `NavigationStatusEndpoint::routeMessage` to forward `0x8006` (`NavigationNotification`), `0x8007` (`NavigationNextTurnDistanceEvent`), and `0x8003` `NAV_STATE_REROUTING` over `/run/iap2bt/aa_nav.sock`.
- `src/hud.rs` & `hudshim/hudshim.c`: Encodes destination text (`0x6E7` / `0x49B` `F4`), remaining distance & local ETA (`0x4E8` / `0x1E7` using live `0x012F` `HU_TIME_01` clock offset in `/run/iap2bt/car_tz`), 3-step `F2` turn list, and Gen3 `0x680`/`0x681` lane guidance.
</details>

---

## v1.2.15 — 2026-12-24 — Fix Silent Android Auto Audio & Petrol/Hybrid Fast-Boot Detection

- **Restored all Android Auto audio (music, navigation voice, and Google Assistant)** *(`#44` & `#42`, reported by `@baiileyp` on 2022 Hyundai i30 Sedan N and `@blfarkas` on 2021 Hyundai IONIQ 5)*:
  - Fixed a bug introduced in `v1.2.9` that caused Android Auto sessions (both wireless and wired USB) to have no sound or restart when opening audio channels, while Apple CarPlay audio was unaffected.
- **Reliable petrol / hybrid detection during Fast Boot** *(found in `@baiileyp`'s `#44` logs)*:
  - Petrol, hybrid (HEV), and plug-in hybrid (PHEV) cars now disable EV battery routing immediately even on the fastest boot path, so Google Maps and Apple Maps never treat a non-EV car as fully electric.

<details>
<summary>Technical details</summary>

- `vendor/cpaac.c`: Replaced unversioned `dlsym(RTLD_NEXT, "snd_pcm_hw_params_set_rate_near")` (which resolved glibc 2.25's legacy pass-by-value `@ALSA_0.9` symbol instead of pass-by-pointer `@@ALSA_0.9.0rc4` expected by `libgstalsa.so` and `libAAPMediaFramework.so`) with `dlvsym(RTLD_NEXT, ..., "ALSA_0.9.0rc4")`.
- `src/hud.rs`, `src/ev.rs` & `vendor/aawireless.c`: Checks `-et:` powertrain flags on early-boot `ApplicationManager` / `BluetoothHMI` cmdlines and `AppProjection`'s own `/proc/self/cmdline`.
</details>

---

## v1.2.14 — 2026-12-24 — Automatic Battery Health (SoH) Scaling for IONIQ 5 EV Routing

- **More accurate EV trip predictions as your IONIQ 5 battery ages** *(`PR #43` & `#22`, contributed by `@Mightyjust`)*:
  - When using an IONIQ 5 battery preset (`58`, `72.6`, `77.4`, or `84 kWh`), usable battery capacity now scales automatically with your car's real **Battery State of Health (SoH %)** read from the battery management system, while keeping full `235 kW` / `180 kW` fast-charging speed predictions in Apple Maps and Google Maps.

<details>
<summary>Technical details</summary>

- `src/ev.rs`: Decodes live `xEV_Bms_GDS_SOH` (`50..=100%`) from `BMS_26_500MS_2` (`0x057` / `0x01405502` byte 7, cell-voltage validated), persists changes in `/rw_data/om/ev-soh` (defaulting to `94%` until first frame), and locks peak DC power to the nominal pack tier.
</details>

---

## v1.2.13 — 2026-12-23 — Wireless CarPlay & Android Auto for Non-Wi-Fi Kia EV6 (via USB Wi-Fi Adapter)

- **Wireless CarPlay & Android Auto on Kia EV6 trims without built-in Wi-Fi** *(`#28`, contributed & car-verified by `@arvkmr`)*:
  - Added support for `260128` Kia EV6 head units that shipped without an internal Wi-Fi chip (`vbtd-63` Bluetooth hardware) by pairing `addioCable` with a supported external 5 GHz USB Wi-Fi adapter plugged in through a compact USB hub (see [`docs/USB-WIFI.md`](docs/USB-WIFI.md)).
  - **Easy single-port installation**: You can install or update from your USB stick **without** having the Wi-Fi adapter plugged in at the same time — simply unplug the install stick during reboot and plug in your USB hub + Wi-Fi adapter; wireless projection starts automatically within ~5 seconds.
  - **Fast cold-boot startup (~37 seconds)** when the USB Wi-Fi adapter is already connected at power-on, matching cars with built-in Wi-Fi.
  - **Zero impact on cars with built-in Wi-Fi**: On IONIQ 5, IONIQ 6, Inster, Elantra, i30, and Wi-Fi-equipped EV6 trims, the external USB Wi-Fi drivers stay completely dormant and nothing extra is loaded at runtime.
  - **Reproducible open-source drivers & better logs**: All USB Wi-Fi drivers are compiled automatically from pinned open-source code in GitHub Actions, and USB log collection now saves the **last 3 boots** so logs from your previous drive are preserved even on single-port cars where you unplug the Wi-Fi adapter to insert the log stick.
- **More reliable Wireless Android Auto startup for all cars**:
  - Waits for the car's Wi-Fi hotspot and IP address server (DHCP) to be completely ready before inviting the phone to join, gives phones up to 15 seconds to join Wi-Fi without restarting the handshake, ignores harmless late confirmation packets once Android Auto is already on screen, and recovers cleanly if Android Auto is ever restarted in the background.

<details>
<summary>Technical details</summary>

- Ported the standalone `vbtd-51` receive-tap patch to `vbtd-63` (`build/iap2-bridge/mkpatch_mac.py`, stock `c56b68fd…` → patched `d5f69219…`), updated `preflight.sh` to accept patched `/tmp/vbtd` on in-place updates, and removed legacy `ndg63` / `bluez-aa` bench paths.
- Added reproducible CI container builds for RTL8812AU/8821AU, RTL8812BU, RTL8851BU, and RT5572 modules (`scripts/build-usb-wifi-drivers.sh`, verified byte-for-byte against `third_party/usb-wifi/package/etc/SHA256SUMS` + `usb-wifi-source.tar.gz`).
- `src/aa.rs` & `src/main.rs`: Requires an `ESTABLISHED` `:5288` socket alongside `/run/iap2bt/aa.active`, gates inbound/outbound WPP on `aa_network_ready` (AP + IPv4 + UDP 67 DHCP), widens post-`WifiInfoResponse` wait to 15 s, ignores stray `WifiConnectStatus`, and defers unknown-phone protocol labeling in `Both` mode.
</details>

---

## v1.2.12 — 2026-12-23 — Bundle `IONIQ Tools v2.7.3` with On-Screen `Classic` / `Ultra` CarPlay Style Switch

- **Updated All-in-One (`IONIQ-AIO-USB-*.zip`) packages to `IONIQ Tools v2.7.3`** *(requested by `@Th0masDB` in `#40`)*:
  - Adds a touchscreen **CarPlay Climate Style (`Classic` | `Ultra`)** toggle inside **IONIQ Control → CarPlay & SSH**, letting you switch between Classic dock climate and full CarPlay Ultra (`Climate` & `Vehicle` apps) without USB marker files.

<details>
<summary>Technical details</summary>

- Bundles `IONIQ Tools v2.7.3` in AIO packages and updates `docs/VEHICLE-STATE.md`.
</details>

---

## v1.2.11 — 2026-12-23 — Fix Periodic 60–75 Second Wi-Fi Freezes & Disconnects on Built-In Wi-Fi Units

- **Eliminated periodic 3–5 second CarPlay / Android Auto freezes** *(`#34`, reported by `@Fikatje` on 2021 Kia EV6 + iPhone 15 Pro)*:
  - Fixed a group of built-in Broadcom Wi-Fi chip settings (background Wi-Fi Direct scanning, power-saving clock sleep during setup, and voice/video queue power-save stalls) that could freeze wireless audio and screen updates for a few seconds every minute or drop the connection.
- **New optional Wi-Fi troubleshooting markers & richer logs**: Added `no-vht` (20 MHz 5 GHz mode) and `band-24` (2.4 GHz mode) USB markers for severe interference environments, and included wireless flight-recorder radio telemetry in `addioCable-bugreport.txt`.

<details>
<summary>Technical details</summary>

- `templates/iap2_bridge.sh.in`: Adds `p2p_disabled=1` to `wpa_ap.conf` / `5g-wpa_ap.conf`, forces `wl -i wlan0 mpc 0` before `wl down` so `bw_cap 5g` applies reliably, sets `wme_apsd 0` and `scansuppress 1`, and calls `/usr/sbin/wl -i wlan0 chanim_mode 0` directly instead of ignored Android `SIOCDEVPRIVATE` `wlcmd`.
</details>

---

## v1.2.10 — 2026-12-23 — Automatic Safety Fallback Against CarPlay Reconnect Loops

- **No more getting stuck in a CarPlay connect/disconnect loop** *(`#40`, reported by `@Th0masDB` on 2023 IONIQ 5)*:
  - If an iPhone rejects an optional visual feature (such as CarPlay Ultra before re-pairing, or certain dock + corner combinations on newer iOS builds) and disconnects within a few seconds, `addioCable` now steps down automatically in stages — first from **Ultra → Classic Climate**, then **Square → Rounded Corners**, and finally to **Standard Wireless CarPlay** — so your drive is never interrupted by an endless reconnect loop.
- **Cleaner live switching in `IONIQ Control`**: Toggling CarPlay Climate settings (`View` / `Temp` / `Full`) on screen restarts the vehicle-state service cleanly without overlapping processes.

<details>
<summary>Technical details</summary>

- `vendor/cpaac.c`: Tracks rapid `< 8 s` teardowns from both session `SETUP` and `startSession` across a 3-stage circuit breaker synced with `ds_wanted()`, `vs_effective()`, and `ultra_effective()`.
- `templates/iap2_bridge.sh.in` & `docs/VEHICLE-STATE.md`: Atomic `/tmp/CANService.new -> mv -f` staging, race-free `stop_vs` wait before `start_vs`, and documented iOS 26/27 `1920×720` (`8:3`) bottom-dock behavior.
</details>

---

## v1.2.9 — 2026-12-23 — Fix Fast "Chipmunk" Navigation Voice Prompts & Mid-Drive CarPlay Crashes

- **Normal-speed navigation voice prompts & rock-solid stability** *(`#2`, reported by `@Adrixop95` on 2024 Hyundai Elantra)*:
  - Fixed a bug where CarPlay navigation announcements and alert chimes could play at **2× "chipmunk" speed** and occasionally crash/restart CarPlay mid-drive.
  - Added smooth sample-rate conversion (`16 kHz / 24 kHz → 48 kHz`) so third-party navigation and alert apps always play at natural pitch and speed.
- **Better crash diagnostics**: If the car's projection app ever restarts, logs from right before the restart are preserved automatically for bug reports.

<details>
<summary>Technical details</summary>

- `vendor/cpaac.c`: Resolved `AudioStreamContext::outputAlsa` at `+0x80` (rather than `inputAlsa` at `+0x78`), preventing 2-channel ALSA reads past 1-channel heap buffers (`SIGSEGV`), and added stateful Q16.16 linear resampling + mono-to-stereo upmixing in `snd_pcm_writei` / `snd_pcm_mmap_writei` plus `/run/iap2bt/cpaac-prev.log` & `*backtrace*` collection. *(Note: update to `v1.2.15+` for the Android Auto `dlvsym` ALSA companion fix.)*
</details>

---

## v1.2.8 — 2026-12-23 — Fix Miles & Yards on UK/US CarPlay HUD/Cluster + Bundle `IONIQ Tools v2.7.2`

- **Accurate Miles & Yards on the dashboard and Head-Up Display** *(`#39`, reported by `@SydProom` on UK 2023 IONIQ 5)*:
  - Fixed CarPlay navigation showing **kilometres/metres** instead of **miles/yards** on UK and US iPhones, fixed final approach distances (`< 400 yd`) staying in yards, and matched factory navigation's clean 10-yard / 10-metre countdown steps (`... 30 → 20 → 10 → 5 → 0`).
- **Updated All-in-One (`IONIQ-AIO-USB-*.zip`) to `IONIQ Tools v2.7.2`**: Adds automatic support for both 3-option and 4-option Speed Limit (`ISLA`) menus.

<details>
<summary>Technical details</summary>

- `src/hud.rs`: Separated 0-based Apple iAP2 `RouteGuidanceDisplayUnits` (`0=km, 1=mi, 2=m, 3=yd, 4=ft`) from 1-based Android Auto `NavigationDistanceUnit`, added live CAN `0x226` / `0x0882_2501` unit fallback, encoded `0x04` yards in Gen3 `0x4CC` near-turn `d6`, and quantized small units to 10-step OEM rounding (capped at `990`).
</details>

---

## v1.2.7 — 2026-12-23 — Winter & Battery-Heater EV Routing Accuracy on IONIQ 5 + Bundle `IONIQ Tools v2.7.1`

- **Smarter winter & pre-conditioning range predictions in Google Maps on IONIQ 5** *(contributed by `@Mightyjust` in PR #37 & PR #38)*:
  - Feeds live cabin heater/A/C, 12 V electronics, and battery pre-conditioning heater power draw into Google Maps (smoothed gently so temporary power spikes do not trigger unnecessary reroutes).
  - Calibrated cold-weather driving resistance and usable capacity (`68.0 kWh`) for `72.6 kWh` IONIQ 5 packs, bringing winter arrival battery predictions within ~0.5% of real-world results.

<details>
<summary>Technical details</summary>

- `src/ev.rs`: Decodes IONIQ 5 (`NE`) `0x092` HVAC draw, `0x257` LDC 12 V draw, and `0x25D` battery-heater draw into tapered protobuf `field 6` (`auxiliary_drain_at_time`), and adds temperature-blended cold-weather coastdown coefficients (`<= 7 °C` to `>= 16 °C`) for `ev_battery_kwh=72.6`.
</details>

---

## v1.2.6 — 2026-12-23 — Stop 2nd-Phone Bluetooth Stutters, RHD First-Boot Seat Fix, Swedish Language & Live EV Split-Screen

- **No more 1-second audio/video stutters when a second paired phone isn't in the car** *(`#34`, reported by `@Fikatje` on 2021 Kia EV6)*:
  - When two or more phones were paired to the car (for example, a partner's phone left at home), the head unit searched over Bluetooth every 1–3 minutes for the missing phone, borrowing the shared wireless antenna and causing brief audio/screen glitches. Background searching now pauses automatically during active Wireless CarPlay or Android Auto and resumes as soon as you disconnect.
- **More accurate Google Maps EV temperatures & climate curves** *(contributed by `@Mightyjust` in PR #33 & PR #35)*: Only sends real measured temperatures and climate states from the car (never placeholder values) and fixes climate power-curve formatting for Google Maps.
- **Right-Hand-Drive (RHD) driver/passenger sync from the very first boot** *(`#26`, reported by `@SydProom` on UK IONIQ 5)*: Ensures Siri and CarPlay Climate map the driver and passenger seats + ventilated seat levels accurately even on the very first connection after booting.
- **Swedish (`Svenska`) language support & `IONIQ Tools v2.7.1`**: Added Swedish across CarPlay's Vehicle page and pop-ups, and bundled `IONIQ Tools v2.7.1` (featuring the new **Live EV Split-Screen Dashboard** and Swedish translation by `@Gust3n`).

<details>
<summary>Technical details</summary>

- `src/vbtd.rs` & `src/main.rs`: Calls `setAutoConnectableAttribute(false)` + `StartAutoConnect(0)` during active wireless sessions (restored on teardown/switch/startup).
- `src/ev.rs`: Prioritizes `0x31C` ambient temp on IONIQ 5, omits unmeasured temps, and encodes `auxiliary_power_w` (`field 7`) as repeated protobuf entries.
- `vendor/cpaac.c` & `build/iap2-bridge/iap2vs.rs`: Patches RHD `vehicleLayoutKey` IIDs `522, 536, 1028, 1032` live in `/info` and loads `vs_kept` before `Profile::detect`.
</details>

---

## v1.2.5 — 2026-12-23 — Fix Short-Trip Apple Maps Arrival %, German Language & Bundle `IONIQ Tools v2.6.5`

- **Accurate Apple Maps arrival battery % on short trips** *(`#29`, reported by `@sjepper` on 2022 Kia EV6 77.4 kWh)*:
  - Fixed a scaling mismatch where Apple Maps showed an immediate ~6% battery drop even on a 5-minute trip (for example, starting at `68%` and predicting `62%` right down the street).
- **German (`Deutsch`), French & Italian CarPlay Vehicle Page**: CarPlay's **Vehicle / Car Page**, live charging/seat status, notifications, and diagnostic pop-ups now localize automatically in **English**, **Deutsch**, **Français**, and **Italiano**.
- **Cleaner CarPlay Ultra app grid** *(`#31`, reported by `@sjepper`)*: Hid the unused `"Radio Disabled"` icon when using CarPlay Ultra.
- **Updated All-in-One (`IONIQ-AIO-USB-*.zip`) to `IONIQ Tools v2.6.5`** with full German support.

<details>
<summary>Technical details</summary>

- `src/ev.rs`: Scales `CHARGING_MODEL` (`vehicle_energy_axis_wh`, param `26`) dynamically to match `0xA101` `batteryMaxWh` (`param 23`, quantized to `500 Wh` steps) and aligns `batteryWh / batteryMaxWh` with `batteryPercentE3`.
- `build/iap2-bridge/iap2vs.rs`: Adds `.without_radio()` and multilingual catalogs (`en`/`de`/`fr`/`it`).
</details>

---

## v1.2.4 — 2026-12-23 — Auto Light/Dark CarPlay Theme Sync, Clearer Voice Alerts & Safe Classic Climate Default

- **CarPlay Light / Dark appearance now matches your car's screen automatically** *(`#27`, requested by `@SydProom`)*:
  - Stock CarPlay switched to dark mode too early at dusk based on a raw light sensor even while the car's own menus were still in Day mode. CarPlay now follows the car's actual Day/Night UI theme live (configurable via `theme-sensor`, `theme-dark`, or `theme-light` USB markers).
- **Clear 48 kHz voice alerts in CarPlay** *(`#2`, tested with `@Adrixop95`)*: Upgraded navigation and alert audio streams to 48 kHz Opus with stereo conversion.
- **Safer Classic Climate default** *(`ioniqApp#10`, reported by `@Anghellos`)*: Enabling CarPlay Climate now defaults to **Classic** mode so already-paired iPhones connect immediately without needing *Forget This Car*, and automatically falls back if Ultra mode is enabled before re-pairing.
- **Stronger log privacy & `IONIQ Tools v2.6.4`**: Enhanced MAC/serial redaction in diagnostic reports and bundled `IONIQ Tools v2.6.4`.

<details>
<summary>Technical details</summary>

- `vendor/cpaac.c`: Polls `/tmp/GUI_THEME_NIGHT` vs `/tmp/GUI_THEME_DAY` at 1 Hz (`AirPlayReceiverSessionSetNightMode` + `iap2vs` `ui_sync.set_dark`), defaults `100/alert` & `101/default` to `OPUS_MONO_48K`, and verifies `uiSync` presence in `SETUP` before activating Ultra display panels.
</details>

---

## v1.2.3 — 2026-12-23 — Right-Hand-Drive Climate Fix, Steady Fast-Charge Curves & `IONIQ Tools v2.6.3`

- **Fixed driver vs. passenger climate & seat controls on Right-Hand-Drive (UK/AU/JP) cars** *(`#26`, reported by `@SydProom`)*:
  - Adjusting driver temperature or seat heating/ventilation in CarPlay on right-hand-drive vehicles now controls the right-hand driver side instead of the left-hand passenger side.
- **Steady fast-charging speed predictions in Google Maps** *(`#22`, data from `@Mightyjust`)*: Prevents normal mid-drive battery estimates on 72.6 kWh IONIQ 5 cars from accidentally dropping Google Maps' predicted DC fast-charge speed from 235 kW to 100 kW.
- **Updated All-in-One (`IONIQ-AIO-USB-*.zip`) to `IONIQ Tools v2.6.3`** with the 1-tap **CarPlay Display Corners (`Rounded | Square`)** switch *(`#24`, `@SydProom`)*.

<details>
<summary>Technical details</summary>

- `vendor/cpaac.c` & `build/iap2-bridge/iap2vs.rs`: Mirrors `rightHandDrive` to `/run/iap2bt/cpaac.rhd` (`/rw_data/om/iap2/vs_rhd`) to swap logical `driver*`/`passenger*` seat bindings (`seat_front_right` <-> `seat_front_left`).
- `src/ev.rs`: Locks `encode_aa_energy_model_live` DC peak power to `profile.peak_dc_w`.
</details>

---

## v1.2.2 — 2026-12-23 — Optional CarPlay Ultra `Climate` & `Vehicle` Apps + Instant Climate Readings

- **Optional CarPlay Ultra `Climate` and `Vehicle` apps** *(`#25`, reported by `@kelyaenn`)*:
  - Added support for CarPlay Ultra's dedicated **`Climate`** app, **`Vehicle`** app (showing live battery, range, temperatures, controls, volume sliders, and notifications), and **`Settings → Themes`** (requires a one-time *Forget This Car* re-pair with mobile data on).
- **Climate & seat values load immediately even when turned on mid-drive** *(`#26`, reported by `@laserranger3000`)*: Turning on CarPlay Climate minutes after starting the car now queries current cabin temperatures and seat states right away instead of waiting for you to press a physical climate button.
- **Fixed EV fast-charge power detection & phantom charging flicker** *(`#22` & `#25`, `@karlkangur` & `@kelyaenn`)*: Fixed 72.6 kWh IONIQ 5 packs reporting 235 kW DC fast charging properly in auto mode, and stopped battery status from flickering between charging/not-charging while parked unplugged on CAN-FD cars.
- **Bundled `IONIQ Tools v2.6.2`** in All-in-One USB packages.

<details>
<summary>Technical details</summary>

- Negotiates CarPlay Ultra theme `44C9FA31EC:985:19.0`, virtual `Cluster_Display` (`type: 111` drain socket), and `uiSync` (`lane 2`) when `cpaac.ultra` is active.
- `iap2vs` triggers read-only `SetDATCInitialRequest` (`0x0180`) + `SetUSMInitialRequest` (`0x0185`) via `/tmp/CANService` whenever initial HVAC/USM frames are absent, and gates `0x09425A02` charging state on authoritative `0x0C832001` (`BMS_01_200MS`).
</details>

---

## v1.2.1 — 2026-12-23 — Optional Edge-to-Edge Square CarPlay Corners + `IONIQ Tools v2.6.1`

- **Optional square display corners for CarPlay** *(`PR #23` / `#24`, contributed by `@SydProom`)*:
  - Removes the four small black rounded-corner triangles on rectangular 12.3" displays (especially noticeable on white-bezel IONIQ 5 screens). Off by default; enable anytime via `IONIQ Control` or the `corners-on` USB marker (no reboot required).
- **Updated All-in-One (`IONIQ-AIO-USB-*.zip`) to `IONIQ Tools v2.6.1`** with the 1-tap **CarPlay Dock Position (`Auto | Bottom | Side`)** toggle.

<details>
<summary>Technical details</summary>

- `vendor/cpaac.c`: Sets WWDC23 `cornerMasks = true` in AirPlay `/info` when `cpaac.corners` (`masks=1`) is enabled, composing cleanly with `dock_info` `viewAreas`.
</details>

---

## v1.2.0 — 2026-12-23 — CarPlay Climate Bar, Live Vehicle Page, Smarter EV Routing & `IONIQ Tools v2.6.0`

- **CarPlay Climate Bar & Interactive Vehicle Page** *(researched by Hurty / `ioniq5-mods`)*:
  - **Proper bottom-dock layout**: Map buttons and scale bars are never cropped above the CarPlay bottom climate bar.
  - **Live vehicle telemetry & controls inside CarPlay**: View Battery `%`, Range, Outside temp, 12 V battery `%`, Odometer, Car Volume sliders (`Music`, `Navigation`, `Phone`, `Voice`), a **"Car home screen"** button, heated steering wheel toggle, and — with `IONIQ Tools` installed — quick switches for **Battery Pre-conditioning**, **Mute Speed-Limit Warning**, and **Open IONIQ Tools**, across IONIQ 5, IONIQ 6, EV6, Elantra, and Inster.
- **Real-time weather & battery physics for Google Maps & Apple Maps EV Routing** *(`#22`, requested by `@karlkangur`)*:
  - Uses live remaining battery energy (`Wh`), real outside air temperature (cold-air drag), battery temperature, and live climate ON/OFF state for much sharper arrival estimates, and automatically selects **CCS1 + J1772** plugs on North American / Korean cars and **CCS2 + Type 2** on European / Australian cars.
- **Updated All-in-One (`IONIQ-AIO-USB-*.zip`) to `IONIQ Tools v2.6.0`** (instant boot disclaimer skip + startup progress bar, optional Fast Boot, and 1-tap CarPlay Climate selector).

<details>
<summary>Technical details</summary>

- `build/iap2-bridge/{iap2vs.rs,climate_can.rs,climate_cmd.rs,volume.rs}` & `vendor/cpaac.c`: Sets `drawUIOutsideSafeArea = false`, decodes 11-bit + 29-bit CAN-FD + 2D Inster telemetry with `/rw_data/om/iap2/vs_kept` persistence, bridges `org.genivi.audiomanager` volumes, and exposes `/run/iap2bt/vs.notice`.
- `src/ev.rs`: Uses live `0x25C` / `0x09425A02` BMS `Wh` + guarded EMA usable capacity, ambient air-density drag scaling, cold-pack $I^2R$ scaling, and live HVAC load gating.
</details>

---

## v1.1.20 — 2026-12-23 — Wireless Android Auto Cluster "Now Playing", Smooth Climate Sliders & `IONIQ Tools v2.5.0`

- **Dashboard "Now Playing" song title & artist for Wireless Android Auto**: Song titles and artist names from Spotify, YouTube Music, and other Android Auto media apps now appear reliably on the instrument cluster during playback (and leave radio info untouched when paused).
- **Smooth CarPlay Climate slider dragging & clean disconnects**: Dragging temperature or fan sliders rapidly in CarPlay no longer overwhelms the climate controller or causes disconnects after 1–2 minutes, and Wi-Fi disconnects no longer trigger late app crashes.
- **Easy EV battery size & charging plug presets**: Automatically matches fast-charging speeds (`85 kW` to `235 kW`) to your selected battery pack size (`42` to `84 kWh`) and supports friendly plug names (`CCS2`, `CCS1`, `NACS` / `Tesla`, `CHAdeMO`).
- **Updated All-in-One (`IONIQ-AIO-USB-*.zip`) to `IONIQ Tools v2.5.0`** (touchscreen EV battery/plug picker and independent Console + Steering-Wheel `★` button actions).

<details>
<summary>Technical details</summary>

- `vendor/aawireless.c`: Self-verified vtable hooks on `MediaPlaybackStatusCallback` queuing `CAAPCtrlBase::sigSetClusterUpdate(true, false)` during active Wireless AA playback.
- `build/iap2-bridge/{climate_cmd.rs,iap2vs.rs}` & `vendor/cpaac.c`: 300 ms slider goal coalescing, 450 ms post-write `updateNotify` holdoff, and atomic `g_session` clearing in `AirPlayReceiverSessionTearDown`.
</details>

---

## v1.1.19 — 2026-12-23 — Fix Mid-Drive Wireless Android Auto Drops & Hardware USB Reboot

- **Eliminated surprise mid-drive Wireless Android Auto disconnects** *(`#16`, diagnosed with `@TjanneAR` on 2024 IONIQ 5)*:
  - Fixed an OEM head-unit clock bug where automatic GPS/cellular time adjustments of more than 3 seconds tricked Android Auto's ping timer into thinking your phone stopped responding and dropped a healthy connection.
  - Stopped the car's Bluetooth daemon from spending 98% of its radio time searching for a second absent paired phone while Wireless Android Auto was running.
- **Cleaner hardware reboot after USB installation** *(contributed by `@GooseyTheLucy` in PR #20)*: Uses the head unit's native hardware-reset command after safely unmounting your USB stick.

<details>
<summary>Technical details</summary>

- `vendor/aawireless.c`: Moves `PeriodicPingChecker` from `gettimeofday()` (`CLOCK_REALTIME`) onto `CLOCK_MONOTONIC`, widens Wi-Fi ping timeout from `3 s` to `15 s`, and sets `:5288` `SO_RCVTIMEO = 300 s` + TCP keepalive.
- `src/main.rs`: Notifies `vbtd` via `SetProjectionConnectionState(mac, 2, 1, 3)` during active Wireless AA sessions.
</details>

---

## v1.1.18 — 2026-12-23 — Fix CarPlay Turn-by-Turn Turn Order, Rerouting & Left-Hand-Traffic 3D Roundabouts

- **Always shows the immediate upcoming turn on the dashboard/HUD** *(`#19`, reported by `@rsingh1987` on Australian 2023 IONIQ 6 & `@kelyaenn`)*:
  - Fixed a bug where Google Maps on CarPlay could display the *following* turn's arrow while counting down to the *current* turn, or where Apple Maps could show the second part of a tight right-then-left junction too early.
- **No more stuck "Calculating" icon after a quick reroute** *(`#19`)*: Turn-by-turn directions resume immediately on the cluster/HUD after Apple Maps or Google Maps recalculates your route.
- **Clockwise 3D roundabouts for Left-Hand Traffic (UK, Australia, Ireland, Japan)** *(`#19`)*: Displays the native clockwise 3D roundabout graphic within 400 m on left-hand-traffic cars.

<details>
<summary>Technical details</summary>

- `src/hud.rs`: `Route::primary_and_list_base` selects `active[0]` (skipping leading `ProceedToRoute` stubs) while advancing the `F2` preview base properly for Apple Maps vs Google Maps, preserves `route.current`/`dist_to_maneuver` across delta-encoded `state = 5 -> 1` reroutes, and emits Gen3 near-mode `0x21` on `driving_side == 1`.
</details>

---

## v1.1.17 — 2026-12-23 — Experimental CarPlay Climate Control, European Toll-Gate Wi-Fi Fix & Smoother AA Audio

- **Opt-in CarPlay Climate Control preview** *(contributed & car-verified on IONIQ 6 by `@kelyaenn` in PR #18)*: First opt-in release allowing CarPlay and Siri to view and adjust cabin climate and heated/ventilated seats.
- **True 40 MHz 5 GHz Wi-Fi enforcement in Europe** *(`#16`, diagnosed with `@TjanneAR`)*: Locked the Broadcom Wi-Fi chip at the firmware level so it never widens into European 5.8 GHz highway road-toll frequencies.
- **Smoother Spotify/media streaming & reliable backgrounding on Wireless Android Auto** *(`#16`)*: Increased Android Auto's wireless audio buffer window (`1 → 16` packets) to prevent brief Wi-Fi hiccups from causing audio skips, and ensured accepted Android Auto connections never drop after 5 seconds in the background.

<details>
<summary>Technical details</summary>

- `build/iap2-bridge/gen_vspi.sh` & `vendor/cpaac.c`: Builds `iap2vs` + `vspi.bplist` from pinned LIVI `livi-cp` (GPL-3.0-or-later) and hardens `PairingSession` `CFRetain` lifecycle.
- `templates/iap2_bridge.sh.in`: Enforces `wl bw_cap 5g 0x3` + `vhtmode 0` in firmware when `ht40_only_wanted` is active.
- `vendor/aawireless.c`: Applies `SO_RCVTIMEO = 120 s` post-`accept()` on `:5288` client sockets and raises `AudioSink` `max_unacked` from `1` to `16`.
</details>

---

## v1.1.16 — 2026-12-22 — Keep CarPlay Music Playing on Screen Switch & Keep Backgrounded Android Auto Connected

- **Opening CarPlay no longer switches audio to DAB/FM radio** *(`ioniqApp#7`, reported by `@laserranger3000` on 2023 IONIQ 6)*: Fixed a bug where tapping the CarPlay icon for the first time after boot (or using `IONIQ Tools` shortcuts) briefly surrendered audio focus and switched the car to radio.
- **Pressing `HOME` or `NAV` no longer drops Wireless Android Auto after 5–9 seconds** *(`#16`, reported by `@TjanneAR` on 2024 IONIQ 5)*: Fixed an OEM 5-second wired-USB idle timeout that disconnected Wireless Android Auto whenever you left the Android Auto screen to use car menus or cameras.
- **Automatic European head-unit detection for toll-free 5 GHz Wi-Fi**: Recognized European `5W.XXX.` firmware versions automatically so all EU cars avoid 5.8 GHz road-toll beacon interference.

<details>
<summary>Technical details</summary>

- `vendor/cpaac.c`: Corrected swapped `screen` (`+0x00`) vs `main_audio` (`+0x30`) offsets and `kAirPlayTransferType_Untake` (`2`) direction in `CpFrameworkModeChanges`.
- `vendor/aawireless.c`: Widened `< 30 s` `setsockopt(SO_RCVTIMEO)` calls on `:5288` sockets to `120 s`.
- `templates/iap2_bridge.sh.in`: Detects EU units via `/app/bin/AppEURadio` in addition to `.EUR.` in `/etc/version.txt`.
</details>

---

## v1.1.15 — 2026-12-22 — Google Maps EV Routing on Android Auto & European Highway Toll Protection

- **Live EV Battery & Charging Stop Routing in Google Maps on Android Auto**:
  - Google Maps on Android Auto (both wireless and wired USB) now receives your car's live battery percentage, range, charging connector type, and vehicle energy/charging model — enabling predicted arrival battery `%` and automatic fast-charging stop planning on electric models (automatically disabled on petrol/hybrid cars).
- **Protection against highway toll-gantry Wi-Fi drops in Europe** *(`#16`, diagnosed with `@TjanneAR` in Stockholm)*:
  - Narrowed the 5 GHz Wi-Fi channel width on European cars from 80 MHz to 40 MHz (`5735–5775 MHz`), keeping fast 5 GHz speeds while staying completely clear of `5795–5815 MHz` European electronic road-toll transmitters.
- **Bundled `IONIQ Tools v2.4.4`** in All-in-One USB packages.

<details>
<summary>Technical details</summary>

- `vendor/aawireless.c` & `src/ev.rs`: Clean-room GAL `SensorSource` interposition advertising `FUEL_TYPE_ELECTRIC`, regional `EVConnectorType` plugs, and sensors `6 / 23 / 25`, streaming first-principles SI `VehicleEnergyModelData` snapshots from `/run/iap2bt/aa_ev.bin`.
- `templates/iap2_bridge.sh.in`: Defaults EU units to `HT40` (`149+153`), with `ht40-on`/`off` and `vht80-on`/`off` overrides.
</details>

---

## v1.1.14 — 2026-12-22 — Stronger Diagnostic Privacy Redaction & CarPlay Voice Prompt Tuning

- **Navigation street names & route destinations are scrubbed from bug reports** *(`#2`, reported & verified by `@Adrixop95`)*: Diagnostic logs now automatically redact street names, destinations, turn descriptions, and extra Bluetooth device ID formats.
- **Clearer CarPlay navigation voice options** *(`#2`)*: Added persistent USB marker switches (`altopus48-on` / `alertpcm-on`) to test higher-clarity 48 kHz voice prompts over wireless CarPlay, and bundled `IONIQ Tools v2.4.3`.

<details>
<summary>Technical details</summary>

- Extended `scripts/collect_logs.sh` redaction for BlueZ D-Bus paths, decimal/hyphenated MACs, `iap2bt`/`cpaac`/DLT route strings, and `0x6E7`/`0x49B` ISO-TP frames, and added `cpaac.altopus48` / `cpaac.alertpcm` toggles.
</details>

---

## v1.1.13 — 2026-12-22 — Reliable Android Auto Reconnects, USB Reboot Hang Fix & `IONIQ Tools v2.4.2`

- **Fixed Android Auto refusing to reconnect (wireless or USB cable) after a drop** *(`#16`, reported by `@TjanneAR` on 2024 IONIQ 5 + Pixel 6a)*:
  - Fixed an internal head-unit state getting stuck on `"WIFI"` when a session ended abruptly, which previously blocked both wireless reconnects and physical USB cables until rebooting or unpairing Bluetooth.
  - Ignored harmless duplicate Bluetooth connection requests from Android phones while Wireless Android Auto is already running smoothly.
- **Fixed black-screen freeze at the end of USB installs** *(`ioniqApp#8`, reported by `@laserranger3000`)*: Detaches the automatic reboot cleanly after unmounting the USB stick so the screen never hangs black waiting for the drive to release.
- **Clearer Apple Maps EV Routing setup guide** *(`#17`)* and **bundled `IONIQ Tools v2.4.2`**.

<details>
<summary>Technical details</summary>

- `vendor/aawireless.c` & `src/main.rs`: Waits up to `2.5 s` for `DeviceManager::disconnectDevice()` before clearing `DeviceListManager`, explicitly restores stale `mDeviceType` `WIFI(1) -> NONE(2)`, gates `was_established` on fresh `:5288` generations, and adds `should_defer_same_peer_aa_spp`.
- `usb-control/payload.sh`: Detached `/tmp/.hu-reboot.sh` with lazy unmount and 3 s `--force` reboot fallback.
</details>

---

## v1.1.12 — 2026-12-22 — Exact Dashboard Battery % in Apple Maps, Smarter iPhone/Android Detection & Device Icons

- **Apple Maps battery % now matches your dashboard speedometer** *(`#15`, reported by `@sjepper` on 2022 Kia EV6)*:
  - Rounded half-percent battery readings down to whole numbers the same way Hyundai/Kia dashboards do (so `72.5%` shows `72%` in both places instead of `73%` in Apple Maps), and avoided flashing stale battery `%` from your previous drive at startup.
- **Smarter iPhone vs. Android detection & quick-stop reconnects** *(`#2`, tested with `@Adrixop95` on 2024 Elantra)*:
  - Always trusts the phone's real hardware identity over old cache entries, retries cleanly after brief errands/stops, and shows the matching **CarPlay** or **Android Auto** icon next to each paired phone in the Bluetooth Devices menu.
- **No more repeated "Arrived" flicker on the dashboard** at the end of a trip, plus **bundled `IONIQ Tools v2.4.1`**.

<details>
<summary>Technical details</summary>

- `src/ev.rs`: Floors `CR_Bms_DisplaySoc` (`0.5%` steps) to integer `%` (`pctE3`) and defers `/rw_data/om/ev-soc` fallback for 3 s when SocketCAN is live.
- `src/main.rs` & `templates/iap2_bridge.sh.in`: Prioritizes `vbtd` `VendorId`/`UUIDs` over `PhoneCache`, removes speculative `ConnectSPP -> Ok(0)` cache writes, exposes `GET :7099/proto?addr=<MAC>` for per-row `BluetoothHMI` icons, and latches `arrived_latched` in `hud.rs`.
</details>

---

## v1.1.11 — 2026-12-22 — Better Apple Maps Back-to-Back Turn Handover & `IONIQ Tools v2.3.0`

- **Cleaner upcoming turn preview on tight back-to-back turns in Apple Maps** *(contributed by `@kelyaenn` in PR #12)*: Ensures closely spaced follow-up turns (like a roundabout right after a turn) appear promptly in the cluster's "next turn" slot.
- **Updated All-in-One (`IONIQ-AIO-USB-*.zip`) to `IONIQ Tools v2.3.0`**: Adds Kia & Genesis theme support, EU Speed Limit Info (`SLI`) at startup, and English default UI (`@thewillwilson`).

<details>
<summary>Technical details</summary>

- `src/hud.rs`: Updated multi-index `current_maneuver_list` handling (later refined for both Google Maps and Apple Maps in `v1.1.18`).
</details>

---

## v1.1.10 — 2026-12-22 — Preserve Wireless Mode Preference Across All-in-One Updates

- **Keeps your chosen Wireless Mode when updating**: Installing an update with `IONIQ-AIO-USB-Install.zip` now preserves your existing `Both` / `CarPlay Only` / `Android Auto Only` setting instead of resetting it, and smoothly upgrades older dual-install USB sticks.

<details>
<summary>Technical details</summary>

- `scripts/make-aio.sh` preserves existing `/rw_data/om/iap2/mode.conf` on in-place updates; `ioniqApp` `v2.2.1` prefers `iap2/payload.sh` over legacy `payload.carplay.sh`.
</details>

---

## v1.1.9 — 2026-12-22 — Native 3D Roundabout View on Dashboard & All-in-One (`IONIQ-AIO`) USB Packages

- **Native 3D roundabout view on the instrument cluster** *(contributed & car-verified on IONIQ 6 by `@kelyaenn` in PR #11)*: Approaching within 400 m of a roundabout during CarPlay or Android Auto navigation now brings up Hyundai/Kia's built-in **3D roundabout graphic** on IONIQ 5, IONIQ 6, and EV6 clusters.
- **New All-in-One (`IONIQ-AIO-USB-*.zip`) single-step USB installers**: Install, update, collect logs, or uninstall **both `addioCable` and `IONIQ Tools` together in a single USB plug-in** — or combine both packages on one stick in any order without renaming files.

<details>
<summary>Technical details</summary>

- `src/hud.rs`: Emits `0x4CC` near-mode `0x20` with exit angle in `arrow` and `0x640` approach bar within `<= 400 m`.
- Added `scripts/make-aio.sh`, `.github/workflows/release.yml` AIO packaging, self-contained `iap2/payload.sh` + `ioniqapp/payload.sh` chaining, and `uninstall-carplay` / `uninstall-all`.
</details>

---

## v1.1.8 — 2026-12-22 — Fix First-Boot Wi-Fi Reconnect Glitch & Verify 2024 Hyundai Elantra

- **Rock-solid connection on the very first boot after installing** *(`#2`, diagnosed & reported by `@Adrixop95`)*:
  - Fixed an ordering bug where the car's IP address server (DHCP) did not start on the very first boot after USB installation, which had caused iPhones to briefly disconnect every ~60 seconds and prevented Wireless Android Auto until the car was restarted a second time.
- **Verified on 2024 Hyundai Elantra facelift (`CN7_PE`, `260820`)** *(thanks to `@Adrixop95`)*: Confirmed Wireless CarPlay, automatic `Elantra-CarPlay` Wi-Fi naming, petrol powertrain detection, and dashboard Turn-by-Turn directions.

<details>
<summary>Technical details</summary>

- `templates/iap2_bridge.sh.in`: Writes `$CONF` before `dhcp_up` on uncached first boot (`BR=""`) and adds UDP port 67 (`:0043`) self-healing to `ap_keeper`.
</details>

---

## v1.1.7 — 2026-12-22 — Support for Hyundai i30 Sedan N / Elantra, Automatic Cluster Type Detection & Petrol/Hybrid Handling

- **Automatic dashboard Turn-by-Turn support across non-EV Hyundai/Kia models** *(`#10`, diagnosed with `@mysteryguy2107-svg` on 2024 Hyundai i30 Sedan N)*:
  - Automatically detects whether your car uses a newer **3rd-gen E-GMP cluster** (IONIQ 5, IONIQ 6, EV6) or a **Classic 2D cluster** (i30 Sedan N, Elantra/Avante, Inster) using the car's own CAN service configuration.
- **Automatic EV Routing shutoff on petrol & hybrid cars**: Petrol, hybrid (HEV), and plug-in hybrid (PHEV) cars no longer prompt you to set up electric charging stops in Apple Maps, and automatically get model-matched Wi-Fi names (`i30-CarPlay`, `Elantra-CarPlay`).
- **More resilient Google Maps Turn-by-Turn on CarPlay**: Prevents unusual text characters or partial route updates in Google Maps from dropping turn arrows on the cluster.

<details>
<summary>Technical details</summary>

- `src/hud.rs`: Reads `CANService` `argv[2]` (`ecCanDBGeneration <= 1` -> `Classic2D`, `>= 2` -> `Gen3`), adds a lenient TLV fallback decoder for iAP2 `0x5201` (`RouteGuidanceUpdate`), and disables `ev` when `-et:0` / `16` / `24` is detected.
</details>

---

## v1.1.6 — 2026-12-22 — Wireless Android Auto Dashboard Turn-by-Turn, Instant First-Tap CarPlay Open & Kia EV6 Verification

- **Dashboard & HUD Turn-by-Turn directions for Wireless Android Auto** *(`#8`, diagnosed with `@Neekaulth` on IONIQ 5)*:
  - Unlocked live Google Maps and Waze turn-by-turn arrows, distances, and street names on the instrument cluster and Head-Up Display during Wireless Android Auto, and fixed early-boot Bluetooth connection timing so phones connect on the first try.
- **CarPlay opens immediately on your very first tap after boot** *(`#9`, reported by `@sjepper` on 2022 Kia EV6)*:
  - Fixed a 10-second freeze where tapping the CarPlay icon right after dismissing the boot disclaimer failed to open CarPlay on the first tap, and fixed a background Bluetooth retry storm after CarPlay switched over to Wi-Fi.
- **Verified on 2022 Kia EV6 (`260820`, built-in Wi-Fi)** *(tested by `@sjepper` in `#9`)*.

<details>
<summary>Technical details</summary>

- `vendor/aawireless.c`: Hooks `CAndroidAutoMain::initOptionalServices` to register `INavigationStatusServiceCB` so `NavigationStatusService` is advertised in `ServiceDiscoveryResponse`, and widens `aa::run_session` `/run/iap2bt/aa_spp.sock` early-boot retry window to 15 s.
- `vendor/cpaac.c` & `src/main.rs`: Promotes `CarPlayAppFrameworkRequestUI` when `screen` is borrowed at boot, and closes open Bluetooth iAP2 sessions unconditionally on `tunnel::Up::Start`.
</details>

---

## v1.1.5 — 2026-12-22 — Fix Next-Turn Distances & Sub-1 km Metric Formatting on Dashboard/HUD

- **Accurate next-turn distances & metres below 1 km** *(contributed & car-verified by `@kelyaenn` in PR #7)*:
  - Fixed multi-kilometre upcoming turns in Apple Maps occasionally displaying wrong short numbers (like `"15 m"`), hid `"0 m"` placeholders when Google Maps doesn't report a follow-up distance, and showed exact metres under `1 km` (e.g. `585 m` instead of `0.5 km`) just like built-in Hyundai Navigation.

<details>
<summary>Technical details</summary>

- `src/hud.rs`: Fixed `0x63E` byte 1 nibble order to `(u2 << 4) | t2`, suppressed `0x641` during active guidance, used `unit = 0xF` / `0xFFFF` for omitted `distance_between`, and switched metric scale strictly at `< 1000 m`.
</details>

---

## v1.1.4 — 2026-12-22 — Automatic Car-Named Wi-Fi Hotspot (`IONIQ5-CarPlay`, `EV6-CarPlay`, etc.)

- **Model-specific Wi-Fi hotspot names** *(contributed by `@thewillwilson` in PR #6)*: Automatically names the car's 5 GHz wireless network after your vehicle (`IONIQ5-CarPlay`, `IONIQ6-CarPlay`, `Inster-CarPlay`, `EV6-CarPlay`, or `Hyundai-CarPlay` fallback).

<details>
<summary>Technical details</summary>

- Resolves vehicle name from `/app/data/vbt/VBTConfig.json` (`Default Device Name`, ignoring early-boot `"Soul"` placeholder) and migrates cached `boot.conf` / `boot-ap.conf`.
</details>

---

## v1.1.3 — 2026-12-22 — 1-Step Privacy-Safe USB Log Collector & GitHub Issue Forms

- **Easy 1-step diagnostic USB zip (`addioCable-USB-Collect-Logs.zip`)**:
  - Plug in a USB stick with the collector package for ~10 seconds (no reboot, no interruption to CarPlay/Android Auto) until `"addioCable - Logs Ready"` pops up on screen, producing a single `addioCable-bugreport.txt` ready to attach on GitHub.
  - **Privacy built in**: Automatically scrubs Wi-Fi passwords, VINs, phone numbers, and middle Bluetooth/Wi-Fi MAC digits, and accepts `.txt` marker filenames created on Windows.

<details>
<summary>Technical details</summary>

- Added `scripts/collect_logs.sh`, `addioCable-USB-Collect-Logs.zip`, case-insensitive `.txt` marker matching in `usb-control/payload.sh`, and `.github/ISSUE_TEMPLATE/` forms.
</details>

---

## v1.1.2 — 2026-12-21 — Live Plug-In / Unplug & Fast-Charge Detection for Apple Maps EV Routing

- **Instant charging & unplug updates while driving or parked** *(diagnosed from real IONIQ 6 captures by `@Kelyaenn`)*: Apple Maps now sees AC and DC fast-charging plug-in and unplug events within a fraction of a second on IONIQ 5, IONIQ 6, EV6, and Inster.

<details>
<summary>Technical details</summary>

- `src/ev.rs`: Tracks 5 Hz `can1` `0x0C83_2001` (`BMS_01_200MS`) + `0x0EC3_B501`/`0x0EC3_B502` (`OBC`), fixes `0x0942_5A02` / `0x25C` `EV_FstChrgSta` bit offset `(data[0] >> 4) & 0x03`, and adds Inster `0x5AE` charging state.
</details>

---

## v1.1.1 — 2026-12-21 — Fix Apple Maps EV Routing Activation on Real Cars

- **Fixed `"EV routing not available"` in Apple Maps on physical cars** *(diagnosed & tested on IONIQ 6 with `@Kelyaenn`)*:
  - Fixed a multi-connector formatting issue that caused iPhones to reject EV routing during initial pairing, added a 10-second live battery heartbeat, and added full extended CAN-FD battery/range reading across both car CAN buses so parked cars report their real battery percentage immediately on connection.

<details>
<summary>Technical details</summary>

- `src/ev.rs`: Rewrites iAP2 `0x1D01` `supported_charging_connectors` (`11`) and `engine_types` (`2`) as repeated 1-byte `[rep enum]` TLVs, sorts `0xA101` parameters strictly, decodes 29-bit CAN-FD sub-frames across `can0`+`can1`, and invokes `SetGreenCarInitialRequest([1])` on startup.
</details>

---

## v1.1.0 — 2026-12-21 — Live Apple Maps EV Routing

- **Apple Maps EV Routing over Wireless CarPlay**: Streams live battery `%`, remaining range, low-battery warnings, charging status, and model-matched charging curves directly from the car's CAN bus to Apple Maps with zero flash-memory wear.

<details>
<summary>Technical details</summary>

- `src/ev.rs`: Direct non-blocking `AF_CAN` (`CAN_RAW_FD_FRAMES`) SocketCAN listener for E-GMP `Gen3` and Inster `Classic2D`, streaming iAP2 `0xA101 VehicleStatusUpdate` over BT and Wi-Fi tunnels.
</details>

---

## v1.0.2 — 2026-12-21 — Fix Missing Dashboard/HUD Turn-by-Turn on IONIQ 6, IONIQ 5 & EV6

- **Restored cluster & Head-Up Display Turn-by-Turn on E-GMP models** *(diagnosed by `@Kelyaenn`, reported by `@GooseyTheLucy` and `@Kelyaenn`)*: Fixed a detection bug that had mistakenly treated IONIQ 6, IONIQ 5, and EV6 dashboards as Classic 2D Inster clusters.

<details>
<summary>Technical details</summary>

- `src/hud.rs`: Removed `CANService` trailing `CAN_TYPE=4` check from `Classic2D` matching and matched `IONIQ`/`EV6`/`EV9`/`GV60` `VBTConfig.json` names explicitly to `Profile::Gen3`.
</details>

---

## Early December 2026 Milestones (Pre-`v1.0.2` Foundations)

- **2026-12-21 — Multi-Phone Switching & 60 FPS Wireless Android Auto** *(reported & Linux build contributed in PR #5 by `@GooseyTheLucy`)*: Switch seamlessly between paired iPhones and Android phones right from the car's Bluetooth Devices screen, unlocked smooth 60 FPS H.264 video over 5 GHz Wi-Fi for Wireless Android Auto, and added dual-mode (`Both` / `CarPlay` / `Android Auto`) USB setup options.
- **2026-12-20 / 2026-12-21 — Hyundai Inster (`2D` Cluster) Upcoming Turns & Roundabouts** *(reported with drive logs by `@Keevy`)*: Fixed Turn-by-Turn cards and upcoming-turn lists above 400 m plus roundabout/highway icons on the Hyundai Inster, and ensured Wi-Fi passwords are never written in plain text to logs.
- **2026-12-19 — Imperial Miles/Yards Support & Built-In Compass Filter** *(`@thewillwilson` & `@Kelyaenn`)*: Added miles/yards Turn-by-Turn support tested on IONIQ 5, fixed `>= 1 km` cluster distances, eliminated long-drive album/track update crashes, and prevented the car's built-in navigation compass from overwriting CarPlay turn arrows (`libhudshim.so` zero-restart early filter, solving the `2026-12-11/12` service-restart issue).
- **2026-12-10 / 2026-12-11 — Hyundai Inster Verified & Long-Trip Fix**: Car-verified Wireless CarPlay, Now Playing, Turn-by-Turn, and `Inster-CarPlay` Wi-Fi on Hyundai Inster, and raised the route step limit from 60 to 2,048 turns so long road trips never freeze on the dashboard.
- **2026-12-09 — Wireless "Now Playing" Song Info & Album Art**: Bridged wireless CarPlay track titles, artists, and album artwork into the car's media split-screen and instrument cluster, and added Broadcom PCIe Wi-Fi hardware detection.
- **2026-12-06 / 2026-12-08 — Glitch-Free Wireless Audio & Flash-Wear Hardening**: Solved wireless CarPlay audio stutters (`0` glitches via exact-frame audio timing + smoothed delay), verified Apple Maps & Google Maps Turn-by-Turn on cluster + HUD, and disabled background packet logging by default to protect head-unit flash storage.
- **2026-12-01 / 2026-12-02 — First End-to-End Wireless CarPlay Boot on IONIQ 6**: First working Bluetooth iAP2 → 5 GHz Wi-Fi Wireless CarPlay session with automatic startup at ignition and offline USB installer (`payload.sh`).
