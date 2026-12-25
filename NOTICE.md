# Notices and attribution

- **LIVI** — https://github.com/f-io/LIVI (GPL-3.0-or-later): the iAP2 stack used by `iap2bt`
  (`livi-helper-stack`, `iap2-link`, `iap2-csm`, `iap2-mfi`, `livi-wifi`), and the car description
  `vspi.bplist` (vehicleStateProtocolInfo) and `iap2vs`, which `build/iap2-bridge/gen_vspi.sh` builds from LIVI's
  `livi-cp` vehicle-state source at the same revision. Based on LIVI by Lasse Heitgres
  (https://github.com/f-io/LIVI).
- **carplay-ultra-lite-gen5w** (SafariForest, GPL-3.0, Android Gen5W): reference for the
  vehicle-state approach (which SETUP/`/info` entries iOS needs); no code copied.
- **ioniq5-mods iap2-bridge share** (by **cloudpapi**) — upstream base for the orchestration script, the patched `vbtd`
  approach, the `cpaac` shim concept and the Owner-menu deploy; `templates/iap2_bridge.sh.in` and
  `vendor/cpaac.c` are modified copies from it. The cleaned source copy (2026-12-01,
  GPL-3.0-or-later) is vendored at `third_party/ioniq5-mods/` with its `SHARE-NOTES.md`.
  The car firmware inputs it expects (`firmware-inputs/`) are Hyundai/LG files and are **not**
  included; collect them from your own unit (`build/iap2-bridge/collect_from_unit.sh`).
- **cohaolain/ndg** — https://github.com/cohaolain/ndg: Hyundai Inster (`2D` classic) cluster CAN
  frame documentation (`0x115`, `0x123`, `0x1E7`, ISO-TP `0x49B`) used as reference for the `2d`
  profile in `third_party/ioniq5-mods/iap2-bridge/src/hud.rs`.
- **Open Android Auto** — https://github.com/mrmees/open-android-auto (GPL-3.0-or-later):
  Android Auto sensor channel (`SensorSourceService`, `SensorRequest`, `SensorBatch`,
  `FuelType`, `EVConnectorType`) protocol message definitions used as a clean-room reference for
  Android Auto EV telemetry in `vendor/aawireless.c` and `third_party/ioniq5-mods/iap2-bridge/src/ev.rs`.
- **Opus 1.6.1** — https://opus-codec.org/ (BSD-3-Clause): statically compiled into `libcpaac.so`
  from `third_party/ioniq5-mods/iap2-bridge/third_party/opus-1.6.1/`.
  Copyright 2001-2023 Xiph.Org, Skype Limited, Octasic, Jean-Marc Valin, Timothy B. Terriberry,
  CSIRO, Gregory Maxwell, Mark Borgerding, Erik de Castro Lopo, Mozilla, Amazon.
  Full license and patent notices are preserved in
  `third_party/ioniq5-mods/iap2-bridge/third_party/opus-1.6.1/COPYING` and distributed as
  `LICENSE.opus` in release packages.
- **musl libc** — https://musl.libc.org/ (MIT License): statically linked into `iap2bt` and
  `iap2vs` via the `x86_64-unknown-linux-musl` Rust target.
  Copyright © 2005-2020 Rich Felker, et al.
- **ioniqApp / IONIQ Tools** — https://github.com/LocalPaperAI/ioniqApp (GPL-3.0-or-later):
  optional companion head-unit touchscreen app co-installed in `IONIQ-AIO-*` release bundles.
- **Apple CarPlay / AirPlay frameworks** referenced in the documentation are the car's own vendor
  files; they are not redistributed in this repository.

Files that are deliberately **not** committed: `AP.txt`/WPA passphrase, `iap2bt`, `libcpaac.so`,
patched `vbtd`, the unit's framework libraries and firmware, `unit-bin/`, `logs/`, build outputs.

## USB Wi-Fi

The USB Wi-Fi loader and selector (`third_party/usb-wifi/package`) are part of
addioCable (GPL-3.0-or-later). The kernel modules are built in CI from the
[driver source and build recipe](third_party/usb-wifi), which pins the Realtek
and Linux 4.1.27 sources by hash. The package includes the GPLv2 text, Realtek
notices and the Ralink license for unmodified rt2870.bin. Releases publish
`usb-wifi-source.tar.gz` as the corresponding source; see
[USB Wi-Fi](docs/USB-WIFI.md).
