# Vehicle state (CarPlay Climate, Car Page, Car Volume & Notices)

Status: **stable, opt-in (`vs-on` or 1-tap in IONIQ Control)**. Classic bottom-dock `vehicleStateProtocol` is the default (`Classic` in **IONIQ Control v2.7.3+** or `vs-classic`), with Full CarPlay Ultra (`Climate` & `Vehicle` apps + `Settings -> Themes`) available via 1-tap **`Ultra`** in **IONIQ Control v2.7.3+** (or USB marker `vs-ultra`), independently of climate permissions (`Off` / `View` / `Temp` / `Full`).
- Step 1, listening: car-tested 2026-12-22 (see "In-car result").
- Step 2, answering with **fixed values** + bottom dock: car-tested 2026-12-22, works.
- Step 3, the car's real climate, read only: **works in the car** (2026-12-22).
- Commands to the car, **off by default**: **work in the car** (2026-12-22, `cmd-temp` then `cmd-all`).
- **CarPlay Ultra expansion (2026-12-23..25, `v1.2.0`..`v1.2.44`):**
  - **Full CarPlay Ultra theme (`Climate` & `Vehicle` apps + `Settings -> Themes` + `uiSync`, automatic Split-Screen adaptation):** Negotiates `Theme::parse("44C9FA31EC:985:19.0")` in iAP2, `Center_Display` + virtual `Cluster_Display` (`type: 111` TCP drain sink before stock `320.17` `AirPlayReceiverSessionSetup`), `uiSync` (`lane 2` / `streamID 132`), and `.with_variant("DBX")` so iOS 26/27 unlocks the native **`Climate`** app, **`Vehicle`** app, and **`Settings -> Themes`** in full-screen `1920×720`. When Hyundai's **Use Split Screen** (`1280×720`) is open, `libcpaac.so` and `iap2vs` automatically step down from `44C9FA31EC`'s fixed `1920×720` `Center_Display` chrome to single-display **`Apps`** mode (`1280×720` + vertical Side dock) while `iap2bt` keeps the `44C9FA31EC` iAP2 theme pairing active — so CarPlay adapts cleanly to `1280×720` Split View with the native **`Climate`** & **`Vehicle`** apps still unlocked and zero Bluetooth re-pairing across Split-Screen toggles (`#74`).
    > **Important — one-time re-pair required when switching to `Ultra`:** If your iPhone was previously paired in Classic CarPlay mode, iOS caches the car's theme capability from initial pairing and refuses `uiSync` during RTSP `SETUP` until you **Forget This Car** once in iPhone `Settings -> General -> CarPlay`, forget the Bluetooth entry on phone + car, and **re-pair with mobile data enabled** so iOS downloads the Ultra theme asset. If you have not re-paired yet, `addioCable v1.2.44+` automatically falls back cleanly across `libcpaac.so`, `iap2bt`, and `iap2vs` (`/run/iap2bt/cpaac.ultra.backoff` + `Up::SetupFailed`) in ~3 seconds without tearing down Wi-Fi.
  - **Automatic initial DATC & USM CAN query (`SetDATCInitialRequest` + `SetUSMInitialRequest` in `v1.2.2`):** Queries `com.lge.car.micom` `/Can` on `iap2vs` startup and phone connect when climate frames have not arrived yet, so enabling CarPlay Ultra minutes after boot immediately populates current climate & seat state without touching the physical HVAC panel.
  - **Split-Screen-aware dock & Square-Corner safe-area (`vendor/cpaac.c`, `v1.2.44`, `#68`):** When `Dock Position = Auto` (`0`, default), `1920×720` Full-Screen uses the bottom climate bar (`edge = 1`) while `1280×720` Hyundai Split-Screen automatically uses the vertical side dock (`edge = 2`) so dual-zone temperatures and 4 app icons never overlap inside 1280 px; `drawUIOutsideSafeArea` stays `false` when rounded corners are active and switches to `true` when `cornerMasks = true` (`corners-on` / Square Corners) is enabled.
  - **11-bit + 29-bit CAN + persistent quiet-frame cache (`climate_can.rs`):** Accepts both 29-bit (`0x0E038001..0x0E038401`, IONIQ 6) and 11-bit (`0x380..0x384`, IONIQ 5 / EV6 / Inster / Elantra) climate frames, live telemetry (`0x418` heated steering wheel, `0x226`/`0x08822501` outside temp, `0x2FC`/`0x0BC2FA02`/`0x0C832001` SoC & battery temp, `0x25C` BMS energy Wh, `0x2B7`/`0x0AC2B502` GOM range, `0x227`/`0x08822502` odometer, `0x338`/`0x0CC33503` 12 V battery), and persists quiet state frames across reboots in `/rw_data/om/iap2/vs_kept`.
  - **Car Page (`SettingRow` + `Gauges` + `Engines`):** Populates CarPlay's Vehicle app with live **Battery %**, **Range**, **Battery temperature**, **Outside temperature**, **12 V battery**, **Odometer**, **Seats**, a **"Car home screen"** button, and a live two-way **"Rear window defogger"** switch (`0x038`/`0x15E` on `2D` Elantra/Inster, `0x4A1`/`0x414` on `3DHigh`; plus **"Heated steering wheel"** switch via `0x4CA` on `3DHigh`, and **"Open IONIQ Tools"**, **"Battery pre-conditioning"** switch, and **"Mute speed-limit warning"** button when `IONIQ Tools` is installed). Switching climate permissions (`View` / `Temp Only` / `Full Control`) hot-updates `/run/iap2bt/vs-cmd` in place without restarting `iap2vs` or interrupting active CarPlay `updateNotify` subscriptions.
  - **Car Page on 2D petrol cars (`climate_can.rs`, Elantra CN7_PE):** **Range** from `0x50C`, **Outside** from `0x383`, **12 V battery** as a voltage from `0x545` and **Odometer** from `0x56E`. They count only after `0x545` was heard, which the engine control unit sends. There is no fuel level: this car sends 0 in the field for it. Four rows only these cars have, at the end of the list: **Coolant** (`0x329`), **Gearbox** (`0x111`), **Average consumption** (`0x50C`) and **Next service in** (`0x1D5`, can stay `-` for some minutes after the start because the car sends it rarely).
  - **Drive data (beta) (`drive.rs`):** a last section on the Car Page with what `IONIQ Tools` works out from CAN: **Fuel now** (l/100 km, l/h when standing), **This drive** (fuel · cost), **0-100 · 80-120 km/h**, **Max braking · acceleration · cornering** (g) and **Hard braking · acceleration** (counts); the fuel rows only on cars that are not electric. `iap2vs` decodes nothing for it, it reads `/run/ioniqapp/drive-data` (`key=value`, layout in `drive.rs`) with its 2 s housekeeping and sends a row only when its text changed. A live G meter is left out on purpose: these are rows of text, and what refresh rate iOS takes for them is not known. The section exists only when the file is at most 5 s old; `cpaac.vspi` follows within 2 s, so it comes and goes with the next CarPlay connection. If the file goes away during a session the rows show `-`. Without the file the description is byte for byte the same as before, and with it no other row changes its id. A car that already fills the page (27 places) gets no "Hard braking" row. All three styles get the same rows. **Not seen in a car yet.**
  - **Car Volume (`volume.rs`):** Bridges CarPlay's volume sliders (`Car`, `Navigation`, `Phone`, `Siri`, `Music`) to Gen5W_L `org.genivi.audiomanager` (`GetListMainSourceSoundVolume` + `com.lge.car.micom.audio` signal listener; read-only by default, write-enabled under `cmd-all` with a `35/45` safety cap). In full CarPlay Ultra a volume change made with the knob or the steering wheel is not pushed to the iPhone, because iOS would draw its own volume overlay on top of Hyundai's bar (`#116`); the iPhone gets the level when it reads it. `touch /rw_data/om/iap2/vs_volume_live` brings the live updates back.
  - **FM radio (`radio.rs`, opt-in `vs-radio`, #147):** Fills CarPlay's Radio app from the tuner messages of the MCU (`com.lge.car.micom.radio` / `.tmc`): stations that can be received, the tuned one, RDS text. The layout comes from CAN logs and a D-Bus recording of one Gen5W_L EU car (`NotifyStationListUpdate`, `NotifyRadioFreqUpdate`, `NotifyRDSTextUpdateEvent`). What plays comes from `com.lge.car.micom.audio` `NotifyAudioMainCHChange` (`<10 FM, 12 AM, c0 DAB, 4c CarPlay> 00 ff`) and once from `ask_appmanager_audio`, because the tuner often says nothing when the car goes from FM to DAB. A tap on a station sends `SetRadioFreqChange` (`0x120`: `10 <PI> ff <10 kHz>`) while FM plays, else `SetRadioBandFreqChange` (`0x128`: `10 00 <10 kHz> 03 <PI>`) and then `audio_play_request(0, 16, 0)` to `AppEURadio`, as ApplicationManager does (FM and DAB are one app, 192 = DAB). `micommanager` takes tuner commands only from programs on its list and answers all others with an empty "ok", so `/tmp/CANService tune` sends them, like the climate commands. If the tuner does not report the station within 1.5 s it is asked again, at most three times; if the sound does not come within 5 s, a notice says so. The MCU's own `0x110` for the source belongs to the AudioManager and is not sent. `AppEURadio` broadcasts what it shows as `signalCallbackFromApp` on the session bus (name, radio text, path of the logo; layout in `radio.rs`, `App`): the only source for DAB. There is no known list of DAB stations and no call to choose one; Next is the car's own key 312. Logos (`radio_logo.rs`): the path the app showed for that PI, the PNG saved by PI in `/rw_data/app_data/common/coverart/radio`, or `stationLogoId` from the car's SQLite database (`/app/share/AppEURadio/StationLogo/*.db`) by name, and by PI once two known logos give the rule for `linkingId`; pictures may be PNG or ASTC, also LZ4 packed. Names and logo paths are kept in `/rw_data/om/iap2/vs_radio_known`. Pause: no pause of the car's radio is known, so the media volume (source 144) goes to 0 and back with Play, another station or source; `/rw_data/om/iap2/vs_radio_paused` holds the old step for a restart in between.
  - **Car Notices (`/run/iap2bt/vs.notice`):** Any script can write `<sf-symbol>|<title>|<text>` lines to `/run/iap2bt/vs.notice` to populate CarPlay's Notification History (up to 10 entries) and display notices.
  - **Slider-drag & teardown stability (`iap2vs.rs`, `climate_cmd.rs`, `vendor/cpaac.c`):** Coalesces coupled slider updates (`450 ms` holdoff) and guards `AirPlayReceiverSessionTearDown` against `SendiAPMessage` races.

## Why

iOS 26+ can show and drive the car's climate (dock temperatures, fan, seat heating, ...) when the
receiver negotiates the `vehicleStateProtocol` feature. This is what LIVI and the Android Gen5W
"CarPlay Ultra-Lite" mod do. Two observations from this car (iOS 27.3) make it reachable here:

- The phone **already offers** `vehicleStateProtocol` in the session SETUP to the stock 320.17.6
  receiver. The SETUP dump in `cpaac.log` lists: `uiContext, viewAreas, cornerMasks, focusTransfer,
  h.264Level5.1, mainBuffered, altScreen, enhancedSiri, hevc, vehicleStateProtocol,
  sessionManagement, videoPlayback, logTransfer, iAPChannel`.
- `vendor/cpaac.c` already intercepts what is needed: `/info` (`AirPlayCopyServerInfo`), the SETUP
  reply (`enabledFeatures`), the type-130 data streams (`PairingSessionDeriveKey` with the
  pair-verify session, and `chacha20_poly1305_decrypt_all_64x64` to read them). The iAP stream uses
  all three.

## Listening (`vs-on`)

1. `/info` gets `vehicleStateProtocolInfo`: LIVI's car description (climate with two zones, seats,
   fuel/range, tyres, audio, ...). It is built on the host by `build/iap2-bridge/gen_vspi.sh` from
   LIVI's `livi-cp` source at the revision `iap2bt` already pins, then shipped as
   `usb/iap2/vspi.bplist` (about 53 kB). Based on LIVI by Lasse Heitgres.
2. The session SETUP reply gets `vehicleStateProtocol` in `enabledFeatures`, next to `iAPChannel`.
   iOS ignores the `/info` entry unless the feature is negotiated there.
3. The two vehicle-state stream SETUPs (type 130, `clientTypeUUID`
   `3E2F3C61-AAD0-42CB-A8AA-BF22186DA62E` normal lane and `FF4A6720-F2BE-4F56-A3E1-DB3B4E37D634`
   high-priority lane) are accepted:
   - keys come from HKDF(pair-verify secret, `DataStream-Salt<seed>`,
     `DataStream-Output-Encryption-Key`);
   - each lane gets a TCP listener; the reply is `{type 130, streamID 130/131, dataPort}`, appended
     to the SDK's own reply;
   - the frames are `[len u16 LE][ChaCha20-Poly1305 ciphertext][tag 16]`, aad = the 2 length bytes,
     nonce = the frame counter.
4. Every package the phone sends is logged in `cpaac.log` (`vehicle state N: <- #n kind ... type ...
   token ..., <size> B: <first 96 bytes hex>`) and appended whole to `/run/iap2bt/vs-N.bin`
   (1 MB cap). `collect` copies both files to `collected/`, plus `vehicle-state.log` (the shim's lines
   about the test from the whole `cpaac.log`). `/run` is a tmpfs: collect **before** switching the car off.
   The `.bin` files are raw (not redacted) and stay out of the shareable archive.

Without `iap2vs` (its FIFOs missing) the shim stops there: it listens and answers nothing.

## Answering (`vs-on`, `iap2vs`)

```
iPhone <== lanes (sealed) ==> libcpaac.so <== cpvs.up / cpvs.down ==> iap2vs (LIVI VehicleState)
```

- `build/iap2-bridge/iap2vs.rs` wraps LIVI's `VehicleState::handle`. `gen_vspi.sh` builds it (static
  musl) from the same LIVI source as `vspi.bplist`, so the description and the answers are the same car.
  It is a process of its own: a fault there cannot take `iap2bt` or AppProjection down. The bridge
  starts it with `iap2bt` (`start_vs`), and the AP keeper restarts it up to 5 times.
- It opens its two FIFOs and one receive-only CAN socket (next section). What the phone writes is logged,
  then the car's value is sent back: **a control moved in CarPlay returns to the car's setting.** Values
  other than the climate stay LIVI's defaults (tyre pressure undefined). (The test of 2026-12-22 below
  was an earlier build with fixed values, 21.0 C on both sides.)
- FIFO messages: `['V' 'S' lane 0][session tag u32 BE][length u32 BE][OPACK]`. The shim drops answers
  whose tag is not the current session's.
- To the phone: package kind `asyn`, type `cmnd`, token 0, cut into frames of at most 0x4000 bytes, sealed
  with `DataStream-Input-Encryption-Key` and a frame counter per connection. A `sync` package also gets
  an empty `rply` with its token. `updateNotify` goes out on the high-priority lane.
- `/info` also gets LIVI's `displayPanels` (the main display's panel and an instrument panel).

## The car's climate, from CAN (`climate_can.rs`)

Heard on CAN, never sent. The socket is bound to **every** interface: on the unit `can0` is flagged down for
good and still receives, and a socket bound to it reads `ENETDOWN` (the failure of the first car test). Layout of the third-generation cars from the unit's own `AppHomeScreen`
(`AppClimateModel`, the bit tables of its frame decoder) and `TmsRemoteApp`; ids are `key << 8 | chunk`.

| Frame | Fields (byte.bit, length) |
|---|---|
| `0E038001` (0x380) | 3.0 8 driver C, 5.0 8 passenger C, 4 and 6 the same in F, 7.0 2 display state |
| `0E038201` (0x382) | 3.0 4 vent mode, 5.0 2 unit, 5.2 2 AUTO, 6.0 2 A/C, 6.2 2 intake |
| `0E038301` (0x383) | 3.4 2 SYNC |
| `0E038401` (0x384) | 3.0 4 blower, 4.4 2 driver only |
| `0x496` / `0x475` | driver / passenger seat: 0.0 3 option, 0.3 4 state |

- Temperature `14 + raw / 2` C (6..26 = 17..27, 1 = LO, 254 = HI, 0 = blank). Blower 0 or step + 1. Intake
  1 recirculation, 2 fresh. Seat 2 off, 6/7/8 = heating 1/2/3, 3/4/5 = ventilation 1/2/3. The unit's DLT logs of 2026-12-11 agree
  (18 / 18, AUTO 1, intake 2, SYNC 1; seat 6 then 2), and so does the capture of 2026-12-21 (climate off).
- Vent mode: 1 face, 2 face + feet, 3 feet, 4 feet + windshield, 0 automatic, 5 front defrost (A/C on, blower up).
  10 is a stop of the direction button between 4 and 1; its outlets are not known.
- In-car result (2026-12-22): the first frames came at 13.1 s of uptime (`iap2vs` ready at 12.3 s) and again at 17 s, before
  the phone connected, so the real values were there from the start. Both temperatures, fan, AUTO, A/C, SYNC,
  recirculation, vent direction, driver seat 3-2-1-off and climate off/on were received and shown.
- Not covered by that test: the passenger seat levels (only "off" was received), a climate write from CarPlay falling
  back to the car's value, and the defrost code (5 instead of 10), corrected afterwards.
- LIVI's description has 7 fan steps, the car 8: the top one shows as 7.
- LIVI declares the seats as heating 0..2. iOS's level is signed (below 0 is ventilation), so `gen_vspi.sh` patches
  LIVI for it: each seat's own range (below), negative numbers in the plist, "on" for any level but 0, and iOS's one-byte -1
  (`0x07`), without which the message is dropped.
- These frames come **only when something changes**. AppHomeScreen asks the MICOM for them at every start,
  after `iap2vs` is up (about 12 s of uptime), so it should hear them; until then CarPlay shows the climate as
  off. `/run/iap2bt/vs-climate` keeps the last ones for a restart of `iap2vs`.
- `iap2vs decode E038001#0000001112131401 ...` prints what frames mean; every change is in `iap2vs.log`.

### What each seat has

Bits 0.0-0.2 of `0x496` / `0x475` are the car's `SeatOptSta`, numbered as the stock climate screen's
`E_REAT_SEAT_OPTION`: 0 none, 1 / 2 heating with 2 / 3 steps, 3 / 4 ventilation with 2 / 3 steps, 5 / 6 both with
2 / 3 steps. The IONIQ 6 of these tests sends 6 on both seats.

- CarPlay is only offered what the seat has: `iap2vs` rewrites the description (`cpaac.vspi`) when it hears the
  options and keeps them in `/rw_data/om/iap2/vs_seats`, so that the next boot starts with them. Without this, iOS's
  button would go on to a ventilation that is not there and could stay stuck before it.
- Not heard yet (the very first boot): heating only, 3 steps. A change counts from the next phone connection.
- A level the seat does not have is never sent.
- Two-step seats: high and low, the stock screen's order (heating 8, 6; ventilation 5, 3).
- Only option 6 exists on a car we can test; the others are checked with unit tests and a simulated car.

## Commands to the car (`cmd-temp` / `cmd-all`, `climate_cmd.rs`)

In-car result of `cmd-temp` (2026-12-22, IONIQ 6, 260128): 11 driver temperature changes from CarPlay, 11 confirmed by the
car on CAN within 0.4 s, one `4A0` frame each, no retry and no arrow frame.
`cmd-all` (same day): SYNC on, A/C on, blower 2..5 and vents 1..3 confirmed on CAN; passenger temperature, AUTO and the
seats worked according to the driver, their log was lost in a reboot. Not seen: the arrow frames, vents 4. Only the
IONIQ 6 was tested; without the climate frames above on CAN nothing is sent. A tap in CarPlay becomes the stock climate screen's own command: D-Bus
`com.lge.car.micom` `/Can` `com.lge.car.micom.can` `SetCANMicomRecv(ay)`, 11 bytes `[id hi][id lo][8][d0..d7]`, `FF` =
no request. The bytes come from running AppHomeScreen's own setters (`mmusSetUSMCANMicomRecv3DHigh`, 260128) in an
emulator; the unit tests compare with them.

| Setting | Frame | Marker |
|---|---|---|
| set temperature | `4A0` d0 driver / d6 passenger = (C - 14) x 2, 17..27 C | both |
| one notch (when the direct value has no effect; LO, HI) | `49F` d0 `7F`/`BF` driver up/down, `DF`/`EF` passenger | both |
| blower 1..8 | `49F` d1 = (step + 1) << 4 \| F | `cmd-all` |
| vents (face, face + feet, feet, feet + windshield) | `49F` d3 = `1F`..`4F` | `cmd-all` |
| AUTO off/on | `49F` d4 = `3F`/`7F` | `cmd-all` |
| A/C off/on | `49F` d5 = `3F`/`7F` | `cmd-all` |
| climate off | `49F` d1 = `0F`, then all `FF` 300 ms later | `cmd-all` |
| climate on | `49F` d4 = `7F` (AUTO) | `cmd-all` |
| front defrost (MAX DEFROST and front window buttons) | `49F` d5 = `F7`, then all `FF` 300 ms later | `cmd-all` |
| rear window heating off/on | `4A1` d1 = `3F`/`7F`, then all `FF` 300 ms later | `cmd-all` |
| MAX A/C (*) | the car has none: 17 °C (its panel has no LO), A/C on, blower 8; off: the settings from before | `cmd-all` |
| recirculation off/on (**) | `49F` d4 = `F3`/`F7`, then all `FF` 300 ms later | `cmd-all` |
| SYNC off/on | `4A0` d3 = `F7`/`FB` | `cmd-all` |
| seat off, heating 1..3, ventilation 1..3 | `4A2` d4 = 2, 6..8, 3..5 in the high (driver) or low (passenger) half, then all `FF` 120 ms later | `cmd-all` |

**The Kia Sportage NQ5 on firmware `260319`** takes the same frames, with these differences. `iap2vs` knows it by
`/etc/version.txt` together with the vehicle code of the unit's own programs (`-pvv:0x1A`, kept in
`/rw_data/om/iap2/vs_pvv`). Nothing changes on any other car or firmware.
- One frame per command: no all `FF` after off, front defrost, rear window and recirculation (the seats keep theirs).
- Climate off is the climate screen's own button: `49F` d1 = `0F`, then at once `49F` d4 = `DF`.
- AUTO pressed while AUTO is on is the next of its three levels, so it is sent once. "On" and
  "defrost off" are the same button: it is not pressed again within 3 seconds.
- The fan slider moved up while the climate is off sends climate on (AUTO); the car then picks the fan step.
- Not sent: vent mixes other than the four above, MAX A/C and A/C while the climate is off, rear seats, the steering
  wheel key and the initial request. They were not tried on that car, and `call` refuses their frames.
- The climate frames come as `380` / `382` / `383` / `384`, each only when it changes.

### 2D (`SecondeLow`) Climate Write-Control (Elantra `CN7_PE`, Inster — `v1.2.36+`)

Verified against `AppClimateModel::mmusSetUSMCANMicomRecv2D` (`AppHomeScreen` `260820`), `VH_SecondLowVehicleManager` (`AppVH` `260820`), and a live EU Hyundai Elantra `CN7_PE` (`260820`) `SetCANMicomRecv` TX/RX capture (`#2`, `@Adrixop95`). On `2D` platforms (`CANService` gen `0`, `0x131..0x135`), even the stock touchscreen temperature slider steps `0.5 °C` at a time via `0x034` byte 0 rather than sending a direct setpoint frame:

| Setting | 2D `SetCANMicomRecv` Frame (`[00, id, 08, d0..d7]`) | Marker |
|---|---|---|
| driver / passenger temperature step (`±0.5 °C`) | `034` d0 = `FD` / `FE` (driver up/down), `F7` / `FB` (passenger up/down) | `cmd-temp` & `cmd-all` |
| blower 1..8 | `034` d1 = `F0 \| (step + 1)` (`F2`..`F9`) | `cmd-all` |
| vents (face, face + feet, feet, feet + windshield) | `034` d3 = `F1`..`F4` | `cmd-all` |
| AUTO off/on | `034` d4 = `FC` / `FD` | `cmd-all` |
| A/C off/on | `034` d5 = `FC` / `FD` | `cmd-all` |
| climate off / on | off: `034` d1 = `F0` then `034` d4 = `F7` (20 ms); on: `034` d4 = `FD` (AUTO) | `cmd-all` |
| recirculation off/on | `034` d4 = `CF` / `DF`, then all `FF` 300 ms later | `cmd-all` |
| front defrost | `034` d5 = `DF`, then all `FF` 300 ms later | `cmd-all` |
| rear window heating off/on | `038` d1 = `FC` / `FD`, then all `FF` 300 ms later (`d0`, `d3` side windows refused) | `cmd-all` |
| SYNC off/on | `036` d3 = `DF` / `EF` | `cmd-all` |
| seat off, heating 1..3, ventilation 1..3 | `03D` `[00, FF, FF, FF, FF, d5, FF, FF]` (`d5` low nibble = driver, high nibble = passenger), then `[00, C0, 30, 03, FF, FF, 00, 00]` 120 ms later | `cmd-all` |

- **2D Full-Control state sync (`v1.2.37`):** On `2D` (`CN7_PE`, Inster), `0x132` `d[1]` bits `2:0` encode `DATC_AutoDisp` intensity (`0 = Off`, `1..=5 = Low / Med / High / LO-Max`), `0x132` `d[4]` bit 4 (`0x10`) and `mode == 0x0A` (`10`) report manual Front Defrost, live temperature slider drags debounce for `350 ms` before stepping `0x034` `d0` directly to the settled target, `auto -> true` / `maxDefrost -> true` are capped to single-shot per tap so delayed CAN replies never cycle Auto Intensity or toggle Front Defrost off, `MAX A/C` aligns `2D` `LO` (`16.0 °C`) + `recirculation = true` + `ac = true` + `fanLevel = 8` with LIVI, and `VehicleState::set_climate` uses `switch_by_level` without running phone-UI `follow_auto` / `keep_zones_synced` / `run_max_ac` heuristics on car CAN updates.

(*) First version aimed at LO and gave up at 17 °C, so the button went out again (car log of 2026-12-22); the 17 °C
version is confirmed on CAN: 17 °C, A/C and blower 8 within 0.6 s, then back to 22 °C and AUTO. Rear window (both ways, state on `0x414`) and Siri with AUTO: confirmed in that log. On, off and front defrost were confirmed on CAN on 2026-12-22 (within 0.3 s).
On, off, both windows: read in the voice control's code (AppVH, `VH_ThirdHighVehicleManager`, 260128), not on the
climate screen: action "climate" 1/2 = on/off, action "vents" 1 = the windshield (2..5 are the four vent modes above).
Its field table (byte, first bit, length) gives the same bytes as the climate screen for blower, vents, AUTO and A/C. It has
no "defrost off", and sending the same button again does nothing (car test): leaving defrost goes back to the vents that were
open, else AUTO, else face + feet. `4A1` also moves the side windows (d0, d3): refused by the sender.
The rear window's state is read from `0x414` d7.0 (AppVH `IntelIcu05`; TmsRemoteApp knows the id too); if the car never sends
it, the command goes out once without a confirmation.

(**) No stock program shows it. On: found on 2026-12-22 by trying, one tap at a time, the fields of `49F` those programs leave
unused (first value tried). `FB` and a second `F7` do not switch it off; `F3` was inferred from AUTO and A/C, which
use 0 = off, 1 = on in the same message. Both confirmed on CAN (2026-12-22, IONIQ 6): four times on, four
times off, one send each, done within 0.3 s.

**Siri** (car test of 2026-12-22): "climate to 20 degrees" writes the temperature and, in the same instant, A/C on, which made the
car leave AUTO; with AUTO on that A/C is no longer sent. "Climate on AUTO" writes only A/C on; when A/C is on already and AUTO is
off, which a tap cannot produce, it is taken as AUTO. With A/C off it cannot be told from a tap.

- Each tap is a goal: send, wait for the car to confirm **on CAN**, 3 tries without a move, then the car's value goes
  back to CarPlay. Nothing is sent with the climate off (except the seats, climate on and defrost on) or before the car has shown the value.
- The sender accepts only the frames above. `4A2` also carries the charge door (d3): refused.
- The micom daemon checks the caller's file name, so the bridge stages a copy of `iap2vs` as `/tmp/CANService` (a name
  in its list that nothing on the unit uses). A call it ignores still returns normally: only the CAN answer is proof.
- `/run/iap2bt/vs-cmd` is read at every tap; `cmd-off` removes it, which stops the commands at once.

## Disconnect & Teardown Crash Root Causes & Fixes (2026-12-23)

Two cuts were observed in the initial `cmd-all` car test of 2026-12-22 (~1 and 2 minutes after connection, with the second occurring 0.1 s after the 4th step of a blower slider drag, and `AppProjection` crashing with `SIGSEGV` 8 s after the first cut). Root-cause audit of `iap2vs.rs`, `climate_cmd.rs`, `vendor/cpaac.c`, and `libAirPlay.so` identified and fixed both mechanisms:

1. **Contradicting same-turn `updateNotify` ping-pong & unthrottled slider-drag goals (`iap2vs.rs`, `climate_cmd.rs`):**
   - When the phone wrote a coupled control (e.g. `fanLevel` while `AUTO` was on, or `passengerTargetC` while `SYNC` was on), `state.handle()` ran LIVI's `rules.rs` (`auto -> false, fanAuto -> false`) and queued `updateNotify #1`, and then `iap2vs.rs` immediately ran `state.set_climate(&frames.climate())` in the same loop turn where `Commands::pending()` only held `fanLevel` (not coupled neighbors `auto`, `fanAuto`, `zonesSynced`, `maxAc`, etc.), appending a contradicting `updateNotify #2` (`auto -> true, fanAuto -> true`) into the same burst.
   - In addition, replacing an in-flight `Goal` during a rapid slider drag reset `sent: None`, bypassing the `300 ms` `GAP` and bouncing intermediate CAN echoes back at the active drag.
   - **Fix:** `Commands::ask()` now preserves `sent` when updating an in-flight goal (coalescing slider drags cleanly to `300 ms`), `Commands::pending()` holds all coupled neighbor characteristics (`auto`/`fanAuto`/`maxAc`, `zonesSynced`/temperatures, vents/defrost), and `iap2vs.rs` suppresses `frames.climate()` rollback reconciliation on `Event::Phone` turns and during a `450 ms` touch/drag quiet holdoff before reconciling cleanly once the gesture settles.
2. **`AppProjection` `SIGSEGV` (`signal 11`) 8 s after an abrupt disconnect (`vendor/cpaac.c`):**
   - In `libAirPlay.so`, when keepalive times out ~8 s after an abrupt stream drop, `AirPlayReceiverSessionTearDown` (`0x1763e`) frees `MirroredRingBuffer`, `AirTunesClock`, and the event socket *before* `AirPlayReceiverSessionPlatformFinalize` runs, leaving `g_session` non-NULL while `tun_down_thread` (e.g. `EvChannel`'s 10 s `0xA101` heartbeat) could call `AirPlayReceiverSessionSendiAPMessage(g_session)`, and an older session's delayed `Finalize` could shut down listeners already opened by a reconnecting session's `SETUP`.
   - **Fix:** Interposed `AirPlayReceiverSessionTearDown` to clear `g_session` under `g_sess_mu` *before* `libAirPlay` frees session internals, scoped data-stream listeners and `g_vs_tx` sockets to their owning `session` pointer (`ds_shutdown_session`), and added `CFStringGetCString` fallback (`cfstr_read`) wherever `CFStringGetCStringPtr` can return `NULL`.

## Audio in the Classic, Apps and Ultra styles

All three styles use the same decoding and playout code in `vendor/cpaac.c` (exact-frame timeline and smoothed delay,
see [fixAudio.md](fixAudio.md)). Nothing in it depends on the style. What differs is the session setup: `Classic` needs
no re-pairing and no theme download. Only the car's radio in CarPlay (`vs-radio`, experimental) has audio handling of
its own.

A style's audio counts as car-verified only with a log of a real drive in exactly that style (#189):

| Style | Still needed |
|---|---|
| `Ultra` | One drive on `v1.2.102` or later with music and at least one Siri request or phone call (stream `102` to `100` and back), and `glitches +0` in `cpaac-run.log`. `iap2bt.log` belongs to it |
| `Apps` | One drive in `vs-apps` with exact-frame playout and `glitches +0` in `cpaac-run.log` |

An older `Ultra` drive is in #189 (Elantra CN7_PE, `v1.2.64-beta3`): 66 minutes of music without a glitch, then two
breaks of the connection.

## Climate controls in the Ultra and Apps styles

Status: **works in the car** in the Ultra style (owner test and photos on `v1.2.42`, IONIQ 6 EU `260128`,
2026-12-25). The Apps style is host-tested only.

The full climate popover belongs to the bottom dock of the classic mode. With the Ultra theme the dock is on the
side, `dock-bottom` has no effect (issue #32), and the Climate app shows one card per seat. In that card iOS puts
temperature, fan and vents in three columns and pins the seat button at the place of the third one, so the seat
button covers the first vent (seen on an IONIQ 6; the Climate app of iOS 26.1 has the same fixed position).

The Apps style has the same Climate app. So in both styles, on a car with heated or ventilated seats, `iap2vs` leaves
the vents out of the description, and the Car page offers what the card does not. The rows are always there, so that
the permission can change during a session; without `cmd-all` a tap is refused and the switch goes back.

- **Climate**: on/off, front defrost (MAX), and the car's four air directions. Switching the chosen
  direction off gives AUTO.
- **Seats**: the current levels, then one button per seat for heating and for ventilation (only what the seat has).
  A tap goes 3, 2, 1, off. On 3Gen cars whose CAN frames `0x438`/`0x453` report rear heated or ventilated seats,
  a rear-seat status line and rear left/right buttons appear in this same **Seats** section of the CarPlay
  **Vehicle / Car** app (including in Classic mode), because Apple's 2-zone Climate app renders cards only for
  the front temperature zones.

They use the same closed command list as the Climate app. The classic mode is unchanged.

## Bottom dock (`dock-bottom`)

iOS shows the climate in the dock only when it is at the bottom, and this SDK sends no `viewAreas`.
The shim gives the main display one full-screen view area with `viewAreaStatusBarEdge` 1 (0 automatic,
1 bottom, 2 side), `cornerMasks` false, `initialViewArea` 0 and no adjacent areas, as LIVI and CarPlay
Ultra-Lite do. `viewAreas` is not added to `enabledFeatures` (Ultra-Lite does not either).
It is independent of `vs-on`: flag `/rw_data/om/iap2/dock.conf`, live file `/run/iap2bt/cpaac.dock`.

## How to run it

On the stick: `deploy` + `vs-on` + `dock-bottom` together, or the markers alone on an installed unit.
- `vs-on` alone needs a unit that already has `/rw_data/om/iap2/vspi.bplist` (deployed by a bundle
  that ships it). Otherwise CONTROL.log says so and nothing changes.
- It applies live from the next phone connection, and the flag (`/rw_data/om/iap2/vs_listen`)
  keeps it on across boots.

Then: connect the phone, use CarPlay for a few minutes, open the climate/vehicle pages if iOS shows
any, then a stick with `collect`.

Read:
- `collected/iap2vs.log`: what the phone asked for and set, and the size of each answer.
- `collected/vehicle-state.log`: `vehicle state: ON`, `dock: view area ...`, `enabledFeatures: [iAPChannel,
  vehicleStateProtocol]`, then `vehicle state 0/1: SETUP answered - listening on port ...`,
  `phone connected`, then the `<-` package and `-> answer` lines.
- `python3 scripts/vs-decode.py collected/vs-0.bin collected/vs-1.bin` decodes the packages:
  header, OPACK body, and the nested `pluginData`.

## Turning it off

- `dock-default` on a stick: the stock dock again, live and for the next boots.
- `vs-off` on a stick: live (next phone connection) and for the next boots. No reboot.
- Without a stick, a normal `deploy` keeps the flag; `vs-off` with the deploy removes it.
- If CarPlay misbehaves with the test on, `vs-off` is enough. The rest of the shim is unchanged:
  the iAP stream reply is byte-for-byte the same as before.

## Off-car verification (2026-12-22)

The new code was run in an x86_64 container on the unit's own glibc 2.25 and `libCoreUtils.so`:
- `/info` with the description, re-serialised identically by the car's CF-lite;
- the SETUP reply with both features;
- stream selection (iAP + 2 lanes; uiSync and others left to the SDK; lanes refused when off) and
  the merged reply;
- a lane receiving two packages over three sealed frames, reassembled and dumped byte-exact;
- a frame that does not authenticate closes the lane.

Answers and dock, same container with the real `iap2vs` and the three requests recorded in the car:
- 30180 bytes of answers in 4 frames, opened and decoded: `configResponse`, then `registerResponse` with
  all 46 climate/seat/tyre/closure values, then 2 of the 13 navigation ones (the rest "no value", as LIVI);
  each `transactionID` comes back byte for byte;
- a `sync` `writeRequest` (driver 22.5 C): `rply`, `writeResponse` with no error, `updateNotify` on the other lane;
- a reconnection restarts the counters; an answer to an ended session is dropped; stray FIFO bytes are skipped;
- the `/info` display with the view area and the panels; `start_vs`/`stop_vs` under the car's busybox 1.23.2.

## In-car result (2026-12-22, IONIQ 6, 260128, iOS 27.3)

Step 1 works: iOS accepts the description and opens both lanes. CarPlay itself stayed up.
- `enabledFeatures: [iAPChannel, vehicleStateProtocol]` in the SETUP reply, `/info` with the description.
- About 1.3 s after the iAP stream the phone set up and connected both lanes. The normal one stayed silent.
- On the high-priority lane it sent three packages (kind `asyn`, type `comm`, reply token 0), then
  nothing more until the logs were collected about two minutes later:
  1. `{command: configRequest, transactionID}`
  2. `registerRequest` for 46 characteristics: climate (512: target and current temperatures of both
     zones, fan, recirculation, auto, sync, vents), seats (1024), tyres (2048), 4864
  3. `registerRequest` for 13 navigation characteristics (256)
- All 59 ids exist in the description. So the phone waits for our `configResponse` and values.
- No dock temperatures or climate controls on screen, as expected: nothing was answered, and the
  `/info` main display has no `viewAreas` (iOS draws the dock climate only with the bottom dock).

## In-car result, fixed values + bottom dock (2026-12-22)

- iOS draws the bottom dock with both temperatures (21,0) and the whole climate panel: power, defrost,
  sync, recirculation, vents, fan, AUTO, A/C, MAX A/C, seat heating.
- It follows far more than while listening (first screen, then the panel, vehicle, media and history values).
- All its writes were `asyn` on the high-priority lane, one characteristic each, and it kept what we answered:
  driver -0.5 -> `520: 20.5`; seat heating 2 then 1 -> `1026: 2`, `1026: 1`; MAX A/C -> `516: true`.
  LIVI's rules then set both targets to 16 (shown as LO), fan 7, recirculation on, auto off.
- The car's own climate display stayed at 22.5: nothing reached the car. No lane errors, no lost answers.
- Known iOS 26/27 widescreen (`1920 × 720`, `8:3`) horizontal bottom-dock layout quirk: when `viewAreaStatusBarEdge = 1` forces a bottom dock on the full-width `8:3` panel, iOS draws the clock/battery behind centered dock icons regardless of DPI (`292 × 110 mm` vs `344 × 129 mm`) or `drawUIOutsideSafeArea`. Workarounds: switch CarPlay Dock Position to **`Side`** (`dock-default` or 1-tap in **IONIQ Control**), use Hyundai Split-Screen (`1280 × 720`, `16:9`), or opt into Full CarPlay Ultra (**`Ultra`** in **IONIQ Control v2.7.3+** or `vs-ultra`, side dock + dedicated `Climate` & `Vehicle` apps).

## In-car result, seat ventilation (2026-12-23)

- One iOS button does both: heating 3-2-1-off, then ventilation 3-2-1-off. The whole cycle was sent and done by the
  car on the driver's seat, one frame per step, in about 0.15 s. Levels set in the car reach the phone.
- Passenger seat: heating 3-2-1-off seen in the log; ventilation works according to the driver (no log).
- Known display fault: CarPlay shows ventilation 2 as 3 and 1 as 2. The phone itself writes -2 and -1 and gets the
  same values back, so the level is right and only iOS's drawing is off. No workaround known.

## Next steps

1. Verify `drawUIOutsideSafeArea = false`, Car Page controls, and Car Volume sliders across additional vehicles and iOS builds.
2. Confirm long-session stability after the slider-drag `updateNotify` coalescing and teardown race fixes.
