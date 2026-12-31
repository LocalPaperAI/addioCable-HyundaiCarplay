# Beginner's Guide to Every Setting (`IONIQ / Kia / Genesis Control` & `addioCable`)

New to **IONIQ Tools** (`IONIQ Control` / `Kia Control` / `Genesis Control`) and **addioCable**? This guide explains **every single menu, toggle, and option in plain English** — no coding or car-hacking background required.

> [!TIP]
> **Built-in Help in Your Car:** While sitting in your car, you can also **tap the name/title of any setting** inside `IONIQ Control` to open an on-screen explanation right on the head unit!

---

## Quick Start: Recommended Everyday Setup (For 95% of Drivers)

If you just installed the All-in-One package (**`IONIQ-AIO-USB-*.zip`**) and want the best "get in and drive" setup without tweaking dozens of buttons:

| Setting | Recommended Value | Why |
|---|---|---|
| **CarPlay Wireless** & **Auto-start on boot** | **ON** | Connects your phone automatically every time you start the car |
| **Auto-confirm safety disclaimer** | **ON** | Skips the startup *"Confirm"* countdown screen automatically |
| **Auto-open CarPlay / Android Auto** | **ON** | Switches from the Hyundai/Kia Home screen straight to CarPlay / Android Auto once connected |
| **Fast Boot (Navigation later)** | **ON** | Makes the screen interactive ~10 seconds faster when you turn on the car |
| **Block OTA Updates** | **ON** | Stops over-the-air updates from wiping your jailbreak (Bluelink / Kia Connect & SOS still work 100%) |
| **CarPlay Climate & Car Page** *(iPhone)* | **Full** *(Style: **Classic** or **Apps**)* | Lets you see/adjust cabin climate & view live car stats inside CarPlay with zero re-pairing |
| **Android Auto Display Scale (DPI)** *(Android)* | **160** or **180** | Makes Android Auto sharp and roomy on the 12.3" widescreen instead of oversized (`240` stock) |
| **Speed Limit Info (SLI) on Ignition** *(EU cars)* | **Mute 2s** or **OEM** | Silences EU overspeed warning beeps automatically each time you start the car (keeps the speed sign icon!) |

Everything else is completely optional — turn on only what sounds useful to you!

---

## FAQ First: What Is "CarPlay Full Experience" vs. `Classic` / `Apps` / `Ultra`?

People often ask about **"CarPlay Full Experience"** after seeing settings either in **IONIQ / Kia Control** or inside **iPhone Developer Settings**. They are two different things:

1. **On Your Car (`CarPlay & SSH` → `CarPlay Climate & Car Page` + `CarPlay Climate Style`):**
   - **`CarPlay Climate & Car Page` (`Off` / `View` / `Temp` / `Full`):** Controls *how much permission* CarPlay has to read and adjust your car's climate & vehicle status:
     - **`Off`** — Standard CarPlay (music, maps, calls, messages only).
     - **`View`** — Read-only: shows cabin temperatures, live battery/car telemetry page, and an on-screen volume bar inside CarPlay, but doesn't change your A/C.
     - **`Temp`** — Same as `View`, plus lets you tap `+` / `-` in CarPlay to change driver & passenger cabin temperature.
     - **`Full`** — Full two-way control from inside CarPlay: cabin temperatures, `AUTO`, `A/C`, fan speed, `MAX A/C`, defrost, front & rear seat heating/cooling, and steering-wheel heat, plus the live **Vehicle / Car Page** (SoC, range, battery temps, 12V battery, pre-conditioning, ISLA mute).
   - **`CarPlay Climate Style` (`Classic` / `Apps` / `Ultra`):** Controls *how* iOS draws those car controls on your screen:
     - **`Classic`** *(easiest — no re-pairing needed)*: Keeps normal CarPlay and adds a neat persistent climate bar along the bottom of Full-Screen CarPlay (automatically switches to a Side dock when Hyundai/Kia Split-Screen is open).
     - **`Apps`** *(no re-pairing needed)*: Keeps standard CarPlay dock & layout, and adds dedicated **Climate** and **Vehicle** icons right on your CarPlay Home grid (plus extra iOS CarPlay wallpapers).
     - **`Ultra`** *(requires a one-time re-pair)*: Unlocks Apple's next-generation **CarPlay Ultra** visual theme and full-screen native Climate/Vehicle UI. **Important:** After selecting `Ultra`, go to your iPhone → **Settings → General → CarPlay → tap your car → Forget This Car**, make sure **Mobile Data (`4G/5G`) is ON** on your iPhone (iOS downloads Apple's Ultra assets during pairing), and pair once over Bluetooth.
2. **On Your iPhone (`Settings → Developer → CarPlay → CarPlay Full Experience`):**
   - **Leave this OFF on your iPhone!** You do **not** need iPhone Developer Mode enabled at all. Apple's internal *"CarPlay Full Experience"* toggle inside iOS Developer Settings is an Xcode simulator test switch expecting a multi-screen instrument-cluster rig — turning it on on a real iPhone can actually cause black screens or layout glitches, whereas `addioCable` unlocks `Classic`, `Apps`, and `Ultra` natively on normal iOS.

---

## 1. `CarPlay & SSH` Tab

Everything related to wireless phone projection, screen layout, startup speed, and safety.

### Wireless Connection & Modes
- **CarPlay Wireless (`ON` / `OFF`):**
  - **What it does:** Turns the car's wireless CarPlay & Android Auto hotspot on or pauses it live (no reboot needed).
  - **When to turn it OFF:** Only temporarily when you want the car itself to connect to your home Wi-Fi or phone hotspot (under **Wi-Fi Networks**).
- **CarPlay auto-start on boot (`ON` / `OFF`):**
  - **What it does:** Automatically loads wireless CarPlay / Android Auto (and the glitch-free wireless audio engine) every time you turn on the car.
  - **Note:** If you ever see *"Stopped after several failed starts"*, just flip this switch back **ON** to reset the safety counter. If you own a Kia EV6 without built-in Wi-Fi and haven't plugged in a 5 GHz USB Wi-Fi adapter yet, it will calmly say *"Waiting for 5 GHz USB Wi-Fi adapter — wired projection active"*.
- **Wireless Mode (`Both` / `CarPlay` / `Android Auto`):**
  - **`Both`:** Works with both iPhones and Android phones automatically.
  - **`CarPlay` / `Android Auto`:** Handy in two-driver households if one person's Android phone and another's iPhone are both in the car and you only want wireless CarPlay (or only wireless Android Auto).

### Navigation, EV Routing & Screen Layout
- **EV Routing Battery (`Auto` / `42`–`84 kWh` / `Off`)** *(Electric cars only)*:
  - **What it does:** Sends your car's live battery percentage and usable battery size (in kWh) to **Apple Maps** (CarPlay) and **Google Maps** (Android Auto) so they can automatically plan DC fast-charging stops and predict your exact battery % on arrival.
  - **Recommended:** Leave on **`Auto`** (`77.4 kWh` for E-GMP Long Range, `49 kWh` for Inster; the IONIQ 6 learns its real usable size while you drive above 60 % charge), or tap your exact usable battery size (e.g. `58` or `72.6 kWh`).
- **EV Charging Plugs (`Auto (CCS2)` / `CCS1` / `NACS` / `CHAdeMO`)** *(Electric cars only)*:
  - **What it does:** Tells Apple Maps and Google Maps which fast-charger plug your car uses (`Auto (CCS2)` for Europe/UK/AU, `CCS1` or `NACS` for North America).
- **CarPlay Radio (FM) (`Off` / `View` / `Full`)** *(experimental, needs the `Apps` or `Ultra` style)*:
  - **What it does:** Fills CarPlay's own **Radio** app with the FM stations your car receives, their logos and what is playing. **`View`** only shows them, **`Full`** also starts and changes stations. With DAB only the station that is on is shown.
  - *Reconnect CarPlay to apply.*
- **CarPlay Dock Position (`Auto` / `Bottom` / `Side`):**
  - **`Auto`:** Left vertical dock in standard CarPlay; horizontal bottom dock when the CarPlay Climate bar is active.
  - **`Bottom` / `Side`:** Forces the CarPlay app bar to the bottom edge or the driver's side edge (reconnect CarPlay to apply).
- **CarPlay Display Corners (`Rounded` / `Square`):**
  - **`Rounded`:** Standard iOS rounded corners (tiny black curves in the four corners).
  - **`Square`:** Fills 100% of the rectangular screen edge-to-edge with zero black corners.
- **Day / Night Mode (`Hyundai UI` / `Light Sensor` / `Dark if Either` / `Dark` / `Light`):**
  - **What it does:** Controls how wireless CarPlay and Android Auto switch between Day (light) and Night (dark) appearance, live within 1 second with no reboot.
  - **`Hyundai UI` (default):** Syncs projection appearance to the head unit's White / Black screen theme.
  - **`Light Sensor`:** Follows the car's headlight / tunnel ambient light sensor.
  - **`Dark if Either`:** Switches to dark mode whenever either the car UI is dark or the light sensor detects a tunnel or night.
  - **`Dark` / `Light`:** Forces dark or light appearance at all times.
  - *Apple CarPlay note:* Open **Settings -> Appearance** inside CarPlay and select **Automatic** (iOS defaults to *Always Dark* and ignores vehicle night-mode updates until set to *Automatic*).
- **Android Auto Display Scale — DPI (`Stock` / `140` / `160` / `180` / `200` / `280`):**
  - **What it does:** Just like the famous DPI setting on an AAWireless dongle! By default, Hyundai/Kia tells Android Auto the screen is `240 DPI`, making buttons and cards huge on a 12.3" widescreen.
  - **Which number to pick:**
    - **`140`:** Compact — maximum map area and multi-card split view.
    - **`160`:** **Sweet spot** — matches the 12.3" display's real physical sharpness (~167 PPI) for a crisp widescreen layout.
    - **`180` / `200`:** Balanced — noticeably more map room than stock while keeping large tap targets.
    - **`Stock` (`240`) / `280`:** Factory large / extra-large text and icons.
  - *Applies live in ~2 seconds (wireless Android Auto automatically reconnects at the new scale without rebooting).*
- **Dual Navigation (`ON` / `OFF`):**
  - **What it does:** Normally, starting a route in Waze / Google Maps / Apple Maps cancels any active route in Hyundai/Kia's built-in navigation (and vice versa). Turning **Dual Navigation ON** lets **both run at the same time** (for example: Waze on the main screen + built-in Hyundai navigation running for speed-camera alerts or OEM battery preconditioning).
- **Cluster / HUD Directions Source (`Phone` / `Built-in Navigation`):**
  - **`Phone (CarPlay / AA)`:** Draws Apple Maps / Google Maps / Android Auto Waze turn-by-turn arrows directly in your digital instrument cluster and windshield Head-Up Display (HUD). *(Note: Waze on iPhone does not send turn-by-turn data over CarPlay; Apple Maps and Google Maps on iPhone do, and Waze + Google Maps on Android Auto both do!)*
  - **`Built-in Navigation`:** Keeps the car's factory navigation arrows on the cluster/HUD even while phone navigation is running on the center screen.

### Startup & Protection
- **Auto-confirm safety disclaimer (`ON` / `OFF`):** Automatically confirms your driver profile on boot so you never have to tap *Confirm*. (Safely stands down if Valet Mode or a profile PIN is active.)
- **Auto-open CarPlay / Android Auto (`ON` / `OFF`):** Automatically switches from the Home screen into CarPlay or Android Auto as soon as your phone links up after starting the car (waits politely if your backup camera is on, and never steals the screen if you already opened Radio or Settings).
- **Fast Boot — Navigation later (`ON` / `OFF`):** Prioritizes the Home screen and wireless CarPlay/AA at cold boot so the screen responds ~10–15 seconds sooner, then quietly starts Hyundai/Kia's heavy built-in Navigation in the background 2 seconds later.
- **Block OTA Updates (`ON` / `OFF`):** **Highly recommended ON.** Tells the head unit's firmware-updater daemon to stay offline so a background manufacturer update doesn't overwrite your root/jailbreak. **Bluelink / Kia Connect remote app commands, live traffic, and SOS / eCall keep working normally.**
- **SSH Access (`ON` / `OFF`):** Advanced/developer option — runs an SSH command-line server on port `2222`. Normal drivers can leave this either way (it uses virtually zero resources).

---

## 2. `Climate` Tab

Smart comfort automations that use the car's real cabin/outside temperature sensors and door sensors.

### Sub-Tab A: `Ignition & °C` (When You Start the Car)
- **Ignition Auto-Heat (`Off` / `Driver + Wheel` / `All Doors` / Custom):**
  - Automatically turns on heated seats (Level 1 / 2 / 3) and the heated steering wheel **once** when you start the car in cold weather, based on your chosen `°C` temperature thresholds (`Low`, `Med`, `High`, `Wheel`).
  - **Per-seat modes:**
    - **`Auto` / `Always`:** Turns on whenever it's cold enough outside.
    - **`Door`:** Smart occupancy mode for Passenger and Rear seats — **only** warms that seat if someone actually opened that door!
  - **Driver-Only HVAC (`Solo`):** Automatically presses the *Driver Only* climate zone button when nobody opened any passenger door.
- **Auto Seat Cool (`Off` / `Driver` / `Door` / `Both`):**
  - Automatically turns on front **ventilated (cooled) seats** on hot startups when outside temperature is at or above your `Seat Cool °C` thresholds.
- *Note: Once you start driving, any manual button press you make is respected — it never fights your hands.*

### Sub-Tab B: `Bluelink / Kia Connect Climate` (When You Start A/C from Your Phone App)
- **Summer Vent-Only Mode (`Off` / `Smart` / `Always`):**
  - Flushes superheated summer air out of a parked car using fresh outside air fans **without** draining battery on the A/C compressor or heater:
    - **`Off`:** Factory remote climate behavior.
    - **`Smart` *(recommended)*:** Normal remote climate & *Max Cooling* work with full A/C as usual; tapping *Max Heating* in the Bluelink app on a warm day (`≥ Seat Cool Low °C`) triggers fresh-air **Vent-Only** instead!
    - **`Always`:** Every remote climate start runs fresh-air ventilation (unless you requested Front Defrost).
- **Air Intake / Recirculation (`Stock` / `Fresh Air` / `Recirculate`):** Choose whether remote climate pulls fresh air in or recirculates cabin air.
- **Front Seat Heating (Cold) & Front Seat Ventilation (Summer) (`Off` / `Auto °C` / `Low` / `Med` / `High`):**
  - Hyundai/Kia's phone app often forgets or lacks seat heating/cooling options in certain regions. Setting both to **`Auto °C`** lets your car automatically warm your seats on winter Bluelink starts and cool your seats on summer Bluelink starts year-round using your `Ignition & °C` temperatures!
- **Climatization Time — `Min` & `Max` (`15 min` up to `24 h`):**
  - Extends remote climate beyond Hyundai/Kia's short 10–15 minute factory timer (great for pre-warming a frozen car or keeping the cabin comfortable while parked — up to 24 hours on EVs).
  - Between `Min` and `Max`, it stops automatically once the cabin reaches target temperature (or set `Min = Max`, e.g. `1 h / 1 h`, for a fixed duration).
  - **Built-in safety:** Automatically stops immediately if a door unlocks/opens, if you shift into drive/`READY`, or if the EV battery drops below **20%**.
- **Remote Climate Log (`ON` / `OFF`):** Diagnostic log for troubleshooting Bluelink climate rules (leave `Off` in normal use).

---

## 3. `Vehicle & Controls` Tab

Battery preconditioning, physical button customization, split-screen dashboards, and speed-limit chime muting.

### EV Battery Preconditioning *(Electric cars with Battery Conditioning BMS firmware)*
- **Manual Battery Pre-conditioning (`Start` / `Stop`):**
  - Warms your high-voltage EV battery **on demand** (up to 30 minutes, when battery `< 21 °C`) before arriving at a DC fast charger — without having to enter the charger into Hyundai/Kia's built-in navigation!
- **Auto Preconditioning — Google / Apple Maps (`ON` / `OFF`) + `Min SoC` (`17%` / `20%`):**
  - When **ON**, navigating to any **`≥ 50 kW` DC fast charger** in **Google Maps (Android Auto)** or **Apple Maps EV Routing (CarPlay)** automatically starts warming your battery at the ideal lead time (`10–45 min` before arrival when battery `< 20 °C`) and **stops automatically** when the pack reaches `21 °C` or if you cancel the route!
  - **`Min SoC`:** Pick **`20%`** (default / older E-GMP BMS cutoff) or **`17%`** (newer E-GMP BMS firmware cutoff) so automatic preheating matches your car's battery limit.

### Physical Button Remapping & Steering Wheel
You can customize **6 physical buttons** independently — leaving any button on **`Off`** keeps 100% factory Hyundai/Kia behavior:
- **Buttons you can customize:**
  1. **Console `★` (Favorite)** — the star button on your center dashboard
  2. **Steering-Wheel `★` (Favorite)** — the star button on your steering wheel
  3. **Console `MAP`** — physical `MAP` button
  4. **Console `NAV`** — physical `NAV` button
  5. **Console `MEDIA`** — physical `MEDIA` button
  6. **Steering-Wheel `MODE`** — audio `MODE` button on your steering wheel
- **Shortcuts you can assign to any button:**
  - **`App` (`IONIQ / Kia / Genesis Control`)** — opens this control app from anywhere
  - **`CarPlay / AA`** — jumps straight to CarPlay or Android Auto
  - **`CarPlay Home / Apps`** — opens CarPlay's 4×2 app icon grid directly
  - **`CarPlay Maps`** — opens your default CarPlay navigation app (Apple Maps, Google Maps, or Waze)
  - **`Apple Music`** — opens Apple Music in CarPlay
  - **`CarPlay Now Playing`** — opens whichever audio app (Spotify, Apple Music, Podcasts, etc.) is currently playing
  - **`Climate`** — opens the car's native Front Climate Control screen
  - **`Pre-cond.`** *(EVs)* — starts/stops manual battery preconditioning with an on-screen pop-up
  - **`SLI / ISLA`** — mutes EU speed-limit warning beeps on demand
  - **`star.sh`** *(advanced)* — runs your own custom shell script from `/rw_data/ioniqapp/star.sh` or a USB stick
- **Press Again for Home (`ON` / `OFF`):** When ON, pressing a button mapped to `App`, `CarPlay / AA`, or `Climate` a second time toggles smoothly back to your previous screen / Home App Grid.
- **Reverse Steering-Wheel Track Controls (`ON` / `OFF`):**
  - On Hyundai/Kia steering wheels, pushing the track toggle **Up** goes to the *Previous* song and **Down** goes to the *Next* song — backwards compared to many other cars. Turn this **ON** to flip it system-wide (**Up = Next Track / Fast-Forward**, **Down = Previous Track / Rewind**) across CarPlay, Android Auto, Radio, and Bluetooth!

### Top Bar, Split-Screen Gauges & EU Speed Limit Beeps
- **Status Bar Quick Buttons (`ON` / `OFF`):** Adds tiny native one-tap **CarPlay** and **Battery Pre-conditioning** shortcut icons to the very top bar of Hyundai/Kia screens.
- **Split-Screen EV Dashboard (`Off` / `Energy` / `Compass` / `Clock` / `EV`)** *(Electric cars)*:
  - Upgrades your chosen right-hand Split-Screen widget card into a live **EV Power (`kW`) & Efficiency** graph with **6 tappable telemetry tiles** (real BMS SoC %, range, min/max battery cell temperatures, 12V battery %, climate kW draw, regen kWh, trip stats, and fast-charge time estimates). You can also tap the upper display (or choose **`Power` / `Consumption` / `Next Stop`** in **`IONIQ Control -> Vehicle & Controls`**) to switch to **Next Stop** mode for live remaining time & distance to your next CarPlay/Android Auto stop, just-in-time battery preconditioning advice (`Start in X min` / `Start now` / `No preconditioning needed`), and a 1-tap **Start / Stop Preconditioning** button. *Reboot once after changing which card slot hosts it.*
- **Side Panel, Service Reminder & Drive History** *(Petrol, Diesel & Hybrid cars)*:
  - **`Side panel` (`Off` / `Compass` / `Clock`):** Live RPM / coolant temperature graph + 6 engine/trip/12V/gearbox tiles in the right-hand Split-Screen pane.
  - **`Service reminder` (`Off` / `500` / `1000` / `2000 km`):** Shows a gentle daily reminder when your next oil/service interval is close.
  - **`Record drives` (`Drive history`):** Keeps a private offline log of your last 200 drives (`≥ 0.5 km`, no GPS locations recorded) exportable to USB as a `.csv` spreadsheet.
- **Speed Limit Info — SLI on Ignition (`Off` / `OEM` / `Mute 2s` / `CAN`):**
  - For newer EU cars that chime every time you go 1 km/h over a camera-read sign: automatically switches acoustic Speed Limit Warning (`SLW`) to silent visual **Speed Limit Info (`SLI`)** once each time you turn on the car, so you still see the speed-limit sign on the dash/HUD without the beeping! Tap **`Test`** while the car is in `READY` mode to see which mode (`Mute 2s` on 2024+ steering wheels, `OEM`, or `CAN`) works on your car.
- **Forward Attention Warning — FAW on Ignition (`ON` / `OFF` + `Test`):**
  - For newer EU cars with the steering-column driver gaze camera (such as Hyundai Inster / 2024+ models): automatically disables **Forward Attention Warning** once each time you start the car via the head unit's native `AppSetup` Driver Attention setting (with automatic `0x00DB` / `0x04C2` CAN fallback before first reboot). Safely skipped on cars without an attention camera, and never overrides you if you re-enable it manually during a drive.

---

## 4. `Wi-Fi Details` & `Wi-Fi Networks` Tabs

- **How Wi-Fi works in your car:** Normally, your head unit uses its Wi-Fi chip to create the **5 GHz hotspot** (`IONIQ6-CarPlay`, `IONIQ5-CarPlay`, `EV6-CarPlay`, etc.) that streams Wireless CarPlay and Android Auto at 60 FPS.
- **`Wi-Fi Details`:** Shows live Wi-Fi channel, frequency (5 GHz vs 2.4 GHz), IP address, and signal strength — useful if you ever want to check connection health.
- **`Wi-Fi Networks`:** Lets your car scan and connect to your home Wi-Fi or phone hotspot (it automatically pauses Wireless CarPlay while connected to another Wi-Fi network, and brings your CarPlay hotspot right back when you resume Wireless CarPlay or restart the car).

---

## 5. `Tools & Logs` Tab

Troubleshooting, diagnostics, and fun customization tools — safe to ignore until you need them!

- **`Logs & Export`:** View system logs right on screen, or plug in any empty FAT32/exFAT USB stick and tap **`Export All to USB`** to save a privacy-redacted diagnostic bundle (masks Wi-Fi passwords, phone numbers, MAC addresses, and serial numbers automatically) when asking for help on GitHub or Discord.
- **`CAN Logger`:** Advanced researcher tool for recording vehicle CAN bus traffic with a 40 MB safety cap. Leave **OFF** in daily driving.
- **`Radio Recording`** *(same page)*: Records the car's radio messages for up to 10 minutes, for reports about CarPlay Radio. The recording shows which stations you receive, so roughly where you are.
- **`Run from USB`:** Runs custom `.sh` maintenance scripts placed on a USB stick and shows the result in an on-screen pop-up.
- **`Boot Logo`:** Lets you preview and switch the car's startup splash video between built-in manufacturer animations (Hyundai, Hyundai N, Kia, Genesis) or import your own `< 50 MB` `.mp4` video from a USB stick (100% safe temporary bind-mount — never overwrites factory system storage!).

---

## 6. `Settings` Tab & Home Screen Icons

- **`Language`:** Instantly switches all menus, pop-ups, Split-Screen dashboards, CarPlay Car Page labels, and the on-screen keyboard between **9 languages** (*English, Italiano, Français, Deutsch, Svenska, Türkçe, Polski, Español, Slovenčina*) without rebooting.
- **`Vehicle Brand & Theme` (`Auto` / `Hyundai` / `Kia Blue` / `Kia Neon`):** Automatically matches your car's factory look (Hyundai Day/Night cyan theme, Kia Eco Blue cobalt-blue theme on `eco3.0` Kia models such as EV6, Kia Neon Purple theme on `new2.0` Kia models, or Genesis brushed-metal theme), or lets you override it manually while keeping your car's brand naming.
- **`Vehicle Type` (`Auto` / `Electric` / `Petrol / Hybrid`):** Automatically shows EV battery features on electric cars and engine/fuel features on combustion/hybrid cars (or lets you override manually).
- **Movable Home Screen Icons (`Control` & `Terminal`):** Just like built-in car icons, you can **press and hold** `IONIQ / Kia / Genesis Control` or `Terminal` on the car's Home screen to drag and rearrange them onto any page! (`Terminal` is a Linux command prompt for developers — everyday drivers never need to open it.)

---

## 7. Using `addioCable` Without `IONIQ Tools` (USB Stick Shortcut Files)

If you installed **standalone `addioCable`** (without `IONIQ Tools`), wireless CarPlay and Android Auto already work automatically with optimal defaults. If you ever want to change an option without the on-screen app, simply create an **empty file** with one of these names on any FAT32/exFAT USB stick and plug it into the car's USB port for ~5 seconds:

| Empty File Name on USB Stick | What It Does | Reboot Needed? |
|---|---|:---:|
| `collect` | Saves a privacy-redacted `addioCable-bugreport.txt` to the USB stick so you can get support | No |
| `mode-both` / `mode-carplay` / `mode-aa` | Switches between Wireless CarPlay + Android Auto (`mode-both`), CarPlay Only, or Android Auto Only | No |
| `vs-on` / `vs-off` | Turns the CarPlay Climate Bar & live Vehicle/Car Page ON (`View` mode) or OFF | Reconnect phone |
| `cmd-temp` / `cmd-all` / `cmd-off` | Sets CarPlay Climate control level to Temperature-only (`cmd-temp`), **`Full`** two-way climate & seat control (`cmd-all`), or Read-only (`cmd-off`) | Reconnect phone |
| `vs-classic` / `vs-apps` / `vs-ultra` | Picks CarPlay Climate Style: `Classic` bottom bar, `Apps` icons, or `Ultra` *(for `vs-ultra`, Forget This Car on iPhone & re-pair with mobile data on)* | Reconnect / Re-pair |
| `corners-on` / `corners-off` | Switches CarPlay between edge-to-edge **Square** corners (`corners-on`) and stock **Rounded** corners (`corners-off`) | Reconnect phone |
| `aa-dpi-160` *(any `80`..`400`)* / `aa-dpi-stock` | Sets Android Auto screen scale/DPI (`160` = sharp 12.3" sweet spot; `aa-dpi-stock` restores factory `240`) | No (~2 s reconnect) |
| `aa-dhu-on` / `aa-dhu-off` | Experimental: reports the car to Android Auto as Google's Desktop Head Unit, for official parked apps such as YouTube and Layby **while stationary or charging only**. Off by default. If an app does not appear, forget the car in Android Auto on the phone and pair again. | No (~2 s reconnect) |
| `aa-gal-latest` / `aa-gal-16` / `aa-gal-stock` | Android Auto protocol version the car asks the phone for: `6.2` (experimental; adds parked video apps such as YouTube **while stationary**, if the phone allows them), `1.6` (default; rich cluster directions) or the car's own `1.5`. If Android Auto does not start or misbehaves at `6.2`, use `aa-gal-16`. | No (~2 s reconnect) |
| `dual-nav-on` / `dual-nav-off` | Lets built-in car navigation and CarPlay/AA navigation run at the same time | No |
| `tbt-phone` / `tbt-onboard` | Chooses whether Phone maps or Built-in Navigation draws Turn-by-Turn arrows on the cluster & HUD | No |
| `swrc-swap-on` / `swrc-swap-off` | Flips steering-wheel track toggle so **Up = Next Track** and **Down = Previous Track** | No |
| `aa-precond-on` / `aa-precond-off` | Turns automatic battery preconditioning ON/OFF for Google Maps & Apple Maps DC fast-charger routes *(requires `IONIQ Tools` installed)* | No |
| `aa-precond-soc-17` *(any `10`..`50`)* | Sets minimum battery % for automatic preconditioning (e.g. `17` for newer E-GMP BMS, `20` default) | No |
| `disable-ap` / `enable-ap` | Temporarily disables wireless projection (back to stock wired-only + client Wi-Fi) or re-enables it | Yes |
