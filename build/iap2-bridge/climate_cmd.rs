// climate_cmd.rs - CarPlay's climate taps as the stock climate screen's own commands.
//
// OFF unless the owner turns it on (stick markers cmd-temp / cmd-all). A closed list: the only frames
// that can leave are the ones command() returns, and they are byte for byte what AppHomeScreen
// (AppClimateModel::mmusSetUSMCANMicomRecv3DHigh, IONIQ 6, 260128) hands to the micom daemon through
// D-Bus com.lge.car.micom /Can SetCANMicomRecv: [id hi][id lo][8][8 data bytes], FF = "no request".
// Nothing is written to a CAN socket.
//   0x4A0  d0 driver, d6 passenger set temperature (raw = (C - 14) * 2)   d3.2 SYNC (1 off, 2 on)
//   0x49F  d0.6 driver, d0.4 passenger one step (1 up, 2 down)   d1.4 blower (panel step + 1)
//          d3.4 vent mode   d4.6 AUTO   d5.6 A/C
//   0x4A2  d4.4 driver, d4.0 passenger, d5.4 rear-left, d5.0 rear-right seat (2 off, 6/7/8 = heating 1/2/3,
//          3/4/5 = ventilation 1/2/3: the voice control's "on" is 8 and 5), all FF again 120 ms later
// On, off and front defrost come from the stock voice control instead (AppVH, VH_ThirdHighVehicleManager,
// read in its code, its field table gives the same bytes as above for blower, vents, AUTO and A/C):
//   0x49F  d1.4 = 0 off   d4.6 = 1 (AUTO) on   d5.2 = 1 air to the windshield, all FF again afterwards
//   0x4A1  d1.6 rear window heating (0 off, 1 on), all FF again afterwards. The same id moves the side
//          windows (d0, d3): known() refuses those
// 2D (`SecondeLow` / Elantra CN7_PE / Inster, AppClimateModel::mmusSetUSMCANMicomRecv2D + AppVH
// VH_SecondLowVehicleManager, car-verified on EU Elantra CN7_PE 260820):
//   0x034  d0 driver (FD up, FE down) & passenger (F7 up, FB down) 0.5 C step (both drag & arrows)
//          d1.0 blower (panel step + 1, F2..F9; off: F0 then d4 = F7)   d3.0 vent mode (F1..F4)
//          d4.0 AUTO (FC off, FD on)   d4.4 recirc (CF off, DF on)   d5.0 A/C (FC off, FD on)   d5.4 defrost (DF)
//   0x036  d3.4 SYNC (DF off = 1, EF on = 2)
//   0x038  d1.0 rear window heating (FC off, FD on), all FF again afterwards (d0, d3 side windows refused)
//   0x03D  d0 = 00, d5.0 driver / d5.4 passenger seat (2 off, 6..8 heat 1..3, 3..5 vent 1..3),
//          released 120 ms later with [00, C0, 30, 03, FF, FF, 00, 00]
// The Kia Sportage NQ5 on firmware 260319 takes the 3DHigh frames with these differences, as that firmware's own programs
// send them and as tried on that car:
// - one frame each: no "all FF" after off, defrost, rear window and recirculation (the seats keep theirs)
// - OFF is the climate screen's button: 0x49F d1 = 0F, then at once 0x49F d4 = DF
// - AUTO while AUTO is on is the next of its three levels, so AUTO / "on" is sent once, and that button is not
//   pressed again within 3 s (AUTO_SHOWN), also not for another command that uses it
// - vent modes 1..4 only; no rear seats, steering wheel key, 2D frames or initial request: known() refuses them
// MAX A/C is not a command of the car: 17 C (the IONIQ 6 has no LO, its own screen stops there too),
// A/C and the last blower step, and back to what was there.
// Recirculation: no stock program shows it. 0x49F d4.2 = 1 on: found by trying the unused fields one tap at
// a time (car test of 2026-12-22; 2 does not switch it off). 0 = off, as for AUTO and A/C next to it.
//
// A tap is a goal: send, wait for the car to say on CAN that it did it, try again a few times, give up.
use crate::climate_can::{self, Frames};
use serde_json::{Map, Value, json};
use std::time::{Duration, Instant};

pub type Frame = [u8; 11];
const RETRY: Duration = Duration::from_millis(1200);
const RETRY_2D_TOGGLE: Duration = Duration::from_millis(1600);
const GAP: Duration = Duration::from_millis(300);
const GAP_2D_TEMP: Duration = Duration::from_millis(240);
/// Wait for a live CarPlay temperature slider drag on 2D step-only buses (0x034 d0) to settle
/// before firing 0.5 C step pulses, preventing intermediate slider chase/overshoot.
const SLIDER_SETTLE_2D: Duration = Duration::from_millis(350);
/// two values the phone writes within this time come from one request
const TOGETHER: Duration = Duration::from_millis(300);
const TRIES: u32 = 3;
const STEPS: u32 = 30;
/// raw setpoints with a number on the panel: 17..27 C; LO (16.0 C on 2D) and HI are one step beyond
const LO_2D: f64 = 16.0;
const LOWEST: f64 = 17.0;
const HIGHEST: f64 = 27.0;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Allowed {
    Nothing,
    Temperature,
    All,
}

impl Allowed {
    pub fn parse(s: &str) -> Self {
        match s.trim() {
            "temp" => Allowed::Temperature,
            "all" => Allowed::All,
            _ => Allowed::Nothing,
        }
    }
    pub fn allows_all(self) -> bool {
        self == Allowed::All
    }
    fn takes(self, key: &str) -> bool {
        match self {
            Allowed::Nothing => false,
            Allowed::Temperature => TEMPERATURES.contains(&key),
            Allowed::All => true,
        }
    }
}

const TEMPERATURES: [&str; 2] = ["driverTargetC", "passengerTargetC"];
const VENTS: [&str; 3] = ["ventUpper", "ventMiddle", "ventLower"];

fn set(id: u16, byte: usize, value: u8) -> Frame {
    let mut f = [0xFF; 11];
    f[0] = (id >> 8) as u8;
    f[1] = id as u8;
    f[2] = 8;
    f[3 + byte] = value;
    f
}

const OFF: u8 = 0x0F;
const AUTO_BUTTON: u8 = 0x7F;
/// 260319: how long the car may take to show what the AUTO button did
const AUTO_SHOWN: Duration = Duration::from_secs(3);
/// 260319: the second frame of the OFF button (0x49F d4 bits 4-5 = 1)
const OFF_TOO: u8 = 0xDF;
const DEFROST: u8 = 0xF7;
const SEAT_2D_RELEASE: Frame = [0x00, 0x3D, 0x08, 0x00, 0xC0, 0x30, 0x03, 0xFF, 0xFF, 0x00, 0x00];

fn seat_2d(d5: u8) -> Frame {
    [0x00, 0x3D, 0x08, 0x00, 0xFF, 0xFF, 0xFF, 0xFF, d5, 0xFF, 0xFF]
}

/// (heating, ventilation) steps of the seat this key is about
fn steps(key: &str, frames: &Frames) -> Option<(i64, i64)> {
    match key {
        "driverSeatHeating" => Some(climate_can::seat_steps(frames.seat_options()[0].unwrap_or(7))),
        "passengerSeatHeating" => Some(climate_can::seat_steps(frames.seat_options()[1].unwrap_or(7))),
        "rearLeftSeatHeating" => Some(climate_can::seat_steps(frames.rear_seat_options()[0]?)),
        "rearRightSeatHeating" => Some(climate_can::seat_steps(frames.rear_seat_options()[1]?)),
        _ => None,
    }
}

/// a two-step seat's second step is the car's "high", which is 3 for command()
fn on_the_car(key: &str, target: &Value, frames: &Frames) -> Value {
    match (steps(key, frames), target.as_i64()) {
        (Some((2, _)), Some(2)) => json!(3),
        (Some((_, 2)), Some(-2)) => json!(-3),
        _ => target.clone(),
    }
}

/// the frames for "make `key` `target`", given what the car shows now; `step`: a setpoint one notch at a time
fn command(key: &str, target: &Value, now: &Value, step: bool) -> Option<Vec<Frame>> {
    let on = |v: &Value| v.as_bool().map(u8::from);
    let nq5_260319 = climate_can::nq5_260319();
    // the frame, and "all FF" on its id afterwards except on 260319
    let released = |f: Frame| match nq5_260319 {
        true => vec![f],
        false => vec![f, set(u16::from_be_bytes([f[0], f[1]]), 0, 0xFF)],
    };
    Some(match key {
        "driverTargetC" | "passengerTargetC" => {
            let (t, now) = (target.as_f64()?, now.as_f64()?);
            let driver = key == "driverTargetC";
            let near = t.clamp(LOWEST, HIGHEST);
            if step || (t != near && now == near) {
                let up = t > now;
                vec![set(0x49F, 0, match (driver, up) {
                    (true, true) => 0x7F,
                    (true, false) => 0xBF,
                    (false, true) => 0xDF,
                    (false, false) => 0xEF,
                })]
            } else {
                vec![set(0x4A0, if driver { 0 } else { 6 }, ((near - 14.0) * 2.0) as u8)]
            }
        }
        "zonesSynced" => vec![set(0x4A0, 3, if target.as_bool()? { 0xFB } else { 0xF7 })],
        "fanLevel" => match target.as_i64()? {
            l @ 1..=8 => vec![set(0x49F, 1, ((l as u8 + 1) << 4) | 0x0F)],
            _ => return None,
        },
        // what "climate on" / "climate off" send in the voice control
        "on" => match target.as_bool()? {
            true => vec![set(0x49F, 4, 0x7F)],
            false if nq5_260319 => vec![set(0x49F, 1, OFF), set(0x49F, 4, OFF_TOO)],
            false => released(set(0x49F, 1, OFF)),
        },
        // leaving it: the same button does nothing (car test of 2026-12-22): AUTO, then face and feet
        "maxDefrost" => match (target.as_bool()?, step) {
            (true, _) => released(set(0x49F, 5, DEFROST)),
            (false, false) => vec![set(0x49F, 4, 0x7F)],
            (false, true) => vec![set(0x49F, 3, 0x2F)],
        },
        "rearWindowHeating" => released(set(0x4A1, 1, 0x3F | u8::from(target.as_i64()? > 0) << 6)),
        "auto" => vec![set(0x49F, 4, 0x3F | on(target)? << 6)],
        "ac" => vec![set(0x49F, 5, 0x3F | on(target)? << 6)],
        "recirculation" => released(set(0x49F, 4, 0xF3 | on(target)? << 2)),
        "ventMode" => match target.as_i64()? {
            7 | 9 | 10 if nq5_260319 => return None,
            m @ (1 | 2 | 3 | 4 | 7 | 9 | 10) => vec![set(0x49F, 3, ((m as u8) << 4) | 0x0F)],
            _ => return None,
        },
        "driverSeatHeating" | "passengerSeatHeating" => {
            let state = match target.as_i64()? {
                0 => 2,
                l @ 1..=3 => l as u8 + 5,
                l @ -3..=-1 => (2 - l) as u8,
                _ => return None,
            };
            let value = if key == "driverSeatHeating" { state << 4 | 0x0F } else { 0xF0 | state };
            vec![set(0x4A2, 4, value), set(0x4A2, 4, 0xFF)]
        }
        "rearLeftSeatHeating" | "rearRightSeatHeating" if nq5_260319 => return None,
        "rearLeftSeatHeating" | "rearRightSeatHeating" => {
            let state = match target.as_i64()? {
                0 => 2,
                l @ 1..=3 => l as u8 + 5,
                l @ -3..=-1 => (2 - l) as u8,
                _ => return None,
            };
            let value = if key == "rearLeftSeatHeating" { state << 4 | 0x0F } else { 0xF0 | state };
            vec![set(0x4A2, 5, value), set(0x4A2, 5, 0xFF)]
        }
        _ => return None,
    })
}

/// 2D (`SecondeLow` / Elantra CN7_PE / Inster) commands from AppClimateModel::mmusSetUSMCANMicomRecv2D
/// and AppVH VH_SecondLowVehicleManager. On 2D, both slider drag and arrows step 0.5 C via 0x034 d0.
fn command_2d(key: &str, target: &Value, now: &Value, step: bool) -> Option<Vec<Frame>> {
    let on = |v: &Value| v.as_bool().map(u8::from);
    Some(match key {
        "driverTargetC" | "passengerTargetC" => {
            let (t, now) = (target.as_f64()?, now.as_f64()?);
            let driver = key == "driverTargetC";
            let up = t > now;
            vec![set(0x034, 0, match (driver, up) {
                (true, true) => 0xFD,
                (true, false) => 0xFE,
                (false, true) => 0xF7,
                (false, false) => 0xFB,
            })]
        }
        "zonesSynced" => vec![set(0x036, 3, if target.as_bool()? { 0xEF } else { 0xDF })],
        "fanLevel" => match target.as_i64()? {
            l @ 1..=8 => vec![set(0x034, 1, 0xF0 | (l as u8 + 1))],
            _ => return None,
        },
        "on" => match target.as_bool()? {
            true => vec![set(0x034, 4, 0xFD)],
            false => vec![set(0x034, 1, 0xF0), set(0x034, 4, 0xF7)],
        },
        "maxDefrost" => match (target.as_bool()?, step) {
            (true, _) => vec![set(0x034, 5, 0xDF), set(0x034, 5, 0xFF)],
            (false, false) => vec![set(0x034, 4, 0xFD)],
            (false, true) => vec![set(0x034, 3, 0xF2)],
        },
        "rearWindowHeating" => vec![set(0x038, 1, 0xFC | u8::from(target.as_i64()? > 0)), set(0x038, 1, 0xFF)],
        "auto" => vec![set(0x034, 4, 0xFC | on(target)?)],
        "ac" => vec![set(0x034, 5, 0xFC | on(target)?)],
        "recirculation" => vec![set(0x034, 4, 0xCF | (on(target)? << 4)), set(0x034, 4, 0xFF)],
        "ventMode" => match target.as_i64()? {
            m @ 1..=4 => vec![set(0x034, 3, 0xF0 | m as u8)],
            _ => return None,
        },
        "driverSeatHeating" | "passengerSeatHeating" => {
            let state = match target.as_i64()? {
                0 => 2,
                l @ 1..=3 => l as u8 + 5,
                l @ -3..=-1 => (2 - l) as u8,
                _ => return None,
            };
            let d5 = if key == "driverSeatHeating" { 0xF0 | state } else { (state << 4) | 0x0F };
            vec![seat_2d(d5), SEAT_2D_RELEASE]
        }
        _ => return None,
    })
}

/// Buttons of the 2D climate panel that do something else when pressed again: AUTO, also as "climate on"
/// (the same 0x034 d4=0xFD), and the front defrost.
fn single_shot_on_2d(key: &str, target: &Value) -> bool {
    matches!(key, "auto" | "on" | "maxDefrost") && *target == json!(true)
}

/// Goals whose command must not be sent twice: those of the 2D panel, and AUTO (also as "climate on") on 260319.
fn single_shot(is_2d: bool, key: &str, target: &Value) -> bool {
    (is_2d && single_shot_on_2d(key, target))
        || (climate_can::nq5_260319() && matches!(key, "auto" | "on") && *target == json!(true))
}

fn command_for(is_2d: bool, key: &str, target: &Value, now: &Value, step: bool) -> Option<Vec<Frame>> {
    if is_2d {
        command_2d(key, target, now, step)
    } else {
        command(key, target, now, step)
    }
}

#[derive(Debug)]
struct Goal {
    key: &'static str,
    target: Value,
    seen: Value,
    asked: Instant,
    sent: Option<Instant>,
    /// sends since the car last moved, and in all
    tries: u32,
    total: u32,
    step: bool,
}

#[derive(Default)]
pub struct Commands {
    goals: Vec<Goal>,
    /// the car before MAX A/C, and whether its goals are under way
    before_max: Option<Map<String, Value>>,
    max_under_way: bool,
    /// when MAX was switched; its goals have the same time. And what is being restored, while switching it off
    max_at: Option<Instant>,
    restoring: Option<Map<String, Value>>,
    /// the vent mode before the defrost, None with AUTO
    before_defrost: Option<Value>,
    /// 260319: the last press of the AUTO button
    auto_pressed: Option<Instant>,
    temperature_at: Option<Instant>,
    /// true when Full CarPlay Ultra (Climate app with dedicated AUTO button) is active
    ultra: bool,
}

/// Compare target vs live car value (using 0.05 C tolerance for temperature setpoints).
fn values_match(key: &str, a: &Value, b: &Value) -> bool {
    if TEMPERATURES.contains(&key)
        && let (Some(fa), Some(fb)) = (a.as_f64(), b.as_f64())
    {
        return (fa - fb).abs() < 0.05;
    }
    a == b
}

/// True when the goal itself wakes the HVAC from OFF (`on`, `maxDefrost`, `auto`, `ac`, or `fanLevel` 1..=8).
/// On 260319 only the first two were tried with the climate off (the fan goes through `on`, see ask).
fn wakes_from_off(key: &str, target: &Value) -> bool {
    if climate_can::nq5_260319() {
        return matches!(key, "on" | "maxDefrost") && *target == json!(true);
    }
    matches!(
        (key, target),
        ("on" | "maxDefrost" | "auto" | "ac", Value::Bool(true))
    ) || (key == "fanLevel" && target.as_i64().is_some_and(|l| (1..=8).contains(&l)))
}

/// These work with the climate off, and MAX or off does not touch them.
fn stands_alone(key: &str) -> bool {
    key.ends_with("SeatHeating") || key == "rearWindowHeating"
}

/// what the car shows, with the vent mode canonicalized to the commandable code
fn shown(frames: &Frames) -> Map<String, Value> {
    let mut c = frames.climate();
    if let Some(m) = frames.vent_mode() {
        let m = if frames.has_2d_climate_frames() {
            m
        } else {
            match m {
                11 => 7,
                12 => 4,
                13 => 9,
                5 | 6 | 14 => 10,
                other => other,
            }
        };
        c.insert("ventMode".into(), json!(m));
    }
    c
}

impl Commands {
    pub fn set_ultra(&mut self, ultra: bool) {
        self.ultra = ultra;
    }

    /// what the phone wrote (`written`: the keys, `phone`: the values it now shows). Returns log lines.
    pub fn ask(&mut self, allowed: Allowed, written: &[&'static str], phone: &Map<String, Value>, frames: &Frames, at: Instant) -> Vec<String> {
        let mut log = Vec::new();
        let car = shown(frames);
        let is_2d = frames.has_2d_climate_frames();
        let nq5_260319 = climate_can::nq5_260319();
        let is = |k: &str, v: Value| car.get(k) == Some(&v);
        let mut wanted: Vec<(&'static str, Value)> = Vec::new();
        let mut vents_done = false;
        // Off is off: nothing that is still on its way may switch the climate on again. And another setting
        // while the car is going to MAX ends MAX, as on the car's own panel. What the phone sends together
        // with MAX does not.
        let number = |k: &str| phone.get(k).and_then(Value::as_f64);
        let off = |k: &str| (k == "on" && phone.get(k) == Some(&json!(false))) || (k == "fanLevel" && number(k) == Some(0.0));
        if allowed.takes("on") && written.iter().any(|&k| off(k)) {
            self.goals.retain(|g| stands_alone(g.key));
            self.end_max();
        } else if self.max_under_way
            && self.before_max.is_some()
            && !written.contains(&"maxAc")
            && written.iter().any(|&k| allowed.takes(k) && (TEMPERATURES.contains(&k) || matches!(k, "fanLevel" | "auto")))
            && self.max_at.is_some_and(|t| at.saturating_duration_since(t) >= TOGETHER)
            && is("on", json!(true))
        {
            let max_at = self.max_at;
            self.goals.retain(|g| Some(g.asked) != max_at);
            self.end_max();
            log.push("MAX A/C ended: another setting was chosen on the way to it".into());
        }
        for &name in written {
            let (key, target) = if VENTS.contains(&name) {
                if std::mem::replace(&mut vents_done, true) {
                    continue;
                }
                let open = VENTS.map(|v| phone.get(v) == Some(&json!(true)));
                ("ventMode", match open {
                    [false, true, false] => json!(1),
                    [false, true, true] => json!(2),
                    [false, false, true] => json!(3),
                    [true, false, true] => json!(4),
                    [true, true, false] if !is_2d => json!(7),
                    [true, true, true] if !is_2d => json!(9),
                    [true, false, false] if !is_2d => json!(10),
                    _ => json!(null),
                })
            } else {
                (name, phone.get(name).cloned().unwrap_or(Value::Null))
            };
            let yes = target == json!(true) || target.as_i64().is_some_and(|l| l > 0);
            match key {
                "fanLevel" if target.as_i64() == Some(0) && allowed.takes("on") => {
                    wanted.push(("on", json!(false)));
                }
                // 260319: up from 0 is the way back on. AUTO picks the blower step
                "fanLevel" if nq5_260319 && yes && frames.is_off() => {
                    wanted.push(("on", json!(true)));
                }
                "maxAc" if allowed.takes(key) && yes && (!nq5_260319 || is("on", json!(true))) => {
                    // halfway there or back, the car shows neither the old values nor MAX
                    if self.max_under_way {
                        self.before_max = self.before_max.take().or(self.restoring.take()).or_else(|| Some(car.clone()));
                    } else if !is("maxAc", json!(true)) {
                        self.before_max = Some(car.clone());
                    }
                    self.max_under_way = true;
                    self.max_at = Some(at);
                    // Push fanLevel=8 and ac=true first so HVAC wakes from OFF before Lo setpoints leave.
                    wanted.extend([("fanLevel", json!(8)), ("ac", json!(true))]);
                    let lo_target = if is_2d { LO_2D } else { LOWEST };
                    wanted.push(("driverTargetC", json!(lo_target)));
                    // with SYNC on the passenger side follows by itself
                    if !is("zonesSynced", json!(true)) {
                        wanted.push(("passengerTargetC", json!(lo_target)));
                    }
                    if is_2d {
                        wanted.push(("recirculation", json!(true)));
                    }
                }
                "maxAc" if allowed.takes(key)
                    && !yes
                    && (is("maxAc", json!(true)) || (self.max_under_way && self.before_max.is_some())) =>
                {
                    // also before MAX has arrived: then the rest of the way there is not wanted any more
                    if self.max_under_way {
                        self.goals.retain(|g| stands_alone(g.key));
                    }
                    self.max_under_way = true;
                    self.max_at = Some(at);
                    let before = self.before_max.take().unwrap_or_default();
                    self.restoring = Some(before.clone());
                    let was_auto = before.get("auto") != Some(&json!(false));
                    let keys: &[&'static str] = if was_auto {
                        if is_2d {
                            &["driverTargetC", "passengerTargetC", "recirculation"]
                        } else {
                            &["driverTargetC", "passengerTargetC"]
                        }
                    } else if is_2d {
                        &["driverTargetC", "passengerTargetC", "ac", "fanLevel", "recirculation"]
                    } else {
                        &["driverTargetC", "passengerTargetC", "ac", "fanLevel"]
                    };
                    for &k in keys {
                        if k == "passengerTargetC" && is("zonesSynced", json!(true)) {
                            continue;
                        }
                        // nothing remembered (a restart in between): AUTO at 22 C
                        let default = if k.ends_with("TargetC") { json!(22.0) } else { Value::Null };
                        let val = before.get(k).cloned().unwrap_or(default);
                        if !val.is_null() {
                            wanted.push((k, val));
                        }
                    }
                    if was_auto {
                        wanted.push(("auto", json!(true)));
                    }
                }
                "frontWindowHeating" | "maxDefrost" => {
                    if yes && !is("maxDefrost", json!(true)) {
                        let manual = is("auto", json!(false)) && is("on", json!(true));
                        self.before_defrost = car
                            .get("ventMode")
                            .filter(|m| {
                                manual
                                    && match m.as_i64().unwrap_or(0) {
                                        1..=4 => true,
                                        7 | 9 | 10 if !is_2d && !nq5_260319 => true,
                                        _ => false,
                                    }
                            })
                            .cloned();
                    }
                    match self.before_defrost.clone() {
                        Some(mode) if !yes && is("maxDefrost", json!(true)) => wanted.push(("ventMode", mode)),
                        _ => wanted.push(("maxDefrost", json!(yes))),
                    }
                }
                // Siri's "set the climate to 20" is the temperature and, at once, "A/C on" - which makes
                // the car leave AUTO; "climate on AUTO" is only "A/C on". A finger can do neither on 3DHigh
                // Classic dock (car test of 2026-12-22). Never hijack ac -> true into AUTO in CarPlay Ultra
                // (which has a dedicated AUTO toggle), on 2D buses, or while MAX A/C is active.
                "ac" if yes && self.temperature_at.is_some_and(|t| at - t < TOGETHER) && is("auto", json!(true)) => {
                    log.push("command ac -> true: nothing sent, it came with a temperature and AUTO decides".into());
                }
                "ac" if yes
                    && !self.ultra
                    && !is_2d
                    && !self.max_under_way
                    && is("on", json!(true))
                    && !is("maxAc", json!(true))
                    && self.temperature_at.is_none_or(|t| at - t >= TOGETHER)
                    && is("ac", json!(true))
                    && is("auto", json!(false)) =>
                {
                    log.push("command ac -> true: already so, taken as AUTO (Siri)".into());
                    wanted.push(("auto", json!(true)));
                }
                _ => {
                    if TEMPERATURES.contains(&key) {
                        self.temperature_at = Some(at);
                    }
                    wanted.push((key, target));
                }
            }
        }
        let waking_batch = self.max_under_way || wanted.iter().any(|(k, t)| wakes_from_off(k, t));
        for (key, mut target) in wanted {
            let now = car.get(key).cloned().unwrap_or(Value::Null);
            // VEH-22: snap incoming temperature setpoints to 0.5 C steps before gap adjustment.
            if TEMPERATURES.contains(&key)
                && let Some(t) = target.as_f64()
            {
                let snapped = (t * 2.0).round() / 2.0;
                target = json!(snapped);
            }
            // EU Type B (2D CF_Datc_TempDisp_Sts != 0 and 3DHigh) setpoints jump directly
            // 16.0 (LO) <-> 17.0..=27.0 <-> 28.0 (HI) with no 16.5 or 27.5 on the car: snap
            // those two gap values in the direction of travel so 2D step pulses never bounce.
            if TEMPERATURES.contains(&key)
                && !frames.is_2d_type_a()
                && let (Some(t), Some(cur)) = (target.as_f64(), now.as_f64())
            {
                if (t - 16.5).abs() < 0.01 {
                    target = json!(if cur <= LO_2D { LOWEST } else { LO_2D });
                } else if (t - 27.5).abs() < 0.01 {
                    target = json!(if cur >= 28.0 { HIGHEST } else { 28.0 });
                }
            }
            let is_slider = TEMPERATURES.contains(&key)
                || key == "fanLevel"
                || key.ends_with("SeatHeating");
            let prev_sent = self
                .goals
                .iter()
                .find(|g| g.key == key && is_slider && !values_match(key, &g.target, &now))
                .and_then(|g| g.sent);
            // a fan slider drawn up from off writes "on" at every step: once more would be the next AUTO level
            if nq5_260319
                && single_shot(is_2d, key, &target)
                && self.goals.iter().any(|g| g.total > 0 && g.key == key && g.target == target)
            {
                log.push(format!("command {key} -> {target}: already sent"));
                continue;
            }
            self.goals.retain(|g| g.key != key);
            let apart = stands_alone(key);
            // VEH-03 + VEH-04: require live CAN climate frames matching the configured 2D vs 3DHigh family
            let family_live_ok = if climate_can::is_2d() {
                frames.has_live_2d_climate_frames()
            } else {
                frames.has_live_3dhigh_climate_frames()
            };
            let same_car = family_live_ok
                && car.contains_key("zonesSynced")
                && car.contains_key("ventMode");
            let wakes = wakes_from_off(key, &target) || (self.max_under_way && waking_batch);
            let refused = if !allowed.takes(key) {
                Some("not allowed")
            } else if !same_car {
                Some("no climate frames of a supported car")
            } else if now.is_null() && key != "rearWindowHeating" {
                Some("the car has not shown this value yet")
            } else if !apart && !wakes && car.get("on") != Some(&json!(true)) {
                Some("the climate is off")
            } else if steps(key, frames).zip(target.as_i64()).is_some_and(|((heat, vent), l)| l > heat || l < -vent) {
                Some("this seat does not have it")
            } else if command_for(is_2d, key, &target, &now, false).is_none() {
                Some("no command for it")
            } else {
                None
            };
            if let Some(why) = refused {
                log.push(format!("command {key} -> {target}: nothing sent, {why}"));
            } else if values_match(key, &now, &target) {
                log.push(format!("command {key} -> {target}: already so"));
            } else {
                log.push(format!("command {key}: {now} -> {target}"));
                self.goals.push(Goal { key, target, seen: now, asked: at, sent: prev_sent, tries: 0, total: 0, step: false });
            }
        }
        log
    }

    pub fn is_empty(&self) -> bool {
        self.goals.is_empty()
    }
    /// what this key is on its way to, if anything
    pub fn target(&self, key: &str) -> Option<&Value> {
        self.goals.iter().find(|g| g.key == key).map(|g| &g.target)
    }
    pub fn clear(&mut self) {
        self.goals.clear();
        self.end_max();
    }
    fn end_max(&mut self) {
        self.max_under_way = false;
        self.max_at = None;
        self.restoring = None;
    }

    /// the values the phone must not get back yet: the car is still on its way to them
    /// (including coupled neighbour characteristics that LIVI's rules.rs or the car's HVAC
    /// mutates alongside an active goal, preventing contradicting same-turn updateNotify bursts).
    pub fn pending(&self, key: &str) -> bool {
        let is_vent = VENTS.contains(&key) || key == "ventsAuto" || key == "ventMode";
        let is_defrost = key == "maxDefrost" || key == "frontWindowHeating";
        let is_temp_or_sync = TEMPERATURES.contains(&key) || key == "zonesSynced";
        let is_auto = key == "auto" || key == "fanAuto";
        let is_hvac = is_vent
            || is_defrost
            || is_temp_or_sync
            || is_auto
            || matches!(key, "on" | "maxAc" | "fanLevel" | "ac" | "recirculation");
        if self.max_under_way && !self.goals.is_empty() && is_hvac {
            return true;
        }
        self.goals.iter().any(|g| {
            g.key == key
                || match g.key {
                    "on" => is_hvac,
                    "fanLevel" => is_auto || key == "maxAc",
                    "driverTargetC" | "passengerTargetC" | "zonesSynced" => {
                        is_temp_or_sync || key == "maxAc"
                    }
                    "ventMode" | "maxDefrost" => {
                        is_vent || is_defrost || is_auto || matches!(key, "ac" | "fanLevel" | "maxAc")
                    }
                    "auto" => {
                        is_auto || is_vent || is_defrost || matches!(key, "fanLevel" | "ac" | "recirculation" | "maxAc")
                    }
                    "ac" | "recirculation" => key == "maxAc",
                    _ => false,
                }
        })
    }

    /// what to send now (one goal at a time per call), and log lines
    pub fn next(&mut self, frames: &Frames, now: Instant) -> (Vec<Frame>, Vec<String>) {
        let car = shown(frames);
        let is_2d = frames.has_2d_climate_frames();
        let mut log = Vec::new();
        self.goals.retain_mut(|g| {
            let value = car.get(g.key).cloned().unwrap_or(Value::Null);
            if values_match(g.key, &value, &g.target) {
                log.push(format!("command {} -> {}: the car did it ({} sent)", g.key, g.target, g.total));
                return false;
            }
            // the rear window's state may be on another frame than expected: once, without a confirmation
            if value.is_null() && g.total > 0 {
                log.push(format!("command {} -> {}: sent once, the car does not show this value", g.key, g.target));
                return false;
            }
            if value != g.seen {
                g.seen = value;
                g.tries = 0;
            }
            // On 2D, repeating AUTO ON (0x034 d4=0xFD) cycles Auto Intensity (Low->Med->High) and
            // repeating Front Defrost (0x034 d5=0xDF) toggles defrost off: cap them to single-shot.
            let once = single_shot(is_2d, g.key, &g.target);
            let retry_wait = if once { RETRY_2D_TOGGLE } else { RETRY };
            let max_tries = if once { 1 } else { TRIES };
            let waited = g.sent.is_none_or(|t| now.saturating_duration_since(t) >= retry_wait);
            if waited && (g.tries >= max_tries || g.total >= STEPS) {
                log.push(format!("command {} -> {}: given up at {} ({} sent)", g.key, g.target, g.seen, g.total));
                return false;
            }
            true
        });
        self.max_under_way &= !self.goals.is_empty();
        if !self.max_under_way {
            self.end_max();
        }
        for g in &mut self.goals {
            // On 2D step-only temperature sliders (0x034 d0), wait for the live slider drag to settle
            // unless part of a one-tap MAX A/C transition.
            if is_2d
                && !self.max_under_way
                && TEMPERATURES.contains(&g.key)
                && now.saturating_duration_since(g.asked) < SLIDER_SETTLE_2D
            {
                continue;
            }
            // the car answered with another value: the next notch may follow after the step gap
            let step_gap = if is_2d && TEMPERATURES.contains(&g.key) { GAP_2D_TEMP } else { GAP };
            let once = single_shot(is_2d, g.key, &g.target);
            let wait = if g.tries == 0 {
                step_gap
            } else if once {
                RETRY_2D_TOGGLE
            } else {
                RETRY
            };
            if g.sent.is_some_and(|t| now.saturating_duration_since(t) < wait) {
                continue;
            }
            // the direct setpoint did not work: the arrows of the stock screen
            g.step |= g.total > 0 && (TEMPERATURES.contains(&g.key) || g.key == "maxDefrost");
            let Some(out) = command_for(is_2d, g.key, &on_the_car(g.key, &g.target, frames), &g.seen, g.step) else { continue };
            // 260319: the AUTO button is also "on" and "defrost off", and pressed while AUTO is on it is the next level.
            // Within this time the car may not have shown yet what the last press did.
            if climate_can::nq5_260319() && out.contains(&set(0x49F, 4, AUTO_BUTTON)) {
                if self.auto_pressed.is_some_and(|t| now.saturating_duration_since(t) < AUTO_SHOWN) {
                    continue;
                }
                self.auto_pressed = Some(now);
            }
            g.sent = Some(now);
            g.tries += 1;
            g.total += 1;
            return (out, log);
        }
        (Vec::new(), log)
    }
}

pub fn hex(f: &Frame) -> String {
    f.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(" ")
}

pub fn hex_compact(f: &Frame) -> String {
    f.iter().map(|b| format!("{b:02X}")).collect()
}

pub fn parse_hex_frame(s: &str) -> Option<Frame> {
    let s = s.trim();
    if s.len() != 22 {
        return None;
    }
    let mut out = [0u8; 11];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = u8::from_str_radix(s.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(out)
}

/// Runs `<program> call-pair <delay_ms> <press_hex> <release_hex>`: atomic press+release inside
/// one child process ignoring SIGTERM during the <=300 ms hold so press-without-release cannot happen.
pub fn deliver_pair(program: &str, delay_ms: u64, press: &Frame, release: &Frame) -> Result<(), String> {
    use std::process::{Command, Stdio};
    let out = Command::new(program)
        .args(["call-pair", &delay_ms.to_string(), &hex_compact(press), &hex_compact(release)])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{program}: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let why = String::from_utf8_lossy(&out.stderr).trim().to_string();
    Err(if why.is_empty() { format!("failed ({})", out.status) } else { why })
}

/// Runs `<program> call <11 bytes>`: a copy of this program, staged by the bridge under a file name the
/// micom daemon listens to (it looks at /proc/<pid>/exe of whoever calls it).
pub fn deliver(program: &str, frame: &Frame) -> Result<(), String> {
    use std::process::{Command, Stdio};
    let out = Command::new(program)
        .arg("call")
        .args(frame.iter().map(u8::to_string))
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{program}: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let why = String::from_utf8_lossy(&out.stderr).trim().to_string();
    Err(if why.is_empty() { format!("failed ({})", out.status) } else { why })
}

/// Runs `<program> ask-initial`: asks `com.lge.car.micom` `/Can` for a one-shot emission of the
/// current DATC climate (`SetDATCInitialRequest`) and USM seat/body (`SetUSMInitialRequest`) CAN
/// frames (the exact read-only queries `AppHomeScreen` makes at boot) so `iap2vs` immediately sees
/// live climate state even when CarPlay Ultra is enabled minutes after boot without touching HVAC.
/// Not on 260319, where it was never tried.
pub fn request_initial(program: &str) -> Result<(), String> {
    if climate_can::nq5_260319() {
        return Err("not asked for on this firmware".into());
    }
    use std::process::{Command, Stdio};
    let out = Command::new(program)
        .arg("ask-initial")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{program}: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let why = String::from_utf8_lossy(&out.stderr).trim().to_string();
    Err(if why.is_empty() { format!("failed ({})", out.status) } else { why })
}

/// One D-Bus method call, com.lge.car.micom /Can com.lge.car.micom.can SetCANMicomRecv(ay), and its
/// answer. Written out because the unit may have no busctl; it can call nothing else.
#[cfg(unix)]
pub mod bus {
    use super::Frame;
    use std::io::{self, Read, Write};
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    const SOCKETS: [&str; 2] = ["/run/dbus/system_bus_socket", "/var/run/dbus/system_bus_socket"];

    fn pad(b: &mut Vec<u8>, to: usize) {
        b.resize(b.len().div_ceil(to) * to, 0);
    }

    /// little-endian method call; the fields are (code, signature, text)
    pub(super) fn message(serial: u32, fields: &[(u8, &str, &str)], body: &[u8]) -> Vec<u8> {
        let mut m = vec![b'l', 1, 0, 1];
        m.extend((body.len() as u32).to_le_bytes());
        m.extend(serial.to_le_bytes());
        m.extend([0; 4]);
        for (code, signature, text) in fields {
            pad(&mut m, 8);
            m.extend([*code, 1, signature.as_bytes()[0], 0]);
            if *signature == "g" {
                m.push(text.len() as u8);
            } else {
                pad(&mut m, 4);
                m.extend((text.len() as u32).to_le_bytes());
            }
            m.extend(text.as_bytes());
            m.push(0);
        }
        let fields_len = (m.len() - 16) as u32;
        m[12..16].copy_from_slice(&fields_len.to_le_bytes());
        pad(&mut m, 8);
        m.extend(body);
        m
    }

    /// (type, reply serial, error name)
    fn answer(s: &mut UnixStream) -> io::Result<(u8, u32, String)> {
        let bad = || io::Error::new(io::ErrorKind::InvalidData, "unreadable D-Bus message");
        let mut head = [0u8; 16];
        s.read_exact(&mut head)?;
        let u = |b: &[u8]| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize;
        let (body, fields) = (u(&head[4..]), u(&head[12..]));
        if head[0] != b'l' || body > 1 << 20 || fields > 1 << 16 {
            return Err(bad());
        }
        let mut rest = vec![0u8; fields.div_ceil(8) * 8 + body];
        s.read_exact(&mut rest)?;
        let (mut at, mut reply, mut error) = (0usize, 0u32, String::new());
        while at < fields {
            let kind = *rest.get(at + 2).ok_or_else(bad)?;
            let code = rest[at];
            let end = match kind {
                b'u' => {
                    let v = rest.get(at + 4..at + 8).ok_or_else(bad)?;
                    if code == 5 {
                        reply = u(v) as u32;
                    }
                    at + 8
                }
                b's' | b'o' => {
                    let n = u(rest.get(at + 4..at + 8).ok_or_else(bad)?);
                    let text = rest.get(at + 8..at + 8 + n).ok_or_else(bad)?;
                    if code == 4 {
                        error = String::from_utf8_lossy(text).into_owned();
                    }
                    at + 8 + n + 1
                }
                b'g' => at + 4 + 1 + usize::from(*rest.get(at + 4).ok_or_else(bad)?) + 1,
                _ => return Err(bad()),
            };
            at = end.div_ceil(8) * 8;
        }
        Ok((head[1], reply, error))
    }

    fn wait(s: &mut UnixStream, serial: u32) -> io::Result<()> {
        // signals (NameAcquired) come in between
        for _ in 0..100 {
            match answer(s)? {
                (2, r, _) if r == serial => return Ok(()),
                (3, r, e) if r == serial => return Err(io::Error::other(e)),
                _ => {}
            }
        }
        Err(io::Error::other("no answer among 100 messages"))
    }

    fn connect_and_hello() -> io::Result<UnixStream> {
        let mut s = UnixStream::connect(SOCKETS[0]).or_else(|_| UnixStream::connect(SOCKETS[1]))?;
        s.set_read_timeout(Some(Duration::from_secs(2)))?;
        s.set_write_timeout(Some(Duration::from_secs(2)))?;
        let uid: String = unsafe { libc::getuid() }.to_string().bytes().map(|b| format!("{b:02x}")).collect();
        s.write_all(format!("\0AUTH EXTERNAL {uid}\r\n").as_bytes())?;
        let mut line = Vec::new();
        while !line.ends_with(b"\r\n") && line.len() < 512 {
            let mut b = [0u8];
            s.read_exact(&mut b)?;
            line.push(b[0]);
        }
        if !line.starts_with(b"OK ") {
            return Err(io::Error::other(format!("D-Bus login: {}", String::from_utf8_lossy(&line).trim())));
        }
        s.write_all(b"BEGIN\r\n")?;
        let bus = "org.freedesktop.DBus";
        s.write_all(&message(1, &[(1, "o", "/org/freedesktop/DBus"), (2, "s", bus), (3, "s", "Hello"), (6, "s", bus)], &[]))?;
        wait(&mut s, 1)?;
        Ok(s)
    }

    pub fn call(frame: &Frame) -> io::Result<()> {
        let mut s = connect_and_hello()?;
        let mut body = (frame.len() as u32).to_le_bytes().to_vec();
        body.extend(frame);
        s.write_all(&message(
            2,
            &[(1, "o", "/Can"), (2, "s", "com.lge.car.micom.can"), (3, "s", "SetCANMicomRecv"), (6, "s", "com.lge.car.micom"), (8, "g", "ay")],
            &body,
        ))?;
        wait(&mut s, 2)
    }

    /// Read-only initial state request (`SetDATCInitialRequest` + `SetUSMInitialRequest`, 0 args),
    /// matching `AppHomeScreen` at boot so MICOM broadcasts current DATC `0x380..0x384` / `0x0E038*`
    /// and USM seat/defog/wheel `0x496`/`0x475`/`0x414`/`0x418` frames onto SocketCAN immediately.
    pub fn ask_initial() -> io::Result<()> {
        let mut s = connect_and_hello()?;
        for (serial, member) in [(2u32, "SetDATCInitialRequest"), (3u32, "SetUSMInitialRequest")] {
            s.write_all(&message(
                serial,
                &[
                    (1, "o", "/Can"),
                    (2, "s", "com.lge.car.micom.can"),
                    (3, "s", member),
                    (6, "s", "com.lge.car.micom"),
                ],
                &[],
            ))?;
            wait(&mut s, serial)?;
        }
        Ok(())
    }
}

/// One press of the steering wheel heating key (0x4CA d6: 0x7F press, then 0x3F release 300 ms later),
/// matching AppHomeScreen's climate panel.
pub fn wheel_heat_press() -> Vec<Frame> {
    vec![set(0x4CA, 6, 0x7F), set(0x4CA, 6, 0x3F)]
}

/// `call` refuses anything that is not one of command()'s / command_2d()'s frames (or wheel_heat_press())
pub fn known(f: &Frame) -> bool {
    if climate_can::nq5_260319() {
        return known_260319(f);
    }
    if *f == SEAT_2D_RELEASE {
        return true;
    }
    if f[..8] == [0x00, 0x3D, 0x08, 0x00, 0xFF, 0xFF, 0xFF, 0xFF] && f[9..] == [0xFF, 0xFF] {
        let v = f[8];
        let s = |n: u8| matches!(n, 2..=8);
        return (v & 0x0F == 0x0F && s(v >> 4)) || (v >> 4 == 0x0F && s(v & 0x0F));
    }
    let id = u16::from_be_bytes([f[0], f[1]]);
    let set: Vec<(usize, u8)> = f[3..].iter().copied().enumerate().filter(|(_, b)| *b != 0xFF).collect();
    f[2] == 8
        && match (id, &set[..]) {
            (0x4A0, [(0 | 6, 6..=26)]) => true,
            (0x4A0, [(3, 0xF7 | 0xFB)]) => true,
            (0x49F, [(0, 0x7F | 0xBF | 0xDF | 0xEF)]) => true,
            (0x49F, [] | [(1, OFF)] | [(5, DEFROST)]) => true,
            (0x49F, [(1, v)]) => v & 0x0F == 0x0F && (2..=9).contains(&(v >> 4)),
            (0x49F, [(3, v)]) => v & 0x0F == 0x0F && matches!(v >> 4, 1 | 2 | 3 | 4 | 7 | 9 | 10),
            (0x49F, [(4 | 5, 0x3F | 0x7F)]) => true,
            (0x49F, [(4, 0xF3 | 0xF7)]) => true,
            (0x4A2 | 0x4A1, []) => true,
            // rear window heating only: d0 and d3 of this id move the side windows
            (0x4A1, [(1, 0x3F | 0x7F)]) => true,
            (0x4A2, [(4 | 5, v)]) => {
                let s = |n: u8| matches!(n, 2..=8);
                (v & 0x0F == 0x0F && s(v >> 4)) || (v >> 4 == 0x0F && s(v & 0x0F))
            }
            (0x4CA, [(6, 0x3F | 0x7F)]) => true,
            // 2D (SecondeLow / Elantra CN7_PE / Inster)
            (0x034, []) => true,
            (0x034, [(0, 0xFD | 0xFE | 0xF7 | 0xFB)]) => true,
            (0x034, [(1, 0xF0 | 0xF2..=0xF9)]) => true,
            (0x034, [(3, 0xF1..=0xF4)]) => true,
            (0x034, [(4, 0xFC | 0xFD | 0xF7 | 0xCF | 0xDF)]) => true,
            (0x034, [(5, 0xFC | 0xFD | 0xDF)]) => true,
            (0x036, [(3, 0xDF | 0xEF)]) => true,
            // 0x038 d0 and d3 move the side windows on 2D: only rear window heating (d1.0) is accepted
            (0x038, [] | [(1, 0xFC | 0xFD)]) => true,
            _ => false,
        }
}

/// The same for firmware 260319: exactly what command() returns there
fn known_260319(f: &Frame) -> bool {
    let id = u16::from_be_bytes([f[0], f[1]]);
    let set: Vec<(usize, u8)> = f[3..].iter().copied().enumerate().filter(|(_, b)| *b != 0xFF).collect();
    let seat = |n: u8| matches!(n, 2..=8);
    f[2] == 8
        && match (id, &set[..]) {
            (0x4A0, [(0 | 6, 6..=26) | (3, 0xF7 | 0xFB)]) => true,
            (0x49F, [(0, 0x7F | 0xBF | 0xDF | 0xEF) | (1, OFF) | (4, OFF_TOO) | (5, DEFROST)]) => true,
            (0x49F, [(1, v)]) => v & 0x0F == 0x0F && (2..=9).contains(&(v >> 4)),
            (0x49F, [(3, v)]) => v & 0x0F == 0x0F && (1..=4).contains(&(v >> 4)),
            (0x49F, [(4 | 5, 0x3F | 0x7F) | (4, 0xF3 | 0xF7)]) => true,
            // rear window heating only: d0 and d3 of this id move the side windows
            (0x4A1, [(1, 0x3F | 0x7F)]) => true,
            // the seats, and their release
            (0x4A2, []) => true,
            (0x4A2, [(4, v)]) => (v & 0x0F == 0x0F && seat(v >> 4)) || (v >> 4 == 0x0F && seat(v & 0x0F)),
            _ => false,
        }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ON: &str = "E038001#0000001112131401 E038201#0000000100020900 E038301#0000001000000000 E038401#0000000400000003 496#16 475#16";
    fn feed_live(f: &mut Frames, text: &str) {
        for (id, d) in text.split_whitespace().filter_map(climate_can::parse) {
            let _ = f.take(id, &d);
        }
    }
    fn car(more: &str) -> Frames {
        let mut f = Frames::default();
        feed_live(&mut f, ON);
        feed_live(&mut f, more);
        f
    }
    fn h(f: &[Frame]) -> Vec<String> {
        f.iter().map(hex).collect()
    }

    // every expected line was printed by the stock screen's own code (AppHomeScreen 260128, emulated)
    #[test]
    fn same_bytes_as_the_stock_screen() {
        for (key, target, now, step, want) in [
            ("driverTargetC", json!(23.0), json!(20.0), false, vec!["04 A0 08 12 FF FF FF FF FF FF FF"]),
            ("driverTargetC", json!(27.0), json!(20.0), false, vec!["04 A0 08 1A FF FF FF FF FF FF FF"]),
            ("passengerTargetC", json!(23.0), json!(20.0), false, vec!["04 A0 08 FF FF FF FF FF FF 12 FF"]),
            ("driverTargetC", json!(23.0), json!(20.0), true, vec!["04 9F 08 7F FF FF FF FF FF FF FF"]),
            ("driverTargetC", json!(20.0), json!(23.0), true, vec!["04 9F 08 BF FF FF FF FF FF FF FF"]),
            ("passengerTargetC", json!(23.0), json!(20.0), true, vec!["04 9F 08 DF FF FF FF FF FF FF FF"]),
            ("passengerTargetC", json!(20.0), json!(23.0), true, vec!["04 9F 08 EF FF FF FF FF FF FF FF"]),
            ("driverTargetC", json!(16.0), json!(17.0), false, vec!["04 9F 08 BF FF FF FF FF FF FF FF"]),
            ("zonesSynced", json!(true), json!(false), false, vec!["04 A0 08 FF FF FF FB FF FF FF FF"]),
            ("zonesSynced", json!(false), json!(true), false, vec!["04 A0 08 FF FF FF F7 FF FF FF FF"]),
            ("fanLevel", json!(1), json!(3), false, vec!["04 9F 08 FF 2F FF FF FF FF FF FF"]),
            ("fanLevel", json!(8), json!(3), false, vec!["04 9F 08 FF 9F FF FF FF FF FF FF"]),
            ("auto", json!(true), json!(false), false, vec!["04 9F 08 FF FF FF FF 7F FF FF FF"]),
            ("auto", json!(false), json!(true), false, vec!["04 9F 08 FF FF FF FF 3F FF FF FF"]),
            ("ac", json!(true), json!(false), false, vec!["04 9F 08 FF FF FF FF FF 7F FF FF"]),
            ("ac", json!(false), json!(true), false, vec!["04 9F 08 FF FF FF FF FF 3F FF FF"]),
            ("ventMode", json!(2), json!(1), false, vec!["04 9F 08 FF FF FF 2F FF FF FF FF"]),
            ("driverSeatHeating", json!(0), json!(1), false, vec!["04 A2 08 FF FF FF FF 2F FF FF FF", "04 A2 08 FF FF FF FF FF FF FF FF"]),
            ("driverSeatHeating", json!(3), json!(1), false, vec!["04 A2 08 FF FF FF FF 8F FF FF FF", "04 A2 08 FF FF FF FF FF FF FF FF"]),
            ("driverSeatHeating", json!(-1), json!(0), false, vec!["04 A2 08 FF FF FF FF 3F FF FF FF", "04 A2 08 FF FF FF FF FF FF FF FF"]),
            ("passengerSeatHeating", json!(-3), json!(1), false, vec!["04 A2 08 FF FF FF FF F5 FF FF FF", "04 A2 08 FF FF FF FF FF FF FF FF"]),
            ("passengerSeatHeating", json!(1), json!(0), false, vec!["04 A2 08 FF FF FF FF F6 FF FF FF", "04 A2 08 FF FF FF FF FF FF FF FF"]),
        ] {
            let out = command(key, &target, &now, step).unwrap();
            assert_eq!(h(&out), want, "{key} {target}");
            assert!(out.iter().all(known));
        }
        for (key, target) in [("fanLevel", json!(0)), ("fanLevel", json!(9)), ("ventMode", json!(5)), ("driverSeatHeating", json!(4)), ("driverSeatHeating", json!(-4))] {
            assert!(command(key, &target, &json!(1), false).is_none(), "{key}");
        }
    }

    /// the same car on firmware 260319 (11-bit ids)
    const ON_260319: &str = "380#0000001112131401 382#0000000100020900 383#0000001000000000 384#0000000400000003 496#16 475#16";
    fn sportage(more: &str) -> Frames {
        climate_can::set_nq5_260319(true);
        let mut f = Frames::default();
        feed_live(&mut f, ON_260319);
        feed_live(&mut f, more);
        f
    }
    fn wrote(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn nq5_260319_sends_its_own_frames() {
        climate_can::set_nq5_260319(true);
        for (key, target, step, want) in [
            ("on", json!(false), false, vec!["04 9F 08 FF 0F FF FF FF FF FF FF", "04 9F 08 FF FF FF FF DF FF FF FF"]),
            ("on", json!(true), false, vec!["04 9F 08 FF FF FF FF 7F FF FF FF"]),
            ("maxDefrost", json!(true), false, vec!["04 9F 08 FF FF FF FF FF F7 FF FF"]),
            ("maxDefrost", json!(false), false, vec!["04 9F 08 FF FF FF FF 7F FF FF FF"]),
            ("maxDefrost", json!(false), true, vec!["04 9F 08 FF FF FF 2F FF FF FF FF"]),
            ("rearWindowHeating", json!(1), false, vec!["04 A1 08 FF 7F FF FF FF FF FF FF"]),
            ("recirculation", json!(true), false, vec!["04 9F 08 FF FF FF FF F7 FF FF FF"]),
            ("driverSeatHeating", json!(-1), false, vec!["04 A2 08 FF FF FF FF 3F FF FF FF", "04 A2 08 FF FF FF FF FF FF FF FF"]),
        ] {
            let out = command(key, &target, &json!(1), step).unwrap();
            assert_eq!(h(&out), want, "{key} {target}");
            assert!(out.iter().all(known), "{key} {target}");
        }
        for (key, target) in [("ventMode", json!(7)), ("ventMode", json!(9)), ("ventMode", json!(10)), ("rearLeftSeatHeating", json!(1))] {
            assert!(command(key, &target, &json!(0), false).is_none(), "{key} {target}");
        }
        // no frame of the other cars can be called there, and its second OFF frame nowhere else
        let refused = [set(0x49F, 0, 0xFF), set(0x4A1, 0, 0xFF), set(0x49F, 3, 0x7F), set(0x4A2, 5, 0x6F), set(0x4CA, 6, 0x7F), set(0x034, 4, 0xFD), SEAT_2D_RELEASE];
        assert!(refused.iter().all(|f| !known(f)));
        climate_can::set_nq5_260319(false);
        assert!(refused.iter().all(known));
        assert!(!known(&set(0x49F, 4, OFF_TOO)));
        assert_eq!(h(&command("on", &json!(false), &json!(true), false).unwrap()), vec!["04 9F 08 FF 0F FF FF FF FF FF FF", "04 9F 08 FF FF FF FF FF FF FF FF"]);
    }

    // AUTO while AUTO is on is the next AUTO level: one press, however long the car takes and however often it is written
    #[test]
    fn nq5_260319_presses_auto_once() {
        let car = sportage("382#0000000100020900");
        let t = Instant::now();
        let mut c = Commands::default();
        let auto = wrote(json!({"auto": true}));
        c.ask(Allowed::All, &["auto"], &auto, &car, t);
        assert_eq!(h(&c.next(&car, t).0), vec!["04 9F 08 FF FF FF FF 7F FF FF FF"]);
        c.ask(Allowed::All, &["auto"], &auto, &car, t + Duration::from_millis(400));
        for ms in [400, 800, 1300, 1700, 3000, 5000] {
            assert!(c.next(&car, t + Duration::from_millis(ms)).0.is_empty(), "{ms} ms");
        }
        assert!(c.is_empty());
    }

    // "on", AUTO and "defrost off" are all that button: the car has 3 s to show what the last press did
    #[test]
    fn nq5_260319_one_auto_press_for_several_commands() {
        const AUTO: &str = "04 9F 08 FF FF FF FF 7F FF FF FF";
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        let presses = |writes: &[(u64, &'static str, bool)], car: &Frames, until: u64| {
            let mut c = Commands::default();
            let mut sent = Vec::new();
            for ms in (0..=until).step_by(100) {
                for &(_, key, v) in writes.iter().filter(|w| w.0 == ms) {
                    c.ask(Allowed::All, &[key], &wrote(json!({ key: v })), car, at(ms));
                }
                sent.extend(h(&c.next(car, at(ms)).0));
            }
            sent.iter().filter(|f| *f == AUTO).count()
        };
        let manual = sportage("382#0000000100020900");
        assert_eq!(presses(&[(0, "auto", true), (100, "auto", false), (300, "auto", true)], &manual, 2900), 1);
        let off = sportage("380#0000000000000001 383#0000002000000000 384#0000000000000001");
        assert_eq!(presses(&[(0, "on", true), (1700, "on", true)], &off, 2900), 1);
        assert_eq!(presses(&[(0, "on", true), (1700, "on", true)], &off, 3500), 2, "the car did nothing: once more");
        let defrost = sportage("382#0000000500020900");
        assert_eq!(defrost.climate().get("maxDefrost"), Some(&json!(true)));
        assert_eq!(presses(&[(0, "maxDefrost", false), (200, "auto", true)], &defrost, 2900), 1);
    }

    // vent modes that cannot be sent there are not remembered as the way back from defrost
    #[test]
    fn nq5_260319_defrost_can_always_be_ended() {
        let t = Instant::now();
        for mode in 1..=14u8 {
            let mut c = Commands::default();
            let before = sportage(&format!("382#000000{mode:02X}00020900"));
            c.ask(Allowed::All, &["maxDefrost"], &wrote(json!({"maxDefrost": true})), &before, t);
            c.next(&before, t);
            let defrost = sportage("382#0000000500020900");
            c.next(&defrost, t + Duration::from_secs(1));
            c.ask(Allowed::All, &["maxDefrost"], &wrote(json!({"maxDefrost": false})), &defrost, t + Duration::from_secs(9));
            let sent = c.next(&defrost, t + Duration::from_secs(9)).0;
            if mode != 5 {
                assert!(!sent.is_empty(), "mode {mode}");
            }
        }
    }

    #[test]
    fn nq5_260319_fan_up_from_off_switches_the_climate_on() {
        let car = sportage("380#0000000000000001 383#0000002000000000 384#0000000000000001");
        assert_eq!(car.climate().get("on"), Some(&json!(false)));
        let t = Instant::now();
        let mut c = Commands::default();
        let mut sent = Vec::new();
        // the slider writes every step on its way up
        for step in 1..=3u64 {
            let at = t + Duration::from_millis(step * 150);
            c.ask(Allowed::All, &["fanLevel"], &wrote(json!({"fanLevel": step})), &car, at);
            sent.extend(c.next(&car, at).0);
        }
        assert_eq!(h(&sent), vec!["04 9F 08 FF FF FF FF 7F FF FF FF"]);
        // the temperature not heard yet: the climate may be on, and AUTO would be its next level
        climate_can::set_nq5_260319(true);
        let mut unknown = Frames::default();
        feed_live(&mut unknown, "382#0000000100020900 383#0000000000000000");
        let mut c = Commands::default();
        c.ask(Allowed::All, &["fanLevel"], &wrote(json!({"fanLevel": 3})), &unknown, t);
        assert!(c.next(&unknown, t).0.is_empty());
        // MAX A/C and A/C were not tried from off
        for (key, v) in [("maxAc", json!(true)), ("ac", json!(true))] {
            let mut c = Commands::default();
            c.ask(Allowed::All, &[key], &wrote(json!({ key: v })), &car, t);
            assert!(c.is_empty(), "{key}");
        }
    }

    #[test]
    fn nothing_else_can_be_called() {
        for (id, byte, v) in [(0x4AE, 0, 1), (0x49F, 1, 0x1F), (0x49F, 5, 0xFB), (0x49F, 4, 0xFB), (0x49F, 7, 0xFD), (0x4A1, 0, 0x3F), (0x4A1, 3, 0x3F), (0x4A1, 1, 0xDF), (0x49F, 6, 0xF7), (0x4A0, 0, 5), (0x4A0, 1, 18), (0x4A2, 4, 0x1F), (0x4A2, 4, 0x9F), (0x4A2, 3, 0x3F), (0x4A2, 5, 0x1F), (0x4A2, 5, 0x9F), (0x4A2, 6, 0x2F), (0x4CA, 5, 0x7F), (0x4CA, 6, 0xFF), (0x4CA, 6, 0xBF)] {
            assert!(!known(&set(id, byte, v)), "{id:X} {byte} {v:X}");
        }
        let press = wheel_heat_press();
        assert_eq!(h(&press), vec!["04 CA 08 FF FF FF FF FF FF 7F FF", "04 CA 08 FF FF FF FF FF FF 3F FF"]);
        assert!(press.iter().all(known));
        let mut two = set(0x4A0, 0, 18);
        two[9] = 18;
        assert!(!known(&two));
    }

    #[test]
    fn only_what_is_allowed_and_known() {
        let phone = json!({"driverTargetC": 21.0, "fanLevel": 5, "on": false}).as_object().unwrap().clone();
        let mut c = Commands::default();
        c.ask(Allowed::Nothing, &["driverTargetC", "fanLevel", "on"], &phone, &car(""), Instant::now());
        assert!(c.is_empty());
        c.ask(Allowed::Temperature, &["fanLevel", "on"], &phone, &car(""), Instant::now());
        assert!(c.is_empty());
        // climate off (non-waking key), or nothing heard from the car
        c.ask(Allowed::All, &["driverTargetC"], &phone, &car("E038001#0000000000000001 E038401#0000000000000001"), Instant::now());
        c.ask(Allowed::All, &["driverTargetC", "fanLevel"], &phone, &Frames::default(), Instant::now());
        assert!(c.is_empty());
        // another car: the seat ids alone
        let seats = json!({"driverSeatHeating": 1}).as_object().unwrap().clone();
        let mut other = Frames::default();
        other.load("496#16 475#16");
        c.ask(Allowed::All, &["driverSeatHeating"], &seats, &other, Instant::now());
        assert!(c.is_empty());
        c.ask(Allowed::All, &["driverSeatHeating"], &seats, &car(""), Instant::now());
        assert!(c.pending("driverSeatHeating"));
        c.ask(Allowed::Temperature, &["driverTargetC"], &phone, &car(""), Instant::now());
        assert!(c.pending("driverTargetC") && !c.pending("fanLevel"));
    }

    #[test]
    fn on_off_and_defrost() {
        const DARK: &str = "E038001#0000000000000001 E038401#0000000000000001";
        const RELEASE: &str = "04 9F 08 FF FF FF FF FF FF FF FF";
        let ask = |key: &'static str, v: bool, f: &Frames| {
            let mut c = Commands::default();
            c.ask(Allowed::All, &[key], json!({key: v}).as_object().unwrap(), f, Instant::now());
            c
        };
        let t = Instant::now();
        // off, and the car goes dark
        let mut c = ask("on", false, &car(""));
        let out = c.next(&car(""), t).0;
        assert_eq!(h(&out), ["04 9F 08 FF 0F FF FF FF FF FF FF", RELEASE]);
        assert!(out.iter().all(known));
        assert!(c.next(&car(DARK), t + GAP).0.is_empty() && c.is_empty());
        // on, from dark; already on: nothing
        assert_eq!(h(&ask("on", true, &car(DARK)).next(&car(DARK), t).0), ["04 9F 08 FF FF FF FF 7F FF FF FF"]);
        assert!(ask("on", true, &car("")).is_empty());
        assert!(ask("on", true, &Frames::default()).is_empty());
        // defrost on, also from dark; leaving it: the button, then face and feet
        for f in [car(""), car(DARK)] {
            assert_eq!(h(&ask("maxDefrost", true, &f).next(&f, t).0), ["04 9F 08 FF FF FF FF FF F7 FF FF", RELEASE]);
        }
        let blowing = car("E038201#0000000500020900");
        let mut c = ask("maxDefrost", false, &blowing);
        assert_eq!(h(&c.next(&blowing, t).0), ["04 9F 08 FF FF FF FF 7F FF FF FF"]);
        assert_eq!(h(&c.next(&blowing, t + RETRY).0), ["04 9F 08 FF FF FF 2F FF FF FF FF"]);
        assert!(!Allowed::Temperature.takes("on") && !Allowed::Temperature.takes("maxDefrost"));
    }

    #[test]
    fn stops_when_the_car_did_it() {
        let phone = json!({"driverTargetC": 21.0}).as_object().unwrap().clone();
        let (mut c, t) = (Commands::default(), Instant::now());
        c.ask(Allowed::All, &["driverTargetC"], &phone, &car(""), Instant::now());
        assert_eq!(h(&c.next(&car(""), t).0), ["04 A0 08 0E FF FF FF FF FF FF FF"]);
        assert!(c.next(&car(""), t + GAP).0.is_empty());
        let done = car("E038001#0000000E10131401");
        assert!(c.next(&done, t + GAP).0.is_empty());
        assert!(c.is_empty());
    }

    #[test]
    fn arrows_then_gives_up() {
        let phone = json!({"driverTargetC": 23.5}).as_object().unwrap().clone();
        let (mut c, mut t) = (Commands::default(), Instant::now());
        c.ask(Allowed::All, &["driverTargetC"], &phone, &car(""), Instant::now()); // from 22.5
        c.next(&car(""), t);
        t += RETRY;
        assert_eq!(h(&c.next(&car(""), t).0), ["04 9F 08 7F FF FF FF FF FF FF FF"]);
        // one notch heard: the next follows after the gap
        let up = car("E038001#0000001212131401");
        assert!(c.next(&up, t + GAP / 2).0.is_empty());
        t += GAP;
        assert_eq!(c.next(&up, t).0.len(), 1);
        // a deaf car: 3 tries without a move, then the end
        let mut n = 1;
        while !c.is_empty() {
            t += RETRY;
            n += c.next(&up, t).0.len();
            assert!(n < 10);
        }
        assert_eq!(n, 3);
    }

    fn write(c: &mut Commands, values: Value, f: &Frames, at: Instant) -> Vec<String> {
        let phone = values.as_object().unwrap().clone();
        let keys = ["on", "fanLevel", "driverTargetC", "ac", "auto", "maxAc", "frontWindowHeating", "rearWindowHeating", "driverSeatHeating"];
        let written: Vec<_> = keys.into_iter().filter(|k| phone.contains_key(*k)).collect();
        c.ask(Allowed::All, &written, &phone, f, at)
    }
    fn goals(c: &Commands) -> Vec<(&str, Value)> {
        c.goals.iter().map(|g| (g.key, g.target.clone())).collect()
    }

    #[test]
    fn siri_keeps_auto() {
        let t = Instant::now();
        let auto = car("E038201#0000000000040800"); // AUTO, A/C off
        let mut c = Commands::default();
        write(&mut c, json!({"driverTargetC": 20.0}), &auto, t);
        write(&mut c, json!({"ac": true}), &auto, t);
        assert_eq!(goals(&c), [("driverTargetC", json!(20.0))]);
        // a tap on A/C, later
        write(&mut c, json!({"ac": true}), &auto, t + RETRY);
        assert_eq!(goals(&c).last().unwrap(), &("ac", json!(true)));
        // "A/C on" when it is on, out of AUTO: AUTO
        let mut c = Commands::default();
        write(&mut c, json!({"ac": true}), &car("E038201#0000000100010900"), t);
        assert_eq!(goals(&c), [("auto", json!(true))]);
    }

    #[test]
    fn both_window_buttons() {
        let t = Instant::now();
        let mut c = Commands::default();
        // state not heard: once; heard: until the car did it
        write(&mut c, json!({"rearWindowHeating": 1}), &car(""), t);
        assert_eq!(c.next(&car(""), t).0.len(), 2);
        assert!(c.next(&car(""), t + RETRY).0.is_empty() && c.is_empty());
        write(&mut c, json!({"rearWindowHeating": 1}), &Frames::default(), t);
        assert!(c.is_empty());
        let off = car("414#0000000000000000");
        write(&mut c, json!({"rearWindowHeating": 1}), &off, t);
        let out = c.next(&off, t).0;
        assert_eq!(h(&out), ["04 A1 08 FF 7F FF FF FF FF FF FF", "04 A1 08 FF FF FF FF FF FF FF FF"]);
        assert!(out.iter().all(known));
        let on = car("414#00000000000000F5");
        assert_eq!(on.climate()["rearWindowHeating"], json!(1));
        write(&mut c, json!({"rearWindowHeating": 0}), &on, t);
        assert_eq!(h(&c.next(&on, t).0)[0], "04 A1 08 FF 3F FF FF FF FF FF FF");
        // front: the car's defrost, and back to the vents that were open
        let mut c = Commands::default();
        let feet = car("E038201#0000000300020900");
        write(&mut c, json!({"frontWindowHeating": 1}), &feet, t);
        assert_eq!(goals(&c), [("maxDefrost", json!(true))]);
        assert!(c.pending("frontWindowHeating"));
        let defrost = car("E038201#0000000500020900");
        assert_eq!(defrost.climate()["frontWindowHeating"], json!(1));
        c.next(&defrost, t);
        write(&mut c, json!({"frontWindowHeating": 0}), &defrost, t);
        assert_eq!(goals(&c), [("ventMode", json!(3))]);
    }

    #[test]
    fn max_ac_and_back() {
        let t = Instant::now();
        let mut c = Commands::default();
        let auto = car("E038201#0000000000040800");
        write(&mut c, json!({"maxAc": true}), &auto, t);
        assert_eq!(goals(&c), [("fanLevel", json!(8)), ("ac", json!(true)), ("driverTargetC", json!(17.0))]);
        assert!(c.pending("maxAc"));
        let max = car("E038001#0000000606060601 E038201#0000000100010900 E038401#0000000900000001");
        assert_eq!(max.climate()["maxAc"], json!(true));
        c.next(&max, t);
        assert!(c.is_empty() && !c.pending("maxAc"));
        write(&mut c, json!({"maxAc": false}), &max, t);
        assert_eq!(goals(&c), [("driverTargetC", auto.climate()["driverTargetC"].clone()), ("auto", json!(true))]);
    }

    #[test]
    fn max_ac_can_be_stopped_on_the_way() {
        let t = Instant::now();
        let ms = |n| t + Duration::from_millis(n);
        let before = car("E038201#0000000300020900");
        assert_eq!(before.climate()["auto"], json!(false));
        let half = car("E038201#0000000300020900 E038401#0000000900000001"); // only the fan has moved
        let start = || {
            let mut c = Commands::default();
            write(&mut c, json!({"driverSeatHeating": 1}), &before, t);
            write(&mut c, json!({"maxAc": true}), &before, t);
            assert!(goals(&c).iter().any(|(k, _)| *k == "fanLevel"));
            c
        };
        let old = |k: &str| before.climate()[k].clone();
        let has = |c: &Commands, k: &str| goals(c).iter().find(|(g, _)| *g == k).map(|(_, v)| v.clone());

        // MAX off again: back to the values before it
        let mut c = start();
        write(&mut c, json!({"maxAc": false}), &half, ms(1000));
        assert_eq!(has(&c, "fanLevel"), Some(old("fanLevel")));
        assert!(has(&c, "driverTargetC").is_none_or(|v| v == old("driverTargetC")));
        assert!(has(&c, "driverSeatHeating").is_some(), "the seat is another matter");
        // on once more while it goes back, and off: still the values before the first one
        write(&mut c, json!({"maxAc": true}), &half, ms(2000));
        write(&mut c, json!({"maxAc": true}), &half, ms(2500));
        write(&mut c, json!({"maxAc": false}), &half, ms(3000));
        assert_eq!(has(&c, "fanLevel"), Some(old("fanLevel")));

        // climate off, both ways to say it: nothing is left that switches it on
        for wish in [json!({"on": false}), json!({"fanLevel": 0})] {
            let mut c = start();
            write(&mut c, wish, &half, ms(1000));
            assert_eq!(goals(&c).iter().filter(|(k, _)| !stands_alone(k)).cloned().collect::<Vec<_>>(), [("on", json!(false))]);
        }

        // another setting ends MAX, unless it came together with it
        for (after, ends) in [(1000, true), (100, false)] {
            let mut c = start();
            write(&mut c, json!({"driverTargetC": 23.0}), &half, ms(after));
            assert_eq!(has(&c, "driverTargetC"), Some(json!(23.0)));
            assert_eq!(has(&c, "fanLevel").is_none(), ends, "after {after} ms");
        }
        // a seat does not
        let mut c = start();
        write(&mut c, json!({"driverSeatHeating": 2}), &half, ms(1000));
        assert!(has(&c, "fanLevel").is_some());
        // on the way back, a new temperature keeps the rest going back
        let mut c = start();
        write(&mut c, json!({"maxAc": false}), &half, ms(1000));
        write(&mut c, json!({"driverTargetC": 23.0}), &half, ms(2000));
        assert_eq!((has(&c, "driverTargetC"), has(&c, "fanLevel")), (Some(json!(23.0)), Some(old("fanLevel"))));
    }

    #[test]
    fn off_stops_a_fan_that_is_on_its_way() {
        let t = Instant::now();
        let mut c = Commands::default();
        let base = car("E038201#0000000300020900");
        write(&mut c, json!({"fanLevel": 5}), &base, t);
        write(&mut c, json!({"on": false}), &base, t + Duration::from_millis(100));
        assert_eq!(goals(&c), [("on", json!(false))]);
        // not when the driver does not let the phone do that
        let mut c = Commands::default();
        c.ask(Allowed::Temperature, &["driverTargetC"], json!({"driverTargetC": 23.0}).as_object().unwrap(), &base, t);
        c.ask(Allowed::Temperature, &["on"], json!({"on": false}).as_object().unwrap(), &base, t);
        assert_eq!(goals(&c), [("driverTargetC", json!(23.0))]);
    }

    #[test]
    fn recirculation() {
        let t = Instant::now();
        let (fresh, recirc) = (car("E038201#0000000000040900"), car("E038201#0000000000040500"));
        for (wish, from, to, byte) in [(true, &fresh, &recirc, "F7"), (false, &recirc, &fresh, "F3")] {
            let mut c = Commands::default();
            c.ask(Allowed::All, &["recirculation"], json!({"recirculation": wish}).as_object().unwrap(), from, t);
            assert!(c.pending("recirculation"));
            let out = c.next(from, t).0;
            assert!(out.iter().all(known));
            assert_eq!(h(&out), [format!("04 9F 08 FF FF FF FF {byte} FF FF FF"), "04 9F 08 FF FF FF FF FF FF FF FF".into()]);
            assert!(c.next(to, t + GAP).0.is_empty() && c.is_empty());
        }
    }

    #[test]
    fn only_what_the_seat_has() {
        let climate = "E038001#0000001112131401 E038201#0000000100020900 E038301#0000001000000000 E038401#0000000400000003";
        let t = Instant::now();
        // (option, level asked for, the first frame's d4 or nothing sent), driver off before
        for (option, level, d4) in [
            (0, 1, None), (1, 3, None), (1, 2, Some("8F")), (1, 1, Some("6F")), (1, -1, None),
            (2, 3, Some("8F")), (2, -3, None), (3, -2, Some("5F")), (3, 1, None), (4, -3, Some("5F")),
            (5, -1, Some("3F")), (5, 2, Some("8F")), (6, -2, Some("4F")), (6, 2, Some("7F")), (7, -1, None),
        ] {
            let mut f = Frames::default();
            feed_live(&mut f, &format!("{climate} 496#{:02X} 475#16", 2 << 3 | option));
            let mut c = Commands::default();
            write(&mut c, json!({"driverSeatHeating": level}), &f, t);
            let sent = c.next(&f, t).0;
            let want = d4.map(|d| format!("04 A2 08 FF FF FF FF {d} FF FF FF"));
            assert_eq!(h(&sent).first().cloned(), want, "option {option} level {level}");
        }
    }

    #[test]
    fn slider_drag_coalesces_within_gap_and_holds_coupled_auto_and_sync_keys() {
        let auto_car = car("E038201#0000000000040800"); // AUTO=true, SYNC=true, fanLevel=3
        let t = Instant::now();
        let mut c = Commands::default();

        // Step 1 of blower slider drag (3 -> 4): sends immediately, and holds auto + fanAuto + maxAc pending
        c.ask(Allowed::All, &["fanLevel"], json!({"fanLevel": 4}).as_object().unwrap(), &auto_car, t);
        assert!(c.pending("fanLevel") && c.pending("auto") && c.pending("fanAuto") && c.pending("maxAc"));
        assert!(!c.pending("driverTargetC"));
        assert_eq!(h(&c.next(&auto_car, t).0), ["04 9F 08 FF 5F FF FF FF FF FF FF"]);

        // Steps 2..4 of drag within GAP (60ms, 120ms, 180ms): updates target to 7 without blasting intermediate sends
        for (dt_ms, step_lvl) in [(60, 5), (120, 6), (180, 7)] {
            let now = t + Duration::from_millis(dt_ms);
            c.ask(Allowed::All, &["fanLevel"], json!({"fanLevel": step_lvl}).as_object().unwrap(), &auto_car, now);
            assert!(c.next(&auto_car, now).0.is_empty(), "step {step_lvl} must wait for GAP");
        }
        // Once GAP (300ms) elapses, only the latest target (7) is sent
        assert_eq!(h(&c.next(&auto_car, t + GAP).0), ["04 9F 08 FF 8F FF FF FF FF FF FF"]);

        // Passenger temperature tap while SYNC is on holds zonesSynced + driverTargetC pending too
        let mut c2 = Commands::default();
        c2.ask(Allowed::Temperature, &["passengerTargetC"], json!({"passengerTargetC": 24.5}).as_object().unwrap(), &auto_car, t);
        assert!(c2.pending("passengerTargetC") && c2.pending("zonesSynced") && c2.pending("driverTargetC"));
        assert!(!c2.pending("fanLevel"));
    }

    #[test]
    fn cn7_pe_2d_climate_commands_match_firmware_and_live_capture() {
        climate_can::with_2d_for_test(true, || {
        // Live CN7_PE 260820 baseline from @Adrixop95's capture: Drv 25.0 C (0x16), Pas 22.0 C (0x10),
        // mode 3 (floor), AUTO off (0), A/C off (0), OpSts 1 (on), blower 4 (fan 3), SYNC off (2), Type B + fresh (0x90)
        let car_2d = |more: &str| {
            let mut f = Frames::default();
            feed_live(&mut f, "131#163B4B0010384800 132#1300001000040004 134#0000000200000000 135#9000000000000000 15E#0000000000000000 19E#2626000000000000");
            feed_live(&mut f, more);
            f
        };

        for (key, target, now, step, want) in [
            ("driverTargetC", json!(26.5), json!(25.0), false, vec!["00 34 08 FD FF FF FF FF FF FF FF"]),
            ("driverTargetC", json!(24.5), json!(25.0), false, vec!["00 34 08 FE FF FF FF FF FF FF FF"]),
            ("passengerTargetC", json!(22.5), json!(22.0), false, vec!["00 34 08 F7 FF FF FF FF FF FF FF"]),
            ("passengerTargetC", json!(20.5), json!(22.0), false, vec!["00 34 08 FB FF FF FF FF FF FF FF"]),
            ("zonesSynced", json!(true), json!(false), false, vec!["00 36 08 FF FF FF EF FF FF FF FF"]),
            ("zonesSynced", json!(false), json!(true), false, vec!["00 36 08 FF FF FF DF FF FF FF FF"]),
            ("fanLevel", json!(2), json!(3), false, vec!["00 34 08 FF F3 FF FF FF FF FF FF"]),
            ("fanLevel", json!(8), json!(3), false, vec!["00 34 08 FF F9 FF FF FF FF FF FF"]),
            ("on", json!(false), json!(true), false, vec!["00 34 08 FF F0 FF FF FF FF FF FF", "00 34 08 FF FF FF FF F7 FF FF FF"]),
            ("on", json!(true), json!(false), false, vec!["00 34 08 FF FF FF FF FD FF FF FF"]),
            ("auto", json!(true), json!(false), false, vec!["00 34 08 FF FF FF FF FD FF FF FF"]),
            ("auto", json!(false), json!(true), false, vec!["00 34 08 FF FF FF FF FC FF FF FF"]),
            ("ac", json!(true), json!(false), false, vec!["00 34 08 FF FF FF FF FF FD FF FF"]),
            ("ac", json!(false), json!(true), false, vec!["00 34 08 FF FF FF FF FF FC FF FF"]),
            ("ventMode", json!(1), json!(3), false, vec!["00 34 08 FF FF FF F1 FF FF FF FF"]),
            ("ventMode", json!(4), json!(1), false, vec!["00 34 08 FF FF FF F4 FF FF FF FF"]),
            ("recirculation", json!(true), json!(false), false, vec!["00 34 08 FF FF FF FF DF FF FF FF", "00 34 08 FF FF FF FF FF FF FF FF"]),
            ("recirculation", json!(false), json!(true), false, vec!["00 34 08 FF FF FF FF CF FF FF FF", "00 34 08 FF FF FF FF FF FF FF FF"]),
            ("maxDefrost", json!(true), json!(false), false, vec!["00 34 08 FF FF FF FF FF DF FF FF", "00 34 08 FF FF FF FF FF FF FF FF"]),
            ("maxDefrost", json!(false), json!(true), false, vec!["00 34 08 FF FF FF FF FD FF FF FF"]),
            ("maxDefrost", json!(false), json!(true), true, vec!["00 34 08 FF FF FF F2 FF FF FF FF"]),
            ("rearWindowHeating", json!(1), json!(0), false, vec!["00 38 08 FF FD FF FF FF FF FF FF", "00 38 08 FF FF FF FF FF FF FF FF"]),
            ("rearWindowHeating", json!(0), json!(1), false, vec!["00 38 08 FF FC FF FF FF FF FF FF", "00 38 08 FF FF FF FF FF FF FF FF"]),
            ("driverSeatHeating", json!(3), json!(0), false, vec!["00 3D 08 00 FF FF FF FF F8 FF FF", "00 3D 08 00 C0 30 03 FF FF 00 00"]),
            ("driverSeatHeating", json!(-2), json!(0), false, vec!["00 3D 08 00 FF FF FF FF F4 FF FF", "00 3D 08 00 C0 30 03 FF FF 00 00"]),
            ("passengerSeatHeating", json!(2), json!(0), false, vec!["00 3D 08 00 FF FF FF FF 7F FF FF", "00 3D 08 00 C0 30 03 FF FF 00 00"]),
            ("passengerSeatHeating", json!(0), json!(2), false, vec!["00 3D 08 00 FF FF FF FF 2F FF FF", "00 3D 08 00 C0 30 03 FF FF 00 00"]),
        ] {
            let out = command_2d(key, &target, &now, step).unwrap();
            assert_eq!(h(&out), want, "2D {key} {target}");
            assert!(out.iter().all(known), "2D known() failed for {key} {target}");
        }

        // Side-window bytes on 0x038 and invalid values on 0x034 / 0x036 / 0x03D must be refused by known()
        for bad in [
            set(0x038, 0, 0xFB),
            set(0x038, 3, 0xFB),
            set(0x038, 1, 0x7F),
            set(0x034, 1, 0xF1),
            set(0x034, 1, 0xFA),
            set(0x034, 3, 0xF5),
            set(0x036, 0, 0x12),
            seat_2d(0xF1),
            seat_2d(0x9F),
        ] {
            assert!(!known(&bad), "must reject {:?}", hex(&bad));
        }

        // Replay live temperature slider drag (25.0 -> 25.5 -> 26.0 -> 27.0 -> settle at 26.5 C):
        // zero steps leave while dragging within SLIDER_SETTLE_2D (350 ms), then walks cleanly 3 steps to 26.5 C
        let mut t = Instant::now();
        let mut c = Commands::default();
        let base = car_2d("");
        for (dt_ms, drag_c) in [(0u64, 25.5), (90, 26.0), (180, 27.0), (260, 26.5)] {
            let now = t + Duration::from_millis(dt_ms);
            c.ask(Allowed::Temperature, &["driverTargetC"], json!({"driverTargetC": drag_c}).as_object().unwrap(), &base, now);
            assert!(c.next(&base, now).0.is_empty(), "must wait for 2D slider settle at {dt_ms}ms");
        }
        t += Duration::from_millis(260) + SLIDER_SETTLE_2D;
        for raw in [0x17u8, 0x18, 0x19] {
            let out = c.next(&car_2d(&format!("131#{:02X}3B4B0010384800", raw - 1)), t).0;
            assert_eq!(h(&out), ["00 34 08 FD FF FF FF FF FF FF FF"]);
            t += GAP_2D_TEMP;
        }
        assert!(c.next(&car_2d("131#193F4F0010384800"), t).0.is_empty());
        assert!(c.is_empty());

        // Replay @Adrixop95's v1.2.36 Full Control findings:
        //  1) ac -> true when A/C is already ON (0x132 d2=1, d1=0) must NOT hijack into AUTO ON on 2D
        let ac_on_2d = car_2d("132#1300011000040004");
        let mut c_ac = Commands::default();
        c_ac.set_ultra(true);
        c_ac.ask(Allowed::All, &["ac"], json!({"ac": true}).as_object().unwrap(), &ac_on_2d, t);
        assert!(c_ac.is_empty(), "ac->true when already ON must be a no-op, never AUTO");

        //  2) Front Defrost (0x034 d5=0xDF) sends at most ONCE on 2D (single-shot) and confirms on 0x132 1A..10
        let mut c_def = Commands::default();
        c_def.ask(Allowed::All, &["frontWindowHeating"], json!({"frontWindowHeating": 1}).as_object().unwrap(), &base, t);
        assert_eq!(
            h(&c_def.next(&base, t).0),
            ["00 34 08 FF FF FF FF FF DF FF FF", "00 34 08 FF FF FF FF FF FF FF FF"]
        );
        // Even if CAN has not replied yet after 1.3 s, never send a second 0xDF toggle pulse
        assert!(c_def.next(&base, t + Duration::from_millis(1300)).0.is_empty());
        let def_2d = car_2d("132#1A00011410040005");
        assert!(c_def.next(&def_2d, t + Duration::from_millis(1400)).0.is_empty() && c_def.is_empty());

        //  3) 2D MAX A/C targets LO (16.0 C), recirculation=true, ac=true, fanLevel=8 matching LIVI
        let sync_2d = car_2d("134#0000000100000000");
        let mut c_max = Commands::default();
        c_max.ask(Allowed::All, &["maxAc"], json!({"maxAc": true}).as_object().unwrap(), &sync_2d, t);
        assert_eq!(
            goals(&c_max),
            [
                ("fanLevel", json!(8)),
                ("ac", json!(true)),
                ("driverTargetC", json!(16.0)),
                ("recirculation", json!(true)),
            ]
        );

        //  4) Non-existent 16.5 C / 27.5 C gap values on EU Type B snap cleanly without bouncing
        let lo_2d = car_2d("131#0100000001000000");
        let mut c_gap_up = Commands::default();
        c_gap_up.ask(Allowed::Temperature, &["driverTargetC"], json!({"driverTargetC": 16.5}).as_object().unwrap(), &lo_2d, t);
        assert_eq!(goals(&c_gap_up), [("driverTargetC", json!(17.0))]);

        let c17_2d = car_2d("131#0600000006000000");
        let mut c_gap_dn = Commands::default();
        c_gap_dn.ask(Allowed::Temperature, &["driverTargetC"], json!({"driverTargetC": 16.5}).as_object().unwrap(), &c17_2d, t);
        assert_eq!(goals(&c_gap_dn), [("driverTargetC", json!(16.0))]);

        // Replay climate OFF (OpSts=2, 0x131 blanked) -> climate ON recovery from @Adrixop95's capture
        let mut c_off = Commands::default();
        c_off.ask(Allowed::All, &["on"], json!({"on": false}).as_object().unwrap(), &base, t);
        assert_eq!(
            h(&c_off.next(&base, t).0),
            ["00 34 08 FF F0 FF FF FF FF FF FF", "00 34 08 FF FF FF FF F7 FF FF FF"]
        );
        let dark_2d = car_2d("131#0000000000000000 132#0000002000040000");
        assert!(c_off.next(&dark_2d, t + GAP).0.is_empty() && c_off.is_empty());
        let mut c_on = Commands::default();
        c_on.ask(Allowed::All, &["on"], json!({"on": true}).as_object().unwrap(), &dark_2d, t);
        assert_eq!(h(&c_on.next(&dark_2d, t).0), ["00 34 08 FF FF FF FF FD FF FF FF"]);
        // the car is slow to show it: AUTO is not pressed again (that would step Low -> Med -> High)
        for ms in [1300, 1700, 3000] {
            assert!(c_on.next(&dark_2d, t + Duration::from_millis(ms)).0.is_empty(), "pressed again after {ms} ms");
        }
        assert!(c_on.is_empty());
        });
    }

    #[test]
    fn issue62_all_7_3dhigh_vents_and_modedef_confirm_and_2d_rejects_7_9_10() {
        let t = Instant::now();
        let base = car("");
        for (vents, code, want_hex, confirm_mode) in [
            ((true, true, false), 7, "04 9F 08 FF FF FF 7F FF FF FF FF", 11u8),
            ((true, true, true), 9, "04 9F 08 FF FF FF 9F FF FF FF FF", 13u8),
            ((true, false, false), 10, "04 9F 08 FF FF FF AF FF FF FF FF", 14u8),
            ((true, false, true), 4, "04 9F 08 FF FF FF 4F FF FF FF FF", 12u8),
        ] {
            let phone = json!({
                "ventUpper": vents.0,
                "ventMiddle": vents.1,
                "ventLower": vents.2,
            })
            .as_object()
            .unwrap()
            .clone();
            let mut c = Commands::default();
            c.ask(Allowed::All, &["ventUpper", "ventMiddle", "ventLower"], &phone, &base, t);
            assert_eq!(goals(&c), [("ventMode", json!(code))]);
            let out = c.next(&base, t).0;
            assert_eq!(h(&out), [want_hex]);
            assert!(out.iter().all(known));
            let confirmed = car(&format!("E038201#000000{confirm_mode:02X}00020900"));
            assert!(c.next(&confirmed, t + GAP).0.is_empty() && c.is_empty(), "mode {confirm_mode} must confirm {code}");
        }

        // 2D must still reject vent modes 7, 9, 10 so 0x034 0xFA never triggers defrost
        climate_can::with_2d_for_test(true, || {
            let mut f2d = Frames::default();
            feed_live(&mut f2d, "131#163B4B0010384800 132#1300001000040004 134#0000000200000000 135#9000000000000000");
            for (u, m, l) in [(true, true, false), (true, true, true), (true, false, false)] {
                let phone = json!({"ventUpper": u, "ventMiddle": m, "ventLower": l}).as_object().unwrap().clone();
                let mut c = Commands::default();
                c.ask(Allowed::All, &["ventUpper", "ventMiddle", "ventLower"], &phone, &f2d, t);
                assert!(c.is_empty(), "2D must reject upper-only/combo vent modes ({u},{m},{l})");
            }
        });
    }

    #[test]
    fn issue63_fan_level_zero_turns_off_and_wakes_from_off_and_max_ac_from_off() {
        let t = Instant::now();
        let on_car = car("");
        let off_car = car("E038001#0000000000000001 E038201#0000000000000800 E038301#0000001002000000 E038401#0000000000000001");

        // fanLevel -> 0 translates to on -> false when Allowed::All
        let mut c = Commands::default();
        c.ask(Allowed::All, &["fanLevel"], json!({"fanLevel": 0}).as_object().unwrap(), &on_car, t);
        assert_eq!(goals(&c), [("on", json!(false))]);

        // fanLevel 1..=8, auto=true, ac=true wake HVAC from OFF
        for (k, v) in [("fanLevel", json!(3)), ("auto", json!(true)), ("ac", json!(true))] {
            let mut cw = Commands::default();
            cw.ask(Allowed::All, &[k], json!({k: v}).as_object().unwrap(), &off_car, t);
            assert_eq!(goals(&cw), [(k, v)], "{k} must wake HVAC from OFF");
        }

        // maxAc -> true from OFF pushes fanLevel=8 and ac=true BEFORE driverTargetC
        let mut cm = Commands::default();
        cm.ask(Allowed::All, &["maxAc"], json!({"maxAc": true}).as_object().unwrap(), &off_car, t);
        assert_eq!(
            goals(&cm),
            [("fanLevel", json!(8)), ("ac", json!(true)), ("driverTargetC", json!(17.0))]
        );
    }

    #[test]
    fn veh03_veh04_veh22_guards() {
        let t = Instant::now();
        // VEH-04: disk-loaded (non-live) frames must NOT allow climate commands
        let mut disk_only = Frames::default();
        disk_only.load(ON);
        let mut c = Commands::default();
        c.ask(Allowed::All, &["driverTargetC"], json!({"driverTargetC": 21.0}).as_object().unwrap(), &disk_only, t);
        assert!(c.is_empty(), "disk-cached non-live frames must not permit climate TX");

        // VEH-03: disagreeing is_2d() vs live frame family must refuse climate TX
        climate_can::with_2d_for_test(true, || {
            let live_3d = car("");
            let mut c3 = Commands::default();
            c3.ask(Allowed::All, &["driverTargetC"], json!({"driverTargetC": 21.0}).as_object().unwrap(), &live_3d, t);
            assert!(c3.is_empty(), "is_2d=true must reject TX when only 3DHigh frames are live");
        });

        // VEH-22: snap incoming float temperature targets to 0.5 C and confirm within 0.05 C
        let live = car(""); // driverTargetC = 22.5
        let mut c_snap = Commands::default();
        c_snap.ask(Allowed::Temperature, &["driverTargetC"], json!({"driverTargetC": 22.49}).as_object().unwrap(), &live, t);
        assert!(c_snap.is_empty(), "22.49 must snap to 22.5 and match current 22.5");
        c_snap.ask(Allowed::Temperature, &["driverTargetC"], json!({"driverTargetC": 21.04}).as_object().unwrap(), &live, t);
        assert_eq!(goals(&c_snap), [("driverTargetC", json!(21.0))]);
    }

    #[test]
    fn rear_seat_0x4a2_d5_commands_and_allowlist() {
        let t = Instant::now();
        // Live 3DHigh car with 3-step rear heated seats (opt 2, currently off = 0x12)
        let live = car("438#12 453#12");

        // Refused under cmd-temp
        let mut c_temp = Commands::default();
        c_temp.ask(Allowed::Temperature, &["rearLeftSeatHeating"], json!({"rearLeftSeatHeating": 3}).as_object().unwrap(), &live, t);
        assert!(c_temp.is_empty(), "rear seat commands must require cmd-all");

        // Rear Left heat 3 -> 0x4A2 d5 = 0x8F (d4 = 0xFF), released to all 0xFF
        let mut c = Commands::default();
        c.ask(Allowed::All, &["rearLeftSeatHeating"], json!({"rearLeftSeatHeating": 3}).as_object().unwrap(), &live, t);
        let (frames_rl, _) = c.next(&live, t);
        assert_eq!(frames_rl.len(), 2);
        assert_eq!(frames_rl[0], [0x04, 0xA2, 0x08, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x8F, 0xFF, 0xFF]);
        assert_eq!(frames_rl[1], [0x04, 0xA2, 0x08, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
        assert!(known(&frames_rl[0]) && known(&frames_rl[1]));

        // Rear Right vent 2 (-2 -> state 4) -> 0x4A2 d5 = 0xF4 (d4 = 0xFF), released to all 0xFF
        let live_vent = car("438#16 453#16");
        let mut c_rr = Commands::default();
        c_rr.ask(Allowed::All, &["rearRightSeatHeating"], json!({"rearRightSeatHeating": -2}).as_object().unwrap(), &live_vent, t);
        let (frames_rr, _) = c_rr.next(&live_vent, t);
        assert_eq!(frames_rr.len(), 2);
        assert_eq!(frames_rr[0], [0x04, 0xA2, 0x08, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xF4, 0xFF, 0xFF]);
        assert_eq!(frames_rr[1], [0x04, 0xA2, 0x08, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
        assert!(known(&frames_rr[0]) && known(&frames_rr[1]));

        // Rear Left off (0 -> state 2) on 2-step seat (opt 1: level 2 maps to raw 3 -> state 8 = 0x8F)
        let live_2step = car("438#11 453#41");
        let mut c2 = Commands::default();
        c2.ask(Allowed::All, &["rearLeftSeatHeating", "rearRightSeatHeating"], json!({"rearLeftSeatHeating": 2, "rearRightSeatHeating": 0}).as_object().unwrap(), &live_2step, t);
        let (f_rl2, _) = c2.next(&live_2step, t);
        assert_eq!(f_rl2[0][8], 0x8F);
        // Reject invalid nibble or simultaneous d4+d5 mutation in known()
        assert!(!known(&[0x04, 0xA2, 0x08, 0xFF, 0xFF, 0xFF, 0xFF, 0x8F, 0x8F, 0xFF, 0xFF]));
        assert!(!known(&[0x04, 0xA2, 0x08, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x9F, 0xFF, 0xFF]));
    }
}
