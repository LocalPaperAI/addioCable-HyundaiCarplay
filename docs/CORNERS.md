# CarPlay display corners (black corner triangles)

**Status: implemented, host-tested, NOT yet verified in a car.** Opt-in and off by default. It is
a live setting: no rebuild of the bundle per try, no reboot, and one marker takes it back out.

## The problem

iOS rounds the four corners of the CarPlay picture and paints what lies outside them black. The
head unit shows the picture as it arrives, so on the rectangular 12.3" panel there is a black
triangle in every corner. With a dark theme nobody notices. With CarPlay in light appearance, the
Hyundai light theme and a light bezel (IONIQ 5) they stand out.

The corners are drawn by the phone, inside the video. Nothing in the head unit adds them, so
nothing in the head unit's compositor can take them away.

## What Apple provides

WWDC23 session 10150 ("Optimize CarPlay for vehicle systems", visual integration, from 4:28)
describes **corner clipping masks**: the car tells the phone that it handles the corners itself.
The phone then sends the picture unclipped, edge to edge, together with a mask the car may blend
over each corner to draw its own background behind the rounding.

On the wire this is one key. The display entry in the AirPlay `/info` reply carries
`cornerMasks` = true. Two open receivers use it: LIVI writes the key (as false) in
`livi-cp/src/info.rs`, and DiPlay ships it as its "Square corners" option (PR #596): `cornerMasks`
true on the main display, one view area without a safe area, nothing blended, and the result is a
rectangular picture that fills the screen. That is the result wanted here: on a rectangular panel
a square picture needs no mask at all.

The CarPlay Communication Plug-in in this unit is 320.17, which predates the key, so
`AirPlayInfoArrayAddScreenDisplay` never sets it and AppProjection has no setting for it.

## What the shim does

`vendor/cpaac.c` already wraps `AirPlayInfoArrayAddScreenDisplay` (the display override). After
the SDK has appended the display entry, the shim adds to that entry, depending on
`/run/iap2bt/cpaac.corners`:

| Key | Effect |
|---|---|
| `masks=1` | `cornerMasks` = true on the display entry (and omits `safeArea` inside `dock_info` so `safeArea` never conflicts with `cornerMasks`, `#68`, `#74`). |
| `viewarea=1` | Also `viewAreas` = one area covering the whole display, **no `safeArea`**, and `initialViewArea` = 0 (or when `cpaac.dock` / CarPlay Ultra is active, `dock_info` supplies the dock-aware view area with `viewAreaStatusBarEdge` and **no `safeArea`** while preserving `cornerMasks` = true); the session SETUP reply accepts the phone's `viewAreas` feature. Needs `masks=1`. |
| `feature=1` | Experimental only (`corners-mask`): also accepts `"cornerMasks"` in the session SETUP reply's `enabledFeatures`. **Off by default (`#74`):** echoing `"cornerMasks"` in SETUP tells iOS to upload corner-mask PNGs right after `startSession`, which stock `libAirPlay.so` (`320.17.6`) rejects with HTTP `404` and tears the session down. |

> **Default since `v1.2.47` (`#74`):** Both `corners-on` and the **Square Corners** toggle in **IONIQ Control (`v2.8.19+`)** enable `masks=1` + `viewarea=1` (without `feature=1` and without `safeArea` on `displays[0].viewAreas[0]`, matching DiPlay PR `#596`'s legacy `/info` square-corner negotiation) and automatically migrate any `v1.2.44`–`v1.2.46` `feature=1` config on boot so both Classic CarPlay and CarPlay Ultra connect cleanly on the first attempt. Use `corners-maskonly` (`masks=1 viewarea=0`) if you specifically want to test `masks=1` alone.

Nothing is written unless the file says `masks=1`, the kill switch `cpaac.off` is absent, and
every object has the type the SDK source says it has. The file is read at every `/info` and
session SETUP, so a change applies at the next CarPlay connection.

The `/info` reply is the same for wired and wireless CarPlay, so `masks=1` covers both. The SETUP
features are only added on wireless sessions, as before. In Hyundai split-screen mode the entry
is 1280 wide and the view area follows it.

## Car test (parked)

Install and confirm ordinary wireless CarPlay first. Then, one step at a time:

1. Put an empty file named `corners-on` on the stick, insert it with the head unit running, wait
   for `corners-on.done`, remove it. `CONTROL.log` says `corners: masks=1 written live`.
2. Reconnect CarPlay (Wi-Fi off and on at the phone, or leave and re-enter the car's range).
3. Look at the four corners in light appearance.

| Result | Next |
|---|---|
| Square picture, no black triangles | Done. The setting is persistent. |
| Corners still black | `corners-viewarea` (adds the view area, the combination DiPlay uses), reconnect. |
| Still black | `corners-mask` (adds the SETUP feature), reconnect. |
| CarPlay does not start, layout shifted, touches off | `corners-off`, reconnect, then `collect` and report. |

`corners-off` removes the setting (run + persistent). `uninstall` removes it with everything else.
For a first install the same setting can ride along as `iap2/corners.conf` on the stick
(`masks=1`); deploy copies it and the boot log says `display corners from ...`.

What to send back, either way: `collected/` after a `collect`. The lines that matter are
`corners:` and `screenDisplay:` in `cpaac-run.log`, the `/info reply` plist dump (it must show
`cornerMasks`), and for the later steps `enabledFeatures:` and the SETUP dumps.

## Open points

- Whether iOS honours `cornerMasks` on a display entry with no `viewAreas` (step 1) is not known;
  the receivers that use it always declare a view area. Hence step 2.
- With `viewarea=1` the phone is told `viewAreas` is enabled on an SDK that knows nothing of view
  areas. One fixed full-display area needs no car-side handling, but it is untested here.
- Rounded corners with the car's own colour behind them (what the mask is for) would need a
  surface above the CarPlay video in the unit's ivi-shell and the phone's mask. Not attempted.

## Host test

`scripts/test-corners.sh` (Linux) builds the shim natively, puts Apple's CF-lite from the public
plug-in source behind it, calls both hooks and decodes the plists: 16 checks, including the
unchanged default, the kill switch and the `iap2_noenabled` opt-out.
