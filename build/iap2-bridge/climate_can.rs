// climate_can.rs - the car's real climate settings and vehicle telemetry, read from the CAN frames
// the head unit receives.
//
// LISTENS ONLY: the socket is never written to, and the kernel filter lets through only the frame IDs
// listed below.
//
// Supports both 29-bit CAN-FD sub-frame IDs (IONIQ 6, key << 8 | chunk) and 11-bit standard CAN IDs
// (IONIQ 5, EV6, Elantra, Inster):
//   0E038001 / 0x380  3.0 8 driver C  5.0 8 passenger C   (4 and 6: Fahrenheit)  7.0 2 display state
//   0E038201 / 0x382  3.0 4 vent mode  5.0 2 unit  5.2 2 AUTO  6.0 2 A/C  6.2 2 intake
//   0E038301 / 0x383  3.4 2 SYNC  4.0 2 climate run state (1 = running, 2 = off)
//   0E038401 / 0x384  3.0 4 blower  4.4 2 driver only
//   0x496 driver seat, 0x475 passenger seat, 0x438 rear-left seat, 0x453 rear-right seat:  0.0 3 option  0.3 4 state
//   0x414  7.0 2 rear defogger relay, 1 = on (from AppVH's IntelIcu05)
//   0x418  1.2 1 steering wheel heater, 1 = on
//   08822501 / 0x226  d3 - 40 outside C; d4..d5 (10 bits) cluster DTE fallback; d5.4 2 distance unit
//   0BC2FA02 / 0x2FC  d7 / 2 display SoC %; (11-bit 0x2FC: d2 signed i8 battery C)
//   0C832001          d7 / 2 BMS SoC % fallback; d4.2 1 BMS charging active
//   09425A02 / 0x25C  (11-bit 0x25C: d4..d5 LE * 2 energy Wh); d0.4 2 DC fast-charging state
//   0AC2B502 / 0x2B7  d0 | ((d1 & 7) << 8) GOM range km
//   08822502 / 0x227  d1..d3 LE u24 / 10.0 odometer km
//   0CC33503 / 0x338  d4 12 V auxiliary battery SoC %
//   0EC3B501 / 0EC3B502 / 0x326  AC / OBC charging state
//   2D platform (VH_SecondeLowCanParser, enabled only when set_is_2d(true)):
//     EV BMS: 0x55D SoC, 0x56A range/DC, 0x5AE chg.
//     Climate & body (Elantra CN7_PE, Inster, 2D Gen5W_L):
//       0x131 (DATC_PE_02)   0.0 8 driver C  4.0 8 passenger C  (2 and 6: Fahrenheit)
//       0x132 (DATC_PE_03)   0.0 4 vent mode  1.0 3 AUTO (0=off, 1..5=Low/Med/High)  2.0 2 A/C  3.4 3 OpSts  4.4 1 FrDef  7.0 4 blower
//       0x134 (DATC_PE_05)   3.0 4 SYNC (1 = on, 2 = off)
//       0x135 (DATC_PE_06)   0.4 2 TempDisp_Sts (0 = TypeA, 1 = TypeB)  0.6 2 intake (1 = recirc, 2 = fresh)
//       0x15E (GW_HU_PE_01)  7.0 2 rear defogger relay  7.2 2 steering wheel heater
//       0x19E (GW_HU_PE_08)  0.0 3 drv seat opt  0.4 4 drv seat state  1.0 3 pas seat opt  1.4 4 pas seat state
//     Petrol cars (Elantra CN7_PE), used once the engine's own 0x545 has been heard:
//       0x50C (can1)  d3 | ((d4 & 3) << 8) range km
//       0x383 (can1)  d3 / 2 - 40 outside C (on 3DHigh cars this id is climate, see above)
//       0x545 (can1)  d3 * 0.1015625 board voltage
//       0x56E (can0)  d1..d3 BE u24 / 10.0 odometer km
//       0x50C (can1)  ((d0 >> 6) | (d1 << 2)) / 10.0 average use, l/100 km
//       0x329 (can1)  d1 * 0.75 - 48 coolant C
//       0x111 (can1)  d4 - 40 gearbox oil C
//       0x1D5 (can0)  d6..d7 BE u16 km to the next service (sent once in some minutes)
//
// Firmware 260319 (Kia Sportage NQ5, combustion): the climate frames come under the 11-bit ids, bytes 0-2 zero, and
// only when something changes. The seats (0x496 / 0x475) and 0x414 are as above. What the other ids mean on that car
// is not known, so only those in KNOWN_260319 are read there.
use serde_json::{Map, Value, json};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

/// What each front seat has (driver, passenger): the car's SeatOptSta, numbered as the stock climate screen's
/// E_REAT_SEAT_OPTION. Not heard yet: heating only, so that no car is offered a ventilation it does not have.
/// Rear seats (`REAR_SEATS`: left, right from `0x438`/`0x453`) default to `0` (absent) so vehicles without
/// rear heated seats never show phantom rear seat controls in CarPlay.
const UNKNOWN: u8 = 7;
#[cfg(not(test))]
static NQ5_260319: AtomicBool = AtomicBool::new(false);
#[cfg(test)]
thread_local! { static NQ5_260319: std::cell::Cell<bool> = const { std::cell::Cell::new(false) } }

/// Is this /etc/version.txt of firmware 260319 (`5W.XXX.S5W_L.001.001.260319`)? It names no car: other cars have it too.
pub fn is_260319(version: &str) -> bool {
    version.lines().any(|l| l.trim_end().ends_with(".260319"))
}
/// The parent vehicle code AppLauncher starts the unit's programs with: 0x1A is the Sportage NQ5
pub fn is_nq5(code: &str) -> bool {
    code.trim().eq_ignore_ascii_case("0x1A")
}
pub fn set_nq5_260319(on: bool) {
    #[cfg(not(test))]
    NQ5_260319.store(on, Ordering::Relaxed);
    #[cfg(test)]
    NQ5_260319.with(|f| f.set(on));
}
pub fn nq5_260319() -> bool {
    #[cfg(not(test))]
    return NQ5_260319.load(Ordering::Relaxed);
    #[cfg(test)]
    NQ5_260319.with(std::cell::Cell::get)
}
/// Climate in both forms, seats, rear window, range / outside temperature and odometer
const KNOWN_260319: [u32; 13] = [
    0x0E03_8001, 0x0E03_8201, 0x0E03_8301, 0x0E03_8401, 0x380, 0x382, 0x383, 0x384, 0x496, 0x475, 0x414, 0x226, 0x227,
];
#[cfg(not(test))]
static SEATS: [AtomicU8; 2] = [AtomicU8::new(UNKNOWN), AtomicU8::new(UNKNOWN)];
#[cfg(not(test))]
static REAR_SEATS: [AtomicU8; 2] = [AtomicU8::new(0), AtomicU8::new(0)];
#[cfg(not(test))]
static IS_2D: AtomicBool = AtomicBool::new(false);
#[cfg(not(test))]
static IS_RHD: AtomicBool = AtomicBool::new(false);
#[cfg(test)]
thread_local! {
    static SEATS_TLS: std::cell::Cell<[u8; 2]> = const { std::cell::Cell::new([UNKNOWN, UNKNOWN]) };
    static REAR_SEATS_TLS: std::cell::Cell<[u8; 2]> = const { std::cell::Cell::new([0, 0]) };
    static IS_2D_TLS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static IS_RHD_TLS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub fn set_is_2d(on: bool) {
    #[cfg(not(test))]
    IS_2D.store(on, Ordering::Relaxed);
    #[cfg(test)]
    IS_2D_TLS.with(|c| c.set(on));
}

pub fn is_2d() -> bool {
    #[cfg(not(test))]
    {
        IS_2D.load(Ordering::Relaxed)
    }
    #[cfg(test)]
    {
        IS_2D_TLS.with(|c| c.get())
    }
}

#[cfg(test)]
pub fn with_2d_for_test<R>(on: bool, f: impl FnOnce() -> R) -> R {
    let prev = is_2d();
    set_is_2d(on);
    let out = f();
    set_is_2d(prev);
    out
}

pub fn set_rhd(on: bool) {
    #[cfg(not(test))]
    IS_RHD.store(on, Ordering::Relaxed);
    #[cfg(test)]
    IS_RHD_TLS.with(|c| c.set(on));
}

pub fn is_rhd() -> bool {
    #[cfg(not(test))]
    {
        IS_RHD.load(Ordering::Relaxed)
    }
    #[cfg(test)]
    {
        IS_RHD_TLS.with(|c| c.get())
    }
}

/// On right-hand-drive vehicles (`AppProjection` sets `/info["rightHandDrive"] = true`),
/// iOS renders `"seat_front_right"` on the driver (right) side and `"seat_front_left"` on the
/// passenger (left) side, while Hyundai/Kia DATC (`0x380`/`0x4A0`) and USM (`0x496`/`0x475`/`0x4A2`)
/// always address driver vs passenger logically.
pub fn driver_layout_key() -> &'static str {
    if is_rhd() {
        "seat_front_right"
    } else {
        "seat_front_left"
    }
}

pub fn passenger_layout_key() -> &'static str {
    if is_rhd() {
        "seat_front_left"
    } else {
        "seat_front_right"
    }
}

/// (heating steps, ventilation steps)
pub fn seat_steps(option: u8) -> (i64, i64) {
    match option {
        0 => (0, 0),
        1 => (2, 0),
        2 => (3, 0),
        3 => (0, 2),
        4 => (0, 3),
        5 => (2, 2),
        6 => (3, 3),
        _ => (3, 0),
    }
}
pub fn seats() -> [u8; 2] {
    #[cfg(not(test))]
    {
        [SEATS[0].load(Ordering::Relaxed), SEATS[1].load(Ordering::Relaxed)]
    }
    #[cfg(test)]
    {
        SEATS_TLS.with(|c| c.get())
    }
}
/// true when this is news
pub fn set_seats(options: [u8; 2]) -> bool {
    let news = seats() != options;
    #[cfg(not(test))]
    {
        SEATS[0].store(options[0], Ordering::Relaxed);
        SEATS[1].store(options[1], Ordering::Relaxed);
    }
    #[cfg(test)]
    {
        SEATS_TLS.with(|c| c.set(options));
    }
    news
}
pub fn rear_seats() -> [u8; 2] {
    #[cfg(not(test))]
    {
        [REAR_SEATS[0].load(Ordering::Relaxed), REAR_SEATS[1].load(Ordering::Relaxed)]
    }
    #[cfg(test)]
    {
        REAR_SEATS_TLS.with(|c| c.get())
    }
}
/// true when this is news
pub fn set_rear_seats(options: [u8; 2]) -> bool {
    // 260319: their frames are not read there, so no row for what an older version once kept
    let options = if nq5_260319() { [0, 0] } else { options };
    let news = rear_seats() != options;
    #[cfg(not(test))]
    {
        REAR_SEATS[0].store(options[0], Ordering::Relaxed);
        REAR_SEATS[1].store(options[1], Ordering::Relaxed);
    }
    #[cfg(test)]
    {
        REAR_SEATS_TLS.with(|c| c.set(options));
    }
    news
}
/// for LIVI's seat services (gen_vspi.sh): 1025 driver, 1029 passenger, 1065 rear left, 1069 rear right
fn service_steps(iid: i64) -> (i64, i64) {
    match iid {
        1025 => seat_steps(seats()[0]),
        1029 => seat_steps(seats()[1]),
        1065 => match rear_seats()[0] {
            o @ 1..=6 => seat_steps(o),
            _ => (0, 0),
        },
        1069 => match rear_seats()[1] {
            o @ 1..=6 => seat_steps(o),
            _ => (0, 0),
        },
        _ => (0, 0),
    }
}
pub fn has_seat(iid: i64) -> bool {
    service_steps(iid) != (0, 0)
}
pub fn seat_lowest(iid: i64) -> f64 {
    -service_steps(iid).1 as f64
}
pub fn seat_highest(iid: i64) -> f64 {
    service_steps(iid).0 as f64
}

/// Canonical slot IDs used by `dump()` / `dump_kept()`.
/// Slots 0..=15 cover 3Gen (both 29-bit and 11-bit); slots 16..=18 cover 2D EV frames;
/// slots 19..=24 cover 2D (`VH_SecondeLowCanParser`) climate and seat/defog/wheel frames;
/// slots 25..=31 cover 2D petrol telemetry; slots 32..=33 cover 3Gen rear seats (`0x438`, `0x453`).
const SLOT_COUNT: usize = 34; // live_mask is a u64
pub const IDS: [u32; SLOT_COUNT] = [
    0x0E03_8001, // 0: climate temperatures (also 0x380)
    0x0E03_8201, // 1: vent mode, AUTO, A/C, intake (also 0x382)
    0x0E03_8301, // 2: SYNC + run state (also 0x383)
    0x0E03_8401, // 3: blower (also 0x384)
    0x496,       // 4: driver seat
    0x475,       // 5: passenger seat
    0x414,       // 6: rear window defogger
    0x418,       // 7: steering wheel heater
    0x226,       // 8: outside temperature + cluster DTE (also 0x0882_2501)
    0x2FC,       // 9: display SoC + 11-bit battery temperature (also 0x0BC2_FA02)
    0x0C83_2001, // 10: 29-bit BMS SoC fallback + BMS charging bit
    0x25C,       // 11: 11-bit energy Wh + DC charging bit (also 0x0942_5A02)
    0x2B7,       // 12: GOM range km (also 0x0AC2_B502)
    0x227,       // 13: odometer km (also 0x0882_2502)
    0x338,       // 14: 12 V auxiliary battery % (also 0x0CC3_3503)
    0x326,       // 15: AC / OBC charging status (also 0x0EC3_B501, 0x0EC3_B502, 0x0C83_2501)
    0x55D,       // 16: 2D (Inster) SoC
    0x56A,       // 17: 2D (Inster) range + DC charging
    0x5AE,       // 18: 2D (Inster) charging
    0x131,       // 19: 2D (DATC_PE_02) driver & passenger target temperatures
    0x132,       // 20: 2D (DATC_PE_03) vent mode, AUTO, A/C, OpSts, blower
    0x134,       // 21: 2D (DATC_PE_05) SYNC
    0x135,       // 22: 2D (DATC_PE_06) TempDisp_Sts + intake/recirculation
    0x15E,       // 23: 2D (GW_HU_PE_01) rear defogger + steering wheel heater
    0x19E,       // 24: 2D (GW_HU_PE_08) driver & passenger seat options + states
    0x50C,       // 25: 2D petrol range + average use
    0x383,       // 26: 2D petrol outside temperature
    0x545,       // 27: 2D petrol board voltage
    0x56E,       // 28: 2D petrol odometer
    0x329,       // 29: 2D petrol coolant temperature
    0x111,       // 30: 2D petrol gearbox temperature
    0x1D5,       // 31: 2D petrol km to service
    0x438,       // 32: rear-left seat (INTEL_RL_SHVU_01_200ms)
    0x453,       // 33: rear-right seat (INTEL_RR_SHVU_01_200ms)
];

/// Base 3Gen wire CAN IDs accepted by the kernel SocketCAN filter.
pub const FILTER_IDS: [u32; 32] = [
    0x0E03_8001,
    0x0E03_8201,
    0x0E03_8301,
    0x0E03_8401,
    0x380,
    0x382,
    0x383,
    0x384,
    0x496,
    0x475,
    0x438,
    0x453,
    0x414,
    0x418,
    0x226,
    0x0882_2501,
    0x2FC,
    0x0BC2_FA02,
    0x0541_5002,
    0x0C83_2001,
    0x25C,
    0x0942_5A02,
    0x2B7,
    0x0AC2_B502,
    0x227,
    0x0882_2502,
    0x338,
    0x0CC3_3503,
    0x326,
    0x0C83_2501,
    0x0EC3_B501,
    0x0EC3_B502,
];

/// Additional 2D (`VH_SecondeLowCanParser`) wire CAN IDs subscribed only when `is_2d()` is true.
pub const FILTER_2D_IDS: [u32; 15] = [
    0x55D, 0x56A, 0x5AE, 0x131, 0x132, 0x134, 0x135, 0x15E, 0x19E, 0x50C, 0x545, 0x56E,
    0x329, 0x111, 0x1D5,
];

/// Frames a 2D petrol car repeats about 10 times a second although their values change slowly:
/// one a second is enough, so that they do not keep waking the main loop.
pub fn is_chatty(id: u32) -> bool {
    is_2d() && matches!(id & 0x1FFF_FFFF, 0x50C | 0x383 | 0x545 | 0x329 | 0x111)
}

/// Quiet / event-driven climate & seat/defog/wheel slots persisted across reboots in
/// `/rw_data/om/iap2/vs_kept` (fast-changing odometer/range/outside-temp slots 8, 12, 13 are
/// intentionally excluded to avoid eMMC flash wear).
const KEPT_SLOTS: [usize; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 19, 20, 21, 22, 23, 24, 32, 33];

/// the blower's last step on the panel, as the car sends it
const BLOWER_MAX: u8 = 9;
const LO: f64 = 16.0;
const HI: f64 = 28.0;
const WH_PER_KM: f64 = 180.0;

#[derive(Clone, PartialEq, Debug)]
pub struct Frames {
    raw: [Option<[u8; 8]>; SLOT_COUNT],
    /// Bitmask of slots received live via `take()` (NEVER set by `load()` from disk cache).
    live_mask: u64,
    /// the set temperatures survive "climate off", which blanks them
    driver: Option<f64>,
    passenger: Option<f64>,
    /// the last temperature frame that was not blank
    shown: Option<[u8; 8]>,
    /// 2D (`0x131` `DATC_PE_02`) setpoints surviving "climate off" blanking
    driver_2d: Option<f64>,
    passenger_2d: Option<f64>,
    shown_2d: Option<[u8; 8]>,
    /// true when slot 9 came from 11-bit 0x2FC (which carries battery_c in d[2])
    slot9_has_temp: bool,
    /// true when slot 11 came from 11-bit 0x25C (which carries energy_wh in d[4..6])
    slot11_has_wh: bool,
    /// Live-only 29-bit IONIQ 6 HV battery min/max temperature (0x0541_5002 & 0x0BC2_FA02).
    /// Cleared by `forget_live()` on bus quiet and never persisted in `KEPT_SLOTS`.
    batt_min_c: Option<i8>,
    batt_max_c: Option<i8>,
}

impl Default for Frames {
    fn default() -> Self {
        Self {
            raw: [None; SLOT_COUNT],
            live_mask: 0,
            driver: None,
            passenger: None,
            shown: None,
            driver_2d: None,
            passenger_2d: None,
            shown_2d: None,
            slot9_has_temp: false,
            slot11_has_wh: false,
            batt_min_c: None,
            batt_max_c: None,
        }
    }
}

fn temperature(raw: u8) -> Option<f64> {
    match raw {
        1 => Some(LO),
        254 => Some(HI),
        6..=26 => Some(14.0 + f64::from(raw) / 2.0),
        _ => None,
    }
}

/// 2D (`VH_SecondeLowCanParser` + `QHMI_TextTempSliderBar.qml`) Celsius conversion:
/// `CF_Datc_TempDisp_Sts == 1` (Type B, EU 17.0..27.0 C): `1..=5 => LO`, `6..=26 => 14 + raw*0.5`, `27..=254 => HI`.
/// `CF_Datc_TempDisp_Sts == 0` (Type A, 15.5..31.5 C): `1..=2 => LO`, `3..=31 => clamp(14 + raw*0.5)`, `32..=254 => HI`.
fn temperature_2d(raw: u8, type_a: bool) -> Option<f64> {
    match (raw, type_a) {
        (0 | 255, _) => None,
        (1..=2, true) => Some(LO),
        (3..=31, true) => Some((14.0 + f64::from(raw) * 0.5).clamp(LO, HI)),
        (32..=254, true) => Some(HI),
        (1..=5, false) => Some(LO),
        (6..=26, false) => Some(14.0 + f64::from(raw) * 0.5),
        (27..=254, false) => Some(HI),
    }
}

fn two_steps(option: Option<u8>) -> bool {
    matches!(option, Some(1 | 3 | 5))
}

fn map_slot(id: u32) -> Option<(usize, bool)> {
    if nq5_260319() && !KNOWN_260319.contains(&id) {
        return None;
    }
    match id {
        0x0E03_8001 | 0x380 => Some((0, id <= 0x7FF)),
        0x0E03_8201 | 0x382 => Some((1, id <= 0x7FF)),
        0x0E03_8301 | 0x383 => Some((2, id <= 0x7FF)),
        0x0E03_8401 | 0x384 => Some((3, id <= 0x7FF)),
        0x496 => Some((4, true)),
        0x475 => Some((5, true)),
        0x438 => Some((32, true)),
        0x453 => Some((33, true)),
        0x414 => Some((6, true)),
        0x418 => Some((7, true)),
        0x226 | 0x0882_2501 => Some((8, id <= 0x7FF)),
        0x2FC | 0x0BC2_FA02 => Some((9, id == 0x2FC)),
        0x0C83_2001 => Some((10, false)),
        0x25C | 0x0942_5A02 => Some((11, id == 0x25C)),
        0x2B7 | 0x0AC2_B502 => Some((12, id <= 0x7FF)),
        0x227 | 0x0882_2502 => Some((13, id <= 0x7FF)),
        0x338 | 0x0CC3_3503 => Some((14, id <= 0x7FF)),
        0x326 | 0x0C83_2501 | 0x0EC3_B501 | 0x0EC3_B502 => Some((15, id <= 0x7FF)),
        0x55D if is_2d() => Some((16, true)),
        0x56A if is_2d() => Some((17, true)),
        0x5AE if is_2d() => Some((18, true)),
        0x131 if is_2d() => Some((19, true)),
        0x132 if is_2d() => Some((20, true)),
        0x134 if is_2d() => Some((21, true)),
        0x135 if is_2d() => Some((22, true)),
        0x15E if is_2d() => Some((23, true)),
        0x19E if is_2d() => Some((24, true)),
        0x50C if is_2d() => Some((25, true)),
        0x545 if is_2d() => Some((27, true)),
        0x56E if is_2d() => Some((28, true)),
        0x329 if is_2d() => Some((29, true)),
        0x111 if is_2d() => Some((30, true)),
        0x1D5 if is_2d() => Some((31, true)),
        _ => None,
    }
}

fn min_len(slot: usize, id: u32) -> usize {
    match slot {
        0..=3 => 8,
        4 | 5 | 32 | 33 => 1,
        6 => 8,
        7 => 2,
        8 => 4,
        9 | 10 => 8,
        11 => if id == 0x25C { 6 } else { 1 },
        12 => 2,
        13 => 4,
        14 => 5,
        15 => if matches!(id, 0x0EC3_B501 | 0x0EC3_B502) { 4 } else { 5 },
        16 => 7,
        17 => 8,
        18 => 2,
        19 => 5,
        20 => 8,
        21 => 4,
        22 => 1,
        23 => 8,
        24 => 2,
        25 => 5,
        26..=28 => 4,
        29 => 2,
        30 => 5,
        _ => 8,
    }
}

impl Frames {
    /// Clear live-only battery temperature telemetry (e.g. when CAN bus goes quiet).
    pub fn forget_live(&mut self) -> bool {
        let had = self.batt_min_c.is_some() || self.batt_max_c.is_some();
        self.batt_min_c = None;
        self.batt_max_c = None;
        had
    }

    fn take_batt_min(&mut self, raw: u8) -> bool {
        let t = raw as i8;
        if !(-40..=85).contains(&t) {
            return false;
        }
        if t == 0 && !self.batt_min_c.is_some_and(|prev| prev.abs() <= 2) {
            return false;
        }
        if self.batt_min_c == Some(t) {
            return false;
        }
        self.batt_min_c = Some(t);
        true
    }

    /// true when the frame is one of ours and changed a decoded field (live CAN input).
    pub fn take(&mut self, raw_id: u32, data: &[u8]) -> bool {
        self.take_inner(raw_id, data, true)
    }

    fn take_inner(&mut self, raw_id: u32, data: &[u8], live: bool) -> bool {
        if raw_id & 0x6000_0000 != 0 {
            return false;
        }
        let id = raw_id & 0x1FFF_FFFF;
        // Live-only 29-bit IONIQ 6 HV battery temperature frame (`0x0541_5002`, every 2 s on can1;
        // `data[6..8] == [0, 0]` on the can0 zero-omission copy).
        if id == 0x0541_5002 && !nq5_260319() {
            if !live || data.len() < 8 || data[6..8] == [0, 0] {
                return false;
            }
            return self.take_batt_min(data[0]);
        }
        let Some((mut n, is_11bit)) = map_slot(id) else {
            return false;
        };
        if id == 0x383 && is_2d() && !self.has_3dhigh_anchor() {
            n = 26;
        }
        // On non-3DHigh 11-bit buses (e.g. CN7_PE Elantra -cv:5), 0x383/0x384 belong to non-HVAC
        // ECUs (such as 0x383 0000005C5C00016C). Require at least one 3DHigh DATC anchor (0x380 or
        // 0x382) before accepting 11-bit 0x383/0x384. On 260319 they are known to be the climate's, and
        // each comes only when it changes: one that is dropped here may not come again.
        if !nq5_260319() && is_11bit && matches!(n, 2 | 3) && self.raw[0].is_none() && self.raw[1].is_none() {
            return false;
        }
        let len = data.len().min(8);
        if len < min_len(n, id) {
            return false;
        }
        let mut d = [0u8; 8];
        d[..len].copy_from_slice(&data[..len]);

        // Live 29-bit IONIQ 6 HV battery min/max temperatures carried in 0x0BC2_FA02 (`d[2]` min,
        // `d[3]` max when `d[..2] != [0, 0]`, valid only when `d[7]` SoC is 1..=200).
        let mut batt_changed = false;
        if live && id == 0x0BC2_FA02 && (1..=200).contains(&d[7]) {
            if self.take_batt_min(d[2]) {
                batt_changed = true;
            }
            if d[..2] != [0, 0] {
                let tmax = d[3] as i8;
                if (-40..=85).contains(&tmax) && self.batt_max_c != Some(tmax) {
                    self.batt_max_c = Some(tmax);
                    batt_changed = true;
                }
            }
        }

        // Normalize each slot to ONLY the bits we decode so high-rate CAN counters/voltages
        // in unrelated bytes never cause spurious wakeups or log/tmpfs churn.
        match n {
            0..=3 => {
                d[..3].fill(0);
            }
            4 | 5 | 32 | 33 => {
                d = [d[0] & 0x7F, 0, 0, 0, 0, 0, 0, 0];
            }
            6 => {
                d = [0, 0, 0, 0, 0, 0, 0, d[7] & 0x03];
            }
            7 => {
                d = [0, d[1] & 0x04, 0, 0, 0, 0, 0, 0];
            }
            8 => {
                let d4 = if len >= 6 { d[4] } else { 0 };
                let d5 = if len >= 6 { d[5] & 0x33 } else { 0 };
                d = [0, 0, 0, d[3], d4, d5, 0, 0];
            }
            9 => {
                let temp = if is_11bit { d[2] } else { 0 };
                d = [u8::from(is_11bit), 0, temp, 0, 0, 0, 0, d[7]];
            }
            10 => {
                d = [0, 0, 0, 0, d[4] & 0x04, 0, 0, d[7]];
            }
            11 => {
                let (e0, e1) = if is_11bit && len >= 6 { (d[4], d[5]) } else { (0, 0) };
                d = [d[0] & 0x30, u8::from(is_11bit), 0, 0, e0, e1, 0, 0];
            }
            12 => {
                d = [d[0], d[1] & 0x07, 0, 0, 0, 0, 0, 0];
            }
            13 => {
                d = [0, d[1], d[2], d[3], 0, 0, 0, 0];
            }
            14 => {
                d = [0, 0, 0, 0, d[4], 0, 0, 0];
            }
            15 => {
                // Canonicalize AC/charging flag into d[0]: 0 = not charging, 1 = charging
                let prev = self.raw[15].map(|p| p[0]).unwrap_or(0);
                let chg = match id {
                    0x0EC3_B501 => u8::from((d[3] & 0x20) != 0),
                    0x0EC3_B502 => {
                        if (1..=0xFD).contains(&d[3]) {
                            1
                        } else {
                            prev
                        }
                    }
                    _ => {
                        let c = d[4] & 0x03;
                        let ac = (d[3] >> 2) & 0x03;
                        if c == 1 || ac == 1 {
                            1
                        } else if c == 0 && ac == 0 {
                            0
                        } else {
                            prev
                        }
                    }
                };
                d = [chg, 0, 0, 0, 0, 0, 0, 0];
            }
            16 => {
                d = [0, 0, 0, 0, 0, 0, d[6], 0];
            }
            17 => {
                d = [0, 0, 0, 0, 0, d[5] & 0x40, d[6] & 0x03, d[7]];
            }
            18 => {
                d = [0, d[1] & 0x20, 0, 0, 0, 0, 0, 0];
            }
            19 => {
                d = [d[0], 0, 0, 0, d[4], 0, 0, 0];
            }
            20 => {
                d = [d[0] & 0x0F, d[1] & 0x07, d[2] & 0x03, d[3] & 0x70, d[4] & 0x10, 0, 0, d[7] & 0x0F];
            }
            21 => {
                d = [0, 0, 0, d[3] & 0x0F, 0, 0, 0, 0];
            }
            22 => {
                d = [d[0] & 0xF0, 0, 0, 0, 0, 0, 0, 0];
            }
            23 => {
                d = [0, 0, 0, 0, 0, 0, 0, d[7] & 0x0F];
            }
            24 => {
                d = [d[0] & 0xF7, d[1] & 0xF7, 0, 0, 0, 0, 0, 0];
            }
            25 => {
                d = [d[0] & 0xC0, d[1], 0, d[3], d[4] & 0x03, 0, 0, 0];
            }
            26 => {
                d = [0, 0, 0, d[3], 0, 0, 0, 0];
            }
            27 => {
                // the voltage always trembles a little: only a step of 0.3 V or more is news
                let prev = self.raw[27].map(|p| p[3]).filter(|p| p.abs_diff(d[3]) < 3);
                d = [0, 0, 0, prev.unwrap_or(d[3]), 0, 0, 0, 0];
            }
            // temperatures count as changed from about 2 C, they move all the time while driving
            29 => {
                let prev = self.raw[29].map(|p| p[1]).filter(|p| p.abs_diff(d[1]) < 3);
                d = [0, prev.unwrap_or(d[1]), 0, 0, 0, 0, 0, 0];
            }
            30 => {
                let prev = self.raw[30].map(|p| p[4]).filter(|p| p.abs_diff(d[4]) < 2);
                d = [0, 0, 0, 0, prev.unwrap_or(d[4]), 0, 0, 0];
            }
            31 => {
                d = [0, 0, 0, 0, 0, 0, d[6], d[7]];
            }
            28 => {
                // 0 while the cluster starts: keep the last known one
                if d[1..4] == [0, 0, 0] || d[1..4] == [0xFF, 0xFF, 0xFF] {
                    return false;
                }
                d = [0, d[1], d[2], d[3], 0, 0, 0, 0];
            }
            _ => {}
        }

        if live && n < SLOT_COUNT {
            self.live_mask |= 1u64 << n;
        }
        if self.raw[n] == Some(d) {
            return batt_changed;
        }
        self.raw[n] = Some(d);
        if n == 0 {
            self.driver = temperature(d[3]).or(self.driver);
            self.passenger = temperature(d[5]).or(self.passenger);
            if d[3] != 0 {
                self.shown = Some(d);
            }
        } else if n == 19 || (n == 22 && self.raw[19].is_some()) {
            let type_a = self.field(22, 0, 4, 2) == Some(0);
            if let Some(t) = self.raw[19] {
                self.driver_2d = temperature_2d(t[0], type_a).or(self.driver_2d);
                self.passenger_2d = temperature_2d(t[4], type_a).or(self.passenger_2d);
                if t[0] != 0 && t[0] != 255 {
                    self.shown_2d = Some(t);
                }
            }
        } else if n == 9 {
            self.slot9_has_temp = d[0] != 0;
        } else if n == 11 {
            self.slot11_has_wh = d[1] != 0;
        }
        true
    }

    fn field(&self, n: usize, byte: usize, bit: u8, len: u8) -> Option<u8> {
        self.raw[n].map(|d| (d[byte] >> bit) & (0xFFu8 >> (8 - len)))
    }

    pub fn is_slot_live(&self, n: usize) -> bool {
        n < SLOT_COUNT && (self.live_mask & (1u64 << n)) != 0
    }

    pub fn has_3dhigh_anchor(&self) -> bool {
        self.raw[0].is_some() || self.raw[1].is_some()
    }

    pub fn has_3dhigh_climate_frames(&self) -> bool {
        self.raw[1].is_some() && self.raw[2].is_some()
    }

    pub fn has_live_3dhigh_climate_frames(&self) -> bool {
        self.is_slot_live(1) && self.is_slot_live(2)
    }

    pub fn has_2d_climate_frames(&self) -> bool {
        !self.has_3dhigh_anchor() && (self.raw[19].is_some() || self.raw[20].is_some())
    }

    pub fn has_live_2d_climate_frames(&self) -> bool {
        !self.has_3dhigh_anchor() && (self.is_slot_live(19) || self.is_slot_live(20))
    }

    pub fn is_2d_type_a(&self) -> bool {
        self.has_2d_climate_frames() && self.field(22, 0, 4, 2) == Some(0)
    }

    pub fn has_climate_frames(&self) -> bool {
        self.has_3dhigh_climate_frames() || self.has_2d_climate_frames()
    }

    pub fn has_live_climate_frames(&self) -> bool {
        self.has_live_3dhigh_climate_frames() || self.has_live_2d_climate_frames()
    }

    pub fn has_live_wheel_frame(&self) -> bool {
        self.has_live_3dhigh_climate_frames() && self.is_slot_live(7)
    }

    pub fn has_live_rear_defog_frame(&self) -> bool {
        (self.has_live_3dhigh_climate_frames() && self.is_slot_live(6))
            || (self.has_live_2d_climate_frames() && self.is_slot_live(23))
    }

    pub fn vent_mode(&self) -> Option<u8> {
        if self.has_2d_climate_frames() {
            self.field(20, 0, 0, 4)
        } else {
            self.field(1, 3, 0, 4)
        }
    }

    /// The car has said that its climate is off: both the temperature and the blower frame were heard, and neither shows
    /// it running. (`climate()` also says off when nothing was heard.)
    pub fn is_off(&self) -> bool {
        let (t, b) = if self.has_2d_climate_frames() { (19, 20) } else { (0, 3) };
        self.is_slot_live(t) && self.is_slot_live(b) && self.on() == Some(false)
    }

    /// the climate is on when 0x383/0E038301 (or 2D 0x132 OpSts) says run=1, or (when it has not
    /// said off=2) when it shows a temperature or blows; None: no climate frame seen yet
    fn on(&self) -> Option<bool> {
        if self.has_2d_climate_frames() {
            let shown = self.field(19, 0, 0, 8);
            let run = self.field(20, 3, 4, 3);
            let blower = self.field(20, 7, 0, 4);
            if shown.is_none() && blower.is_none() && !matches!(run, Some(0..=2)) {
                return None;
            }
            if blower.is_some_and(|b| b > 0) {
                return Some(true);
            }
            return match run {
                Some(1) => Some(true),
                Some(0 | 2) => Some(false),
                _ => Some(shown.is_some_and(|t| t != 0 && t != 255)),
            };
        }
        let shown = self.field(0, 3, 0, 8);
        let run = self.field(2, 4, 0, 2);
        let blower = self.field(3, 3, 0, 4);
        if shown.is_none() && blower.is_none() && !matches!(run, Some(1 | 2)) {
            return None;
        }
        if blower.is_some_and(|b| b > 0) {
            return Some(true);
        }
        match run {
            Some(1) => Some(true),
            Some(2) => Some(false),
            _ => Some(shown.is_some_and(|t| t != 0 && t != 255)),
        }
    }

    /// SeatOptSta, driver and passenger; None for a seat not heard, and for all as long as the climate frames
    /// of the car are missing (11-bit body IDs may mean something else on another architecture).
    pub fn seat_options(&self) -> [Option<u8>; 2] {
        if self.has_3dhigh_climate_frames() {
            return [4, 5].map(|n| self.field(n, 0, 0, 3).filter(|o| *o != UNKNOWN));
        }
        if self.has_2d_climate_frames() {
            return [0usize, 1usize].map(|b| self.field(24, b, 0, 3).filter(|o| *o != UNKNOWN));
        }
        [None, None]
    }

    /// SeatOptSta, rear left and rear right (`0x438` / `0x453` on 3DHigh); None when not heard or unknown (7).
    pub fn rear_seat_options(&self) -> [Option<u8>; 2] {
        if self.has_3dhigh_climate_frames() {
            return [32, 33].map(|n| self.field(n, 0, 0, 3).filter(|o| *o != UNKNOWN));
        }
        [None, None]
    }

    pub fn wheel_heat(&self) -> Option<bool> {
        if self.has_3dhigh_climate_frames() {
            return self.raw[7].map(|d| (d[1] & 0x04) != 0);
        }
        if self.has_2d_climate_frames() {
            return self.field(23, 7, 2, 2).filter(|&v| v <= 2).map(|v| v == 1);
        }
        None
    }

    pub fn rear_defog(&self) -> Option<bool> {
        if self.has_3dhigh_climate_frames() {
            return self.field(6, 7, 0, 2).filter(|&v| v <= 1).map(|v| v == 1);
        }
        if self.has_2d_climate_frames() {
            return self.field(23, 7, 0, 2).filter(|&v| v <= 1).map(|v| v == 1);
        }
        None
    }

    pub fn outside_c(&self) -> Option<i32> {
        let raw = self.raw[8]?[3];
        (raw <= 140).then(|| i32::from(raw) - 40)
    }

    /// Board voltage from the engine control unit, which only a car with an engine has. The other petrol
    /// frames count only after it, so an electric 2D car that uses their ids differently shows nothing wrong.
    pub fn engine_volts(&self) -> Option<f64> {
        let v = f64::from(self.raw[27]?[3]) * 0.1015625;
        (6.0..=16.5).contains(&v).then_some(v)
    }

    /// `slot` of a petrol car, see engine_volts()
    fn petrol(&self, slot: usize) -> Option<[u8; 8]> {
        self.engine_volts()?;
        self.raw[slot]
    }

    pub fn coolant_c(&self) -> Option<i32> {
        let raw = self.petrol(29)?[1];
        (1..=254).contains(&raw).then(|| (f64::from(raw) * 0.75 - 48.0).round() as i32)
    }

    pub fn gearbox_c(&self) -> Option<i32> {
        let raw = self.petrol(30)?[4];
        (1..=254).contains(&raw).then(|| i32::from(raw) - 40)
    }

    /// Average use in l/100 km
    pub fn average_use(&self) -> Option<f64> {
        let d = self.petrol(25)?;
        let raw = u16::from(d[0] >> 6) | (u16::from(d[1]) << 2);
        (1..=1022).contains(&raw).then(|| f64::from(raw) * 0.1)
    }

    /// Only a distance still to go: how the car tells an overdue service has not been seen yet
    pub fn service_km(&self) -> Option<u16> {
        let d = self.petrol(31)?;
        let km = u16::from_be_bytes([d[6], d[7]]);
        (1..=60_000).contains(&km).then_some(km)
    }

    /// Outside temperature of a petrol car, in steps of 0.5 C
    pub fn petrol_outside_c(&self) -> Option<f64> {
        let raw = self.petrol(26)?[3];
        (1..=200).contains(&raw).then(|| f64::from(raw) * 0.5 - 40.0)
    }

    pub fn soc_pct(&self) -> Option<f64> {
        if let Some(d) = self.raw[9]
            && (1..=200).contains(&d[7])
        {
            return Some(f64::from(d[7]) * 0.5);
        }
        if let Some(d) = self.raw[10]
            && (1..=200).contains(&d[7])
        {
            return Some(f64::from(d[7]) * 0.5);
        }
        if let Some(d) = self.raw[16]
            && (1..=200).contains(&d[6])
        {
            return Some(f64::from(d[6]) * 0.5);
        }
        None
    }

    pub fn battery_c(&self) -> Option<i32> {
        self.batt_min_c.map(i32::from).or_else(|| {
            if !self.slot9_has_temp {
                return None;
            }
            let d = self.raw[9]?;
            if d[7] == 0 || d[7] > 200 {
                return None;
            }
            let c = i32::from(d[2] as i8);
            (-40..=85).contains(&c).then_some(c)
        })
    }

    pub fn battery_max_c(&self) -> Option<i32> {
        self.batt_max_c.map(i32::from)
    }

    pub fn energy_wh(&self) -> Option<u32> {
        if !self.slot11_has_wh {
            return None;
        }
        let d = self.raw[11]?;
        let units = u16::from_le_bytes([d[4], d[5]]);
        (units != 0 && units != 0xFFFF).then(|| u32::from(units) * 2)
    }

    fn clu_imperial(&self) -> bool {
        self.raw[8].is_some_and(|d| ((d[5] >> 4) & 0x03) == 2)
    }

    pub fn range_km(&self) -> Option<u16> {
        let imp = self.clu_imperial();
        let to_km = |raw: u16| -> u16 {
            if imp {
                ((u32::from(raw) * 1609 + 500) / 1000) as u16
            } else {
                raw
            }
        };
        if let Some(d) = self.raw[12] {
            let raw = u16::from(d[0]) | (u16::from(d[1] & 0x07) << 8);
            if (1..=2046).contains(&raw) {
                return Some(to_km(raw));
            }
        }
        if let Some(d) = self.raw[8] {
            let clu = u16::from_le_bytes([d[4], d[5] & 0x03]);
            if (1..=1022).contains(&clu) {
                return Some(to_km(clu));
            }
        }
        if let Some(d) = self.raw[17] {
            let raw = (u16::from(d[6] & 0x03) << 8) | u16::from(d[7]);
            if (1..=1022).contains(&raw) {
                return Some(raw);
            }
        }
        if let Some(d) = self.petrol(25) {
            let raw = u16::from_le_bytes([d[3], d[4]]);
            if (1..=1022).contains(&raw) {
                return Some(raw);
            }
        }
        self.energy_wh().map(|wh| (f64::from(wh) / WH_PER_KM).round() as u16)
    }

    pub fn odometer_km(&self) -> Option<f64> {
        let tenths = if let Some(d) = self.raw[13] {
            u32::from_le_bytes([d[1], d[2], d[3], 0])
        } else {
            let d = self.petrol(28)?;
            u32::from_be_bytes([0, d[1], d[2], d[3]])
        };
        (tenths != 0 && tenths != 0xFF_FFFF).then(|| f64::from(tenths) / 10.0)
    }

    pub fn aux_soc(&self) -> Option<u8> {
        let p = self.raw[14]?[4];
        (1..=100).contains(&p).then_some(p)
    }

    pub fn charging(&self) -> Option<bool> {
        let bms = self.raw[10].map(|d| (d[4] & 0x04) != 0);
        // On 29-bit CAN-FD (!slot11_has_wh), 0x0942_5A02 bits 5:4 can be 1 while unplugged;
        // only use slot 11's DC flag on 11-bit 0x25C or when 0x0C83_2001 has not reported idle.
        let dc = if self.slot11_has_wh || bms != Some(false) {
            self.raw[11].and_then(|d| {
                let v = (d[0] >> 4) & 0x03;
                (v <= 1).then_some(v == 1)
            })
        } else {
            None
        };
        let ac = self.raw[15].map(|d| d[0] != 0);
        let chg_2d = self.raw[18].map(|d| (d[1] & 0x20) != 0);
        let dc_2d = self.raw[17].map(|d| (d[5] & 0x40) != 0);
        if bms == Some(true) || dc == Some(true) || ac == Some(true) || chg_2d == Some(true) || dc_2d == Some(true) {
            Some(true)
        } else if bms == Some(false) || ac == Some(false) || chg_2d == Some(false) {
            Some(false)
        } else {
            None
        }
    }

    /// Values for `VehicleState::set_gauges` (EV SoC stands in for `fuelPct` when `Engines.electric = true`).
    pub fn gauges(&self) -> Map<String, Value> {
        let mut m = Map::new();
        if let Some(soc) = self.soc_pct() {
            m.insert("fuelPct".into(), json!(soc.floor()));
        }
        if let Some(km) = self.range_km() {
            m.insert("rangeKm".into(), json!(km));
        }
        if let Some(km) = self.odometer_km() {
            m.insert("odometerKm".into(), json!(km.floor()));
        }
        if let Some(chg) = self.charging() {
            m.insert("charging".into(), json!(chg));
        }
        m
    }

    /// Formatted text lines `(row_id, value)` for CarPlay's Car Page (`SettingRow` / `RowKind::Line`).
    pub fn car_lines(&self) -> Vec<(&'static str, String)> {
        self.car_lines_lang("en")
    }

    /// Localized text lines `(row_id, value)` for CarPlay's Car Page (`en`, `de`, `fr`, `it`, `sv`, `tr`, `pl`, `es`, `sk`).
    pub fn car_lines_lang(&self, lang: &str) -> Vec<(&'static str, String)> {
        let (chg_word, off_word, heat_word, vent_word) = match lang {
            "de" => ("lädt", "Aus", "Heizung", "Belüftung"),
            "fr" => ("en charge", "arrêt", "chauffage", "ventilation"),
            "it" => ("in carica", "off", "riscald.", "ventilaz."),
            "sv" => ("laddar", "av", "värme", "ventilation"),
            "tr" => ("şarj oluyor", "kapalı", "ısıtma", "havalandırma"),
            "pl" => ("ładowanie", "wył.", "grzanie", "wentylacja"),
            "es" => ("cargando", "apagado", "calefacción", "ventilación"),
            "sk" => ("nabíjanie", "vyp.", "vyhrievanie", "vetranie"),
            "da" => ("oplader", "slukket", "varme", "ventilation"),
            _ => ("charging", "off", "heating", "ventilation"),
        };
        let mut v = Vec::new();
        if let Some(soc) = self.soc_pct() {
            let pct = soc.floor() as u32;
            let text = if self.charging() == Some(true) {
                format!("{pct} % · {chg_word}")
            } else {
                format!("{pct} %")
            };
            v.push(("battery", text));
        }
        if let Some(km) = self.range_km() {
            v.push(("range", format!("{km} km")));
        }
        if let Some(c) = self.battery_c() {
            v.push(("battery_temp", format!("{c} °C")));
        }
        if let Some(c) = self.outside_c() {
            v.push(("outside", format!("{c} °C")));
        } else if let Some(c) = self.petrol_outside_c() {
            v.push(("outside", format!("{c:.1} °C")));
        }
        if let Some(p) = self.aux_soc() {
            v.push(("aux", format!("{p} %")));
        } else if let Some(volts) = self.engine_volts() {
            v.push(("aux", format!("{volts:.1} V")));
        }
        if let Some(km) = self.odometer_km() {
            v.push(("odometer", format!("{:.0} km", km.floor())));
        }
        if let Some(c) = self.coolant_c() {
            v.push(("coolant", format!("{c} °C")));
        }
        if let Some(c) = self.gearbox_c() {
            v.push(("gearbox", format!("{c} °C")));
        }
        if let Some(l) = self.average_use() {
            v.push(("average_use", format!("{l:.1} l/100 km")));
        }
        if let Some(km) = self.service_km() {
            v.push(("service", format!("{km} km")));
        }
        if self.has_3dhigh_climate_frames() {
            let seat_desc = |n: usize| -> Option<String> {
                let opt = self.field(n, 0, 0, 3);
                if (n == 32 || n == 33) && !matches!(opt, Some(1..=6)) {
                    return None;
                }
                let state = self.field(n, 0, 3, 4)?;
                let two = two_steps(opt);
                match state {
                    2 => Some(off_word.into()),
                    s @ 6..=8 if two => Some(format!("{heat_word} {}", if s == 6 { 1 } else { 2 })),
                    s @ 3..=5 if two => Some(format!("{vent_word} {}", if s == 3 { 1 } else { 2 })),
                    s @ 6..=8 => Some(format!("{heat_word} {}", s - 5)),
                    s @ 3..=5 => Some(format!("{vent_word} {}", s - 2)),
                    _ => None,
                }
            };
            match (seat_desc(4), seat_desc(5)) {
                (None, None) => {}
                (d, p) => v.push((
                    "seats",
                    format!("{} · {}", d.as_deref().unwrap_or("-"), p.as_deref().unwrap_or("-")),
                )),
            }
            if self.rear_seat_options().iter().any(|o| matches!(o, Some(1..=6))) {
                match (seat_desc(32), seat_desc(33)) {
                    (None, None) => {}
                    (rl, rr) => v.push((
                        "rear_seats",
                        format!("{} · {}", rl.as_deref().unwrap_or("-"), rr.as_deref().unwrap_or("-")),
                    )),
                }
            }
        } else if self.has_2d_climate_frames() {
            let seat_desc_2d = |byte: usize| -> Option<String> {
                let opt = self.field(24, byte, 0, 3)?;
                if opt == 0 || opt == UNKNOWN {
                    return None;
                }
                let state = self.field(24, byte, 4, 4)?;
                let two = two_steps(Some(opt));
                match state {
                    2 => Some(off_word.into()),
                    s @ 6..=8 if two => Some(format!("{heat_word} {}", if s == 6 { 1 } else { 2 })),
                    s @ 3..=5 if two => Some(format!("{vent_word} {}", if s == 3 { 1 } else { 2 })),
                    s @ 6..=8 => Some(format!("{heat_word} {}", s - 5)),
                    s @ 3..=5 => Some(format!("{vent_word} {}", s - 2)),
                    _ => None,
                }
            };
            match (seat_desc_2d(0), seat_desc_2d(1)) {
                (None, None) => {}
                (d, p) => v.push((
                    "seats",
                    format!("{} · {}", d.as_deref().unwrap_or("-"), p.as_deref().unwrap_or("-")),
                )),
            }
        }
        v
    }

    /// the values for VehicleState::set_climate; only what the car said
    pub fn climate(&self) -> Map<String, Value> {
        let mut c = Map::new();
        let mut put = |k: &str, v: Option<Value>| {
            if let Some(v) = v {
                c.insert(k.into(), v);
            }
        };
        let on = self.on();
        // nothing heard yet: "off" rather than an invented temperature
        put("on", Some(json!(on.unwrap_or(false))));
        let use_2d = self.has_2d_climate_frames();
        let (driver_c, passenger_c, ac_raw, blower_raw, sync_raw, auto_raw, intake_raw, mode_raw) =
            if use_2d {
                (
                    self.driver_2d,
                    self.passenger_2d,
                    self.field(20, 2, 0, 2),
                    self.field(20, 7, 0, 4),
                    self.field(21, 3, 0, 4),
                    self.field(20, 1, 0, 3),
                    self.field(22, 0, 6, 2),
                    self.field(20, 0, 0, 4),
                )
            } else {
                (
                    self.driver,
                    self.passenger,
                    self.field(1, 6, 0, 2),
                    self.field(3, 3, 0, 4),
                    self.field(2, 3, 4, 2),
                    self.field(1, 5, 2, 2),
                    self.field(1, 6, 2, 2),
                    self.field(1, 3, 0, 4),
                )
            };
        // the car has no MAX A/C of its own: on 2D it is LO (16 C), A/C, and max blower;
        // on 3DHigh (e.g. IONIQ 6, whose panel stops at 17 C with no LO) it is <= 17 C, A/C, and max blower
        let max_temp = if use_2d { LO } else { 17.0 };
        let max = driver_c.is_some_and(|t| t <= max_temp)
            && ac_raw == Some(1)
            && blower_raw == Some(BLOWER_MAX);
        put("maxAc", Some(json!(max && on == Some(true))));
        put("driverTargetC", driver_c.map(|t| json!(t)));
        put("passengerTargetC", passenger_c.map(|t| json!(t)));
        put("zonesSynced", sync_raw.map(|v| json!(v == 1)));
        put(
            "fanLevel",
            blower_raw.map(|b| match b {
                0 => json!(0),
                b => json!((b - 1).max(1)),
            }),
        );
        // On 2D (`DATC_AutoDisp` in AppVH), 0 = Off and 1..=5 = Auto Intensity (Low / Med / High / LO-Max)
        let auto = if use_2d {
            auto_raw.map(|v| (1..=5).contains(&v))
        } else {
            auto_raw.map(|v| v == 1)
        };
        put("auto", auto.map(|v| json!(v)));
        put("fanAuto", auto.map(|v| json!(v)));
        put("ac", ac_raw.map(|v| json!(v == 1)));
        put(
            "recirculation",
            match intake_raw {
                Some(1) => Some(json!(true)),
                Some(2) => Some(json!(false)),
                _ => None,
            },
        );
        if let Some(mode) = mode_raw {
            // two buttons in CarPlay, one function in the car:
            //   - 3DHigh: mode 5 = manual front defrost (modes 6..10 are Auto Defog / multi-arrow combos)
            //   - 2D (CN7_PE / Inster): d[4] bit 4 (0x10) or mode 0x0A (10) / 5 = manual front defrost
            //     (while mode 6 with d[4]=0 is Auto Defog)
            let defrost = if use_2d {
                self.raw[20].is_some_and(|d| (d[4] & 0x10) != 0) || matches!(mode, 5 | 0x0A)
            } else {
                mode == 5
            };
            put("maxDefrost", Some(json!(defrost)));
            put("frontWindowHeating", Some(json!(i32::from(defrost))));
            // On 2D, 0x132 continues reporting the active air outlet (1..4) while AUTO is active
            let vents_auto = if use_2d {
                (auto == Some(true) && !defrost) || matches!(mode, 0 | 8)
            } else {
                matches!(mode, 0 | 8)
            };
            put("ventsAuto", Some(json!(vents_auto)));
            let vents = match mode {
                1 => Some((false, true, false)),
                2 => Some((false, true, true)),
                3 => Some((false, false, true)),
                4 => Some((true, false, true)),
                12 if !use_2d => Some((true, false, true)),
                5 | 6 | 10 => Some((true, false, false)),
                14 if !use_2d => Some((true, false, false)),
                7 => Some((true, true, false)),
                11 if !use_2d => Some((true, true, false)),
                9 => Some((true, true, true)),
                13 if !use_2d => Some((true, true, true)),
                _ => None,
            };
            if let Some((up, mid, low)) = vents {
                put("ventUpper", Some(json!(up)));
                put("ventMiddle", Some(json!(mid)));
                put("ventLower", Some(json!(low)));
            }
        }
        if use_2d {
            put(
                "rearWindowHeating",
                match self.field(23, 7, 0, 2) {
                    Some(s @ 0..=1) => Some(json!(s)),
                    _ => None,
                },
            );
            for (byte, key) in [(0usize, "driverSeatHeating"), (1usize, "passengerSeatHeating")] {
                let opt = self.field(24, byte, 0, 3);
                if matches!(opt, Some(0)) {
                    continue;
                }
                put(
                    key,
                    match self.field(24, byte, 4, 4) {
                        Some(2) => Some(json!(0)),
                        Some(s @ 6..=8) if two_steps(opt) => {
                            Some(json!(if s == 6 { 1 } else { 2 }))
                        }
                        Some(s @ 3..=5) if two_steps(opt) => {
                            Some(json!(if s == 3 { -1 } else { -2 }))
                        }
                        Some(s @ 6..=8) => Some(json!(s - 5)),
                        Some(s @ 3..=5) => Some(json!(2 - i32::from(s))),
                        _ => None,
                    },
                );
            }
        } else {
            put(
                "rearWindowHeating",
                match self.field(6, 7, 0, 2) {
                    Some(s @ 0..=1) => Some(json!(s)),
                    _ => None,
                },
            );
            for (n, key) in [
                (4, "driverSeatHeating"),
                (5, "passengerSeatHeating"),
                (32, "rearLeftSeatHeating"),
                (33, "rearRightSeatHeating"),
            ] {
                let opt = self.field(n, 0, 0, 3);
                if (n == 32 || n == 33) && !matches!(opt, Some(1..=6)) {
                    continue;
                }
                put(
                    key,
                    match self.field(n, 0, 3, 4) {
                        Some(2) => Some(json!(0)),
                        // a two-step seat only knows high and low (the stock screen's button goes 8, 6, off)
                        Some(s @ 6..=8) if two_steps(opt) => {
                            Some(json!(if s == 6 { 1 } else { 2 }))
                        }
                        Some(s @ 3..=5) if two_steps(opt) => {
                            Some(json!(if s == 3 { -1 } else { -2 }))
                        }
                        Some(s @ 6..=8) => Some(json!(s - 5)),
                        Some(s @ 3..=5) => Some(json!(2 - i32::from(s))),
                        _ => None,
                    },
                );
            }
        }
        c
    }

    fn slot_dump_id(&self, n: usize) -> u32 {
        match n {
            // Preserve 29-bit vs 11-bit origin for slots 9 and 11 on reload
            9 if !self.slot9_has_temp => 0x0BC2_FA02,
            11 if !self.slot11_has_wh => 0x0942_5A02,
            _ => IDS[n],
        }
    }

    /// one "ID#hex" per frame seen: the log line, and the copy in /run that survives a restart
    pub fn dump(&self) -> String {
        let hex = |d: &[u8; 8]| d.iter().map(|b| format!("{b:02X}")).collect::<String>();
        let blanked = self.shown.filter(|_| self.shown != self.raw[0]);
        let blanked_2d = self.shown_2d.filter(|_| self.shown_2d != self.raw[19]);
        let mut parts = Vec::new();
        if let Some(d) = &blanked {
            parts.push(format!("{:X}#{}", IDS[0], hex(d)));
        }
        if let Some(d) = &blanked_2d {
            parts.push(format!("{:X}#{}", IDS[19], hex(d)));
        }
        for (n, opt) in self.raw.iter().enumerate() {
            if let Some(d) = opt {
                parts.push(format!("{:X}#{}", self.slot_dump_id(n), hex(d)));
            }
        }
        parts.join(" ")
    }

    /// Only the quiet / event-driven frames persisted across reboots (`/rw_data/om/iap2/vs_kept`).
    pub fn dump_kept(&self) -> String {
        let hex = |d: &[u8; 8]| d.iter().map(|b| format!("{b:02X}")).collect::<String>();
        let blanked = self.shown.filter(|_| self.shown != self.raw[0]);
        let blanked_2d = self.shown_2d.filter(|_| self.shown_2d != self.raw[19]);
        let mut parts = Vec::new();
        if let Some(d) = &blanked {
            parts.push(format!("{:X}#{}", IDS[0], hex(d)));
        }
        if let Some(d) = &blanked_2d {
            parts.push(format!("{:X}#{}", IDS[19], hex(d)));
        }
        for &n in &KEPT_SLOTS {
            if let Some(d) = &self.raw[n] {
                parts.push(format!("{:X}#{}", self.slot_dump_id(n), hex(d)));
            }
        }
        parts.join(" ")
    }

    pub fn load(&mut self, text: &str) {
        let parsed: Vec<(u32, Vec<u8>)> = text.split_whitespace().filter_map(parse).collect();
        let has_anchor = parsed
            .iter()
            .any(|(id, _)| matches!(id & 0x1FFF_FFFF, 0x0E03_8001 | 0x380 | 0x0E03_8201 | 0x382));
        for (id, d) in parsed {
            if !has_anchor
                && (id & 0x1FFF_FFFF) == 0x0E03_8301
                && d.len() >= 5
                && ((d[3] & 0xCF) != 0 || d[4] > 3)
            {
                continue;
            }
            // On 260319 what was heard since the unit started counts as heard: after a restart of this program
            // the car may send nothing for the rest of the drive, and commands wait for its frames.
            self.take_inner(id, &d, nq5_260319());
        }
    }
}

pub fn parse(frame: &str) -> Option<(u32, Vec<u8>)> {
    let (id, hex) = frame.split_once('#')?;
    let data = (0..hex.len() / 2)
        .map(|i| u8::from_str_radix(hex.get(2 * i..2 * i + 2)?, 16).ok())
        .collect::<Option<Vec<_>>>()?;
    Some((u32::from_str_radix(id, 16).ok()?, data))
}

#[cfg(target_os = "linux")]
pub mod socket {
    use super::{FILTER_2D_IDS, FILTER_IDS};
    use std::io;

    const EFF: u32 = 0x8000_0000;
    const RTR: u32 = 0x4000_0000;
    const ERR: u32 = 0x2000_0000;

    /// A receive-only CAN_RAW socket on every CAN interface. There is no send function on purpose.
    /// Not bound to can0: on the unit the interfaces are flagged down for good and still receive, and a
    /// socket bound to one of them reads ENETDOWN instead of the frames (car test of 2026-12-22).
    pub struct Listener(libc::c_int);

    impl Listener {
        pub fn open() -> io::Result<Self> {
            let check = |rc: libc::c_int| {
                if rc < 0 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(rc)
                }
            };
            unsafe {
                let s = Listener(check(libc::socket(
                    libc::AF_CAN,
                    libc::SOCK_RAW | libc::SOCK_CLOEXEC,
                    libc::CAN_RAW,
                ))?);
                let to_filter = |id: u32| {
                    // Physical Gen5W_L micom SPI can0 tags some 11-bit frames with CAN_EFF_FLAG:
                    // mask all 29 ID bits (0x1FFF_FFFF) + RTR, requiring EFF only on >11-bit IDs.
                    if id > 0x7FF {
                        libc::can_filter {
                            can_id: id | EFF,
                            can_mask: 0x1FFF_FFFF | EFF | RTR,
                        }
                    } else {
                        libc::can_filter {
                            can_id: id,
                            can_mask: 0x1FFF_FFFF | RTR,
                        }
                    }
                };
                // Subscribe unconditionally to both 3Gen and 2D filter IDs (36 IDs total) so an
                // early-boot socket opened before HMI processes finish spawning never drops
                // 0x131..0x19E at the kernel layer once set_is_2d(true) takes effect.
                let mut filters: Vec<libc::can_filter> =
                    FILTER_IDS.iter().copied().map(to_filter).collect();
                filters.extend(FILTER_2D_IDS.iter().copied().map(to_filter));
                check(libc::setsockopt(
                    s.0,
                    libc::SOL_CAN_RAW,
                    libc::CAN_RAW_FILTER,
                    filters.as_ptr().cast(),
                    (filters.len() * size_of::<libc::can_filter>()) as libc::socklen_t,
                ))?;
                let mut a: libc::sockaddr_can = std::mem::zeroed();
                a.can_family = libc::AF_CAN as _;
                a.can_ifindex = 0;
                check(libc::bind(
                    s.0,
                    (&raw const a).cast(),
                    size_of::<libc::sockaddr_can>() as libc::socklen_t,
                ))?;
                Ok(s)
            }
        }

        pub fn read(&self) -> io::Result<(u32, Vec<u8>)> {
            loop {
                // struct can_frame: id u32, dlc u8, 3 pad, 8 data
                let mut f = [0u8; 16];
                let n = unsafe { libc::read(self.0, f.as_mut_ptr().cast(), f.len()) };
                if n < 0 {
                    let e = io::Error::last_os_error();
                    // an interface going down is no reason to lose the socket
                    if e.kind() == io::ErrorKind::Interrupted
                        || e.raw_os_error() == Some(libc::ENETDOWN)
                    {
                        std::thread::sleep(std::time::Duration::from_millis(20));
                        continue;
                    }
                    return Err(e);
                }
                let id = u32::from_ne_bytes([f[0], f[1], f[2], f[3]]);
                if n == 16 && id & (RTR | ERR) == 0 {
                    return Ok((id & 0x1FFF_FFFF, f[8..8 + usize::from(f[4].min(8))].to_vec()));
                }
            }
        }
    }

    impl Drop for Listener {
        fn drop(&mut self) {
            unsafe { libc::close(self.0) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nq5_260319_is_known_by_its_version_file() {
        assert!(is_260319("5W.XXX.S5W_L.001.001.260319\n"));
        assert!(is_260319("5W.XXX.S5W_L.001.001.260319\r\nmore\n"));
        assert!(is_nq5("0x1A") && is_nq5("0x1a\n"));
        assert!(!["0x26", "0x37", "0x4D", "0x1", "26", ""].into_iter().any(is_nq5));
        for other in ["", "CE_E.EUR.S5W_L.001.001.260128\n", "CE_E.EUR.S5W_L.001.001.260820\n", "260319x\n"] {
            assert!(!is_260319(other), "{other:?}");
        }
    }

    // each frame comes only when it changes there, in any order; elsewhere 0x383 / 0x384 need 0x380 / 0x382 first
    #[test]
    fn nq5_260319_climate_frames_count_in_any_order() {
        let blower = [0, 0, 0, 4, 0, 0, 0, 3];
        assert!(!Frames::default().take(0x384, &blower));
        set_nq5_260319(true);
        let mut f = Frames::default();
        assert!(f.take(0x384, &blower));
        assert!(f.take(0x383, &[0, 0, 0, 0x10, 0, 0, 0, 0]));
        assert!(f.take(0x382, &[0, 0, 0, 1, 0, 2, 9, 0]));
        assert!(f.take(0x380, &[0, 0, 0, 0x11, 0x12, 0x13, 0x14, 1]));
        let c = f.climate();
        assert_eq!((c.get("on"), c.get("fanLevel")), (Some(&json!(true)), Some(&json!(3))));
        assert!(f.has_live_3dhigh_climate_frames());
        // not known on that car: rear seats, steering wheel, battery temperature
        for id in [0x438, 0x453, 0x418, 0x0541_5002] {
            assert!(!f.take(id, &[0x11, 0x44, 1, 1, 1, 1, 1, 1]), "{id:X}");
        }
        // after a restart of iap2vs what the car said before it still counts
        let mut again = Frames::default();
        again.load(&f.dump());
        assert!(again.has_live_3dhigh_climate_frames());
        assert_eq!(again.climate(), c);
        set_nq5_260319(false);
        let mut elsewhere = Frames::default();
        elsewhere.load(&f.dump());
        assert!(!elsewhere.has_live_3dhigh_climate_frames());
    }

    fn frames(text: &str) -> Frames {
        let mut f = Frames::default();
        f.load(text);
        f
    }

    #[test]
    fn nothing_heard_is_off_without_a_temperature() {
        let c = Frames::default().climate();
        assert_eq!(c["on"], json!(false));
        assert!(!c.contains_key("driverTargetC"));
    }

    // AppHomeScreen's log of 2026-12-11 07:52: 18 / 18, AUTO 1, intake 2, SYNC 1, blower 1
    #[test]
    fn auto_at_23() {
        let c = frames("E038001#0000001212121201 E038201#0000000000040800 E038301#0000001000000000 E038401#0000000100000003").climate();
        assert_eq!(c["on"], json!(true));
        assert_eq!(c["driverTargetC"], json!(23.0));
        assert_eq!(c["passengerTargetC"], json!(23.0));
        assert_eq!(c["auto"], json!(true));
        assert_eq!(c["zonesSynced"], json!(true));
        assert_eq!(c["recirculation"], json!(false));
        assert_eq!(c["fanLevel"], json!(1));
        assert_eq!(c["ventsAuto"], json!(true));
    }

    // IONIQ 5 11-bit climate frames (0x380..0x384), including 0x383 d4=2 explicit climate-off without blanking 0x380
    #[test]
    fn standard_11bit_climate_ids_and_383_off_bit() {
        let mut f = frames("380#0000001010121201 382#0000000200040900 383#0000001001000000 384#0000000300000000");
        let c = f.climate();
        assert_eq!(c["on"], json!(true));
        assert_eq!(c["driverTargetC"], json!(22.0));
        assert_eq!(c["passengerTargetC"], json!(23.0));
        assert_eq!(c["fanLevel"], json!(2));
        assert_eq!(c["ac"], json!(true));
        assert_eq!(c["recirculation"], json!(false));
        // Climate turned off on IONIQ 5: 0x383 d4=2 and 0x384 blower=0, 0x380 not repeated
        assert!(f.take(0x383, &[0, 0, 0, 0x10, 0x02, 0, 0, 0]));
        assert!(f.take(0x384, &[0, 0, 0, 0x00, 0, 0, 0, 0]));
        let off = f.climate();
        assert_eq!(off["on"], json!(false));
        assert_eq!(off["driverTargetC"], json!(22.0));
        assert_eq!(off["passengerTargetC"], json!(23.0));
    }

    // the capture of 2026-12-21: climate switched off, frames as received on can1 (CRC included)
    #[test]
    fn switched_off_keeps_the_temperature() {
        let mut f = frames("E038001#0000001112131401 E038401#666FFF020DFF0001");
        assert_eq!(f.climate()["on"], json!(true));
        assert!(f.take(0x0E038401, &[0x25, 0x4A, 0xFF, 0x00, 0x0C, 0xFF, 0x00, 0x01]));
        assert!(f.take(0x0E038001, &[0xAD, 0xD7, 0xFF, 0, 0, 0, 0, 1]));
        assert!(f.take(0x0E038201, &[0x3C, 0x03, 0xFF, 0, 0, 0, 8, 0]));
        let c = f.climate();
        assert_eq!(c["on"], json!(false));
        assert_eq!(c["fanLevel"], json!(0));
        assert_eq!(c["driverTargetC"], json!(22.5));
        assert_eq!(c["passengerTargetC"], json!(23.5));
        // the same frame on can0, where the CRC is zero, is no change
        assert!(!f.take(0x0E038401, &[0, 0, 0, 0x00, 0x0C, 0xFF, 0x00, 0x01]));
    }

    #[test]
    fn ends_seats_and_short_frames() {
        let mut f = frames("E038001#00000001FEFE0001 496#36 475#16");
        let c = f.climate();
        assert_eq!(c["driverTargetC"], json!(LO));
        assert_eq!(c["passengerTargetC"], json!(HI));
        assert_eq!(c["driverSeatHeating"], json!(1)); // 6 << 3 | option 6
        assert_eq!(c["passengerSeatHeating"], json!(0)); // 2 << 3 | option 6
        assert!(!f.take(0x0E038001, &[0, 0, 0]));
        assert!(!f.take(0x123, &[0; 8]));
    }

    // the car on 2026-12-22: the direction button at 10, then the front defrost button
    #[test]
    fn defrost_is_mode_5() {
        assert_eq!(frames("E038201#0000000A00100800").climate()["maxDefrost"], json!(false));
        let c = frames("E038201#0000000500100900").climate();
        assert_eq!(c["maxDefrost"], json!(true));
        assert_eq!(c["ac"], json!(true));
        assert_eq!(c["ventUpper"], json!(true));
    }

    #[test]
    fn dump_and_kept_load_back() {
        let f = frames("E038001#0000001112131401 496#4600000000000000 418#0004000100000000");
        assert_eq!(frames(&f.dump()), f);
        assert_eq!(frames(&f.dump_kept()), f);
        let off = frames("E038001#0000001112131401 E038001#0000000000000001 E038401#0000000000000001");
        assert_eq!(frames(&off.dump()), off);
        assert_eq!(frames(&off.dump()).climate()["driverTargetC"], json!(22.5));
        assert_eq!(off.climate()["on"], json!(false));
    }

    #[test]
    fn seat_ventilation_is_negative() {
        for (raw, level) in [("16", 0), ("1E", -1), ("26", -2), ("2E", -3), ("36", 1), ("46", 3)] {
            assert_eq!(frames(&format!("496#{raw}")).climate()["driverSeatHeating"], json!(level), "{raw}");
        }
    }

    #[test]
    fn seat_options_and_two_steps() {
        let climate = "E038201#0000000100020900 E038301#0000001000000000";
        assert_eq!(frames(&format!("{climate} 496#16 475#12")).seat_options(), [Some(6), Some(2)]);
        assert_eq!(frames("496#16 475#12").seat_options(), [None, None]);
        assert_eq!(frames(&format!("{climate} 496#17")).seat_options(), [None, None]);
        let c = frames(&format!("{climate} 496#45 475#35")).climate();
        assert_eq!(c["driverSeatHeating"], json!(2));
        assert_eq!(c["passengerSeatHeating"], json!(1));
    }

    #[test]
    fn telemetry_11bit_and_29bit_gauges_and_lines() {
        // 11-bit IONIQ 5 telemetry
        let f5 = frames(
            "382#0000000100040900 383#0000001001000000 418#00040001 496#3E 475#1E \
             226#0000002E0010 2FC#000015000000009C 2B7#E800 227#001C9D08 338#0000000055",
        );
        assert_eq!(f5.wheel_heat(), Some(true));
        assert_eq!(f5.outside_c(), Some(6));
        assert_eq!(f5.soc_pct(), Some(78.0));
        assert_eq!(f5.battery_c(), Some(21));
        assert_eq!(f5.range_km(), Some(232));
        assert_eq!(f5.odometer_km(), Some(56450.8));
        assert_eq!(f5.aux_soc(), Some(85));
        let g5 = f5.gauges();
        assert_eq!(g5["fuelPct"], json!(78.0));
        assert_eq!(g5["rangeKm"], json!(232));
        assert_eq!(g5["odometerKm"], json!(56450.0));
        let lines5: Map<String, Value> = f5.car_lines().into_iter().map(|(k, v)| (k.into(), json!(v))).collect();
        assert_eq!(lines5["battery"], json!("78 %"));
        assert_eq!(lines5["range"], json!("232 km"));
        assert_eq!(lines5["battery_temp"], json!("21 °C"));
        assert_eq!(lines5["outside"], json!("6 °C"));
        assert_eq!(lines5["aux"], json!("85 %"));
        assert_eq!(lines5["odometer"], json!("56450 km"));
        assert_eq!(lines5["seats"], json!("heating 2 · ventilation 1"));

        // 29-bit IONIQ 6 telemetry (from real 2026-12-21 AC-charging capture)
        let mut f6 = frames(
            "E038201#0000000000000800 E038301#0000000002000000 \
             0C832001#2CDF6D400400011F 0EC3B501#1804882A0000003C \
             0AC2B502#4100210000040000 08822501#9F5AEE2F41D05241 \
             08822502#061C9D0800F3FF07 0CC33503#727C010C55641A00",
        );
        assert_eq!(f6.soc_pct(), Some(15.5));
        assert_eq!(f6.charging(), Some(true));
        assert_eq!(f6.range_km(), Some(65));
        assert_eq!(f6.outside_c(), Some(7));
        assert_eq!(f6.odometer_km(), Some(56450.8));
        assert_eq!(f6.aux_soc(), Some(85));
        assert_eq!(f6.battery_c(), None); // 29-bit 0C832001 does not carry 0x2FC d2 temp
        // Unrelated E2E CRC changes on 0C832001 do NOT trigger spurious change notifications
        assert!(!f6.take(0x0C83_2001, &[0x99, 0x11, 0x22, 0x40, 0x04, 0x00, 0x01, 0x1F]));
        let lines6: Map<String, Value> = f6.car_lines().into_iter().map(|(k, v)| (k.into(), json!(v))).collect();
        assert_eq!(lines6["battery"], json!("15 % · charging"));
        assert_eq!(lines6["range"], json!("65 km"));
        assert_eq!(lines6["outside"], json!("7 °C"));
        assert_eq!(lines6["aux"], json!("85 %"));
        assert_eq!(lines6["odometer"], json!("56450 km"));

        let lines5_de: Map<String, Value> = f5.car_lines_lang("de").into_iter().map(|(k, v)| (k.into(), json!(v))).collect();
        assert_eq!(lines5_de["seats"], json!("Heizung 2 · Belüftung 1"));
        let lines6_de: Map<String, Value> = f6.car_lines_lang("de").into_iter().map(|(k, v)| (k.into(), json!(v))).collect();
        assert_eq!(lines6_de["battery"], json!("15 % · lädt"));
    }

    #[test]
    fn non_3dhigh_lone_383_frame_is_ignored() {
        let mut f = Frames::default();
        assert!(!f.take(0x383, &[0x00, 0x00, 0x00, 0x5C, 0x5C, 0x00, 0x01, 0x6C]));
        assert!(f.dump().is_empty());
        assert!(!f.climate().contains_key("zonesSynced"));

        // Stale false-positive vs_kept entry from an earlier build without 0x380/0x382 is discarded on reload
        let loaded = frames("E038301#0000005C5C0001EC");
        assert!(loaded.dump().is_empty());
        assert!(!loaded.climate().contains_key("zonesSynced"));
    }

    // Frames of a parked 2024 Elantra CN7_PE (260820) with the engine running, 2026-12-26
    #[test]
    fn petrol_2d_car_page_lines() {
        with_2d_for_test(true, || {
            let line = |f: &Frames, row: &str| f.car_lines().into_iter().find(|(r, _)| *r == row).map(|(_, t)| t);
            let mut f = Frames::default();
            assert!(f.take(0x50C, &[0x88, 0x0F, 0x00, 0xB3, 0x05, 0x50, 0x80, 0xB2]));
            assert!(f.take(0x383, &[0x00, 0x28, 0x52, 0x59, 0x5C, 0x00, 0x01, 0x7E]));
            assert!(f.take(0x8000_056E, &[0x00, 0x05, 0xE7, 0x40, 0x00, 0x02, 0x00, 0x00]));
            // nothing is believed before the engine has been heard
            assert!(f.car_lines().is_empty());
            assert!(f.gauges().is_empty());

            assert!(f.take(0x545, &[0xD8, 0x66, 0x00, 0x89, 0x00, 0x00, 0x00, 0x00]));
            assert_eq!(line(&f, "range").as_deref(), Some("435 km"));
            assert_eq!(line(&f, "outside").as_deref(), Some("4.5 °C"));
            assert_eq!(line(&f, "aux").as_deref(), Some("13.9 V"));
            assert_eq!(line(&f, "odometer").as_deref(), Some("38688 km"));
            assert_eq!(f.gauges()["rangeKm"], json!(435));
            assert_eq!(f.gauges()["odometerKm"], json!(38688.0));
            assert!(!f.gauges().contains_key("fuelPct"));
            // 0x383 is no climate frame here
            assert!(!f.has_climate_frames());

            assert!(f.take(0x329, &[0x84, 0x9C, 0x7F, 0x8C, 0x31, 0x2B, 0x00, 0x10]));
            assert!(f.take(0x111, &[0x00, 0x80, 0x00, 0xFF, 0x4D, 0xA9, 0x0C, 0x28]));
            assert!(f.take(0x1D5, &[0x12, 0x30, 0x75, 0x30, 0x01, 0x94, 0x11, 0xFB]));
            assert_eq!(line(&f, "coolant").as_deref(), Some("69 °C"));
            assert_eq!(line(&f, "gearbox").as_deref(), Some("37 °C"));
            assert_eq!(line(&f, "average_use").as_deref(), Some("6.2 l/100 km"));
            assert_eq!(line(&f, "service").as_deref(), Some("4603 km"));
            // a small step is no news, a bigger one is
            assert!(!f.take(0x329, &[0x0F, 0x9D, 0x7F, 0x8C, 0x31, 0x2B, 0x00, 0x10]));
            assert!(!f.take(0x111, &[0x00, 0x80, 0x00, 0xFF, 0x4E, 0x9B, 0x0C, 0x90]));
            assert!(f.take(0x329, &[0x0F, 0x9F, 0x7F, 0x8C, 0x31, 0x2B, 0x00, 0x10]));
            assert_eq!(line(&f, "coolant").as_deref(), Some("71 °C"));

            // counters, a trembling voltage and the zero odometer of a starting cluster are no news
            assert!(!f.take(0x50C, &[0x88, 0x0F, 0x00, 0xB3, 0x05, 0x50, 0x80, 0x82]));
            assert!(!f.take(0x383, &[0x00, 0x28, 0x62, 0x59, 0x5C, 0x00, 0x01, 0x4E]));
            assert!(!f.take(0x545, &[0xD8, 0x68, 0x00, 0x8A, 0x00, 0x00, 0x00, 0x00]));
            assert!(!f.take(0x545, &[0xD8, 0x68, 0x00, 0x88, 0x00, 0x00, 0x00, 0x00]));
            assert!(!f.take(0x56E, &[0x00; 8]));
            assert!(f.take(0x545, &[0xD8, 0x68, 0x00, 0x7C, 0x00, 0x00, 0x00, 0x00]));
            assert_eq!(line(&f, "aux").as_deref(), Some("12.6 V"));

            // survives a restart of iap2vs, but is not written to flash
            assert_eq!(frames(&f.dump()).car_lines(), f.car_lines());
            assert!(f.dump_kept().is_empty());
            assert!(is_chatty(0x383) && is_chatty(0x50C) && is_chatty(0x545));
            assert!(!is_chatty(0x56E) && !is_chatty(0x131));
        });
        with_2d_for_test(false, || {
            let mut f = Frames::default();
            assert!(!f.take(0x545, &[0xD8, 0x66, 0x00, 0x89, 0x00, 0x00, 0x00, 0x00]));
            assert!(!f.take(0x50C, &[0x88, 0x0F, 0x00, 0xB3, 0x05, 0x50, 0x80, 0xB2]));
            assert!(!is_chatty(0x383));
        });
    }

    // Live 2024 EU Hyundai Elantra CN7_PE (260820, -pvv:0x12, VH_SecondeLowCanParser) capture of 2026-12-24
    #[test]
    fn seconde_low_2d_climate_seats_and_precedence() {
        with_2d_for_test(true, || {
        let mut f = frames(
            "131#1000100010001000 132#1601001400040004 134#0802800200001000 \
             135#9000000009042B00 15E#0101000000000400 19E#0000000000000000 \
             383#052BD35F600001C3",
        );
        assert!(f.has_climate_frames());
        assert!(f.has_2d_climate_frames());
        assert!(!f.has_3dhigh_climate_frames());
        assert_eq!(f.seat_options(), [Some(0), Some(0)]);
        assert_eq!(f.wheel_heat(), Some(false));
        let c = f.climate();
        assert_eq!(c["on"], json!(true));
        assert_eq!(c["driverTargetC"], json!(22.0));
        assert_eq!(c["passengerTargetC"], json!(22.0));
        assert_eq!(c["auto"], json!(true));
        assert_eq!(c["fanAuto"], json!(true));
        assert_eq!(c["ac"], json!(false));
        assert_eq!(c["zonesSynced"], json!(false));
        assert_eq!(c["recirculation"], json!(false));
        assert_eq!(c["fanLevel"], json!(3)); // MainBlowerDisp 4 -> step 3
        assert_eq!(c["maxDefrost"], json!(false)); // ModeDisp 6 = Auto Defog, not manual mode 5 / 0x0A
        assert_eq!(c["ventsAuto"], json!(true));   // 2D keeps active outlet in d[0] while AUTO is ON
        assert_eq!(c["ventUpper"], json!(true));
        assert_eq!(c["rearWindowHeating"], json!(0));
        assert!(!c.contains_key("driverSeatHeating"));

        // 2D Auto Intensity levels (1..=5 and top-bit 0xC1 -> auto=true; 0x00 and 0xC0 -> auto=false)
        for raw_auto in [1u8, 2, 3, 4, 5, 0xC1] {
            let _ = f.take(0x132, &[0x12, raw_auto, 0x01, 0x14, 0x00, 0x04, 0x00, 0x06]);
            assert_eq!(f.climate()["auto"], json!(true), "2D auto raw={raw_auto:#x}");
            assert_eq!(f.climate()["ventsAuto"], json!(true), "2D ventsAuto raw={raw_auto:#x}");
        }
        for raw_off in [0u8, 0xC0] {
            let _ = f.take(0x132, &[0x12, raw_off, 0x01, 0x14, 0x00, 0x04, 0x00, 0x04]);
            assert_eq!(f.climate()["auto"], json!(false), "2D auto off raw={raw_off:#x}");
            assert_eq!(f.climate()["ventsAuto"], json!(false), "2D ventsAuto off raw={raw_off:#x}");
        }

        // 2D Front Defrost frames from live CN7_PE capture (0x1A..10 and 0x1A..00)
        assert!(f.take(0x132, &[0x1A, 0x00, 0x01, 0x14, 0x10, 0x04, 0x00, 0x05]));
        assert_eq!(f.climate()["maxDefrost"], json!(true));
        assert_eq!(f.climate()["frontWindowHeating"], json!(1));
        assert!(f.take(0x132, &[0x16, 0x01, 0x00, 0x14, 0x00, 0x04, 0x00, 0x04]));
        assert_eq!(f.climate()["maxDefrost"], json!(false));

        // Dual-zone split (driver 20.5 C = 0x0D / 69 F = 0x0D, passenger 24.0 C = 0x14 / 75 F = 0x13),
        // heated+ventilated seats (opt 6: drv heat 2 = 0x76, pas vent 1 = 0x36), defogger + wheel heat ON
        assert!(f.take(0x131, &[0x0D, 0, 0x0D, 0, 0x14, 0, 0x13, 0]));
        assert!(f.take(0x15E, &[0, 0, 0, 0, 0, 0, 0, 0x05])); // d7: defog=1 | (wheel=1 << 2)
        assert!(f.take(0x19E, &[0x76, 0x36, 0, 0, 0, 0, 0, 0]));
        assert_eq!(f.seat_options(), [Some(6), Some(6)]);
        assert_eq!(f.wheel_heat(), Some(true));
        let c2 = f.climate();
        assert_eq!(c2["driverTargetC"], json!(20.5));
        assert_eq!(c2["passengerTargetC"], json!(24.0));
        assert_eq!(c2["rearWindowHeating"], json!(1));
        assert_eq!(c2["driverSeatHeating"], json!(2));
        assert_eq!(c2["passengerSeatHeating"], json!(-1));

        // dump_kept round-trip preserves 2D climate & blanked-off setpoints, without setting live_mask
        let kept_reloaded = frames(&f.dump_kept());
        // (0x383 is the outside temperature here, which is not kept)
        assert_eq!(kept_reloaded.dump(), f.dump_kept());
        assert_eq!(kept_reloaded.dump_kept(), f.dump_kept());
        assert!(!kept_reloaded.has_live_climate_frames());
        assert!(f.has_live_climate_frames());
        assert!(f.take(0x131, &[0, 0, 0, 0, 0, 0, 0, 0]));
        assert!(f.take(0x132, &[0x16, 0x00, 0x00, 0x20, 0, 0, 0, 0x00])); // OpSts=2 (off), blower=0
        let reloaded = frames(&f.dump_kept());
        assert_eq!(reloaded.climate()["on"], json!(false));
        assert_eq!(reloaded.climate()["driverTargetC"], json!(20.5));
        assert_eq!(reloaded.climate()["passengerTargetC"], json!(24.0));

        // If 3DHigh frames also arrive on a 2D-flagged car, 3DHigh strictly takes precedence
        let mixed = frames(
            "131#1000100010001000 132#1601001400040004 \
             380#0000001414141401 382#0000000100040900 383#0000001001000000 384#0000000200000000",
        );
        assert!(mixed.has_3dhigh_climate_frames());
        assert!(!mixed.has_2d_climate_frames());
        assert_eq!(mixed.climate()["driverTargetC"], json!(24.0));
        assert_eq!(mixed.climate()["zonesSynced"], json!(true));
        });
    }

    #[test]
    fn issue65_29bit_ioniq6_battery_temp_and_issue62_modedef_feedback_and_veh23_kept() {
        let mut f = Frames::default();
        // 0x0541_5002 can0 copy (d6..8 == [0, 0]) must be ignored
        assert!(!f.take(0x0541_5002, &[14, 0, 0, 0, 0, 0, 0, 0]));
        assert_eq!(f.battery_c(), None);
        // 0x0541_5002 can1 copy with 0 C ignored when no prior near-0 temp
        assert!(!f.take(0x0541_5002, &[0, 0, 0, 0, 0, 0, 0x12, 0x34]));
        assert_eq!(f.battery_c(), None);
        // 0x0541_5002 can1 copy with 14 C accepted
        assert!(f.take(0x0541_5002, &[14, 0, 0, 0, 0, 0, 0x12, 0x34]));
        assert_eq!(f.battery_c(), Some(14));
        // 0x0BC2_FA02 with valid SoC (120 = 60%) updates min=12 C, max=16 C (when d0..2 != [0,0])
        assert!(f.take(0x0BC2_FA02, &[0xAA, 0xBB, 12, 16, 0, 0, 0, 120]));
        assert_eq!(f.battery_c(), Some(12));
        assert_eq!(f.battery_max_c(), Some(16));
        // can0 copy of 0x0BC2_FA02 (d0..2 == [0,0]) does not overwrite max with 0
        assert!(!f.take(0x0BC2_FA02, &[0x00, 0x00, 12, 0, 0, 0, 0, 120]));
        assert_eq!(f.battery_max_c(), Some(16));
        // forget_live clears live-only 29-bit temps
        assert!(f.forget_live());
        assert_eq!(f.battery_c(), None);
        assert_eq!(f.battery_max_c(), None);
        // Near-zero transition: 1 C -> 0 C accepted
        assert!(f.take(0x0541_5002, &[1, 0, 0, 0, 0, 0, 0x11, 0x22]));
        assert!(f.take(0x0541_5002, &[0, 0, 0, 0, 0, 0, 0x11, 0x22]));
        assert_eq!(f.battery_c(), Some(0));

        // Issue #62: 3DHigh modeDefType > 0 feedback values 11/12/13/14
        for (mode, want) in [
            (11u8, (true, true, false)),
            (12u8, (true, false, true)),
            (13u8, (true, true, true)),
            (14u8, (true, false, false)),
        ] {
            let fm = frames(&format!("E038201#000000{mode:02X}00020900 E038301#0000001001000000"));
            let c = fm.climate();
            assert_eq!(
                (c["ventUpper"].as_bool(), c["ventMiddle"].as_bool(), c["ventLower"].as_bool()),
                (Some(want.0), Some(want.1), Some(want.2)),
                "mode={mode}"
            );
        }

        // VEH-23: KEPT_SLOTS excludes fast-changing odometer (13), range (12), outside temp (8)
        let f_fast = frames("226#0000002E0010 2B7#E800 227#001C9D08");
        assert!(f_fast.dump_kept().is_empty(), "fast-changing slots must not persist in vs_kept");

        let f_pl = frames("382#0000000100040900 383#0000001001000000 496#3E 475#1E 0C832001#2CDF6D400400011F");
        let lines_pl: Map<String, Value> = f_pl.car_lines_lang("pl").into_iter().map(|(k, v)| (k.into(), json!(v))).collect();
        assert_eq!(lines_pl["battery"], json!("15 % · ładowanie"));
        assert_eq!(lines_pl["seats"], json!("grzanie 2 · wentylacja 1"));
        let lines_es: Map<String, Value> = f_pl.car_lines_lang("es").into_iter().map(|(k, v)| (k.into(), json!(v))).collect();
        assert_eq!(lines_es["battery"], json!("15 % · cargando"));
        assert_eq!(lines_es["seats"], json!("calefacción 2 · ventilación 1"));
        let lines_sk: Map<String, Value> = f_pl.car_lines_lang("sk").into_iter().map(|(k, v)| (k.into(), json!(v))).collect();
        assert_eq!(lines_sk["battery"], json!("15 % · nabíjanie"));
        assert_eq!(lines_sk["seats"], json!("vyhrievanie 2 · vetranie 1"));
    }

    #[test]
    fn rear_seats_0x438_0x453_decode_options_and_keep() {
        let climate = "E038201#0000000100040900 E038301#0000001001000000";
        // Absent or SeatOptSta=0/7 -> omitted cleanly
        let f_none = frames(&format!("{climate} 438#10 453#17"));
        assert_eq!(f_none.rear_seat_options(), [Some(0), None]);
        let c_none = f_none.climate();
        assert!(!c_none.contains_key("rearLeftSeatHeating"));
        assert!(!c_none.contains_key("rearRightSeatHeating"));
        let lines_none: Map<String, Value> = f_none.car_lines_lang("en").into_iter().map(|(k, v)| (k.into(), json!(v))).collect();
        assert!(!lines_none.contains_key("rear_seats"));

        // 3-step heat (opt 2): RL heat 3 (8<<3|2=0x42), RR off (2<<3|2=0x12)
        let f_heat = frames(&format!("{climate} 438#42 453#12"));
        assert_eq!(f_heat.rear_seat_options(), [Some(2), Some(2)]);
        let c_heat = f_heat.climate();
        assert_eq!(c_heat["rearLeftSeatHeating"], json!(3));
        assert_eq!(c_heat["rearRightSeatHeating"], json!(0));
        let lines_heat: Map<String, Value> = f_heat.car_lines_lang("en").into_iter().map(|(k, v)| (k.into(), json!(v))).collect();
        assert_eq!(lines_heat["rear_seats"], json!("heating 3 · off"));
        // Live bits 32 and 33 work with u64 live_mask
        let mut live = Frames::default();
        assert!(live.take(0x438, &[0x42, 0, 0, 0, 0, 0, 0, 0]));
        assert!(live.take(0x453, &[0x12, 0, 0, 0, 0, 0, 0, 0]));
        assert!(live.is_slot_live(32) && live.is_slot_live(33));
        // Persisted in KEPT_SLOTS
        let kept = f_heat.dump_kept();
        assert!(kept.contains("438#42") && kept.contains("453#12"));

        // 2-step heat (opt 1: 8->2, 6->1) and heat+vent (opt 6: vent 3 = 5<<3|6=0x2E)
        let f_mix = frames(&format!("{climate} 438#41 453#2E"));
        assert_eq!(f_mix.rear_seat_options(), [Some(1), Some(6)]);
        let c_mix = f_mix.climate();
        assert_eq!(c_mix["rearLeftSeatHeating"], json!(2));
        assert_eq!(c_mix["rearRightSeatHeating"], json!(-3));
        let lines_mix: Map<String, Value> = f_mix.car_lines_lang("en").into_iter().map(|(k, v)| (k.into(), json!(v))).collect();
        assert_eq!(lines_mix["rear_seats"], json!("heating 2 · ventilation 3"));

        // Service step gating: default [0,0] hides 1065/1069; [2,6] exposes exact ranges
        set_rear_seats([0, 0]);
        assert!(!has_seat(1065) && !has_seat(1069));
        set_rear_seats([2, 6]);
        assert!(has_seat(1065) && has_seat(1069));
        assert_eq!((seat_lowest(1065), seat_highest(1065)), (0.0, 3.0));
        assert_eq!((seat_lowest(1069), seat_highest(1069)), (-3.0, 3.0));
        set_rear_seats([0, 0]);
    }
}
