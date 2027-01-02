# Changelog

Notable changes to `addioCable` (wireless CarPlay and Android Auto for Linux Gen5W_L head units). Older entries are in [docs/CHANGELOG-ARCHIVE.md](docs/CHANGELOG-ARCHIVE.md).

## Unreleased

- Bluetooth music no longer comes up in front of wireless Android Auto: the head unit disconnects the phone's Bluetooth music (A2DP) when the phone asks for pairing over Android Auto, and that can come minutes late. Until then any Bluetooth stream of the phone (seen: unlocking it) brought the Bluetooth music page up in front and stopped the music. `iap2bt` now disconnects that one service itself as soon as Android Auto is up, at most 3 times a session; calls and other phones stay connected, no setting is written, and `vbtd` connects music again when Android Auto ends. Opt-out: an empty file `no_aa_music_drop` in `/run/iap2bt` or `/rw_data/om/iap2`.

## v1.2.105-beta22 (2027-01-01)

- 2D EV C-CAN BMS telemetry bridge for Hyundai Inster and Kona EV (`ioniqApp#222`, with `0x595`/`0x5D6` signal documentation credited to `@cohaolain/ndg` in `NOTICE.md`): decodes `0x5D6` battery module min/max temperature (with `d[0]` cell-voltage guard, `-40..=80` C bounds, writing `/run/iap2bt/ev-temp-min` and `/run/iap2bt/ev-temp-max`) and `0x57E` / `0x598` battery heater power (`/run/iap2bt/ev-heater`) in `third_party/ioniq5-mods/iap2-bridge/src/ev.rs` when `is_2d` is active, and captures `/tmp/ioniq_evstats/line` and `/tmp/ioniq_panel/line` in `scripts/collect_logs.sh`.
- Bundles `IONIQ Tools v2.9.0-beta20` (`ioniqApp#182` IONIQ 5 11-bit DC charging monitor fix and cluster economy unit conversion, `ioniqApp#222` IONIQ 6 29-bit `0x08822501`/`0x0BC2FF01` economy, mid-drive `dk`/`dw` wrap and anchor fix, and full 2D Inster EV Card support, `ioniqApp#223` stationary charger `kw` jitter guard) in the All-in-One USB packages.

## v1.2.105-beta21 (2027-01-01)

- Opt-in EV6 Meridian Siri audio routing workaround (`ioniqApp#215`, reported by `@Jargendas`): adds an opt-in `siri-tel-on` / `siri-tel-off` toggle (off by default, persisted via `/rw_data/om/iap2/siri_tel` -> `/run/iap2bt/cpaac.siri_tel`) in `vendor/cpaac.c`, `templates/iap2_bridge.sh.in`, and `usb-control/payload.sh` that routes CarPlay Siri through the Telephony audio path (GENIVI AudioManager `Connect`/`ManualConnect` `sourceID` `0x0134 -> 0x0132` with clean `Disconnect(mainConnectionID)` teardown, plus `_AudioStreamSetProperty` `audioType` `speechRecognition -> telephony` so `TseECNR::setSiri(0)` is selected), guarded against collisions whenever a real CarPlay telephony stream is active.
- Left-hand traffic (`LHT` / `RHD`) `3Gen` Right-U-turn lane-guidance glyphs (`#50`, verified by `@GooseyTheLucy`): wires standalone Right U-turn (`0x22`) and combined Straight + Right U-turn (`0x10`/`0x23`) in `third_party/ioniq5-mods/iap2-bridge/src/hud.rs` across both CarPlay `lanes_msg_for_side()` and Android Auto GAL `U_TURN_RIGHT` (`shape 9`).
- Fast `<15 s` USB log collection and UI export-timer fix (`ioniqApp#201`): lowers `scripts/collect_logs.sh` `renice` to `-n 5`, replaces full `/rw_data` recursive `du` with targeted `du -sk`, scans `/proc/[0-9]*/stat` in a single BusyBox-safe `awk` pass (key processes + top-15 CPU consumers), filters `/proc/net/tcp*` for `0A` (`LISTEN`) + projection ports, and checks `IONIQAPP_COMBINED_STAMP` before creating `/tmp/ioniq-usb-export.lock` in `usb-control/payload.sh`.
- Fail-closed post-uninstall verification (`#248`): stops running bridge daemons first and explicitly verifies all systemd autostart hooks and `/rw_data/om/iap2` are gone before writing `UNINSTALLED.txt` (writing `UNINSTALL-FAILED.txt` and exiting non-zero if anything survives).
- Vehicle matrix expansion (`#47`, `#250`, `#254`): adds Hyundai i30 (`PDe_PE2`, `-vv:79` / `-pvv:0x0F`), i30 N Hatchback (`PDeN_PE`), and IONIQ PHEV (`AE_P_PE`, `-vv:9` / `-pvv:0x09`) to `Classic2D` detection, narrows `VBTConfig.json` `ioniq` matching so bare `Ioniq` is never misclassified as `Gen3`, maps bare `Ioniq` to `IONIQ-CarPlay` AP SSID, updates `docs/SUPPORTED.md`, and expands `tests/vehicle-matrix.sh` to 13 vehicles.
- Bundles `IONIQ Tools v2.9.0-beta19` in the All-in-One USB packages.

## v1.2.105-beta20 (2026-12-31)

- Console `TUNE` switch physical direction fix (`ioniqApp#128`, verified by `@blfarkas`): swaps `0x13A` Up/Down status polarity (`-1`/`0xFF` = Up, `+1` = Down) in `vendor/cpaac.c` and `tests/tune-keys.sh` so `Up = Next` and `Up = Previous` match the physical console rocker.
- Instant collection pop-up, AIO log deduplication, and `/rw_data` disk summary (`ioniqApp#201`, `#205`): moves `--collect-start-popup` / `--popup-only` / `--install-popup` dispatch to the top of `scripts/collect_logs.sh` (before secret discovery and `renice`), runs `--collect-start-popup` synchronously in `usb-control/payload.sh`, skips duplicate `addioCable` collection when `IONIQ Tools`'s combined collector finished within 300 s (`/tmp/ioniqapp-combined-collect.ts`), and adds `du -xh -d 2 /rw_data` to `addioCable-bugreport.txt`.
- Left-hand traffic (`LHT` / `RHD`) cluster and HUD highway ramps (`#50`, reported by `@GooseyTheLucy`): latches `driving_side` across the session in `hud.rs`, switches `route_left_hand()` to majority voting so a single opposite-side U-turn cannot poison the route, falls back to the car's RHD indicator (`/rw_data/om/iap2/rhd` / `/run/iap2bt/cpaac.rhd`) on pure freeway routes where Apple Maps omits `driving_side`, and honors `left_hand` on `OnRamp` (`9`) when `exit_angle` is omitted.
- Retire experimental `MAX20037` I2C SDP toggle (`ioniqApp#136`, `#242`): removes the temporary `i2c-7` SDP write path and `max20037-sdp-on` marker while automatically cleaning any leftover `/rw_data/om/iap2/max20037_sdp` flag on deploy or `max20037-sdp-off`, keeping the EV6 hardware test findings in `docs/USB-WIFI.md`.
- Bundles `IONIQ Tools v2.9.0-beta18` (`#201` SWR `/api/status` `"Service offline"` fix, `#208` built-in `ioniq-dhcpc` + static Dropbear SSH for Rust SINON `v1.0+`, `#212` cold-boot LKA & `Test` fix, opt-in `#206`/`#211` markers) in the All-in-One USB packages.

## v1.2.105-beta19 (2026-12-31)

- IONIQ 6 usable battery capacity learning (`#237`, contributed by `@Kobe-Wulteputte`): learns real usable battery energy in `Auto` mode from 29-bit CAN-FD `0x0942_5A02` + `0x0BC2_FA02` (`SoC >= 60%`, not charging, `32..92 kWh` bounded with 7/8 EMA and `750 Wh` hysteresis) and persists `/rw_data/om/ev-capacity` across restarts while preserving explicit user kWh presets.
- Pause on Mute for wireless Android Auto (`#238`, `ioniqApp#58`, contributed by `@Kobe-Wulteputte`): extends Pause on Mute to wireless Android Auto via `aa_nav.sock` media-state tracking and `KEYCODE_MEDIA_PLAY_PAUSE` (`0x55`) with a `1500 ms` settle window and `NewMainConnection` source-switch cancellation.
- Kia EV6 CarPlay Ultra heated steering wheel fallback (`#243`, reported by `@deandcd`): ports the car-verified `ioniqApp#183` staged fallback (`0x04CA` -> `AppVH` `0x04A1` `0xDF`/`0xCF` / `0xF7`/`0xF3` -> `TmsRemoteApp` `0x04A2` `0xDF` wheel-only, strictly whitelisted in `iap2vs`) so CarPlay Ultra's heated steering wheel toggle works on vehicles with a physical console wheel-heat button.
- USB drive opt-out marker and log-collection start pop-up (`ioniqApp#199`, `ioniqApp#201`, `#242`): skips USB drives marked with `.ioniqapp-ignore` / `ioniqapp-ignore` (`.txt`), shows an immediate localized start pop-up (~20 to 45 s) on USB-stick log collection, documents the `pcbver=5` EV6 `MAX20037` test in `docs/USB-WIFI.md` and `/etc/systemd/system` boot unit files in `README.md`, and bundles `IONIQ Tools v2.9.0-beta17`.

## v1.2.105-beta18 (2026-12-31)

- Wireless Android Auto recovery after a forced reconnect (`#240`, `#241`, reported by `@KipK` and fixed by `@Kobe-Wulteputte`): keeps the live `CAndroidAutoMain` instance across `CAndroidAutoMain::deinit()` whenever teardown was triggered by our own `ByeBye` disconnect (Bluetooth UI projection tap, Parked Apps toggle, DPI, or split-screen change), fixing a `v1.2.105-beta10` (`78b3f41`) regression that left wireless Android Auto rejecting subsequent connections until a head-unit reboot.

## v1.2.105-beta17 (2026-12-31)

- Console `TUNE` switch in CarPlay and Android Auto (`ioniqApp#128`, requested by `@acn128` with live faceplate key capture from `@blfarkas`): remaps center-console `TUNE` rocker/dial `0x13A` (`314`, Up/Down) to Next/Previous Track (`up_next` or `up_prev`) and `0x13B` (`315`, Press) to Play/Pause (`0x08` Consumer Play/Pause `0xCD` on CarPlay, `KEYCODE_MEDIA_PLAY_PAUSE` `0x55` on Android Auto) inside `AppProjection` via `libcpaac.so`, reusing `AppProjection`'s native media-ownership guard and beep while leaving FM/DAB radio tuning untouched when radio owns audio. Opt-in via `IONIQ Control -> Controls -> Console Tune Switch` or USB markers `tune-up-next`, `tune-up-prev`, `tune-off`.
- Bundles `IONIQ Tools v2.9.0-beta16` (`ioniqApp#128` Console Tune Switch selector across all 10 languages and `#196` native Danish UI refinements) in the pre-release All-in-One USB packages.

## v1.2.105-beta16 (2026-12-31)

- Bundles `IONIQ Tools v2.9.0-beta15` (`ioniqApp#195` full localization of `Terminal`, `TouchKeyboard`, and remaining `IONIQ Control` labels across all 10 languages, plus `#193` single-flight Home polling `QMLPATCH_VER=13` and `#194` zero-wakeup idle `ioniqtermd`) in the pre-release All-in-One USB packages.
- CarPlay Ultra audio documentation (`#189`, `#233`, contributed by `@Adrixop95`): marks `Ultra` CarPlay audio as car-verified in `README.md` and `docs/VEHICLE-STATE.md` following a real wireless 24 kHz Opus voice/mic + 48 kHz AAC-LC music drive log (`glitches +0`).

## v1.2.105-beta15 (2026-12-31)

- Faster cold-boot startup and lower background load (`#228`, `#229`, `#232`, contributed by `@Adrixop95`): bind-mounts `SystemPopup` and `BluetoothHMI` overlays only for the car's active `-gui:1/2/3` theme once learned in `/rw_data/om/iap2/vehicle_gui`, skips `wl_ap_report`'s 15 readback queries during `bootrun` unless `diag-on` is active (`collect_logs.sh` reads all 15 values on export), auto-expires `flight-box` after 10 starts like `diag-on`, and defers `flight_watch`'s initial snapshot until 90 s uptime unless `diag-on` is active.
- Cold-boot and in-drive CPU summary line (`#231`, contributed by `@Adrixop95`): `iap2bt` writes a zero-spawn `/proc` CPU summary line into `iap2bt.log` at 15, 30, 45, and 60 s after power-on and once per minute thereafter, and `collect_logs.sh` records `/bin/sh`'s target shell.
- CarPlay Ultra recovery after Classic fallback (`#230`, contributed by `@Adrixop95`): clears `ultra.backoff` once per `AppProjection` lifetime after a clean `>= 60 s` Classic session so transient iPhone setup silences do not lock out CarPlay Ultra for the rest of the drive.
- Bundles `IONIQ Tools v2.9.0-beta14` (`ioniqApp#188`, `#189`, `#191` startup and Home overlay optimizations) in the pre-release All-in-One USB packages.

## v1.2.105-beta14 (2026-12-31)

- Wireless Android Auto initial Split-Screen load and cluster Now Playing (`#227`, contributed by `@baiileyp`): matches Qt 5's `QGenericArgument` field layout (`{ data, name }`) in `QGenArg` so `CAAPCtrl::onStandbyStatus(11)` runs before `onStartAAPInterface` on cold start and profile switches (loading `ANDROID_AUTO_SS` and `AW_ENABLE` before the first wireless session instead of starting in full screen and bouncing) and `sigSetClusterUpdate(bool, bool)` reaches `CAAPCtrl`.

## v1.2.105-beta13 (2026-12-31)

- Wireless Android Auto cluster and HUD directions after forced reconnect (`#226`, contributed by `@baiileyp`): `aaw_nav_send()` now opens and closes a fresh datagram socket per message instead of holding a persistent descriptor across `teardown_pty()`, preventing `liblinux-head-unit.so`'s duplicate pipe-FD closes during an early `aaw-split` bounce from silently closing `g_nav_fd` before the first route starts.
- Bundles `IONIQ Tools v2.9.0-beta13` (`ioniqApp#183` Kia EV6 heated steering wheel `0x04A1` / `0x04A2` fallback and Auto-Off support) in the pre-release All-in-One USB packages.

## v1.2.105-beta12 (2026-12-31)

- Kia Sportage `NQ5` (`260319`, `-pvv:0x1A`) climate controls (`#221`, contributed by `@mtp-24`): adds verified single-frame HVAC command support (`cmd-temp` and `cmd-all`, off by default) with 3-level AUTO debounce and `0x380..0x384` state persistence across `iap2vs` restarts.
- Cluster / HUD guidance teardown (`#222`, contributed by `@mtp-24`): retries dropped no-guidance frames when the UART queue is full (unless onboard navigation took over) and clears cluster guidance immediately when the iAP2 tunnel closes.
- Wireless CarPlay audio & session recovery (`#223`, `#224`, contributed by `@mtp-24`): consumes `g_playout_reset` only on music stream type `102` so the `300 ms` extra delay is added at most once per stream setup, aligns the `margin-on` USB marker with the `300 ms` default, and clears `vs` / `corners` backoff once after a clean `>= 60 s` session.
- Wireless NowPlaying seek & restart (`#225`, contributed by `@mtp-24`): forwards elapsed-time jumps larger than `3 s` (track seek or restart) and post-winding playback resume while continuing to drop steady 2-3 Hz elapsed-time ticks.

## v1.2.105-beta11 (2026-12-31)

- MAX20037 SDP reconfiguration on `pcbver=5` Kia EV6 (`ioniqApp#136`): prioritizes the driver-bound I2C device (`7-0033` bound to `lge_usb_emulator` with `reg02=0x4c`) over unbound static `7-0030` board entries, falls back by probing `reg02` readability across `0x30` and `0x33`, and re-verifies `reg02=0x0c` immediately after `vbus` toggles back on.
- Switch CarPlay Phone friendly Bluetooth name (`ioniqApp#121`): reads `vbtd` `org.bluez.Device.Device.v2_0.getAliasAttribute` before falling back to `getNameAttribute` or the raw MAC in `/switch-next`.
- Bundles `IONIQ Tools v2.9.0-beta12` (`IONIQ Kontrol` localized app title across all 10 languages, 300-row `Terminal` scrollback, ERIS Dropbear `-e` compatibility, and German Wi-Fi header layout fix) in the pre-release All-in-One USB packages.

## v1.2.105-beta10 (2026-12-30)

- Apple Maps highway exit arrows on MY21/22 IONIQ 5 AR-HUD (`#219`): replaces the directionless `0xA4` far-maneuver icon code on `3Gen` clusters (`0x4CC`) with standard slight-right (`0x42`) and slight-left (`0x47`) codes so highway off-ramps and km distances remain visible from 10 km down to the 400 m near-turn animation.
- CarPlay Ultra Radio (`#147`): handles `changeMediaSource` (`Source(Fm)` and `Source(Dab)`) so switching from DAB to FM starts FM immediately instead of leaving a blank screen, adds `AppEURadio` `KEY_PREV` (`0x137`) for DAB previous-station seek, and reports band-accurate DAB vs FM start-timeout notices.
- CarPlay Ultra Car Page (`ioniqApp#176`, `ioniqApp#173`): invokes `ioniq-starkey.sh open_control` (with a direct `/run/ioniqapp/starkey.n` fallback) so tapping `Open IONIQ Tools` opens `IONIQ Control` / `Kia Control` directly instead of stopping on the car's Home menu, and adds Danish (`da`) Car Page localization.
- Bundles `IONIQ Tools v2.9.0-beta10` in the pre-release All-in-One USB packages.

## v1.2.105-beta9 (2026-12-30)

- Wireless Android Auto audio stutter & 2.4 GHz handover (`#61`): fixes the misspelled `AudioPlayer::dequeueEncodedFrame` Itanium C++ symbol in `vendor/aawireless.c` (`RSt6vectorIhSaIhEE` instead of `RNSt6vectorIhSaIhEEE`) so the 48 kHz Media adaptive cushion (`8 -> 24 -> 30 -> 36` frames) binds properly and logs `deq_got=1`, and advertises `CHANNELS_DUAL_BAND` (`2`) instead of `CHANNELS_24GHZ_ONLY` (`1`) in WPP `WifiVersionRequest` on 2.4 GHz so Android Auto phones accept the handshake.
- Bundles `IONIQ Tools v2.9.0-beta9` in the pre-release All-in-One USB packages.

## v1.2.105-beta8 (2026-12-30)

- Wireless Android Auto split-screen (`ioniqApp#132`): `pcl_aa_split_wanted()` queries `user_no = 0` first in `setting.db` to match `AppProjection` (`APP_SETTING_CONNECTIVITY_ANDROID_AUTO_SS`), restoring the right-hand split-screen EV panel on Driver 1/2 profiles.
- Boot & background CPU overhead (`#209`, `#211`, `#214`): scans USB sticks for markers in pure shell (`2,933 -> 140` processes), skips cold-boot log exports when an install stick stays plugged in, parses `/proc/net/tcp` and `/proc/net/tcp6` in a single `awk` pass inside `proj_streaming` and `flight_watch`, auto-expires `diag-on` after 10 boots, and reduces `dlt_keeper` cadence to 60 s.
- New USB marker `ampdu-default` (`#209`): resets `ampdu-lowlat`, `ampdu-stock`, and `ampdu-txaggr-on` back to the default radio configuration.
- Bundles `IONIQ Tools v2.9.0-beta8` in the pre-release All-in-One USB packages.

## v1.2.105-beta7 (2026-12-30)

- Wireless CarPlay 5 GHz TX A-MPDU fix (`#207`, `#197`, `#34`): decouples outbound car-to-phone `ampdu_tx 0` (`ampdu_manual_mode 1`, `ampdu_txaggr 0`) from `ampdu-lowlat` so built-in Broadcom units keep outbound A-MPDU bundling off by default as in `v1.2.28..beta4`, while retaining `beta6`'s `40 MHz VHT` channel and `48/64` RX aggregation window (`ampdu-txaggr-on` and `ampdu-stock` remain available as opt-in markers).
- Bluetooth `vbtd` SPP listener cleanup (`#207`): releases all 3 `iap2bt` SPP listeners via `StopListenSPP(uuid, name)` (`"ss"`) on exit and startup recovery so `vbtd`'s 7-slot `gBrcmSppCb` table never exhausts (`ListenSPP: 13`) across repeated stop/start cycles in a single drive.
- Android Auto `aa-dhu-on` narrowing (`#206`, `#199`): car-verified for parked YouTube playback on IONIQ 5; rewrites only fields `2` and `3` (`make` and `model`, plus `headunit_info` `1` and `2` when present), preserves the car's `head_unit_make` / `head_unit_model` (`7` and `8`) and all driving-status/speed messages, and drops the temporary `car`/`unit` test keywords.
- USB install & log collection: arms persistent `collect-keep` (`auto-post-deploy`) after installation so re-inserting the install USB stick after a drive exports logs automatically every time while skipping redundant cold-boot exports (`< 75 s` uptime) when the stick is left plugged in across the install reboot.
- Diagnostics privacy & bundle (`#207`): masks signed-char `bcmdhd` peer MAC addresses (`for peer ffffffde:...`) in collected log bundles and bundles `IONIQ Tools v2.9.0-beta7` (`d46a481`) in the pre-release All-in-One USB packages.

## v1.2.105-beta6 (2026-12-29)

- Wireless CarPlay 5 GHz Wi-Fi restoration (`#197`, `#115`): restores `40 MHz VHT` (`p2p_go_ht40=1` + `p2p_go_vht=1`, `bw_cap=0x3`, `vhtmode=1`) as the automatic default on European units (keeping `80 MHz VHT` outside Europe and explicit `20 MHz` via `no_vht`), fixes `ht40`/`vht80` vs `no_vht` precedence, makes `ampdu_lowlat` opt-in, and drops subnet-wide `rto_min 180ms` while keeping Android Auto `:5288` socket-level scan resilience.
- Cluster & HUD turn-by-turn navigation (`ioniqApp#150`): detects 3Gen clusters on Hyundai Tucson `NX4` (`-dt:3` + `CANService`), upgrades early-boot `-dt:3`/`-dt:4` fallbacks once `CANService` spawns, strips oversized inline PNG `cue_icon` payloads from Android Auto `0x8006` navigation packets (Google Maps roundabouts and ABRP), prevents premature `aa_rich_nav` latches, keeps Apple Maps HUD/ETA guidance alive across >10 min highway stretches, and emits `0xFF` ETA sentinels on 2D clusters (`0x1E7`).
- Driver profile switching & wired USB (`ncm0`) isolation: prevents Use-After-Free crashes in `CAndroidAutoMain::deinit()` and stopped GStreamer audio pipelines, releases Android Auto audio focus (`0x4D`) so FM/DAB radio stays unmuted across profile switches, reads per-profile `user_no` split-screen settings, and tears down active wireless CarPlay cleanly when plugging in wired USB CarPlay without touching `ncm0` sockets.
- Bundles `IONIQ Tools v2.9.0-beta6` in the pre-release All-in-One USB packages and adds a 10-vehicle CI regression matrix (`tests/vehicle-matrix.sh`) plus `Kona`, `Sportage`, and `Genesis` hotspot auto-naming.

## v1.2.105-beta4 (2026-12-29)

- Wireless Android Auto multi-band Wi-Fi scan resilience (`#61`):
  - Arms `AudioPlayer::dequeueEncodedFrame` cushion recovery directly when the 48 kHz Media frame list runs dry (`fn() == 0` after active playback) so adaptive rebuffering (`8 -> 24 -> 30 -> 36` frames, `~2.17 s` total cushion with `alsasink`) works on Gen5W_L `260128`/`260319`/`260820` where `AudioPlayer+0x108` is `GstAudioConvert` (`underrun-sig=n/a`), while capping resume thresholds back to `8` frames after `> 4 s` user pauses so Play responsiveness stays fast.
  - Holds outbound `:5288` `MediaSinkBase::ackFrames` flushes whenever `tcpi_unacked >= 1` or a retransmit is active (`packets_out < 4`), keeping Linux 4.1 `TCP_THIN_LINEAR_TIMEOUTS` active alongside `PeriodicPing` frames.
  - Tunes `10.42.0.0/24` `rto_min` from `80ms` to `180ms` (`ssthresh 64`) so Linux 4.1's 6 linear thin-stream retries span `~1.1-1.2 s` across full-band phone scans instead of exhausting linear retries early into `backoff=4` (`1.7 s`).

## v1.2.105-beta3 (2026-12-29)

- Bundles `IONIQ Tools v2.9.0-beta4` (`ed70f90`) in the pre-release All-in-One USB packages (`#203`), and adds a CI guard ensuring stable `addioCable` tag builds refuse pre-release `IONIQ Tools` versions.

## v1.2.105-beta2 (2026-12-29)

- Experimental opt-in `aa-dhu-on` / `aa-dhu-off` USB markers for official Android Auto parked apps such as YouTube and Layby while stationary or charging (off by default, not car-verified yet, `#199`): replaces the make and model in the outgoing `ServiceDiscoveryResponse` with `Google` / `Desktop Head Unit`. Works only while Google accepts these names. To test which names the phone reads, the marker may hold `car` (make/model) or `unit` (head_unit_make/model); empty means both. Driving status and speed messages are never altered or held back; `tests/aa-dhu.sh` checks that they go out byte for byte.

## v1.2.105-beta1 (2026-12-29)

- Experimental opt-in MAX20037 SDP reconfiguration for direct-plugged USB Wi-Fi adapters on Wi-Fi-less units (`max20037-sdp-on` / `max20037-sdp-off` USB markers, off by default, `ioniqApp#136`): switches the front USB port's Maxim MAX20037 from stock BC1.2 CDP (`0x4c`) to pure High-Speed SDP pass-through (`0x0c`) with a 1 s VBUS cold-cycle once per boot before loading the USB Wi-Fi driver. Skips automatically if USB storage is attached and restores CDP (`0x4c`) after 6 s if no supported USB Wi-Fi adapter enumerates so direct-plugged phones keep 1.5 A charging.
- Wireless Android Auto shim (`AudioPlayer::startPipeline`): checks GLib `g_object_class_find_property` and `g_signal_lookup` before applying GstQueue-only `max-size-*` properties or connecting `underrun` to `AudioPlayer+0x108` (`GstAudioConvert` on Gen5W_L `260128`/`260319`/`260820`), eliminating harmless GLib warnings while keeping `appsrc`/`alsasink` tuning and Media rebuffering active (`#180`).
- CarPlay opens immediately (~2 s instead of ~13 s) when the phone connects before Home finishes loading: ends leftover pre-session screen borrows from the start screen with `ChangeModes(Screen=Take)` before `RequestUI`, without touching audio or active cameras/pop-ups (`#196`).
- Broadcom `bcmdhd` Wi-Fi teardown (`ap_down` / `off` / `uninstall`, and failed `reload-ap`) now resets `wl -i wlan0 scansuppress 0` so client Wi-Fi scanning (`iw dev wlan0 scan`) works again after stopping the SoftAP (while keeping `scansuppress 1` active whenever the SoftAP is running; `ioniqApp#138`).
- Collecting logs is much faster: the privacy filter no longer runs its slow rules on lines that cannot need them (28 s to 0.3 s for one file, same result). `tests/redact-gate.sh` compares both ways with made-up private data for every rule.
- `addioCable-logs.tar.gz` has `00-index.txt`: what each file is, where it comes from and whether it is whole. All logs in it end in `.log`, `iap2vs.log` is filtered once, and hotspot names, `password=` and SSH keys are masked as in IONIQ Tools.
- `ht40-on` and `vht80-on` on the USB stick now also work after "5 GHz, narrow" was selected: they left `no_vht` in place, which wins, so the hotspot stayed at 20 MHz (#115).

## v1.2.104 (2026-12-29)

- Fixes right-hand-drive (RHD) cold-boot dock side in Wireless CarPlay (`#194`): persists confirmed RHD state to `/rw_data/om/iap2/rhd.cache` (written once on change, zero ongoing flash wear) so `/info["rightHandDrive"]` stays `true` even when wireless CarPlay connects before `AppProjection` receives `GW_HU_PE_01` CAN / DB RHD status, triggers a one-shot reconnect on first-ever RHD `0 -> 1` discovery, and adds optional `rhd.conf` (`rhd-right` / `rhd-left` / `rhd-auto` USB markers).
- Adds optional two-finger touch (pinch-to-zoom) for Wireless CarPlay (experimental, opt-in via `/rw_data/om/iap2/multitouch`, `#193`).
- Adds Gen5W_L `260319` firmware support (experimental, road-test pending on Kia Sportage `NQ5`, `#180`): registers `260319` stock and patched `vbtd-51` hashes, `vbtd-63` dynamic ELF verification, `libCarPlayAppFramework.so`, and `libdlt.so.2.17.0` across `preflight.sh`, `iap2_bridge.sh`, and `iap2bt patch-vbtd`.
- Pressing CarPlay or Star while the iPhone is still connecting no longer breaks that connection off: `/connect` leaves a Bluetooth session that is under way, and a Wi-Fi session of less than 20 s, alone.
- `/switch-next` after a late answer: a caller that was told `BUSY` gets no switch later on. With one paired phone it no longer breaks off running Wireless Android Auto.
- Radio in CarPlay Ultra: the media volume comes back when Ultra is switched off during a pause, when pause and play follow each other quickly, and when the car's AudioManager was away at the moment of the pause.
- Media sound: a decoder that does not start is tried again every 2 s (at most 10 times) instead of leaving the whole stream silent.
- Hotspot: `ap_keeper` gives `wlan0` its IPv6 link-local address back when it is lost. Without it the phone is never dialled.

## v1.2.103 (2026-12-29)

- Fixes Wireless Android Auto cold-boot Split-Screen without disconnecting the first session (`#149`, `ioniqApp#132`): queues `CAAPCtrl::onStandbyStatus(11)` strictly before `onStartAAPInterface()` so `AppProjection` loads `APP_SETTING_CONNECTIVITY_ANDROID_AUTO_SS` and `APP_SETTING_AW_ENABLE` from OEM PCL before `initProjection()` builds `ServiceDiscoveryResponse`.
- Makes Wireless Android Auto teardowns graceful for Android 14 phones: sends AAP `ByeByeRequest` (`DEVICE_SWITCH`) and waits up to 600 ms for `ByeByeResponse` before falling back to raw TCP `shutdown(SHUT_RDWR)` in both `force_teardown_aa()` and `reset_aa_dlm_and_tcp()`, preventing phones from entering wireless retry backoff on reconnect.

## v1.2.102 (2026-12-29)

- Eliminates multi-second Wireless Android Auto `:5288` TCP backoff freezes (`#61`): batches outbound `MediaSinkBase::ackFrames` frames (holding flushes when `tcpi_unacked >= 2` so `packets_out < 4` preserves Linux 4.1 `TCP_THIN_LINEAR_TIMEOUTS` linear retransmits), sets `rto_min 80ms` and `ssthresh 64` on `10.42.0.0/24` so the first off-channel scan exits initial slow-start immediately, defers 2.2 KB EV `SensorBatch` frames during Wi-Fi stalls, and widens `VideoSink->mMaxUnacked` at its real `+0x28` offset (`100 -> 240` frames, `4.0 s`) without altering `+0x20` `MediaCodecType`.
- Defaults `Automatic` 5 GHz hotspot bandwidth on European units (`14 dBm` SRD channel 149) to `20 MHz` HT20 (`bw_cap=0x1`, `vhtmode=0`, `+3` to `+6 dB` SNR margin over `40 MHz` VHT with `144 Mbps` 2x2 MIMO PHY headroom), strips stale `p2p_go_ht40`/`p2p_go_vht` lines from cached `boot-ap.conf` on upgrade, and sets `scan_freq` in `wpa_supplicant` (`#34`, `#61`, `#115`).
- Absorbs single-pass phone off-channel Wi-Fi scans out of the box without adding voice or track-skip latency (`#34`, `#61`, `#115`, `#177`): raises CarPlay `type 102` buffered-music `extra_ms` default from `0` to `300 ms` (`~1.1 s` steady margin, configurable via `margin.conf`, leaving `type 100` Siri/calls/navigation untouched), and steps Wireless Android Auto 48 kHz media cushion directly `8 -> 22 -> 28` frames on the first `:5288` Wi-Fi stall or underrun.

## v1.2.101 (2026-12-29)

- Hotspot recovery and reconnect fixes (`#187`, `#188`): `ap_keeper` now runs `ap_back` to write `/run/iap2bt/ap.ready` and configure DHCP/credentials when the hotspot finishes coming up after the initial `wait_ap` window, and `iap2bt` holds post-drop redials for up to 6 seconds while the hotspot or receiver becomes ready.
- Shim framing and deploy safety (`#184`, `#185`, `#186`): `libcpaac.so` drains unread Now Playing FIFO bytes on connect/reopen so interrupted artwork transfers cannot misalign record headers, pads truncated vehicle-state (`vs-on`) pipe writes so cut-short records do not swallow subsequent frames, and `payload.sh` stages cluster preload libraries via atomic `.new` rename rather than overwriting mapped files in place.
- Cluster ETA and iAP2 packet log cleanup (`#182`, `#183`): subtracts elapsed monotonic milliseconds between phone guidance updates so cluster arrival time does not drift later while the phone is silent, and restricts 15-byte iAP2 packet header logs to `SYN` or `0x40 0x40` CSM frames so continuation payload fragments are not logged.

## v1.2.100 (2026-12-29)

- Prevents a rare `systemd` 225 boot freeze on built-in Wi-Fi head units (`#180`, `#181`): `oem_wifi_stop()` now stops `supplicantmanager.path` and `supplicantmanager.service` before running `systemctl mask --runtime`, and only masks once `ActiveState` is `inactive` or `failed` so `daemon-reload` never clears `ExecStart` while the `Type=notify` unit is mid-start (`s->type == SERVICE_ONESHOT`).

## v1.2.99 (2026-12-29)

- Adds `GET /switch-next` to `iap2bt` (`127.0.0.1:7099`) for one-press cycling across paired wireless CarPlay and Android Auto phones (`ioniqApp#121`), returning an immediate status reply (`OK`, `ONLY_ONE`, `NO_PHONE`) before Bluetooth and projection handoff and advancing immediately across out-of-range phones on consecutive presses.
- Bundles `IONIQ Tools v2.8.66`: fixes HUD Auto-Brightness (`Day / Night`) resetting HUD height and rotation to the minimum position on startup on EV6, IONIQ 6, IONIQ 5, and Kona by preserving the `AppSetup` no-change sentinels in the `+120 ms` CAN release frame (`ioniqApp#119`), and adds a **Switch Phone** (`carplay_next`) physical button action across all 6 remappable buttons in all 9 languages (`ioniqApp#121`).

## v1.2.98 (2026-12-28)

- Bundles `IONIQ Tools v2.8.65` (`ioniqApp#118`): fixes a battery preconditioning regression on Hyundai E-GMP models (IONIQ 5, IONIQ 6) introduced in `v2.8.56` where `is_inster()` matched the shared Gen5W_L Bluetooth hardware code `SWN05LGH` in `VBTConfig.json` and sent Inster `0x558 + 0x227` frames instead of E-GMP `0x4ED + 0x0C7` frames.

## v1.2.97 (2026-12-28)

- Recovers stuck wireless CarPlay states automatically (`#179`): adds slow 60-second Bluetooth retries for known phones when idle, tears down orphaned replaced tunnels on setup failure, preserves pending tunnel padding across partial sends, propagates ALSA conversion errors, confirms radio volume restoration before clearing `vs_radio_paused`, and resets calm `ap_keeper` restart budgets after 10 quiet minutes.
- Bundles `IONIQ Tools v2.8.64`: adds **Lane Safety on Ignition** (`Stock`, `Warning Only`, `Off`) across all 9 languages (`ioniqApp#116`), plus automatic CarPlay foreground camera/dismiss guards and a tmpfs helper watchdog (`ioniqApp#117`).

## v1.2.96 (2026-12-28)

- Tunes automatic fast-charger battery preconditioning lead time in `precond.rs` (`#178`, `ioniqApp#59`) from `(21 - T) * 2.5 + 1` to `((21 - T) * 3.3 + 5.0).clamp(10.0, 60.0)` minutes based on measured IONIQ 6 CAN warm-up traces (~5 min coolant lag before the coldest cell rises, then ~1 C per 3.3 min), and logs a throttled waiting summary every 5 minutes while approaching a fast charger.

## v1.2.95 (2026-12-28)

- Cuts Wireless Android Auto audio latency (`#177`): leaves 16 kHz mono voice and guidance streams (Gemini, Google Maps TTS, system chimes) at 100% stock wired-USB buffer defaults, and lowers the 48 kHz stereo Media cushion from 36 frames + 500 ms ALSA to an 8-frame + 240 ms default that steps up adaptively (`8 -> 14 -> 20 -> 26 -> 28` frames) only when genuine mid-stream Wi-Fi scan underruns occur (`#61`).
- Clears stale lane-guidance arrows on Gen3 instrument clusters right after a turn, during rerouting, and when no maneuver is active by resetting `0x640` bytes `0..2` to `FF FF FF` alongside `0x680`/`0x681` `F1 00`, with `1000..1050 m` hysteresis around 1 km (`#174`, `#176`).
- Bundles `IONIQ Tools v2.8.63`: adds automatic restart prompts with Undo change, Later, and Reboot now when enabling HUD Auto-Brightness, SLI, or a new hotspot channel (`ioniqApp#113`), plus a Battery conditioning kW tile and net battery charging power bars in the split-screen EV panel (`ioniqApp#114`).

## v1.2.94 (2026-12-28)

- Exposes rear seat heating and ventilation controls in the Seats section of the CarPlay Vehicle / Car app across Classic, Apps, and Ultra modes (`#145`): adds a live rear-seat status line (`rear_seats`) and localized rear left/right buttons (all 9 languages) stepping through `0x4A2` byte 5 whenever `0x438`/`0x453` reports equipped rear seats, since Apple's 2-zone Climate app renders cards only for front temperature zones.
- Raises the CarPlay Car Page service capacity in `patch_livi_vs.py` from 27 to 48 slots by overflowing slots `>= 27` into `5120+` and assigning Drive data's 5th row a dedicated IID (`5504`), preventing silent truncation on fully equipped EV and ICE profiles.
- Fixes `vs_info()` in `templates/iap2_bridge.sh.in` to parse both 2-seat and 4-seat `vs_seats` lines on boot (so persisted rear-seat capabilities are present in `cpaac.vspi` from the very first connection), and adds `0x438`/`0x453` to `iap2vs can-probe`.

## v1.2.93 (2026-12-28)

- Exposes Drive data (beta) rows inside the CarPlay Car Page (`#172`): `iap2vs` reads `/run/ioniqapp/drive-data` every 2 s when fresh (`<= 5 s`) and displays live fuel consumption, trip fuel/cost (ICE/HEV), 0-100 and 80-120 km/h sprint times, peak braking/acceleration/cornering g-forces, and hard event counts in all 9 languages while keeping `cpaac.vspi` byte-identical when inactive.
- Accepts `.txt` extensions (including Windows mixed-case `.TXT`) for all USB control markers in `usb-control/payload.sh` (`#173`, `#34`) by normalizing known marker names at startup before handlers run, without affecting unrelated `.txt` files or existing plain markers.
- Bundles `IONIQ Tools v2.8.62`: adds the passive `can1` Drive data (beta) collector and fixes Speed Limit Info (ISLA/SLI) cold-boot auto-muting (prevents premature disarm during incremental USM option loading and removes the wrong `+5` enum write).

## v1.2.92 (2026-12-28)

- Adds opt-in Pause CarPlay Playback While Muted (`#170`, `ioniqApp#58`): when `/rw_data/om/iap2/mute_pause` is enabled, `iap2bt` watches AudioManager `SinkMuteStateChanged` and sends an explicit HID Consumer `Pause` (`0xB1`, added to the wireless CarPlay HID descriptor) on mute and `Play` (`0xB0`) on unmute only if our mute paused it and no call, Siri mic activity, manual change, or car audio takeover occurred in between.
- Fixes Broadcom CYW88359 5 GHz bandwidth cap ordering in `apply_wl_ap_pre()` (`#34`): writes `vhtmode`, then `mimo_bw_cap` (`0` for 20 MHz, `1` for 40/80 MHz), and `bw_cap 5g` last so legacy `mimo_bw_cap 1` never resets `bw_cap 5g 0x3` back to `0x7`, and adds live `iap2_bridge.sh reload-ap` for on-screen hotspot band/width switching without rebooting.
- Improves USB Wi-Fi cold-boot failure detection and replug recovery (`#168`, `#169`): aborts stuck-channel `wait_ap` waits after 10 s instead of ~54 s, logs USB hub topology (`usb-wifi.sh where`) and redacted kernel USB/Wi-Fi lines once per boot, waits up to 10 min for an adapter replug, refreshes DHCP + `iap2bt` credentials on the new `wlan0`, and documents TP-Link Archer T2U (`2357:011f`, `8821au`, `ioniqApp#61`) and plain USB 2.0 / powered hub guidance in `docs/USB-WIFI.md` and `docs/SUPPORTED.md`.
- Adds opt-in CarPlay Display Scale separately for Classic and CarPlay Ultra (`#171`): `/rw_data/om/iap2/scale.conf` (`classic=` / `ultra=` percent) scales reported physical panel dimensions in mm while preserving native pixel resolution, view areas, corners, and 1:1 touch coordinates (yields to explicit `display.conf` or `display_stock`).
- Raises automatic DC fast-charger battery preconditioning cold-weather lead-time ceiling from 45 min to 60 min in `src/precond.rs` (`ioniqApp#109`, matching the two-cycle 2 x 30 min heating budget for -5 C to -15 C winter drives while leaving mild temperatures unchanged).
- Bundles `IONIQ Tools v2.8.61`.

## v1.2.91 (2026-12-28)

- Extends synchronized Day/Night theme support (`#166`) across both CarPlay and Android Auto (wired and wireless): hooks `CAndroidAutoInterface::sendNightModeData(bool)` via GOT in `vendor/aawireless.c` alongside `vendor/cpaac.c`, sharing `cpaac_resolve_night_mode()` and `/run/iap2bt/cpaac.theme` with live 1 s polling serialized against `deinit()` / teardown.
- Adds `theme=either` (`theme-either` USB marker and live `/run/iap2bt/cpaac.theme` setting): switches CarPlay and Android Auto to Dark whenever either the Hyundai/Kia UI is Dark (`/tmp/GUI_THEME_NIGHT`) or the car's headlight/ambient light sensor is night (tunnels/garages), returning to Light only when both are Day.
- Applies live `cpaac.theme` switches immediately across `vehicle`, `sensor`, `either`, `dark`, and `light` without waiting for a headlight or schedule toggle, and writes `theme.conf` / `cpaac.theme` atomically in `usb-control/payload.sh`.
- Bundles `IONIQ Tools v2.8.60`: adds the on-screen Projection Day/Night Theme selector (`Vehicle UI`, `Headlight Sensor`, `Dark if Either`, `Always Dark`, `Always Light`) under Settings (`#166`), fixes Forward Attention Warning cold-boot and Test CAN handling (`ioniqApp#96`), and updates `docs/SETTINGS-GUIDE.md`.

## v1.2.90 (2026-12-28)

- Fixes 5 GHz hotspot startup on TP-Link Archer T2U and other RTL8821AU USB Wi-Fi adapters (`ioniqApp#61`): passes `rtw_regd_src=0` to `8821au.ko` so Realtek's internal regulatory table honors `rtw_country_code` on kernel 4.1 without CRDA (clearing `(no IR)` on channels 36-48), leaving `88x2bu.ko` and `8851bu.ko` untouched.
- Clears stale cached 2.4 GHz `boot-ap.conf` / `boot-ap.conf.fell24` files during `deploy` when 2.4 GHz is not forced (`band_24` absent), so upgrading immediately probes 5 GHz on the first boot.
- Cancels queued and retried CarPlay Radio tuner commands when switching to View or Off mode and restores muted audio volume cleanly on Play (`#164`).
- Writes `vs-radio*` and `cmd-*` USB control settings atomically so an unsaved setting keeps its marker file on the stick instead of consuming it (`#165`).
- Bundles `IONIQ Tools v2.8.58` (`ioniqApp#101`, `ioniqApp#102`).

## v1.2.89 (2026-12-28)

- Fixes CarPlay ABRP cluster TBT and split-screen Next Stop ETA blanking on highway straightaways (`ioniqApp#59`): raises CarPlay `0x5201` guidance `STALE` in `iap2bt` from `30 s` to `600 s` (matching Android Auto `AA_STALE`) and refreshes `/run/iap2bt/nav-eta` every `5 s` with locally decremented remaining seconds (clamped `>= 0`) while still clearing immediately on explicit route cancel (`state=0/2`).
- Preserves active automatic battery preconditioning across brief wireless CarPlay and Android Auto drops (`ioniqApp#59`): `precond.rs` distinguishes explicit route cancels (immediate stop) from link/session disconnects (`120 s` reconnect grace window so transient 10-20 s drops continue heating without interruption, stopping cleanly if the grace expires or target temperature is reached).
- Bundles `IONIQ Tools v2.8.57`: adds native Hyundai Inster battery preconditioning (`0x558`+`0x227`, `ioniqApp#17`), Split-Screen DC/HPC charging view (`ioniqApp#62`), live Home tile icon/label syncing on `AllMenuPage*Display::onDataChanged` so Phone Projection switches to Apple CarPlay/Android Auto (`ioniqApp#59`), `Fast Boot` priority release on `AppProjection` launch to prevent boot-time `AppLauncher` `SIGTERM` restarts (`ioniqApp#59`), localized `"OK"` system notification popup buttons (`btnA=1`, `STR_HOME_OK`, `ioniqApp#59`), streamlined `17%` / `20%` Min SoC options (`ioniqApp#59`), and `ioniqApp#100`.

## v1.2.88 (2026-12-28)

- Fixes CarPlay Home button remapping (`ioniqApp#81`): extends the wireless CarPlay Consumer HID descriptor in `vendor/cpaac.c` with `AC Home` (`0x0C / 0x0223`, bit 4 = `0x10`, preserving the 1-byte report format and wired CarPlay isolation) and sends a real HID `AC Home` press/release tap on `/run/iap2bt/cpaac.requi` (`""` or `"home"`), toggling CarPlay Dashboard and App Grid cleanly even when CarPlay is already on screen.
- Fixes overlapping CarPlay Ultra sessions, 64-bit `snd_pcm_delay` ALSA error handling, live CarPlay audio retention when switching next-boot mode to Android Auto, and `cp_ctrl_thread` availability after `mode=aa` boot (`#163`).
- Prevents Bluetooth Android Auto starts from interfering with active wired USB Android Auto, clears cluster TBT arrows when the USB cable is unplugged, fixes premature destination arrival blanking after a 0 m turn, and cleans stale `aa.active` / `aa.rx_seq` files (`#163`).
- Makes `extra.conf` tolerant of malformed optional values (`ev_battery_kwh=72,6`) and `ev=off/false/no`, preserves `IONIQ Tools` `settings.conf` keys on `lang-*` USB markers, and ensures `install.sh --uninstall` replaces foreign `payload.sh` files cleanly (`#163`).

## v1.2.87 (2026-12-28)

- Bundles `IONIQ Tools v2.8.55` (`ioniqApp#99`): parks `precond` physical key actions cleanly on non-EV vehicles (`*.ev`), anchors `LANG=` lookup in side panels, and reports live CarPlay startup status.
- Adds `CONTRIBUTING.md` documenting host build dependencies, glibc 2.25 / Silvermont / BusyBox 1.23.2 target rules, licensing boundaries, and local test commands.
- Adds a concise `Safety & Architecture` section to `README.md` summarizing read-only partition isolation, preflight fail-closed checks, `boot.trial` protection, tmpfs runtime state, and USB rollback.
- Archives release notes from `v1.2.77` and earlier into [docs/CHANGELOG-ARCHIVE.md](docs/CHANGELOG-ARCHIVE.md).

## v1.2.86 (2026-12-28)

- Adds experimental CarPlay native FM and DAB radio support (`#162`, `#147`, off by default, requires `Apps` or `Ultra` style): displays the car's FM station list, RDS text, and station logos inside CarPlay's Radio app, tunes via `/tmp/CANService` (`SetRadioFreqChange` / `SetRadioBandFreqChange`), and switches audio focus with `audio_play_request` without leaving CarPlay.
- Fixes `usb-control/payload.sh` so `vs-radio*` markers combined with other standalone USB markers (`cmd-all`, `lang-*`, `dock-*`, `aa-dpi-*`) run all markers in one insert (`ffc46e4`).
- Bundles `IONIQ Tools v2.8.54`: adds ignition auto-disable for Forward Attention Warning (`ioniqApp#96`, `E_DA_DAW_GAZE_ON_THE_ROAD_WARING` / `0x00DB` / `0x04C2`), fixes the Kia Blue Home tile label (`ioniqApp#95`), adds the CarPlay Radio selector and D-Bus recorder (`ioniqApp#97`), and hardens the physical button watcher (`ioniqApp#98`).
- Updates `README.md`, `docs/SUPPORTED.md`, and `docs/SETTINGS-GUIDE.md` with MY21-MY22 EU IONIQ 5 verification (`#161`) and new settings docs.

## v1.2.85 (2026-12-28)

- Exports active-leg navigation ETA and distance (`Hud::active_leg_eta()`) atomically to `/run/iap2bt/nav-eta` (tmpfs, `0644`, Smack `*`) across Android Auto multi-stop (`0x8006`/`0x8007`) and CarPlay (`0x5201`), working identically whether cluster TBT is handled by `addioCable` or onboard navigation (`ioniqApp#59`).
- Unlinks `/run/iap2bt/nav-eta` immediately on route cancel, arrival, daemon shutdown, or bridge stop.
- Bundles `IONIQ Tools v2.8.53` adding the Split-Screen EV Dashboard `Next Stop` mode with preconditioning timing advice and a one-tap start/stop preconditioning button.

## v1.2.84 (2026-12-28)

- Skips checksum verification on unused `usb-wifi/` files in `usb-control/payload.sh` only when `preflight.sh` confirms built-in Broadcom Wi-Fi and not `wifi: USB fallback`, keeping all deployed files (and all `usb-wifi/*` files on USB Wi-Fi units) fail-closed (`#161`).
- Adds four regression tests for built-in Broadcom vs USB fallback checksum verification in `tests/install-popup.sh`.
- Bundles `IONIQ Tools v2.8.52` adding the Kia Blue theme option and automatic `eco3.0` detection on Kia EV6 (`ioniqApp#95`).

## v1.2.83 (2026-12-28)

- Adds `docs/SETTINGS-GUIDE.md` with a plain-language reference for all `addioCable` and `IONIQ Tools` settings and links it from `README.md`.
- Bundles `IONIQ Tools v2.8.51` (`ioniqApp#94`) adding native drag-and-drop movable Home tiles with automatic third-page overflow and refreshed Hyundai, Kia, and Genesis icons.

## v1.2.82 (2026-12-28)

- Clarifies in `docs/USB-WIFI.md` that on no-Wi-Fi EV6 (`vbtd-63`) units without a USB Wi-Fi adapter plugged in, stock wired CarPlay and Android Auto stay untouched while wireless features (including CarPlay HUD TBT and Apple Maps EV routing) require a supported 5 GHz USB Wi-Fi adapter through a hub (`#160`).
- Bundles `IONIQ Tools v2.8.50` replacing the false reboot banner with a clear waiting-for-adapter status when no USB Wi-Fi dongle is attached.

## v1.2.81 (2026-12-28)

- Stops automatic battery preconditioning immediately on Android Auto or CarPlay route cancellation, including proto3 zero-byte `0x8003` `UNAVAILABLE` frames, and adds configurable minimum SoC (`10..50%`, USB marker `aa-precond-soc-<N>`, `#140`).
- Merges ten reliability fixes (`#150` through `#159`): pass-through of remapped keys when the watcher is absent, guarding CarPlay sub-page opens during Radio/reverse camera, isolating fast CarPlay reconnects from prior teardown, 15 s reconnect priority for the active phone after drops, restarting `iap2bt` and `hudshim` after failed home Wi-Fi joins, retrying 5 GHz after a one-off 2.4 GHz fallback, `MAX A/C` cancellation, volume pullback tracking, multi-marker `deploy` support, and call-list/IE log redaction.
- Bundles `IONIQ Tools v2.8.49` fixing the `AppNavi` OpenSSL symbol crash triggered by Statusbar `XMLHttpRequest` (`#146`).

## v1.2.80 (2026-12-28)

- Fixes steering-wheel `MODE` key interception in `libhudshim.so` from `0x01` (PTT/Voice) to `0x07` (`USER_INPUT_KEY_SWRC_MODE`), leaving Voice/Siri untouched (`ioniqApp#81`).
- Adds serial-layer interception for console star (`0x17`) and steering-wheel star (`0x02`) when mapped in `IONIQ Tools` so toggling Home lands cleanly on the 6x2 app grid instead of double-transitioning to the widget page.
- Bundles `IONIQ Tools v2.8.45` adding the on-screen automatic battery preconditioning toggle (`#140`).

## v1.2.79 (2026-12-28)

- Fixes missing right-hand split-screen pane on cold-boot Wireless Android Auto sessions (`#149`): compares outgoing `ServiceDiscoveryResponse` video resolution against `APP_SETTING_CONNECTIVITY_ANDROID_AUTO_SS` in PCL and performs a single clean reload/reconnect when mismatched, plus handles live split-screen toggles.
- Adds unit tests in `tests/aa-split.sh` and opt-out kill switch `/run/iap2bt/aa.nosplit_reconn`.

## v1.2.78 (2026-12-28)

- Adds configurable Android Auto display DPI (`80..400` or stock `240`) by rewriting `VideoConfiguration.density` in outgoing `ServiceDiscoveryResponse` frames while preserving `real_density` across both wireless and wired Android Auto (`#148`).
- Supports live configuration via `IONIQ Control`, USB markers (`aa-dpi-<N>`, `aa-dpi-stock`), or `aa_dpi=` in `/rw_data/om/iap2/display.conf`, with debounced wireless reconnect and tests in `tests/aa-dpi.sh`.
- Bundles `IONIQ Tools v2.8.43` with 9-language UI presets for Android Auto display scale.

---

For `v1.2.77` and earlier releases, see [docs/CHANGELOG-ARCHIVE.md](docs/CHANGELOG-ARCHIVE.md).
