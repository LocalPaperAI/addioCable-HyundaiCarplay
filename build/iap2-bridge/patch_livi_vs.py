#!/usr/bin/env python3
"""
patch_livi_vs.py — Asserted source transformations on Cargo's checked-out `livi-cp/src`
for `iap2vs` (built by `gen_vspi.sh`, GPL-3.0-or-later, based on LIVI by Lasse Heitgres).

Applies:
  1. Signed seat heating + ventilation steps (`body.rs`, `rules.rs`, `wire.rs`, `opack.rs`)
  2. Public `CLIMATE_KEYS` + `MUTE` + `"Car"` / `"Music"` volume labels (`volume.rs`)
  3. Custom Car Page rows (`SettingRow`, `RowKind::Line` / `Switch` / `Button`, `with_settings`,
     `set_setting`, `take_settings_written`) in `settings.rs` and `vehicle_state.rs`.
"""
import pathlib
import sys


def replace_once(path: pathlib.Path, old: str, new: str) -> None:
    text = path.read_text(encoding="utf-8")
    count = text.count(old)
    if count != 1:
        raise RuntimeError(f"{path}: expected 1 match for {old[:60]!r}, found {count}")
    path.write_text(text.replace(old, new, 1), encoding="utf-8")


def main() -> None:
    if len(sys.argv) != 2:
        raise SystemExit("usage: patch_livi_vs.py <vspi-gen/src>")
    src = pathlib.Path(sys.argv[1])

    # 1. opack.rs: iOS encodes -1 (ventilation step 1) as 0x07
    replace_once(
        src / "opack.rs",
        "0x30..=0x33 => {",
        "0x07 => Value::Int(-1),\n        0x30..=0x33 => {",
    )

    # 2. vehicle_state/wire.rs: two's-complement signed integer encoding in bplist
    replace_once(
        src / "vehicle_state" / "wire.rs",
        "bplist::Value::Int(u64::try_from(*n).unwrap_or(0))",
        "bplist::Value::Int(*n as u64)",
    )

    # 3. vehicle_state/body.rs & rules.rs: dynamic per-seat heating/ventilation range
    body_rs = src / "vehicle_state" / "body.rs"
    body_txt = body_rs.read_text(encoding="utf-8")
    lines = body_txt.splitlines(keepends=True)
    patched_seat = False
    for idx, line in enumerate(lines):
        if "0x3100_0021" in line:
            for j in range(idx, min(idx + 5, len(lines))):
                if ".up_to(2)" in lines[j]:
                    lines[j] = lines[j].replace(
                        ".up_to(2)",
                        ".between(crate::climate_can::seat_lowest(iid), crate::climate_can::seat_highest(iid), 1.0)",
                        1,
                    )
                    patched_seat = True
                    break
            break
    if not patched_seat:
        raise RuntimeError(f"{body_rs}: 0x3100_0021 .up_to(2) not found")
    body_rs.write_text("".join(lines), encoding="utf-8")
    replace_once(
        body_rs,
        """        services.push(heating_service(
            1025,
            ["driverSeatHeatingLevel", "driverSeatHeatingOn"],
            "seat_front_left",
        ));
        services.push(heating_service(
            1029,
            ["passengerSeatHeatingLevel", "passengerSeatHeatingOn"],
            "seat_front_right",
        ));""",
        """        services.push(heating_service(
            1025,
            ["driverSeatHeatingLevel", "driverSeatHeatingOn"],
            crate::climate_can::driver_layout_key(),
        ));
        services.push(heating_service(
            1029,
            ["passengerSeatHeatingLevel", "passengerSeatHeatingOn"],
            crate::climate_can::passenger_layout_key(),
        ));""",
    )
    replace_once(
        body_rs,
        "    services.extend(BELTS",
        "    services.retain(|s| crate::climate_can::has_seat(s.iid));\n    services.extend(BELTS",
    )
    climate_rs = src / "vehicle_state" / "climate.rs"
    replace_once(
        climate_rs,
        'shared(525, 0x3100_0012, "fanLevel", Uint8, Value::Int(3)).up_to(7),',
        'shared(525, 0x3100_0012, "fanLevel", Uint8, Value::Int(3)).up_to(8),',
    )
    replace_once(
        climate_rs,
        """            zone(
                518,
                [
                    "driverTemperatureOn",
                    "driverTargetTemperature",
                    "driverCurrentTemperature",
                ],
                "seat_front_left",
            ),
            zone(
                532,
                [
                    "passengerTemperatureOn",
                    "passengerTargetTemperature",
                    "passengerCurrentTemperature",
                ],
                "seat_front_right",
            ),""",
        """            zone(
                518,
                [
                    "driverTemperatureOn",
                    "driverTargetTemperature",
                    "driverCurrentTemperature",
                ],
                crate::climate_can::driver_layout_key(),
            ),
            zone(
                532,
                [
                    "passengerTemperatureOn",
                    "passengerTargetTemperature",
                    "passengerCurrentTemperature",
                ],
                crate::climate_can::passenger_layout_key(),
            ),""",
    )
    replace_once(
        src / "vehicle_state" / "rules.rs",
        "Value::Bool(*level > 0)",
        "Value::Bool(*level != 0)",
    )
    replace_once(
        src / "vehicle_state" / "rules.rs",
        "(fan_level, Value::Int(7)),",
        "(fan_level, Value::Int(8)),",
    )

    # 4. vehicle_state/volume.rs: "Car" & "Music" labels + pub MUTE
    vol_rs = src / "vehicle_state" / "volume.rs"
    replace_once(vol_rs, "pub(super) const MUTE: i64 = 2309;", "pub const MUTE: i64 = 2309;")
    replace_once(vol_rs, '(VOLUME, 0, Some("LIVI")),', '(VOLUME, 0, Some("Car")),')
    replace_once(vol_rs, '(MUSIC_VOLUME, 6, Some("Musik")),', '(MUSIC_VOLUME, 6, Some("Music")),')

    # 5. vehicle_state/settings.rs: append SettingRow, RowKind, and page()
    settings_rs = src / "vehicle_state" / "settings.rs"
    settings_ext = """

#[derive(Debug, Clone, PartialEq)]
pub enum RowKind {
    Line(std::string::String),
    Switch(bool),
    Button,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SettingRow {
    pub id: std::string::String,
    pub label: std::string::String,
    pub symbol: std::string::String,
    pub section: std::string::String,
    pub kind: RowKind,
}

pub(super) const AUTOMAKER_SETTINGS: i64 = 1280;
const ROWS_FROM: i64 = 1312;
pub(super) const ROWS_MAX: usize = 27;
const LINE_ROW: i64 = 0x1600_0015;
const SWITCH_ROW: i64 = 0x1600_0001;
const BUTTON_ROW: i64 = 0x1600_0002;
const BUTTON_READY: i64 = 0;
pub(super) const BUTTON_PRESSED: i64 = 1;

pub(super) fn page(rows: &[SettingRow]) -> (Accessory, Vec<(i64, SettingRow)>) {
    let mut sections: Vec<&str> = Vec::new();
    for r in rows {
        if !sections.contains(&r.section.as_str()) {
            sections.push(&r.section);
        }
    }
    let (mut services, mut values, mut iid) = (Vec::new(), Vec::new(), ROWS_FROM);
    for (n, name) in sections.iter().enumerate() {
        services.push(Service {
            iid,
            kind: 0x1600_0020,
            characteristics: vec![
                car(iid + 1, 0x3000_0019, "sectionIdentifier", Format::String, Value::str(name)).fixed(),
                car(iid + 2, 0x3000_0003, "sectionSortOrder", Format::Uint8, Value::Int(n as i64)).up_to(100).fixed(),
                car(iid + 3, 0x3600_0004, "sectionName", Format::String, Value::str(name)).fixed(),
            ],
        });
        iid += 8;
    }
    let mut order: Vec<i64> = vec![0; sections.len()];
    for r in rows.iter().take(ROWS_MAX.saturating_sub(sections.len())) {
        let at = sections.iter().position(|s| *s == r.section).unwrap_or(0);
        let (kind, value) = match &r.kind {
            RowKind::Line(text) => (LINE_ROW, car(iid + 3, 0x3000_0017, "settingValue", Format::String, Value::str(text))),
            RowKind::Switch(on) => (SWITCH_ROW, shared(iid + 3, 0x3000_0002, "on", Format::Bool, Value::Bool(*on))),
            RowKind::Button => (BUTTON_ROW, shared(iid + 3, 0x3600_0010, "buttonAction", Format::Uint8, Value::Int(BUTTON_READY)).up_to(1)),
        };
        services.push(Service {
            iid,
            kind,
            characteristics: vec![
                car(iid + 1, 0x3000_0019, "settingIdentifier", Format::String, Value::str(&r.id)).fixed(),
                car(iid + 2, 0x3000_0001, "settingLabel", Format::String, Value::str(&r.label)).fixed(),
                value,
                car(iid + 4, 0x3600_0006, "settingsCategory", Format::Uint8, Value::Int(0)).up_to(15).fixed(),
                car(iid + 5, 0x3000_005E, "settingSymbol", Format::String, Value::str(&r.symbol)).fixed(),
                car(iid + 6, 0x3000_0003, "settingSortOrder", Format::Uint8, Value::Int(order[at].min(100))).up_to(100).fixed(),
                car(iid + 7, 0x3600_0028, "settingSection", Format::String, Value::str(&r.section)).fixed(),
            ],
        });
        values.push((iid + 3, r.clone()));
        order[at] += 1;
        iid += 8;
    }
    (Accessory { name: "automaker settings", iid: AUTOMAKER_SETTINGS, kind: 0x0500_0001, services }, values)
}
"""
    settings_rs.write_text(settings_rs.read_text(encoding="utf-8") + settings_ext, encoding="utf-8")

    # 6. vehicle_state.rs: export RowKind/SettingRow/CLIMATE_KEYS and wire Car Page settings
    vs_rs = src / "vehicle_state.rs"
    replace_once(
        vs_rs,
        "use settings::*;",
        "use settings::*;\npub use settings::{RowKind, SettingRow};",
    )
    replace_once(
        vs_rs,
        "const CLIMATE_KEYS: ",
        "pub const CLIMATE_KEYS: ",
    )
    replace_once(
        vs_rs,
        "    hidden_by_phone: Vec<u64>,\n    zone_ready: bool,",
        "    hidden_by_phone: Vec<u64>,\n    rows: Vec<(i64, SettingRow)>,\n    settings_written: Vec<(String, bool)>,\n    zone_ready: bool,",
    )
    replace_once(
        vs_rs,
        "            hidden_by_phone: Vec::new(),\n            zone_ready: false,",
        "            hidden_by_phone: Vec::new(),\n            rows: Vec::new(),\n            settings_written: Vec::new(),\n            zone_ready: false,",
    )
    with_settings_methods = """    pub fn with_climate(mut self, controls: bool) -> Self {
        if !controls {
            return self;
        }
        let Some(at) = self.accessories.iter().position(|a| a.iid == SEATS) else {
            return self;
        };
        let climate = vec![climate(), seats(true)];
        self.values.extend(initial_values(&climate));
        self.accessories.splice(at..=at, climate);
        self
    }

    pub fn with_settings(mut self, rows: &[SettingRow]) -> Self {
        let Some(at) = self.accessories.iter().position(|a| a.iid == AUTOMAKER_SETTINGS) else {
            return self;
        };
        if rows.is_empty() {
            return self;
        }
        for c in self.accessories[at].services.iter().flat_map(|s| &s.characteristics) {
            self.values.remove(&c.iid);
        }
        let (accessory, values) = page(rows);
        let accessory = vec![accessory];
        self.values.extend(initial_values(&accessory));
        self.accessories.splice(at..=at, accessory);
        self.rows = values;
        self
    }

    pub fn set_setting(&mut self, id: &str, value: &serde_json::Value) -> Vec<(Lane, Vec<u8>)> {
        let Some((iid, row)) = self.rows.iter().find(|(_, r)| r.id == id) else {
            return Vec::new();
        };
        let v = match (&row.kind, value) {
            (RowKind::Line(_), serde_json::Value::String(text)) => Value::str(text),
            (RowKind::Switch(_), serde_json::Value::Bool(on)) => Value::Bool(*on),
            _ => return Vec::new(),
        };
        let iid = *iid;
        let mut changed = Vec::new();
        self.car_sets(iid, v, &mut changed);
        update_notify(changed).into_iter().collect()
    }

    pub fn take_settings_written(&mut self) -> Vec<(String, bool)> {
        std::mem::take(&mut self.settings_written)
    }

    pub fn followed_iids(&self) -> Vec<i64> {
        self.followed.iter().copied().collect()
    }

    pub fn restore_followed(&mut self, iids: &[i64]) -> Vec<(Lane, Vec<u8>)> {
        let mut changed = Vec::new();
        for &iid in iids {
            if self.characteristic(iid).is_some() {
                self.followed.insert(iid);
                if let Some(v) = self.values.get(&iid) {
                    changed.push((Value::Int(iid), v.clone()));
                }
            }
        }
        update_notify(changed).into_iter().collect()
    }

    /// the Ultra Climate card pins the seat button onto the vents' column: see comfort_rows()
    pub fn without_vents(mut self) -> Self {
        for acc in self.accessories.iter_mut().filter(|a| a.iid == 512) {
            for c in acc.services.iter().filter(|s| VENTS.contains(&s.iid)).flat_map(|s| &s.characteristics) {
                self.values.remove(&c.iid);
            }
            acc.services.retain(|s| !VENTS.contains(&s.iid));
        }
        self
    }

    pub fn without_radio(mut self) -> Self {
        for acc in self.accessories.iter().filter(|a| a.iid == 4096 || a.iid == 4352) {
            for c in acc.services.iter().flat_map(|s| &s.characteristics) {
                self.values.remove(&c.iid);
            }
        }
        self.accessories.retain(|a| a.iid != 4096 && a.iid != 4352);
        self.controls.retain(|(svc, _)| *svc != NOW_PLAYING_SERVICE);
        self
    }"""
    orig_with_climate = """    pub fn with_climate(mut self, controls: bool) -> Self {
        if !controls {
            return self;
        }
        let Some(at) = self.accessories.iter().position(|a| a.iid == SEATS) else {
            return self;
        };
        let climate = vec![climate(), seats(true)];
        self.values.extend(initial_values(&climate));
        self.accessories.splice(at..=at, climate);
        self
    }"""
    replace_once(vs_rs, orig_with_climate, with_settings_methods)

    orig_write_tail = """            let before = self.values.insert(iid, v.clone());
            if before.as_ref() != Some(v) && self.followed.contains(&iid) {
                changed.push((Value::Int(iid), v.clone()));
            }
        }"""
    new_write_tail = """            if !self.followed.contains(&AUTO_CLIMATE)
                && (matches!(iid, 524 | 1027 | 1031) || CLIMATE_KEYS.iter().any(|(_, ci)| *ci == iid))
            {
                for acc in self.accessories.iter().filter(|a| a.iid == 512 || a.iid == SEATS) {
                    for c in acc.services.iter().flat_map(|s| &s.characteristics) {
                        self.followed.insert(c.iid);
                    }
                }
            }
            let before = self.values.insert(iid, v.clone());
            if before.as_ref() != Some(v) && self.followed.contains(&iid) {
                changed.push((Value::Int(iid), v.clone()));
            }
            let row = self.rows.iter().find(|(at, _)| *at == iid).map(|(_, r)| (r.id.clone(), r.kind.clone()));
            match (row, v) {
                (Some((id, RowKind::Switch(_))), Value::Bool(on)) if before.as_ref() != Some(v) => {
                    self.settings_written.push((id, *on));
                }
                (Some((id, RowKind::Button)), v) if v.as_int() == Some(BUTTON_PRESSED) => {
                    self.settings_written.push((id, true));
                    self.values.insert(iid, Value::Int(0));
                    changed.retain(|(k, _)| k.as_int() != Some(iid));
                    if self.followed.contains(&iid) {
                        changed.push((Value::Int(iid), Value::Int(0)));
                    }
                }
                _ => {}
            }
        }"""
    replace_once(vs_rs, orig_write_tail, new_write_tail)

    # 7. vehicle_state.rs: authoritative CAN climate updates (set_climate) must NOT run phone-side
    # synthetic UI rules (follow_auto / keep_zones_synced / run_max_ac), which otherwise clobber
    # autoClimateOn / fanAutoMode / zonesSynced / maxACOn when the car steps fanLevel under AUTO
    # or when partial maps (with goals.pending keys filtered out) are reconciled.
    replace_once(
        vs_rs,
        'println!("[cpVehicle] LIVI set {} to {}", c.name, shown(v));',
        '{ use std::io::Write as _; let _ = writeln!(std::io::stdout().lock(), "[cpVehicle] CAN set {} to {} (notify={})", c.name, shown(v), self.followed.contains(iid)); }',
    )
    replace_once(
        vs_rs,
        """        let written: Vec<_> = new
            .iter()
            .map(|(iid, v)| (Value::Int(*iid), v.clone()))
            .collect();
        self.settle(&written, &mut Vec::new());
        for (iid, v) in given {
            self.values.insert(iid, v);
        }""",
        """        let written: Vec<_> = new
            .iter()
            .map(|(iid, v)| (Value::Int(*iid), v.clone()))
            .collect();
        self.switch_by_level(&written, &mut Vec::new());
        let clear_max = given.iter().any(|(iid, v)| *iid == MAX_AC && *v == Value::Bool(false));
        for (iid, v) in given {
            self.values.insert(iid, v);
        }
        if clear_max {
            self.before_max_ac = None;
        }""",
    )


if __name__ == "__main__":
    main()
