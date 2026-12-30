# Changelog

Notable changes to `addioCable` (wireless CarPlay and Android Auto for Linux Gen5W_L head units). Older entries are in [docs/CHANGELOG-ARCHIVE.md](docs/CHANGELOG-ARCHIVE.md).

## Unreleased

- Aligns the stable All-in-One build guard with release publication: any hyphenated version is a pre-release, including `preview` suffixes. Stable tags refuse pre-release IONIQ Tools before its build and AIO packaging; pre-release tags can bundle them.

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
