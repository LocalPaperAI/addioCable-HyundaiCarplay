//! EV routing over CarPlay (Apple Maps) and Android Auto (Google Maps).
//!
//! The iPhone plans for an electric car when the identification says so (LIVI's vehicle
//! information/status groups: engine electric, charge plugs and their power) and the car answers
//! its 0xA100 StartVehicleStatusUpdates with 0xA101 updates that carry, next to LIVI's battery and
//! range fields, two JSON energy models: 26 the charging curve, 27 the consumption model.
//! The models and the field numbers are from KSubedi/ultimate-wireless-projection
//! (notes/carplay-ev.md, src/carplay-ev; driven and confirmed on a US Ioniq 5), which has them from
//! isaacwisdom/egmp-carplay-ev-routing and augard/evmaps (all GPL-3.0-or-later): its Ioniq 5
//! 77.4 kWh profile, with the EU plugs (CCS2 + Type 2) instead of CCS1 + J1772.
//!
//! LIVI's VehicleStatusUpdate has no 26/27, so `EvChannel` appends them to every 0xA101 on its
//! way out. Live telemetry is read directly from SocketCAN (`can0` by default) with zero eMMC
//! flash wear (cached in `/run/iap2bt/ev-soc`, persisted to `ev_soc_file` only on first valid fix
//! or >= 5% step), falling back to `ev_soc_file` when SocketCAN is disabled or unavailable.
//! The battery presets of the IONIQ 5 also keep the SoH there (`ev-soh`), written when it changes.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use iap2_csm::messages::identification::ChargingConnectorType;
use iap2_csm::{put_param, split_params};
use livi_helper_stack::vehicle::{Plugs, Vehicle};
use livi_helper_stack::{ChannelError, ControlChannel};

use crate::conf::Conf;
use crate::log;

pub const BATTERY_WH: u32 = 77_400;
/// LIVI's `Plugs::parse` names: CCS2 DC and Type 2 (Mennekes) AC with their peak power in W
#[cfg(test)]
pub const PLUGS: &str = "Combo2:235000,Mennekes:10900";
const IDENTIFICATION_INFO: u16 = 0x1D01;
const STATUS_SUB_START: u16 = 0xA100;
const STATUS_UPDATE: u16 = 0xA101;
const STATUS_SUB_STOP: u16 = 0xA102;
const STATUS_HEARTBEAT: Duration = Duration::from_secs(10);
const CHARGING_MODEL: u16 = 26;
const CONSUMPTION_MODEL: u16 = 27;
const CHARGING: &str = r#"{"model_id":12582922,"vehicle_parameters":{"vehicle_energy_axis_wh":[0,20000,38700,41022,61920,62694,65790,69660,73530,75852,77400],"vehicle_charge_axis_w":[230000,235000,228000,160000,160000,70000,48500,33500,25500,17000,12000],"energy_w_per_h":[0,3870,7740,11610,15480,19350,23220,27090,30960,34830,38700,42570,46440,50310,54180,58050,61920,65790,69660,73530,77400],"efficiency_factor":0.95}}"#;
const CONSUMPTION: &str = r#"{"model_id":12582921,"vehicle_parameters":{"vehicle_auxiliary_power_w":400.0,"vehicle_consumption_values_wh_per_m":[0.2254000186920166,0.18230000734329224,0.19320000410079957,0.21390001773834227,0.1721000075340271,0.1721000075340271,0.18310000896453857,0.2052000045776367,0.2266000032424927,0.25840001106262206],"vehicle_altitude_gain_consumption_wh_per_m":6.42,"vehicle_altitude_loss_consumption_wh_per_m":4.33}}"#;
const DEFAULT_AUX_POWER_W: u32 = 400;
/// range from the charge when the config gives none: 77.4 kWh at the model's 0.18 Wh/m
const WH_PER_KM: u32 = 180;
/// Nominal energy of the IONIQ 5 packs. These presets count with nominal * SoH. Checked on the 72.6 kWh
/// pack: 66-70 kWh per 100 % on the display, from pack V * I and the energy counters over two drives
/// (73 -> 39 %, 3-7 degC) at 94.5 % SoH. Any other `ev_battery_kwh` is the owner's own number and stays.
const IONIQ5_PACKS_WH: [u32; 4] = [58_000, 72_600, 77_400, 84_000];
/// Until the car has reported its SoH: that of the MY22 car above. Better to plan with a little too
/// little than to arrive with less than Maps promised.
const SOH_UNKNOWN_PCT: u8 = 94;
/// What counts as a real SoH, from the bus and from the file.
const SOH_PCT: std::ops::RangeInclusive<u8> = 50..=100;
const TMP_SOC_FILE: &str = "/run/iap2bt/ev-soc";
/// 12 V battery voltage for the IONIQ Tools split panel, only there while the CAN bus is live.
#[cfg(target_os = "linux")]
const TMP_12V_FILE: &str = "/run/iap2bt/ev-12v";
/// 12 V auxiliary battery SoC (%) from `0x410` (`ICU_BS2SoC`), used on trims where `can1` is unwired
/// and `0x0942_5502` byte 1 is zeroed on `can0`.
#[cfg(target_os = "linux")]
const TMP_12V_SOC_FILE: &str = "/run/iap2bt/ev-12v-soc";
/// Warmest part of the battery for the same panel.
#[cfg(target_os = "linux")]
const TMP_TEMP_MAX_FILE: &str = "/run/iap2bt/ev-temp-max";
/// Battery heater power in W for the same panel, only there once the heater has run.
#[cfg(target_os = "linux")]
const TMP_HEATER_FILE: &str = "/run/iap2bt/ev-heater";
pub const AA_EV_BIN_PATH: &str = "/run/iap2bt/aa_ev.bin";
pub const AA_EV_DISABLED_PATH: &str = "/run/iap2bt/aa.ev_disabled";
pub const AA_EV_FORCE_PATH: &str = "/run/iap2bt/aa.ev_force";
pub const AA_EV_MAGIC: u32 = 0x4141_4556; // "AAEV"
pub const AA_EV_VERSION: u16 = 1;
pub const AA_EV_FLAG_READY: u8 = 0x01;
pub const AA_EV_FLAG_LOW_BATTERY: u8 = 0x02;
pub const AA_EV_FLAG_CHARGING: u8 = 0x04;

static AA_EV_SEQ: AtomicU32 = AtomicU32::new(0);
/// Charge in % and coldest battery part in C, as last pushed.
static BATTERY_NOW: std::sync::Mutex<(Option<f64>, Option<f32>)> = std::sync::Mutex::new((None, None));
/// Live cluster distance-unit setting from CAN `0x226` / `0x0882_2501` (`d5.4`):
/// `0` = not seen yet, `1` = metric (km), `2` = imperial (miles).
static CLUSTER_UNIT: AtomicU8 = AtomicU8::new(0);

pub fn cluster_imperial() -> Option<bool> {
    match CLUSTER_UNIT.load(Ordering::Relaxed) {
        1 => Some(false),
        2 => Some(true),
        _ => None,
    }
}

#[cfg(target_os = "linux")]
fn set_cluster_imperial(imp: Option<bool>) {
    if let Some(v) = imp {
        CLUSTER_UNIT.store(if v { 2 } else { 1 }, Ordering::Relaxed);
    }
}

const BASE_ENERGY_AXIS_WH: [u64; 11] = [
    0, 20_000, 38_700, 41_022, 61_920, 62_694, 65_790, 69_660, 73_530, 75_852, 77_400,
];
const BASE_CHARGE_AXIS_W: [u64; 11] = [
    230_000, 235_000, 228_000, 160_000, 160_000, 70_000, 48_500, 33_500, 25_500, 17_000, 12_000,
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvProfile {
    pub battery_wh: u32,
    pub auto_capacity: bool,
    pub explicit_peak_dc: bool,
    pub plugs: String,
    pub wh_per_km: u32,
    pub is_2d: bool,
    pub hud_prof: crate::hud::Profile,
    /// Known to be an IONIQ 5 (`NE`), see `is_ioniq5`: gates the frames only checked on that model.
    pub is_ioniq5: bool,
    /// IONIQ 5 with `ev_battery_kwh=72.6`, see `ioniq5`.
    pub is_ioniq5_72kwh: bool,
    /// Nominal energy of a pack in `IONIQ5_PACKS_WH`: the capacity follows the SoH. `battery_wh` is then
    /// the capacity without a known SoH.
    pub nominal_wh: Option<u32>,
    pub imperial_dte: bool,
    pub dc_connector: u8,
    pub ac_connector: u8,
    pub peak_dc_w: u32,
}

fn connector_code(t: ChargingConnectorType) -> u8 {
    match t {
        ChargingConnectorType::Ccs1 => 0,
        ChargingConnectorType::Ccs2 => 1,
        ChargingConnectorType::J1772 => 2,
        ChargingConnectorType::Chademo => 3,
        ChargingConnectorType::Mennekes => 4,
        ChargingConnectorType::GbtDc => 5,
        ChargingConnectorType::GbtAc => 6,
        ChargingConnectorType::NacsDc => 7,
        ChargingConnectorType::NacsAc => 8,
    }
}

fn default_peak_dc_w(battery_wh: u32, is_2d: bool) -> u32 {
    if is_2d || battery_wh <= 50_000 {
        85_000
    } else if battery_wh <= 60_000 {
        180_000
    } else if battery_wh <= 68_000 {
        100_000
    } else {
        235_000
    }
}

fn has_explicit_dc_watts(raw: &str) -> bool {
    for entry in raw.split(',') {
        let Some((name, watts)) = entry.trim().split_once(':') else {
            continue;
        };
        let Ok(w) = watts.trim().parse::<u32>() else {
            continue;
        };
        if w == 0 {
            continue;
        }
        let is_dc = matches!(
            name.trim().to_ascii_lowercase().as_str(),
            "combo1"
                | "ccs1"
                | "combo2"
                | "ccs2"
                | "chademo"
                | "gbt"
                | "gbtdc"
                | "gbt_dc"
                | "gbt-dc"
                | "teslasupercharger"
                | "nacs"
                | "nacsdc"
                | "nacs_dc"
                | "nacs-dc"
                | "tesla"
                | "j3400"
        );
        if is_dc {
            return true;
        }
    }
    false
}

/// Normalize human-friendly connector aliases in `ev_plugs` (e.g. `CCS1`, `CCS2`, `Type2`,
/// `CHAdeMO`, `NACS`, `NacsDc`) into LIVI `Plugs::parse` canonical names so both CarPlay iAP2
/// identification and Android Auto `EVConnectorType` receive valid connectors.
pub fn normalize_plugs_str(raw: &str, default_dc_w: u32) -> String {
    let mut items = Vec::new();
    for entry in raw.split(',') {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (name, watts_opt) = match trimmed.split_once(':') {
            Some((n, w)) => (n.trim(), Some(w.trim())),
            None => (trimmed, None),
        };
        let lower = name.to_ascii_lowercase();
        let (canon, fallback_w): (&str, Option<u32>) = match lower.as_str() {
            "combo1" | "ccs1" => ("Combo1", Some(default_dc_w)),
            "combo2" | "ccs2" => ("Combo2", Some(default_dc_w)),
            "j1772" | "type1" | "saej1772" | "nacsac" | "nacs_ac" | "nacs-ac" => {
                ("J1772", Some(10_900))
            }
            "mennekes" | "type2" | "iec62196" => ("Mennekes", Some(10_900)),
            "chademo" => ("Chademo", Some(62_500)),
            "gbt" | "gbtdc" | "gbt_dc" | "gbt-dc" => ("Gbt", Some(default_dc_w)),
            "teslasupercharger" | "nacs" | "nacsdc" | "nacs_dc" | "nacs-dc" | "tesla" | "j3400" => {
                ("TeslaSupercharger", Some(default_dc_w))
            }
            _ => (name, None),
        };
        let item = match (watts_opt.filter(|w| !w.is_empty()), fallback_w) {
            (Some(w), _) => format!("{canon}:{w}"),
            (None, Some(fw)) => format!("{canon}:{fw}"),
            (None, None) => canon.to_string(),
        };
        if !items.contains(&item) {
            items.push(item);
        }
    }
    items.join(",")
}

/// Detect market region from Gen5W_L firmware version files when `ev_plugs` is unset:
/// `.USA.` / `.CAN.` / `.KOR.` default to CCS1 (`Combo1`) + `J1772`; EU/AU/Global default to CCS2 (`Combo2`) + `Mennekes`.
fn detect_default_ccs1_market() -> bool {
    for path in ["/etc/version.info", "/etc/sw_version", "/app/data/version.info"] {
        if let Ok(txt) = std::fs::read_to_string(path) {
            let up = txt.to_ascii_uppercase();
            if up.contains(".USA.") || up.contains(".CAN.") || up.contains(".KOR.") {
                return true;
            }
            if up.contains(".EUR.") || up.contains(".AUS.") || up.contains(".GBR.") {
                return false;
            }
        }
    }
    false
}

/// Whether the car says it is an IONIQ 5: its VBTConfig name, else the model in the AP name.
/// Not `Conf::name`: that one falls back to "Ioniq 5" for a car it does not know.
fn is_ioniq5(vbt_name: Option<&str>, ssid: &str) -> bool {
    let from_ssid = || crate::conf::infer_name_from_ssid(ssid);
    let Some(name) = vbt_name.map(str::to_string).or_else(from_ssid) else {
        return false;
    };
    name.to_ascii_lowercase()
        .split_once("ioniq")
        .is_some_and(|(_, rest)| rest.trim_start_matches([' ', '-', '_']).starts_with('5'))
}

impl EvProfile {
    pub fn from_conf(c: &Conf, hud_prof: crate::hud::Profile) -> Self {
        let is_2d = hud_prof == crate::hud::Profile::Classic2D;
        let mut p = Self::from_params(c.ev_battery_kwh, c.ev_plugs.as_deref(), &c.hud_units, is_2d);
        p.hud_prof = hud_prof;
        if !is_2d && is_ioniq5(crate::conf::vbt_device_name().as_deref(), &c.ssid) {
            p.ioniq5()
        } else {
            p
        }
    }

    /// Values only checked on the IONIQ 5. The 72.6 kWh preset stands for the MY21/22 pack: it gets its
    /// usable energy and its own road load (`road_load`). Both belong together: with the capacity learned
    /// from 0x25C (57-60 kWh on that car) the higher road load would overshoot, so auto stays as it is.
    fn ioniq5(mut self) -> Self {
        self.is_ioniq5 = true;
        // Auto learns from the energy the car itself reports (0x25C), so the SoH does not come on top.
        if !self.auto_capacity && IONIQ5_PACKS_WH.contains(&self.battery_wh) {
            self.is_ioniq5_72kwh = self.battery_wh == 72_600;
            self.nominal_wh = Some(self.battery_wh);
            self.battery_wh = self.capacity_at_soh(Some(SOH_UNKNOWN_PCT));
        }
        self
    }

    /// The capacity at this state of health, in steps of 100 Wh.
    fn capacity_at_soh(&self, soh_pct: Option<u8>) -> u32 {
        match (self.nominal_wh, soh_pct) {
            (Some(wh), Some(soh)) => (wh * u32::from(soh) + 5_000) / 10_000 * 100,
            _ => self.battery_wh,
        }
    }

    pub fn from_params(
        ev_battery_kwh: Option<f64>,
        ev_plugs: Option<&str>,
        hud_units: &str,
        is_2d: bool,
    ) -> Self {
        let auto_capacity = ev_battery_kwh.is_none();
        let explicit_peak_dc = ev_plugs.is_some_and(has_explicit_dc_watts);
        let battery_wh = ev_battery_kwh
            .map(|k| (k * 1000.0).round() as u32)
            .unwrap_or(if is_2d { 49_000 } else { BATTERY_WH });
        let default_dc_w = default_peak_dc_w(battery_wh, is_2d);
        let plugs = ev_plugs
            .map(|s| normalize_plugs_str(s, default_dc_w))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                if detect_default_ccs1_market() {
                    format!("Combo1:{default_dc_w},J1772:10900")
                } else {
                    format!("Combo2:{default_dc_w},Mennekes:10900")
                }
            });
        let wh_per_km = if is_2d { 150 } else { WH_PER_KM };
        let imperial_dte = crate::hud::Units::parse(hud_units) == crate::hud::Units::Imperial;

        let parsed = Plugs::parse(&plugs);
        let mut dc_connector: Option<u8> = None;
        let mut ac_connector: Option<u8> = None;
        let mut peak_dc_w: Option<u32> = None;

        for t in parsed.types() {
            match t {
                ChargingConnectorType::Ccs1
                | ChargingConnectorType::Ccs2
                | ChargingConnectorType::Chademo
                | ChargingConnectorType::GbtDc
                | ChargingConnectorType::NacsDc => {
                    if dc_connector.is_none() {
                        dc_connector = Some(connector_code(t));
                        if let Some(w) = parsed.watts(t).filter(|&w| w > 0) {
                            peak_dc_w = Some(w);
                        }
                    }
                }
                ChargingConnectorType::J1772
                | ChargingConnectorType::Mennekes
                | ChargingConnectorType::GbtAc
                | ChargingConnectorType::NacsAc => {
                    if ac_connector.is_none() {
                        ac_connector = Some(connector_code(t));
                    }
                }
            }
        }

        Self {
            battery_wh,
            auto_capacity,
            explicit_peak_dc,
            plugs,
            wh_per_km,
            is_2d,
            hud_prof: if is_2d { crate::hud::Profile::Classic2D } else { crate::hud::Profile::Gen3 },
            is_ioniq5: false,
            is_ioniq5_72kwh: false,
            nominal_wh: None,
            imperial_dte,
            dc_connector: dc_connector.unwrap_or(1),
            ac_connector: ac_connector.unwrap_or(4),
            peak_dc_w: peak_dc_w.unwrap_or(default_dc_w),
        }
    }
}

pub fn charging_axes(battery_wh: u32, peak_dc_w: u32) -> (Vec<u32>, Vec<u32>, Vec<u32>) {
    let b_wh = battery_wh as u64;
    let p_dc = peak_dc_w as u64;
    let mut energy_axis: Vec<u32> = BASE_ENERGY_AXIS_WH
        .iter()
        .map(|&v| ((v * b_wh + (BATTERY_WH as u64 / 2)) / BATTERY_WH as u64) as u32)
        .collect();
    if let Some(last) = energy_axis.last_mut() {
        *last = battery_wh;
    }
    let charge_axis: Vec<u32> = BASE_CHARGE_AXIS_W
        .iter()
        .map(|&v| ((v * p_dc + 117_500) / 235_000) as u32)
        .collect();
    // 21 linear 5%-SoC breakpoints [0%, 5%, ..., 100%] matching `effective_energy_wh` (pct * cap_wh)
    // so Apple Maps' Wh -> arrival-% mapping never inflates arrival SoC by +1.3..+1.5% (#57).
    let mut w_per_h: Vec<u32> = (0..=20u64)
        .map(|i| ((b_wh * i + 10) / 20) as u32)
        .collect();
    if let Some(last) = w_per_h.last_mut() {
        *last = battery_wh;
    }
    (energy_axis, charge_axis, w_per_h)
}

pub fn consumption_model_json(aux_power_w: u32) -> String {
    let w = aux_power_w.clamp(200, 10_000);
    if w == DEFAULT_AUX_POWER_W {
        return CONSUMPTION.to_string();
    }
    CONSUMPTION.replacen(
        "\"vehicle_auxiliary_power_w\":400.0",
        &format!("\"vehicle_auxiliary_power_w\":{w}.0"),
        1,
    )
}

/// Steady auxiliary + HVAC load (W, quantised to 100 W steps) for CarPlay `0xA101` param 27:
/// prefers live 60 s-smoothed `aux_w + battery_heater_w` when measured (IONIQ 5/6), falling back
/// to the ambient-temperature `AUX_CURVE` (`12 C -> 600 W`, `0 C -> 1200 W`, `20 C -> 400 W`) on
/// models like Kia EV6 (`0x226` / `0x0882_2501`), or `400 W` before ambient temperature is seen.
pub fn carplay_aux_power_w(tel: &EvTelemetry) -> u32 {
    if let Some(measured) = tel.aux_w {
        return ((measured.saturating_add(tel.battery_heater_w) + 50) / 100 * 100).clamp(200, 10_000);
    }
    if let Some(c) = tel.outside_temp_c.filter(|c| (-40.0..=60.0).contains(c)) {
        return ((aux_curve_w(c) + 50) / 100 * 100).clamp(300, 3_500);
    }
    DEFAULT_AUX_POWER_W
}

pub fn charging_model_json(battery_wh: u32, peak_dc_w: u32) -> String {
    if battery_wh == BATTERY_WH && peak_dc_w == 235_000 {
        return CHARGING.to_string();
    }
    let (energy_axis, charge_axis, w_per_h) = charging_axes(battery_wh, peak_dc_w);

    let fmt_arr = |vals: &[u32]| -> String {
        vals.iter().map(u32::to_string).collect::<Vec<_>>().join(",")
    };
    format!(
        r#"{{"model_id":12582922,"vehicle_parameters":{{"vehicle_energy_axis_wh":[{}],"vehicle_charge_axis_w":[{}],"energy_w_per_h":[{}],"efficiency_factor":0.95}}}}"#,
        fmt_arr(&energy_axis),
        fmt_arr(&charge_axis),
        fmt_arr(&w_per_h),
    )
}

/// Road load (A, B, C) in N, N*s/m, N*s^2/m^2.
fn road_load(profile: &EvProfile, outside_c: Option<f32>) -> (f32, f32, f32) {
    if profile.is_2d {
        // Hyundai Inster (~1420 kg, C_rr ~0.0087, C_d*A ~0.69 m^2 -> ~150 Wh/km mixed)
        return (121.5, 1.45, 0.423);
    }
    // E-GMP IONIQ 5/6 & EV6 (~2050 kg, C_rr ~0.0086, C_d*A ~0.57 m^2 -> ~180 Wh/km mixed)
    let (a, b, c) = (173.0, 1.75, 0.349);
    let Some(t) = outside_c.filter(|_| profile.is_ioniq5_72kwh) else {
        return (a, b, c);
    };
    // Fitted to the pack energy of two IONIQ 5 drives at 3-7 degC (108 km), together with the losses of
    // field 3: +24 % at 120 km/h. Not measured below 3 degC (held) and above 7 degC, where it goes back
    // to the common values until 16 degC.
    const COLD: (f32, f32) = (210.0, 0.452);
    let cold = ((16.0 - t) / (16.0 - 7.0)).clamp(0.0, 1.0);
    (a + (COLD.0 - a) * cold, b, c + (COLD.1 - c) * cold)
}

// --- Clean-room Android Auto SensorSource EV Energy Model (Sensor 23 / 25 / 6) ---

fn pb_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn pb_tag(out: &mut Vec<u8>, field: u32, wire_type: u8) {
    pb_varint(out, ((field as u64) << 3) | (wire_type as u64));
}

fn pb_u64(out: &mut Vec<u8>, field: u32, v: u64) {
    pb_tag(out, field, 0);
    pb_varint(out, v);
}

fn pb_sint32(out: &mut Vec<u8>, field: u32, v: i32) {
    let zz = ((v << 1) ^ (v >> 31)) as u32 as u64;
    pb_tag(out, field, 0);
    pb_varint(out, zz);
}

fn pb_f32(out: &mut Vec<u8>, field: u32, v: f32) {
    pb_tag(out, field, 5);
    out.extend_from_slice(&v.to_le_bytes());
}

fn pb_bytes(out: &mut Vec<u8>, field: u32, payload: &[u8]) {
    pb_tag(out, field, 2);
    pb_varint(out, payload.len() as u64);
    out.extend_from_slice(payload);
}

fn pb_wrapped_u64(out: &mut Vec<u8>, field: u32, v: u64) {
    let mut inner = Vec::with_capacity(11);
    pb_u64(&mut inner, 1, v);
    pb_bytes(out, field, &inner);
}

fn pb_wrapped_f32(out: &mut Vec<u8>, field: u32, v: f32) {
    let mut inner = Vec::with_capacity(5);
    pb_f32(&mut inner, 1, v);
    pb_bytes(out, field, &inner);
}

/// Map `EvProfile::plugs` to Android Auto GAL `EVConnectorType` enum values:
/// 1 = J1772, 2 = MENNEKES (Type 2), 3 = CHADEMO, 4 = COMBO_1 (CCS1), 5 = COMBO_2 (CCS2),
/// 9 = GBT (AC), 10 = GBT_DC, 14 = NACS / Supercharger.
pub fn aa_ev_connectors(plugs_str: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut push_code = |code: u8| {
        if !out.contains(&code) && out.len() < 8 {
            out.push(code);
        }
    };
    let parsed = Plugs::parse(plugs_str);
    for t in parsed.types() {
        let code: u8 = match t {
            ChargingConnectorType::J1772 => 1,
            ChargingConnectorType::Mennekes => 2,
            ChargingConnectorType::Chademo => 3,
            ChargingConnectorType::Ccs1 => 4,
            ChargingConnectorType::Ccs2 => 5,
            ChargingConnectorType::GbtAc => 9,
            ChargingConnectorType::GbtDc => 10,
            ChargingConnectorType::NacsDc | ChargingConnectorType::NacsAc => 14,
        };
        push_code(code);
    }
    // Accept common human aliases in extra.conf (e.g. CCS2, CCS1, Type2, NACS, NacsDc, Tesla, GBT)
    for item in plugs_str.split(',') {
        let name = item.split(':').next().unwrap_or("").trim().to_ascii_lowercase();
        let alias = match name.as_str() {
            "j1772" | "type1" | "saej1772" => Some(1),
            "mennekes" | "type2" | "iec62196" => Some(2),
            "chademo" => Some(3),
            "combo1" | "ccs1" => Some(4),
            "combo2" | "ccs2" => Some(5),
            "gbt" | "gbtac" | "gbt_ac" => Some(9),
            "gbtdc" | "gbt_dc" => Some(10),
            "nacs" | "nacsdc" | "nacsac" | "nacs_dc" | "nacs_ac" | "tesla" | "j3400" => Some(14),
            _ => None,
        };
        if let Some(code) = alias {
            push_code(code);
        }
    }
    if out.is_empty() {
        out.extend_from_slice(&[5, 2]); // CCS2 + Type 2 default
    }
    out
}

/// Auxiliary + heat-pump HVAC power draw vs ambient temperature (degC -> W).
const AUX_CURVE: [(f32, u64); 7] = [
    (-20.0, 2_800),
    (-10.0, 1_900),
    (0.0, 1_200),
    (10.0, 650),
    (20.0, 400),
    (30.0, 950),
    (40.0, 1_800),
];

fn aux_curve_w(temp_c: f32) -> u32 {
    let (first, last) = (AUX_CURVE[0], AUX_CURVE[AUX_CURVE.len() - 1]);
    let t = temp_c.clamp(first.0, last.0);
    let i = AUX_CURVE.iter().rposition(|p| p.0 <= t).unwrap_or(0).min(AUX_CURVE.len() - 2);
    let ((t0, w0), (t1, w1)) = (AUX_CURVE[i], AUX_CURVE[i + 1]);
    (w0 as f32 + (w1 as f32 - w0 as f32) * (t - t0) / (t1 - t0)).round() as u32
}

/// `(seconds from now, W)` for the drive ahead, from the measured power. Holding the current value
/// is hardly better than the curve alone: right after the start the climate draws up to 5 kW, but
/// only for minutes. So it goes back to the curve within 15 min. The battery heater fades over 30 min
/// (a run took 26-33 min on a MY22 72.6 kWh IONIQ 5). Empty without a measurement.
fn aux_forecast(aux_w: Option<u32>, heater_w: u32, outside_c: Option<f32>) -> Vec<(u64, u64)> {
    let Some(now_w) = aux_w else { return Vec::new() };
    let later_w = outside_c.map_or(now_w, aux_curve_w);
    let mut points = vec![(0, now_w + heater_w), (900, later_w + heater_w / 2)];
    if heater_w > 0 {
        points.push((1_800, later_w));
    }
    points.into_iter().map(|(sec, w)| (sec, u64::from(w))).collect()
}

/// Encode clean-room protobuf `VehicleEnergyModelData` (Android Auto GAL Sensor 23 / 25)
/// in base SI units (Wh, W, m/s, N, degC, s) for Google Maps EV Routing & arrival battery forecast.
#[cfg(test)]
pub fn encode_aa_energy_model(profile: &EvProfile, current_wh: u32) -> Vec<u8> {
    encode_aa_energy_model_live(profile, current_wh, profile.battery_wh, None)
}

pub fn encode_aa_energy_model_live(
    profile: &EvProfile,
    current_wh: u32,
    capacity_wh: u32,
    tel: Option<&EvTelemetry>,
) -> Vec<u8> {
    let cap_wh = capacity_wh.max(1_000);
    // Google Maps drops the model if battery_level_wh == 0; clamp to >= 100 Wh.
    let level_wh = current_wh.max(100).min(cap_wh);

    // Only what the car has reported goes out as a measurement (fields 1.5, 1.7, 1.8); the model
    // curves below still need a number, so they keep neutral defaults when a value is unknown.
    let outside_seen = tel.and_then(|t| t.outside_temp_c).map(|c| c.clamp(-40.0, 60.0));
    let battery_seen = tel.and_then(|t| t.battery_temp_c).map(|c| c.clamp(-40.0, 65.0));
    let outside_c = outside_seen.unwrap_or(20.0);
    let battery_c = battery_seen.or(outside_seen).unwrap_or(22.0);
    // GAL HvacStatus enum: 0 = UNKNOWN_HVAC_STATUS, 1 = OFF_HVAC_STATUS, 2 = ON_HVAC_STATUS
    let hvac_status: u64 = match tel.and_then(|t| t.hvac_on) {
        Some(true) => 2,
        Some(false) => 1,
        None => 0,
    };
    // Dry air density (kg/m^3) at sea level scaled from 20 C (293.15 K -> 1.225) by ideal gas law
    // so winter highway aerodynamic drag accurately reflects denser cold air.
    let air_density = (1.225_f32 * (293.15_f32 / (273.15_f32 + outside_c))).clamp(1.00, 1.55);

    let mut out = Vec::with_capacity(768);

    // Field 1: VehicleEnergyInfo (current battery energy, capacity, live HVAC & temperature state)
    let mut info = Vec::with_capacity(48);
    pb_wrapped_u64(&mut info, 3, level_wh as u64);
    pb_wrapped_u64(&mut info, 4, cap_wh as u64);
    pb_u64(&mut info, 5, hvac_status);
    pb_f32(&mut info, 6, air_density);
    if let Some(c) = outside_seen {
        pb_f32(&mut info, 7, c);
    }
    if let Some(c) = battery_seen {
        pb_f32(&mut info, 8, c);
    }
    pb_bytes(&mut out, 1, &info);

    // Field 2: Coastdown road-load polynomial F(v) = A + B*v + C*v^2 (N, N*s/m, N*s^2/m^2)
    let (a_n, b_ns_m, c_ns2_m2) = road_load(profile, outside_seen);
    let mut road = Vec::with_capacity(24);
    pb_wrapped_f32(&mut road, 1, a_n);
    pb_wrapped_f32(&mut road, 2, b_ns_m);
    pb_wrapped_f32(&mut road, 3, c_ns2_m2);
    pb_bytes(&mut out, 2, &road);

    // Field 3: Drivetrain (PMSM + inverter) loss map vs speed (m/s) and wheel power (W, sint32)
    let mut dt_map = Vec::with_capacity(280);
    const SPEEDS_MS: [f32; 5] = [0.0, 10.0, 20.0, 30.0, 40.0];
    const WHEEL_POWERS_W: [i32; 8] = [-60_000, -30_000, -10_000, 0, 10_000, 30_000, 60_000, 120_000];
    for &spd in &SPEEDS_MS {
        let mut row = Vec::with_capacity(64);
        pb_f32(&mut row, 1, spd);
        for &pw in &WHEEL_POWERS_W {
            let loss_w = if pw >= 0 {
                (pw as f64 * 0.08 + spd as f64 * 8.0).round() as u64
            } else {
                ((-pw) as f64 * 0.12 + spd as f64 * 8.0).round() as u64
            };
            let mut pt = Vec::with_capacity(14);
            pb_sint32(&mut pt, 1, pw);
            pb_wrapped_u64(&mut pt, 2, loss_w);
            pb_bytes(&mut row, 2, &pt);
        }
        pb_bytes(&mut dt_map, 7, &row);
    }
    pb_bytes(&mut out, 3, &dt_map);

    // Field 4: DC fast-charging power curve (energy_wh -> max_power_w)
    // Always derive peak DC power from `profile.peak_dc_w` (explicit `ev_plugs` wattage, explicit
    // `ev_battery_kwh` pack preset, or model class default — 235 kW on 3Gen E-GMP, 85 kW on 2D Inster),
    // never from live `learned_capacity_wh` (`cap_wh`), which varies across SoC and pack temperature
    // (e.g. 57.2..59.8 kWh on a MY22 72.6 kWh IONIQ 5) and must only scale the energy axis.
    let effective_dc_w = profile.peak_dc_w.max(25_000);
    let (energy_axis, charge_axis, _) = charging_axes(cap_wh, effective_dc_w);
    let mut chg_curve = Vec::with_capacity(128);
    for (&e_wh, &p_w) in energy_axis.iter().zip(charge_axis.iter()) {
        let mut pt = Vec::with_capacity(12);
        pb_u64(&mut pt, 1, e_wh as u64);
        pb_u64(&mut pt, 2, p_w.max(5_000) as u64);
        pb_bytes(&mut chg_curve, 1, &pt);
    }
    pb_bytes(&mut out, 4, &chg_curve);

    // Field 5: HV pack I^2*R internal losses vs battery power (W, sint32), cold-temperature compensated
    let (base_r_ohm, v_nom): (f64, f64) = if profile.is_2d {
        (0.065, 310.0)
    } else {
        (0.055, 697.0)
    };
    let cold_r_mult = if battery_c < 20.0 {
        1.0 + f64::from((20.0 - battery_c).clamp(0.0, 35.0)) * 0.025
    } else {
        1.0
    };
    let r_ohm = base_r_ohm * cold_r_mult;
    const BATT_POWERS_W: [i32; 8] = [-100_000, -50_000, -20_000, 0, 20_000, 50_000, 100_000, 180_000];
    let mut pack_losses = Vec::with_capacity(96);
    for &bp in &BATT_POWERS_W {
        let current_a = (bp as f64) / v_nom;
        let loss_w = (r_ohm * current_a * current_a).round() as u64;
        let mut pt = Vec::with_capacity(14);
        pb_sint32(&mut pt, 1, bp);
        pb_wrapped_u64(&mut pt, 2, loss_w);
        pb_bytes(&mut pack_losses, 4, &pt);
    }
    pb_bytes(&mut out, 5, &pack_losses);

    // Field 6: Measured auxiliary power now and the way back to the curve, {seconds from now, W}.
    // Maps interpolates between the points and goes over to field 7 15 min after the last one.
    if let Some(t) = tel {
        for (sec, aux_w) in aux_forecast(t.aux_w, t.battery_heater_w, outside_seen) {
            let mut pt = Vec::with_capacity(12);
            pb_u64(&mut pt, 1, sec);
            pb_wrapped_u64(&mut pt, 3, aux_w);
            pb_bytes(&mut out, 6, &pt);
        }
    }

    // Field 7: Auxiliary + heat-pump HVAC power draw vs ambient temperature (degC -> W)
    // Unlike fields 3, 5 and 8 there is no wrapper message: each point is its own field 7.
    for &(temp_c, aux_w) in &AUX_CURVE {
        let mut pt = Vec::with_capacity(12);
        pb_f32(&mut pt, 1, temp_c);
        pb_wrapped_u64(&mut pt, 4, aux_w);
        pb_bytes(&mut out, 7, &pt);
    }

    // Field 8: DC charge-time lookup tables integrated from field 4's charging curve
    // (headroom_wh = cap_wh - energy_wh -> seconds to full, per DC charger tier).
    const CHARGER_TIERS_W: [u32; 3] = [50_000, 150_000, 350_000];
    let mut ttf_tables = Vec::with_capacity(256);
    let n_pts = energy_axis.len();
    for &tier_w in &CHARGER_TIERS_W {
        let mut cum_sec_from_i = vec![0u64; n_pts];
        let mut acc_s: f64 = 0.0;
        for i in (0..n_pts.saturating_sub(1)).rev() {
            let de_wh = (energy_axis[i + 1].saturating_sub(energy_axis[i])) as f64;
            let p0 = charge_axis[i].min(tier_w).max(5_000) as f64;
            let p1 = charge_axis[i + 1].min(tier_w).max(5_000) as f64;
            let p_avg_net = 0.5 * (p0 + p1) * 0.95;
            if de_wh > 0.0 && p_avg_net > 0.0 {
                acc_s += (de_wh * 3600.0) / p_avg_net;
            }
            cum_sec_from_i[i] = acc_s.round() as u64;
        }
        let mut tbl = Vec::with_capacity(84);
        pb_u64(&mut tbl, 1, tier_w as u64);
        // Emit in ascending headroom_wh order (0 Wh -> 0 s ... cap_wh -> full s)
        for i in (0..n_pts).rev() {
            let headroom_wh = cap_wh.saturating_sub(energy_axis[i]);
            let mut pt = Vec::with_capacity(12);
            pb_u64(&mut pt, 1, headroom_wh as u64);
            pb_u64(&mut pt, 2, cum_sec_from_i[i]);
            pb_bytes(&mut tbl, 2, &pt);
        }
        pb_bytes(&mut ttf_tables, 1, &tbl);
    }
    pb_bytes(&mut out, 8, &ttf_tables);

    out
}

/// Serialize a 32-byte `AaEvSnapshotHdr` + optional `VehicleEnergyModelData` payload for
/// `libcpaac.so` (`vendor/aawireless.c`) to serve over Android Auto's GAL `SensorSource` channel.
pub fn build_aa_ev_snapshot_bytes(
    profile: &EvProfile,
    tel: &EvTelemetry,
    fixed_soc: Option<f64>,
    fixed_range: Option<u16>,
    seq: u32,
) -> Vec<u8> {
    let conns = aa_ev_connectors(&profile.plugs);
    let mut conn_arr = [0u8; 8];
    let n_conn = conns.len().min(8);
    conn_arr[..n_conn].copy_from_slice(&conns[..n_conn]);

    let soc = fixed_soc
        .or_else(|| tel.soc_pct.map(f64::floor))
        .filter(|p| (0.0..=100.0).contains(p));

    let (flags, soc_u8, range_km, model_bytes) = if let Some(soc) = soc {
        let e3 = (soc * 1000.0).round() as u32;
        let cap_wh = tel.effective_capacity_wh(profile);
        let wh = tel.effective_energy_wh(profile, e3, fixed_soc.is_some());
        let range = fixed_range
            .or(tel.range_km)
            .unwrap_or((wh / profile.wh_per_km.max(1)) as u16);
        let low = tel.low_soc_warn.unwrap_or(e3 <= 20_000);
        let mut fl = AA_EV_FLAG_READY;
        if low {
            fl |= AA_EV_FLAG_LOW_BATTERY;
        }
        if tel.is_charging() {
            fl |= AA_EV_FLAG_CHARGING;
        }
        let pct_u8 = (soc.round() as i32).clamp(0, 100) as u8;
        let model = encode_aa_energy_model_live(profile, wh, cap_wh, Some(tel));
        (fl, pct_u8, range, model)
    } else {
        (0u8, 0u8, 0u16, Vec::new())
    };

    let model_len = model_bytes.len() as u32;
    let mut buf = Vec::with_capacity(32 + model_bytes.len());
    buf.extend_from_slice(&AA_EV_MAGIC.to_le_bytes());   // +0x00..0x04
    buf.extend_from_slice(&AA_EV_VERSION.to_le_bytes()); // +0x04..0x06
    buf.push(flags);                                     // +0x06
    buf.push(soc_u8);                                    // +0x07
    buf.extend_from_slice(&seq.to_le_bytes());           // +0x08..0x0C
    buf.extend_from_slice(&range_km.to_le_bytes());      // +0x0C..0x0E
    buf.push(n_conn as u8);                              // +0x0E
    buf.push(0);                                         // +0x0F (_reserved)
    buf.extend_from_slice(&conn_arr);                    // +0x10..0x18
    buf.extend_from_slice(&model_len.to_le_bytes());     // +0x18..0x1C
    buf.extend_from_slice(&0u32.to_le_bytes());          // +0x1C..0x20 (_pad)
    debug_assert_eq!(buf.len(), 32);
    buf.extend_from_slice(&model_bytes);
    buf
}

fn set_open_permissions_and_smack(path: &str) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644));
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(cpath) = std::ffi::CString::new(path) {
            unsafe {
                let _ = libc::setxattr(
                    cpath.as_ptr(),
                    c"security.SMACK64".as_ptr(),
                    b"*".as_ptr().cast(),
                    1,
                    0,
                );
            }
        }
    }
}

pub fn battery_now() -> (Option<f64>, Option<f32>) {
    *BATTERY_NOW.lock().unwrap_or_else(|e| e.into_inner())
}

/// Atomically publish `/run/iap2bt/aa_ev.bin` in tmpfs (zero eMMC wear) with `0644` + Smack `*`
/// so `AppProjection` (`App::projection`) can read live EV telemetry and energy-model updates.
pub fn write_aa_ev_snapshot(
    path: &str,
    profile: &EvProfile,
    tel: &EvTelemetry,
    fixed_soc: Option<f64>,
    fixed_range: Option<u16>,
) {
    *BATTERY_NOW.lock().unwrap_or_else(|e| e.into_inner()) = (fixed_soc.or(tel.soc_pct), tel.battery_temp_c);
    let _ = std::fs::remove_file(AA_EV_DISABLED_PATH);
    let seq = AA_EV_SEQ.fetch_add(1, Ordering::Relaxed).wrapping_add(1).max(1);
    let bytes = build_aa_ev_snapshot_bytes(profile, tel, fixed_soc, fixed_range, seq);
    let tmp = format!("{path}.new");
    if std::fs::write(&tmp, &bytes).is_ok() {
        set_open_permissions_and_smack(&tmp);
        let _ = std::fs::rename(&tmp, path);
    }
}

pub fn set_aa_ev_forced(forced: bool) {
    if forced {
        if std::fs::write(AA_EV_FORCE_PATH, b"1\n").is_ok() {
            set_open_permissions_and_smack(AA_EV_FORCE_PATH);
        }
    } else {
        let _ = std::fs::remove_file(AA_EV_FORCE_PATH);
    }
}

/// Remove `/run/iap2bt/aa_ev.bin` and mark Android Auto EV advertisement disabled when `ev=0`
/// or a non-EV powertrain (ICE/HEV/PHEV) is detected.
pub fn clear_aa_ev_snapshot(path: &str) {
    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_file(AA_EV_FORCE_PATH);
    if std::fs::write(AA_EV_DISABLED_PATH, b"1\n").is_ok() {
        set_open_permissions_and_smack(AA_EV_DISABLED_PATH);
    }
}

#[derive(Clone)]
pub struct EvModels {
    battery_wh: u32,
    peak_dc_w: u32,
    auto_capacity: bool,
    explicit_peak_dc: bool,
    is_2d: bool,
    charging: Arc<[u8]>,
    consumption: Arc<[u8]>,
    aux_power_w: Arc<AtomicU32>,
}

impl EvModels {
    pub fn for_profile(p: &EvProfile) -> Self {
        let mut chg = charging_model_json(p.battery_wh, p.peak_dc_w).into_bytes();
        chg.push(0);
        let mut con = CONSUMPTION.as_bytes().to_vec();
        con.push(0);
        Self {
            battery_wh: p.battery_wh,
            peak_dc_w: p.peak_dc_w,
            auto_capacity: p.auto_capacity,
            explicit_peak_dc: p.explicit_peak_dc,
            is_2d: p.is_2d,
            charging: Arc::from(chg),
            consumption: Arc::from(con),
            aux_power_w: Arc::new(AtomicU32::new(DEFAULT_AUX_POWER_W)),
        }
    }

    pub fn set_aux_power_w(&self, aux_w: u32) {
        self.aux_power_w
            .store(aux_w.clamp(200, 10_000), Ordering::Relaxed);
    }

    fn consumption_bytes(&self) -> Vec<u8> {
        let w = self.aux_power_w.load(Ordering::Relaxed);
        if w == DEFAULT_AUX_POWER_W {
            return self.consumption.to_vec();
        }
        let mut con = consumption_model_json(w).into_bytes();
        con.push(0);
        con
    }

    fn charging_bytes_for_max_wh(&self, max_wh: Option<u32>) -> Vec<u8> {
        let Some(cap_wh) = max_wh.filter(|&w| w >= 20_000 && w != self.battery_wh) else {
            return self.charging.to_vec();
        };
        // A preset moves with the SoH, but it is still the same pack: its peak power stays.
        let dc_w = if self.explicit_peak_dc || !self.auto_capacity || !self.is_2d {
            self.peak_dc_w
        } else {
            default_peak_dc_w(cap_wh, self.is_2d)
        };
        let mut chg = charging_model_json(cap_wh, dc_w).into_bytes();
        chg.push(0);
        chg
    }
}

impl Default for EvModels {
    fn default() -> Self {
        let mut chg = CHARGING.as_bytes().to_vec();
        chg.push(0);
        let mut con = CONSUMPTION.as_bytes().to_vec();
        con.push(0);
        Self {
            battery_wh: BATTERY_WH,
            peak_dc_w: 235_000,
            auto_capacity: true,
            explicit_peak_dc: false,
            is_2d: false,
            charging: Arc::from(chg),
            consumption: Arc::from(con),
            aux_power_w: Arc::new(AtomicU32::new(DEFAULT_AUX_POWER_W)),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct EvTelemetry {
    pub soc_pct: Option<f64>,
    pub range_km: Option<u16>,
    pub low_soc_warn: Option<bool>,
    pub charging: Option<bool>,
    pub dc_charging: bool,
    pub ac_charging: bool,
    pub has_disp_soc: bool,
    pub has_vcu_dte: bool,
    pub has_bms_200ms: bool,
    pub has_obc_status: bool,
    pub clu_imperial: Option<bool>,
    pub is_ioniq5: bool,
    pub outside_temp_c: Option<f32>,
    /// `outside_temp_c` came from `0x31C` (0.5 C steps), so `0x226` (1 C steps) no longer sets it.
    pub outside_from_31c: bool,
    /// Coldest part of the battery
    pub battery_temp_c: Option<f32>,
    /// Warmest part of the battery (IONIQ 6), only for the IONIQ Tools panel
    pub battery_temp_max_c: Option<f32>,
    /// Voltage of the 12 V system at the DC/DC converter (`0x0942_5502` byte 1, or `0x0BC2_FA02` byte 6 fallback).
    pub aux_battery_v: Option<f64>,
    pub aux_v_from_ldc: bool,
    /// 12 V auxiliary battery SoC (`%`) from `0x410` (`ICU_BS2SoC` byte 2), fallback when `can1` voltage is absent.
    pub aux_battery_soc_pct: Option<u8>,
    pub bms_energy_wh: Option<u32>,
    pub learned_capacity_wh: Option<u32>,
    /// Hysteresis-stabilized 500 Wh-quantised usable pack capacity (`#57`), preventing `0.5%` SoC vs
    /// `2 Wh` `0x25C` sawtooth chatter (`70,000 <-> 69,500 Wh`) and mid-drive upward `batteryWh` jumps.
    pub stable_capacity_wh: Option<u32>,
    pub last_capacity_soc: Option<f64>,
    /// State of health of the pack, cut to whole percent. Scales the battery presets.
    pub soh_pct: Option<u8>,
    pub hvac_on: Option<bool>,
    pub hvac_run_field: Option<u8>,
    pub hvac_blower: Option<u8>,
    pub hvac_temp_shown: Option<bool>,
    /// Climate + 12 V power, smoothed (see `AuxPower`). Without the battery heater.
    pub aux_w: Option<u32>,
    pub battery_heater_w: u32,
}

/// Smooths the measured auxiliary power of the IONIQ 5 and 6 for `EvTelemetry::aux_w`. The raw values change
/// several times a second, and Google Maps plans a new route once the power moves by 500 W.
#[derive(Default)]
struct AuxPower {
    climate: Option<(u32, Instant)>,
    dcdc: Option<(u32, Instant)>,
    mean: Option<(f64, Instant)>,
}

impl AuxPower {
    /// 0x092 and 0x257 come several times a second (longest gap with the car awake: 7 s, IONIQ 6: 14 s).
    const STALE: Duration = Duration::from_secs(30);
    const SMOOTH_S: f64 = 60.0;
    const STEP_W: f64 = 400.0;

    /// Returns whether `tel` changed.
    fn apply_can_frame(&mut self, tel: &mut EvTelemetry, raw_can_id: u32, data: &[u8], now: Instant) -> bool {
        if raw_can_id & 0x6000_0000 != 0 {
            return false;
        }
        let id = match raw_can_id & 0x1FFF_FFFF {
            // The IONIQ 6 sends the same bytes under a 29-bit ID
            0x0240_9002 => 0x092,
            0x0942_5502 => 0x257,
            0x0942_5A03 => 0x25D,
            // 0x410 (ICU_BS2SoC, 12 V aux battery SoC %) uses its 11-bit ID on both IONIQ 5 and IONIQ 6 (3DHigh)
            0x410 => 0x410,
            // 11-bit frames, only checked on the IONIQ 5
            id if tel.is_ioniq5 => id,
            _ => return false,
        };
        let before = (tel.aux_w, tel.battery_heater_w, tel.hvac_on, tel.aux_battery_soc_pct);
        match id {
            // 12 V auxiliary battery SoC % (`AppHomeScreen::onCAN_data_received3DHigh` `0x410` -> `slotICU_BS2SoC`)
            0x410 if data.len() >= 3 && (1..=100).contains(&data[2]) => {
                tel.aux_battery_soc_pct = Some(data[2]);
                return before != (tel.aux_w, tel.battery_heater_w, tel.hvac_on, tel.aux_battery_soc_pct);
            }
            // whole climate system (compressor, PTC, blower), 20 W steps
            0x092 if data.len() >= 8 => {
                let w = (u32::from(data[4] >> 4) | u32::from(data[5] & 0x3F) << 4) * 20;
                if w <= 10_000 {
                    self.climate = Some((w, now));
                    // 0x380..0x384 only come on a change, so the state can be unknown for a whole drive.
                    if w >= 150 && tel.hvac_on.is_none() {
                        tel.hvac_on = Some(true);
                    }
                }
            }
            // 12 V DC/DC converter
            0x257 if data.len() >= 8 && data[3] != 0xFF => {
                self.dcdc = Some((u32::from(data[3]) * 10, now));
            }
            // battery heater: only sent while it runs, then once with 0
            0x25D if data.len() >= 8 && data[2] <= 100 => {
                tel.battery_heater_w = u32::from(data[2]) * 100;
            }
            _ => {}
        }
        let fresh = |v: Option<(u32, Instant)>| v.filter(|(_, at)| now.duration_since(*at) < Self::STALE);
        match (fresh(self.climate), fresh(self.dcdc)) {
            (Some((climate, _)), Some((dcdc, _))) => {
                let w = f64::from(climate + dcdc);
                let mean = match self.mean {
                    None => w,
                    Some((_, at)) if now.duration_since(at) < Duration::from_secs(1) => {
                        return before != (tel.aux_w, tel.battery_heater_w, tel.hvac_on, tel.aux_battery_soc_pct);
                    }
                    Some((mean, at)) => {
                        let dt = now.duration_since(at).as_secs_f64();
                        mean + (w - mean) * (1.0 - (-dt / Self::SMOOTH_S).exp())
                    }
                };
                self.mean = Some((mean, now));
                if tel.aux_w.is_none_or(|sent| (mean - f64::from(sent)).abs() >= Self::STEP_W) {
                    tel.aux_w = Some((mean / 100.0).round() as u32 * 100);
                }
            }
            // One of the two alone would be too low: back to the curve.
            _ => {
                self.mean = None;
                tel.aux_w = None;
            }
        }
        before != (tel.aux_w, tel.battery_heater_w, tel.hvac_on, tel.aux_battery_soc_pct)
    }
}

impl EvTelemetry {
    pub fn is_charging(&self) -> bool {
        self.charging.unwrap_or(false) || self.dc_charging || self.ac_charging
    }

    /// The BMS says the car does not charge. It decides; the other frames only tell AC from DC. They start up to
    /// 3 s before it and stop 0.5 s after it, so without this the state flips with every frame.
    fn bms_idle(&self) -> bool {
        self.has_bms_200ms && self.charging == Some(false)
    }

    pub fn effective_capacity_wh(&self, profile: &EvProfile) -> u32 {
        if profile.auto_capacity {
            self.stable_capacity_wh
                .or_else(|| self.learned_capacity_wh.map(|w| ((w + 250) / 500) * 500))
                .unwrap_or(profile.battery_wh)
        } else {
            profile.capacity_at_soh(self.soh_pct)
        }
    }

    pub fn effective_energy_wh(&self, profile: &EvProfile, e3: u32, _is_fixed_soc: bool) -> u32 {
        let cap_wh = self.effective_capacity_wh(profile);
        (cap_wh as u64 * e3 as u64 / 100_000) as u32
    }

    fn refresh_learned_capacity(&mut self) {
        if let (Some(wh), Some(soc)) = (self.bms_energy_wh, self.soc_pct)
            && (25.0..=100.0).contains(&soc)
        {
            // Once seeded, only re-sample when `0x2FC` Display SoC steps to a new `0.5%` boundary:
            // continuous `2 Wh` `0x25C` drain within a stationary `0.5%` SoC plateau creates a ~600 Wh
            // downward sawtooth that made `batteryMaxWh` chatter between 69,500 and 70,000 Wh (#57).
            if self.learned_capacity_wh.is_some() && self.last_capacity_soc == Some(soc) {
                return;
            }
            let est = ((f64::from(wh) * 100.0) / soc).round() as u32;
            if (32_000..=92_000).contains(&est) {
                let next = match self.learned_capacity_wh {
                    Some(prev) => ((u64::from(prev) * 7 + u64::from(est) + 4) / 8) as u32,
                    None => est,
                };
                self.learned_capacity_wh = Some(next);
                self.last_capacity_soc = Some(soc);
                let quant = ((next + 250) / 500) * 500;
                self.stable_capacity_wh = Some(match self.stable_capacity_wh {
                    Some(cur) if next.abs_diff(cur) < 750 => cur,
                    _ => quant,
                });
            }
        }
    }

    /// Drop the temperatures, the climate state and the auxiliary power once the whole bus has gone quiet
    /// (`BUS_QUIET`). Returns whether anything was known. SoC and energy stay: they hold while parked.
    fn forget_live_climate(&mut self) -> bool {
        let known = self.outside_temp_c.is_some()
            || self.battery_temp_c.is_some()
            || self.battery_temp_max_c.is_some()
            || self.aux_battery_v.is_some()
            || self.aux_battery_soc_pct.is_some()
            || self.hvac_on.is_some()
            || self.aux_w.is_some()
            || self.battery_heater_w > 0;
        self.outside_temp_c = None;
        self.outside_from_31c = false;
        self.battery_temp_c = None;
        self.battery_temp_max_c = None;
        self.aux_battery_v = None;
        self.aux_v_from_ldc = false;
        self.aux_battery_soc_pct = None;
        self.hvac_on = None;
        self.hvac_run_field = None;
        self.hvac_blower = None;
        self.hvac_temp_shown = None;
        self.aux_w = None;
        self.battery_heater_w = 0;
        BATTERY_NOW.lock().unwrap_or_else(|e| e.into_inner()).1 = None;
        known
    }

    /// Battery temperature from a frame byte. The can0 copy of a frame has 0 for what it leaves out, so a 0
    /// only counts after a temperature near 0.
    fn battery_temp(&self, raw: u8) -> Option<f32> {
        let tc = raw as i8;
        ((-40..=85).contains(&tc) && (tc != 0 || self.battery_temp_c.is_some_and(|c| c.abs() <= 2.0)))
            .then(|| f32::from(tc))
    }

    fn refresh_hvac(&mut self) {
        if self.hvac_blower.is_some_and(|b| b > 0) {
            self.hvac_on = Some(true);
            return;
        }
        match self.hvac_run_field {
            Some(1) => self.hvac_on = Some(true),
            Some(2) => self.hvac_on = Some(false),
            _ => {
                if let Some(shown) = self.hvac_temp_shown {
                    self.hvac_on = Some(shown);
                }
            }
        }
    }

    #[allow(dead_code)]
    pub fn apply_can_frame(
        &mut self,
        is_2d: bool,
        imperial_dte: bool,
        raw_can_id: u32,
        data: &[u8],
    ) -> bool {
        self.apply_can_frame_with_fallback(is_2d, false, imperial_dte, raw_can_id, data)
    }

    pub fn apply_can_frame_with_fallback(
        &mut self,
        is_2d: bool,
        allow_2d_fallback: bool,
        imperial_dte: bool,
        raw_can_id: u32,
        data: &[u8],
    ) -> bool {
        // Reject ONLY RTR (0x4000_0000) and ERR (0x2000_0000); physical Gen5W_L micom SPI
        // can0 delivers both 29-bit CAN-FD sub-frame IDs (e.g. 0x8BC2_FA02) and 11-bit IDs
        // with CAN_EFF_FLAG (0x8000_0000) set.
        if raw_can_id & 0x6000_0000 != 0 {
            return false;
        }
        let id = raw_can_id & 0x1FFF_FFFF;
        let before = self.clone();

        // Normalize 29-bit CAN-FD sub-frame IDs (used on all CAN_TYPE=4 vehicles, including
        // IONIQ 5/6, EV6, and Inster) to their canonical 3Gen 11-bit payload handlers.
        let is_canfd_29 = matches!(
            id,
            0x0BC2_FA02
                | 0x0942_5502
                | 0x0C83_2001
                | 0x0EC3_B501
                | 0x0EC3_B502
                | 0x0AC2_B502
                | 0x0882_2501
                | 0x0AC2_B501
                | 0x0C83_2501
                | 0x0942_5A02
                | 0x0E03_8001
                | 0x0E03_8301
                | 0x0E03_8401
        );
        // Climate HVAC run-state frames (shared across 29-bit CAN-FD and 11-bit CAN)
        match id {
            0x380 | 0x0E03_8001 if data.len() >= 8 => {
                self.hvac_temp_shown = Some(data[3] != 0 && data[3] != 0xFF);
                self.refresh_hvac();
            }
            0x383 | 0x0E03_8301 if data.len() >= 8 => {
                let r = data[4] & 0x03;
                if matches!(r, 1 | 2) {
                    self.hvac_run_field = Some(r);
                    self.refresh_hvac();
                }
            }
            0x384 | 0x0E03_8401 if data.len() >= 8 => {
                self.hvac_blower = Some(data[3] & 0x0F);
                self.refresh_hvac();
            }
            _ => {}
        }
        if is_canfd_29 || !is_2d {
            match id {
                0x2FC | 0x0BC2_FA02 if data.len() >= 8 => {
                    if (1..=200).contains(&data[7])
                        || (data[7] == 0 && self.soc_pct.is_some_and(|s| s <= 1.0))
                    {
                        self.soc_pct = Some(data[7] as f64 * 0.5);
                        self.has_disp_soc = true;
                        if data[7] > 0 {
                            self.battery_temp_c = self.battery_temp(data[2]).or(self.battery_temp_c);
                            // The can0 copy leaves out d3, and the checksum in d0-1 with it
                            let max = data[3] as i8;
                            if id == 0x0BC2_FA02 && data[..2] != [0, 0] && (-40..=85).contains(&max) {
                                self.battery_temp_max_c = Some(f32::from(max));
                            }
                            if id == 0x0BC2_FA02 && !self.aux_v_from_ldc && (60..=160).contains(&data[6]) {
                                self.aux_battery_v = Some(f64::from(data[6]) / 10.0);
                            }
                        }
                        self.refresh_learned_capacity();
                    }
                }
                // IONIQ 6, every 2 s on can1: d0 = lowest battery temperature. There from the start, where
                // 0x0BC2_FA02 waits for the charge to change. It moves back and forth by 1 C, so only take steps
                // of 2 C. d6-7 are 0 in the can0 copy.
                0x0541_5002 if data.len() >= 8 && data[6..8] != [0, 0] => {
                    if let Some(c) = self.battery_temp(data[0])
                        && self.battery_temp_c.is_none_or(|old| (c - old).abs() >= 2.0)
                    {
                        self.battery_temp_c = Some(c);
                    }
                }
                // 0x257 of the IONIQ 6, about once a second: 0.1 V steps, 0 in the can0 copy. 0x0BC2_FA02 byte 6
                // has the 12 V battery itself (0.6 V lower), but only comes when the charge changes.
                0x0942_5502 if data.len() >= 8 => {
                    if (60..=160).contains(&data[1]) {
                        self.aux_battery_v = Some(f64::from(data[1]) / 10.0);
                        self.aux_v_from_ldc = true;
                    }
                }
                0x0C83_2001 if data.len() >= 8 => {
                    if (1..=200).contains(&data[7]) {
                        if !self.has_disp_soc {
                            self.soc_pct = Some(data[7] as f64 * 0.5);
                        }
                        // AC charging can leave data[4] at 0 for the whole session; data[6] is 1 in every capture of it
                        let bms_chg = (data[4] & 0x04) != 0 || (data[6] & 0x01) != 0;
                        self.has_bms_200ms = true;
                        self.charging = Some(bms_chg);
                        if !bms_chg {
                            self.has_obc_status = false; // AC or DC: asked again for the next charge
                            self.ac_charging = false;
                            self.dc_charging = false;
                        }
                    }
                }
                0x0EC3_B501 if data.len() >= 4 && !self.bms_idle() => {
                    let obc_ac = (data[3] & 0x20) != 0;
                    self.has_obc_status = true;
                    self.ac_charging = obc_ac;
                    if obc_ac {
                        self.charging = Some(true);
                    }
                }
                0x0EC3_B502 if data.len() >= 4 && !self.bms_idle() => {
                    if (1..=0xFD).contains(&data[3]) {
                        self.ac_charging = true;
                        self.charging = Some(true);
                    } else if data[3] == 0 && !self.has_obc_status {
                        self.ac_charging = false;
                    }
                }
                0x2B7 | 0x0AC2_B502 if data.len() >= 2 => {
                    let raw = u16::from_le_bytes([data[0], data[1] & 0x07]);
                    if (1..=2046).contains(&raw) {
                        let imp = imperial_dte || self.clu_imperial == Some(true);
                        let km = if imp {
                            ((raw as u32 * 1609 + 500) / 1000) as u16
                        } else {
                            raw
                        };
                        self.range_km = Some(km);
                        self.has_vcu_dte = true;
                    }
                }
                0x226 | 0x0882_2501 if data.len() >= 4 => {
                    if !self.outside_from_31c
                        && data[3] <= 140
                        && (data[3] != 0 || self.outside_temp_c.is_some())
                    {
                        self.outside_temp_c = Some((i32::from(data[3]) - 40) as f32);
                    }
                    if data.len() >= 6 {
                        let unit = (data[5] >> 4) & 0x03;
                        if unit == 1 {
                            self.clu_imperial = Some(false);
                        } else if unit == 2 {
                            self.clu_imperial = Some(true);
                        }
                        let clu_dte = u16::from_le_bytes([data[4], data[5] & 0x03]);
                        if !self.has_vcu_dte && (1..=1022).contains(&clu_dte) {
                            let imp = imperial_dte || self.clu_imperial == Some(true);
                            let km = if imp {
                                ((clu_dte as u32 * 1609 + 500) / 1000) as u16
                            } else {
                                clu_dte
                            };
                            self.range_km = Some(km);
                        }
                    }
                }
                // IONIQ 5 and 6 (29-bit ID): d0 / 2 - 41 C. Finer than 0x226 and there within seconds of the
                // start, where 0x226 can take minutes. Other models: not checked, so they keep 0x226.
                0x31C | 0x0C43_1A02 if (self.is_ioniq5 || id == 0x0C43_1A02) && data.len() >= 8 => {
                    if (2..=202).contains(&data[0]) {
                        self.outside_temp_c = Some(f32::from(data[0]) * 0.5 - 41.0);
                        self.outside_from_31c = true;
                    }
                }
                // BMS_26_500MS_2, `xEV_Bms_GDS_SOH` in the head unit software. d0-1 / d2-3 = highest /
                // lowest cell voltage in mV, d7 = SoH in % (94 with 94.5 % over OBD). The voltages
                // tell a real frame from one the BMS has not filled yet.
                0x057 | 0x0140_5502 if self.is_ioniq5 && data.len() >= 8 => {
                    let high_mv = u16::from_le_bytes([data[0], data[1]]);
                    let low_mv = u16::from_le_bytes([data[2], data[3]]);
                    if low_mv >= 2_000 && high_mv <= 4_500 && low_mv <= high_mv && SOH_PCT.contains(&data[7]) {
                        self.soh_pct = Some(data[7]);
                    }
                }
                0x2B6 | 0x0AC2_B501 if data.len() >= 5 => {
                    let v = (data[4] >> 2) & 0x07;
                    if v != 7 {
                        self.low_soc_warn = Some(v != 0);
                    }
                }
                0x326 | 0x0C83_2501 if data.len() >= 5 => {
                    let chg = data[4] & 0x03;
                    if chg == 1 {
                        self.charging = Some(true);
                    } else if chg == 0 && !self.has_bms_200ms {
                        self.charging = Some(false);
                    }
                    let ac = (data[3] >> 2) & 0x03;
                    if ac == 1 && !self.bms_idle() {
                        self.ac_charging = true;
                    } else if ac == 0 && !self.has_obc_status {
                        self.ac_charging = false;
                    }
                }
                0x25C | 0x0942_5A02 if !data.is_empty() => {
                    let dc = (data[0] >> 4) & 0x03;
                    if dc <= 1 {
                        // On 29-bit CAN-FD IONIQ 6, 0x0942_5A02 (0x25A chunk 2) can carry bits 5:4 == 1
                        // while unplugged; 0x0C83_2001 (BMS_01_200MS) is authoritative for active charging.
                        if id == 0x25C || !self.bms_idle() {
                            self.dc_charging = dc == 1;
                        }
                    }
                    if id == 0x25C && data.len() >= 6 {
                        let units = u16::from_le_bytes([data[4], data[5]]);
                        if units != 0 && units != 0xFFFF {
                            self.bms_energy_wh = Some(u32::from(units) * 2);
                            self.refresh_learned_capacity();
                        }
                    }
                }
                _ => {}
            }
        }
        if is_2d || (allow_2d_fallback && !is_canfd_29) {
            match id {
                0x55D if data.len() >= 7 => {
                    if (1..=200).contains(&data[6])
                        || (data[6] == 0 && self.soc_pct.is_some_and(|s| s <= 1.0))
                    {
                        self.soc_pct = Some(data[6] as f64 * 0.5);
                    }
                }
                0x56A if data.len() >= 8 => {
                    let raw = (((data[6] & 0x03) as u16) << 8) | (data[7] as u16);
                    if (1..=1022).contains(&raw) {
                        self.range_km = Some(raw);
                    }
                    self.dc_charging = ((data[5] >> 6) & 1) == 1;
                }
                0x5AE if data.len() >= 2 => {
                    self.charging = Some(((data[1] >> 5) & 1) == 1);
                }
                _ => {}
            }
        }

        *self != before
    }
}

pub fn status_value(
    profile: &EvProfile,
    tel: &EvTelemetry,
    fixed_soc: Option<f64>,
    fixed_range: Option<u16>,
) -> serde_json::Value {
    let cap_wh = tel.effective_capacity_wh(profile);
    let mut map = serde_json::Map::new();
    map.insert("batteryMinWh".into(), serde_json::json!(0));
    map.insert("batteryMaxWh".into(), serde_json::json!(cap_wh));
    if let Some(c) = tel.outside_temp_c.filter(|c| (-40.0..=60.0).contains(c)) {
        map.insert("outsideTemperature".into(), serde_json::json!(c.round() as i64));
    }

    // Hyundai/Kia instrument clusters and EV screens truncate 0.5% BMS Display SoC half-steps
    // (`72.5% -> 72%`), whereas iOS rounds half-up (`72.5% -> 73%`), which could make Apple Maps
    // display a starting/arrival SoC 1% higher than the speedometer. Floor live CAN SoC to the
    // cluster's displayed integer percent while keeping explicit `fixed_soc` overrides exact.
    let soc = fixed_soc
        .or_else(|| tel.soc_pct.map(f64::floor))
        .filter(|p| (0.0..=100.0).contains(p));
    if let Some(soc) = soc {
        let e3 = (soc * 1000.0).round() as u32;
        let wh = tel.effective_energy_wh(profile, e3, fixed_soc.is_some());
        let range = fixed_range
            .or(tel.range_km)
            .unwrap_or((wh / profile.wh_per_km.max(1)) as u16);
        let warn = tel.low_soc_warn.unwrap_or(e3 <= 20_000);
        map.insert("batteryWh".into(), serde_json::json!(wh));
        map.insert("batteryPercentE3".into(), serde_json::json!(e3));
        map.insert("range".into(), serde_json::json!(range));
        map.insert("rangeWarning".into(), serde_json::json!(warn));
        if e3 > 0 {
            let full = if e3 >= 10_000 {
                (range as u64 * 100_000 / e3 as u64).min(1999) as u16
            } else {
                (profile.battery_wh / profile.wh_per_km.max(1)).min(1999) as u16
            };
            let full = if range <= 1999 { full.max(range) } else { full };
            map.insert("rangeMaxElectric".into(), serde_json::json!(full));
        }
        if tel.charging.is_some() || tel.dc_charging || tel.ac_charging {
            let is_chg = tel.is_charging();
            let is_dc = tel.dc_charging
                || (tel.charging == Some(true) && tel.has_obc_status && !tel.ac_charging);
            let conn: u64 = if !is_chg {
                255
            } else if is_dc {
                profile.dc_connector as u64
            } else {
                profile.ac_connector as u64
            };
            map.insert("charging".into(), serde_json::json!(is_chg));
            map.insert("activeConnector".into(), serde_json::json!(conn));
        }
    }

    serde_json::Value::Object(map)
}

/// the status for LIVI's `Vehicle::push_status`: battery size always, charge and range with a charge
#[allow(dead_code)]
pub fn status(soc: Option<f64>, range_km: Option<u16>) -> String {
    let mut s = format!(r#"{{"batteryMinWh":0,"batteryMaxWh":{BATTERY_WH}"#);
    if let Some(soc) = soc.filter(|p| (0.0..=100.0).contains(p)) {
        let e3 = (soc * 1000.0).round() as u32;
        let wh = (BATTERY_WH as u64 * e3 as u64 / 100_000) as u32;
        let range = range_km.unwrap_or((wh / WH_PER_KM) as u16);
        s += &format!(
            r#","batteryWh":{wh},"batteryPercentE3":{e3},"range":{range},"rangeWarning":{}"#,
            e3 <= 20_000
        );
        if e3 > 0 {
            let full = (range as u64 * 100_000 / e3 as u64).min(1999);
            s += &format!(r#","rangeMaxElectric":{full}"#);
        }
    }
    s + "}"
}

/// the charge the DLT keeper or SocketCAN listener last saw on the bus ("55.5"), if the file holds one
pub fn read_soc(path: &str) -> Option<f64> {
    std::fs::read_to_string(path)
        .ok()?
        .trim()
        .parse()
        .ok()
        .filter(|p| (0.0..=100.0).contains(p))
}

/// The last SoH lies next to `ev_soc_file`, so a start does not have to wait for the first frame.
fn soh_file(soc_file: &str) -> Option<String> {
    let p = std::path::Path::new(soc_file);
    p.file_name()?;
    Some(p.with_file_name("ev-soh").to_str()?.to_string())
}

pub fn read_soh(profile: &EvProfile, soc_file: &str) -> Option<u8> {
    profile.nominal_wh?;
    let soh = read_soc(&soh_file(soc_file)?)? as u8;
    SOH_PCT.contains(&soh).then_some(soh)
}

pub fn parse_raw_can_packet(pkt: &[u8]) -> Option<(u32, &[u8])> {
    if pkt.len() < 16 {
        return None;
    }
    let can_id = u32::from_ne_bytes([pkt[0], pkt[1], pkt[2], pkt[3]]);
    let len = pkt[4] as usize;
    if len > 64 || 8 + len > pkt.len() {
        return None;
    }
    Some((can_id, &pkt[8..8 + len]))
}

const FOLLOW_EVERY: Duration = Duration::from_secs(5);
/// No frame at all for this long = the car is asleep and its last temperatures / climate state no
/// longer count. This is about the bus, not about one value: the car sends 0x226, 0x31C and
/// 0x380..0x384 only when they change (0x226 was quiet for 14 min on a drive), so a timeout per value
/// would throw away good ones. The longest gap over all the ids below was 25 s with the car awake.
#[cfg(target_os = "linux")]
const BUS_QUIET: Duration = Duration::from_secs(120);

/// passes every change of the charge in `path` on to the phone's status updates
#[allow(dead_code)]
pub async fn follow(vehicle: Arc<Vehicle>, path: String, mut last: Option<f64>) {
    loop {
        tokio::time::sleep(FOLLOW_EVERY).await;
        let soc = read_soc(&path);
        if soc.is_some() && soc != last {
            let st = status(soc, None);
            log!("ev: charge {} % from the car -> status {st}", soc.unwrap_or_default());
            vehicle.push_status(&serde_json::from_str(&st).expect("ev status json"));
            last = soc;
        }
    }
}

#[cfg(target_os = "linux")]
fn write_soc_atomic(path: &str, soc: f64) {
    let tmp = format!("{path}.new");
    if std::fs::write(&tmp, format!("{soc:.1}\n")).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

#[cfg(target_os = "linux")]
struct CanSocket(std::os::fd::OwnedFd);

#[cfg(target_os = "linux")]
impl std::os::fd::AsFd for CanSocket {
    fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        self.0.as_fd()
    }
}

#[cfg(target_os = "linux")]
impl std::os::fd::AsRawFd for CanSocket {
    fn as_raw_fd(&self) -> std::os::fd::RawFd {
        self.0.as_raw_fd()
    }
}

#[cfg(target_os = "linux")]
#[repr(C)]
struct CanFilter {
    can_id: u32,
    can_mask: u32,
}

#[cfg(target_os = "linux")]
#[repr(C)]
struct SockAddrCan {
    can_family: u16,
    can_ifindex: libc::c_int,
    rx_id: u32,
    tx_id: u32,
}

fn can_filter_ids(is_2d: bool, hud_prof: crate::hud::Profile) -> Vec<u32> {
    let mut ids: Vec<u32> = vec![
        0x0BC2_FA02,
        0x0C83_2001,
        0x0EC3_B501,
        0x0EC3_B502,
        0x0AC2_B502,
        0x0882_2501,
        0x0AC2_B501,
        0x0C83_2501,
        0x0942_5A02,
        0x0942_5502,
        0x0E03_8001,
        0x0E03_8301,
        0x0E03_8401,
        0x380,
        0x383,
        0x384,
    ];
    if is_2d || matches!(hud_prof, crate::hud::Profile::Unknown) {
        ids.extend_from_slice(&[0x55D, 0x56A, 0x5AE]);
    }
    if !is_2d {
        ids.extend_from_slice(&[0x2FC, 0x2B7, 0x226, 0x2B6, 0x326, 0x25C, 0x31C, 0x092, 0x257, 0x25D, 0x057, 0x410, 0x0140_5502]);
        ids.extend_from_slice(&[0x0240_9002, 0x0942_5A03, 0x0C43_1A02, 0x0541_5002]);
    }
    ids
}

fn compute_push_deadline(
    dirty: bool,
    first_fix_deadline: Option<tokio::time::Instant>,
    last_push: Option<tokio::time::Instant>,
    dirty_since: Option<tokio::time::Instant>,
    now: tokio::time::Instant,
) -> Option<tokio::time::Instant> {
    if !dirty {
        return None;
    }
    if let Some(ff) = first_fix_deadline {
        return Some(ff);
    }
    let base = last_push.or(dirty_since).unwrap_or(now);
    Some(base + FOLLOW_EVERY)
}

#[cfg(target_os = "linux")]
fn open_can_socket(iface: &str, is_2d: bool, hud_prof: crate::hud::Profile) -> Result<CanSocket, String> {
    const AF_CAN: libc::c_int = 29;
    const CAN_RAW: libc::c_int = 1;
    const SOL_CAN_RAW: libc::c_int = 101;
    const CAN_RAW_FILTER: libc::c_int = 1;
    const CAN_RAW_FD_FRAMES: libc::c_int = 5;

    let ifindex = if iface.eq_ignore_ascii_case("any") || iface.eq_ignore_ascii_case("all") {
        0
    } else {
        let c_iface = std::ffi::CString::new(iface).map_err(|_| "invalid iface name".to_string())?;
        let idx = unsafe { libc::if_nametoindex(c_iface.as_ptr()) };
        if idx == 0 {
            return Err(format!("if_nametoindex({iface}) failed: {}", std::io::Error::last_os_error()));
        }
        idx
    };

    let fd = unsafe {
        libc::socket(AF_CAN, libc::SOCK_RAW | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC, CAN_RAW)
    };
    if fd < 0 {
        return Err(format!("socket(AF_CAN) failed: {}", std::io::Error::last_os_error()));
    }
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    let sock = CanSocket(unsafe { OwnedFd::from_raw_fd(fd) });

    let enable_fd: libc::c_int = 1;
    unsafe {
        let _ = libc::setsockopt(
            sock.as_raw_fd(),
            SOL_CAN_RAW,
            CAN_RAW_FD_FRAMES,
            (&enable_fd as *const libc::c_int).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        );
    }

    let ids = can_filter_ids(is_2d, hud_prof);
    // Exact OEM AppHomeScreen::Initialize_raw_socket filter masks:
    // 0x1FFF_FFFF for 29-bit CAN-FD sub-frame IDs, 0x0000_07FF for 11-bit IDs.
    let filters: Vec<CanFilter> = ids
        .iter()
        .map(|&id| CanFilter {
            can_id: id,
            can_mask: if id >= 0x10000 { 0x1FFF_FFFF } else { 0x0000_07FF },
        })
        .collect();
    let rc = unsafe {
        libc::setsockopt(
            sock.as_raw_fd(),
            SOL_CAN_RAW,
            CAN_RAW_FILTER,
            filters.as_ptr().cast(),
            (filters.len() * std::mem::size_of::<CanFilter>()) as libc::socklen_t,
        )
    };
    if rc < 0 {
        return Err(format!("setsockopt(CAN_RAW_FILTER) failed: {}", std::io::Error::last_os_error()));
    }

    let addr = SockAddrCan {
        can_family: AF_CAN as u16,
        can_ifindex: ifindex as libc::c_int,
        rx_id: 0,
        tx_id: 0,
    };
    let rc = unsafe {
        libc::bind(
            sock.as_raw_fd(),
            (&addr as *const SockAddrCan).cast(),
            std::mem::size_of::<SockAddrCan>() as libc::socklen_t,
        )
    };
    if rc < 0 {
        return Err(format!("bind({iface}) failed: {}", std::io::Error::last_os_error()));
    }
    Ok(sock)
}

#[cfg(target_os = "linux")]
async fn request_greencar_initial() {
    let Ok(Ok(conn)) =
        tokio::time::timeout(Duration::from_millis(1000), zbus::Connection::system()).await
    else {
        return;
    };
    let req: &[u8] = &[1u8];
    if let Ok(Ok(_)) = tokio::time::timeout(
        Duration::from_millis(1000),
        conn.call_method(
            Some("com.lge.car.micom"),
            "/Can",
            Some("com.lge.car.micom.can"),
            "SetGreenCarInitialRequest",
            &(req,),
        ),
    )
    .await
    {
        log!("ev: requested initial EV snapshot from micom");
    }
}

#[cfg(target_os = "linux")]
pub async fn follow_live(
    vehicle: Arc<Vehicle>,
    models: EvModels,
    profile: EvProfile,
    can_iface: String,
    soc_file: String,
    fixed_soc: Option<f64>,
    fixed_range: Option<u16>,
) {
    use std::os::fd::AsRawFd;
    use tokio::io::unix::AsyncFd;
    use tokio::time::Instant;

    let can_enabled = {
        let s = can_iface.trim();
        !s.is_empty() && !s.eq_ignore_ascii_case("none") && !s.eq_ignore_ascii_case("off")
    };

    let mut tel = EvTelemetry {
        is_ioniq5: profile.is_ioniq5,
        soh_pct: read_soh(&profile, &soc_file),
        ..Default::default()
    };
    let mut last_soh = tel.soh_pct;
    let mut aux = AuxPower::default();
    let mut heater_seen = false;
    // Outlives a reopened socket, so a dead interface counts as quiet too.
    let mut last_frame: Option<Instant> = None;
    let mut last_file_soc = read_soc(TMP_SOC_FILE).or_else(|| read_soc(&soc_file));
    let mut last_persisted_soc: Option<f64> = read_soc(&soc_file);
    let mut logged_open_err = false;

    loop {
        if can_enabled {
            match open_can_socket(can_iface.trim(), profile.is_2d, profile.hud_prof) {
                Ok(sock) => {
                    logged_open_err = false;
                    log!(
                        "ev: live SocketCAN listening on {} (profile={})",
                        can_iface.trim(),
                        profile.hud_prof.name()
                    );
                    match unsafe { AsyncFd::register(sock) } {
                        Ok(async_fd) => {
                            tokio::spawn(request_greencar_initial());
                            let mut dirty = false;
                            let mut dirty_since: Option<Instant> = None;
                            let mut last_push: Option<Instant> = None;
                            let mut first_fix_deadline: Option<Instant> = None;
                            let mut disk_fallback_deadline: Option<Instant> =
                                (fixed_soc.is_none() && tel.soc_pct.is_none() && last_persisted_soc.is_some())
                                    .then(|| Instant::now() + Duration::from_secs(3));
                            let mut had_soc = tel.soc_pct.is_some();
                            let mut last_logged_soc: Option<f64> = None;
                            let mut last_logged_chg: Option<bool> = None;
                            let mut buf = [0u8; 72];
                            let allow_2d_fallback = matches!(profile.hud_prof, crate::hud::Profile::Unknown);

                            loop {
                                let push_deadline = compute_push_deadline(
                                    dirty,
                                    first_fix_deadline,
                                    last_push,
                                    dirty_since,
                                    Instant::now(),
                                );

                                let quiet_deadline = last_frame.map(|t| t + BUS_QUIET);

                                let mut do_push = false;
                                let mut sock_closed = false;

                                tokio::select! {
                                    ready = async_fd.readable() => {
                                        match ready {
                                            Ok(mut guard) => {
                                                let mut urgent = false;
                                                loop {
                                                    let n = unsafe {
                                                        libc::read(
                                                            async_fd.get_ref().as_raw_fd(),
                                                            buf.as_mut_ptr().cast(),
                                                            buf.len(),
                                                        )
                                                    };
                                                    if n < 0 {
                                                        let err = std::io::Error::last_os_error();
                                                        if err.kind() == std::io::ErrorKind::WouldBlock {
                                                            guard.clear_ready();
                                                            break;
                                                        }
                                                        log!("ev: can {} read error: {err}", can_iface.trim());
                                                        sock_closed = true;
                                                        break;
                                                    }
                                                    if n == 0 {
                                                        sock_closed = true;
                                                        break;
                                                    }
                                                    if let Some((can_id, data)) = parse_raw_can_packet(&buf[..n as usize]) {
                                                        last_frame = Some(Instant::now());
                                                        let prev_chg = tel.is_charging();
                                                        let prev_dc = tel.dc_charging;
                                                        let prev_ac = tel.ac_charging;
                                                        let prev_warn = tel.low_soc_warn;
                                                        let aux_changed = aux.apply_can_frame(&mut tel, can_id, data, std::time::Instant::now());
                                                        if tel.apply_can_frame_with_fallback(
                                                            profile.is_2d,
                                                            allow_2d_fallback,
                                                            profile.imperial_dte,
                                                            can_id,
                                                            data,
                                                        ) || aux_changed
                                                        {
                                                            set_cluster_imperial(tel.clu_imperial);
                                                            dirty = true;
                                                            dirty_since.get_or_insert_with(Instant::now);
                                                            if let Some(soh) = tel.soh_pct.filter(|_| tel.soh_pct != last_soh) {
                                                                last_soh = tel.soh_pct;
                                                                log!("ev: can {} -> SoH {soh} %", can_iface.trim());
                                                                if profile.nominal_wh.is_some() {
                                                                    log!("ev: battery {} Wh at this SoH", tel.effective_capacity_wh(&profile));
                                                                    if let Some(p) = soh_file(&soc_file) {
                                                                        write_soc_atomic(&p, f64::from(soh));
                                                                    }
                                                                }
                                                            }
                                                            if !had_soc && tel.soc_pct.is_some() {
                                                                if tel.range_km.is_some() {
                                                                    urgent = true;
                                                                } else if first_fix_deadline.is_none() {
                                                                    first_fix_deadline = Some(Instant::now() + Duration::from_millis(200));
                                                                }
                                                            } else if had_soc
                                                                && (prev_chg != tel.is_charging()
                                                                    || prev_dc != tel.dc_charging
                                                                    || prev_ac != tel.ac_charging
                                                                    || prev_warn != tel.low_soc_warn)
                                                            {
                                                                urgent = true;
                                                            }
                                                        }
                                                    }
                                                }
                                                if urgent {
                                                    do_push = true;
                                                }
                                            }
                                            Err(e) => {
                                                log!("ev: can {} poll error: {e}", can_iface.trim());
                                                sock_closed = true;
                                            }
                                        }
                                    }
                                    _ = async {
                                        if let Some(dl) = push_deadline {
                                            tokio::time::sleep_until(dl).await;
                                        } else {
                                            std::future::pending::<()>().await;
                                        }
                                    } => {
                                        do_push = true;
                                    }
                                    _ = async {
                                        if let Some(dl) = disk_fallback_deadline {
                                            tokio::time::sleep_until(dl).await;
                                        } else {
                                            std::future::pending::<()>().await;
                                        }
                                    } => {
                                        disk_fallback_deadline = None;
                                        if !had_soc && tel.soc_pct.is_none() {
                                            if let Some(saved) = last_persisted_soc {
                                                tel.soc_pct = Some(saved);
                                                dirty = true;
                                                dirty_since.get_or_insert_with(Instant::now);
                                                do_push = true;
                                                log!("ev: no live CAN SoC after 3 s - seeding saved fallback {saved:.1}% from {soc_file}");
                                            }
                                        }
                                    }
                                    _ = async {
                                        if let Some(dl) = quiet_deadline {
                                            tokio::time::sleep_until(dl).await;
                                        } else {
                                            std::future::pending::<()>().await;
                                        }
                                    } => {
                                        last_frame = None;
                                        if tel.forget_live_climate() {
                                            log!("ev: can {} quiet - temperatures and climate state unknown again", can_iface.trim());
                                            dirty = true;
                                            dirty_since.get_or_insert_with(Instant::now);
                                            do_push = true;
                                        }
                                    }
                                }

                                if do_push && dirty {
                                    dirty = false;
                                    dirty_since = None;
                                    first_fix_deadline = None;
                                    if fixed_soc.or(tel.soc_pct).is_some() {
                                        models.set_aux_power_w(carplay_aux_power_w(&tel));
                                        let val = status_value(&profile, &tel, fixed_soc, fixed_range);
                                        vehicle.push_status(&val);
                                        write_aa_ev_snapshot(AA_EV_BIN_PATH, &profile, &tel, fixed_soc, fixed_range);
                                        last_push = Some(Instant::now());
                                        if tel.soc_pct.is_some() {
                                            had_soc = true;
                                            disk_fallback_deadline = None;
                                        }
                                        heater_seen |= tel.battery_heater_w > 0;
                                        for (file, value) in [
                                            (TMP_12V_FILE, tel.aux_battery_v),
                                            (TMP_12V_SOC_FILE, tel.aux_battery_soc_pct.map(f64::from)),
                                            (TMP_TEMP_MAX_FILE, tel.battery_temp_max_c.map(f64::from)),
                                            (TMP_HEATER_FILE, heater_seen.then(|| f64::from(tel.battery_heater_w))),
                                        ] {
                                            match value {
                                                Some(v) => write_soc_atomic(file, v),
                                                None => {
                                                    let _ = std::fs::remove_file(file);
                                                }
                                            }
                                        }
                                        if let Some(soc) = tel.soc_pct {
                                            write_soc_atomic(TMP_SOC_FILE, soc);
                                            let should_persist = match last_persisted_soc {
                                                None => true,
                                                Some(prev) => (soc - prev).abs() >= 5.0,
                                            };
                                            if should_persist && !soc_file.is_empty() {
                                                write_soc_atomic(&soc_file, soc);
                                                last_persisted_soc = Some(soc);
                                            }
                                        }
                                        let cur_chg = Some(tel.is_charging());
                                        let should_log = last_logged_soc.is_none()
                                            || cur_chg != last_logged_chg
                                            || match (tel.soc_pct, last_logged_soc) {
                                                (Some(s), Some(p)) => (s - p).abs() >= 0.5,
                                                _ => false,
                                            };
                                        if should_log {
                                            let clu_soc = tel.soc_pct.map(|s| s.floor() as u32);
                                            log!(
                                                "ev: can {} -> raw_soc={:?}% cluster_soc={:?}% range={:?}km chg={} (raw={:?} dc={} ac={})",
                                                can_iface.trim(),
                                                tel.soc_pct,
                                                clu_soc,
                                                tel.range_km,
                                                tel.is_charging(),
                                                tel.charging,
                                                tel.dc_charging,
                                                tel.ac_charging
                                            );
                                            last_logged_soc = tel.soc_pct;
                                            last_logged_chg = cur_chg;
                                        }
                                    }
                                }

                                if sock_closed {
                                    break;
                                }
                            }
                        }
                        Err(e) => {
                            log!("ev: AsyncFd({}) failed: {e}", can_iface.trim());
                        }
                    }
                }
                Err(e) => {
                    if !logged_open_err {
                        log!("ev: SocketCAN {} unavailable ({e}) - polling file fallback", can_iface.trim());
                        logged_open_err = true;
                    }
                }
            }
        }

        tokio::time::sleep(FOLLOW_EVERY).await;
        if last_frame.is_some_and(|t| t.elapsed() >= BUS_QUIET) {
            last_frame = None;
            if tel.forget_live_climate() {
                models.set_aux_power_w(carplay_aux_power_w(&tel));
                let _ = std::fs::remove_file(TMP_12V_FILE);
                let _ = std::fs::remove_file(TMP_TEMP_MAX_FILE);
                let _ = std::fs::remove_file(TMP_HEATER_FILE);
                heater_seen = false;
                if fixed_soc.or(tel.soc_pct).is_some() {
                    write_aa_ev_snapshot(AA_EV_BIN_PATH, &profile, &tel, fixed_soc, fixed_range);
                }
            }
        }
        if fixed_soc.is_none() {
            let soc = read_soc(TMP_SOC_FILE).or_else(|| read_soc(&soc_file));
            if soc.is_some() && soc != last_file_soc {
                tel.soc_pct = soc;
                models.set_aux_power_w(carplay_aux_power_w(&tel));
                let val = status_value(&profile, &tel, fixed_soc, fixed_range);
                log!("ev: charge {} % from file -> status {val}", soc.unwrap_or_default());
                vehicle.push_status(&val);
                write_aa_ev_snapshot(AA_EV_BIN_PATH, &profile, &tel, fixed_soc, fixed_range);
                last_file_soc = soc;
            }
        }
    }
}

#[cfg(not(target_os = "linux"))]
pub async fn follow_live(
    vehicle: Arc<Vehicle>,
    models: EvModels,
    profile: EvProfile,
    _can_iface: String,
    soc_file: String,
    fixed_soc: Option<f64>,
    fixed_range: Option<u16>,
) {
    let mut tel = EvTelemetry::default();
    let mut last = read_soc(TMP_SOC_FILE).or_else(|| read_soc(&soc_file));
    loop {
        tokio::time::sleep(FOLLOW_EVERY).await;
        if fixed_soc.is_none() {
            let soc = read_soc(TMP_SOC_FILE).or_else(|| read_soc(&soc_file));
            if soc.is_some() && soc != last {
                tel.soc_pct = soc;
                models.set_aux_power_w(carplay_aux_power_w(&tel));
                let val = status_value(&profile, &tel, fixed_soc, fixed_range);
                log!("ev: charge {} % from file -> status {val}", soc.unwrap_or_default());
                vehicle.push_status(&val);
                write_aa_ev_snapshot(AA_EV_BIN_PATH, &profile, &tel, fixed_soc, fixed_range);
                last = soc;
            }
        }
    }
}

/// Fix iap2-csm's `0x1D01` IdentificationInformation wire encoding for EV routing:
/// - In group `20` (`VehicleInformationComponent`), split packed multi-byte enum lists
///   (`2` = `engine_types`, `11` = `supported_charging_connectors`) into repeated 1-byte TLVs
///   so iOS does not reject `0x1D01` with `0x1D03` param `0x0014`.
/// - In group `21` (`VehicleStatusComponent`), enable `15` (`range_warning_electric`) whenever
///   `11` (`range_electric`) is present.
pub fn fix_identification(frame: Vec<u8>) -> Vec<u8> {
    if frame.len() < 6
        || frame[..2] != [0x40, 0x40]
        || u16::from_be_bytes([frame[4], frame[5]]) != IDENTIFICATION_INFO
    {
        return frame;
    }
    let top = split_params(&frame[6..]);
    let mut out = vec![0x40, 0x40, 0, 0, 0x1D, 0x01];
    for (id, val) in top {
        match id {
            20 => {
                let mut children: Vec<(u16, Vec<u8>)> = Vec::new();
                for (cid, cval) in split_params(val) {
                    if cid == 2 || cid == 11 {
                        for &b in cval {
                            children.push((cid, vec![b]));
                        }
                    } else {
                        children.push((cid, cval.to_vec()));
                    }
                }
                children.sort_by_key(|(cid, _)| *cid);
                let mut group = Vec::new();
                for (cid, cval) in children {
                    put_param(&mut group, cid, &cval);
                }
                put_param(&mut out, 20, &group);
            }
            21 => {
                let mut children: Vec<(u16, Vec<u8>)> = split_params(val)
                    .into_iter()
                    .map(|(cid, cval)| (cid, cval.to_vec()))
                    .collect();
                let has_11 = children.iter().any(|(cid, _)| *cid == 11);
                let has_15 = children.iter().any(|(cid, _)| *cid == 15);
                if has_11 && !has_15 {
                    children.push((15, Vec::new()));
                }
                children.sort_by_key(|(cid, _)| *cid);
                let mut group = Vec::new();
                for (cid, cval) in children {
                    put_param(&mut group, cid, &cval);
                }
                put_param(&mut out, 21, &group);
            }
            _ => put_param(&mut out, id, val),
        }
    }
    let len = out.len() as u16;
    out[2..4].copy_from_slice(&len.to_be_bytes());
    out
}

pub fn with_models_for(models: &EvModels, frame: Vec<u8>) -> Vec<u8> {
    if frame.len() < 6
        || frame[..2] != [0x40, 0x40]
        || u16::from_be_bytes([frame[4], frame[5]]) != STATUS_UPDATE
    {
        return frame;
    }
    let mut params: Vec<(u16, Vec<u8>)> = split_params(&frame[6..])
        .into_iter()
        .filter(|(id, _)| *id != CHARGING_MODEL && *id != CONSUMPTION_MODEL)
        .map(|(id, v)| (id, v.to_vec()))
        .collect();
    if !params.iter().any(|(id, _)| *id == 15) {
        if let Some((_, warn_bytes)) = params.iter().find(|(id, _)| *id == 6) {
            params.push((15, warn_bytes.clone()));
        }
    }
    let frame_max_wh = params.iter().find_map(|(id, v)| match (*id, v.as_slice()) {
        (23, [a, b, c, d]) => Some(u32::from_be_bytes([*a, *b, *c, *d])),
        _ => None,
    });
    params.push((CHARGING_MODEL, models.charging_bytes_for_max_wh(frame_max_wh)));
    params.push((CONSUMPTION_MODEL, models.consumption_bytes()));
    params.sort_by_key(|(id, _)| *id);

    let mut out = vec![0x40, 0x40, 0, 0, 0xA1, 0x01];
    for (id, val) in params {
        put_param(&mut out, id, &val);
    }
    let len = out.len() as u16;
    out[2..4].copy_from_slice(&len.to_be_bytes());
    out
}

/// Format outgoing `0xA101` (`VehicleStatusUpdate`) EV parameters for transparent diagnostic logging.
pub fn summarize_status_update(frame: &[u8]) -> String {
    if frame.len() < 6 {
        return "short".to_string();
    }
    let mut range_km: Option<u16> = None;
    let mut wh: Option<u32> = None;
    let mut max_wh: Option<u32> = None;
    let mut pct_e3: Option<u32> = None;
    let mut chg: Option<bool> = None;
    let mut conn: Option<u8> = None;
    for (id, val) in split_params(&frame[6..]) {
        match (id, val) {
            (3 | 11, [a, b]) => range_km = Some(u16::from_be_bytes([*a, *b])),
            (22, [a, b, c, d]) => wh = Some(u32::from_be_bytes([*a, *b, *c, *d])),
            (23, [a, b, c, d]) => max_wh = Some(u32::from_be_bytes([*a, *b, *c, *d])),
            (24, [a, b, c, d]) => pct_e3 = Some(u32::from_be_bytes([*a, *b, *c, *d])),
            (25, [b]) => chg = Some(*b != 0),
            (28, [b]) => conn = Some(*b),
            _ => {}
        }
    }
    format!(
        "pctE3={pct_e3:?} wh={wh:?}/{max_wh:?} range={range_km:?}km chg={chg:?} conn={conn:?}"
    )
}

/// a 0xA101 with the charging and consumption models appended; other frames unchanged
#[allow(dead_code)]
pub fn with_models(frame: Vec<u8>) -> Vec<u8> {
    with_models_for(&EvModels::default(), frame)
}

/// LIVI's control channel with `0x1D01` multi-plug fix, `0xA101` EV models, and a 10 s periodic
/// `0xA101` refresh while iOS is subscribed (`0xA100`..`0xA102`).
pub struct EvChannel<C> {
    inner: C,
    models: EvModels,
    heartbeat: Duration,
    subscribed: bool,
    last_status: Option<Vec<u8>>,
    last_status_at: Option<tokio::time::Instant>,
}

impl<C> EvChannel<C> {
    pub fn new(inner: C, models: EvModels) -> Self {
        Self {
            inner,
            models,
            heartbeat: STATUS_HEARTBEAT,
            subscribed: false,
            last_status: None,
            last_status_at: None,
        }
    }
}

impl<C: ControlChannel + Send> ControlChannel for EvChannel<C> {
    fn send(&mut self, frame: Vec<u8>) -> impl Future<Output = Result<(), ChannelError>> + Send {
        let frame = if frame.len() >= 6 && frame[..2] == [0x40, 0x40] {
            match u16::from_be_bytes([frame[4], frame[5]]) {
                IDENTIFICATION_INFO => {
                    let has_group_20 = split_params(&frame[6..]).iter().any(|(id, _)| *id == 20);
                    let fixed = fix_identification(frame);
                    if has_group_20 {
                        log!(
                            "ev: identification -> phone ({} bytes, multi-plug VehicleInformation fixed)",
                            fixed.len()
                        );
                    }
                    fixed
                }
                STATUS_UPDATE => {
                    let out = with_models_for(&self.models, frame);
                    let summary = summarize_status_update(&out);
                    self.last_status = Some(out.clone());
                    self.last_status_at = Some(tokio::time::Instant::now());
                    log!(
                        "ev: vehicle status -> phone ({} bytes, {summary})",
                        out.len()
                    );
                    out
                }
                _ => frame,
            }
        } else {
            frame
        };
        self.inner.send(frame)
    }

    fn recv(&mut self) -> impl Future<Output = Option<Vec<u8>>> + Send {
        async move {
            loop {
                let heartbeat_dl = if self.subscribed && self.last_status.is_some() {
                    Some(
                        self.last_status_at.unwrap_or_else(tokio::time::Instant::now)
                            + self.heartbeat,
                    )
                } else {
                    None
                };

                tokio::select! {
                    pkt = self.inner.recv() => {
                        if let Some(ref frame) = pkt {
                            if frame.len() >= 6 && frame[..2] == [0x40, 0x40] {
                                match u16::from_be_bytes([frame[4], frame[5]]) {
                                    STATUS_SUB_START => self.subscribed = true,
                                    STATUS_SUB_STOP => self.subscribed = false,
                                    _ => {}
                                }
                            }
                        }
                        return pkt;
                    }
                    _ = async {
                        if let Some(dl) = heartbeat_dl {
                            tokio::time::sleep_until(dl).await;
                        } else {
                            std::future::pending::<()>().await;
                        }
                    } => {
                        if let Some(prev) = self.last_status.clone() {
                            let frame = with_models_for(&self.models, prev);
                            self.last_status = Some(frame.clone());
                            self.last_status_at = Some(tokio::time::Instant::now());
                            if self.inner.send(frame).await.is_err() {
                                self.subscribed = false;
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iap2_csm::CsmMessage;
    use iap2_csm::messages::vehicle_status::VehicleStatusUpdate;
    use livi_helper_stack::vehicle::{Fuels, VehicleStatus};

    fn params(frame: &[u8]) -> Vec<(u16, Vec<u8>)> {
        let mut out = Vec::new();
        let mut p = &frame[6..];
        while p.len() >= 4 {
            let n = u16::from_be_bytes([p[0], p[1]]) as usize;
            out.push((u16::from_be_bytes([p[2], p[3]]), p[4..n].to_vec()));
            p = &p[n..];
        }
        out
    }

    fn test_profile(is_2d: bool, battery_wh: u32, plugs: &str, imperial_dte: bool) -> EvProfile {
        let parsed = Plugs::parse(plugs);
        let mut dc_connector = 1;
        let mut ac_connector = 4;
        let mut peak_dc_w = if is_2d { 85_000 } else { 235_000 };
        let mut got_dc = false;
        let mut got_ac = false;
        for t in parsed.types() {
            match t {
                ChargingConnectorType::Ccs1
                | ChargingConnectorType::Ccs2
                | ChargingConnectorType::Chademo
                | ChargingConnectorType::GbtDc
                | ChargingConnectorType::NacsDc => {
                    if !got_dc {
                        dc_connector = connector_code(t);
                        if let Some(w) = parsed.watts(t).filter(|&w| w > 0) {
                            peak_dc_w = w;
                        }
                        got_dc = true;
                    }
                }
                ChargingConnectorType::J1772
                | ChargingConnectorType::Mennekes
                | ChargingConnectorType::GbtAc
                | ChargingConnectorType::NacsAc => {
                    if !got_ac {
                        ac_connector = connector_code(t);
                        got_ac = true;
                    }
                }
            }
        }
        EvProfile {
            battery_wh,
            auto_capacity: false,
            explicit_peak_dc: has_explicit_dc_watts(plugs),
            plugs: plugs.to_string(),
            wh_per_km: if is_2d { 150 } else { 180 },
            is_2d,
            hud_prof: if is_2d { crate::hud::Profile::Classic2D } else { crate::hud::Profile::Gen3 },
            is_ioniq5: false,
            is_ioniq5_72kwh: false,
            nominal_wh: None,
            imperial_dte,
            dc_connector,
            ac_connector,
            peak_dc_w,
        }
    }

    #[test]
    fn a_status_update_carries_battery_range_and_both_models() {
        let mut st = VehicleStatus::default();
        st.merge(&serde_json_value(&status(Some(56.0), Some(250))));
        let frame = with_models(st.update(Fuels { electric: true, ..Default::default() }).encode());
        assert_eq!(u16::from_be_bytes([frame[2], frame[3]]) as usize, frame.len());
        let p = params(&frame);
        let get = |id| p.iter().find(|(i, _)| *i == id).map(|(_, v)| v.clone()).unwrap();
        assert_eq!(get(22), 43_344u32.to_be_bytes()); // 56 % of 77.4 kWh
        assert_eq!(get(23), BATTERY_WH.to_be_bytes());
        assert_eq!(get(24), 56_000u32.to_be_bytes());
        assert_eq!(get(11), 250u16.to_be_bytes());
        assert_eq!(get(30), 446u16.to_be_bytes());
        assert_eq!(get(26), [CHARGING.as_bytes(), &[0]].concat());
        assert_eq!(get(27), [CONSUMPTION.as_bytes(), &[0]].concat());
        // the decoder still reads LIVI's fields with ours appended
        assert_eq!(VehicleStatusUpdate::decode(&frame).unwrap().displayed_battery_percentage_e3, Some(56_000));
    }

    #[test]
    fn without_a_charge_only_the_battery_size_and_models_go_out() {
        let mut st = VehicleStatus::default();
        st.merge(&serde_json_value(&status(None, None)));
        assert!(!st.is_empty());
        let p = params(&with_models(st.update(Fuels { electric: true, ..Default::default() }).encode()));
        let ids: Vec<u16> = p.iter().map(|(i, _)| *i).collect();
        assert_eq!(ids, [21, 23, 26, 27]);
        assert_eq!(status(Some(40.0), None).contains(r#""range":172"#), true); // 30960 Wh / 180
    }

    #[test]
    fn the_charge_file_holds_the_bus_value_or_nothing() {
        let d = std::env::temp_dir().join(format!("ev-soc-{}", std::process::id()));
        let p = d.to_str().unwrap();
        std::fs::write(&d, "55.5\n").unwrap();
        assert_eq!(read_soc(p), Some(55.5));
        std::fs::write(&d, "127.5\n").unwrap();
        assert_eq!(read_soc(p), None);
        std::fs::remove_file(&d).unwrap();
        assert_eq!(read_soc(p), None);
    }

    #[test]
    fn other_frames_pass_unchanged() {
        let f = vec![0x40, 0x40, 0, 6, 0xA1, 0x00];
        assert_eq!(with_models(f.clone()), f);
    }

    #[test]
    fn gen3_can_decoding_and_sentinels() {
        let mut tel = EvTelemetry::default();
        // 0x2FC: byte 7 = 111 -> 55.5%
        assert!(tel.apply_can_frame(false, false, 0x2FC, &[0, 0, 0, 0, 0, 0, 0, 111]));
        assert_eq!(tel.soc_pct, Some(55.5));
        // Sentinel 0xFF rejected
        assert!(!tel.apply_can_frame(false, false, 0x2FC, &[0, 0, 0, 0, 0, 0, 0, 0xFF]));
        assert_eq!(tel.soc_pct, Some(55.5));

        // 0x2B7: metric 312 km
        let km_bytes = 312u16.to_le_bytes();
        assert!(tel.apply_can_frame(false, false, 0x2B7, &[km_bytes[0], km_bytes[1]]));
        assert_eq!(tel.range_km, Some(312));
        // 0x2B7: imperial 200 mi -> 322 km
        let mi_bytes = 200u16.to_le_bytes();
        assert!(tel.apply_can_frame(false, true, 0x2B7, &[mi_bytes[0], mi_bytes[1]]));
        assert_eq!(tel.range_km, Some(322));
        // 0x2B7: sentinels 0 and 0x7FF rejected
        assert!(!tel.apply_can_frame(false, false, 0x2B7, &[0x00, 0x00]));
        assert!(!tel.apply_can_frame(false, false, 0x2B7, &[0xFF, 0x07]));
        assert_eq!(tel.range_km, Some(322));

        // 0x2B6: low SoC warning bitfield (data[4] >> 2) & 0x07
        assert!(tel.apply_can_frame(false, false, 0x2B6, &[0, 0, 0, 0, 1 << 2]));
        assert_eq!(tel.low_soc_warn, Some(true));
        // Sentinel 7 ignored
        assert!(!tel.apply_can_frame(false, false, 0x2B6, &[0, 0, 0, 0, 7 << 2]));
        assert_eq!(tel.low_soc_warn, Some(true));

        // 0x326: charging=1, ac_charging=1
        assert!(tel.apply_can_frame(false, false, 0x326, &[0, 0, 0, 1 << 2, 1]));
        assert_eq!(tel.charging, Some(true));
        assert!(tel.ac_charging);

        // 0x25C: dc_charging=1 (bits 5:4 = signal_EV_FstChrgSta)
        assert!(tel.apply_can_frame(false, false, 0x25C, &[1 << 4]));
        assert!(tel.dc_charging);

        // CAN_EFF_FLAG-tagged 11-bit frames from physical Gen5W_L micom SPI can0 are accepted
        assert!(tel.apply_can_frame(false, false, 0x8000_02FC, &[0, 0, 0, 0, 0, 0, 0, 100]));
        assert_eq!(tel.soc_pct, Some(50.0));
        let km_eff = 250u16.to_le_bytes();
        assert!(tel.apply_can_frame(false, false, 0x8000_02B7, &[km_eff[0], km_eff[1]]));
        assert_eq!(tel.range_km, Some(250));

        // True 29-bit extended frames (unknown ID) and RTR/ERR frames are rejected;
        // 0x410 (12V aux battery ICU_BS2SoC) is also ignored.
        assert!(!tel.apply_can_frame(false, false, 0x8EC3_02FC, &[0, 0, 0, 0, 0, 0, 0, 80]));
        assert!(!tel.apply_can_frame(false, false, 0x4000_02FC, &[0, 0, 0, 0, 0, 0, 0, 80]));
        assert!(!tel.apply_can_frame(false, false, 0x2000_02FC, &[0, 0, 0, 0, 0, 0, 0, 80]));
        assert!(!tel.apply_can_frame(false, false, 0x410, &[0, 0, 72]));
        assert_eq!(tel.soc_pct, Some(50.0));
    }

    #[test]
    fn real_ioniq6_warmest_battery_part() {
        // IONIQ 6 on the motorway, 2026-12-25: 18 to 25 C on can1, the can0 copy only has the 18
        let mut tel = EvTelemetry::default();
        let can0 = [0, 0, 0x12, 0, 0, 0, 0, 0x81];
        tel.apply_can_frame(false, false, 0x8BC2_FA02, &can0);
        assert_eq!((tel.battery_temp_c, tel.battery_temp_max_c), (Some(18.0), None));
        for (frame, want) in [
            ([0x7B, 0xFF, 0x12, 0x19, 0, 0, 0x90, 0x81], 25.0),
            (can0, 25.0),
            ([0, 0, 0, 0, 0, 0, 0, 0x81], 25.0), // can1 right after a start
            ([0x7B, 0xFF, 0xFB, 0, 0, 0, 0x90, 0x81], 0.0),
            ([0x7B, 0xFF, 0xFB, 0xFE, 0, 0, 0x90, 0x81], -2.0),
        ] {
            tel.apply_can_frame(false, false, 0x8BC2_FA02, &frame);
            assert_eq!(tel.battery_temp_max_c, Some(want), "{frame:X?}");
        }
        assert!(tel.forget_live_climate());
        assert_eq!(tel.battery_temp_max_c, None);
        // Not checked on an IONIQ 5
        tel.apply_can_frame(false, false, 0x2FC, &[0x7B, 0xFF, 0x12, 0x19, 0, 0, 0x90, 0x81]);
        assert_eq!((tel.battery_temp_c, tel.battery_temp_max_c), (Some(18.0), None));
    }

    #[test]
    fn real_ioniq6_battery_temp_and_12v() {
        // IONIQ 6 drive, 2026-12-24: each frame comes on can0 (some values left out) and on can1
        let mut tel = EvTelemetry::default();
        assert!(tel.apply_can_frame(false, false, 0x8BC2_FA02, &[0, 0, 0x0E, 0, 0, 0, 0, 0xAB]));
        assert_eq!((tel.soc_pct, tel.battery_temp_c), (Some(85.5), Some(14.0)));
        assert!(!tel.apply_can_frame(false, false, 0x8942_5502, &[0, 0, 0, 0x2A, 0, 0, 0, 0]));
        assert!(tel.apply_can_frame(false, false, 0x8942_5502, &[0, 0x8D, 0x39, 0x22, 0x7D, 0x07, 0, 0x8D]));
        assert_eq!(tel.aux_battery_v, Some(14.1));
        // Neither a can0 copy nor a sudden 0 C wipes what is known
        tel.apply_can_frame(false, false, 0x8942_5502, &[0, 0, 0, 0x19, 0, 0, 0, 0]);
        tel.apply_can_frame(false, false, 0x8BC2_FA02, &[0, 0, 0, 0, 0, 0, 0, 0xAA]);
        assert_eq!((tel.battery_temp_c, tel.aux_battery_v), (Some(14.0), Some(14.1)));
        // Close to freezing 0 C is real
        for (raw, want) in [(1u8, 1.0), (0, 0.0), (0xFF, -1.0)] {
            tel.apply_can_frame(false, false, 0x8BC2_FA02, &[0, 0, raw, 0, 0, 0, 0, 0xAA]);
            assert_eq!(tel.battery_temp_c, Some(want));
        }
        assert!(tel.forget_live_climate());
        assert_eq!((tel.battery_temp_c, tel.aux_battery_v), (None, None));

        // Non-Bluelink can0 fallback (#28): 0x410 (ICU_BS2SoC) works on IONIQ 6 (is_ioniq5=false)
        // via AuxPower without pushing redundant CarPlay 0xA101 updates, and 0x0BC2_FA02 byte 6
        // provides a 12 V voltage fallback only until 0x0942_5502 byte 1 is seen.
        let mut aux = AuxPower::default();
        let now = Instant::now();
        assert!(aux.apply_can_frame(&mut tel, 0x8000_0410, &[0, 0, 86, 0, 0, 0, 0, 0], now));
        assert_eq!(tel.aux_battery_soc_pct, Some(86));
        assert!(!aux.apply_can_frame(&mut tel, 0x8000_0410, &[0, 0, 86, 0, 0, 0, 0, 0], now));
        assert!(!aux.apply_can_frame(&mut tel, 0x8000_0410, &[0, 0, 0xFF, 0, 0, 0, 0, 0], now));
        assert_eq!(tel.aux_battery_soc_pct, Some(86));
        assert!(tel.apply_can_frame(false, false, 0x8BC2_FA02, &[0, 0, 0x10, 0, 0, 0, 0x8A, 0xA0]));
        assert_eq!(tel.aux_battery_v, Some(13.8));
        assert!(tel.apply_can_frame(false, false, 0x8942_5502, &[0, 0x90, 0, 0x20, 0, 0, 0, 0]));
        assert_eq!(tel.aux_battery_v, Some(14.4));
        // Once LDC 0x0942_5502 byte 1 is active, 0x0BC2_FA02 byte 6 does not overwrite it
        tel.apply_can_frame(false, false, 0x8BC2_FA02, &[0, 0, 0x10, 0, 0, 0, 0x8A, 0xA0]);
        assert_eq!(tel.aux_battery_v, Some(14.4));
        assert!(tel.forget_live_climate());
        assert_eq!((tel.aux_battery_v, tel.aux_battery_soc_pct, tel.aux_v_from_ldc), (None, None, false));
    }

    #[test]
    fn canfd_29bit_subframes_work_on_gen3_and_2d() {
        for is_2d in [false, true] {
            let mut tel = EvTelemetry::default();
            // 0x8C83_2001 (BMS_01_200MS on can1): data[7] == 0 ignored
            assert!(!tel.apply_can_frame(is_2d, false, 0x8C83_2001, &[0x27, 0x72, 0x6E, 0x40, 0, 4, 0, 0]));
            assert_eq!(tel.soc_pct, None);
            // 0x8C83_2001: data[7] = 0x20 (32) -> 16.0% immediate fallback SoC
            assert!(tel.apply_can_frame(
                is_2d,
                false,
                0x8C83_2001,
                &[0x27, 0x72, 0x6E, 0x40, 0x00, 0x04, 0x00, 0x20]
            ));
            assert_eq!(tel.soc_pct, Some(16.0));
            assert!(!tel.has_disp_soc);
            // 0x8BC2_FA02 (BMS_02 display SoC): data[7] = 33 -> 16.5% sets has_disp_soc
            assert!(tel.apply_can_frame(is_2d, false, 0x8BC2_FA02, &[0, 0, 0, 0, 0, 0, 0, 33]));
            assert_eq!(tel.soc_pct, Some(16.5));
            assert!(tel.has_disp_soc);
            // Subsequent 0x8C83_2001 does not overwrite display SoC
            assert!(!tel.apply_can_frame(
                is_2d,
                false,
                0x8C83_2001,
                &[0x27, 0x72, 0x6E, 0x40, 0x00, 0x04, 0x00, 0x20]
            ));
            assert_eq!(tel.soc_pct, Some(16.5));
            // 0x8882_2501: CLU_TripUnitSta=2 (miles), clu_dte=100 mi -> 161 km
            assert!(tel.apply_can_frame(is_2d, false, 0x8882_2501, &[0, 0, 0, 0, 100, 2 << 4]));
            assert_eq!(tel.clu_imperial, Some(true));
            assert_eq!(tel.range_km, Some(161));
            // 0x8882_2501: CLU_TripUnitSta=1 (km)
            assert!(tel.apply_can_frame(is_2d, false, 0x8882_2501, &[0, 0, 0, 0, 65, 1 << 4]));
            assert_eq!(tel.clu_imperial, Some(false));
            assert_eq!(tel.range_km, Some(65));
            // 0x8AC2_B502: VCU DTE = 67 km (overrides CLU DTE)
            assert!(tel.apply_can_frame(is_2d, false, 0x8AC2_B502, &[67, 0]));
            assert_eq!(tel.range_km, Some(67));
            assert!(tel.has_vcu_dte);
            // Subsequent CLU DTE does not overwrite VCU DTE
            assert!(!tel.apply_can_frame(is_2d, false, 0x8882_2501, &[0, 0, 0, 0, 99, 1 << 4]));
            assert_eq!(tel.range_km, Some(67));
            // 0x8AC2_B501: low_soc_warn = true
            assert!(tel.apply_can_frame(is_2d, false, 0x8AC2_B501, &[0, 0, 0, 0, 1 << 2]));
            assert_eq!(tel.low_soc_warn, Some(true));
            // 0x8C83_2501: charging=1, ac=1
            assert!(tel.apply_can_frame(is_2d, false, 0x8C83_2501, &[0, 0, 0, 1 << 2, 1]));
            assert_eq!(tel.charging, Some(true));
            assert!(tel.ac_charging);
            // 0x8942_5A02: dc=1 (bits 5:4 = signal_EV_FstChrgSta)
            assert!(tel.apply_can_frame(is_2d, false, 0x8942_5A02, &[1 << 4]));
            assert!(tel.dc_charging);
        }
    }

    #[test]
    fn real_ioniq6_charging_and_unplug_sequence() {
        let eu = test_profile(false, BATTERY_WH, PLUGS, false);
        let mut tel = EvTelemetry::default();

        // Physical IONIQ 6 AC charging capture: BMS_01_200MS + OBC_01_200MS + OBC_AcPwrDis
        assert!(tel.apply_can_frame(false, false, 0x8C83_2001, &[0x0C, 0xD4, 0x19, 0x40, 0x04, 0x00, 0x01, 0x1F]));
        assert!(tel.apply_can_frame(false, false, 0x8EC3_B501, &[0xA5, 0x54, 0x5E, 0x2A, 0x00, 0x00, 0x00, 0x3D]));
        assert!(!tel.apply_can_frame(false, false, 0x8EC3_B502, &[0x38, 0x00, 0x00, 0x15, 0x70, 0xD8, 0xC5, 0x01]));
        assert_eq!(tel.soc_pct, Some(15.5));
        assert!(tel.is_charging());
        assert!(tel.ac_charging);

        // Simulated 0x8C83_2501 micom snapshot bounce (all zeros) must NOT clobber active 5 Hz can1 state
        assert!(!tel.apply_can_frame(false, false, 0x8C83_2501, &[0, 0, 0, 0, 0]));
        assert!(tel.is_charging());
        assert!(tel.ac_charging);
        let v_ac = status_value(&eu, &tel, None, None);
        assert_eq!(v_ac["charging"], serde_json::json!(true));
        assert_eq!(v_ac["activeConnector"], serde_json::json!(4));

        // DC fast charging inferred from BMS_01_200MS charging + OBC_01_200MS idle (0x00)
        assert!(tel.apply_can_frame(false, false, 0x8EC3_B501, &[0x30, 0x9B, 0x95, 0x00, 0x00, 0x00, 0x00, 0x29]));
        assert!(tel.is_charging());
        assert!(!tel.ac_charging);
        let v_dc_inferred = status_value(&eu, &tel, None, None);
        assert_eq!(v_dc_inferred["charging"], serde_json::json!(true));
        assert_eq!(v_dc_inferred["activeConnector"], serde_json::json!(1));

        // Explicit DC fast charging via 0x8942_5A02 (bits 5:4)
        assert!(tel.apply_can_frame(false, false, 0x8942_5A02, &[1 << 4]));
        assert!(tel.dc_charging);

        // Unplugging / driving: OBC idle + BMS_01_200MS data[4] bit 2 == 0 clears charging + connectors
        assert!(tel.apply_can_frame(false, false, 0x8C83_2001, &[0x27, 0x72, 0x6E, 0x40, 0x00, 0x04, 0x00, 0x20]));
        assert!(!tel.is_charging());
        assert_eq!(tel.charging, Some(false));
        assert!(!tel.ac_charging && !tel.dc_charging);
        let v_unplug = status_value(&eu, &tel, None, None);
        assert_eq!(v_unplug["charging"], serde_json::json!(false));
        assert_eq!(v_unplug["activeConnector"], serde_json::json!(255));
        let mut st = VehicleStatus::default();
        st.merge(&v_dc_inferred);
        st.merge(&v_unplug);
        let upd = VehicleStatusUpdate::decode(
            &st.update(Fuels { electric: true, ..Default::default() }).encode(),
        )
        .unwrap();
        assert_eq!(upd.is_charging, Some(false));
        assert_eq!(upd.active_connector, None);

        // Classic 2D (Inster) 11-bit 0x5AE CF_Bms_ChgSts (data[1] bit 5)
        let mut tel_2d = EvTelemetry::default();
        assert!(tel_2d.apply_can_frame(true, false, 0x5AE, &[0, 1 << 5]));
        assert_eq!(tel_2d.charging, Some(true));
        assert!(tel_2d.apply_can_frame(true, false, 0x5AE, &[0, 0]));
        assert_eq!(tel_2d.charging, Some(false));
    }

    #[tokio::test]
    async fn ev_channel_resends_status_every_10s_while_subscribed() {
        use tokio::sync::mpsc;

        struct MockChan {
            tx: mpsc::UnboundedSender<Vec<u8>>,
            rx: mpsc::UnboundedReceiver<Vec<u8>>,
        }
        impl ControlChannel for MockChan {
            fn send(&mut self, frame: Vec<u8>) -> impl Future<Output = Result<(), ChannelError>> + Send {
                let _ = self.tx.send(frame);
                async { Ok(()) }
            }
            fn recv(&mut self) -> impl Future<Output = Option<Vec<u8>>> + Send {
                self.rx.recv()
            }
        }

        let (sent_tx, mut sent_rx) = mpsc::unbounded_channel();
        let (in_tx, in_rx) = mpsc::unbounded_channel();
        let mut ch = EvChannel::new(MockChan { tx: sent_tx, rx: in_rx }, EvModels::default());
        assert_eq!(ch.heartbeat, Duration::from_secs(10));
        ch.heartbeat = Duration::from_millis(25);

        // Phone subscribes (0xA100)
        in_tx.send(vec![0x40, 0x40, 0, 6, 0xA1, 0x00]).unwrap();
        assert_eq!(ch.recv().await, Some(vec![0x40, 0x40, 0, 6, 0xA1, 0x00]));

        // Car sends initial 0xA101
        let st_frame = vec![0x40, 0x40, 0, 6, 0xA1, 0x01];
        ch.send(st_frame).await.unwrap();
        let first = sent_rx.try_recv().unwrap();
        assert_eq!(u16::from_be_bytes([first[4], first[5]]), STATUS_UPDATE);

        // Drive recv() in background; heartbeat fires and resends 0xA101
        let h = tokio::spawn(async move {
            let p = ch.recv().await;
            (ch, p)
        });
        let second = tokio::time::timeout(Duration::from_millis(200), sent_rx.recv())
            .await
            .expect("heartbeat resend timed out")
            .unwrap();
        assert_eq!(second, first);

        // Phone unsubscribes (0xA102)
        in_tx.send(vec![0x40, 0x40, 0, 6, 0xA1, 0x02]).unwrap();
        let (mut ch, p) = h.await.unwrap();
        assert_eq!(p, Some(vec![0x40, 0x40, 0, 6, 0xA1, 0x02]));

        // Drain any resend raced right before 0xA102, then verify no further resends occur
        while sent_rx.try_recv().is_ok() {}
        let h2 = tokio::spawn(async move { ch.recv().await });
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(sent_rx.try_recv().is_err());
        drop(in_tx);
        let _ = h2.await;
    }

    #[test]
    fn fix_identification_splits_multi_plug_and_adds_range_warning_electric() {
        use livi_helper_stack::ident::{Identity, Transport, build_identification};

        let id = Identity {
            name: "IONIQ 6".to_string(),
            ssid: "IONIQ6-CarPlay".to_string(),
            bt_mac: [0x11, 0x22, 0x33, 0x44, 0x55, 0x66],
            fuels: Fuels { electric: true, ..Default::default() },
            plugs: Plugs::parse(PLUGS),
            theme: None,
        };
        let raw = build_identification(&id, Transport::Wireless, &[]).encode();
        let fixed = fix_identification(raw);
        assert_eq!(u16::from_be_bytes([fixed[2], fixed[3]]) as usize, fixed.len());

        let top = params(&fixed);
        let g20 = top.iter().find(|(k, _)| *k == 20).map(|(_, v)| v.as_slice()).unwrap();
        let g20_children = split_params(g20);
        let plugs: Vec<(u16, &[u8])> = g20_children.iter().copied().filter(|(k, _)| *k == 11).collect();
        assert_eq!(plugs, vec![(11, &[1u8][..]), (11, &[4u8][..])]);
        let engines: Vec<(u16, &[u8])> = g20_children.iter().copied().filter(|(k, _)| *k == 2).collect();
        assert_eq!(engines, vec![(2, &[2u8][..])]);
        assert!(g20_children.windows(2).all(|w| w[0].0 <= w[1].0));

        let g21 = top.iter().find(|(k, _)| *k == 21).map(|(_, v)| v.as_slice()).unwrap();
        let g21_children = split_params(g21);
        assert!(g21_children.iter().any(|(k, v)| *k == 15 && v.is_empty()));
        assert!(g21_children.windows(2).all(|w| w[0].0 <= w[1].0));
    }

    #[test]
    fn status_update_params_are_strictly_ascending_with_range_warning_electric() {
        let eu = test_profile(false, BATTERY_WH, PLUGS, false);
        let tel = EvTelemetry {
            soc_pct: Some(56.0),
            range_km: Some(250),
            low_soc_warn: Some(false),
            charging: Some(true),
            dc_charging: true,
            ac_charging: false,
            has_disp_soc: true,
            has_vcu_dte: true,
            ..Default::default()
        };
        let mut st = VehicleStatus::default();
        st.merge(&status_value(&eu, &tel, None, None));
        let frame = with_models_for(
            &EvModels::for_profile(&eu),
            st.update(Fuels { electric: true, ..Default::default() }).encode(),
        );
        let p = params(&frame);
        let ids: Vec<u16> = p.iter().map(|(id, _)| *id).collect();
        assert!(ids.windows(2).all(|w| w[0] < w[1]), "param IDs must be strictly ascending: {ids:?}");
        assert!(ids.contains(&6) && ids.contains(&15), "must include both range_warning(6) and range_warning_electric(15): {ids:?}");
        assert!(ids.contains(&26) && ids.contains(&27) && ids.contains(&28) && ids.contains(&30));
    }

    #[test]
    fn classic_2d_can_decoding_and_profile_isolation() {
        let mut tel_2d = EvTelemetry::default();
        // 3Gen frame ignored on 2D
        assert!(!tel_2d.apply_can_frame(true, false, 0x2FC, &[0, 0, 0, 0, 0, 0, 0, 100]));
        assert_eq!(tel_2d.soc_pct, None);

        // 2D 0x55D: byte 6 = 160 -> 80.0%
        assert!(tel_2d.apply_can_frame(true, false, 0x55D, &[0, 0, 0, 0, 0, 0, 160]));
        assert_eq!(tel_2d.soc_pct, Some(80.0));

        // 2D 0x56A: range 280 km (0x0118 -> byte6=0x01, byte7=0x18), dc_charging=1 (byte5 bit 6)
        assert!(tel_2d.apply_can_frame(true, false, 0x56A, &[0, 0, 0, 0, 0, 1 << 6, 0x01, 0x18]));
        assert_eq!(tel_2d.range_km, Some(280));
        assert!(tel_2d.dc_charging);

        // CAN_EFF_FLAG-tagged 2D frames from physical micom can0 are accepted
        assert!(tel_2d.apply_can_frame(true, false, 0x8000_055D, &[0, 0, 0, 0, 0, 0, 140]));
        assert_eq!(tel_2d.soc_pct, Some(70.0));
        assert!(tel_2d.apply_can_frame(true, false, 0x8000_056A, &[0, 0, 0, 0, 0, 0, 0x00, 0xC8]));
        assert_eq!(tel_2d.range_km, Some(200));
        assert!(!tel_2d.dc_charging);

        // 2D frame ignored on 3Gen
        let mut tel_3g = EvTelemetry::default();
        assert!(!tel_3g.apply_can_frame(false, false, 0x55D, &[0, 0, 0, 0, 0, 0, 160]));
        assert_eq!(tel_3g.soc_pct, None);
    }

    #[test]
    fn active_charging_and_unplug_clears_connector() {
        let eu = test_profile(false, BATTERY_WH, PLUGS, false);
        let us = test_profile(false, BATTERY_WH, "Combo1:235000,J1772:10900", true);
        assert_eq!((eu.dc_connector, eu.ac_connector), (1, 4));
        assert_eq!((us.dc_connector, us.ac_connector), (0, 2));

        let mut tel = EvTelemetry {
            soc_pct: Some(60.0),
            range_km: Some(260),
            charging: Some(true),
            ac_charging: true,
            dc_charging: false,
            low_soc_warn: Some(false),
            has_disp_soc: true,
            has_vcu_dte: true,
            ..Default::default()
        };
        let v_ac = status_value(&eu, &tel, None, None);
        assert_eq!(v_ac["charging"], serde_json::json!(true));
        assert_eq!(v_ac["activeConnector"], serde_json::json!(4));

        tel.dc_charging = true;
        let v_dc_eu = status_value(&eu, &tel, None, None);
        assert_eq!(v_dc_eu["activeConnector"], serde_json::json!(1));
        let v_dc_us = status_value(&us, &tel, None, None);
        assert_eq!(v_dc_us["activeConnector"], serde_json::json!(0));

        // Merge into LIVI VehicleStatus, then unplug and verify active_connector clears to None
        let mut st = VehicleStatus::default();
        st.merge(&v_dc_eu);
        let upd1 = VehicleStatusUpdate::decode(
            &st.update(Fuels { electric: true, ..Default::default() }).encode(),
        )
        .unwrap();
        assert_eq!(upd1.is_charging, Some(true));
        assert_eq!(upd1.active_connector, Some(ChargingConnectorType::Ccs2));

        tel.charging = Some(false);
        tel.ac_charging = false;
        tel.dc_charging = false;
        let v_unplug = status_value(&eu, &tel, None, None);
        assert_eq!(v_unplug["charging"], serde_json::json!(false));
        assert_eq!(v_unplug["activeConnector"], serde_json::json!(255));
        st.merge(&v_unplug);
        let upd2 = VehicleStatusUpdate::decode(
            &st.update(Fuels { electric: true, ..Default::default() }).encode(),
        )
        .unwrap();
        assert_eq!(upd2.is_charging, Some(false));
        assert_eq!(upd2.active_connector, None);
    }

    #[test]
    fn charging_model_scaling_and_exact_preservation() {
        assert_eq!(charging_model_json(BATTERY_WH, 235_000), CHARGING);

        let inster_json = charging_model_json(49_000, 85_000);
        let v: serde_json::Value = serde_json::from_str(&inster_json).unwrap();
        assert_eq!(v["model_id"], 12582922);
        assert_eq!(v["vehicle_parameters"]["efficiency_factor"], 0.95);
        let e_axis = v["vehicle_parameters"]["vehicle_energy_axis_wh"].as_array().unwrap();
        assert_eq!(e_axis.len(), 11);
        assert_eq!(e_axis[0], 0);
        assert_eq!(e_axis[10], 49_000);
        let c_axis = v["vehicle_parameters"]["vehicle_charge_axis_w"].as_array().unwrap();
        assert_eq!(c_axis.len(), 11);
        assert_eq!(c_axis[1], 85_000);
        let wph = v["vehicle_parameters"]["energy_w_per_h"].as_array().unwrap();
        assert_eq!(wph.len(), 21);

        let sr_json = charging_model_json(53_000, 175_000);
        let v2: serde_json::Value = serde_json::from_str(&sr_json).unwrap();
        assert_eq!(v2["vehicle_parameters"]["vehicle_energy_axis_wh"][10], 53_000);
        assert_eq!(v2["vehicle_parameters"]["vehicle_charge_axis_w"][1], 175_000);
    }

    #[test]
    fn parse_raw_can_packet_classic_and_fd() {
        // 16-byte classic can_frame
        let mut classic = [0u8; 16];
        classic[..4].copy_from_slice(&0x2FCu32.to_ne_bytes());
        classic[4] = 8;
        classic[8..16].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 111]);
        let (id, data) = parse_raw_can_packet(&classic).unwrap();
        assert_eq!(id, 0x2FC);
        assert_eq!(data, &[1, 2, 3, 4, 5, 6, 7, 111]);

        // 72-byte canfd_frame with 16 bytes of payload
        let mut fd = [0u8; 72];
        fd[..4].copy_from_slice(&0x326u32.to_ne_bytes());
        fd[4] = 16;
        fd[8 + 3] = 0x04;
        fd[8 + 4] = 0x01;
        let (id, data) = parse_raw_can_packet(&fd).unwrap();
        assert_eq!(id, 0x326);
        assert_eq!(data.len(), 16);
        assert_eq!(data[3], 0x04);
        assert_eq!(data[4], 0x01);

        // Too short or invalid len
        assert!(parse_raw_can_packet(&[0u8; 15]).is_none());
        let mut bad = [0u8; 16];
        bad[4] = 12; // 8 + 12 > 16
        assert!(parse_raw_can_packet(&bad).is_none());
    }

    #[test]
    fn greencar_initial_request_dbus_signature_is_ay() {
        assert_eq!(<(&[u8],) as zbus::zvariant::Type>::SIGNATURE, "ay");
    }

    #[test]
    fn cluster_integer_soc_alignment_and_outgoing_a101_summary() {
        let eu = test_profile(false, BATTERY_WH, PLUGS, false);
        let tel = EvTelemetry {
            soc_pct: Some(72.5),
            range_km: Some(262),
            low_soc_warn: Some(false),
            charging: Some(false),
            has_disp_soc: true,
            has_vcu_dte: true,
            ..Default::default()
        };
        // Live CAN 72.5% floors to 72% (matching Kia/Hyundai speedometer) -> 72_000 e3, 55_728 Wh
        let v = status_value(&eu, &tel, None, None);
        assert_eq!(v["batteryPercentE3"], serde_json::json!(72_000));
        assert_eq!(v["batteryWh"], serde_json::json!(55_728));

        // Explicit fixed_soc override stays exact
        let v_fixed = status_value(&eu, &tel, Some(72.5), None);
        assert_eq!(v_fixed["batteryPercentE3"], serde_json::json!(72_500));

        let mut st = VehicleStatus::default();
        st.merge(&v);
        let frame = with_models_for(
            &EvModels::for_profile(&eu),
            st.update(Fuels { electric: true, ..Default::default() }).encode(),
        );
        let summary = summarize_status_update(&frame);
        assert!(summary.contains("pctE3=Some(72000)"), "summary={summary}");
        assert!(summary.contains("wh=Some(55728)/Some(77400)"), "summary={summary}");
        assert!(summary.contains("range=Some(262)km"), "summary={summary}");
    }

    #[derive(Debug, Clone)]
    enum PbVal<'a> {
        Varint(u64),
        Fixed32([u8; 4]),
        Bytes(&'a [u8]),
    }

    fn decode_pb_varint(buf: &[u8], pos: &mut usize) -> u64 {
        let mut val = 0u64;
        let mut shift = 0u32;
        while *pos < buf.len() {
            let b = buf[*pos];
            *pos += 1;
            val |= ((b & 0x7F) as u64) << shift;
            if (b & 0x80) == 0 {
                return val;
            }
            shift += 7;
            assert!(shift <= 63, "varint overflow");
        }
        panic!("unexpected EOF in varint");
    }

    fn decode_pb_fields(buf: &[u8]) -> Vec<(u32, PbVal<'_>)> {
        let mut out = Vec::new();
        let mut pos = 0usize;
        while pos < buf.len() {
            let tag = decode_pb_varint(buf, &mut pos);
            let field = (tag >> 3) as u32;
            let wt = (tag & 0x07) as u8;
            match wt {
                0 => out.push((field, PbVal::Varint(decode_pb_varint(buf, &mut pos)))),
                2 => {
                    let len = decode_pb_varint(buf, &mut pos) as usize;
                    assert!(pos + len <= buf.len(), "length-delimited field out of bounds");
                    out.push((field, PbVal::Bytes(&buf[pos..pos + len])));
                    pos += len;
                }
                5 => {
                    assert!(pos + 4 <= buf.len(), "fixed32 field out of bounds");
                    let mut arr = [0u8; 4];
                    arr.copy_from_slice(&buf[pos..pos + 4]);
                    out.push((field, PbVal::Fixed32(arr)));
                    pos += 4;
                }
                other => panic!("unexpected wire type {other} for field {field}"),
            }
        }
        out
    }

    fn unzigzag_i32(v: u64) -> i32 {
        let u = v as u32;
        ((u >> 1) as i32) ^ (-((u & 1) as i32))
    }

    fn unwrap_u64(b: &[u8]) -> u64 {
        let inner = decode_pb_fields(b);
        assert_eq!(inner.len(), 1);
        assert_eq!(inner[0].0, 1);
        match inner[0].1 {
            PbVal::Varint(v) => v,
            _ => panic!("expected wrapped varint"),
        }
    }

    fn unwrap_f32(b: &[u8]) -> f32 {
        let inner = decode_pb_fields(b);
        assert_eq!(inner.len(), 1);
        assert_eq!(inner[0].0, 1);
        match inner[0].1 {
            PbVal::Fixed32(a) => f32::from_le_bytes(a),
            _ => panic!("expected wrapped f32"),
        }
    }

    /// Field 7 as Google Maps reads it: (outside C, total W) per entry.
    fn aux_by_temp(model: &[u8]) -> Vec<(f32, u64)> {
        decode_pb_fields(model)
            .into_iter()
            .filter(|(f, _)| *f == 7)
            .map(|(_, v)| {
                let PbVal::Bytes(b) = v else { panic!("field 7 must be a submessage") };
                match &decode_pb_fields(b)[..] {
                    [(1, PbVal::Fixed32(t)), (4, PbVal::Bytes(w))] => (f32::from_le_bytes(*t), unwrap_u64(w)),
                    _ => panic!("field 7 must hold a temperature (1) and a power (4)"),
                }
            })
            .collect()
    }

    #[test]
    fn aa_ev_connectors_and_energy_model_wire_schema() {
        assert_eq!(aa_ev_connectors(PLUGS), vec![5, 2]); // CCS2 + Type 2
        assert_eq!(aa_ev_connectors("Combo1:235000,J1772:10900"), vec![4, 1]); // CCS1 + J1772
        assert_eq!(aa_ev_connectors("NacsDc:250000,NacsAc:11500"), vec![14]); // deduplicated NACS

        let eu = test_profile(false, BATTERY_WH, PLUGS, false);
        // Zero Wh input must clamp to >= 100 Wh so Google Maps never discards the model
        let zero_model = encode_aa_energy_model(&eu, 0);
        let top0 = decode_pb_fields(&zero_model);
        let info0 = match top0.iter().find(|(f, _)| *f == 1).unwrap().1 {
            PbVal::Bytes(b) => decode_pb_fields(b),
            _ => panic!("field 1 must be submessage"),
        };
        let lvl0 = match info0.iter().find(|(f, _)| *f == 3).unwrap().1 {
            PbVal::Bytes(b) => unwrap_u64(b),
            _ => panic!("1.3 must be wrapped u64"),
        };
        assert_eq!(lvl0, 100);

        // Full schema check on 72% of 77.4 kWh (55,728 Wh) and Inster 49 kWh
        let model = encode_aa_energy_model(&eu, 55_728);
        let top = decode_pb_fields(&model);
        let top_ids: Vec<u32> = top.iter().map(|(f, _)| *f).collect();
        assert_eq!(top_ids, vec![1, 2, 3, 4, 5, 7, 7, 7, 7, 7, 7, 7, 8]);

        // Field 1: VehicleEnergyInfo
        let f1 = match top[0].1 {
            PbVal::Bytes(b) => decode_pb_fields(b),
            _ => panic!(),
        };
        let get_f1 = |id: u32| f1.iter().find(|(f, _)| *f == id).map(|(_, v)| v.clone()).unwrap();
        match get_f1(3) {
            PbVal::Bytes(b) => assert_eq!(unwrap_u64(b), 55_728),
            _ => panic!(),
        }
        match get_f1(4) {
            PbVal::Bytes(b) => assert_eq!(unwrap_u64(b), 77_400),
            _ => panic!(),
        }
        match get_f1(5) {
            PbVal::Varint(v) => assert_eq!(v, 0), // no telemetry: UNKNOWN_HVAC_STATUS
            _ => panic!(),
        }
        match get_f1(6) {
            PbVal::Fixed32(a) => assert!((f32::from_le_bytes(a) - 1.225).abs() < 1e-4),
            _ => panic!(),
        }

        // Field 2: Road load A, B, C > 0
        let f2 = match top[1].1 {
            PbVal::Bytes(b) => decode_pb_fields(b),
            _ => panic!(),
        };
        assert_eq!(f2.len(), 3);
        for (_, v) in &f2 {
            match v {
                PbVal::Bytes(b) => assert!(unwrap_f32(b) > 0.0),
                _ => panic!(),
            }
        }

        // Field 3: Drivetrain loss map (sint32 ZigZag signed wheel powers)
        let f3 = match top[2].1 {
            PbVal::Bytes(b) => decode_pb_fields(b),
            _ => panic!(),
        };
        assert_eq!(f3.len(), 5);
        assert!(f3.iter().all(|(id, _)| *id == 7));
        let row0 = match f3[0].1 {
            PbVal::Bytes(b) => decode_pb_fields(b),
            _ => panic!(),
        };
        let pt_neg = match row0.iter().filter(|(id, _)| *id == 2).next().unwrap().1 {
            PbVal::Bytes(b) => decode_pb_fields(b),
            _ => panic!(),
        };
        match pt_neg[0].1 {
            PbVal::Varint(zz) => assert_eq!(unzigzag_i32(zz), -60_000),
            _ => panic!(),
        }

        // Field 4: DC charging curve (11 points ending at 77,400 Wh, peak 235,000 W)
        let f4 = match top[3].1 {
            PbVal::Bytes(b) => decode_pb_fields(b),
            _ => panic!(),
        };
        assert_eq!(f4.len(), 11);

        // Field 5: Pack I^2*R losses (sint32 ZigZag battery power)
        let f5 = match top[4].1 {
            PbVal::Bytes(b) => decode_pb_fields(b),
            _ => panic!(),
        };
        assert_eq!(f5.len(), 8);
        assert!(f5.iter().all(|(id, _)| *id == 4));

        // Field 7: Auxiliary power vs outside temperature, one field per point
        let f7 = aux_by_temp(&model);
        assert_eq!(f7.len(), 7);
        assert_eq!((f7[0], f7[4]), ((-20.0, 2_800), (20.0, 400)));

        // Field 8: Monotonic DC time-to-full tables across 3 charger tiers
        let f8 = match top[12].1 {
            PbVal::Bytes(b) => decode_pb_fields(b),
            _ => panic!(),
        };
        assert_eq!(f8.len(), 3);
        for (id, tbl_val) in f8 {
            assert_eq!(id, 1);
            let tbl = match tbl_val {
                PbVal::Bytes(b) => decode_pb_fields(b),
                _ => panic!(),
            };
            let mut prev_hr = 0u64;
            let mut prev_sec = 0u64;
            for (k, pv) in tbl.into_iter().filter(|(k, _)| *k == 2) {
                assert_eq!(k, 2);
                let pt = match pv {
                    PbVal::Bytes(b) => decode_pb_fields(b),
                    _ => panic!(),
                };
                let hr = match pt[0].1 { PbVal::Varint(v) => v, _ => panic!() };
                let sec = match pt[1].1 { PbVal::Varint(v) => v, _ => panic!() };
                assert!(hr >= prev_hr && sec >= prev_sec);
                prev_hr = hr;
                prev_sec = sec;
            }
            assert_eq!(prev_hr, 77_400);
            assert!(prev_sec > 900 && prev_sec < 10_000);
        }

        // Snapshot header check (pre-telemetry vs ready telemetry)
        let snap_pre = build_aa_ev_snapshot_bytes(&eu, &EvTelemetry::default(), None, None, 1);
        assert_eq!(snap_pre.len(), 32);
        assert_eq!(u32::from_le_bytes(snap_pre[0..4].try_into().unwrap()), AA_EV_MAGIC);
        assert_eq!(snap_pre[6], 0); // not ready yet (awaiting first CAN frame)
        assert_eq!(snap_pre[14], 2); // n_connectors = 2
        assert_eq!(&snap_pre[16..18], &[5, 2]);
        assert_eq!(u32::from_le_bytes(snap_pre[24..28].try_into().unwrap()), 0);

        let tel = EvTelemetry {
            soc_pct: Some(72.5),
            range_km: Some(340),
            low_soc_warn: Some(false),
            charging: Some(true),
            dc_charging: true,
            ..Default::default()
        };
        let snap_live = build_aa_ev_snapshot_bytes(&eu, &tel, None, None, 7);
        assert!(snap_live.len() > 32);
        assert_eq!(snap_live[6], AA_EV_FLAG_READY | AA_EV_FLAG_CHARGING);
        assert_eq!(snap_live[7], 72); // floored to speedometer 72%
        assert_eq!(u32::from_le_bytes(snap_live[8..12].try_into().unwrap()), 7);
        assert_eq!(u16::from_le_bytes(snap_live[12..14].try_into().unwrap()), 340);
        let mlen = u32::from_le_bytes(snap_live[24..28].try_into().unwrap()) as usize;
        assert_eq!(32 + mlen, snap_live.len());
    }

    #[test]
    fn ioniq5_72kwh_preset_has_its_own_capacity_and_road_load() {
        // (A, B, C) as Google Maps reads field 2
        let road = |p: &EvProfile, outside_temp_c| {
            let tel = EvTelemetry { outside_temp_c, ..Default::default() };
            let model = encode_aa_energy_model_live(p, 30_000, 60_000, Some(&tel));
            let top = decode_pb_fields(&model);
            let Some((_, PbVal::Bytes(b))) = top.iter().find(|(f, _)| *f == 2) else { panic!("no field 2") };
            let abc: Vec<f32> = decode_pb_fields(b)
                .iter()
                .map(|(_, v)| match v {
                    PbVal::Bytes(b) => match &decode_pb_fields(b)[..] {
                        [(1, PbVal::Fixed32(x))] => f32::from_le_bytes(*x),
                        _ => panic!("road load must hold a float (1)"),
                    },
                    _ => panic!("road load must be a submessage"),
                })
                .collect();
            [abc[0], abc[1], abc[2]]
        };
        let near = |got: [f32; 3], want: [f32; 3]| got.iter().zip(want).all(|(g, w)| (g - w).abs() < 0.001 * w);
        let from = |kwh, is_2d| EvProfile::from_params(kwh, None, "metric", is_2d);
        let common = [173.0, 1.75, 0.349];
        let cold = [210.0, 1.75, 0.452];

        let ne = from(Some(72.6), false).ioniq5();
        assert_eq!((ne.battery_wh, ne.peak_dc_w), (68_200, 235_000));
        for (t, want) in [
            (Some(-10.0), cold),
            (Some(5.0), cold),
            (Some(7.0), cold),
            (Some(11.5), [191.5, 1.75, 0.4005]),
            (Some(16.0), common),
            (Some(30.0), common),
            (None, common),
        ] {
            assert!(near(road(&ne, t), want), "{t:?}: {:?}", road(&ne, t));
        }
        // SoC on the display times the usable energy, not 0x25C
        let mut tel = EvTelemetry { soc_pct: Some(50.0), ..Default::default() };
        assert!(tel.apply_can_frame(false, false, 0x25C, &[0, 0, 0, 0, 0x4C, 0x39])); // 29.3 kWh
        assert_eq!(tel.effective_capacity_wh(&ne), 68_200);
        assert_eq!(tel.effective_energy_wh(&ne, 50_000, false), 34_100);
        // Apple Maps gets the charging model for the same capacity, still with 235 kW
        let models = EvModels::for_profile(&ne);
        assert_eq!(models.charging_bytes_for_max_wh(Some(68_200)), models.charging.to_vec());
        assert!(charging_model_json(68_200, 235_000).as_bytes() == &models.charging[..models.charging.len() - 1]);

        // The common road load: auto and other packs on the IONIQ 5, 72.6 kWh on other cars, Inster
        for (p, wh) in [
            (from(None, false).ioniq5(), 77_400),
            (from(Some(77.4), false).ioniq5(), 72_800),
            (from(Some(58.0), false).ioniq5(), 54_500),
            (from(Some(72.6), false), 72_600),
        ] {
            assert_eq!(p.battery_wh, wh);
            assert!(near(road(&p, Some(5.0)), common), "{p:?}");
        }
        assert!(near(road(&from(None, true), Some(5.0)), [121.5, 1.45, 0.423]));
    }

    /// `0x057` of a MY22 IONIQ 5 with 94.5 % over OBD
    const SOH_94: [u8; 8] = [0x9B, 0x0E, 0x96, 0x0E, 0, 0, 0, 0x5E];

    #[test]
    fn soh_comes_from_0x057_only_with_real_cell_voltages() {
        let frame = |high_mv: u16, low_mv: u16, soh: u8| {
            let (h, l) = (high_mv.to_le_bytes(), low_mv.to_le_bytes());
            [h[0], h[1], l[0], l[1], 0, 0, 0, soh]
        };
        let ne = || EvTelemetry { is_ioniq5: true, ..Default::default() };
        for id in [0x057, 0x8000_0057, 0x0140_5502, 0x8140_5502] {
            let mut tel = ne();
            assert!(tel.apply_can_frame(false, false, id, &SOH_94));
            assert_eq!(tel.soh_pct, Some(94));
            assert!(!tel.apply_can_frame(false, false, id, &SOH_94), "the same value again is no change");
        }

        let mut tel = ne();
        assert!(tel.apply_can_frame(false, false, 0x057, &SOH_94));
        for bad in [
            frame(3_739, 3_734, 0),
            frame(3_739, 3_734, 49),
            frame(3_739, 3_734, 101),
            frame(3_739, 3_734, 0xFF),
            frame(0, 0, 100),
            frame(0xFFFF, 0xFFFF, 100),
            frame(3_734, 3_739, 100),
        ] {
            assert!(!tel.apply_can_frame(false, false, 0x057, &bad), "{bad:?}");
        }
        assert!(!tel.apply_can_frame(false, false, 0x057, &SOH_94[..7]));
        assert_eq!(tel.soh_pct, Some(94));
        tel.forget_live_climate(); // a sleeping car does not lose it
        assert_eq!(tel.soh_pct, Some(94));

        // Not checked on other models
        assert!(!EvTelemetry::default().apply_can_frame(false, false, 0x057, &SOH_94));
    }

    #[test]
    fn ioniq5_presets_follow_the_soh_and_keep_their_peak_power() {
        let from = |kwh| EvProfile::from_params(kwh, None, "metric", false).ioniq5();
        let tel = |soh_pct| EvTelemetry { soc_pct: Some(50.0), soh_pct, ..Default::default() };
        for (kwh, dc_w, caps) in [
            (58.0, 180_000, [54_500, 54_500, 58_000, 49_300, 40_600]),
            (72.6, 235_000, [68_200, 68_200, 72_600, 61_700, 50_800]),
            (77.4, 235_000, [72_800, 72_800, 77_400, 65_800, 54_200]),
            (84.0, 235_000, [79_000, 79_000, 84_000, 71_400, 58_800]),
        ] {
            let p = from(Some(kwh));
            let models = EvModels::for_profile(&p);
            for (soh, wh) in [None, Some(94), Some(100), Some(85), Some(70)].into_iter().zip(caps) {
                let t = tel(soh);
                assert_eq!(t.effective_capacity_wh(&p), wh, "{kwh} {soh:?}");
                assert_eq!(t.effective_energy_wh(&p, 50_000, false), wh / 2, "{kwh} {soh:?}");
                let st = status_value(&p, &t, None, Some(200));
                assert_eq!(st["batteryMaxWh"].as_u64(), Some(u64::from(wh)));
                assert_eq!(st["batteryPercentE3"].as_u64(), Some(50_000), "the charge stays what the cluster shows");
                // Apple Maps: still the same pack, `default_peak_dc_w` would go down to 100 or 85 kW
                let chg = models.charging_bytes_for_max_wh(Some(wh));
                assert_eq!(&chg[..chg.len() - 1], charging_model_json(wh, dc_w).as_bytes(), "{kwh} {soh:?}");
            }
        }
        // Google Maps: field 1.4 holds the capacity
        let (ne, t) = (from(Some(72.6)), tel(Some(85)));
        let model = encode_aa_energy_model_live(&ne, 30_850, t.effective_capacity_wh(&ne), Some(&t));
        let mut want = Vec::new();
        pb_wrapped_u64(&mut want, 4, 61_700);
        assert!(model.windows(want.len()).any(|w| w == want));

        // Auto, an own number and the other models: no change
        for p in [
            from(None),
            from(Some(70.0)),
            EvProfile::from_params(Some(77.4), None, "metric", false),
            EvProfile::from_params(Some(49.0), None, "metric", true),
        ] {
            assert_eq!(t.effective_capacity_wh(&p), p.battery_wh, "{p:?}");
        }
    }

    #[test]
    fn the_soh_file_lies_next_to_the_charge_file() {
        let dir = std::env::temp_dir().join(format!("ev-soh-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let soc_file = dir.join("ev-soc").to_str().unwrap().to_string();
        let soh_path = dir.join("ev-soh");
        assert_eq!(soh_file(&soc_file).as_deref(), soh_path.to_str());
        assert_eq!(soh_file(""), None);

        let ne = EvProfile::from_params(Some(72.6), None, "metric", false).ioniq5();
        assert_eq!(read_soh(&ne, &soc_file), None);
        for (text, want) in [("94.0\n", Some(94)), ("100.0\n", Some(100)), ("0.0\n", None), ("255\n", None), ("", None)] {
            std::fs::write(&soh_path, text).unwrap();
            assert_eq!(read_soh(&ne, &soc_file), want, "{text:?}");
        }
        std::fs::write(&soh_path, "94.0\n").unwrap();
        let auto = EvProfile::from_params(None, None, "metric", false).ioniq5();
        assert_eq!(read_soh(&auto, &soc_file), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn ev_profile_auto_scales_peak_dc_watts_and_normalizes_plug_aliases() {
        let p53 = EvProfile::from_params(Some(53.0), None, "metric", false);
        assert_eq!(p53.battery_wh, 53_000);
        assert_eq!(p53.peak_dc_w, 180_000);
        assert_eq!(p53.plugs, "Combo2:180000,Mennekes:10900");

        let p64 = EvProfile::from_params(Some(64.0), None, "metric", false);
        assert_eq!(p64.battery_wh, 64_000);
        assert_eq!(p64.peak_dc_w, 100_000);

        let pnacs = EvProfile::from_params(Some(84.0), Some("NACS,J1772"), "imperial", false);
        assert_eq!(pnacs.battery_wh, 84_000);
        assert_eq!(pnacs.peak_dc_w, 235_000);
        assert_eq!(pnacs.dc_connector, 7); // NacsDc
        assert_eq!(pnacs.ac_connector, 2); // J1772
        assert!(pnacs.imperial_dte);
        assert_eq!(aa_ev_connectors(&pnacs.plugs), vec![14, 1]);

        // Live winter telemetry: outside -6 C (raw 34), battery -2 C (0xFE), HVAC on (0x383 d4=1),
        // BMS energy 35,000 Wh at 50% SoC -> auto-learns ~70,000 Wh usable pack capacity
        let p_auto = EvProfile::from_params(None, None, "metric", false);
        assert!(p_auto.auto_capacity);
        let mut tel = EvTelemetry::default();
        assert!(tel.apply_can_frame(false, false, 0x226, &[0, 0, 0, 34, 0, 0]));
        assert_eq!(tel.outside_temp_c, Some(-6.0));
        assert!(tel.apply_can_frame(false, false, 0x2FC, &[0, 0, (-2i8) as u8, 0, 0, 0, 0, 100]));
        assert_eq!(tel.battery_temp_c, Some(-2.0));
        let u_bytes = (17_500u16).to_le_bytes(); // * 2 = 35,000 Wh
        assert!(tel.apply_can_frame(false, false, 0x25C, &[0, 0, 0, 0, u_bytes[0], u_bytes[1]]));
        assert_eq!(tel.bms_energy_wh, Some(35_000));
        assert_eq!(tel.learned_capacity_wh, Some(70_000));
        assert!(tel.apply_can_frame(false, false, 0x383, &[0, 0, 0, 0x10, 0x01, 0, 0, 0]));
        assert_eq!(tel.hvac_on, Some(true));

        let st = status_value(&p_auto, &tel, None, None);
        assert_eq!(st["batteryMaxWh"], serde_json::json!(70_000));
        assert_eq!(st["batteryWh"], serde_json::json!(35_000));

        let snap_live = build_aa_ev_snapshot_bytes(&p_auto, &tel, None, None, 1);
        let mut tel_warm = tel.clone();
        tel_warm.outside_temp_c = Some(20.0);
        tel_warm.battery_temp_c = Some(22.0);
        tel_warm.hvac_on = Some(false);
        let snap_warm = build_aa_ev_snapshot_bytes(&p_auto, &tel_warm, None, None, 1);
        assert_ne!(snap_live, snap_warm, "live winter HVAC/temperature alters AA VehicleEnergyModelData");
    }

    /// Fields 1.5 (HVAC enum), 1.7 (outside C) and 1.8 (battery C) as they go to Google Maps.
    fn info_climate(model: &[u8]) -> (Option<u64>, Option<f32>, Option<f32>) {
        let info = match &decode_pb_fields(model)[0] {
            (1, PbVal::Bytes(b)) => decode_pb_fields(b),
            _ => panic!("field 1 must be submessage"),
        };
        let float = |id: u32| {
            info.iter().find(|(f, _)| *f == id).map(|(_, v)| match v {
                PbVal::Fixed32(a) => f32::from_le_bytes(*a),
                _ => panic!("1.{id} must be a float"),
            })
        };
        let hvac = info.iter().find(|(f, _)| *f == 5).map(|(_, v)| match v {
            PbVal::Varint(n) => *n,
            _ => panic!("1.5 must be a varint"),
        });
        (hvac, float(7), float(8))
    }

    #[test]
    fn unknown_temperatures_and_climate_state_are_not_sent_as_measurements() {
        let p = EvProfile::from_params(None, None, "metric", false);
        let send = |tel: &EvTelemetry| info_climate(&encode_aa_energy_model_live(&p, 30_000, 60_000, Some(tel)));

        let mut tel = EvTelemetry::default();
        assert_eq!(send(&tel), (Some(0), None, None));
        assert_eq!(info_climate(&encode_aa_energy_model(&p, 30_000)), (Some(0), None, None));

        // The outside temperature is not passed off as the pack's.
        assert!(tel.apply_can_frame(false, false, 0x226, &[0, 0, 0, 44, 0, 0]));
        assert_eq!(send(&tel), (Some(0), Some(4.0), None));

        assert!(tel.apply_can_frame(false, false, 0x2FC, &[0, 0, 7, 0, 0, 0, 0, 100]));
        assert!(tel.apply_can_frame(false, false, 0x383, &[0, 0, 0, 0, 2, 0, 0, 0]));
        assert_eq!(send(&tel), (Some(1), Some(4.0), Some(7.0)));
        assert!(tel.apply_can_frame(false, false, 0x384, &[0, 0, 0, 3, 0, 0, 0, 0]));
        assert_eq!(send(&tel), (Some(2), Some(4.0), Some(7.0)));

        // A quiet bus: unknown again, while the charge stays.
        assert!(tel.forget_live_climate());
        assert_eq!(send(&tel), (Some(0), None, None));
        assert_eq!(tel.soc_pct, Some(50.0));
        assert!(!tel.forget_live_climate());
    }

    /// Field 6 as Google Maps reads it: (seconds from now, W) per entry.
    fn aux_by_time(model: &[u8]) -> Vec<(u64, u64)> {
        decode_pb_fields(model)
            .into_iter()
            .filter(|(f, _)| *f == 6)
            .map(|(_, v)| {
                let PbVal::Bytes(b) = v else { panic!("field 6 must be a submessage") };
                match &decode_pb_fields(b)[..] {
                    [(1, PbVal::Varint(sec)), (3, PbVal::Bytes(w))] => (*sec, unwrap_u64(w)),
                    _ => panic!("field 6 must hold a time (1) and a power (3)"),
                }
            })
            .collect()
    }

    // From an IONIQ 5 (NE, MY22) recording: climate 620 W, 12 V 430 W, battery heater 4.7 kW and off
    const CLIMATE_620W: [u8; 8] = [0x1F, 0, 0, 0, 0xF0, 0x01, 0, 0];
    const DCDC_430W: [u8; 8] = [0, 0x95, 0x2B, 0x2B, 0x6E, 0x07, 0, 0x95];
    const HEATER_ON: [u8; 8] = [0, 0xB4, 0x2F, 0, 0, 0x80, 0xB4, 0x70];
    const HEATER_OFF: [u8; 8] = [0, 0xB4, 0, 0, 0, 0x80, 0xB4, 0x70];

    #[test]
    fn ioniq5_sends_the_measured_auxiliary_power_and_returns_to_the_curve() {
        let p = EvProfile::from_params(None, None, "metric", false);
        let send = |tel: &EvTelemetry| encode_aa_energy_model_live(&p, 30_000, 60_000, Some(tel));
        let t0 = Instant::now();
        let mut aux = AuxPower::default();
        let mut tel = EvTelemetry { is_ioniq5: true, outside_temp_c: Some(5.0), ..Default::default() };
        assert!(aux_by_time(&send(&tel)).is_empty());

        // Climate power alone: not a total yet, but the climate is on.
        assert!(aux.apply_can_frame(&mut tel, 0x092, &CLIMATE_620W, t0));
        assert_eq!((tel.aux_w, tel.hvac_on), (None, Some(true)));
        assert!(aux.apply_can_frame(&mut tel, 0x257, &DCDC_430W, t0));
        assert_eq!(tel.aux_w, Some(1_100)); // 1050 W
        assert_eq!(aux_by_time(&send(&tel)), [(0, 1_100), (900, 925)]);
        assert_eq!(aux_by_temp(&send(&tel)).len(), 7, "the curve stays as the fallback");

        assert!(aux.apply_can_frame(&mut tel, 0x25D, &HEATER_ON, t0));
        assert_eq!(aux_by_time(&send(&tel)), [(0, 5_800), (900, 3_275), (1_800, 925)]);
        assert!(aux.apply_can_frame(&mut tel, 0x25D, &HEATER_OFF, t0));
        assert_eq!(aux_by_time(&send(&tel)), [(0, 1_100), (900, 925)]);

        // Without an outside temperature there is no point on the curve to return to.
        tel.outside_temp_c = None;
        assert_eq!(aux_by_time(&send(&tel)), [(0, 1_100), (900, 1_100)]);

        // A quiet bus: unknown again.
        assert!(aux.apply_can_frame(&mut tel, 0x25D, &HEATER_ON, t0));
        assert!(tel.forget_live_climate());
        assert!(aux_by_time(&send(&tel)).is_empty());
        assert!(!tel.forget_live_climate());

        // Other models: not checked, so only the curve.
        let mut other = EvTelemetry::default();
        for (id, data) in [(0x092, CLIMATE_620W), (0x257, DCDC_430W), (0x25D, HEATER_ON)] {
            assert!(!AuxPower::default().apply_can_frame(&mut other, id, &data, t0));
        }
        assert_eq!(other, EvTelemetry::default());
    }

    #[test]
    fn measured_auxiliary_power_is_smoothed_and_expires() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let climate = |w: u32| [0, 0, 0, 0, ((w / 20) << 4) as u8, (w / 20 >> 4) as u8, 0, 0];
        let mut aux = AuxPower::default();
        let mut tel = EvTelemetry { is_ioniq5: true, ..Default::default() };
        let mut step = |tel: &mut EvTelemetry, s: u64, w: u32| {
            aux.apply_can_frame(tel, 0x257, &DCDC_430W, at(s)) | aux.apply_can_frame(tel, 0x092, &climate(w), at(s))
        };
        assert!(step(&mut tel, 0, 620));
        // A 10 s peak does not get through, a lasting change does, in steps.
        for s in 1..=10 {
            assert!(!step(&mut tel, s, 2_620), "{s} s");
        }
        let sent = (11..=300).filter(|&s| step(&mut tel, s, 2_620)).count();
        assert!((3..=5).contains(&sent), "{sent}");
        assert!((2_600..=3_100).contains(&tel.aux_w.unwrap()));
        // DC/DC goes on without the climate frame: no total any more.
        assert!(!aux.apply_can_frame(&mut tel, 0x257, &DCDC_430W, at(329)));
        assert!(aux.apply_can_frame(&mut tel, 0x257, &DCDC_430W, at(330)));
        assert_eq!(tel.aux_w, None);
        // Out of range
        assert!(!aux.apply_can_frame(&mut tel, 0x092, &[0xFF; 8], at(331)));
        assert!(!aux.apply_can_frame(&mut tel, 0x25D, &[0xFF; 8], at(331)));
        assert_eq!((tel.aux_w, tel.battery_heater_w), (None, 0));
    }

    #[test]
    fn real_ioniq6_auxiliary_power_and_temperatures() {
        // IONIQ 6 drive, 2026-12-24: climate 340 W and 12 V 340 W on can1, 13.5 C outside, battery 14 C
        let t0 = Instant::now();
        let mut aux = AuxPower::default();
        let mut tel = EvTelemetry::default();
        assert!(aux.apply_can_frame(&mut tel, 0x8240_9002, &[0x0D, 0x40, 0, 0, 0x10, 0x01, 0, 0], t0));
        assert_eq!((tel.aux_w, tel.hvac_on), (None, Some(true)));
        assert!(aux.apply_can_frame(&mut tel, 0x8942_5502, &[0, 0x8D, 0x39, 0x22, 0x7D, 0x07, 0, 0x8D], t0));
        assert_eq!(tel.aux_w, Some(700));

        // Battery heater from the captures of 2026-12-25: on, the can0 copy, off
        assert!(aux.apply_can_frame(&mut tel, 0x8942_5A03, &[0, 0xC8, 0x37, 0, 0, 0x80, 0xC0, 0x71], t0));
        assert_eq!((tel.battery_heater_w, tel.aux_w), (5_500, Some(700)));
        assert!(!aux.apply_can_frame(&mut tel, 0x8942_5A03, &[0, 0, 0x37, 0, 0, 0x80, 0, 0], t0));
        assert!(aux.apply_can_frame(&mut tel, 0x8942_5A03, &[0, 0xC8, 0, 0x11, 0, 0x80, 0xC0, 0x71], t0));
        assert_eq!(tel.battery_heater_w, 0);

        assert!(tel.apply_can_frame(false, false, 0x8882_2501, &[0x85, 0x9B, 0x34, 0x36, 0xAD, 0xD1, 0xFF, 0x41]));
        assert_eq!(tel.outside_temp_c, Some(14.0));
        let outside = [0x6D, 0x7C, 0xFF, 0x01, 0x01, 0x5A, 0x69, 0xFF];
        assert!(tel.apply_can_frame(false, false, 0x8C43_1A02, &outside));
        assert_eq!(tel.outside_temp_c, Some(13.5));

        let battery = |raw: u8| [raw, 0x0E, 0x0E, 0, 0x20, 0, 0x34, 0x6C];
        let can0 = [0, 0, 0, 0, 0x21, 0, 0, 0];
        assert!(!tel.apply_can_frame(false, false, 0x8541_5002, &can0));
        assert!(tel.apply_can_frame(false, false, 0x8541_5002, &battery(14)));
        assert_eq!(tel.battery_temp_c, Some(14.0));
        for same in [battery(13), battery(15), battery(0), can0] {
            assert!(!tel.apply_can_frame(false, false, 0x8541_5002, &same));
        }
        for (raw, want) in [(16, 16.0), (2, 2.0), (0, 0.0), (0xFE, -2.0)] {
            assert!(tel.apply_can_frame(false, false, 0x8541_5002, &battery(raw)));
            assert_eq!(tel.battery_temp_c, Some(want));
            assert!(!tel.apply_can_frame(false, false, 0x8541_5002, &can0));
        }

        // Not checked on a 2D car
        let mut inster = EvTelemetry::default();
        inster.apply_can_frame(true, false, 0x8C43_1A02, &outside);
        inster.apply_can_frame(true, false, 0x8541_5002, &battery(14));
        assert_eq!(inster, EvTelemetry::default());
    }

    #[test]
    fn aux_curve_between_and_beyond_its_points() {
        for (t, w) in [(-30.0, 2_800), (-20.0, 2_800), (5.0, 925), (20.0, 400), (35.0, 1_375), (40.0, 1_800), (50.0, 1_800)] {
            assert_eq!(aux_curve_w(t), w, "{t}");
        }
    }

    #[test]
    fn ioniq5_takes_the_outside_temperature_from_31c_and_others_keep_226() {
        // From an IONIQ 5 (NE, MY22) recording: 0x31C d0 = 91 -> 4.5 C, 0x226 d3 = 45 -> 5 C
        let f31c = [0x5B, 0x7F, 0x00, 0x01, 0x01, 0x54, 0x6C, 0xFF];
        let f226 = [0x13, 0xDB, 0xC5, 0x2D, 0x81, 0x50, 0x38, 0x41];

        let mut ne = EvTelemetry { is_ioniq5: true, ..Default::default() };
        assert!(ne.apply_can_frame(false, false, 0x226, &f226));
        assert_eq!(ne.outside_temp_c, Some(5.0));
        assert!(ne.apply_can_frame(false, false, 0x31C, &f31c));
        assert_eq!(ne.outside_temp_c, Some(4.5));
        ne.apply_can_frame(false, false, 0x226, &f226);
        assert_eq!(ne.outside_temp_c, Some(4.5));
        assert_eq!(ne.range_km, Some(129), "0x226 still carries the range");
        for bad in [0x00, 0x01, 0xCB, 0xFF] {
            assert!(!ne.apply_can_frame(false, false, 0x31C, &[bad, 0, 0, 0, 0, 0, 0, 0]));
        }
        // After a quiet bus either frame may be the first one back.
        assert!(ne.forget_live_climate());
        assert!(ne.apply_can_frame(false, false, 0x226, &f226));
        assert_eq!(ne.outside_temp_c, Some(5.0));

        let mut other = EvTelemetry::default();
        assert!(!other.apply_can_frame(false, false, 0x31C, &f31c));
        assert!(other.apply_can_frame(false, false, 0x226, &f226));
        assert_eq!(other.outside_temp_c, Some(5.0));

        for (vbt, ssid, want) in [
            (Some("IONIQ 5"), "Hyundai-CarPlay", true),
            (Some("Hyundai Ioniq-5 N"), "x", true),
            (None, "IONIQ5-CarPlay", true),
            (None, "Hyundai-CarPlay", false), // unknown car: `Conf::name` would say "Ioniq 5"
            (Some("EV6"), "IONIQ5-CarPlay", false),
            (Some("IONIQ 6 (2025)"), "x", false),
            (None, "IONIQ6-CarPlay", false),
        ] {
            assert_eq!(is_ioniq5(vbt, ssid), want, "{vbt:?} {ssid:?}");
        }
    }

    #[test]
    fn auto_capacity_preserves_235kw_on_72_6kwh_usable_66kwh_and_honors_explicit_plugs() {
        let extract_max_dc_w = |model: &[u8]| -> u64 {
            let top = decode_pb_fields(model);
            let f4 = top
                .iter()
                .find(|(id, _)| *id == 4)
                .and_then(|(_, v)| match v {
                    PbVal::Bytes(b) => Some(decode_pb_fields(b)),
                    _ => None,
                })
                .expect("Field 4 charging curve");
            f4.into_iter()
                .filter_map(|(_, pv)| match pv {
                    PbVal::Bytes(b) => {
                        let pt = decode_pb_fields(b);
                        pt.into_iter().find_map(|(k, v)| match (k, v) {
                            (2, PbVal::Varint(w)) => Some(w),
                            _ => None,
                        })
                    }
                    _ => None,
                })
                .max()
                .unwrap_or(0)
        };

        // 2022 EU IONIQ 5 72.6 kWh nominal with auto_capacity:
        // keeps 235 kW across both ~66 kWh and cold/low-SoC 57.2 kWh learned `0x25C` capacity!
        let p_auto = EvProfile::from_params(None, None, "metric", false);
        assert!(p_auto.auto_capacity && !p_auto.explicit_peak_dc);
        let model_66 = encode_aa_energy_model_live(&p_auto, 33_000, 66_000, None);
        assert_eq!(extract_max_dc_w(&model_66), 235_000);
        let model_57 = encode_aa_energy_model_live(&p_auto, 20_000, 57_200, None);
        assert_eq!(extract_max_dc_w(&model_57), 235_000);

        // Explicit Standard Range 53 kWh / 58 kWh preset -> 180 kW regardless of learned usable Wh
        let p_53 = EvProfile::from_params(Some(53.0), None, "metric", false);
        let model_50 = encode_aa_energy_model_live(&p_53, 25_000, 50_500, None);
        assert_eq!(extract_max_dc_w(&model_50), 180_000);

        // 2D Hyundai Inster with auto_capacity -> 85 kW
        let p_2d = EvProfile::from_params(None, None, "metric", true);
        let model_2d = encode_aa_energy_model_live(&p_2d, 22_000, 46_000, None);
        assert_eq!(extract_max_dc_w(&model_2d), 85_000);

        // Explicit ev_plugs wattage must always win even when auto_capacity is true
        let p_explicit_235 =
            EvProfile::from_params(None, Some("Combo2:235000,Mennekes:10900"), "metric", false);
        assert!(p_explicit_235.auto_capacity && p_explicit_235.explicit_peak_dc);
        assert_eq!(
            extract_max_dc_w(&encode_aa_energy_model_live(&p_explicit_235, 33_000, 66_000, None)),
            235_000
        );

        let p_explicit_100 =
            EvProfile::from_params(None, Some("Combo2:100000,Mennekes:10900"), "metric", false);
        assert!(p_explicit_100.explicit_peak_dc);
        assert_eq!(
            extract_max_dc_w(&encode_aa_energy_model_live(&p_explicit_100, 33_000, 74_000, None)),
            100_000
        );
    }

    #[test]
    fn real_ioniq6_ac_charging_does_not_flip() {
        // IONIQ 6 at an AC charger, 2026-12-25: data[4] of 0x0C83_2001 stays 0
        let bms = |on: u8| [0x32, 0xEF, 0x14, 0x44, 0, 0x04, on, 0x7F];
        let obc = |ac: u8| [0xA5, 0x54, 0x5E, ac, 0, 0, 0, 0x40];
        let power = |w: u8| [0x40, 0, 0, w, 0x89, 0x28, 0x07, 0x07];
        let state = |tel: &EvTelemetry| (tel.is_charging(), tel.ac_charging);
        let mut tel = EvTelemetry::default();

        // Plugged in: the charger frames come first
        tel.apply_can_frame(false, false, 0x8C83_2001, &bms(0));
        for (id, data) in [
            (0x8C83_2501, [0, 0, 0, 0x14, 0, 0, 0, 0]),
            (0x8EC3_B501, obc(0x2B)),
            (0x8EC3_B502, power(1)),
            (0x8C83_2001, bms(0)),
        ] {
            tel.apply_can_frame(false, false, id, &data);
            assert_eq!(state(&tel), (false, false), "{id:X}");
        }
        // Charging
        tel.apply_can_frame(false, false, 0x8C83_2001, &bms(1));
        let eu = test_profile(false, BATTERY_WH, PLUGS, false);
        assert_ne!(status_value(&eu, &tel, None, None)["activeConnector"], serde_json::json!(1), "not DC yet");
        tel.apply_can_frame(false, false, 0x8EC3_B501, &obc(0x2B));
        for _ in 0..3 {
            for (id, data) in [(0x8C83_2001, bms(1)), (0x8EC3_B502, power(0x5B)), (0x8EC3_B501, obc(0x30))] {
                tel.apply_can_frame(false, false, id, &data);
                assert_eq!(state(&tel), (true, true), "{id:X}");
            }
        }
        // Stopped: the charger frames follow later
        for (id, data) in [(0x8C83_2001, bms(0)), (0x8EC3_B501, obc(0x30)), (0x8EC3_B501, obc(0))] {
            tel.apply_can_frame(false, false, id, &data);
            assert_eq!(state(&tel), (false, false), "{id:X}");
        }
    }

    #[test]
    fn canfd_29bit_unplugged_09425a02_does_not_flap_charging_when_0c832001_says_idle() {
        let mut tel = EvTelemetry::default();
        // Unplugged IONIQ 6 at 91.5% SoC: 0x0C83_2001 reports bms_chg == false
        assert!(tel.apply_can_frame(false, false, 0x0C83_2001, &[0, 0, 0, 0, 0x00, 0, 0, 183]));
        assert_eq!(tel.charging, Some(false));
        assert!(!tel.is_charging());

        // 30 ms later 0x0942_5A02 arrives with d[0] = 0x10 while unplugged: must NOT flap chg=true!
        assert!(!tel.apply_can_frame(false, false, 0x0942_5A02, &[0x10, 0, 0, 0, 0, 0, 0, 0]));
        assert!(!tel.dc_charging);
        assert!(!tel.is_charging());

        // When actually DC fast-charging, 0x0C83_2001 sets bms_chg == true and 0x0942_5A02 sets dc_charging == true
        assert!(tel.apply_can_frame(false, false, 0x0C83_2001, &[0, 0, 0, 0, 0x04, 0, 0, 183]));
        assert!(tel.apply_can_frame(false, false, 0x0942_5A02, &[0x10, 0, 0, 0, 0, 0, 0, 0]));
        assert!(tel.dc_charging && tel.is_charging());
    }

    #[test]
    fn apple_maps_0xa101_scales_charging_axis_to_learned_max_wh_without_short_trip_offset() {
        // Issue #29 (2022 Kia EV6 77.4 kWh AWD): 68.0% SoC, BMS remaining energy 47,858 Wh
        // -> learned usable capacity ~70,379 Wh quantized to 70,500 Wh.
        let p_auto = EvProfile::from_params(None, None, "metric", false);
        let models = EvModels::for_profile(&p_auto);
        let mut tel = EvTelemetry::default();
        assert!(tel.apply_can_frame(false, false, 0x2FC, &[0, 0, 15, 0, 0, 0, 0, 136])); // 68.0%
        let u_bytes = (23_929u16).to_le_bytes(); // * 2 = 47,858 Wh
        assert!(tel.apply_can_frame(false, false, 0x25C, &[0, 0, 0, 0, u_bytes[0], u_bytes[1]]));

        let st = status_value(&p_auto, &tel, None, Some(244));
        let cap_wh = st["batteryMaxWh"].as_u64().unwrap() as u32;
        let wh = st["batteryWh"].as_u64().unwrap() as u32;
        let e3 = st["batteryPercentE3"].as_u64().unwrap() as u32;
        assert_eq!(cap_wh, 70_500);
        assert_eq!(e3, 68_000);
        assert_eq!(wh, 47_940); // exact 68.000% of 70,500 Wh

        // Build synthetic 0xA101 carrying param 22 (wh), 23 (cap_wh), 24 (e3)
        let mut pkt = vec![0x40, 0x40, 0, 0, 0xA1, 0x01];
        put_param(&mut pkt, 22, &wh.to_be_bytes());
        put_param(&mut pkt, 23, &cap_wh.to_be_bytes());
        put_param(&mut pkt, 24, &e3.to_be_bytes());
        let len = pkt.len() as u16;
        pkt[2..4].copy_from_slice(&len.to_be_bytes());

        let out = with_models_for(&models, pkt);
        let chg_bytes = split_params(&out[6..])
            .into_iter()
            .find_map(|(id, v)| (id == CHARGING_MODEL).then_some(v))
            .expect("param 26 CHARGING_MODEL");
        let chg_str = std::str::from_utf8(&chg_bytes[..chg_bytes.len() - 1]).unwrap();
        let chg_json = serde_json_value(chg_str);
        let axis = chg_json["vehicle_parameters"]["vehicle_energy_axis_wh"]
            .as_array()
            .unwrap();
        assert_eq!(
            axis.last().unwrap().as_u64(),
            Some(u64::from(cap_wh)),
            "CHARGING_MODEL max Wh must match param 23 batteryMaxWh so Apple Maps does not start 6% low"
        );
    }

    #[test]
    fn ev6_issue57_linear_energy_w_per_h_stabilized_capacity_and_ambient_aux_power() {
        // Reproduces Issue #57 (2022 Kia EV6 AWD 77.4 kWh, 12 C outside, 7.28 km drive from
        // 59.0% -> 58.5% -> 58.0% -> 57.5% Display SoC with continuous 0x25C 2 Wh ticks):
        // 1) `energy_w_per_h` maps linear `batteryWh` (57% * cap_wh) to 57.00% (never +1.3..+1.5% high),
        //    so with 1.1 km (~230 Wh) left at 57% cluster SoC, Apple Maps predicts 56.67% -> 57% (never 59%).
        // 2) `effective_capacity_wh` latches cleanly at 70,000 Wh without chattering 70,000 <-> 69,500 Wh
        //    or jumping `batteryWh` upwards mid-drive as `0x25C` drains within a 0.5% SoC step.
        // 3) Live `outsideTemperature` (param 4 = 12 C) and ambient `vehicle_auxiliary_power_w` (600.0 W)
        //    are populated in `0xA101`.
        let p_auto = EvProfile::from_params(None, None, "metric", false);
        let models = EvModels::for_profile(&p_auto);
        let mut tel = EvTelemetry::default();

        // 12 C outside from 0x226 (raw = 12 + 40 = 52)
        assert!(tel.apply_can_frame(false, false, 0x226, &[0, 0, 0, 52, 208, 1 << 4]));
        assert_eq!(tel.outside_temp_c, Some(12.0));
        assert_eq!(carplay_aux_power_w(&tel), 600);
        models.set_aux_power_w(carplay_aux_power_w(&tel));

        // Drive trace from 59.0% down to 57.5% with intra-step 0x25C drain across the old 69,750 Wh boundary
        let trace: &[(u8, &[u32])] = &[
            (118, &[41_300, 41_150, 41_010]), // 59.0% (41,010 / 0.59 = 69,508 Wh intra-step)
            (117, &[40_950, 40_800, 40_610]), // 58.5% (40,610 / 0.585 = 69,419 Wh intra-step)
            (116, &[40_600, 40_420, 40_260]), // 58.0% (40,260 / 0.58 = 69,414 Wh intra-step)
            (115, &[40_250, 40_050, 39_910]), // 57.5% (39,910 / 0.575 = 69,409 Wh intra-step)
        ];

        let mut prev_wh = u32::MAX;
        for &(raw_soc_half, wh_samples) in trace {
            tel.apply_can_frame(false, false, 0x2FC, &[0, 0, 12, 0, 0, 0, 0, raw_soc_half]);
            for &bms_wh in wh_samples {
                let u = ((bms_wh / 2) as u16).to_le_bytes();
                tel.apply_can_frame(false, false, 0x25C, &[0, 0, 0, 0, u[0], u[1]]);
                let st = status_value(&p_auto, &tel, None, Some(203));
                assert_eq!(
                    st["batteryMaxWh"].as_u64(),
                    Some(70_000),
                    "batteryMaxWh must stay rock-solid at 70,000 Wh across 0.5% SoC steps (bms_wh={bms_wh})"
                );
                assert_eq!(st["outsideTemperature"].as_i64(), Some(12));
                let sent_wh = st["batteryWh"].as_u64().unwrap() as u32;
                assert!(
                    sent_wh <= prev_wh,
                    "batteryWh must never jump upwards while discharging ({prev_wh} -> {sent_wh})"
                );
                prev_wh = sent_wh;
            }
        }

        // At 57.5% raw (57% cluster) with 1.1 km (~230 Wh) left:
        let st_57 = status_value(&p_auto, &tel, None, Some(203));
        assert_eq!(st_57["batteryPercentE3"].as_u64(), Some(57_000));
        assert_eq!(st_57["batteryWh"].as_u64(), Some(39_900));

        let mut vs = VehicleStatus::default();
        vs.merge(&st_57);
        let frame = with_models_for(
            &models,
            vs.update(Fuels { electric: true, ..Default::default() }).encode(),
        );
        let decoded = VehicleStatusUpdate::decode(&frame).unwrap();
        assert_eq!(decoded.outside_temperature, Some(12));

        let p = params(&frame);
        let chg_bytes = &p.iter().find(|(id, _)| *id == CHARGING_MODEL).unwrap().1;
        let chg_json = serde_json_value(std::str::from_utf8(&chg_bytes[..chg_bytes.len() - 1]).unwrap());
        let wph: Vec<f64> = chg_json["vehicle_parameters"]["energy_w_per_h"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_f64().unwrap())
            .collect();
        assert_eq!(wph.len(), 21);
        assert_eq!(wph[0], 0.0);
        assert_eq!(wph[11], 38_500.0); // exact 55% of 70,000 Wh
        assert_eq!(wph[12], 42_000.0); // exact 60% of 70,000 Wh
        assert_eq!(wph[20], 70_000.0); // exact 100% of 70,000 Wh

        // Interpolate arrival Wh (39,900 - 230 = 39,670 Wh) on `energy_w_per_h` [55%..60%]:
        let arrival_wh = 39_900.0 - 230.0;
        let arrival_pct = 55.0 + 5.0 * (arrival_wh - wph[11]) / (wph[12] - wph[11]);
        assert!(
            (arrival_pct - 56.671).abs() < 0.05 && arrival_pct.round() == 57.0,
            "expected ~56.67% (rounds to 57%, never >57%), got {arrival_pct:.3}%"
        );

        let con_bytes = &p.iter().find(|(id, _)| *id == CONSUMPTION_MODEL).unwrap().1;
        let con_json = serde_json_value(std::str::from_utf8(&con_bytes[..con_bytes.len() - 1]).unwrap());
        assert_eq!(con_json["vehicle_parameters"]["vehicle_auxiliary_power_w"], 600.0);
    }

    #[test]
    fn veh09_veh14_veh21_can08_guards() {
        // VEH-09: 0% SoC on 0x0BC2_FA02 / 0x2FC / 0x55D rejected unless previous SoC <= 1.0%
        let mut tel = EvTelemetry::default();
        assert!(!tel.apply_can_frame(false, false, 0x0BC2_FA02, &[0, 0, 20, 22, 0, 0, 0, 0]));
        assert_eq!(tel.soc_pct, None);
        assert!(tel.apply_can_frame(false, false, 0x0BC2_FA02, &[0, 0, 20, 22, 0, 0, 0, 2])); // 1.0%
        assert_eq!(tel.soc_pct, Some(1.0));
        assert!(tel.apply_can_frame(false, false, 0x0BC2_FA02, &[0, 0, 20, 22, 0, 0, 0, 0]));
        assert_eq!(tel.soc_pct, Some(0.0));

        let mut tel_2d = EvTelemetry::default();
        assert!(!tel_2d.apply_can_frame(true, false, 0x55D, &[0, 0, 0, 0, 0, 0, 0]));
        assert_eq!(tel_2d.soc_pct, None);
        assert!(tel_2d.apply_can_frame(true, false, 0x55D, &[0, 0, 0, 0, 0, 0, 1])); // 0.5%
        assert!(tel_2d.apply_can_frame(true, false, 0x55D, &[0, 0, 0, 0, 0, 0, 0]));
        assert_eq!(tel_2d.soc_pct, Some(0.0));

        // VEH-14: Profile::Unknown subscribes to both 2D and 3Gen CAN IDs and accepts 0x55D fallback
        let unk_ids = can_filter_ids(false, crate::hud::Profile::Unknown);
        assert!(unk_ids.contains(&0x55D) && unk_ids.contains(&0x56A) && unk_ids.contains(&0x5AE));
        assert!(unk_ids.contains(&0x2FC) && unk_ids.contains(&0x0BC2_FA02));
        let gen3_ids = can_filter_ids(false, crate::hud::Profile::Gen3);
        assert!(!gen3_ids.contains(&0x55D));
        let mut tel_unk = EvTelemetry::default();
        assert!(tel_unk.apply_can_frame_with_fallback(false, true, false, 0x55D, &[0, 0, 0, 0, 0, 0, 120]));
        assert_eq!(tel_unk.soc_pct, Some(60.0));

        // VEH-21: hud_units aliases (e.g. "miles", "yd", "uk") resolve imperial_dte via Units::parse
        assert!(EvProfile::from_params(None, None, "miles", false).imperial_dte);
        assert!(EvProfile::from_params(None, None, "imperial", false).imperial_dte);
        assert!(!EvProfile::from_params(None, None, "metric", false).imperial_dte);

        // CAN-08: push_deadline anchors on dirty_since and never slides forward on later ticks
        let t0 = tokio::time::Instant::now();
        let t1 = t0 + Duration::from_secs(1);
        let dl0 = compute_push_deadline(true, None, None, Some(t0), t0);
        let dl1 = compute_push_deadline(true, None, None, Some(t0), t1);
        assert_eq!(dl0, Some(t0 + FOLLOW_EVERY));
        assert_eq!(dl1, dl0, "push_deadline must stay anchored to dirty_since");
        assert_eq!(compute_push_deadline(false, None, None, None, t1), None);
    }

    fn serde_json_value(s: &str) -> serde_json::Value {
        serde_json::from_str(s).unwrap()
    }
}
