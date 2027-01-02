//! CarPlay route guidance on the instrument cluster and head-up display.
//!
//! The phone sends Apple Maps' guidance over iAP2 (0x5201 RouteGuidanceUpdate, 0x5202 maneuvers,
//! 0x5204 lane sets; LIVI declares the route-guidance display and asks for them). This turns them
//! into the frames the head unit's built-in navigation sends to the cluster/HUD, decoded from this
//! car's own CAN log (built-in nav drive, 2026-11-29 17:11; layouts first published for an IONIQ 6
//! in JacobPantuso/numen-docs, docs/cluster-and-hud.md), and writes them to the micom UART the way
//! micommanager does:
//!   0x4CC maneuver   `<mode> 00 00 <arrow> <metres LE> 00 00` within 400 m (mode 0D turn, 1F
//!                    U-turn, 20 RHT / 21 LHT 3D roundabout, 71 destination; arrow = clockwise
//!                    angle in 7.5 degree steps), `<HUD code> 00 00 ff <metres LE> f0 00` up to
//!                    999 m, else `<HUD code> 00 00 ff <km LE> f1 <tenths<<4>`; 09/0A calculating,
//!                    03 guidance ended
//!   0x63E distances  `<t1<<4|u1> <u2<<4|t2> <d1 LE> <d2 LE> <d3 LE>` (this turn, next turn;
//!                    u=0 m, 1 km, 2 mi, 4 yd, F none; t = tenths). 0x641 only on guidance end.
//!   0x640 approach   `<metres to the lanes LE> 00 00 ff ff ff <bar %>` (bar 90..10 over 400 m), no lanes:
//!                    `ff ff ff 00 ff ff ff <bar %>`
//!   0x4E8 destination `<tenths<<4 | unit> <ETA h> <ETA m> <arrow> <distance LE> 60 00`
//!   text, via the micom's own ISO-TP (`AA 04 03 <n> <id> <len> <msg> 00 <xor>`), on 0x6E7:
//!     F4 00 <destination>, F0 <street> 00 00, F2 <count> <3 HUD codes> <street> 00 00 00
//!   lanes, 0x680 + 0x681: F1 <count> 00 <colour per lane> ... <underlay, overlay arrow per lane>
//! While guiding, the flag file `own` is touched every second: libhudshim.so (hudshim/) in
//! micommanager then leaves the built-in nav's own frames for these ids out of the UART.
//! 0x0C7 and 0x4ED are never sent: at a route start the built-in nav sends the charger "station
//! event" there, which can request battery pre-conditioning. precond.rs does that for Android Auto.

use std::collections::BTreeMap;
use std::io::Write;
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use iap2_csm::CsmMessage;
use iap2_csm::messages::device_notifications::DeviceTimeUpdate;
use iap2_csm::messages::route_guidance::{
    LaneGuidanceInformation, LaneInformation, RouteGuidanceManeuverUpdate, RouteGuidanceUpdate,
};

use crate::log;

const NEAR_M: u32 = 400; // the built-in nav switches from the far form to the turn arrow here
const NEAR_EXIT_M: u32 = 450; // hysteresis: return to far form only past 450 m
const LANES_M: u32 = 1000; // 0x640 has no kilometres, so lanes only within 1 km
const LANES_EXIT_M: u32 = 1050; // hysteresis: lanes on the cluster go only past this
/// 0x640 without metres. The cluster keeps drawing the last lanes for as long as the metres are there, so this
/// goes with every empty lane message.
const NO_LANES: (u16, [u8; 8]) = (0x640, [0xFF, 0xFF, 0xFF, 0x00, 0xFF, 0xFF, 0xFF, 0x00]);
const HUD_QUEUE_CAP: usize = 32;
const REFRESH: Duration = Duration::from_secs(1);
/// 0x4CC/0x4E8 again this often: while CarPlay navigates, the head unit's own nav still sends
/// "no guidance" (`08 00 00 <heading>`) on every heading change (31 times in 3 min, car 2026-11-29),
/// which blanks the cluster/HUD until our next copy
const REFRESH_FAST: Duration = Duration::from_millis(200);
const FAST_IDS_3GEN: [u16; 2] = [0x4CC, 0x4E8];
const FAST_IDS_2D: [u16; 2] = [0x115, 0x1E7];

/// Cluster CAN profile:
/// - `Gen3`: 3rd-gen / E-GMP (IONIQ 5/6, EV6): 0x4CC, 0x63E, 0x640, 0x4E8, TP 0x6E7, TP 0x680/0x681 (LE)
/// - `Classic2D`: classic 2D cluster (Hyundai Inster): 0x115, 0x123, 0x1E7, TBT list 0x507/0x3CA, TP 0x49B
///   (F0 street, F2 list names, F4 destination; BE distances; never touches 0x4E8)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    Gen3,
    Classic2D,
    Unknown,
}

impl Profile {
    pub fn name(self) -> &'static str {
        match self {
            Profile::Gen3 => "3gen",
            Profile::Classic2D => "2d",
            Profile::Unknown => "unknown",
        }
    }

    fn fast_ids(self) -> [u16; 2] {
        match self {
            Profile::Gen3 => FAST_IDS_3GEN,
            Profile::Classic2D => FAST_IDS_2D,
            Profile::Unknown => [0, 0],
        }
    }

    fn tp_text_id(self) -> u16 {
        match self {
            Profile::Gen3 => 0x6E7,
            Profile::Classic2D => 0x49B,
            Profile::Unknown => 0,
        }
    }

    fn blank_dest(self) -> &'static [u8] {
        match self {
            Profile::Gen3 => &BLANK_DEST,
            Profile::Classic2D => &BLANK_DEST_2D,
            Profile::Unknown => &[],
        }
    }
}

fn detect_profile_from_cmdlines<I>(
    setting: &str,
    detected_name: &str,
    cmdlines: I,
) -> (Profile, &'static str)
where
    I: IntoIterator<Item = Vec<String>>,
{
    match setting.trim().to_ascii_lowercase().as_str() {
        "2d" | "classic" | "inster" | "casper" | "pe02" | "i30" | "elantra" | "avante" | "cn7"
        | "kona" | "os_e" => {
            return (Profile::Classic2D, "config");
        }
        "3gen" | "gen3" | "3d" | "egmp" | "ioniq" | "ioniq5" | "ioniq6" | "ev6" | "ev9"
        | "ev3" | "ev5" | "gv60" | "gv70" | "gv80" | "g80" | "genesis" | "tucson" | "nx4"
        | "sportage" | "nq5" | "sorento" | "mq4" | "santa" | "santafe" | "palisade" | "niro"
        | "sg2" => {
            return (Profile::Gen3, "config");
        }
        _ => {}
    }

    // 2) Live CANService cmdline (`args[2]` = `ecCanDBGeneration`: 0/1 = 2D, 2/3/4 = 3Gen).
    // 3) Live HMI cmdline flags: check explicit 2D and 3Gen `-vv:`/`-pvv:` BEFORE `-dt:`, because
    //    `-dt:3` is display size (10.25" LCD) and Tucson NX4 (`-vv:75 -pvv:0x22 -dt:3`) runs a
    //    3Gen cluster (`CANService 1 2 0 0`). NEVER match `-pvv:0x1D` as 2D (EV6 is Gen3).
    let mut flag_explicit: Option<(Profile, &'static str)> = None;
    let mut flag_dt: Option<(Profile, &'static str)> = None;
    for args in cmdlines {
        let Some(exe) = args.first() else { continue };
        if exe.ends_with("/CANService")
            && args.len() >= 5
            && args[1..5].iter().all(|a| a.bytes().all(|b| b.is_ascii_digit()))
        {
            match args[2].as_str() {
                "0" | "1" => return (Profile::Classic2D, "auto: CANService 2D"),
                "2" | "3" | "4" => return (Profile::Gen3, "auto: CANService 3Gen"),
                _ => {}
            }
        }
        if exe.ends_with("/ApplicationManager")
            || exe.ends_with("/AppNavi")
            || exe.ends_with("/AppProjection")
            || exe.ends_with("/AppHomeScreen")
            || exe.ends_with("/BluetoothHMI")
            || exe.ends_with("/AppVH")
        {
            if args.iter().any(|a| a == "-vv:85" || a.eq_ignore_ascii_case("-pvv:0x55")) {
                flag_explicit = Some((Profile::Classic2D, "auto: -vv:85"));
            } else if args.iter().any(|a| {
                a == "-vv:74"
                    || a == "-vv:92"
                    || a.eq_ignore_ascii_case("-pvv:0x12")
                    || a.eq_ignore_ascii_case("-pvv:0x3d")
                    || a.eq_ignore_ascii_case("-pvv:0x3f")
            }) {
                flag_explicit = Some((Profile::Classic2D, "auto: -pvv:0x12"));
            } else if args.iter().any(|a| {
                a == "-vv:36"
                    || a.eq_ignore_ascii_case("-pvv:0x0d")
                    || a.eq_ignore_ascii_case("-pvv:0x24")
            }) {
                flag_explicit = Some((Profile::Classic2D, "auto: -vv:36"));
            } else if args.iter().any(|a| {
                a == "-vv:79" || a.eq_ignore_ascii_case("-pvv:0x0f")
            }) {
                flag_explicit = Some((Profile::Classic2D, "auto: -vv:79"));
            } else if args.iter().any(|a| {
                a == "-vv:9" || a.eq_ignore_ascii_case("-pvv:0x09")
            }) {
                flag_explicit = Some((Profile::Classic2D, "auto: -vv:9"));
            } else if args.iter().any(|a| {
                a == "-vv:34" || a == "-vv:75" || a.eq_ignore_ascii_case("-pvv:0x22")
            }) {
                flag_explicit = Some((Profile::Gen3, "auto: -pvv:0x22"));
            } else if args.iter().any(|a| {
                a == "-vv:26" || a == "-vv:77" || a.eq_ignore_ascii_case("-pvv:0x1a")
            }) {
                flag_explicit = Some((Profile::Gen3, "auto: -pvv:0x1a"));
            } else if args.iter().any(|a| {
                a == "-vv:29" || a.eq_ignore_ascii_case("-pvv:0x1d")
            }) {
                flag_explicit = Some((Profile::Gen3, "auto: -pvv:0x1d"));
            } else if args.iter().any(|a| {
                a == "-vv:38"
                    || a == "-vv:70"
                    || a.eq_ignore_ascii_case("-pvv:0x26")
                    || a.eq_ignore_ascii_case("-pvv:0x37")
                    || a.eq_ignore_ascii_case("-pvv:0x46")
            }) {
                flag_explicit = Some((Profile::Gen3, "auto: -vv:egmp"));
            } else if flag_dt.is_none() {
                if args.iter().any(|a| a == "-dt:3") {
                    flag_dt = Some((Profile::Classic2D, "auto: -dt:3"));
                } else if args.iter().any(|a| a == "-dt:4") {
                    flag_dt = Some((Profile::Gen3, "auto: -dt:4"));
                }
            }
        }
    }
    if let Some(res) = flag_explicit {
        return res;
    }
    if let Some(res) = flag_dt {
        return res;
    }

    // 4) Positive detected vehicle name (never a fabricated default)
    let name_lc = detected_name.to_ascii_lowercase();
    if name_lc.contains("inster")
        || name_lc.contains("casper")
        || name_lc.contains("i30")
        || name_lc.contains("elantra")
        || name_lc.contains("avante")
        || name_lc.contains("kona")
    {
        return (Profile::Classic2D, "auto: VBTConfig name");
    }
    // Only E-GMP IONIQ 5/6/9 are Gen3; bare "Ioniq" (AE_P_PE original IONIQ) is 2D (#254).
    if name_lc.contains("ioniq 5")
        || name_lc.contains("ioniq5")
        || name_lc.contains("ioniq 6")
        || name_lc.contains("ioniq6")
        || name_lc.contains("ioniq 9")
        || name_lc.contains("ioniq9")
        || name_lc.contains("ev6")
        || name_lc.contains("ev9")
        || name_lc.contains("ev3")
        || name_lc.contains("ev5")
        || name_lc.contains("gv60")
        || name_lc.contains("gv70")
        || name_lc.contains("gv80")
        || name_lc.contains("g80")
        || name_lc.contains("genesis")
        || name_lc.contains("tucson")
        || name_lc.contains("nx4")
        || name_lc.contains("sportage")
        || name_lc.contains("nq5")
        || name_lc.contains("sorento")
        || name_lc.contains("mq4")
        || name_lc.contains("santa")
        || name_lc.contains("santafe")
        || name_lc.contains("palisade")
        || name_lc.contains("niro")
        || name_lc.contains("sg2")
    {
        return (Profile::Gen3, "auto: VBTConfig name");
    }

    // 5) Fail closed: never transmit CAN frames for an unknown cluster profile.
    (Profile::Unknown, "auto: unknown")
}

pub fn read_proc_cmdlines() -> Vec<Vec<String>> {
    let mut cmdlines: Vec<Vec<String>> = Vec::new();
    if let Ok(entries) = std::fs::read_dir("/proc") {
        for e in entries.flatten() {
            let fname = e.file_name();
            if !fname.to_string_lossy().bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            let Ok(raw) = std::fs::read(e.path().join("cmdline")) else { continue };
            let args: Vec<String> = raw
                .split(|&b| b == 0)
                .filter_map(|s| std::str::from_utf8(s).ok())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
            if !args.is_empty() {
                cmdlines.push(args);
            }
        }
    }
    cmdlines
}

/// Auto-detect cluster profile from explicit config, VBTConfig vehicle name, or live /proc cmdlines.
pub fn detect_profile(setting: &str, car_name: &str) -> (Profile, &'static str) {
    detect_profile_from_cmdlines(setting, car_name, read_proc_cmdlines())
}

/// Detect non-EV powertrains from AppLauncher's `-et:<N>` ecoType flag on running HMI processes:
/// `-et:8` = pure Battery EV; `-et:0` = ICE, `-et:16` = PHEV, `-et:24` = HEV.
pub fn detect_non_ev_powertrain_from_cmdlines<I>(cmdlines: I) -> Option<&'static str>
where
    I: IntoIterator<Item = Vec<String>>,
{
    for args in cmdlines {
        let Some(exe) = args.first() else { continue };
        if exe.ends_with("/ApplicationManager")
            || exe.ends_with("/AppProjection")
            || exe.ends_with("/AppHomeScreen")
            || exe.ends_with("/AppNavi")
            || exe.ends_with("/BluetoothHMI")
        {
            for a in &args[1..] {
                if let Some(et) = a.strip_prefix("-et:") {
                    if let Ok(code) = et.parse::<u32>() {
                        return match code {
                            8 => None,
                            0 => Some("-et:0 (ICE)"),
                            16 => Some("-et:16 (PHEV)"),
                            24 => Some("-et:24 (HEV)"),
                            _ => Some("-et:non-EV"),
                        };
                    }
                }
            }
        }
    }
    None
}

pub fn detect_non_ev_powertrain() -> Option<&'static str> {
    detect_non_ev_powertrain_from_cmdlines(read_proc_cmdlines())
}
const STALE: Duration = Duration::from_secs(600); // ABRP/CarPlay can be silent 45-60+ s on straightaways; state=0/2 and session end clear immediately
const AA_STALE: Duration = Duration::from_secs(600); // AA omits distance events while stopped at red lights; status/disconnect end immediately
const ARRIVED_HOLD: Duration = Duration::from_secs(10);
const MAX_MANEUVERS: usize = 2048;
const MAX_LANES: usize = 2048;
const FRAME_GAP: Duration = Duration::from_millis(3);
/// between two text/lane messages: the micom does the ISO-TP itself, and a message that arrives while it
/// still sends the previous one garbles both ("Lanandlyst Væng", car 2026-11-29); the built-in nav leaves
/// ~300 ms. For any CAN id: old lanes stayed when the empty lane message came 3 ms after the street (2026-12-31)
const TP_GAP: Duration = Duration::from_millis(300);
const OWN_TOUCH: Duration = Duration::from_secs(1); // libhudshim.so counts the flag for 3 s

/// What goes to the micom: a CAN frame, or a text/lane message for the micom's ISO-TP (paced).
pub enum Out {
    Can(Vec<u8>),
    Tp(Vec<u8>),
}
fn can(id: u16, d: &[u8; 8]) -> Out {
    Out::Can(wire_can(id, d))
}
fn tp(id: u16, msg: &[u8]) -> Out {
    Out::Tp(wire_tp(id, msg))
}
/// Lanes on both ids, without a gap between them and before the texts, as the built-in nav (hud_replay.sh):
/// behind the texts they came about a second late.
fn lanes_tp(msg: &[u8]) -> [Out; 2] {
    [tp(0x680, msg), Out::Can(wire_tp(0x681, msg))]
}

fn xor(b: &[u8]) -> u8 {
    b.iter().fold(0, |a, c| a ^ c)
}

/// One CAN frame in micommanager's wire form: AA 04 00 0B <id> 08 <d0..d7> <xor>.
pub fn wire_can(id: u16, d: &[u8; 8]) -> Vec<u8> {
    let mut b = vec![0xAA, 0x04, 0x00, 0x0B, (id >> 8) as u8, id as u8, 0x08];
    b.extend_from_slice(d);
    b.push(xor(&b));
    b
}

/// A multi-frame message handed to the micom, which does the ISO-TP itself:
/// AA 04 03 <n> <id> <len> <msg> 00 <xor>, n = everything from the id to the 00.
pub fn wire_tp(id: u16, msg: &[u8]) -> Vec<u8> {
    let mut body = vec![(id >> 8) as u8, id as u8, msg.len() as u8];
    body.extend_from_slice(msg);
    body.push(0);
    let mut b = vec![0xAA, 0x04, 0x03, body.len() as u8];
    b.extend_from_slice(&body);
    b.push(xor(&b));
    b
}

fn utf16(s: &str, max_chars: usize) -> Vec<u8> {
    s.chars().take(max_chars).collect::<String>().encode_utf16().flat_map(u16::to_le_bytes).collect()
}

fn utf16_max_bytes(s: &str, max_bytes: usize) -> Vec<u8> {
    let mut out = Vec::new();
    for c in s.chars() {
        let mut buf = [0u16; 2];
        let units = c.encode_utf16(&mut buf);
        if out.len() + units.len() * 2 > max_bytes {
            break;
        }
        out.extend(units.iter().flat_map(|u| u.to_le_bytes()));
    }
    out
}

pub fn text_street(s: &str) -> Vec<u8> {
    let mut m = vec![0xF0];
    m.extend(utf16(s, 60));
    m.extend([0, 0]);
    m
}
pub fn text_street_2d(s: &str) -> Vec<u8> {
    let mut m = vec![0xF0];
    m.extend(utf16_max_bytes(s, 72));
    m.extend([0, 0]);
    m
}
pub fn text_destination(s: &str) -> Vec<u8> {
    let mut m = vec![0xF4, 0x00];
    m.extend(utf16(s, 60));
    m
}
pub fn text_destination_2d(s: &str) -> Vec<u8> {
    let mut m = vec![0xF4, 0x00];
    m.extend(utf16_max_bytes(s, 72));
    m.extend([0, 0]);
    m
}
pub fn text_list(codes: &[u8], street: &str) -> Vec<u8> {
    let mut m = vec![0xF2, codes.len().min(3) as u8];
    m.extend((0..3).map(|i| codes.get(i).copied().unwrap_or(0)));
    m.extend(utf16(street, 60));
    m.extend([0, 0, 0]);
    m
}
/// 2D TBT list names on 0x49B (AppNavi `sendClusterTBTListTPInfo_Linux`): F2 <count> <3 far icons>
/// <item 1 road, UTF-16LE> 00 00 00, at most 80 bytes (the road is cut at 72 bytes, never inside a
/// surrogate pair).
pub fn text_list_2d(codes: &[u8], street: &str) -> Vec<u8> {
    let mut m = vec![0xF2, codes.len().min(3) as u8];
    m.extend((0..3).map(|i| codes.get(i).copied().unwrap_or(0)));
    m.extend(utf16_max_bytes(street, 72));
    m.extend([0, 0, 0]);
    m
}
/// 0x507 / 0x3CA with no list items (AppNavi's "no turn" value)
const LIST_EMPTY: [u8; 8] = [0xFF; 8];
const BLANK_STREET: [u8; 3] = [0xF0, 0, 0];
const BLANK_LIST: [u8; 3] = [0xF2, 0, 0];
const BLANK_DEST: [u8; 3] = [0xF4, 0, 0];
const BLANK_DEST_2D: [u8; 4] = [0xF4, 0, 0, 0];

/// What a CarPlay maneuver looks like here: the HUD's list code (also 0x4CC/0x115 d0 when far), the
/// turn arrow (clockwise, 7.5 degree steps) and the d0 mode when near.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Look {
    pub code: u8,
    pub arrow: u8,
    pub mode: u8,
}

/// Map signed iAP2 `exit_angle` (0 = straight ahead, + = right, - = left) to the 8 roundabout
/// sprites factory AppNavi (`FrameCluster::ConvertRGIcoidToClusterID`, 0x36deaf0) defines on a
/// 12-hour clock face (`k` in `{0, 1, 3, 4, 6, 8, 9, 11}`) plus the 7.5-degree `arrow`.
fn roundabout_octant(angle_deg: i16) -> (u8, u8) {
    let mut a = i32::from(angle_deg).rem_euclid(360);
    if a > 180 {
        a -= 360;
    }
    match a {
        -22..=22 => (0, 0x00),     // straight ahead (12 o'clock)
        23..=67 => (1, 0x06),      // slight right (~45 deg)
        68..=112 => (3, 0x0C),     // right (3 o'clock, 90 deg)
        113..=157 => (4, 0x12),    // sharp right (~135 deg)
        -67..=-23 => (11, 0x2A),   // slight left (~-45 deg)
        -112..=-68 => (9, 0x24),   // left (9 o'clock, -90 deg)
        -157..=-113 => (8, 0x1E),  // sharp left (~-135 deg)
        _ => (6, 0x18),            // U-turn (6 o'clock, +-180 deg)
    }
}

#[cfg(test)]
fn roundabout(exit_angle: Option<i16>, left_hand: bool) -> Look {
    roundabout_for_profile(exit_angle, left_hand, Profile::Gen3)
}

fn roundabout_for_profile(exit_angle: Option<i16>, left_hand: bool, profile: Profile) -> Look {
    let _ = profile;
    let base = if left_hand { 0xC0 } else { 0x60 };
    let (k, arrow) = exit_angle.map_or((0, 0x00), roundabout_octant);
    let code = base + k;
    // Factory AppNavi (`Navi::CLUSTER::Turn::CInformation::SetCaseRotary`) emits `0x21` for LHT
    // clockwise 3D roundabouts and `0x20` for RHT counter-clockwise 3D roundabouts with the exit
    // direction in `arrow` within 400 m across both Classic2D (`0x115`) and Gen3 (`0x4CC`), while
    // `0xC0+k` / `0x60+k` with `arrow = 0xFF` are the far (> 400 m) and F2 TBT-list icon codes.
    let mode = if left_hand { 0x21 } else { 0x20 };
    Look { code, arrow, mode }
}

/// CarPlay maneuver types (the numbering of LIVI's livi-aa-stack ManeuverType) to 3rd-gen look.
#[cfg(test)]
pub fn look(m: &RouteGuidanceManeuverUpdate) -> Look {
    look_for_profile(m, Profile::Gen3)
}

/// CarPlay maneuver types mapped per cluster generation (`Gen3` vs `Classic2D`).
#[cfg(test)]
pub fn look_for_profile(m: &RouteGuidanceManeuverUpdate, profile: Profile) -> Look {
    look_for_profile_with_side(m, profile, false)
}

/// CarPlay maneuver types mapped per cluster generation (`Gen3` vs `Classic2D`), with a route-level
/// `route_left_hand` fallback when an individual maneuver omits `driving_side`.
pub fn look_for_profile_with_side(
    m: &RouteGuidanceManeuverUpdate,
    profile: Profile,
    route_left_hand: bool,
) -> Look {
    let l = |code, arrow| Look { code, arrow, mode: 0x0D };
    let left_hand = m.driving_side.map(|d| d == 1).unwrap_or(route_left_hand);
    let uturn = match profile {
        Profile::Gen3 | Profile::Unknown => {
            if left_hand { Look { code: 0x49, arrow: 0x0C, mode: 0x1F } } else { Look { code: 0x48, arrow: 0x24, mode: 0x1F } }
        }
        // 2D AppNavi has only 0x48 for far U-turn (0x49 is 3D-High only); near is 0x1F + 0x0C/0x24.
        Profile::Classic2D => Look { code: 0x48, arrow: if left_hand { 0x0C } else { 0x24 }, mode: 0x1F },
    };
    // Use universal 3Gen slight-right (`0x42`) / slight-left (`0x47`) far-icon codes instead of
    // directionless `0xA4` (IONIQ 6 capture), which MY21/22 IONIQ 5 AR-HUD does not recognize and
    // blanks out along with the km distance from ~10 km down to 400 m (#219).
    let off_ramp_right = match profile {
        Profile::Gen3 | Profile::Unknown => l(0x42, 0x06),
        Profile::Classic2D => Look { code: 0xAD, arrow: 0x0C, mode: 0x19 },
    };
    let off_ramp_left = match profile {
        Profile::Gen3 | Profile::Unknown => l(0x47, 0x2A),
        Profile::Classic2D => Look { code: 0xAE, arrow: 0x24, mode: 0x19 },
    };
    let highway_right = match profile {
        Profile::Gen3 | Profile::Unknown => l(0x42, 0x03),
        Profile::Classic2D => Look { code: 0xAD, arrow: 0x0C, mode: 0x19 },
    };
    let highway_left = match profile {
        Profile::Gen3 | Profile::Unknown => l(0x47, 0x2D),
        Profile::Classic2D => Look { code: 0xAE, arrow: 0x24, mode: 0x19 },
    };
    let ramp_angle_right = match profile {
        Profile::Gen3 | Profile::Unknown => l(0x42, 0x06),
        Profile::Classic2D => Look { code: 0xAD, arrow: 0x0C, mode: 0x19 },
    };
    let ramp_angle_left = match profile {
        Profile::Gen3 | Profile::Unknown => l(0x47, 0x2A),
        Profile::Classic2D => Look { code: 0xAE, arrow: 0x24, mode: 0x19 },
    };
    let arrive = Look { code: 0x71, arrow: 0x00, mode: 0x71 };
    match m.maneuver_type.unwrap_or(0) {
        1 | 20 => l(0x46, 0x24),               // left, end of road left
        2 | 21 => l(0x43, 0x0C),               // right, end of road right
        4 | 18 | 26 => uturn,                  // U-turn, U-turn to route, U-turn when possible
        6 | 7 | 28..=46 => roundabout_for_profile(m.exit_angle, left_hand, profile),
        19 => roundabout_for_profile(Some(180), left_hand, profile), // roundabout U-turn
        // Generic `RampOff` (`8`): Apple Maps emits `8` (rather than `22`/`23`) for standard
        // motorway exits. Honor explicit signed `exit_angle` first (`< 0` left, `> 0` right), then
        // `driving_side` (`left_hand == true` exits left in RHD/LHT countries; right in LHD/RHT).
        8 => match m.exit_angle {
            Some(a) if a <= -5 => off_ramp_left,
            Some(a) if a >= 5 => off_ramp_right,
            _ => if left_hand { off_ramp_left } else { off_ramp_right },
        },
        23 => off_ramp_right,                  // off ramp right
        22 => off_ramp_left,                   // off ramp left
        10 | 12 | 24 | 25 | 27 => arrive,      // end of navigation, arrived (left/right), end of directions
        13 | 52 => highway_left,               // keep left, change highway left
        14 | 53 => highway_right,              // keep right, change highway right
        47 => l(0x45, 0x1E),                   // sharp left
        48 => l(0x44, 0x12),                   // sharp right
        49 => l(0x47, 0x2A),                   // slight left
        50 => l(0x42, 0x06),                   // slight right
        // Generic `ChangeHighway` (`51`): use signed `exit_angle` when given, or `driving_side`
        // when the phone omits `exit_angle` (explicit `Some(0)` stays straight).
        51 => match m.exit_angle {
            Some(a) if a >= 5 => ramp_angle_right,
            Some(a) if a <= -5 => ramp_angle_left,
            None => if left_hand { highway_left } else { highway_right },
            Some(_) => l(0x41, 0x00),
        },
        9 => match m.exit_angle {
            Some(a) if a >= 10 => ramp_angle_right,
            Some(a) if a <= -10 => ramp_angle_left,
            None => if left_hand { ramp_angle_left } else { ramp_angle_right },
            Some(_) => l(0x41, 0x00),
        },
        _ => l(0x41, 0x00),                    // straight, follow road, ferries, ...
    }
}

/// One lane's arrow from its angle (degrees, 0 = straight, positive = right).
/// Explicit AA GAL U-turn sentinels: `-181` = Left U-turn (`0x05`), `181` = Right U-turn (`0x22`).
/// Ambiguous iAP2 U-turn angles (`|a| >= 170`) follow driving side (`0x22` in LHT, `0x05` in RHT; #50).
fn lane_arrow_for_side(a: i16, left_hand: bool) -> u8 {
    match a {
        -10..=10 => 0x01,
        11..=60 => 0x02,
        61..=120 => 0x03,
        121..=169 => 0x04,
        -60..=-11 => 0x08,
        -120..=-61 => 0x07,
        -169..=-121 => 0x06,
        181 => 0x22,  // explicit Right U-turn (AA GAL U_TURN_RIGHT)
        -181 => 0x05, // explicit Left U-turn (AA GAL U_TURN_LEFT)
        _ => if left_hand { 0x22 } else { 0x05 }, // U-turn (Right in LHT, Left in RHT)
    }
}

#[cfg(test)]
fn lane_arrow(a: i16) -> u8 {
    lane_arrow_for_side(a, false)
}

/// The F1 lane message (81 bytes): F1 <count> 00 <colour per lane, 16> then per lane
/// <underlay> <overlay> 00. Colour = overlay << 2 | underlay, 1 white (take this lane), 3 grey.
/// CarPlay lane status: 0 not good, 1 good, 2 preferred.
#[cfg(test)]
pub fn lanes_msg(g: &LaneGuidanceInformation) -> Vec<u8> {
    lanes_msg_for_side(g, false)
}

/// Side-aware F1 lane message (`left_hand = true` renders iAP2 U-turn lanes as Right U-turn `0x22`
/// and combined Straight + Right U-turn as `(0x10, 0x23)`; #50).
pub fn lanes_msg_for_side(g: &LaneGuidanceInformation, left_hand: bool) -> Vec<u8> {
    let mut m = vec![0u8; 81];
    m[0] = 0xF1;
    let lanes: Vec<&LaneInformation> = g.lanes.iter().take(16).collect();
    m[1] = lanes.len() as u8;
    for (i, l) in lanes.iter().enumerate() {
        let good = l.status.unwrap_or(0) >= 1;
        let mut angles: Vec<i16> = l.angles.clone();
        if angles.is_empty() {
            angles.extend(l.highlight_angle);
        }
        let arrows: Vec<u8> = angles.iter().map(|&a| lane_arrow_for_side(a, left_hand)).collect();
        let pair = |a: u8, b: u8| arrows.contains(&a) && arrows.contains(&b);
        let combined = if arrows.len() < 2 {
            None
        } else if pair(0x01, 0x02) {
            Some((0x10, 0x13))
        } else if pair(0x01, 0x03) {
            Some((0x10, 0x12))
        } else if pair(0x01, 0x07) {
            Some((0x09, 0x0C))
        } else if pair(0x01, 0x08) {
            Some((0x09, 0x0D))
        } else if pair(0x01, 0x06) {
            Some((0x09, 0x0B))
        } else if pair(0x01, 0x05) {
            Some((0x09, 0x0A))
        } else if pair(0x01, 0x22) {
            Some((0x10, 0x23))
        } else if pair(0x07, 0x03) {
            Some((0x1F, 0x20))
        } else {
            None
        };
        let (under, over, colour) = match combined {
            Some((u, o)) => (u, o, if good { 0x05 } else { 0x0F }),
            None => {
                let a = l
                    .highlight_angle
                    .or(angles.first().copied())
                    .map_or(0x01, |ang| lane_arrow_for_side(ang, left_hand));
                (a, 0x00, if good { 0x01 } else { 0x03 })
            }
        };
        m[3 + i] = colour;
        m[19 + 3 * i] = under;
        m[20 + 3 * i] = over;
    }
    m
}
const BLANK_LANES: [u8; 1] = [0xF1];

fn le(v: u32) -> [u8; 2] {
    (v.min(0xFFFE) as u16).to_le_bytes()
}

/// Cluster/HUD distance units. Auto follows the phone's iAP2 route-guidance units
/// (`distance_*_units`); metric/imperial force the system.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum Units {
    #[default]
    Auto,
    Metric,
    Imperial,
}

impl Units {
    pub fn parse(s: &str) -> Units {
        match s.trim().to_ascii_lowercase().as_str() {
            "metric" | "km" | "m" => Units::Metric,
            "imperial" | "mi" | "mile" | "miles" | "yd" | "us" | "uk" => Units::Imperial,
            _ => Units::Auto,
        }
    }
}

/// The car's distance-unit nibble, decoded from the IONIQ 5 cluster capture:
/// 0 = metres, 1 = km (whole + tenths), 2 = miles (whole + tenths), 4 = yards (value is yards).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Sub {
    Meters,
    Km,
    Miles,
    Yards,
}

const M_PER_MILE: f64 = 1609.344;
const M_PER_YARD: f64 = 0.9144;
/// below this (~0.2 mi) an imperial distance with no explicit phone unit is shown in yards
const YARDS_BELOW_M: u32 = 322;
/// above this (~995 yd) yards would reach 4 digits (>= 1000, which blanks the Gen3 HUD), so switch to miles
const YARDS_MAX_M: u32 = 910;

/// Normalized distance unit reported by the phone, unifying Apple's 0-based iAP2
/// `RouteGuidanceDisplayUnits` (`0=km, 1=miles, 2=m, 3=yards, 4=feet`) and Android Auto's
/// 1-based `NavigationDistanceUnit` (`1=m, 2/3=km, 4/5=miles, 6=feet, 7=yards`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PhoneUnit {
    Meters,
    Km,
    Miles,
    Yards,
}

impl PhoneUnit {
    fn is_imperial(self) -> bool {
        matches!(self, PhoneUnit::Miles | PhoneUnit::Yards)
    }

    /// Parse unit suffix (or display/metre ratio fallback) from iAP2 `*_display` strings such as
    /// `"200\u{00a0}yd"`, `"0.5 mi"`, `"500 ft"`, `"90\u{00a0}m"`, `"1.2 km"`, or `"1.0"` at `1609 m`.
    fn from_display_str(display: &str, dist_m: Option<u32>) -> Option<PhoneUnit> {
        let s = display.trim().to_ascii_lowercase();
        if s.is_empty() {
            return None;
        }
        let alpha_tail: String = s
            .chars()
            .rev()
            .take_while(|c| c.is_ascii_alphabetic())
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        match alpha_tail.as_str() {
            "km" | "kilometer" | "kilometers" | "kilometre" | "kilometres" => {
                return Some(PhoneUnit::Km);
            }
            "mi" | "mile" | "miles" => return Some(PhoneUnit::Miles),
            "yd" | "yds" | "yard" | "yards" | "ft" | "feet" => return Some(PhoneUnit::Yards),
            "m" | "meter" | "meters" | "metre" | "metres" => return Some(PhoneUnit::Meters),
            _ => {}
        }
        if alpha_tail.is_empty() {
            if let Some(dm) = dist_m.filter(|&d| d >= 600) {
                let num_s = s.replace(',', ".");
                if let Ok(val) = num_s.parse::<f64>() {
                    if val > 0.2 {
                        let ratio = (dm as f64) / val;
                        if (1350.0..=1900.0).contains(&ratio) {
                            return Some(PhoneUnit::Miles);
                        } else if (850.0..=1150.0).contains(&ratio) {
                            return Some(PhoneUnit::Km);
                        }
                    }
                }
            }
        }
        None
    }

    /// Apple iAP2 `RouteGuidanceUpdate` (`0x5201` params `9` & `12`) / `0x5202` param `7`:
    /// `0 = km`, `1 = miles`, `2 = m` (verified in LIVI `events.rs` `350 m -> "350", units=2`),
    /// `3 = yards`, `4 = feet` (both small imperial units render as `Sub::Yards` on Hyundai clusters).
    fn from_iap2(u: Option<u8>, display: Option<&str>, dist_m: Option<u32>) -> Option<PhoneUnit> {
        if let Some(from_str) = display.and_then(|d| Self::from_display_str(d, dist_m)) {
            // Explicit text suffix ("yd", "mi", "ft", "km", "m") always wins when present.
            if display.is_some_and(|d| d.chars().any(|c| c.is_ascii_alphabetic())) {
                return Some(from_str);
            }
            if u.is_none() || u.is_some_and(|v| v > 4) {
                return Some(from_str);
            }
        }
        match u {
            Some(0) => Some(PhoneUnit::Km),
            Some(1) => Some(PhoneUnit::Miles),
            Some(2) => Some(PhoneUnit::Meters),
            Some(3) | Some(4) => Some(PhoneUnit::Yards),
            _ => None,
        }
    }

    /// Android Auto `NavigationDistanceUnit` (`livi-aa-proto/proto/navigation.proto`):
    /// `1 = METERS`, `2/3 = KILOMETERS`, `4/5 = MILES`, `6 = FEET`, `7 = YARDS`.
    fn from_aa(u: i32) -> Option<PhoneUnit> {
        match u {
            1 => Some(PhoneUnit::Meters),
            2 | 3 => Some(PhoneUnit::Km),
            4 | 5 => Some(PhoneUnit::Miles),
            6 | 7 => Some(PhoneUnit::Yards),
            _ => None,
        }
    }
}

/// Quantize small-unit distances (metres or yards) to match OEM Hyundai `AppNavi` steps
/// (`290, 280, ..., 20, 10, 5, 0`), avoiding distracting 1 m / 1 yd ticks and excess UART traffic.
fn quantize_small(v: u32) -> u32 {
    match v {
        0..=2 => 0,
        3..=7 => 5,
        _ => (v.saturating_add(5) / 10).saturating_mul(10),
    }
}

/// Pick the sub-unit for one distance given the resolved system and the phone's own unit (if any).
fn sub_for(dist_m: u32, imperial: bool, phone_unit: Option<PhoneUnit>) -> Sub {
    if imperial {
        match phone_unit {
            Some(PhoneUnit::Miles) => Sub::Miles,
            Some(PhoneUnit::Yards) if dist_m < YARDS_MAX_M => Sub::Yards,
            Some(PhoneUnit::Yards) => Sub::Miles,
            _ => {
                if dist_m < YARDS_BELOW_M {
                    Sub::Yards
                } else {
                    Sub::Miles
                }
            }
        }
    } else {
        // Metric follows the magnitude, as the built-in nav does: metres below 1 km, km from 1 km.
        // The phone's unit is not used here: Apple Maps keeps "km" on approach (585 m was shown
        // as 0.5 km on the IONIQ 6 cluster, 2026-12-22).
        let _ = phone_unit;
        if dist_m < 1000 {
            Sub::Meters
        } else {
            Sub::Km
        }
    }
}

/// Encode a distance (metres) in the given sub-unit: (unit nibble, value for the LE field, tenths).
fn enc(dist_m: u32, sub: Sub) -> (u8, u16, u8) {
    match sub {
        // Gen3 HUD blanks if unit nibble 0 (metres) or 4 (yards) receives >= 1000; cap at 990.
        Sub::Meters => (0, quantize_small(dist_m).min(990) as u16, 0),
        Sub::Km => (1, (dist_m / 1000).min(0xFFFE) as u16, ((dist_m % 1000) / 100) as u8),
        Sub::Yards => {
            let yds = (dist_m as f64 / M_PER_YARD).round() as u32;
            (4, quantize_small(yds).min(990) as u16, 0)
        }
        Sub::Miles => {
            let tenths = (dist_m as f64 / (M_PER_MILE / 10.0)).round() as u32;
            (2, (tenths / 10).min(0xFFFE) as u16, (tenths % 10) as u8)
        }
    }
}

fn be(v: u32) -> [u8; 2] {
    (v.min(0xFFFE) as u16).to_be_bytes()
}

/// The approach bar: 90 at 400 m down to 10, as the built-in nav draws it; 0 farther out.
/// A roundabout sprite (`0x60+k` right-hand, `0xC0+k` left-hand traffic).
fn is_roundabout_code(code: u8) -> bool {
    matches!(code, 0x60..=0x6B | 0xC0..=0xCB)
}

fn bar(dist: u32, near: bool) -> u8 {
    if !near { 0 } else { (dist.div_ceil(40) * 10).clamp(10, 90) as u8 }
}

#[derive(Default, Clone, PartialEq, Debug)]
pub struct Frames {
    pub can: Vec<(u16, [u8; 8])>,
    pub dest: Option<Vec<u8>>,
    pub street: Option<Vec<u8>>,
    pub list: Option<Vec<u8>>,
    pub lanes: Option<Vec<u8>>,
}

/// Apple Maps EV Routing next charging stop from `RouteGuidanceUpdate` (`0x5201` params `22`–`24`,
/// ref. `xwtk/projection.ev-routing` `rg.c`, GPL-3.0-or-later).
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
struct CpChargingStop {
    /// Param `22`: 0 unclassified, 1 charge station, 2 charging uncertain, 3 charging expected.
    stop_type: u8,
    /// True if any param `23` connector is a DC type (0 CCS1, 1 CCS2, 3 CHAdeMO, 5 GB/T DC, 7 NACS DC)
    /// or reports `Power >= 50_000 W`.
    is_dc: bool,
    /// Highest connector power (W) from param `23` sub-param `2`.
    max_power_w: u32,
    /// Optional arrival battery energy (Wh) from param `24`.
    arrival_wh: Option<u32>,
}

fn cp_dc_connector(connector_type: u8) -> bool {
    matches!(connector_type, 0 | 1 | 3 | 5 | 7)
}

/// Extract Apple Maps EV charging-stop parameters `22`–`24` from a raw `0x5201` frame.
/// Parameter `22` begins a fresh stop set (clearing prior connector/power/arrival values);
/// omitted parameters leave the existing state untouched across delta updates.
fn parse_cp_charging_stop(frame: &[u8], cur: Option<CpChargingStop>) -> (Option<CpChargingStop>, bool) {
    let Ok((0x5201, payload)) = iap2_csm::frame_header(frame) else {
        return (cur, false);
    };
    let mut next = cur;
    let mut changed = false;
    for (id, b) in iap2_csm::split_params(payload) {
        match id {
            22 if !b.is_empty() => {
                next = Some(CpChargingStop {
                    stop_type: b[0],
                    is_dc: false,
                    max_power_w: 0,
                    arrival_wh: None,
                });
                changed = true;
            }
            23 => {
                let mut ctype: Option<u8> = None;
                let mut power_w: u32 = 0;
                for (sub, sb) in iap2_csm::split_params(b) {
                    match sub {
                        0 if !sb.is_empty() => ctype = Some(sb[0]),
                        2 if sb.len() >= 4 => {
                            power_w = u32::from_be_bytes([sb[0], sb[1], sb[2], sb[3]]);
                        }
                        _ => {}
                    }
                }
                if let Some(ref mut s) = next {
                    let prev = *s;
                    if power_w > s.max_power_w {
                        s.max_power_w = power_w;
                    }
                    if ctype.is_some_and(cp_dc_connector) || power_w >= 50_000 {
                        s.is_dc = true;
                    }
                    if *s != prev {
                        changed = true;
                    }
                }
            }
            24 if b.len() >= 4 => {
                let wh = u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
                if let Some(ref mut s) = next {
                    if s.arrival_wh != Some(wh) {
                        s.arrival_wh = Some(wh);
                        changed = true;
                    }
                }
            }
            _ => {}
        }
    }
    (next, changed)
}

#[derive(Default)]
struct Route {
    state: Option<u8>,
    current: Vec<u16>,
    dist_to_maneuver: Option<u32>,
    dist_remaining: Option<u32>,
    dist_to_maneuver_units: Option<PhoneUnit>,
    dist_remaining_units: Option<PhoneUnit>,
    time_remaining: Option<u64>,
    eta_hhmm: Option<(u8, u8)>,
    road: Option<String>,
    dest: Option<String>,
    /// Android Auto: the next stop, `dist_remaining` and `time_remaining` are for the last one
    aa_next_stop: Option<String>,
    aa_charging_station: Option<AaChargingStation>,
    aa_next_stop_s: Option<u64>,
    aa_next_stop_m: Option<u64>,
    /// Apple CarPlay (Apple Maps EV Routing): next charging stop from `0x5201` params `22`–`24`
    cp_stop: Option<CpChargingStop>,
    source: Option<String>,
    lane_index: Option<u16>,
    lanes_shown: bool,
    near: bool,
    last_valid_primary: Option<u16>,
    maneuvers: BTreeMap<u16, RouteGuidanceManeuverUpdate>,
    lanes: BTreeMap<u16, LaneGuidanceInformation>,
}

impl Route {
    fn is_google_maps(&self) -> bool {
        self.source
            .as_deref()
            .is_some_and(|s| s.to_ascii_lowercase().contains("google"))
    }

    /// Majority vote across `driving_side` tags in the active route's maneuvers:
    /// `Some(true)` if left-hand (`Some(1)`) outnumbers right-hand (`Some(0)`),
    /// `Some(false)` if right-hand (`Some(0)`) outnumbers left-hand (`Some(1)`),
    /// `None` if no maneuver carries `driving_side` or counts are tied.
    fn route_left_hand(&self) -> Option<bool> {
        let mut lht = 0usize;
        let mut rht = 0usize;
        for m in self.maneuvers.values() {
            match m.driving_side {
                Some(1) => lht += 1,
                Some(0) => rht += 1,
                _ => {}
            }
        }
        if lht > rht {
            Some(true)
        } else if rht > lht {
            Some(false)
        } else {
            None
        }
    }

    /// Active slice of `self.current`, skipping any leading `ProceedToRoute` (`maneuver_type == 11`)
    /// depart stub when an actual maneuver follows it (e.g. `[0, 1]` at route start).
    fn active_current(&self) -> &[u16] {
        let mut s = self.current.as_slice();
        while s.len() > 1 {
            let is_proceed = self
                .maneuvers
                .get(&s[0])
                .and_then(|m| m.maneuver_type)
                .is_some_and(|t| t == 11);
            if is_proceed {
                s = &s[1..];
            } else {
                break;
            }
        }
        s
    }

    /// Returns `(primary_maneuver_idx, list_after_idx)`:
    /// - `primary_maneuver_idx` is always the first active maneuver (`active[0]`), which is the
    ///   immediate upcoming turn `distance_to_maneuver` counts down to in both Apple Maps and
    ///   Google Maps (or the first non-`ProceedToRoute` queued maneuver when `current` is empty
    ///   and `dist_to_maneuver` is already known).
    /// - `list_after_idx` is the base index after which the cluster TBT list's "next" slots
    ///   (`+1`, `+2`) start:
    ///   - Google Maps puts `[current_turn, next_turn_preview]` in `current_maneuver_list` (with
    ///     `distance_between == None` on subsequent maneuvers), so `next_turn` starts at
    ///     `primary_maneuver_idx + 1` (`list_after_idx == primary_maneuver_idx`).
    ///   - Apple Maps groups a compound/refined current junction as `[a, b]` (both carrying the
    ///     current junction's `distance_between: Some(_)`) and jumps to `b + 1` after that single
    ///     junction completes, so `list_after_idx == b` (`active.last()`).
    fn primary_and_list_base(&self, arrived: bool) -> (Option<u16>, Option<u16>) {
        let active = self.active_current();
        if let Some(pos) = active.iter().position(|idx| self.maneuvers.contains_key(idx)) {
            let first = active[pos];
            let rest = &active[pos..];
            let list_base = match rest.last().copied() {
                Some(last)
                    if last > first
                        && !self.is_google_maps()
                        && self
                            .maneuvers
                            .get(&last)
                            .and_then(|m| m.distance_between)
                            .is_some() =>
                {
                    last
                }
                _ => first,
            };
            return (Some(first), Some(list_base));
        }
        if let Some(prev) = self.last_valid_primary.filter(|idx| self.maneuvers.contains_key(idx)) {
            return (Some(prev), Some(prev));
        }
        if !arrived && self.dist_to_maneuver.is_some() {
            let fallback = self
                .maneuvers
                .iter()
                .find(|(_, m)| m.maneuver_type != Some(11))
                .or_else(|| self.maneuvers.iter().next())
                .map(|(&idx, _)| idx);
            return (fallback, fallback);
        }
        (None, None)
    }
}

/// Active leg navigation ETA & distance exported to `/run/iap2bt/nav-eta` for split-screen
/// ETA + preconditioning recommendation (ioniqApp#59).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NavEta {
    pub eta_secs: u64,
    pub dist_m: u64,
    pub is_charger: bool,
    pub charger_kw: i32,
}

pub struct Hud {
    out: Option<mpsc::SyncSender<Vec<Out>>>,
    out_drops: u64,
    pub profile: Profile,
    profile_auto_fallback: bool,
    canservice_confirmed: bool,
    profile_redetect_at: Option<Instant>,
    car_name: String,
    route: Route,
    tz_min: i32,
    phone_tz_known: bool,
    car_tz_min: Option<i32>,
    car_tz_checked: Option<Instant>,
    pub car_tz_file: String,
    last_rx: Option<Instant>,
    eta_updated_at: Option<Instant>,
    explicitly_canceled: bool,
    arrived_at: Option<Instant>,
    arrived_latched: bool,
    sent: Frames,
    /// the idle batch met a full queue: Some(the lanes too). Sent by `tick`, or in front of new guidance
    idle_pending: Option<bool>,
    active: bool,
    cp_session_alive: bool,
    aa_guiding: bool,
    aa_rich_nav: bool,
    last_refresh: Instant,
    last_fast: Instant,
    last_note: String,
    /// the clock for ETA (UTC milliseconds), replaceable in tests
    pub now_utc_ms: fn() -> u64,
    /// the flag file for libhudshim.so ("" = none)
    pub own: String,
    owned_at: Option<Instant>,
    /// Flag files that switch cluster/HUD TBT ownership to onboard AppNavi (Issue #146).
    /// When any exists, phone TBT UART frames and `own` touches are suppressed while route
    /// decoding (`next_charger()` for EV battery preconditioning) stays active.
    pub onboard_tbt_paths: Vec<String>,
    onboard_tbt: bool,
    onboard_tbt_checked: Option<Instant>,
    /// Session-latched left-hand traffic indicator (`Some(true)` = LHT, `Some(false)` = RHT),
    /// preserved across AA `TurnEvent` `maneuvers.clear()` and subsequent pure-freeway steps (#50).
    session_left_hand: Option<bool>,
    /// Car RHD indicator files (`cpaac.rhd` / `rhd`) checked as fallback when no maneuver has
    /// specified `driving_side` yet (#50).
    pub car_rhd_paths: Vec<String>,
    car_rhd_override: Option<bool>,
    car_rhd_cached: Option<bool>,
    car_rhd_checked: Option<Instant>,
    /// distance units on the cluster/HUD (default Auto: follow the phone)
    pub units: Units,
    decode_errs_5201: u32,
    decode_errs_5202: u32,
    decode_errs_5204: u32,
}

fn lenient_be_u64(b: &[u8]) -> Option<u64> {
    match b {
        [] => None,
        [v] => Some(u64::from(*v)),
        [a, c] => Some(u64::from(u16::from_be_bytes([*a, *c]))),
        [a, c, d, e] => Some(u64::from(u32::from_be_bytes([*a, *c, *d, *e]))),
        [a, c, d, e, f, g, h, i] => Some(u64::from_be_bytes([*a, *c, *d, *e, *f, *g, *h, *i])),
        _ => None,
    }
}

fn lenient_be_i64(b: &[u8]) -> Option<i64> {
    match b {
        [] => None,
        [v] => Some(i64::from(*v as i8)),
        [a, c] => Some(i64::from(i16::from_be_bytes([*a, *c]))),
        [a, c, d, e] => Some(i64::from(i32::from_be_bytes([*a, *c, *d, *e]))),
        [a, c, d, e, f, g, h, i] => Some(i64::from_be_bytes([*a, *c, *d, *e, *f, *g, *h, *i])),
        _ => None,
    }
}

fn lenient_csm_str(b: &[u8]) -> String {
    let cut = b.strip_suffix(&[0]).unwrap_or(b);
    String::from_utf8_lossy(cut).into_owned()
}

/// Fallback TLV parser for `0x5201` (`RouteGuidanceUpdate`) in case strict `iap2-csm` decoding fails
/// on one optional parameter (e.g. a non-NUL-terminated multi-byte UTF-8 display string or non-standard
/// integer width from third-party CarPlay navigation apps).
fn lenient_decode_5201(frame: &[u8]) -> Option<RouteGuidanceUpdate> {
    let (msg_id, payload) = iap2_csm::frame_header(frame).ok()?;
    if msg_id != 0x5201 {
        return None;
    }
    let mut m = RouteGuidanceUpdate {
        display_component_id: None,
        state: None,
        maneuver_state: None,
        current_road_name: None,
        destination_name: None,
        eta: None,
        time_remaining: None,
        distance_remaining: None,
        distance_remaining_display: None,
        distance_remaining_units: None,
        distance_to_maneuver: None,
        distance_to_maneuver_display: None,
        distance_to_maneuver_units: None,
        current_maneuver_list: None,
        maneuver_count: None,
        visible_in_app: None,
        lane_guidance_index: None,
        lane_guidance_count: None,
        lane_guidance_shown: None,
        source_name: None,
        source_supports_route_guidance: None,
        destination_time_zone_offset_minutes: None,
    };
    for (id, b) in iap2_csm::split_params(payload) {
        match id {
            0 => m.display_component_id = lenient_be_u64(b).and_then(|v| u16::try_from(v).ok()),
            1 => m.state = lenient_be_u64(b).and_then(|v| u8::try_from(v).ok()),
            2 => m.maneuver_state = lenient_be_u64(b).and_then(|v| u8::try_from(v).ok()),
            3 => m.current_road_name = Some(lenient_csm_str(b)),
            4 => m.destination_name = Some(lenient_csm_str(b)),
            5 => m.eta = lenient_be_u64(b),
            6 => m.time_remaining = lenient_be_u64(b),
            7 => m.distance_remaining = lenient_be_u64(b).map(|v| v.min(u64::from(u32::MAX)) as u32),
            8 => m.distance_remaining_display = Some(lenient_csm_str(b)),
            9 => m.distance_remaining_units = lenient_be_u64(b).and_then(|v| u8::try_from(v).ok()),
            10 => m.distance_to_maneuver = lenient_be_u64(b).map(|v| v.min(u64::from(u32::MAX)) as u32),
            11 => m.distance_to_maneuver_display = Some(lenient_csm_str(b)),
            12 => m.distance_to_maneuver_units = lenient_be_u64(b).and_then(|v| u8::try_from(v).ok()),
            13 => m.current_maneuver_list = Some(b.to_vec()),
            14 => m.maneuver_count = lenient_be_u64(b).and_then(|v| u16::try_from(v).ok()),
            15 => m.visible_in_app = b.first().map(|&v| v != 0),
            16 => m.lane_guidance_index = lenient_be_u64(b).and_then(|v| u16::try_from(v).ok()),
            17 => m.lane_guidance_count = lenient_be_u64(b).and_then(|v| u16::try_from(v).ok()),
            18 => m.lane_guidance_shown = b.first().map(|&v| v != 0),
            19 => m.source_name = Some(lenient_csm_str(b)),
            20 => m.source_supports_route_guidance = b.first().map(|&v| v != 0),
            21 => {
                m.destination_time_zone_offset_minutes =
                    lenient_be_i64(b).and_then(|v| i16::try_from(v).ok());
            }
            _ => {}
        }
    }
    Some(m)
}

/// Fallback TLV parser for `0x5202` (`RouteGuidanceManeuverUpdate`) when strict `iap2-csm`
/// decoding fails (e.g. non-NUL-terminated string or unexpected integer width).
fn lenient_decode_5202(frame: &[u8]) -> Option<RouteGuidanceManeuverUpdate> {
    let (msg_id, payload) = iap2_csm::frame_header(frame).ok()?;
    if msg_id != 0x5202 {
        return None;
    }
    let mut m = RouteGuidanceManeuverUpdate {
        display_component_id: None,
        index: None,
        description: None,
        maneuver_type: None,
        after_maneuver_road_name: None,
        distance_between: None,
        distance_between_display: None,
        distance_between_units: None,
        driving_side: None,
        junction_type: None,
        junction_element_angles: Vec::new(),
        exit_angle: None,
        linked_lane_guidance: None,
        exit_info: None,
    };
    for (id, b) in iap2_csm::split_params(payload) {
        match id {
            0 => m.display_component_id = lenient_be_u64(b).and_then(|v| u16::try_from(v).ok()),
            1 => m.index = lenient_be_u64(b).and_then(|v| u16::try_from(v).ok()),
            2 => m.description = Some(lenient_csm_str(b)),
            3 => m.maneuver_type = lenient_be_u64(b).and_then(|v| u8::try_from(v).ok()),
            4 => m.after_maneuver_road_name = Some(lenient_csm_str(b)),
            5 => m.distance_between = lenient_be_u64(b).map(|v| v.min(u64::from(u32::MAX)) as u32),
            6 => m.distance_between_display = Some(lenient_csm_str(b)),
            7 => m.distance_between_units = lenient_be_u64(b).and_then(|v| u8::try_from(v).ok()),
            8 => m.driving_side = lenient_be_u64(b).and_then(|v| u8::try_from(v).ok()),
            9 => m.junction_type = lenient_be_u64(b).and_then(|v| u8::try_from(v).ok()),
            10 => {
                if let Some(a) = lenient_be_i64(b).and_then(|v| i16::try_from(v).ok()) {
                    m.junction_element_angles.push(a);
                }
            }
            11 => m.exit_angle = lenient_be_i64(b).and_then(|v| i16::try_from(v).ok()),
            12 => m.linked_lane_guidance = lenient_be_u64(b).and_then(|v| u16::try_from(v).ok()),
            13 => m.exit_info = Some(lenient_csm_str(b)),
            _ => {}
        }
    }
    Some(m)
}

/// Fallback TLV parser for `0x5204` (`LaneGuidanceInformation`) when strict `iap2-csm` decoding
/// fails on a non-NUL-terminated description or lane sub-parameter.
fn lenient_decode_5204(frame: &[u8]) -> Option<LaneGuidanceInformation> {
    let (msg_id, payload) = iap2_csm::frame_header(frame).ok()?;
    if msg_id != 0x5204 {
        return None;
    }
    let mut m = LaneGuidanceInformation {
        display_component_id: None,
        index: None,
        lanes: Vec::new(),
        description: None,
    };
    for (id, b) in iap2_csm::split_params(payload) {
        match id {
            0 => m.display_component_id = lenient_be_u64(b).and_then(|v| u16::try_from(v).ok()),
            1 => m.index = lenient_be_u64(b).and_then(|v| u16::try_from(v).ok()),
            2 => {
                let mut lane = LaneInformation {
                    index: None,
                    status: None,
                    angles: Vec::new(),
                    highlight_angle: None,
                };
                for (lid, lb) in iap2_csm::split_params(b) {
                    match lid {
                        0 => lane.index = lenient_be_u64(lb).and_then(|v| u16::try_from(v).ok()),
                        1 => lane.status = lenient_be_u64(lb).and_then(|v| u8::try_from(v).ok()),
                        2 => {
                            if let Some(a) = lenient_be_i64(lb).and_then(|v| i16::try_from(v).ok()) {
                                lane.angles.push(a);
                            }
                        }
                        3 => lane.highlight_angle = lenient_be_i64(lb).and_then(|v| i16::try_from(v).ok()),
                        _ => {}
                    }
                }
                m.lanes.push(lane);
            }
            3 => m.description = Some(lenient_csm_str(b)),
            _ => {}
        }
    }
    Some(m)
}

fn parse_rhd_flag(s: &str) -> Option<bool> {
    match s.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" | "right" | "rhd" => Some(true),
        "0" | "false" | "no" | "off" | "left" | "lhd" => Some(false),
        _ => None,
    }
}

fn system_utc_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

impl Hud {
    /// `tty` empty: guidance is decoded and logged, nothing is written.
    #[allow(dead_code)]
    pub fn new(tty: &str) -> Hud {
        Self::new_with_profile(tty, Profile::Gen3, "default")
    }

    pub fn new_for_car(tty: &str, profile_setting: &str, car_name: &str) -> Hud {
        let (profile, why) = detect_profile(profile_setting, car_name);
        let mut h = Self::new_with_profile(tty, profile, why);
        h.profile_auto_fallback = matches!(profile, Profile::Unknown);
        h.canservice_confirmed = why == "config" || why.starts_with("auto: CANService");
        h.car_name = car_name.to_string();
        h
    }

    pub fn new_with_profile(tty: &str, profile: Profile, why: &str) -> Hud {
        let out = (!tty.is_empty()).then(|| {
            let (tx, rx) = mpsc::sync_channel::<Vec<Out>>(HUD_QUEUE_CAP);
            let path = tty.to_string();
            std::thread::spawn(move || writer(&path, rx));
            tx
        });
        log!(
            "hud: CarPlay directions on the cluster/HUD {} (profile={} [{}])",
            if tty.is_empty() { "off (hud_tty empty) - decoded and logged only".to_string() } else { format!("-> {tty}") },
            profile.name(),
            why
        );
        Hud {
            out,
            out_drops: 0,
            profile,
            profile_auto_fallback: false,
            canservice_confirmed: true,
            profile_redetect_at: None,
            car_name: String::new(),
            route: Route::default(),
            tz_min: 0,
            phone_tz_known: false,
            car_tz_min: None,
            car_tz_checked: None,
            car_tz_file: "/run/iap2bt/car_tz".to_string(),
            last_rx: None,
            eta_updated_at: None,
            explicitly_canceled: false,
            arrived_at: None,
            arrived_latched: false,
            sent: Frames::default(),
            idle_pending: None,
            active: false,
            cp_session_alive: false,
            aa_guiding: false,
            aa_rich_nav: false,
            last_refresh: Instant::now(),
            last_fast: Instant::now(),
            last_note: String::new(),
            now_utc_ms: system_utc_ms,
            own: String::new(),
            owned_at: None,
            onboard_tbt_paths: vec![
                "/run/iap2bt/tbt_onboard".to_string(),
                "/rw_data/ioniqapp/tbt_onboard".to_string(),
                "/rw_data/om/iap2/tbt_onboard".to_string(),
            ],
            onboard_tbt: false,
            onboard_tbt_checked: None,
            session_left_hand: None,
            car_rhd_paths: vec![
                "/rw_data/om/iap2/rhd".to_string(),
                "/run/iap2bt/cpaac.rhd".to_string(),
                "/rw_data/om/iap2/rhd.cache".to_string(),
                "/rw_data/om/iap2/vs_rhd".to_string(),
            ],
            car_rhd_override: None,
            car_rhd_cached: None,
            car_rhd_checked: None,
            units: Units::Auto,
            decode_errs_5201: 0,
            decode_errs_5202: 0,
            decode_errs_5204: 0,
        }
    }

    fn redetect_profile_with<I>(&mut self, cmdlines: I)
    where
        I: IntoIterator<Item = Vec<String>>,
    {
        if self.canservice_confirmed {
            return;
        }
        let (p, why) = detect_profile_from_cmdlines("auto", &self.car_name, cmdlines);
        if why.starts_with("auto: CANService") {
            self.canservice_confirmed = true;
            self.profile_auto_fallback = false;
            if p != self.profile {
                self.profile = p;
                self.sent = Frames::default();
                log!("hud: CANService confirmed profile -> {} [{}]", p.name(), why);
            }
        } else if self.profile == Profile::Unknown && p != Profile::Unknown {
            self.profile = p;
            self.profile_auto_fallback = false;
            log!("hud: late profile switch -> {} [{}]", p.name(), why);
        }
    }

    fn redetect_profile(&mut self) {
        if self.canservice_confirmed {
            return;
        }
        if self.profile_redetect_at.is_some_and(|t| t.elapsed() < Duration::from_secs(1)) {
            return;
        }
        self.profile_redetect_at = Some(Instant::now());
        self.redetect_profile_with(read_proc_cmdlines());
    }

    /// Every iAP2 message from the phone (Bluetooth link or the CarPlay session's tunnel).
    pub fn on_frame(&mut self, frame: &[u8]) {
        if frame.len() < 6 {
            return;
        }
        self.redetect_profile();
        self.refresh_car_rhd();
        match u16::from_be_bytes([frame[4], frame[5]]) {
            0x5201 => {
                if self.aa_guiding {
                    self.aa_guiding = false;
                    self.aa_rich_nav = false;
                    self.route = Route::default();
                }
                let m = match RouteGuidanceUpdate::decode(frame) {
                    Ok(m) => m,
                    Err(e) => {
                        self.decode_errs_5201 = self.decode_errs_5201.saturating_add(1);
                        if self.decode_errs_5201 <= 5 {
                            log!(
                                "hud: 0x5201 strict decode error ({e}, {} bytes) - falling back to lenient TLV parser",
                                frame.len()
                            );
                        }
                        let Some(m) = lenient_decode_5201(frame) else { return };
                        m
                    }
                };
                self.guidance(m);
                if matches!(self.route.state, Some(0) | Some(2)) {
                    self.route.cp_stop = None;
                } else {
                    let (next_stop, changed) = parse_cp_charging_stop(frame, self.route.cp_stop);
                    self.route.cp_stop = next_stop;
                    if changed {
                        if let Some(s) = next_stop {
                            log!(
                                "hud: Apple Maps EV next stop: type={} dc={} max_power={}W arrival={:?}Wh",
                                s.stop_type,
                                s.is_dc,
                                s.max_power_w,
                                s.arrival_wh
                            );
                        }
                    }
                }
            }
            0x5203 => {
                self.route.cp_stop = None;
                return;
            }
            0x5202 => {
                let m = match RouteGuidanceManeuverUpdate::decode(frame) {
                    Ok(m) => m,
                    Err(e) => {
                        self.decode_errs_5202 = self.decode_errs_5202.saturating_add(1);
                        if self.decode_errs_5202 <= 5 {
                            log!(
                                "hud: 0x5202 strict decode error ({e}, {} bytes) - falling back to lenient TLV parser",
                                frame.len()
                            );
                        }
                        let Some(m) = lenient_decode_5202(frame) else { return };
                        m
                    }
                };
                let Some(i) = m.index else { return };
                log!("hud: maneuver #{i} type {:?} side {:?} junction {:?} exit angle {:?} angles {:?} after {:?} \
                      between {:?} m lanes {:?}", m.maneuver_type, m.driving_side, m.junction_type, m.exit_angle,
                     m.junction_element_angles, m.after_maneuver_road_name, m.distance_between, m.linked_lane_guidance);
                if i == 0 && matches!(self.route.state, Some(5)) {
                    // New maneuver table arriving during an in-place reroute (`state == 5` without an
                    // intervening `state == 0`/`3`): drop stale tail indices from the previous route.
                    self.route.maneuvers.clear();
                    self.route.last_valid_primary = None;
                }
                self.route.maneuvers.insert(i, m);
                if let Some(lht) = self.route.route_left_hand() {
                    self.session_left_hand = Some(lht);
                }
                let (cur, list_base) = self.route.primary_and_list_base(self.route.state == Some(2));
                if cur.is_some() {
                    self.route.last_valid_primary = cur;
                }
                while self.route.maneuvers.len() > MAX_MANEUVERS {
                    let evict_first = self.route.maneuvers.keys().next().copied()
                        .is_some_and(|first| cur.is_some_and(|c| first < c));
                    if evict_first {
                        self.route.maneuvers.pop_first();
                    } else {
                        self.route.maneuvers.pop_last();
                    }
                }
                let relevant = match (cur, list_base) {
                    (Some(c), Some(lb)) => i >= c && i <= lb.saturating_add(2),
                    _ => i <= 2 && self.route.dist_to_maneuver.is_some(),
                };
                if !relevant {
                    return;
                }
            }
            0x5204 => {
                let m = match LaneGuidanceInformation::decode(frame) {
                    Ok(m) => m,
                    Err(e) => {
                        self.decode_errs_5204 = self.decode_errs_5204.saturating_add(1);
                        if self.decode_errs_5204 <= 5 {
                            log!(
                                "hud: 0x5204 strict decode error ({e}, {} bytes) - falling back to lenient TLV parser",
                                frame.len()
                            );
                        }
                        let Some(m) = lenient_decode_5204(frame) else { return };
                        m
                    }
                };
                let Some(i) = m.index else { return };
                let lanes: Vec<String> = m.lanes.iter()
                    .map(|l| format!("{:?}:{:?}/{:?}", l.status, l.angles, l.highlight_angle))
                    .collect();
                log!("hud: lane set #{i} {lanes:?} {:?}", m.description);
                self.route.lanes.insert(i, m);
                while self.route.lanes.len() > MAX_LANES {
                    let cur = self.route.lane_index;
                    let evict_first = self.route.lanes.keys().next().copied()
                        .is_some_and(|first| cur.is_some_and(|c| first < c));
                    if evict_first {
                        self.route.lanes.pop_first();
                    } else {
                        self.route.lanes.pop_last();
                    }
                }
                if !self.route.lanes_shown || self.route.lane_index != Some(i) {
                    return;
                }
            }
            0x4E0B => {
                if let Some(z) = DeviceTimeUpdate::decode(frame).ok().and_then(|m| m.time_zone_offset_minutes) {
                    self.tz_min = i32::from(z);
                    self.phone_tz_known = true;
                    log!("hud: phone time zone UTC{:+} min (for the ETA)", self.tz_min);
                }
                return;
            }
            _ => return,
        }
        self.render(Refresh::No);
    }

    fn guidance(&mut self, m: RouteGuidanceUpdate) {
        if matches!(m.state, Some(s) if s != 2) {
            self.arrived_latched = false;
        }
        let next_state = m.state.or(self.route.state);
        if self.arrived_latched && matches!(next_state, None | Some(2)) {
            // Once ARRIVED_HOLD (10 s) has finished and blanked the cluster, ignore repeated 1 Hz
            // `state == Some(2)` arrival keepalives from iOS until a new active route begins.
            self.last_rx = Some(Instant::now());
            return;
        }
        let was_guiding = self.route.state == Some(1);
        let r = &mut self.route;
        if m.state == Some(0) {
            *r = Route::default();
            self.eta_updated_at = None;
            if was_guiding {
                self.explicitly_canceled = true;
            }
        } else if m.state == Some(3) && r.state != Some(3) {
            // Fresh route calculation (`state == 3`): clear stale maneuvers/lanes from any prior
            // route. Do NOT wipe `current` or `dist_to_maneuver` on transient `state == 5`
            // (rerouting): `frames()` already renders `0x0A` while `state == 5`, and delta-encoded
            // `0x5201` updates returning to `state == 1` on the same route omit unchanged
            // `current_maneuver_list` / `distance_to_maneuver` TLVs.
            r.maneuvers.clear();
            r.lanes.clear();
            r.current.clear();
            r.last_valid_primary = None;
            r.dist_to_maneuver = None;
            r.near = false;
        }
        let prev_primary = r.primary_and_list_base(r.state == Some(2)).0;
        let before = (
            r.state,
            r.current.clone(),
            r.lanes_shown,
            r.lane_index,
            r.dist_to_maneuver.is_some(),
        );
        r.state = m.state.or(r.state);
        if let Some(src) = m.source_name {
            r.source = Some(src);
        }
        if let Some(list) = m.current_maneuver_list.as_deref() {
            let parsed: Vec<u16> = list.chunks_exact(2).map(|b| u16::from_be_bytes([b[0], b[1]])).collect();
            if !parsed.is_empty() || !matches!(r.state, Some(1) | Some(6)) {
                r.current = parsed;
            }
        }
        r.dist_to_maneuver = m.distance_to_maneuver.or(r.dist_to_maneuver);
        if m.distance_to_maneuver_units.is_some() || m.distance_to_maneuver_display.is_some() {
            r.dist_to_maneuver_units = PhoneUnit::from_iap2(
                m.distance_to_maneuver_units,
                m.distance_to_maneuver_display.as_deref(),
                r.dist_to_maneuver,
            )
            .or(r.dist_to_maneuver_units);
        }
        let next_primary = r.primary_and_list_base(r.state == Some(2)).0;
        if next_primary.is_some() {
            r.last_valid_primary = next_primary;
        }
        if prev_primary != next_primary {
            r.near = false;
        }
        if let Some(d) = r.dist_to_maneuver {
            r.near = if r.near { d <= NEAR_EXIT_M } else { d <= NEAR_M };
        } else {
            r.near = false;
        }
        r.dist_remaining = m.distance_remaining.or(r.dist_remaining);
        if m.distance_remaining_units.is_some() || m.distance_remaining_display.is_some() {
            r.dist_remaining_units = PhoneUnit::from_iap2(
                m.distance_remaining_units,
                m.distance_remaining_display.as_deref(),
                r.dist_remaining,
            )
            .or(r.dist_remaining_units);
        }
        if let Some(tr) = m.time_remaining {
            r.time_remaining = Some(tr);
            self.eta_updated_at = Some(Instant::now());
        }
        r.road = m.current_road_name.or(r.road.take());
        r.dest = m.destination_name.or(r.dest.take());
        r.lane_index = m.lane_guidance_index.or(r.lane_index);
        r.lanes_shown = m.lane_guidance_shown.unwrap_or(r.lanes_shown);
        if before
            != (
                r.state,
                r.current.clone(),
                r.lanes_shown,
                r.lane_index,
                r.dist_to_maneuver.is_some(),
            )
        {
            log!("hud: guidance state {:?} maneuver state {:?} current {:?} to it {:?} m ({:?}), remaining {:?} m ({:?}) / {:?} s, \
                  eta {:?}, road {:?}, destination {:?}, lanes #{:?} shown {}", r.state, m.maneuver_state, r.current,
                 r.dist_to_maneuver, r.dist_to_maneuver_units, r.dist_remaining, r.dist_remaining_units, r.time_remaining,
                 m.eta, r.road, r.dest, r.lane_index, r.lanes_shown);
        }
        self.last_rx = Some(Instant::now());
        match r.state {
            Some(1) => {
                self.explicitly_canceled = false;
                self.arrived_at = None;
            }
            Some(2) => {
                if was_guiding {
                    self.explicitly_canceled = true;
                }
                self.arrived_at.get_or_insert_with(Instant::now);
            }
            _ => self.arrived_at = None,
        }
    }

    fn refresh_onboard_tbt(&mut self) -> bool {
        if self.onboard_tbt_checked.is_some_and(|t| t.elapsed() < Duration::from_millis(500)) {
            return self.onboard_tbt;
        }
        self.onboard_tbt_checked = Some(Instant::now());
        let on = self.onboard_tbt_paths.iter().any(|p| !p.is_empty() && std::path::Path::new(p).exists());
        if on != self.onboard_tbt {
            self.onboard_tbt = on;
            if on {
                log!("hud: TBT source -> onboard nav (suppressing phone cluster/HUD output; releasing {})",
                     if self.own.is_empty() { "hud_own" } else { self.own.as_str() });
                self.owned_at = None;
                if !self.own.is_empty() {
                    let _ = std::fs::remove_file(&self.own);
                }
                // Drop active/sent cache without emitting idle-blank UART frames so onboard
                // AppNavi's active cluster arrows are never overwritten; switching back to phone
                // TBT later will re-emit a complete frame set cleanly.
                self.active = false;
                self.idle_pending = None;
                self.sent = Frames::default();
                self.last_note.clear();
            } else {
                log!("hud: TBT source -> phone (resuming CarPlay/AA cluster/HUD output)");
            }
        }
        self.onboard_tbt
    }

    /// Every 200 ms: re-send 0x4CC/0x4E8 (the head unit's own idle frames must not win), the other
    /// CAN frames once a second, and end a route the phone stopped talking about.
    pub fn tick(&mut self) {
        self.tick_with_session(false);
    }

    /// Like `tick()`, but when `carplay_session_alive` is true and CarPlay guidance is active
    /// (`state == 1`), keep the active route on screen across long silent highway stretches;
    /// CarPlay clears immediately on `state != 1` or tunnel/session disconnect.
    pub fn tick_with_session(&mut self, carplay_session_alive: bool) {
        self.cp_session_alive = carplay_session_alive;
        self.redetect_profile();
        let was_onboard = self.onboard_tbt;
        let onboard = self.refresh_onboard_tbt();
        if let (Some(lanes), false) = (self.idle_pending, self.active) {
            self.send_idle(lanes);
        }
        let stale_limit = if self.aa_guiding { AA_STALE } else { STALE };
        let keep_cp_alive =
            carplay_session_alive && self.active && !self.aa_guiding && self.route.state == Some(1);
        if !keep_cp_alive && self.last_rx.is_some_and(|t| t.elapsed() > stale_limit) {
            if self.aa_guiding {
                self.end("no guidance from the phone");
            } else if self.active {
                self.blank_display("no guidance from the phone");
            }
            return;
        }
        if onboard {
            return;
        }
        if !self.active {
            let fresh = self.last_rx.is_some_and(|t| t.elapsed() <= stale_limit);
            if was_onboard && fresh && self.frames().is_some() {
                self.render(Refresh::All);
            }
            return;
        }
        if self.arrived_at.is_some_and(|t| t.elapsed() > ARRIVED_HOLD) {
            self.end("arrived");
            self.arrived_latched = true;
            self.explicitly_canceled = true;
        } else if self.last_refresh.elapsed() >= REFRESH {
            self.refresh_car_tz();
            self.render(Refresh::All);
        } else if self.last_fast.elapsed() >= REFRESH_FAST {
            self.render(Refresh::Fast);
        }
    }

    fn refresh_car_tz(&mut self) {
        if self.phone_tz_known || self.car_tz_file.is_empty() {
            return;
        }
        let interval = if self.car_tz_min.is_some() {
            Duration::from_secs(30)
        } else {
            Duration::from_secs(2)
        };
        if self.car_tz_checked.is_some_and(|t| t.elapsed() < interval) {
            return;
        }
        self.car_tz_checked = Some(Instant::now());
        if let Ok(raw) = std::fs::read_to_string(&self.car_tz_file) {
            if let Ok(v) = raw.trim().parse::<i32>() {
                if (-720..=840).contains(&v) && self.car_tz_min != Some(v) {
                    self.car_tz_min = Some(v);
                    log!("hud: car clock time zone UTC{:+} min (from {})", v, self.car_tz_file);
                }
            }
        }
    }

    fn refresh_car_rhd(&mut self) {
        if self.car_rhd_override.is_some() || self.car_rhd_paths.is_empty() {
            return;
        }
        let interval = if self.car_rhd_cached.is_some() {
            Duration::from_secs(30)
        } else {
            Duration::from_secs(2)
        };
        if self.car_rhd_checked.is_some_and(|t| t.elapsed() < interval) {
            return;
        }
        self.car_rhd_checked = Some(Instant::now());
        let mut found = None;
        for path in &self.car_rhd_paths {
            if path.is_empty() {
                continue;
            }
            if let Ok(raw) = std::fs::read_to_string(path) {
                if let Some(b) = parse_rhd_flag(&raw) {
                    found = Some(b);
                    break;
                }
            }
        }
        if found != self.car_rhd_cached {
            self.car_rhd_cached = found;
            if let Some(b) = found {
                log!("hud: car RHD fallback -> {}", if b { "LHT/RHD" } else { "RHT/LHD" });
            }
        }
    }

    #[cfg(test)]
    pub fn set_car_rhd(&mut self, rhd: Option<bool>) {
        self.car_rhd_override = rhd;
    }

    fn effective_left_hand(&self) -> bool {
        self.route
            .route_left_hand()
            .or(self.session_left_hand)
            .or(self.car_rhd_override)
            .or(self.car_rhd_cached)
            .unwrap_or(false)
    }

    /// Parse one datagram from `aawireless.c` (`NavigationStatusEndpoint::routeMessage` + vtable hooks):
    ///   `S\t<status>`
    ///   `N6\t<hex>`  (`0x8006` `NavigationNotification`: steps, lanes, destinations)
    ///   `N7\t<hex>`  (`0x8007` `NavigationNextTurnDistanceEvent`: step & destination distances, ETA, road)
    ///   `T\t<turn_side>\t<event>\t<turn_angle>\t<turn_number>\t<road>` (legacy PDK < 1.6 fallback)
    ///   `D\t<dist_m>\t<time_s>\t<disp_e3>\t<unit>` (legacy PDK < 1.6 fallback)
    pub fn on_aa_nav_packet(&mut self, pkt: &str) {
        self.refresh_car_rhd();
        if !self.aa_guiding {
            self.route.cp_stop = None;
        }
        for raw in pkt.lines() {
            let line = raw.trim_end_matches('\r');
            if line.is_empty() {
                continue;
            }
            if let Some(hex_s) = line.strip_prefix("N6\t") {
                if let Some(bytes) = decode_hex_payload(hex_s.trim()) {
                    self.on_aa_notification(&bytes);
                }
                continue;
            }
            if let Some(hex_s) = line.strip_prefix("N7\t") {
                if let Some(bytes) = decode_hex_payload(hex_s.trim()) {
                    self.on_aa_distance_event(&bytes);
                }
                continue;
            }
            let mut parts = line.splitn(6, '\t');
            match parts.next() {
                Some("S") => {
                    if let Some(st) = parts.next().and_then(|v| v.parse::<i32>().ok()) {
                        self.on_aa_status(st);
                    }
                }
                Some("T") => {
                    if self.aa_rich_nav {
                        continue;
                    }
                    let (Some(side), Some(ev), Some(ang), Some(num)) = (
                        parts.next().and_then(|v| v.parse::<i32>().ok()),
                        parts.next().and_then(|v| v.parse::<i32>().ok()),
                        parts.next().and_then(|v| v.parse::<i32>().ok()),
                        parts.next().and_then(|v| v.parse::<i32>().ok()),
                    ) else {
                        continue;
                    };
                    let road = parts.next().unwrap_or("").trim();
                    self.on_aa_turn(side, ev, ang, num, road);
                }
                Some("D") => {
                    if self.aa_rich_nav {
                        continue;
                    }
                    let (Some(dm), Some(ts), Some(e3), Some(u)) = (
                        parts.next().and_then(|v| v.parse::<i32>().ok()),
                        parts.next().and_then(|v| v.parse::<i32>().ok()),
                        parts.next().and_then(|v| v.parse::<i32>().ok()),
                        parts.next().and_then(|v| v.parse::<i32>().ok()),
                    ) else {
                        continue;
                    };
                    self.on_aa_distance(dm, ts, disp_or_zero(e3), u);
                }
                _ => {}
            }
        }
    }

    pub fn on_aa_status(&mut self, status: i32) {
        self.redetect_profile();
        self.refresh_car_tz();
        match status {
            1 => {
                self.arrived_latched = false;
                self.explicitly_canceled = false;
                if !self.aa_guiding {
                    self.route = Route::default();
                    self.aa_guiding = true;
                    self.aa_rich_nav = false;
                }
                self.route.state = Some(1);
                self.last_rx = Some(Instant::now());
                self.render(Refresh::No);
            }
            3 => {
                self.arrived_latched = false;
                self.explicitly_canceled = false;
                if !self.aa_guiding {
                    self.route = Route::default();
                    self.aa_guiding = true;
                    self.aa_rich_nav = false;
                }
                self.route.state = Some(5);
                self.last_rx = Some(Instant::now());
                self.render(Refresh::No);
            }
            _ => {
                let was_guiding = self.aa_guiding;
                self.aa_guiding = false;
                self.aa_rich_nav = false;
                self.end("Android Auto ended guidance");
                if was_guiding {
                    self.explicitly_canceled = true;
                }
            }
        }
    }

    /// Handle GAL `0x8006` (`NavigationNotification`): multi-step maneuvers, lane guidance, and
    /// destination address(es) for the Gen3/2D "Target Information" / "Zielinformationen" page (#45).
    pub fn on_aa_notification(&mut self, proto: &[u8]) {
        let Some(notif) = parse_aa_nav_notification(proto) else {
            return;
        };
        self.redetect_profile();
        self.refresh_car_tz();
        if !self.aa_guiding {
            self.route = Route::default();
            self.aa_guiding = true;
        }

        if let Some(dest) = notif.destinations.last().filter(|s| !s.is_empty()) {
            self.route.dest = Some(dest.clone());
        }
        let next_stop = notif.destinations.first().filter(|s| !s.is_empty()).cloned();
        if next_stop != self.route.aa_next_stop
            || (notif.charging_station.is_some() != self.route.aa_charging_station.is_some())
        {
            self.route.aa_next_stop_s = None;
            self.route.aa_next_stop_m = None;
        }
        self.route.aa_next_stop = next_stop;
        if let Some(cs) = notif.charging_station {
            if self.route.aa_charging_station != Some(cs) {
                self.route.aa_charging_station = Some(cs);
                log!(
                    "hud(aa): next stop is EV charging station (max_power_kw={:?})",
                    cs.max_power_kw
                );
            }
        } else {
            self.route.aa_charging_station = None;
        }

        let prev_m0 = self.route.maneuvers.get(&0).cloned();
        let prev_dest = self.route.dest.clone();
        if !notif.steps.is_empty() {
            self.route.maneuvers.clear();
            let mut step_indices = Vec::new();
            for (idx, step) in notif.steps.iter().take(4).enumerate() {
                let (mtype, driving_side, exit_angle) = map_aa_rich_maneuver(
                    step.maneuver_type,
                    step.roundabout_exit_number,
                    step.roundabout_turn_angle,
                );
                let road_opt = step
                    .road_name
                    .as_ref()
                    .filter(|s| !s.is_empty())
                    .cloned()
                    .or_else(|| step.instruction.as_ref().filter(|s| !s.is_empty()).cloned());
                let i16_idx = idx as u16;
                self.route.maneuvers.insert(
                    i16_idx,
                    RouteGuidanceManeuverUpdate {
                        display_component_id: Some(0),
                        index: Some(i16_idx),
                        description: None,
                        maneuver_type: Some(mtype),
                        after_maneuver_road_name: road_opt,
                        distance_between: None,
                        distance_between_display: None,
                        distance_between_units: None,
                        driving_side,
                        junction_type: exit_angle.map(|_| 1),
                        junction_element_angles: Vec::new(),
                        exit_angle,
                        linked_lane_guidance: if idx == 0 && !step.lanes.is_empty() {
                            Some(0)
                        } else {
                            None
                        },
                        exit_info: None,
                    },
                );
                if idx == 0 {
                    step_indices.push(0);
                }
            }
            self.route.current = step_indices;
            self.route.last_valid_primary = Some(0);
        }
        if !self.route.maneuvers.is_empty() {
            self.aa_rich_nav = true;
            if let Some(lht) = self.route.route_left_hand() {
                self.session_left_hand = Some(lht);
            }
        }

        // Lane guidance from steps[0].lanes -> Gen3 0x680 / 0x681 F1 lane arrows
        if let Some(first_step) = notif.steps.first().filter(|s| !s.lanes.is_empty()) {
            let lanes: Vec<LaneInformation> = first_step
                .lanes
                .iter()
                .take(16)
                .enumerate()
                .map(|(li, dirs)| {
                    let mut angles = Vec::new();
                    let mut highlight = None;
                    let mut any_rec = false;
                    for &(shape, rec) in dirs {
                        if let Some(a) = aa_lane_shape_angle(shape) {
                            if !angles.contains(&a) {
                                angles.push(a);
                            }
                            if rec {
                                any_rec = true;
                                if highlight.is_none() {
                                    highlight = Some(a);
                                }
                            }
                        }
                    }
                    if angles.is_empty() {
                        angles.push(0);
                    }
                    LaneInformation {
                        index: Some(li as u16),
                        status: Some(if any_rec { 2 } else { 0 }),
                        angles,
                        highlight_angle: highlight,
                    }
                })
                .collect();
            self.route.lanes.clear();
            self.route.lanes.insert(
                0,
                LaneGuidanceInformation {
                    display_component_id: Some(0),
                    index: Some(0),
                    lanes,
                    description: None,
                },
            );
            self.route.lane_index = Some(0);
            self.route.lanes_shown = true;
        } else {
            self.route.lanes.clear();
            self.route.lane_index = None;
            self.route.lanes_shown = false;
        }

        let cur_m0 = self.route.maneuvers.get(&0);
        let changed = match (prev_m0.as_ref(), cur_m0) {
            (Some(p), Some(c)) => {
                p.maneuver_type != c.maneuver_type
                    || p.driving_side != c.driving_side
                    || p.exit_angle != c.exit_angle
                    || p.after_maneuver_road_name != c.after_maneuver_road_name
            }
            (None, Some(_)) => true,
            _ => false,
        };
        if changed {
            self.route.near = self.route.dist_to_maneuver.is_some_and(|d| d <= NEAR_M);
            if let Some(c) = cur_m0 {
                log!(
                    "hud(aa): rich steps={} lanes={} -> mtype={:?} lht={:?} exit_angle={:?} road={:?} dest={:?}",
                    notif.steps.len(),
                    usize::from(self.route.lanes_shown),
                    c.maneuver_type,
                    c.driving_side,
                    c.exit_angle,
                    c.after_maneuver_road_name,
                    prev_dest,
                );
            }
        }

        let is_dest = cur_m0.and_then(|m| m.maneuver_type).is_some_and(|t| t == 12);
        if is_dest && self.route.dist_to_maneuver == Some(0) {
            if self.arrived_latched {
                self.last_rx = Some(Instant::now());
                return;
            }
            self.route.state = Some(2);
            self.explicitly_canceled = true;
            self.arrived_at.get_or_insert_with(Instant::now);
        } else if !matches!(self.route.state, Some(5)) {
            self.arrived_latched = false;
            self.explicitly_canceled = false;
            self.route.state = Some(1);
            self.arrived_at = None;
        }
        self.last_rx = Some(Instant::now());
        self.render(Refresh::No);
    }

    /// Handle GAL `0x8007` (`NavigationNextTurnDistanceEvent` / `NavigationCurrentPosition`):
    /// step distance + destination remaining distance, ETA text, and remaining travel seconds (#45).
    pub fn on_aa_distance_event(&mut self, proto: &[u8]) {
        let Some(ev) = parse_aa_nav_distance_event(proto) else {
            return;
        };
        self.redetect_profile();
        self.refresh_car_tz();
        if !self.aa_guiding {
            self.route = Route::default();
            self.aa_guiding = true;
        }
        if !self.route.maneuvers.is_empty() {
            self.aa_rich_nav = true;
            if let Some(lht) = self.route.route_left_hand() {
                self.session_left_hand = Some(lht);
            }
        }

        if let Some(road) = ev.current_road.filter(|s| !s.is_empty()) {
            self.route.road = Some(road);
        }

        if let Some(sd) = &ev.step_distance {
            if let Some(d_m) = aa_turn_distance_to_meters(&sd.distance) {
                self.route.dist_to_maneuver = Some(d_m);
                self.route.near = if self.route.near {
                    d_m <= NEAR_EXIT_M
                } else {
                    d_m <= NEAR_M
                };
            }
            if let Some(u) = sd.distance.unit.and_then(PhoneUnit::from_aa) {
                self.route.dist_to_maneuver_units = Some(u);
            }
        }

        let mut got_eta = false;
        if let Some(first) = ev.destination_distances.first() {
            if let Some(s) = first.time_to_arrival_seconds {
                if let Ok(u) = u64::try_from(s) {
                    self.route.aa_next_stop_s = Some(u);
                    got_eta = true;
                }
            }
            if let Some(m) = aa_turn_distance_to_meters(&first.distance) {
                self.route.aa_next_stop_m = Some(u64::from(m));
            }
        }
        if let Some(dd) = ev.destination_distances.last() {
            if let Some(rem_m) = aa_turn_distance_to_meters(&dd.distance) {
                self.route.dist_remaining = Some(rem_m);
            }
            if let Some(u) = dd.distance.unit.and_then(PhoneUnit::from_aa) {
                self.route.dist_remaining_units = Some(u);
            }
            if let Some(eta_s) = dd.eta_text.as_deref().and_then(parse_eta_hhmm) {
                self.route.eta_hhmm = Some(eta_s);
            }
            if let Some(secs) = dd.time_to_arrival_seconds.filter(|&s| s >= 0) {
                self.route.time_remaining = Some(secs as u64);
                got_eta = true;
                if dd.eta_text.as_deref().and_then(parse_eta_hhmm).is_none() {
                    self.route.eta_hhmm = None;
                }
            }
        } else if self.route.dist_remaining.is_none()
            && self.route.maneuvers.len() == 1
            && self
                .route
                .maneuvers
                .get(&0)
                .and_then(|m| m.maneuver_type)
                .is_some_and(|t| t == 12)
        {
            // Single-step final approach fallback when an app omits destination_distances.
            self.route.dist_remaining = self.route.dist_to_maneuver;
            self.route.dist_remaining_units = self.route.dist_to_maneuver_units;
            if let Some(secs) = ev
                .step_distance
                .as_ref()
                .and_then(|s| s.time_to_step_seconds)
                .filter(|&s| s >= 0)
            {
                self.route.time_remaining = Some(secs as u64);
                got_eta = true;
            }
        }
        if got_eta {
            self.eta_updated_at = Some(Instant::now());
        }

        let is_dest = self
            .route
            .maneuvers
            .get(&0)
            .and_then(|m| m.maneuver_type)
            .is_some_and(|t| t == 12);
        let d_m = self.route.dist_to_maneuver.unwrap_or(0);
        if is_dest && self.route.dist_to_maneuver == Some(0) {
            if self.arrived_latched {
                self.last_rx = Some(Instant::now());
                return;
            }
            self.route.state = Some(2);
            self.explicitly_canceled = true;
            self.arrived_at.get_or_insert_with(Instant::now);
        } else if d_m > 0 {
            self.arrived_latched = false;
            self.explicitly_canceled = false;
            self.arrived_at = None; // 0 m was the turn before, or the phone moved on: not there yet
            if self.route.state.is_none() || matches!(self.route.state, Some(0) | Some(2) | Some(5)) {
                self.route.state = Some(1);
            }
        } else if self.route.state.is_none() || self.route.state == Some(0) {
            self.route.state = Some(1);
        }
        self.last_rx = Some(Instant::now());
        self.render(Refresh::No);
    }

    pub fn on_aa_turn(&mut self, turn_side: i32, event: i32, turn_angle: i32, turn_number: i32, road: &str) {
        self.redetect_profile();
        if !self.aa_guiding {
            self.route = Route::default();
            self.aa_guiding = true;
        }
        // NavigationNextTurnEvent::TurnSide: 1 = LEFT, 2 = RIGHT, 3 = UNSPECIFIED
        // NavigationNextTurnEvent::NextTurnEnum:
        //   0 UNKNOWN, 1 DEPART, 2 NAME_CHANGE, 3 SLIGHT_TURN, 4 TURN, 5 SHARP_TURN, 6 U_TURN,
        //   7 ON_RAMP, 8 OFF_RAMP, 9 FORK, 10 MERGE, 11 ROUNDABOUT_ENTER, 12 ROUNDABOUT_EXIT,
        //   13 ROUNDABOUT_ENTER_AND_EXIT, 14 STRAIGHT, 16 FERRY_BOAT, 17 FERRY_TRAIN, 19 DESTINATION
        let (mtype, driving_side, exit_angle): (u8, Option<u8>, Option<i16>) = match event {
            3 => match turn_side {
                1 => (49, None, None),
                2 => (50, None, None),
                _ => (0, None, None),
            },
            4 => match turn_side {
                1 => (1, None, None),
                2 => (2, None, None),
                _ => (0, None, None),
            },
            5 => match turn_side {
                1 => (47, None, None),
                2 => (48, None, None),
                _ => (0, None, None),
            },
            6 => (4, Some(u8::from(turn_side == 2)), None),
            7 | 10 => match turn_side {
                1 => (49, None, None),
                2 => (50, None, None),
                _ => (0, None, None),
            },
            8 => match turn_side {
                1 => (22, None, None),
                2 => (23, None, None),
                _ => (8, None, None),
            },
            9 => match turn_side {
                1 => (13, None, None),
                2 => (14, None, None),
                _ => (0, None, None),
            },
            11 => (6, Some(u8::from(turn_side == 1)), Some(0)),
            12 | 13 => {
                let lht = turn_side == 1;
                let mt = if (1..=19).contains(&turn_number) {
                    27 + turn_number as u8
                } else {
                    6
                };
                let ang = if (0..=360).contains(&turn_angle) {
                    let rel = if lht { turn_angle - 180 } else { 180 - turn_angle };
                    Some(rel.clamp(-180, 180) as i16)
                } else {
                    Some(0)
                };
                (mt, Some(u8::from(lht)), ang)
            }
            19 => (12, None, None),
            _ => (0, None, None),
        };

        let road_opt = (!road.is_empty()).then(|| road.to_string());
        let prev = self.route.maneuvers.get(&0);
        let changed = prev.is_none_or(|p| {
            p.maneuver_type != Some(mtype)
                || p.driving_side != driving_side
                || p.exit_angle != exit_angle
                || p.after_maneuver_road_name != road_opt
        });

        self.route.maneuvers.clear();
        self.route.maneuvers.insert(
            0,
            RouteGuidanceManeuverUpdate {
                display_component_id: Some(0),
                index: Some(0),
                description: None,
                maneuver_type: Some(mtype),
                after_maneuver_road_name: road_opt,
                distance_between: None,
                distance_between_display: None,
                distance_between_units: None,
                driving_side,
                junction_type: exit_angle.map(|_| 1),
                junction_element_angles: Vec::new(),
                exit_angle,
                linked_lane_guidance: None,
                exit_info: None,
            },
        );
        self.route.current = vec![0];
        if let Some(lht) = self.route.route_left_hand() {
            self.session_left_hand = Some(lht);
        }
        if changed {
            self.route.near = self.route.dist_to_maneuver.is_some_and(|d| d <= NEAR_M);
            log!(
                "hud(aa): turn event={event} side={turn_side} angle={turn_angle} num={turn_number} -> mtype={mtype} lht={driving_side:?} exit_angle={exit_angle:?} road={road:?}"
            );
        }
        if event == 19 && self.route.dist_to_maneuver == Some(0) {
            if self.arrived_latched {
                self.last_rx = Some(Instant::now());
                return;
            }
            self.route.state = Some(2);
            self.arrived_at.get_or_insert_with(Instant::now);
        } else {
            self.arrived_latched = false;
            self.route.state = Some(1);
            self.arrived_at = None;
        }
        self.last_rx = Some(Instant::now());
        if self.route.dist_to_maneuver.is_some() {
            self.render(Refresh::No);
        }
    }

    pub fn on_aa_distance(&mut self, dist_m: i32, _time_s: i32, disp_e3: i32, unit: i32) {
        self.redetect_profile();
        if !self.aa_guiding {
            self.route = Route::default();
            self.aa_guiding = true;
        }
        let d_m: u32 = if dist_m >= 0 {
            dist_m as u32
        } else if disp_e3 > 0 {
            match unit {
                1 => (disp_e3 as u32) / 1000,
                2 | 3 => disp_e3 as u32,
                4 | 5 => ((disp_e3 as f64) * (M_PER_MILE / 1000.0)).round() as u32,
                6 => ((disp_e3 as f64) * 0.0003048).round() as u32,
                7 => ((disp_e3 as f64) * (M_PER_YARD / 1000.0)).round() as u32,
                _ => 0,
            }
        } else {
            0
        };

        self.route.dist_to_maneuver = Some(d_m);
        self.route.dist_to_maneuver_units = PhoneUnit::from_aa(unit);
        self.route.near = if self.route.near { d_m <= NEAR_EXIT_M } else { d_m <= NEAR_M };

        let is_dest = self
            .route
            .maneuvers
            .get(&0)
            .and_then(|m| m.maneuver_type)
            .is_some_and(|t| t == 12);
        if is_dest && d_m == 0 {
            if self.arrived_latched {
                self.last_rx = Some(Instant::now());
                return;
            }
            self.route.state = Some(2);
            self.explicitly_canceled = true;
            self.arrived_at.get_or_insert_with(Instant::now);
        } else if d_m > 0 {
            self.arrived_latched = false;
            self.explicitly_canceled = false;
            self.arrived_at = None; // 0 m was the turn before, or the phone moved on: not there yet
            if self.route.state.is_none() || matches!(self.route.state, Some(0) | Some(2)) {
                self.route.state = Some(1);
            }
        } else if self.route.state.is_none() || self.route.state == Some(0) {
            self.explicitly_canceled = false;
            self.route.state = Some(1);
        }
        self.last_rx = Some(Instant::now());
        self.render(Refresh::No);
    }

    fn is_guiding_at(&self, now: Instant) -> bool {
        if self.aa_guiding {
            !matches!(self.route.state, Some(0) | Some(2))
                && self
                    .last_rx
                    .is_some_and(|t| now.saturating_duration_since(t) <= AA_STALE)
        } else {
            self.route.state == Some(1)
                && self.last_rx.is_some_and(|t| {
                    self.cp_session_alive || now.saturating_duration_since(t) <= STALE
                })
        }
    }

    /// Whether the phone currently has an active (non-stopped, non-arrived, fresh) route.
    pub fn is_guiding(&self) -> bool {
        self.is_guiding_at(Instant::now())
    }

    /// True when the phone explicitly canceled or finished an active route while connected
    /// (CarPlay `0x5201` `state=0/2`, AA `0x8003` `UNAVAILABLE/ENDED`, or arrival). False after
    /// a session/link disconnect (`end()`), so `precond` can hold its reconnect grace window.
    pub fn explicitly_canceled(&self) -> bool {
        self.explicitly_canceled
    }

    fn eta_elapsed(&self, now: Instant) -> Duration {
        self.eta_updated_at
            .or(self.last_rx)
            .map(|t| now.saturating_duration_since(t))
            .unwrap_or_default()
    }

    fn eta_elapsed_secs(&self, now: Instant) -> u64 {
        self.eta_elapsed(now).as_secs()
    }

    /// The next stop of the active route (Android Auto Google Maps or CarPlay Apple Maps EV Routing),
    /// when it is a DC charging station eligible for automatic battery preconditioning (#140).
    pub fn next_charger(&self) -> Option<crate::precond::Charger> {
        self.next_charger_at(Instant::now())
    }

    fn next_charger_at(&self, now: Instant) -> Option<crate::precond::Charger> {
        if !self.is_guiding_at(now) {
            return None;
        }
        let elapsed = self.eta_elapsed_secs(now);
        if self.aa_guiding {
            return Some(crate::precond::Charger {
                kw: self.route.aa_charging_station?.max_power_kw?,
                secs: self.route.aa_next_stop_s.map(|s| s.saturating_sub(elapsed)),
            });
        }
        let stop = self.route.cp_stop?;
        if stop.stop_type < 2 || !stop.is_dc {
            return None;
        }
        let kw = if stop.max_power_w > 0 {
            (stop.max_power_w / 1000).min(i32::MAX as u32) as i32
        } else {
            50
        };
        Some(crate::precond::Charger {
            kw,
            secs: self.route.time_remaining.map(|s| s.saturating_sub(elapsed)),
        })
    }

    /// Active leg remaining driving time & distance for split-screen ETA & preconditioning
    /// recommendation (`/run/iap2bt/nav-eta`, ioniqApp#59). Gated only by `is_guiding()` so it
    /// works identically whether cluster TBT is handled by addioCable or onboard navigation.
    pub fn active_leg_eta(&self) -> Option<NavEta> {
        self.active_leg_eta_at(Instant::now())
    }

    fn active_leg_eta_at(&self, now: Instant) -> Option<NavEta> {
        if !self.is_guiding_at(now) {
            return None;
        }
        let raw_eta_secs = if self.aa_guiding {
            self.route.aa_next_stop_s.or(self.route.time_remaining)?
        } else {
            self.route.time_remaining?
        };
        let eta_secs = raw_eta_secs.saturating_sub(self.eta_elapsed_secs(now));
        let dist_m = if self.aa_guiding {
            self.route
                .aa_next_stop_m
                .or_else(|| self.route.dist_remaining.map(u64::from))
                .unwrap_or(0)
        } else {
            self.route.dist_remaining.map(u64::from).unwrap_or(0)
        };
        let (is_charger, charger_kw) = match self.next_charger_at(now) {
            Some(chg) => (true, chg.kw.max(0)),
            None => (false, 0),
        };
        Some(NavEta {
            eta_secs,
            dist_m,
            is_charger,
            charger_kw,
        })
    }

    /// Blank the cluster/HUD and release `own` while preserving `self.route` (e.g. stale timeout
    /// or transient paused state so delta-encoded 0x5201 resumption keeps the maneuver table).
    pub fn blank_display(&mut self, why: &str) {
        if !self.active || self.profile == Profile::Unknown {
            self.active = false;
            return;
        }
        self.active = false;
        log!("hud: guidance blanked ({why}) - cluster/HUD back to no guidance");
        self.disown();
        let lanes = self.sent.lanes.is_some();
        self.sent = Frames::default();
        self.last_note.clear();
        self.send_idle(lanes);
    }

    /// The idle batch. A full queue keeps it pending for `tick`: the cluster must not go on showing the last arrow.
    fn send_idle(&mut self, lanes: bool) {
        let out = self.idle_frames(lanes);
        self.idle_pending = (!self.send(out)).then_some(lanes);
    }

    /// The built-in nav's "no guidance" frames (`lanes`: the lane display too).
    fn idle_frames(&self, lanes: bool) -> Vec<Out> {
        match self.profile {
            Profile::Unknown => Vec::new(),
            Profile::Gen3 => {
                let mut v: Vec<Out> = [
                    (0x4CC, [0x03, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xF0]),
                    (0x4E8, [0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00]),
                    (0x640, [0xFF, 0xFF, 0xFF, 0x00, 0xFF, 0xFF, 0xFF, 0x00]),
                    (0x63E, [0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00, 0x00]),
                    (0x641, [0xFF, 0xFF, 0xFF, 0x00, 0x00, 0xFF, 0xFF, 0xFF]),
                    (0x4CC, [0x08, 0, 0, 0, 0, 0, 0, 0]),
                ]
                .iter()
                .map(|(id, d)| can(*id, d))
                .collect();
                if lanes {
                    let mut z = vec![0u8; 81];
                    z[0] = BLANK_LANES[0];
                    v.extend(lanes_tp(&z));
                }
                v.push(tp(0x6E7, &BLANK_STREET));
                v.push(tp(0x6E7, &BLANK_LIST));
                v.push(tp(0x6E7, &BLANK_DEST));
                v
            }
            Profile::Classic2D => {
                // Inster / 2D classic idle frames (never touch 0x4E8: that is radio text TP on 2D)
                let mut v: Vec<Out> = [
                    (0x115, [0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xF0]),
                    (0x123, [0xFF, 0xFF, 0xFF, 0xC0, 0xFF, 0xFF, 0xFF, 0x00]),
                    (0x1E7, [0xFF, 0xFF, 0xFF, 0x00, 0xFF, 0xFF, 0xFF, 0x00]),
                    (0x507, LIST_EMPTY),
                    (0x3CA, LIST_EMPTY),
                    (0x115, [0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xF0]),
                ]
                .iter()
                .map(|(id, d)| can(*id, d))
                .collect();
                v.push(tp(0x49B, &BLANK_STREET));
                v.push(tp(0x49B, &BLANK_LIST));
                v.push(tp(0x49B, &BLANK_DEST_2D));
                v
            }
        }
    }

    /// The CarPlay/Android Auto session or the phone went away.
    pub fn end(&mut self, why: &str) {
        self.route = Route::default();
        self.session_left_hand = None;
        self.eta_updated_at = None;
        self.explicitly_canceled = false;
        self.arrived_at = None;
        self.arrived_latched = false;
        self.cp_session_alive = false;
        self.aa_guiding = false;
        self.aa_rich_nav = false;
        self.blank_display(why);
    }

    /// What the cluster/HUD should show now; None while there is nothing to guide.
    pub fn frames(&self) -> Option<Frames> {
        if self.profile == Profile::Unknown || self.arrived_latched {
            return None;
        }
        let r = &self.route;
        match r.state {
            Some(1) | Some(2) | Some(3) | Some(5) | Some(6) => {}
            _ => return None,
        }
        let mut f = Frames::default();
        if matches!(r.state, Some(3) | Some(5)) {
            // loading / rerouting: the built-in nav's "calculating" frame
            let mode = if r.state == Some(5) { 0x0A } else { 0x09 };
            match self.profile {
                Profile::Unknown => return None,
                Profile::Gen3 => {
                    f.can.push((0x4CC, [mode, 0xFF, 0xFF, 0x00, 0xFF, 0xFF, 0xFF, 0xF0]));
                    f.can.push(NO_LANES);
                    f.dest = r.dest.as_deref().map(text_destination);
                }
                Profile::Classic2D => {
                    f.can.push((0x115, [mode, 0xFF, 0xFF, 0x00, 0xFF, 0xFF, 0xFF, 0xF0]));
                    f.can.push((0x507, LIST_EMPTY));
                    f.can.push((0x3CA, LIST_EMPTY));
                    f.dest = r.dest.as_deref().map(text_destination_2d);
                }
            }
            return Some(f);
        }
        let arrived = r.state == Some(2);
        let route_lht = self.effective_left_hand();
        let (cur, list_base) = r.primary_and_list_base(arrived);
        let m = cur.and_then(|i| r.maneuvers.get(&i));
        let lk = if arrived {
            Look { code: 0x71, arrow: 0, mode: 0x71 }
        } else if let Some(m) = m {
            look_for_profile_with_side(m, self.profile, route_lht)
        } else {
            // Active guidance (state 1/6) while the phone has not yet emitted a current maneuver
            // index or distance (e.g. Google Maps off-road / GPS lock phase): keep /run/om_hud_own
            // fresh and show the calculating indicator + destination so AppNavi's idle compass
            // does not overwrite the cluster.
            match self.profile {
                Profile::Unknown => return None,
                Profile::Gen3 => {
                    f.can.push((0x4CC, [0x09, 0xFF, 0xFF, 0x00, 0xFF, 0xFF, 0xFF, 0xF0]));
                    f.can.push(NO_LANES);
                    f.dest = r.dest.as_deref().map(text_destination);
                }
                Profile::Classic2D => {
                    f.can.push((0x115, [0x09, 0xFF, 0xFF, 0x00, 0xFF, 0xFF, 0xFF, 0xF0]));
                    f.can.push((0x507, LIST_EMPTY));
                    f.can.push((0x3CA, LIST_EMPTY));
                    f.dest = r.dest.as_deref().map(text_destination_2d);
                }
            }
            return Some(f);
        };
        let dist_known = arrived || r.dist_to_maneuver.is_some();
        let dist = if arrived { 0 } else { r.dist_to_maneuver.unwrap_or(0) };
        let near = arrived || (r.dist_to_maneuver.is_some() && r.near);
        let arrow = if near { lk.arrow } else { 0xFF };
        let (eh, em) = if let Some((h, m)) = r.eta_hhmm {
            (h, m)
        } else if let Some(s) = r.time_remaining {
            let tz = if self.phone_tz_known && !self.aa_guiding {
                self.tz_min
            } else {
                self.car_tz_min.unwrap_or(self.tz_min)
            };
            // As of when the phone said it, so the arrival time stands still while the phone is silent. In
            // milliseconds: two clocks cut to seconds apart would make the minute go back and forth.
            let elapsed = self.eta_elapsed(Instant::now()).as_millis() as u64;
            let rem_ms = s.saturating_mul(1000).saturating_sub(elapsed);
            let t = (self.now_utc_ms)().saturating_add(rem_ms) / 1000;
            let tz_i = i64::from(tz).saturating_mul(60);
            let t = (t.min(i64::MAX as u64) as i64).saturating_add(tz_i).rem_euclid(86400);
            ((t / 3600) as u8, ((t % 3600) / 60) as u8)
        } else {
            (0xFF, 0xFF)
        };
        let rem = r.dist_remaining.unwrap_or(0);
        let street = m.and_then(|m| m.after_maneuver_road_name.clone()).filter(|s| !s.is_empty())
            .or_else(|| r.road.clone()).unwrap_or_default();

        match self.profile {
            Profile::Unknown => return None,
            Profile::Gen3 => {
                // Resolve the unit system once for the whole route. Auto follows the phone's
                // CarPlay iAP2 / Android Auto route-guidance units first, then falls back to the
                // car's live cluster distance-unit setting from CAN 0x226 / 0x0882_2501, else metric.
                let imp = match self.units {
                    Units::Metric => false,
                    Units::Imperial => true,
                    Units::Auto => r
                        .dist_to_maneuver_units
                        .or(r.dist_remaining_units)
                        .map(PhoneUnit::is_imperial)
                        .or_else(crate::ev::cluster_imperial)
                        .unwrap_or(false),
                };
                if !dist_known {
                    f.can.push((0x4CC, [lk.code, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF, 0xF0]));
                } else {
                    let (nb, val, t) = enc(dist, sub_for(dist, imp, r.dist_to_maneuver_units));
                    let v = le(val as u32);
                    f.can.push((0x4CC, if near {
                        [lk.mode, 0, 0, lk.arrow, v[0], v[1], nb, t << 4]
                    } else {
                        [lk.code, 0, 0, 0xFF, v[0], v[1], 0xF0 | nb, t << 4]
                    }));
                }
                // (unit nibble, tenths, LE value) for the 0x63E / 0x641 list entries
                let list_entry = |m_opt: Option<u32>, unit: Option<PhoneUnit>| -> (u8, u8, [u8; 2]) {
                    match m_opt {
                        None => (0x0F, 0x0F, [0xFF, 0xFF]),
                        Some(v) => {
                            let (nb, val, t) = enc(v, sub_for(v, imp, unit));
                            (nb, t, le(val as u32))
                        }
                    }
                };
                let next = |k: u16| list_base.and_then(|c| c.checked_add(k)).and_then(|i| r.maneuvers.get(&i));
                // Google Maps leaves distance_between unset on most maneuvers: send "no distance"
                // (unit F) rather than 0 m.
                let next_gap = |k: u16| (!arrived).then(|| next(k)).flatten().and_then(|n| n.distance_between);
                let (u1, t1, w1) = list_entry(dist_known.then_some(dist), r.dist_to_maneuver_units);
                let (u2, t2, w2) = list_entry(next_gap(1), None);
                let (_, _, w3) = list_entry(next_gap(2), None);
                // byte 1 is <unit 2 << 4 | tenths 2> (IONIQ 6 built-in nav 2026-12-21: 1.6 km then
                // 4.6 km -> `61 16 01 00 04 00 01 00`); the built-in nav sends no 0x641 while guiding.
                f.can.push((0x63E, [(t1 << 4) | u1, (u2 << 4) | t2, w1[0], w1[1], w2[0], w2[1], w3[0], w3[1]]));
                let lanes_to = if self.sent.lanes.is_some() { LANES_EXIT_M } else { LANES_M };
                if r.lanes_shown && !arrived && dist_known && dist < lanes_to {
                    let lanes_lht = m
                        .and_then(|man| man.driving_side)
                        .map(|d| d == 1)
                        .unwrap_or(route_lht);
                    f.lanes = r
                        .lane_index
                        .and_then(|i| r.lanes.get(&i))
                        .map(|g| lanes_msg_for_side(g, lanes_lht));
                }
                // The metres in 0x640 are the distance to the lanes: the cluster keeps drawing the last lanes for
                // as long as they are there. Without lanes, and for a roundabout, the built-in nav sends
                // `ff ff ff 00 ff ff ff <bar>`.
                if !dist_known {
                    f.can.push((0x640, [0xFF, 0xFF, 0xFF, 0x00, 0xFF, 0xFF, 0xFF, 0xFF]));
                } else {
                    let d_q = le(quantize_small(dist).min(990));
                    f.can.push((0x640, if f.lanes.is_none() || is_roundabout_code(lk.code) {
                        [0xFF, 0xFF, 0xFF, 0x00, 0xFF, 0xFF, 0xFF, bar(dist, near)]
                    } else {
                        [d_q[0], d_q[1], 0, 0, 0xFF, 0xFF, 0xFF, bar(dist, near)]
                    }));
                }
                f.can.push((0x4E8, match r.dist_remaining {
                    Some(rem_m) => {
                        let (nb, val, t) = enc(rem_m, sub_for(rem_m, imp, r.dist_remaining_units));
                        let x = le(val as u32);
                        [(t << 4) | nb, eh, em, arrow, x[0], x[1], if imp { 0x50 } else { 0x60 }, 0]
                    }
                    None => [0xFF, 0xFF, 0xFF, arrow, 0xFF, 0xFF, 0xFF, 0x00],
                }));
                f.dest = r.dest.as_deref().filter(|s| !s.is_empty()).map(text_destination);
                f.street = (!street.is_empty()).then(|| text_street(&street));
                let mut codes = vec![lk.code];
                if !arrived {
                    codes.extend(
                        (1..3)
                            .filter_map(next)
                            .map(|n| look_for_profile_with_side(n, self.profile, route_lht).code),
                    );
                }
                f.list = Some(text_list(&codes, &street));
            }
            Profile::Classic2D => {
                // OEM 2D AppNavi (`sendClusterTurnData_Linux`, HU_CLU_PE_02 0x115):
                // - near (<= 400 m): [mode, 0, 0, arrow, m_hi, m_lo, 0x00, bar_lvl<<4]
                // - far < 1000 m:    [code, 0, 0, 0xFF,  m_hi, m_lo, 0x0F, 0xF0]
                // - far >= 1000 m:   [code, 0, 0, 0xFF, km_hi, km_lo, 0x1F, 0xF0 | tenth]
                let bar_pct = if !dist_known {
                    0xFF
                } else if arrived || lk.mode == 0x71 {
                    0
                } else {
                    bar(dist, near)
                };
                let bar_lvl = if !dist_known { 0x0F } else { bar_pct / 10 };
                let dist_q = quantize_small(dist).min(990);
                f.can.push((0x115, if !dist_known {
                    [lk.code, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF, 0xF0]
                } else if near {
                    let d = be(dist_q);
                    [lk.mode, 0, 0, lk.arrow, d[0], d[1], 0x00, bar_lvl << 4]
                } else if dist < 1000 {
                    let d = be(dist_q);
                    [lk.code, 0, 0, 0xFF, d[0], d[1], 0x0F, 0xF0]
                } else {
                    let km = be((dist / 1000).min(999));
                    let tenth = ((dist % 1000) / 100) as u8;
                    [lk.code, 0, 0, 0xFF, km[0], km[1], 0x1F, 0xF0 | tenth]
                }));
                // 0x123 HU_CLU_PE_07 (BAR_NOLANE): bytes 0-2 & 4-6 = FF FF FF, byte 7 = bar %
                f.can.push((0x123, [0xFF, 0xFF, 0xFF, 0x00, 0xFF, 0xFF, 0xFF, bar_pct]));
                // 0x1E7 HU_CLU_PE_13: [unit<<4|tenth, HH, MM, 00, dist_hi, dist_lo, 09, 00] (BE).
                // Always emit so FAST_IDS_2D stays complete even when ETA is absent (0xFF sentinel).
                let (eh_b, em_b) = if eh < 24 && em < 60 { (eh, em) } else { (0xFF, 0xFF) };
                let f1e7 = if r.dist_remaining.is_none() {
                    [0xFF, eh_b, em_b, 0x00, 0xFF, 0xFF, 0x09, 0x00]
                } else if rem < 1000 {
                    let x = be(quantize_small(rem).min(990));
                    [0x00, eh_b, em_b, 0x00, x[0], x[1], 0x09, 0x00]
                } else {
                    let x = be((rem / 1000).min(9999));
                    let tenth = ((rem % 1000) / 100) as u8;
                    [0x10 | tenth, eh_b, em_b, 0x00, x[0], x[1], 0x09, 0x00]
                };
                f.can.push((0x1E7, f1e7));
                // TBT list (AppNavi `sendClusterTBTListInfo_Linux`, as cohaolain/ndg sends it on the
                // Inster). Above 400 m the cluster shows this list card instead of the junction
                // arrow; without it, it shows its "loading" bars.
                //   0x507 [u1<<4|t1] [t2<<4|t3] <d1 BE> <d2 BE> <d3 BE>
                //   0x3CA [u1<<4|t1] [t2<<4|u2] <d1 BE> <d2 BE> <d3 BE>
                // u = 0 m / 1 km, t = tenth of a km; a missing item is F nibbles / FF FF. Items 2/3
                // are the next maneuvers, only when the phone gives their distance.
                let list_dist = |m: u32| -> (u8, u8, [u8; 2]) {
                    if m < 1000 { (0, 0, be(quantize_small(m).min(990))) } else { (1, ((m % 1000) / 100) as u8, be((m / 1000).min(999))) }
                };
                let next = |k: u16| list_base.and_then(|c| c.checked_add(k)).and_then(|i| r.maneuvers.get(&i));
                let items: Vec<(u8, u32)> = if arrived {
                    Vec::new()
                } else {
                    (1..3)
                        .map_while(|k| {
                            let n = next(k)?;
                            Some((
                                look_for_profile_with_side(n, self.profile, route_lht).code,
                                n.distance_between?,
                            ))
                        })
                        .collect()
                };
                let mut f507 = LIST_EMPTY;
                let mut f3ca = LIST_EMPTY;
                if dist_known {
                    let (u1, t1, w1) = list_dist(dist);
                    f507[0] = (u1 << 4) | t1;
                    f507[2..4].copy_from_slice(&w1);
                }
                if let Some(&(_, d2)) = items.first() {
                    let (u2, t2, w2) = list_dist(d2);
                    f507[1] = (t2 << 4) | 0x0F;
                    f3ca[1] = (t2 << 4) | u2;
                    f507[4..6].copy_from_slice(&w2);
                    if let Some(&(_, d3)) = items.get(1) {
                        let (_, t3, w3) = list_dist(d3);
                        f507[1] = (t2 << 4) | t3;
                        f507[6..8].copy_from_slice(&w3);
                    }
                }
                f3ca[0] = f507[0];
                f3ca[2..8].copy_from_slice(&f507[2..8]);
                f.can.push((0x507, f507));
                f.can.push((0x3CA, f3ca));
                let mut codes = vec![lk.code];
                codes.extend(items.iter().map(|&(c, _)| c));
                f.list = Some(text_list_2d(&codes, &street));
                f.dest = r.dest.as_deref().filter(|s| !s.is_empty()).map(text_destination_2d);
                f.street = (!street.is_empty()).then(|| text_street_2d(&street));
            }
        }
        Some(f)
    }

    fn render(&mut self, refresh: Refresh) {
        if self.profile == Profile::Unknown {
            return;
        }
        if self.refresh_onboard_tbt() {
            return;
        }
        let Some(f) = self.frames() else {
            if self.active {
                if self.route.state == Some(0) {
                    let canceled = self.explicitly_canceled;
                    self.end("the phone ended guidance");
                    self.explicitly_canceled = canceled;
                } else {
                    self.blank_display("guidance paused");
                }
            }
            return;
        };
        let fast_ids = self.profile.fast_ids();
        let tp_id = self.profile.tp_text_id();
        let mut out = Vec::new();
        for (id, d) in &f.can {
            let again = refresh == Refresh::All || (refresh == Refresh::Fast && fast_ids.contains(id));
            if again || !self.sent.can.contains(&(*id, *d)) {
                out.push(can(*id, d));
            }
        }
        if self.profile == Profile::Gen3 && f.lanes != self.sent.lanes {
            let z = {
                let mut z = vec![0u8; 81];
                z[0] = BLANK_LANES[0];
                z
            };
            let l = f.lanes.clone().unwrap_or(z);
            out.extend(lanes_tp(&l));
        }
        // text only when it changes; the list is blanked first, as the built-in nav does
        if f.dest != self.sent.dest {
            out.push(tp(tp_id, f.dest.as_deref().unwrap_or(self.profile.blank_dest())));
        }
        if f.street != self.sent.street {
            out.push(tp(tp_id, f.street.as_deref().unwrap_or(&BLANK_STREET)));
        }
        if f.list != self.sent.list {
            out.push(tp(tp_id, &BLANK_LIST));
            if let Some(l) = &f.list {
                out.push(tp(tp_id, l));
            }
        }
        if !self.active {
            log!("hud: guidance started - CarPlay directions on the cluster/HUD ({})", self.profile.name());
            self.active = true;
        }
        self.touch_own();
        let id_tag = match self.profile {
            Profile::Gen3 => "4CC",
            Profile::Classic2D => "115",
            Profile::Unknown => "UNK",
        };
        let note = format!("{id_tag} {} | list {} | lanes {}",
            f.can.first().map_or(String::new(), |(_, d)| crate::hex(&d[..8], 8)),
            f.list.as_deref().map_or(String::new(), |l| crate::hex(&l[..5], 5)),
            if f.lanes.is_some() { "on" } else { "off" });
        if note != self.last_note {
            log!("hud: -> {note} ({} m)", self.route.dist_to_maneuver.unwrap_or(0));
            self.last_note = note;
        }
        // what the last route left behind (lanes, a street) and this one may not overwrite
        if let Some(lanes) = self.idle_pending {
            out.splice(0..0, self.idle_frames(lanes));
        }
        let sent_ok = out.is_empty() || self.send(out);
        if sent_ok {
            self.idle_pending = None;
            self.sent = f;
        }
        if refresh == Refresh::All {
            self.last_refresh = Instant::now();
        }
        if refresh != Refresh::No {
            self.last_fast = Instant::now();
        }
    }

    /// tell libhudshim.so we guide: the flag file, fresh at most OWN_TOUCH old, labelled `*` so
    /// micommanager (Smack App::micommanager) may stat it
    fn touch_own(&mut self) {
        if self.own.is_empty() || self.owned_at.is_some_and(|t| t.elapsed() < OWN_TOUCH) {
            return;
        }
        let first = self.owned_at.is_none();
        self.owned_at = Some(Instant::now());
        if let Err(e) = std::fs::write(&self.own, b"1") {
            if first {
                log!("hud: cannot write {}: {e} - the shim will not leave the nav's frames out", self.own);
            }
            return;
        }
        if first {
            let path = std::ffi::CString::new(self.own.as_str()).unwrap_or_default();
            let label = c"*";
            // SAFETY: both pointers are valid NUL-terminated strings for the duration of the call
            let r = unsafe {
                #[cfg(target_os = "linux")]
                { libc::setxattr(path.as_ptr(), c"security.SMACK64".as_ptr(), label.as_ptr().cast(), 1, 0) }
                #[cfg(not(target_os = "linux"))]
                { libc::setxattr(path.as_ptr(), c"security.SMACK64".as_ptr(), label.as_ptr().cast(), 1, 0, 0) }
            };
            log!("hud: {} touched every second while guiding (Smack label * {})", self.own,
                 if r == 0 { "set".to_string() } else { format!("not set: {}", std::io::Error::last_os_error()) });
        }
    }

    fn disown(&mut self) {
        if self.owned_at.take().is_some() && !self.own.is_empty() {
            let _ = std::fs::remove_file(&self.own);
        }
    }

    fn send(&mut self, frames: Vec<Out>) -> bool {
        let Some(tx) = &self.out else { return true };
        match tx.try_send(frames) {
            Ok(()) => true,
            Err(mpsc::TrySendError::Full(_)) => {
                self.out_drops = self.out_drops.saturating_add(1);
                if self.out_drops == 1 || self.out_drops % 100 == 0 {
                    log!("hud: UART queue full, dropped {} refresh batch(es)", self.out_drops);
                }
                false
            }
            Err(mpsc::TrySendError::Disconnected(_)) => {
                log!("hud: UART writer disconnected");
                self.out = None;
                false
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Refresh {
    No,
    Fast,
    All,
}

fn disp_or_zero(e3: i32) -> i32 {
    e3
}

fn decode_hex_payload(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    let b = s.as_bytes();
    for pair in b.chunks_exact(2) {
        let hi = (pair[0] as char).to_digit(16)? as u8;
        let lo = (pair[1] as char).to_digit(16)? as u8;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

enum AaPbVal<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
    Fixed,
}

fn aa_pb_varint(buf: &[u8], pos: &mut usize) -> Option<u64> {
    let mut val = 0u64;
    let mut shift = 0u32;
    while *pos < buf.len() && shift <= 63 {
        let byte = buf[*pos];
        *pos += 1;
        if shift == 63 && byte > 1 {
            return None;
        }
        val |= u64::from(byte & 0x7F) << shift;
        if (byte & 0x80) == 0 {
            return Some(val);
        }
        shift += 7;
    }
    None
}

fn aa_pb_next<'a>(buf: &'a [u8], pos: &mut usize) -> Option<Option<(u32, AaPbVal<'a>)>> {
    if *pos >= buf.len() {
        return Some(None);
    }
    let tag = aa_pb_varint(buf, pos)?;
    let field = (tag >> 3) as u32;
    let wt = (tag & 0x07) as u8;
    if field == 0 {
        return None;
    }
    let val = match wt {
        0 => AaPbVal::Varint(aa_pb_varint(buf, pos)?),
        1 => {
            *pos = pos.checked_add(8)?;
            if *pos > buf.len() {
                return None;
            }
            AaPbVal::Fixed
        }
        2 => {
            let len = usize::try_from(aa_pb_varint(buf, pos)?).ok()?;
            let end = pos.checked_add(len)?;
            if end > buf.len() {
                return None;
            }
            let slice = &buf[*pos..end];
            *pos = end;
            AaPbVal::Bytes(slice)
        }
        5 => {
            *pos = pos.checked_add(4)?;
            if *pos > buf.len() {
                return None;
            }
            AaPbVal::Fixed
        }
        _ => return None,
    };
    Some(Some((field, val)))
}

fn clean_aa_str(b: &[u8]) -> String {
    String::from_utf8_lossy(b)
        .chars()
        .map(|c| if matches!(c, '\t' | '\r' | '\n' | '\0') { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_string()
}

#[derive(Default)]
struct AaNavStep {
    maneuver_type: i32,
    roundabout_exit_number: Option<i32>,
    roundabout_turn_angle: Option<i32>,
    instruction: Option<String>,
    lanes: Vec<Vec<(i32, bool)>>,
    road_name: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct AaChargingStation {
    max_power_kw: Option<i32>,
}

#[derive(Default)]
struct AaNavNotification {
    steps: Vec<AaNavStep>,
    destinations: Vec<String>,
    charging_station: Option<AaChargingStation>,
}

fn parse_aa_nav_step(buf: &[u8]) -> Option<AaNavStep> {
    let mut step = AaNavStep::default();
    let mut pos = 0;
    while let Some((field, val)) = aa_pb_next(buf, &mut pos)? {
        match (field, val) {
            (1, AaPbVal::Bytes(mb)) => {
                let mut mpos = 0;
                while let Some((mf, mv)) = aa_pb_next(mb, &mut mpos)? {
                    match (mf, mv) {
                        (1, AaPbVal::Varint(v)) => step.maneuver_type = v as i32,
                        (2, AaPbVal::Varint(v)) => step.roundabout_exit_number = Some(v as i32),
                        (3, AaPbVal::Varint(v)) => step.roundabout_turn_angle = Some(v as i32),
                        _ => {}
                    }
                }
            }
            (2, AaPbVal::Bytes(tb)) => {
                let mut tpos = 0;
                while let Some((tf, tv)) = aa_pb_next(tb, &mut tpos)? {
                    if let (1, AaPbVal::Bytes(sb)) = (tf, tv) {
                        let s = clean_aa_str(sb);
                        if !s.is_empty() {
                            step.instruction = Some(s);
                        }
                    }
                }
            }
            (3, AaPbVal::Bytes(lb)) => {
                let mut dirs = Vec::new();
                let mut lpos = 0;
                while let Some((lf, lv)) = aa_pb_next(lb, &mut lpos)? {
                    if let (1, AaPbVal::Bytes(db)) = (lf, lv) {
                        let mut shape = 0i32;
                        let mut rec = false;
                        let mut dpos = 0;
                        while let Some((df, dv)) = aa_pb_next(db, &mut dpos)? {
                            match (df, dv) {
                                (1, AaPbVal::Varint(v)) => shape = v as i32,
                                (2, AaPbVal::Varint(v)) => rec = v != 0,
                                _ => {}
                            }
                        }
                        dirs.push((shape, rec));
                    }
                }
                if !dirs.is_empty() {
                    step.lanes.push(dirs);
                }
            }
            (4, AaPbVal::Bytes(rb)) => {
                let mut rpos = 0;
                while let Some((rf, rv)) = aa_pb_next(rb, &mut rpos)? {
                    if let (1, AaPbVal::Bytes(sb)) = (rf, rv) {
                        let s = clean_aa_str(sb);
                        if !s.is_empty() && step.road_name.is_none() {
                            step.road_name = Some(s);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    Some(step)
}

fn parse_aa_nav_notification(buf: &[u8]) -> Option<AaNavNotification> {
    let mut out = AaNavNotification::default();
    let mut stops = 0;
    let mut pos = 0;
    while let Some((field, val)) = aa_pb_next(buf, &mut pos)? {
        match (field, val) {
            (1, AaPbVal::Bytes(sb)) => out.steps.push(parse_aa_nav_step(sb)?),
            (2, AaPbVal::Bytes(db)) => {
                stops += 1;
                let mut dpos = 0;
                while let Some((df, dv)) = aa_pb_next(db, &mut dpos)? {
                    match (df, dv) {
                        (1, AaPbVal::Bytes(ab)) => {
                            let s = clean_aa_str(ab);
                            if !s.is_empty() {
                                out.destinations.push(s);
                            }
                        }
                        (2, AaPbVal::Bytes(cb)) if stops == 1 => {
                            let mut cs = AaChargingStation::default();
                            let mut cpos = 0;
                            while let Some((cf, cv)) = aa_pb_next(cb, &mut cpos)? {
                                match (cf, cv) {
                                    // {1: departure energy in Wh, 2: rated power in W, 3: planned charging time in s},
                                    // -1 for none. Seen at a 300 kW charger: 49203, 300000, -1.
                                    (2, AaPbVal::Varint(v)) => {
                                        cs.max_power_kw = i32::try_from(v / 1000).ok().filter(|kw| *kw > 0);
                                    }
                                    _ => {}
                                }
                            }
                            out.charging_station = Some(cs);
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    Some(out)
}

/// Map Android Auto `ManeuverType.Enum` (`0..=50`, `NavigationManeuver.type` in `0x8006`)
/// to `(carplay_maneuver_type, driving_side, exit_angle)`.
fn map_aa_rich_maneuver(
    aa_type: i32,
    exit_num: Option<i32>,
    turn_angle: Option<i32>,
) -> (u8, Option<u8>, Option<i16>) {
    match aa_type {
        3 | 25 => (13, None, None),                        // KEEP_LEFT, FORK_LEFT
        4 | 26 => (14, None, None),                        // KEEP_RIGHT, FORK_RIGHT
        5 | 13 | 15 | 27 => (49, None, None),              // TURN/ON_RAMP_SLIGHT_LEFT, ON_RAMP_NORMAL_LEFT, MERGE_LEFT
        6 | 14 | 16 | 28 => (50, None, None),              // TURN/ON_RAMP_SLIGHT_RIGHT, ON_RAMP_NORMAL_RIGHT, MERGE_RIGHT
        7 => (1, None, None),                              // TURN_NORMAL_LEFT
        8 => (2, None, None),                              // TURN_NORMAL_RIGHT
        9 | 17 => (47, None, None),                        // TURN/ON_RAMP_SHARP_LEFT
        10 | 18 => (48, None, None),                       // TURN/ON_RAMP_SHARP_RIGHT
        11 | 19 => (4, Some(0), None),                     // U_TURN_LEFT, ON_RAMP_U_TURN_LEFT
        12 | 20 => (4, Some(1), None),                     // U_TURN_RIGHT, ON_RAMP_U_TURN_RIGHT
        21 | 23 => (22, None, None),                       // OFF_RAMP_SLIGHT/NORMAL_LEFT
        22 | 24 => (23, None, None),                       // OFF_RAMP_SLIGHT/NORMAL_RIGHT
        43 => (6, Some(1), Some(0)),                       // ROUNDABOUT_ENTER_CW (LHT)
        45 => (6, Some(0), Some(0)),                       // ROUNDABOUT_ENTER_CCW (RHT)
        32..=35 | 44 | 46 => {
            let lht = matches!(aa_type, 32 | 33 | 44);
            let mt = match exit_num {
                Some(n) if (1..=19).contains(&n) => 27 + n as u8,
                _ => 6,
            };
            let ang = match turn_angle {
                Some(a) if (0..=360).contains(&a) => {
                    let rel = if lht { a - 180 } else { 180 - a };
                    Some(rel.clamp(-180, 180) as i16)
                }
                _ => Some(0),
            };
            (mt, Some(u8::from(lht)), ang)
        }
        39..=42 => (12, None, None),                       // DESTINATION / STRAIGHT / LEFT / RIGHT
        _ => (0, None, None),                              // UNKNOWN, DEPART, NAME_CHANGE, STRAIGHT, FERRY_*
    }
}

fn aa_lane_shape_angle(shape: i32) -> Option<i16> {
    match shape {
        1 => Some(0),    // STRAIGHT
        2 => Some(-45),  // SLIGHT_LEFT
        3 => Some(45),   // SLIGHT_RIGHT
        4 => Some(-90),  // NORMAL_LEFT
        5 => Some(90),   // NORMAL_RIGHT
        6 => Some(-135), // SHARP_LEFT
        7 => Some(135),  // SHARP_RIGHT
        8 => Some(-181), // U_TURN_LEFT (always 0x05 regardless of driving side)
        9 => Some(181),  // U_TURN_RIGHT (always 0x22 regardless of driving side)
        _ => None,
    }
}

#[derive(Default)]
struct AaTurnDistance {
    distance_value: Option<i32>,
    display_text: Option<String>,
    unit: Option<i32>,
}

#[derive(Default)]
struct AaStepDistance {
    distance: AaTurnDistance,
    time_to_step_seconds: Option<i64>,
}

#[derive(Default)]
struct AaDestDistance {
    distance: AaTurnDistance,
    eta_text: Option<String>,
    time_to_arrival_seconds: Option<i64>,
}

#[derive(Default)]
struct AaNavDistanceEvent {
    step_distance: Option<AaStepDistance>,
    destination_distances: Vec<AaDestDistance>,
    current_road: Option<String>,
}

fn parse_aa_turn_distance(buf: &[u8]) -> Option<AaTurnDistance> {
    let mut d = AaTurnDistance::default();
    let mut pos = 0;
    while let Some((field, val)) = aa_pb_next(buf, &mut pos)? {
        match (field, val) {
            (1, AaPbVal::Varint(v)) => d.distance_value = Some(v as i32),
            (2, AaPbVal::Bytes(sb)) => {
                let s = clean_aa_str(sb);
                if !s.is_empty() {
                    d.display_text = Some(s);
                }
            }
            (3, AaPbVal::Varint(v)) => d.unit = Some(v as i32),
            _ => {}
        }
    }
    Some(d)
}

fn parse_aa_nav_distance_event(buf: &[u8]) -> Option<AaNavDistanceEvent> {
    let mut ev = AaNavDistanceEvent::default();
    let mut pos = 0;
    while let Some((field, val)) = aa_pb_next(buf, &mut pos)? {
        match (field, val) {
            (1, AaPbVal::Bytes(sb)) => {
                let mut sd = AaStepDistance::default();
                let mut spos = 0;
                while let Some((sf, sv)) = aa_pb_next(sb, &mut spos)? {
                    match (sf, sv) {
                        (1, AaPbVal::Bytes(db)) => sd.distance = parse_aa_turn_distance(db)?,
                        (2, AaPbVal::Varint(v)) => sd.time_to_step_seconds = Some(v as i64),
                        _ => {}
                    }
                }
                ev.step_distance = Some(sd);
            }
            (2, AaPbVal::Bytes(db)) => {
                let mut dd = AaDestDistance::default();
                let mut dpos = 0;
                while let Some((df, dv)) = aa_pb_next(db, &mut dpos)? {
                    match (df, dv) {
                        (1, AaPbVal::Bytes(tb)) => dd.distance = parse_aa_turn_distance(tb)?,
                        (2, AaPbVal::Bytes(eb)) => {
                            let s = clean_aa_str(eb);
                            if !s.is_empty() {
                                dd.eta_text = Some(s);
                            }
                        }
                        (3, AaPbVal::Varint(v)) => dd.time_to_arrival_seconds = Some(v as i64),
                        _ => {}
                    }
                }
                ev.destination_distances.push(dd);
            }
            (3, AaPbVal::Bytes(rb)) => {
                let mut rpos = 0;
                while let Some((rf, rv)) = aa_pb_next(rb, &mut rpos)? {
                    if let (1, AaPbVal::Bytes(sb)) = (rf, rv) {
                        let s = clean_aa_str(sb);
                        if !s.is_empty() {
                            ev.current_road = Some(s);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    Some(ev)
}

fn parse_display_number(s: &str) -> Option<f64> {
    let mut num = String::new();
    let mut seen_digit = false;
    let mut seen_dot = false;
    for ch in s.chars() {
        if ch.is_ascii_digit() {
            seen_digit = true;
            num.push(ch);
        } else if (ch == '.' || ch == ',') && seen_digit && !seen_dot {
            seen_dot = true;
            num.push('.');
        } else if seen_digit {
            break;
        }
    }
    if !seen_digit {
        return None;
    }
    num.parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0)
}

fn aa_turn_distance_to_meters(d: &AaTurnDistance) -> Option<u32> {
    let disp_m = d.display_text.as_deref().and_then(parse_display_number).and_then(|val| {
        let m = match d.unit.unwrap_or(0) {
            1 => val,
            2 | 3 => val * 1000.0,
            4 | 5 => val * M_PER_MILE,
            6 => val * 0.3048,
            7 => val * M_PER_YARD,
            _ => return None,
        };
        Some(m.round().clamp(0.0, f64::from(u32::MAX)) as u32)
    });
    match (d.distance_value.filter(|&v| v >= 0).map(|v| v as u32), disp_m) {
        (Some(dv), Some(dm)) => {
            let tol = (dm / 4).max(900);
            if dv.abs_diff(dm) <= tol {
                Some(dv)
            } else {
                Some(dm)
            }
        }
        (Some(dv), None) => Some(dv),
        (None, Some(dm)) => Some(dm),
        (None, None) => None,
    }
}

/// Parse localized Android Auto `DestinationDistance.estimated_time_of_arrival` strings
/// (`"16:53"`, `"4:53 PM"`, `"4:53\u{202f}PM"`, `"16.53"`, or ISO-8601 `"2026-12-24T16:53:00+01:00"`)
/// into 24-hour `(hour, minute)`.
fn parse_eta_hhmm(raw: &str) -> Option<(u8, u8)> {
    let mut s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let bytes = s.as_bytes();
    if bytes.len() >= 16 && bytes[4] == b'-' && bytes[7] == b'-' && (bytes[10] == b'T' || bytes[10] == b' ') {
        s = &s[11..];
    }
    let sep_idx = s.find(':').or_else(|| s.find('.'))?;
    let before = &s[..sep_idx];
    let after = &s[sep_idx + 1..];
    let h_digits: String = before
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    if h_digits.is_empty() || h_digits.len() > 2 {
        return None;
    }
    let m_digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
    if m_digits.len() != 2 {
        return None;
    }
    let mut hh: u8 = h_digits.parse().ok()?;
    let mm: u8 = m_digits.parse().ok()?;
    if hh > 23 || mm > 59 {
        return None;
    }
    let tail = after[2..].to_ascii_lowercase();
    let has_word = |w: &str| {
        tail.match_indices(w).any(|(idx, _)| {
            let prev_ok = tail[..idx]
                .chars()
                .next_back()
                .is_none_or(|c| !c.is_ascii_alphabetic());
            let next_ok = tail[idx + w.len()..]
                .chars()
                .next()
                .is_none_or(|c| !c.is_ascii_alphabetic());
            prev_ok && next_ok
        })
    };
    let is_pm = has_word("pm") || tail.contains("p.m") || raw.contains("오후") || raw.contains("下午");
    let is_am = has_word("am") || tail.contains("a.m") || raw.contains("오전") || raw.contains("上午");
    if is_pm && (1..=11).contains(&hh) {
        hh += 12;
    } else if is_am && hh == 12 {
        hh = 0;
    }
    Some((hh, mm))
}

/// The micom UART, from its own thread: one write per frame, a short gap between frames, and
/// TP_GAP between two text/lane messages.
fn writer(path: &str, rx: mpsc::Receiver<Vec<Out>>) {
    use std::os::unix::fs::OpenOptionsExt;
    let mut f: Option<std::fs::File> = None;
    let mut complained = false;
    let mut written = 0u64;
    let mut last_tp: Option<Instant> = None;
    for batch in rx {
        for o in batch {
            let w = match o {
                Out::Can(w) => w,
                Out::Tp(w) => {
                    if let Some(t) = last_tp {
                        std::thread::sleep(TP_GAP.saturating_sub(t.elapsed()));
                    }
                    last_tp = Some(Instant::now());
                    w
                }
            };
            if f.is_none() {
                match std::fs::OpenOptions::new()
                    .append(true)
                    .create(!path.starts_with("/dev/"))
                    .custom_flags(libc::O_NOCTTY)
                    .open(path)
                {
                    Ok(h) => f = Some(h),
                    Err(e) => {
                        if !complained {
                            log!("hud: cannot open {path}: {e} - nothing reaches the cluster/HUD");
                            complained = true;
                        }
                        continue;
                    }
                }
            }
            if let Some(h) = f.as_mut() {
                if let Err(e) = h.write_all(&w) {
                    log!("hud: write to {path} failed: {e}");
                    f = None;
                } else {
                    written += 1;
                    if written == 1 {
                        log!("hud: first frame written to {path}");
                    }
                }
            }
            std::thread::sleep(FRAME_GAP);
        }
    }
}

/// A made-up route through the same path as the phone's messages (`iap2bt hud-demo <conf>`): a
/// right turn with lanes from 600 m, then a left turn, then arrival. For the VM's micom emulator
/// and a parked car test without CarPlay.
pub fn demo_route() -> Vec<(u64, Vec<u8>)> {
    let man = |i: u16, kind: u8, road: &str, between: u32, lanes: Option<u16>| RouteGuidanceManeuverUpdate {
        display_component_id: Some(0),
        index: Some(i),
        description: None,
        maneuver_type: Some(kind),
        after_maneuver_road_name: Some(road.into()),
        distance_between: Some(between),
        distance_between_display: None,
        distance_between_units: None,
        driving_side: Some(0),
        junction_type: None,
        junction_element_angles: Vec::new(),
        exit_angle: None,
        linked_lane_guidance: lanes,
        exit_info: None,
    }
    .encode();
    let lane = |i: u16, status: u8, angles: &[i16]| LaneInformation {
        index: Some(i),
        status: Some(status),
        angles: angles.to_vec(),
        highlight_angle: angles.last().copied(),
    };
    let lanes = LaneGuidanceInformation {
        display_component_id: Some(0),
        index: Some(0),
        lanes: vec![lane(0, 0, &[-90]), lane(1, 0, &[0]), lane(2, 1, &[0, 90]), lane(3, 2, &[90])],
        description: None,
    }
    .encode();
    let upd = |cur: u16, to: u32, rem: u32, secs: u64, state: u8, shown: bool| RouteGuidanceUpdate {
        display_component_id: Some(0),
        state: Some(state),
        maneuver_state: Some(2),
        current_road_name: Some("Demo Vej".into()),
        destination_name: Some("HUD demo".into()),
        eta: None,
        time_remaining: Some(secs),
        distance_remaining: Some(rem),
        distance_remaining_display: None,
        distance_remaining_units: None,
        distance_to_maneuver: Some(to),
        distance_to_maneuver_display: None,
        distance_to_maneuver_units: None,
        current_maneuver_list: Some(cur.to_be_bytes().to_vec()),
        maneuver_count: Some(3),
        visible_in_app: Some(true),
        lane_guidance_index: shown.then_some(0),
        lane_guidance_count: Some(1),
        lane_guidance_shown: Some(shown),
        source_name: Some("Maps".into()),
        source_supports_route_guidance: Some(true),
        destination_time_zone_offset_minutes: None,
    }
    .encode();
    let mut v = vec![
        (0, man(0, 2, "Testvej", 0, Some(0))),
        (0, man(1, 1, "Prøve Allé", 300, None)),
        (0, man(2, 12, "HUD demo", 120, None)),
        (0, lanes),
    ];
    for d in (0..=600).rev().step_by(25) {
        v.push((700, upd(0, d, d + 420, 120, 1, d <= 300)));
    }
    for d in (0..=300).rev().step_by(25) {
        v.push((700, upd(1, d, d + 120, 60, 1, false)));
    }
    for d in (0..=120).rev().step_by(30) {
        v.push((700, upd(2, d, d, 20, 1, false)));
    }
    v.push((700, upd(2, 0, 0, 0, 2, false)));
    v.push((3000, upd(2, 0, 0, 0, 0, false)));
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    // Pins the imperial encoding to the real IONIQ 5 cluster frames captured 2026-12-19
    // (collected/hud-shim.log). 0x4E8 destination: 1.2 mi -> d0=0x22, d4d5=01 00; 270 yd ->
    // d0=0x04, d4d5=0E 01. 0x4CC/0x63E turn: 100 yd -> value 100, unit nibble 4.
    #[test]
    fn imperial_enc_matches_ioniq5_capture() {
        // 1.2 mi destination (~1931 m): nibble 2 (miles), whole 1, tenths 2
        let (nb, val, t) = enc(1931, Sub::Miles);
        assert_eq!((nb, t), (2, 2));
        assert_eq!(le(val as u32), [0x01, 0x00]);
        // 270 yd (~247 m): nibble 4 (yards), value 270 LE = 0E 01
        let (nb, val, t) = enc(247, Sub::Yards);
        assert_eq!((nb, t), (4, 0));
        assert_eq!(le(val as u32), [0x0E, 0x01]);
        // 100 yd turn (~91 m): value 100 LE = 64 00
        let (nb, val, _) = enc(91, Sub::Yards);
        assert_eq!((nb, le(val as u32)), (4, [0x64, 0x00]));
        // metric unchanged: 670 m -> nibble 0, value 670; 1500 m -> nibble 1 km, tenths 5
        assert_eq!(enc(670, Sub::Meters), (0, 670, 0));
        assert_eq!(enc(1500, Sub::Km), (1, 1, 5));
    }

    #[test]
    fn sub_for_follows_phone_and_magnitude() {
        // phone unit wins (unless yards would reach >= 1000 4-digit HUD blank threshold)
        assert_eq!(sub_for(300, true, Some(PhoneUnit::Yards)), Sub::Yards);
        assert_eq!(sub_for(950, true, Some(PhoneUnit::Yards)), Sub::Miles);
        assert_eq!(sub_for(50, true, Some(PhoneUnit::Miles)), Sub::Miles);
        // imperial, no phone unit: magnitude switch at ~0.2 mi
        assert_eq!(sub_for(247, true, None), Sub::Yards);
        assert_eq!(sub_for(1931, true, None), Sub::Miles);
        // metric
        assert_eq!(sub_for(500, false, None), Sub::Meters);
        assert_eq!(sub_for(1500, false, None), Sub::Km);
        // metric with the phone's km unit on approach: metres below 1 km (capped at 990), as the built-in nav
        assert_eq!(sub_for(585, false, Some(PhoneUnit::Km)), Sub::Meters);
        assert_eq!(sub_for(999, false, Some(PhoneUnit::Km)), Sub::Meters);
        assert_eq!(enc(996, Sub::Meters), (0, 990, 0));
        assert_eq!(sub_for(1000, false, Some(PhoneUnit::Km)), Sub::Km);
        assert_eq!(sub_for(1500, false, Some(PhoneUnit::Meters)), Sub::Km);

        // Apple iAP2 RouteGuidanceDisplayUnits (0=km, 1=miles, 2=m, 3=yards, 4=feet) vs AA (1..=7)
        assert_eq!(PhoneUnit::from_iap2(Some(0), None, None), Some(PhoneUnit::Km));
        assert_eq!(PhoneUnit::from_iap2(Some(1), None, None), Some(PhoneUnit::Miles));
        assert_eq!(PhoneUnit::from_iap2(Some(2), Some("350"), Some(350)), Some(PhoneUnit::Meters));
        assert_eq!(PhoneUnit::from_iap2(Some(3), None, None), Some(PhoneUnit::Yards));
        assert_eq!(PhoneUnit::from_iap2(Some(4), None, None), Some(PhoneUnit::Yards));
        assert_eq!(PhoneUnit::from_iap2(None, Some("200\u{00a0}yd"), Some(183)), Some(PhoneUnit::Yards));
        assert_eq!(PhoneUnit::from_iap2(None, Some("0.5 mi"), Some(805)), Some(PhoneUnit::Miles));
        assert_eq!(PhoneUnit::from_iap2(None, Some("1.0"), Some(1609)), Some(PhoneUnit::Miles));
        assert_eq!(PhoneUnit::from_aa(7).map(PhoneUnit::is_imperial), Some(true));
        assert_eq!(PhoneUnit::from_aa(4).map(PhoneUnit::is_imperial), Some(true));
        assert_eq!(PhoneUnit::from_aa(2).map(PhoneUnit::is_imperial), Some(false));
        assert_eq!(PhoneUnit::from_aa(0), None);
    }

    #[test]
    fn uk_and_us_carplay_imperial_units_and_appnavi_10_step_rounding() {
        // Reproduces Issue #39 (UK 2023 IONIQ 5 EU 260128, iPhone 15 Pro Max):
        // iOS CarPlay sends iAP2 RouteGuidanceDisplayUnits `1` (Miles) and `3` (Yards),
        // which previously hit Android Auto's `1..=3 => Metric` branch, AND unrounded distances
        // ticked down 1 m at a time, AND near-mode 0x4CC hardcoded unit byte 0 (metres).
        assert_eq!(quantize_small(0), 0);
        assert_eq!(quantize_small(2), 0);
        assert_eq!(quantize_small(3), 5);
        assert_eq!(quantize_small(5), 5);
        assert_eq!(quantize_small(7), 5);
        assert_eq!(quantize_small(8), 10);
        assert_eq!(quantize_small(103), 100);
        assert_eq!(quantize_small(247), 250);

        let mut h = hud();
        h.on_frame(&RouteGuidanceManeuverUpdate {
            display_component_id: Some(0),
            index: Some(0),
            description: None,
            maneuver_type: Some(2), // right turn
            after_maneuver_road_name: Some("High St".into()),
            distance_between: None,
            distance_between_display: None,
            distance_between_units: None,
            driving_side: Some(1),
            junction_type: None,
            junction_element_angles: Vec::new(),
            exit_angle: None,
            linked_lane_guidance: None,
            exit_info: None,
        }.encode());

        // 1. Far approach in UK CarPlay: 805 m (0.5 mi, iAP2 units=1 Miles), 1931 m remaining (1.2 mi, units=1)
        let mut u = RouteGuidanceUpdate::decode(&demo_route()[4].1).unwrap();
        u.current_maneuver_list = Some(0u16.to_be_bytes().to_vec());
        u.distance_to_maneuver = Some(805);
        u.distance_to_maneuver_display = Some("0.5".into());
        u.distance_to_maneuver_units = Some(1); // iAP2 Miles!
        u.distance_remaining = Some(1931);
        u.distance_remaining_display = Some("1.2".into());
        u.distance_remaining_units = Some(1); // iAP2 Miles!
        u.time_remaining = Some(180);
        h.tz_min = 0;
        h.on_frame(&u.encode());
        let f = h.frames().unwrap();
        // 0x4CC far: 0.5 mi -> whole 0, unit nibble 2 (0xF2), tenths 5 (0x50)
        assert_eq!(f.can[0], (0x4CC, [0x43, 0, 0, 0xFF, 0x00, 0x00, 0xF2, 0x50]));
        // 0x63E HUD: 0.5 mi -> byte0 = (5 << 4) | 2 = 0x52, val = 0
        assert_eq!(f.can[1], (0x63E, [0x52, 0xFF, 0x00, 0x00, 0xFF, 0xFF, 0xFF, 0xFF]));
        // 0x4E8 destination: 1.2 mi -> byte0 = 0x22, val = 1, byte6 = 0x50 (imperial)
        assert_eq!(f.can[3], (0x4E8, [0x22, 17, 15, 0xFF, 0x01, 0x00, 0x50, 0x00]));

        // 2. Near approach in UK CarPlay: 153 m = 167.3 yd -> rounded to 170 yd (0x00AA), iAP2 units=3 (Yards)!
        //    Both 0x4CC (cluster near arrow) and 0x63E (HUD) must show 170 yd (unit nibble 4), NOT 153 m!
        u.distance_to_maneuver = Some(153);
        u.distance_to_maneuver_display = Some("170".into());
        u.distance_to_maneuver_units = Some(3); // iAP2 Yards!
        u.distance_remaining = Some(247); // 270 yd
        u.distance_remaining_units = Some(3);
        h.on_frame(&u.encode());
        let f = h.frames().unwrap();
        assert_eq!(f.can[0], (0x4CC, [0x0D, 0, 0, 0x0C, 170, 0x00, 0x04, 0x00]));
        assert_eq!(f.can[1], (0x63E, [0x04, 0xFF, 170, 0x00, 0xFF, 0xFF, 0xFF, 0xFF]));
        assert_eq!(f.can[3], (0x4E8, [0x04, 17, 15, 0x0C, 0x0E, 0x01, 0x50, 0x00]));

        // 3. 1 m GPS jitter (153 m -> 152 m = 166.2 yd -> still 170 yd!) produces identical frames (no ticking)
        let prev_frames = f.clone();
        u.distance_to_maneuver = Some(152);
        h.on_frame(&u.encode());
        assert_eq!(h.frames().unwrap().can, prev_frames.can);
    }

    fn unhex(s: &str) -> Vec<u8> {
        s.split_whitespace().map(|h| u8::from_str_radix(h, 16).unwrap()).collect()
    }

    // messages the built-in nav handed to the micom on the 2026-11-29 17:11 drive
    #[test]
    fn text_is_byte_for_byte_what_the_built_in_nav_sends() {
        assert_eq!(wire_tp(0x6E7, &text_destination("Circle K")),
                   unhex("aa 04 03 16 06 e7 12 f4 00 43 00 69 00 72 00 63 00 6c 00 65 00 20 00 4b 00 00 e5"));
        assert_eq!(wire_tp(0x6E7, &text_street("Fyrrelunden")),
                   unhex("aa 04 03 1d 06 e7 19 f0 46 00 79 00 72 00 72 00 65 00 6c 00 75 00 6e 00 64 00 65 00 6e 00 00 00 00 fa"));
        assert_eq!(wire_tp(0x6E7, &BLANK_LIST), unhex("aa 04 03 07 06 e7 03 f2 00 00 00 ba"));
        assert_eq!(wire_tp(0x6E7, &text_list(&[0x48, 0x43, 0x46], "Fyrrelunden")),
                   unhex("aa 04 03 22 06 e7 1e f2 03 48 43 46 46 00 79 00 72 00 72 00 65 00 6c 00 75 00 6e 00 64 00 65 00 6e 00 00 00 00 00 8e"));
        // and a CAN frame the head unit wrote (checksum rule)
        assert_eq!(*wire_can(0x4D8, &[0xff, 0x13, 0xff, 0xff, 0x7f, 0xff, 0xff, 0xff]).last().unwrap(), 0x1D);
    }

    #[test]
    fn lanes_left_left_straight_right_as_the_built_in_nav() {
        let lane = |status, angles: &[i16]| LaneInformation { index: None, status: Some(status), angles: angles.to_vec(), highlight_angle: None };
        let g = LaneGuidanceInformation {
            display_component_id: None,
            index: Some(0),
            lanes: vec![lane(1, &[-90]), lane(1, &[-90]), lane(0, &[0, 90])],
            description: None,
        };
        let mut want = unhex("f1 03 00 01 01 0f 00 00 00 00 00 00 00 00 00 00 00 00 00 07 00 00 07 00 00 10 12");
        want.resize(81, 0);
        assert_eq!(lanes_msg(&g), want);
        assert_eq!(*wire_tp(0x680, &want).last().unwrap(), 0xd0);
    }

    fn hud() -> Hud {
        let mut h = Hud::new("");
        h.now_utc_ms = || (17 * 3600 + 12 * 60) * 1000 + 500; // 17:12 UTC
        h
    }

    #[test]
    fn a_route_from_the_phone_becomes_the_built_in_navs_frames() {
        let mut h = hud();
        for (_, f) in demo_route().into_iter().take(4) {
            h.on_frame(&f);
        }
        assert!(h.frames().is_none(), "no guidance update yet");
        let upd = |to: u32, rem: u32, shown: bool| {
            let mut u = RouteGuidanceUpdate::decode(&demo_route()[4].1).unwrap();
            u.distance_to_maneuver = Some(to);
            u.distance_remaining = Some(rem);
            u.lane_guidance_shown = Some(shown);
            u.lane_guidance_index = Some(0);
            u.time_remaining = Some(3 * 60);
            u.encode()
        };
        h.tz_min = 60;
        h.on_frame(&upd(600, 1020, false));
        let f = h.frames().unwrap();
        // far: the HUD code (43 right) in d0, 600 m; 300 m on to the next turn
        assert_eq!(f.can[0], (0x4CC, [0x43, 0, 0, 0xFF, 0x58, 0x02, 0xF0, 0]));
        assert_eq!(f.can[1], (0x63E, [0, 0, 0x58, 0x02, 0x2C, 0x01, 0x78, 0x00]));
        assert_eq!(f.can[2], (0x640, [0xFF, 0xFF, 0xFF, 0, 0xFF, 0xFF, 0xFF, 0]), "no lanes: no metres");
        // 1.0 km to go, ETA 18:15 (17:12 UTC + 3 min, UTC+1)
        assert_eq!(f.can[3], (0x4E8, [0x01, 18, 15, 0xFF, 1, 0, 0x60, 0]));
        assert_eq!(f.street, Some(text_street("Testvej")));
        assert_eq!(f.dest, Some(text_destination("HUD demo")));
        assert_eq!(f.list, Some(text_list(&[0x43, 0x46, 0x71], "Testvej")));
        assert_eq!(f.lanes, None);

        h.on_frame(&upd(250, 670, true));
        let f = h.frames().unwrap();
        assert_eq!(f.can[0], (0x4CC, [0x0D, 0, 0, 0x0C, 0xFA, 0, 0, 0]), "near: turn, arrow right, 250 m");
        assert_eq!(f.can[2], (0x640, [0xFA, 0, 0, 0, 0xFF, 0xFF, 0xFF, 70]), "250 m to the lanes, approach bar");
        assert_eq!(f.can[3], (0x4E8, [0x00, 18, 15, 0x0C, 0x9E, 0x02, 0x60, 0]), "670 m in metres, arrow");
        let l = f.lanes.expect("lanes");
        assert_eq!(&l[..7], &[0xF1, 4, 0, 0x03, 0x03, 0x05, 0x01], "lanes 3 and 4 to take");
        assert_eq!(&l[19..31], &[0x07, 0, 0, 0x01, 0, 0, 0x10, 0x12, 0, 0x03, 0, 0]);

        // The next turn has no lanes, or they are too far away for 0x640 (cluster showed old lanes, 2026-12-28)
        for (to, shown) in [(240, false), (8_300, true)] {
            h.on_frame(&upd(to, 11_300, shown));
            let f = h.frames().unwrap();
            assert_eq!((f.can[2].1[..4].to_vec(), f.lanes), (vec![0xFF, 0xFF, 0xFF, 0], None), "{to} m");
        }

        // A missed turn while lanes are shown: calculating, rerouting, or no maneuver yet. No lanes, so no metres.
        for state in [3, 5] {
            h.on_frame(&upd(250, 670, true));
            assert!(h.frames().unwrap().lanes.is_some());
            h.route.state = Some(state);
            let f = h.frames().unwrap();
            assert!(f.lanes.is_none() && f.can.contains(&NO_LANES), "state {state}: {:02X?}", f.can);
        }
        h.on_frame(&upd(250, 670, true));
        h.route.current.clear();
        h.route.maneuvers.clear();
        let f = h.frames().unwrap();
        assert!(f.lanes.is_none() && f.can.contains(&NO_LANES), "no maneuver: {:02X?}", f.can);
    }

    #[test]
    fn lanes_do_not_flicker_around_1_km() {
        let mut h = hud();
        for (_, f) in demo_route().into_iter().take(4) {
            h.on_frame(&f);
        }
        for (to, lanes) in [(1_010, false), (990, true), (1_010, true), (1_049, true), (1_050, false), (1_010, false)] {
            let mut u = RouteGuidanceUpdate::decode(&demo_route()[4].1).unwrap();
            u.distance_to_maneuver = Some(to);
            u.lane_guidance_shown = Some(true);
            u.lane_guidance_index = Some(0);
            h.on_frame(&u.encode());
            let f = h.frames().unwrap();
            let metres = if lanes { [0xDE, 0x03] } else { [0xFF, 0xFF] };
            assert_eq!((f.lanes.is_some(), &f.can[2].1[..2]), (lanes, &metres[..]), "{to} m");
            h.sent = f; // as render() keeps it once it is sent
        }
    }

    #[test]
    fn the_shims_flag_is_there_while_guiding_and_gone_after() {
        let own = std::env::temp_dir().join(format!("hud-own-test-{}", std::process::id()));
        let mut h = hud();
        h.own = own.to_string_lossy().into_owned();
        for (_, f) in demo_route().into_iter().take(5) {
            h.on_frame(&f);
        }
        assert!(h.active && own.exists(), "guiding: flag written");
        h.end("test");
        assert!(!own.exists(), "ended: flag removed");
    }

    #[test]
    fn u_turn_arrival_and_the_end() {
        let mut h = hud();
        let man = |i: u16, kind: u8| RouteGuidanceManeuverUpdate {
            display_component_id: None, index: Some(i), description: None, maneuver_type: Some(kind),
            after_maneuver_road_name: Some("Fyrrelunden".into()), distance_between: None, distance_between_display: None,
            distance_between_units: None, driving_side: None, junction_type: None, junction_element_angles: Vec::new(),
            exit_angle: None, linked_lane_guidance: None, exit_info: None,
        }.encode();
        h.on_frame(&man(0, 4));
        h.on_frame(&man(1, 12));
        let mut u = RouteGuidanceUpdate::decode(&demo_route()[4].1).unwrap();
        u.current_maneuver_list = Some(vec![0, 0]);
        u.distance_to_maneuver = Some(5);
        h.on_frame(&u.encode());
        assert_eq!(h.frames().unwrap().can[0], (0x4CC, [0x1F, 0, 0, 0x24, 5, 0, 0, 0]), "U-turn as the built-in nav sends it");
        u.current_maneuver_list = Some(vec![0, 1]);
        u.distance_to_maneuver = Some(30);
        h.on_frame(&u.encode());
        assert_eq!(h.frames().unwrap().can[0], (0x4CC, [0x71, 0, 0, 0, 0x1E, 0, 0, 0]), "destination in 30 m");
        assert!(h.active);
        u.state = Some(0);
        h.on_frame(&u.encode());
        assert!(!h.active, "the phone ended guidance");
        assert!(h.frames().is_none());
    }

    #[test]
    fn text_and_lane_messages_are_paced_can_frames_are_not() {
        let path = std::env::temp_dir().join(format!("iap2bt-hud-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let (tx, rx) = mpsc::channel();
        let p = path.to_str().unwrap().to_string();
        let w = std::thread::spawn(move || writer(&p, rx));
        let t0 = Instant::now();
        let [left, right] = lanes_tp(&[0xF1; 3]);
        tx.send(vec![
            can(0x4CC, &[0x0D, 0, 0, 0x0C, 0xFA, 0, 0, 0]),
            left,
            right,
            tp(0x6E7, &BLANK_LIST),
            tp(0x6E7, &text_list(&[0x43], "Landlyst Vænge")),
        ])
        .unwrap();
        drop(tx);
        w.join().unwrap();
        let took = t0.elapsed();
        assert!(took >= TP_GAP * 2 && took < TP_GAP * 3, "a 300 ms gap after the lanes and one on 0x6E7, none between 0x680 and 0x681: {took:?}");
        let got = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        let mut want = wire_can(0x4CC, &[0x0D, 0, 0, 0x0C, 0xFA, 0, 0, 0]);
        want.extend(wire_tp(0x680, &[0xF1; 3]));
        want.extend(wire_tp(0x681, &[0xF1; 3]));
        want.extend(wire_tp(0x6E7, &BLANK_LIST));
        want.extend(wire_tp(0x6E7, &text_list(&[0x43], "Landlyst Vænge")));
        assert_eq!(got, want, "everything written, in order");
    }

    #[test]
    fn lanes_go_before_the_texts() {
        let (tx, rx) = mpsc::sync_channel(HUD_QUEUE_CAP);
        let mut h = Hud::new_with_profile("", Profile::Gen3, "test");
        h.out = Some(tx);
        let ids = |rx: &mpsc::Receiver<Vec<Out>>| -> Vec<Vec<u16>> {
            rx.try_iter()
                .map(|b| b.iter().map(|o| match o { Out::Can(w) | Out::Tp(w) => u16::from_be_bytes([w[4], w[5]]) }).collect())
                .collect()
        };
        let mut both = 0;
        let mut check = |batches: Vec<Vec<u16>>| {
            for b in batches {
                if let Some(l) = b.iter().position(|id| *id == 0x680) {
                    assert_eq!(b[l + 1], 0x681, "{b:03X?}");
                    if let Some(t) = b.iter().position(|id| *id == 0x6E7) {
                        assert!(l < t, "{b:03X?}");
                        both += 1;
                    }
                }
            }
        };
        for (_, f) in demo_route() {
            h.on_frame(&f);
            check(ids(&rx));
        }
        assert_eq!(h.idle_frames(true).len(), h.idle_frames(false).len() + 2);
        h.send_idle(true);
        check(ids(&rx));
        assert!(both > 1, "the left turn of the demo and the end change lanes and texts at once: {both}");
    }

    #[test]
    fn two_current_maneuvers_use_the_last() {
        // Apple Maps, IONIQ 6 2026-12-22: current [1, 2] while counting down to #2 (right turn),
        // #3 a roundabout 150 m after it. The cluster's next entry must be the roundabout.
        let m = |i: u16, kind: u8, angle: Option<i16>, between: u32| RouteGuidanceManeuverUpdate {
            display_component_id: Some(0),
            index: Some(i),
            description: None,
            maneuver_type: Some(kind),
            after_maneuver_road_name: Some("R".into()),
            distance_between: Some(between),
            distance_between_display: None,
            distance_between_units: None,
            driving_side: Some(0),
            junction_type: None,
            junction_element_angles: Vec::new(),
            exit_angle: angle,
            linked_lane_guidance: None,
            exit_info: None,
        };
        let mut h = hud();
        h.on_frame(&m(1, 2, Some(90), 1500).encode());
        h.on_frame(&m(2, 2, Some(90), 1000).encode());
        h.on_frame(&m(3, 28, Some(90), 150).encode());
        h.on_frame(&m(4, 2, Some(90), 1000).encode());
        let mut u = RouteGuidanceUpdate::decode(&demo_route()[4].1).unwrap();
        u.current_maneuver_list = Some([1u16.to_be_bytes(), 2u16.to_be_bytes()].concat());
        u.distance_to_maneuver = Some(712);
        h.on_frame(&u.encode());
        let f = h.frames().unwrap();
        // right turn now, then the roundabout (0x63) 150 m later, then the right turn
        assert_eq!(f.list.as_ref().map(|l| l[..5].to_vec()), Some(vec![0xF2, 0x03, 0x43, 0x63, 0x43]));
        assert_eq!(f.can[1], (0x63E, [0x00, 0x00, 0xC6, 0x02, 0x96, 0x00, 0x01, 0x00])); // 712 -> 710 m, 150 m, 1 km
    }

    #[test]
    fn roundabout_and_lane_angles() {
        // RHT (counter-clockwise 0x60 + k, quantized to factory AppNavi octants); near mode 0x20
        // (the built-in nav's 3D roundabout view on the IONIQ 6 cluster)
        assert_eq!(roundabout(None, false), Look { code: 0x60, arrow: 0x00, mode: 0x20 });
        assert_eq!(roundabout(Some(0), false), Look { code: 0x60, arrow: 0x00, mode: 0x20 });
        assert_eq!(roundabout(Some(45), false), Look { code: 0x61, arrow: 0x06, mode: 0x20 });
        assert_eq!(roundabout(Some(55), false), Look { code: 0x61, arrow: 0x06, mode: 0x20 });
        assert_eq!(roundabout(Some(90), false), Look { code: 0x63, arrow: 0x0C, mode: 0x20 });
        assert_eq!(roundabout(Some(135), false), Look { code: 0x64, arrow: 0x12, mode: 0x20 });
        assert_eq!(roundabout(Some(180), false), Look { code: 0x66, arrow: 0x18, mode: 0x20 });
        assert_eq!(roundabout(Some(-135), false), Look { code: 0x68, arrow: 0x1E, mode: 0x20 });
        assert_eq!(roundabout(Some(-90), false), Look { code: 0x69, arrow: 0x24, mode: 0x20 });
        assert_eq!(roundabout(Some(-45), false), Look { code: 0x6B, arrow: 0x2A, mode: 0x20 });

        // LHT (clockwise 0xC0 + k far/list, near mode 0x21 3D roundabout view as AppNavi SetCaseRotary sends)
        assert_eq!(roundabout(Some(0), true), Look { code: 0xC0, arrow: 0x00, mode: 0x21 });
        assert_eq!(roundabout(Some(90), true), Look { code: 0xC3, arrow: 0x0C, mode: 0x21 });
        assert_eq!(roundabout(Some(-90), true), Look { code: 0xC9, arrow: 0x24, mode: 0x21 });

        let rb_man = |i: u16, kind: u8, side: Option<u8>, angle: Option<i16>, road: &str| RouteGuidanceManeuverUpdate {
            display_component_id: Some(0),
            index: Some(i),
            description: None,
            maneuver_type: Some(kind),
            after_maneuver_road_name: Some(road.into()),
            distance_between: (i > 0).then_some(200),
            distance_between_display: None,
            distance_between_units: None,
            driving_side: side,
            junction_type: None,
            junction_element_angles: Vec::new(),
            exit_angle: angle,
            linked_lane_guidance: None,
            exit_info: None,
        };
        assert_eq!(look(&rb_man(0, 19, Some(1), None, "U")), Look { code: 0xC6, arrow: 0x18, mode: 0x21 });
        assert_eq!(look(&rb_man(0, 19, Some(0), None, "U")), Look { code: 0x66, arrow: 0x18, mode: 0x20 });

        let upd_near = |cur: u16, to: u32| {
            let mut u = RouteGuidanceUpdate::decode(&demo_route()[4].1).unwrap();
            u.current_maneuver_list = Some(cur.to_be_bytes().to_vec());
            u.distance_to_maneuver = Some(to);
            u.encode()
        };

        // Gen3 LHT near roundabout (103 m -> quantized 100 m): 0x4CC uses 0x21 (clockwise 3D roundabout), list sends [0xC0, 0xC3]
        let mut h3 = hud();
        h3.on_frame(&rb_man(0, 29, Some(1), Some(0), "The Broadway").encode());
        h3.on_frame(&rb_man(1, 28, Some(1), Some(90), "Next Rd").encode());
        h3.on_frame(&upd_near(0, 103));
        let f3 = h3.frames().unwrap();
        assert_eq!(f3.can[0], (0x4CC, [0x21, 0, 0, 0x00, 0x64, 0x00, 0x00, 0x00]));
        assert_eq!(f3.can[2].1[7], 30);
        assert_eq!(f3.list, Some(text_list(&[0xC0, 0xC3], "The Broadway")));

        // Gen3 RHT roundabout, 1/4 right, as the IONIQ 6 built-in nav sent it (2026-12-22 16:47):
        // far at 800 m `63 00 00 ff 20 03 f0 00`, 0x640 `ff ff ff 00 ff ff ff 00`;
        // near at 400 m `20 00 00 0c 90 01 00 00` (3D view), 0x640 `ff ff ff 00 ff ff ff 5a`
        let mut hr = hud();
        hr.on_frame(&rb_man(0, 28, Some(0), Some(90), "D 626").encode());
        hr.on_frame(&rb_man(1, 28, Some(0), Some(0), "Next Rd").encode());
        hr.on_frame(&upd_near(0, 800));
        let fr = hr.frames().unwrap();
        assert_eq!(fr.can[0], (0x4CC, [0x63, 0, 0, 0xFF, 0x20, 0x03, 0xF0, 0x00]));
        assert_eq!(fr.can[2], (0x640, [0xFF, 0xFF, 0xFF, 0x00, 0xFF, 0xFF, 0xFF, 0x00]));
        hr.on_frame(&upd_near(0, 400));
        let fr = hr.frames().unwrap();
        assert_eq!(fr.can[0], (0x4CC, [0x20, 0, 0, 0x0C, 0x90, 0x01, 0x00, 0x00]));
        assert_eq!(fr.can[2], (0x640, [0xFF, 0xFF, 0xFF, 0x00, 0xFF, 0xFF, 0xFF, 0x5A]));

        // Classic 2D near roundabout (103 m -> quantized 100 m): 0x115 uses OEM 2D near mode 0x21 (LHT clockwise) + bar_lvl 3 (0x30)
        let mut h2 = Hud::new_with_profile("", Profile::Classic2D, "test");
        h2.now_utc_ms = || 12 * 3600 * 1000 + 500;
        h2.on_frame(&rb_man(0, 29, Some(1), Some(0), "The Broadway").encode());
        h2.on_frame(&upd_near(0, 103));
        let f2 = h2.frames().unwrap();
        assert_eq!(f2.can[0], (0x115, [0x21, 0, 0, 0x00, 0x00, 0x64, 0x00, 0x30]));

        assert_eq!([lane_arrow(0), lane_arrow(45), lane_arrow(90), lane_arrow(-90), lane_arrow(180)], [1, 2, 3, 7, 5]);
    }

    #[test]
    fn inster_2d_profile_frames_match_ndg_spec() {
        assert_eq!(detect_profile("auto", "Inster").0, Profile::Classic2D);
        assert_eq!(detect_profile("2d", "IONIQ 6").0, Profile::Classic2D);
        assert_eq!(detect_profile("3gen", "Inster").0, Profile::Gen3);
        assert_eq!(Profile::Classic2D.blank_dest(), &[0xF4, 0x00, 0x00, 0x00]);
        assert_eq!(Profile::Gen3.blank_dest(), &[0xF4, 0x00, 0x00]);

        let mut h = Hud::new_with_profile("", Profile::Classic2D, "test");
        h.now_utc_ms = || 12 * 3600 * 1000 + 500; // 12:00 UTC
        h.on_frame(&RouteGuidanceManeuverUpdate {
            display_component_id: Some(0),
            index: Some(0),
            description: None,
            maneuver_type: Some(2), // right turn
            after_maneuver_road_name: Some("R132".into()),
            distance_between: None,
            distance_between_display: None,
            distance_between_units: None,
            driving_side: None,
            junction_type: None,
            junction_element_angles: Vec::new(),
            exit_angle: None,
            linked_lane_guidance: None,
            exit_info: None,
        }.encode());
        h.on_frame(&RouteGuidanceUpdate {
            display_component_id: Some(0),
            state: Some(1),
            maneuver_state: None,
            current_road_name: None,
            destination_name: Some("Home".into()),
            eta: None,
            time_remaining: Some(1800), // 12:30
            distance_remaining: Some(1500),
            distance_remaining_display: None,
            distance_remaining_units: None,
            distance_to_maneuver: Some(82),
            distance_to_maneuver_display: None,
            distance_to_maneuver_units: None,
            current_maneuver_list: Some(0u16.to_be_bytes().to_vec()),
            maneuver_count: None,
            visible_in_app: None,
            lane_guidance_index: None,
            lane_guidance_count: None,
            lane_guidance_shown: None,
            source_name: None,
            source_supports_route_guidance: None,
            destination_time_zone_offset_minutes: None,
        }.encode());
        let f = h.frames().unwrap();
        // 0x115: BE 82m -> quantized 80m (0x0050), right turn 0x0C, near mode 0x0D, bar_lvl=3 (0x30)
        assert_eq!(f.can[0], (0x115, [0x0D, 0, 0, 0x0C, 0x00, 0x50, 0x00, 0x30]));
        // 0x123: BAR_NOLANE (bytes 0-2 & 4-6 = FF), bar_pct = 30 (0x1E)
        assert_eq!(f.can[1], (0x123, [0xFF, 0xFF, 0xFF, 0x00, 0xFF, 0xFF, 0xFF, 30]));
        // 0x1E7: 1.5 km -> byte0 = 0x15, 12:30, BE 1 km (0x0001), 0x09 0x00
        assert_eq!(f.can[2], (0x1E7, [0x15, 12, 30, 0x00, 0x00, 0x01, 0x09, 0x00]));
        assert!(f.can.iter().all(|(id, _)| *id != 0x4E8), "never emit 0x4E8 on 2D");
        // TBT list: one item (82 -> 80 m, no next maneuver) -> item 2/3 empty
        assert_eq!(f.can[3], (0x507, [0x00, 0xFF, 0x00, 0x50, 0xFF, 0xFF, 0xFF, 0xFF]));
        assert_eq!(f.can[4], (0x3CA, [0x00, 0xFF, 0x00, 0x50, 0xFF, 0xFF, 0xFF, 0xFF]));
        assert_eq!(f.list, Some(text_list_2d(&[0x43], "R132")));
        assert!(f.lanes.is_none());
    }

    fn frame_of(f: &Frames, id: u16) -> [u8; 8] {
        f.can.iter().find(|(i, _)| *i == id).map(|(_, d)| *d).unwrap_or_else(|| panic!("no 0x{id:03X} in {:?}", f.can))
    }

    #[test]
    fn the_arrival_time_stands_still_while_the_phone_is_silent() {
        for (profile, id) in [(Profile::Gen3, 0x4E8), (Profile::Classic2D, 0x1E7)] {
            let mut h = Hud::new_with_profile("", profile, "test");
            let arrival = |h: &Hud| {
                let f = h.frames().unwrap();
                let d = f.can.iter().find(|(i, _)| *i == id).unwrap().1;
                (d[1], d[2])
            };
            for (_, f) in demo_route().into_iter().take(4) {
                h.on_frame(&f);
            }
            let mut u = RouteGuidanceUpdate::decode(&demo_route()[4].1).unwrap();
            u.time_remaining = Some(30 * 60);
            h.now_utc_ms = || (17 * 3600 + 30) * 1000; // 17:00 UTC
            h.on_frame(&u.encode());
            assert_eq!(arrival(&h), (17, 30));

            // three minutes later, not a word from the phone (a long straight road)
            h.now_utc_ms = || (17 * 3600 + 3 * 60 + 30) * 1000;
            h.eta_updated_at = Some(Instant::now() - Duration::from_secs(3 * 60));
            assert_eq!(arrival(&h), (17, 30));

            // an update without the time keeps it too
            u.time_remaining = None;
            h.on_frame(&u.encode());
            assert_eq!(arrival(&h), (17, 30));

            // a new time counts from now: 5 minutes lost in traffic
            u.time_remaining = Some(32 * 60);
            h.on_frame(&u.encode());
            assert_eq!(arrival(&h), (17, 35));

            // the two clocks do not change their second together: no going back and forth between two minutes
            u.time_remaining = Some(30 * 60 + 29);
            h.on_frame(&u.encode());
            h.eta_updated_at = Some(Instant::now() - Duration::from_millis(60_100));
            h.now_utc_ms = || (17 * 3600 + 90) * 1000 + 900;
            assert_eq!(arrival(&h), (17, 30));
            h.eta_updated_at = Some(Instant::now() - Duration::from_millis(60_300));
            h.now_utc_ms = || (17 * 3600 + 91) * 1000 + 100;
            assert_eq!(arrival(&h), (17, 30));
        }
    }

    #[test]
    fn inster_2d_tbt_list_507_3ca_and_f2_names_match_appnavi() {
        let mut h = Hud::new_with_profile("", Profile::Classic2D, "test");
        h.now_utc_ms = || 12 * 3600 * 1000 + 500;
        let man = |i: u16, kind: u8, angle: Option<i16>, between: Option<u32>, road: &str| {
            RouteGuidanceManeuverUpdate {
                display_component_id: Some(0),
                index: Some(i),
                description: None,
                maneuver_type: Some(kind),
                after_maneuver_road_name: Some(road.into()),
                distance_between: between,
                distance_between_display: None,
                distance_between_units: None,
                driving_side: Some(1),
                junction_type: angle.map(|_| 1),
                junction_element_angles: Vec::new(),
                exit_angle: angle,
                linked_lane_guidance: None,
                exit_info: None,
            }
            .encode()
        };
        h.on_frame(&man(0, 2, None, None, "Main St"));               // right turn
        h.on_frame(&man(1, 1, None, Some(1500), "Clara Rd"));        // left, 1.5 km after #0
        h.on_frame(&man(2, 28, Some(-90), Some(350), "Patrick St")); // LHT roundabout, 350 m after #1
        h.on_frame(&man(3, 1, None, None, "No Distance Rd"));        // phone gave no gap: never listed
        let upd = |cur: u16, to: u32| {
            let mut u = RouteGuidanceUpdate::decode(&demo_route()[4].1).unwrap();
            u.current_maneuver_list = Some(cur.to_be_bytes().to_vec());
            u.distance_to_maneuver = Some(to);
            u.distance_remaining = Some(to + 5000);
            u.encode()
        };

        // 2,540 m far: 0x115 far km form; list item 1 = 2.5 km, item 2 = 1.5 km, item 3 = 350 m
        h.on_frame(&upd(0, 2540));
        let f = h.frames().unwrap();
        assert_eq!(frame_of(&f, 0x115), [0x43, 0, 0, 0xFF, 0x00, 0x02, 0x1F, 0xF5]);
        assert_eq!(frame_of(&f, 0x507), [0x15, 0x50, 0x00, 0x02, 0x00, 0x01, 0x01, 0x5E]);
        assert_eq!(frame_of(&f, 0x3CA), [0x15, 0x51, 0x00, 0x02, 0x00, 0x01, 0x01, 0x5E]);
        assert_eq!(f.list, Some(text_list_2d(&[0x43, 0x46, 0xC9], "Main St")));

        // 600 m far: item 1 in metres
        h.on_frame(&upd(0, 600));
        let f = h.frames().unwrap();
        assert_eq!(frame_of(&f, 0x507), [0x00, 0x50, 0x02, 0x58, 0x00, 0x01, 0x01, 0x5E]);
        assert_eq!(frame_of(&f, 0x3CA), [0x00, 0x51, 0x02, 0x58, 0x00, 0x01, 0x01, 0x5E]);

        // on #2: next (#3) has no distance from the phone -> only item 1, list icon = 2D roundabout far code
        h.on_frame(&upd(2, 300));
        let f = h.frames().unwrap();
        assert_eq!(frame_of(&f, 0x507), [0x00, 0xFF, 0x01, 0x2C, 0xFF, 0xFF, 0xFF, 0xFF]);
        assert_eq!(frame_of(&f, 0x3CA), [0x00, 0xFF, 0x01, 0x2C, 0xFF, 0xFF, 0xFF, 0xFF]);
        assert_eq!(f.list, Some(text_list_2d(&[0xC9], "Patrick St")));

        // arrived: arrival icon 71, no following items
        let mut u = RouteGuidanceUpdate::decode(&upd(3, 0)).unwrap();
        u.state = Some(2);
        h.on_frame(&u.encode());
        let f = h.frames().unwrap();
        assert_eq!(frame_of(&f, 0x507), [0x00, 0xFF, 0x00, 0x00, 0xFF, 0xFF, 0xFF, 0xFF]);
        assert_eq!(f.list.as_deref().map(|l| l[..5].to_vec()), Some(vec![0xF2, 1, 0x71, 0, 0]));

        // rerouting: list emptied (all FF) and the names blanked
        let mut u = RouteGuidanceUpdate::decode(&upd(0, 600)).unwrap();
        u.state = Some(5);
        h.on_frame(&u.encode());
        let f = h.frames().unwrap();
        assert_eq!(frame_of(&f, 0x507), LIST_EMPTY);
        assert_eq!(frame_of(&f, 0x3CA), LIST_EMPTY);
        assert!(f.list.is_none());
    }

    #[test]
    fn inster_2d_list_names_fit_80_bytes_and_are_cleared_at_the_end() {
        let l = text_list_2d(&[0x43, 0x46, 0xC9], &"x".repeat(50));
        assert_eq!(l.len(), 80, "F2 + count + 3 icons + 72 bytes of road + 00 00 00");
        assert_eq!(&l[l.len() - 3..], &[0, 0, 0]);
        // a surrogate pair is never split at the 72-byte cut
        let l = text_list_2d(&[0x43], &format!("{}\u{1F697}", "y".repeat(35)));
        assert_eq!(l.len(), 5 + 70 + 3);
        assert_eq!(text_list_2d(&[0x41], ""), vec![0xF2, 1, 0x41, 0, 0, 0, 0, 0]);

        // what goes to the micom: names on 0x49B (blank first, as AppNavi), and the end clears 0x507/0x3CA + F2
        let (tx, rx) = mpsc::sync_channel(HUD_QUEUE_CAP);
        let mut h = Hud::new_with_profile("", Profile::Classic2D, "test");
        h.out = Some(tx);
        for (_, f) in demo_route().into_iter().take(5) {
            h.on_frame(&f);
        }
        let wire: Vec<Vec<u8>> = rx.try_iter().flatten().map(|o| match o { Out::Can(w) | Out::Tp(w) => w }).collect();
        let f = h.frames().unwrap();
        let blank = wire.iter().position(|w| *w == wire_tp(0x49B, &BLANK_LIST)).expect("F2 00 00 before the list");
        let names = wire.iter().position(|w| *w == wire_tp(0x49B, f.list.as_deref().unwrap())).expect("F2 names on 0x49B");
        assert!(blank < names);
        assert!(wire.contains(&wire_can(0x507, &frame_of(&f, 0x507))));
        assert!(!wire.iter().any(|w| w.len() > 5 && w[4..6] == [0x06, 0xE7]), "2D never uses the 3gen text id 0x6E7");
        h.end("test");
        let wire: Vec<Vec<u8>> = rx.try_iter().flatten().map(|o| match o { Out::Can(w) | Out::Tp(w) => w }).collect();
        for want in [wire_can(0x507, &LIST_EMPTY), wire_can(0x3CA, &LIST_EMPTY), wire_tp(0x49B, &BLANK_LIST), wire_tp(0x49B, &BLANK_DEST_2D)] {
            assert!(wire.contains(&want), "end must send {want:02x?}");
        }
    }

    #[test]
    fn inster_2d_far_and_near_roundabout_fork_and_uturn_match_appnavi() {
        // Replays Keevy's 2026-12-20 Inster drive (LHT, driving_side = Some(1)) plus >= 1 km,
        // highway fork/off-ramp, and LHT U-turn opcodes on Profile::Classic2D.
        let mut h = Hud::new_with_profile("", Profile::Classic2D, "test");
        h.now_utc_ms = || (21 * 3600 + 18 * 60) * 1000 + 500; // 21:18 UTC
        let man = |i: u16, kind: u8, side: u8, angle: Option<i16>, road: &str| {
            RouteGuidanceManeuverUpdate {
                display_component_id: Some(0),
                index: Some(i),
                description: None,
                maneuver_type: Some(kind),
                after_maneuver_road_name: Some(road.into()),
                distance_between: None,
                distance_between_display: None,
                distance_between_units: None,
                driving_side: Some(side),
                junction_type: angle.map(|_| 1),
                junction_element_angles: Vec::new(),
                exit_angle: angle,
                linked_lane_guidance: None,
                exit_info: None,
            }
            .encode()
        };
        h.on_frame(&man(0, 1, 1, None, "Main St"));                // near left turn
        h.on_frame(&man(3, 28, 1, Some(-90), "Roundabout Exit"));  // LHT 1st-exit left roundabout (-90 deg)
        h.on_frame(&man(4, 53, 1, None, "M50"));                   // keep/change highway right -> 2D fork right
        h.on_frame(&man(5, 22, 1, None, "Exit 9"));                // off-ramp left -> 2D fork left
        h.on_frame(&man(6, 4, 1, None, "Return Rd"));              // LHT U-turn

        let upd = |cur: u16, to: u32, rem: u32| {
            RouteGuidanceUpdate {
                display_component_id: Some(0),
                state: Some(1),
                maneuver_state: Some(1),
                current_road_name: Some("Approach Rd".into()),
                destination_name: Some("Dest".into()),
                eta: None,
                time_remaining: Some(292),
                distance_remaining: Some(rem),
                distance_remaining_display: None,
                distance_remaining_units: None,
                distance_to_maneuver: Some(to),
                distance_to_maneuver_display: None,
                distance_to_maneuver_units: None,
                current_maneuver_list: Some(cur.to_be_bytes().to_vec()),
                maneuver_count: Some(7),
                visible_in_app: Some(true),
                lane_guidance_index: None,
                lane_guidance_count: None,
                lane_guidance_shown: Some(false),
                source_name: Some("Maps".into()),
                source_supports_route_guidance: Some(true),
                destination_time_zone_offset_minutes: None,
            }
            .encode()
        };

        // Turn #0 at 200 m (near): 0D 00 00 24 00 C8 00 50, bar 50%
        h.on_frame(&upd(0, 200, 1353));
        let f = h.frames().unwrap();
        assert_eq!(f.can[0], (0x115, [0x0D, 0x00, 0x00, 0x24, 0x00, 0xC8, 0x00, 0x50]));
        assert_eq!(f.can[1], (0x123, [0xFF, 0xFF, 0xFF, 0x00, 0xFF, 0xFF, 0xFF, 50]));

        // Turn #3 at 600 m (far < 1 km): LHT roundabout 0xC9, dir=0xFF, BE 600 m (02 58), b6=0x0F, b7=0xF0, bar=0
        h.on_frame(&upd(3, 600, 1000));
        let f = h.frames().unwrap();
        assert_eq!(f.can[0], (0x115, [0xC9, 0x00, 0x00, 0xFF, 0x02, 0x58, 0x0F, 0xF0]));
        assert_eq!(f.can[1], (0x123, [0xFF, 0xFF, 0xFF, 0x00, 0xFF, 0xFF, 0xFF, 0x00]));

        // Turn #3 at 250 m (near <= 400 m): 2D clockwise roundabout 0x21, dir=0x24, BE 250 m (00 FA), b6=0x00, b7=0x70
        h.on_frame(&upd(3, 250, 650));
        let f = h.frames().unwrap();
        assert_eq!(f.can[0], (0x115, [0x21, 0x00, 0x00, 0x24, 0x00, 0xFA, 0x00, 0x70]));
        assert_eq!(f.can[1], (0x123, [0xFF, 0xFF, 0xFF, 0x00, 0xFF, 0xFF, 0xFF, 70]));

        // Turn #4 (highway fork right) at 2,540 m (2.5 km far): 0xAD, dir=0xFF, BE 2 km (00 02), b6=0x1F, b7=0xF5
        h.on_frame(&upd(4, 2540, 5000));
        assert_eq!(h.frames().unwrap().can[0], (0x115, [0xAD, 0x00, 0x00, 0xFF, 0x00, 0x02, 0x1F, 0xF5]));
        // Near at 160 m: 2D fork 0x19 + dir 0x0C, BE 160 m (00 A0), bar_lvl=4 (0x40)
        h.on_frame(&upd(4, 160, 2600));
        assert_eq!(h.frames().unwrap().can[0], (0x115, [0x19, 0x00, 0x00, 0x0C, 0x00, 0xA0, 0x00, 0x40]));

        // Turn #5 (off-ramp left) far 800 m -> 0xAE, near 120 m -> 0x19 + 0x24
        h.on_frame(&upd(5, 800, 2000));
        assert_eq!(h.frames().unwrap().can[0], (0x115, [0xAE, 0x00, 0x00, 0xFF, 0x03, 0x20, 0x0F, 0xF0]));
        h.on_frame(&upd(5, 120, 1320));
        assert_eq!(h.frames().unwrap().can[0], (0x115, [0x19, 0x00, 0x00, 0x24, 0x00, 0x78, 0x00, 0x30]));

        // Turn #6 (LHT U-turn) far 500 m -> 0x48 (never 3D-only 0x49), near 80 m -> 0x1F + 0x0C
        h.on_frame(&upd(6, 500, 900));
        assert_eq!(h.frames().unwrap().can[0], (0x115, [0x48, 0x00, 0x00, 0xFF, 0x01, 0xF4, 0x0F, 0xF0]));
        h.on_frame(&upd(6, 80, 480));
        assert_eq!(h.frames().unwrap().can[0], (0x115, [0x1F, 0x00, 0x00, 0x0C, 0x00, 0x50, 0x00, 0x20]));
    }

    #[test]
    fn long_route_over_60_maneuvers_keeps_current_maneuver() {
        let mut h = hud();
        for i in 0..100u16 {
            h.on_frame(&RouteGuidanceManeuverUpdate {
                display_component_id: Some(0),
                index: Some(i),
                description: None,
                maneuver_type: Some(if i == 3 { 6 } else { 2 }),
                after_maneuver_road_name: Some(format!("Road {i}")),
                distance_between: None,
                distance_between_display: None,
                distance_between_units: None,
                driving_side: None,
                junction_type: None,
                junction_element_angles: Vec::new(),
                exit_angle: (i == 3).then_some(0),
                linked_lane_guidance: None,
                exit_info: None,
            }.encode());
        }
        let mut u = RouteGuidanceUpdate::decode(&demo_route()[4].1).unwrap();
        u.current_maneuver_list = Some(3u16.to_be_bytes().to_vec());
        u.distance_to_maneuver = Some(250);
        u.distance_remaining = Some(166_000);
        h.on_frame(&u.encode());
        let f = h.frames().expect("current maneuver #3 must not be evicted on long routes");
        assert_eq!(f.street, Some(text_street("Road 3")));
    }

    #[test]
    fn near_far_hysteresis_on_gen3_and_classic_2d() {
        let man = |i: u16, kind: u8| {
            RouteGuidanceManeuverUpdate {
                display_component_id: Some(0),
                index: Some(i),
                description: None,
                maneuver_type: Some(kind),
                after_maneuver_road_name: Some("Testvej".into()),
                distance_between: None,
                distance_between_display: None,
                distance_between_units: None,
                driving_side: None,
                junction_type: None,
                junction_element_angles: Vec::new(),
                exit_angle: None,
                linked_lane_guidance: None,
                exit_info: None,
            }
            .encode()
        };
        let upd = |cur: u16, to: u32| {
            let mut u = RouteGuidanceUpdate::decode(&demo_route()[4].1).unwrap();
            u.current_maneuver_list = Some(cur.to_be_bytes().to_vec());
            u.distance_to_maneuver = Some(to);
            u.encode()
        };

        for profile in [Profile::Gen3, Profile::Classic2D] {
            let mut h = Hud::new_with_profile("", profile, "test");
            h.now_utc_ms = || 12 * 3600 * 1000 + 500;
            h.on_frame(&man(0, 2)); // right turn: far code 0x43, near mode 0x0D
            h.on_frame(&man(1, 1)); // left turn: far code 0x46, near mode 0x0D

            let is_near = |h: &Hud| {
                let f = h.frames().unwrap();
                match profile {
                    Profile::Gen3 => f.can[0].1[0] == 0x0D && f.can[2].1[7] > 0,
                    Profile::Classic2D => f.can[0].1[0] == 0x0D && f.can[1].1[7] > 0,
                    Profile::Unknown => unreachable!(),
                }
            };

            h.on_frame(&upd(0, 450));
            assert!(!is_near(&h), "{profile:?}: 450 m starts far");
            h.on_frame(&upd(0, 401));
            assert!(!is_near(&h), "{profile:?}: 401 m stays far");
            h.on_frame(&upd(0, 400));
            assert!(is_near(&h), "{profile:?}: 400 m enters near");
            h.on_frame(&upd(0, 425));
            assert!(is_near(&h), "{profile:?}: 425 m stays near (hysteresis)");
            h.on_frame(&upd(0, 450));
            assert!(is_near(&h), "{profile:?}: 450 m boundary stays near");
            h.on_frame(&upd(0, 451));
            assert!(!is_near(&h), "{profile:?}: 451 m exits to far");
            h.on_frame(&upd(0, 425));
            assert!(!is_near(&h), "{profile:?}: 425 m stays far until <= 400 m");
            h.on_frame(&upd(0, 350));
            assert!(is_near(&h), "{profile:?}: 350 m re-enters near");
            // Advancing to the next maneuver resets hysteresis
            h.on_frame(&upd(1, 425));
            assert!(!is_near(&h), "{profile:?}: new maneuver at 425 m starts far");
        }
    }

    #[test]
    fn idle_frames_that_met_a_full_queue_are_sent_later() {
        let idle = wire_can(0x4CC, &[0x08, 0, 0, 0, 0, 0, 0, 0]);
        let ended_with_a_full_queue = || {
            let mut h = hud();
            let (tx, rx) = mpsc::sync_channel(HUD_QUEUE_CAP);
            h.out = Some(tx);
            for (_, f) in demo_route().into_iter().take(5) {
                h.on_frame(&f);
            }
            assert!(h.active);
            while h.send(vec![can(0x4CC, &[0xFF; 8])]) {}
            h.end("test");
            h.tick();
            let sent: Vec<Vec<u8>> = rx.try_iter().flatten().map(|o| match o { Out::Can(w) | Out::Tp(w) => w }).collect();
            assert!(!sent.contains(&idle), "the queue was full");
            (h, rx)
        };
        let count = |rx: &mpsc::Receiver<Vec<Out>>| rx.try_iter().flatten().filter(|o| matches!(o, Out::Can(w) if *w == idle)).count();
        let (mut h, rx) = ended_with_a_full_queue();
        h.tick();
        assert_eq!(count(&rx), 1, "sent when there is room again");
        h.tick();
        assert_eq!(count(&rx), 0, "and only once");
        // a new route: once in front of it, never over it
        let (mut h, rx) = ended_with_a_full_queue();
        for (_, f) in demo_route().into_iter().take(5) {
            h.on_frame(&f);
        }
        assert!(h.active);
        let icons: Vec<Vec<u8>> = rx.try_iter().flatten().filter_map(|o| match o { Out::Can(w) if w[4..6] == idle[4..6] => Some(w), _ => None }).collect();
        assert_eq!(icons.iter().filter(|w| **w == idle).count(), 1);
        assert_ne!(icons.last(), Some(&idle));
        h.tick();
        assert_eq!(count(&rx), 0, "guidance has started again");
    }

    #[test]
    fn send_drops_when_queue_full_without_disconnecting() {
        let mut h = hud();
        let (tx, rx) = mpsc::sync_channel(HUD_QUEUE_CAP);
        h.out = Some(tx);

        for _ in 0..HUD_QUEUE_CAP + 10 {
            h.send(vec![can(0x4CC, &[0; 8])]);
        }
        assert!(h.out.is_some(), "full queue must not disconnect UART sender");
        assert_eq!(h.out_drops, 10);

        drop(rx);
        h.send(vec![can(0x4CC, &[0; 8])]);
        assert!(h.out.is_none(), "disconnected receiver must clear self.out");
    }

    #[test]
    fn km_maneuver_distances_use_oem_f1_and_63e_641_encoding() {
        let mut h = hud();
        // Match Kelyaenn's 2026-12-19 IONIQ 6 drive cases:
        // #0: highway right fork (53 -> 0x42) onto A 502, followed by #1 roundabout straight (29 -> 0x60) 14.2 km after
        let man = |i: u16, kind: u8, angle: Option<i16>, between: Option<u32>, road: &str| {
            RouteGuidanceManeuverUpdate {
                display_component_id: Some(0),
                index: Some(i),
                description: None,
                maneuver_type: Some(kind),
                after_maneuver_road_name: Some(road.into()),
                distance_between: between,
                distance_between_display: None,
                distance_between_units: None,
                driving_side: Some(0),
                junction_type: angle.map(|_| 1),
                junction_element_angles: Vec::new(),
                exit_angle: angle,
                linked_lane_guidance: None,
                exit_info: None,
            }
            .encode()
        };
        h.on_frame(&man(0, 53, None, Some(8100), "A 502"));
        h.on_frame(&man(1, 29, Some(7), Some(14200), "D 559"));

        let upd = |cur: u16, to: u32, rem: u32| {
            let mut u = RouteGuidanceUpdate::decode(&demo_route()[4].1).unwrap();
            u.current_maneuver_list = Some(cur.to_be_bytes().to_vec());
            u.distance_to_maneuver = Some(to);
            u.distance_remaining = Some(rem);
            u.encode()
        };

        // 7,755 m -> 7.7 km: 0x4CC d6 must be 0xF1 (bar=0xF invalid, scale=1 km), d7=0x70
        h.on_frame(&upd(0, 7755, 25200));
        let f = h.frames().unwrap();
        assert_eq!(f.can[0], (0x4CC, [0x42, 0x00, 0x00, 0xFF, 0x07, 0x00, 0xF1, 0x70]));
        // 0x63E: entry 1 = 7.7 km (b0=0x71, b2..3=07 00), entry 2 = 14.2 km (b1 = u2=1 km <<4 | t2=2),
        // entry 3 = none (b6..7=FF FF); no 0x641 while guiding
        assert_eq!(f.can[1], (0x63E, [0x71, 0x12, 0x07, 0x00, 0x0E, 0x00, 0xFF, 0xFF]));
        assert!(f.can.iter().all(|(id, _)| *id != 0x641));

        // Google Maps: next maneuver without distance_between -> "no distance", not 0 m
        h.on_frame(&man(1, 29, Some(7), None, "D 559"));
        h.on_frame(&upd(0, 7755, 25200));
        let f = h.frames().unwrap();
        assert_eq!(f.can[1], (0x63E, [0x71, 0xFF, 0x07, 0x00, 0xFF, 0xFF, 0xFF, 0xFF]));

        // 14,215 m on final maneuver #1 (no #2/#3): 14.2 km -> 60 00 00 FF 0E 00 F1 20
        h.on_frame(&upd(1, 14215, 18000));
        let f = h.frames().unwrap();
        assert_eq!(f.can[0], (0x4CC, [0x60, 0x00, 0x00, 0xFF, 0x0E, 0x00, 0xF1, 0x20]));
        assert_eq!(f.can[1], (0x63E, [0x21, 0xFF, 0x0E, 0x00, 0xFF, 0xFF, 0xFF, 0xFF]));

        // 5,991 m -> 5.9 km: 60 00 00 FF 05 00 F1 90
        h.on_frame(&upd(1, 5991, 9500));
        let f = h.frames().unwrap();
        assert_eq!(f.can[0], (0x4CC, [0x60, 0x00, 0x00, 0xFF, 0x05, 0x00, 0xF1, 0x90]));

        // Dropping below 1,000 m (923 m -> quantized 920 m = 0x0398) switches back to far metres (0xF0, 0x00)
        h.on_frame(&upd(1, 923, 4500));
        let f = h.frames().unwrap();
        assert_eq!(f.can[0], (0x4CC, [0x60, 0x00, 0x00, 0xFF, 0x98, 0x03, 0xF0, 0x00]));
        assert_eq!(f.can[1], (0x63E, [0x00, 0xFF, 0x98, 0x03, 0xFF, 0xFF, 0xFF, 0xFF]));
    }

    #[test]
    fn android_auto_nav_packets_drive_gen3_and_classic_2d_cluster_and_hud() {
        let own = std::env::temp_dir().join(format!("hud-aa-own-test-{}", std::process::id()));
        let _ = std::fs::remove_file(&own);

        let mut h = hud();
        h.own = own.to_string_lossy().into_owned();

        // 1. AA active + right turn onto George St in 600 m (metric unit=1)
        h.on_aa_nav_packet("S\t1\nT\t2\t4\t-1\t-1\tGeorge St\nD\t600\t45\t600000\t1\n");
        assert!(h.active && own.exists(), "AA guidance must activate HUD and touch own flag");
        let f = h.frames().expect("AA far frames");
        assert_eq!(f.can[0], (0x4CC, [0x43, 0, 0, 0xFF, 0x58, 0x02, 0xF0, 0]));
        // No destination distance on AA -> 0x4E8 hides destination (FF FF) instead of showing 0 m
        assert_eq!(f.can[3], (0x4E8, [0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00]));
        assert_eq!(f.street, Some(text_street("George St")));
        assert_eq!(f.list, Some(text_list(&[0x43], "George St")));

        // 2. Approach within 250 m -> near mode 0x0D + arrow 0x0C + 70% bar
        h.on_aa_nav_packet("D\t250\t18\t250000\t1\n");
        let f = h.frames().expect("AA near frames");
        assert_eq!(f.can[0], (0x4CC, [0x0D, 0, 0, 0x0C, 0xFA, 0, 0, 0]));
        assert_eq!(f.can[2].1[7], 70);
        assert_eq!(f.can[3], (0x4E8, [0xFF, 0xFF, 0xFF, 0x0C, 0xFF, 0xFF, 0xFF, 0x00]));

        // 3. LHT (Australia / UK: turn_side=1) clockwise roundabout 1st exit left (turn_angle=90, turn_number=1) at 150 m
        h.on_aa_nav_packet("T\t1\t13\t90\t1\tPacific Hwy\nD\t150\t12\t150000\t1\n");
        let f = h.frames().expect("AA LHT roundabout");
        assert_eq!(f.can[0], (0x4CC, [0x21, 0, 0, 0x24, 0x96, 0, 0, 0]));

        // 4. Imperial distance (unit=4 miles, 1.5 mi = 2414 m) -> nibble 2, 1.5 mi
        h.on_aa_nav_packet("T\t1\t9\t-1\t-1\tI-95 N\nD\t2414\t90\t1500\t4\n");
        let f = h.frames().expect("AA imperial fork");
        assert_eq!(f.can[0], (0x4CC, [0x47, 0, 0, 0xFF, 0x01, 0x00, 0xF2, 0x50]));

        // 5. Classic2D (Inster) profile works identically from AA packets
        let mut h2 = Hud::new_with_profile("", Profile::Classic2D, "test");
        h2.on_aa_nav_packet("S\t1\nT\t1\t13\t90\t1\tR132\nD\t250\t20\t250000\t1\n");
        let f2 = h2.frames().expect("AA Classic2D LHT roundabout");
        assert_eq!(f2.can[0], (0x115, [0x21, 0, 0, 0x24, 0x00, 0xFA, 0x00, 0x70]));

        // 6. AA status=2 (Inactive) ends guidance and removes own flag
        h.on_aa_nav_packet("S\t2\n");
        assert!(!h.active && !own.exists(), "AA status=2 must end guidance and remove own flag");
    }

    #[test]
    fn ioniq6_canservice_4_stays_gen3_and_inster_vv85_selects_2d() {
        let cmd = |parts: &[&str]| parts.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
        let canservice_4 = vec![cmd(&["/app/bin/CANService", "-v", "4"])];

        // 1. CANService with trailing "4" (CAN_TYPE=4 = CAN-FD) without positive vehicle/HMI info
        //    fails closed to Profile::Unknown (never guesses Gen3 and never emits CAN frames).
        assert_eq!(
            detect_profile_from_cmdlines("auto", "", canservice_4.clone()),
            (Profile::Unknown, "auto: unknown")
        );
        assert_eq!(
            detect_profile_from_cmdlines("auto", "Hyundai", canservice_4.clone()),
            (Profile::Unknown, "auto: unknown")
        );

        // Kia EV6 HMI flags (-vv:29 -dt:4 -et:8 -pvv:0x1D) MUST resolve Gen3 (never 2D).
        assert_eq!(
            detect_profile_from_cmdlines(
                "auto",
                "",
                vec![cmd(&["/app/bin/ApplicationManager", "-vv:29", "-dt:4", "-et:8", "-pvv:0x1D"])],
            ),
            (Profile::Gen3, "auto: -pvv:0x1d")
        );
        // -dt:3 selects Classic2D when no explicit -vv/-pvv overrides it.
        assert_eq!(
            detect_profile_from_cmdlines(
                "auto",
                "",
                vec![cmd(&["/app/bin/ApplicationManager", "-dt:3", "-et:0"])],
            ),
            (Profile::Classic2D, "auto: -dt:3")
        );

        // On an IONIQ 6 / IONIQ 5 / EV6, positive detected name selects Gen3 with no fallback.
        for name in ["IONIQ 6", "Ioniq 5", "EV6", "EV9", "GV60"] {
            assert_eq!(
                detect_profile_from_cmdlines("auto", name, canservice_4.clone()),
                (Profile::Gen3, "auto: VBTConfig name"),
                "car_name={name}"
            );
            let h = Hud::new_for_car("", "auto", name);
            assert_eq!(h.profile, Profile::Gen3);
            assert!(!h.profile_auto_fallback, "car_name={name} must not set profile_auto_fallback");
        }

        // Unknown profile fails closed: profile_auto_fallback stays true, frames() returns None,
        // and render/end/blank_display never transmit or touch own flag.
        let mut h = Hud::new_for_car("", "auto", "");
        assert_eq!(h.profile, Profile::Unknown);
        assert!(h.profile_auto_fallback);
        for (_, frame) in &demo_route()[..5] {
            h.on_frame(frame);
        }
        assert_eq!(h.profile, Profile::Unknown);
        assert!(h.profile_auto_fallback);
        assert!(h.frames().is_none());
        assert!(!h.active);

        // 2. Inster / Casper via VBTConfig name or -vv:85 / -pvv:0x55 selects Classic2D.
        assert_eq!(
            detect_profile_from_cmdlines("auto", "Inster", Vec::<Vec<String>>::new()),
            (Profile::Classic2D, "auto: VBTConfig name")
        );
        assert_eq!(
            detect_profile_from_cmdlines("auto", "Casper Electric", Vec::<Vec<String>>::new()),
            (Profile::Classic2D, "auto: VBTConfig name")
        );
        assert_eq!(
            detect_profile_from_cmdlines(
                "auto",
                "",
                vec![
                    cmd(&["/app/bin/CANService", "-v", "4"]),
                    cmd(&["/app/bin/AppNavi", "-vv:85"]),
                ],
            ),
            (Profile::Classic2D, "auto: -vv:85")
        );
        assert_eq!(
            detect_profile_from_cmdlines(
                "auto",
                "",
                vec![cmd(&["/app/bin/AppHomeScreen", "-pvv:0x55"])],
            ),
            (Profile::Classic2D, "auto: -vv:85")
        );

        // 3. Universal OEM AppNavi CANService `1 <ecCanDBGeneration> 0 <ecoType>` detection
        //    + i30 Sedan N / Elantra (`CN7_PE` / `CN7N_PE`, `-vv:74` / `-pvv:0x12`, Issue #10).
        //    CANService beats VBTConfig name and HMI flags.
        assert_eq!(
            detect_profile_from_cmdlines("auto", "i30 Sedan N", Vec::<Vec<String>>::new()),
            (Profile::Classic2D, "auto: VBTConfig name")
        );
        assert_eq!(
            detect_profile_from_cmdlines("auto", "Elantra", Vec::<Vec<String>>::new()),
            (Profile::Classic2D, "auto: VBTConfig name")
        );
        assert_eq!(
            detect_profile_from_cmdlines(
                "auto",
                "",
                vec![cmd(&["/app/bin/AppProjection", "-vv:74", "-pvv:0x12"])],
            ),
            (Profile::Classic2D, "auto: -pvv:0x12")
        );
        assert_eq!(
            detect_profile_from_cmdlines(
                "auto",
                "Ioniq 5",
                vec![cmd(&["/navi2/Bin/CANService", "1", "0", "0", "0"])],
            ),
            (Profile::Classic2D, "auto: CANService 2D")
        );
        assert_eq!(
            detect_profile_from_cmdlines(
                "auto",
                "Kia",
                vec![cmd(&["/navi/Bin/CANService", "1", "1", "0", "4"])],
            ),
            (Profile::Classic2D, "auto: CANService 2D")
        );
        assert_eq!(
            detect_profile_from_cmdlines(
                "auto",
                "Hyundai",
                vec![cmd(&["/navi2/Bin/CANService", "1", "2", "0", "4"])],
            ),
            (Profile::Gen3, "auto: CANService 3Gen")
        );
        assert_eq!(
            detect_profile_from_cmdlines(
                "auto",
                "Hyundai",
                vec![cmd(&["/navi2/Bin/CANService", "1", "3", "0", "4"])],
            ),
            (Profile::Gen3, "auto: CANService 3Gen")
        );
    }

    #[test]
    fn google_maps_empty_current_list_and_lenient_5201_tlv_fallback_render_cleanly() {
        let mut h = Hud::new_for_car("", "auto", "i30 Sedan N");
        assert_eq!(h.profile, Profile::Classic2D);
        assert!(!h.profile_auto_fallback);

        // Send maneuvers #0 and #1 first (as Google Maps on iOS does at route start).
        let man0 = RouteGuidanceManeuverUpdate {
            display_component_id: Some(0),
            index: Some(0),
            description: None,
            maneuver_type: Some(11),
            after_maneuver_road_name: Some("Alford St".into()),
            distance_between: None,
            distance_between_display: None,
            distance_between_units: None,
            driving_side: Some(1),
            junction_type: Some(0),
            junction_element_angles: Vec::new(),
            exit_angle: None,
            linked_lane_guidance: None,
            exit_info: None,
        }
        .encode();
        let man1 = RouteGuidanceManeuverUpdate {
            display_component_id: Some(0),
            index: Some(1),
            description: None,
            maneuver_type: Some(2),
            after_maneuver_road_name: Some("Alford St".into()),
            distance_between: Some(200),
            distance_between_display: None,
            distance_between_units: None,
            driving_side: Some(1),
            junction_type: Some(0),
            junction_element_angles: Vec::new(),
            exit_angle: None,
            linked_lane_guidance: None,
            exit_info: None,
        }
        .encode();
        h.on_frame(&man0);
        h.on_frame(&man1);

        // Case A: Google Maps sends state=1 with current=[] and no distance yet -> calculating 0x09 on 0x115
        let mut u = RouteGuidanceUpdate::decode(&demo_route()[4].1).unwrap();
        u.state = Some(1);
        u.current_maneuver_list = None;
        u.distance_to_maneuver = None;
        u.destination_name = Some("505 Little Collins St".into());
        h.on_frame(&u.encode());
        let f = h.frames().expect("calculating keep-alive frame");
        assert_eq!(f.can[0], (0x115, [0x09, 0xFF, 0xFF, 0x00, 0xFF, 0xFF, 0xFF, 0xF0]));

        // Case B: Google Maps sends distance_to_maneuver=180 m while still omitting current_maneuver_list ->
        // falls back to maneuver #0 ("Alford St") instead of dropping guidance.
        u.distance_to_maneuver = Some(180);
        h.on_frame(&u.encode());
        let f = h.frames().expect("fallback maneuver #0 frame");
        assert_eq!(f.can[0].0, 0x115);
        assert_eq!(f.can[0].1[0], 0x0D);
        assert_eq!(&f.can[0].1[4..6], &180u16.to_be_bytes());

        // Case C: Once current_maneuver_list=[1] arrives, a subsequent partial 0x5201 with an empty
        // 0-byte current_maneuver_list TLV (`Some(vec![])`) must NOT wipe `r.current`.
        u.current_maneuver_list = Some(1u16.to_be_bytes().to_vec());
        u.distance_to_maneuver = Some(150);
        h.on_frame(&u.encode());
        assert_eq!(h.route.current, vec![1]);
        u.current_maneuver_list = Some(Vec::new());
        u.distance_to_maneuver = Some(120);
        h.on_frame(&u.encode());
        assert_eq!(h.route.current, vec![1]);

        // Case D: Craft a raw 0x5201 frame whose display string ends with a 2-byte UTF-8 NBSP (0xC2 0xA0)
        // WITHOUT a trailing NUL byte (which fails strict iap2-csm `csm_val_decode!(str)` with Error::Utf8)
        // plus a 4-byte u32 time_remaining (which fails strict `u64` scalar length). Lenient fallback
        // recovers all fields cleanly.
        let mut payload = Vec::new();
        iap2_csm::put_param(&mut payload, 1, &[1]); // state = 1
        iap2_csm::put_param(&mut payload, 6, &300u32.to_be_bytes()); // 4-byte time_remaining (not 8-byte u64)
        iap2_csm::put_param(&mut payload, 10, &90u32.to_be_bytes()); // distance_to_maneuver = 90 m
        iap2_csm::put_param(&mut payload, 11, b"90\xc2\xa0m"); // non-NUL-terminated UTF-8 ending in multi-byte char
        let mut raw = Vec::with_capacity(payload.len() + 6);
        raw.extend_from_slice(&0x4040u16.to_be_bytes());
        raw.extend_from_slice(&((payload.len() + 6) as u16).to_be_bytes());
        raw.extend_from_slice(&0x5201u16.to_be_bytes());
        raw.extend_from_slice(&payload);
        assert!(RouteGuidanceUpdate::decode(&raw).is_err(), "strict decoder rejects non-NUL UTF-8 / 4B u64");

        h.on_frame(&raw);
        assert_eq!(h.route.dist_to_maneuver, Some(90));
        assert_eq!(h.route.time_remaining, Some(300));
        let f = h.frames().expect("lenient 0x5201 frame");
        assert_eq!(&f.can[0].1[4..6], &90u16.to_be_bytes());
    }

    #[test]
    fn non_ev_powertrain_flag_detection() {
        let cmd = |parts: &[&str]| parts.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
        assert_eq!(
            detect_non_ev_powertrain_from_cmdlines(vec![cmd(&["/app/bin/AppProjection", "-vv:38", "-et:8"])]),
            None
        );
        assert_eq!(
            detect_non_ev_powertrain_from_cmdlines(vec![cmd(&["/app/bin/AppProjection", "-vv:74", "-et:0"])]),
            Some("-et:0 (ICE)")
        );
        assert_eq!(
            detect_non_ev_powertrain_from_cmdlines(vec![cmd(&["/navi2/Bin/AppNavi", "-et:24"])]),
            Some("-et:24 (HEV)")
        );
        assert_eq!(
            detect_non_ev_powertrain_from_cmdlines(vec![cmd(&["/app/bin/AppHomeScreen", "-et:16"])]),
            Some("-et:16 (PHEV)")
        );
        // Fast-boot race (#44): ApplicationManager (creates /tmp/session_appmgr.env) is running
        // with -et:<N> before iap2bt starts, even before AppHomeScreen / AppProjection spawn.
        assert_eq!(
            detect_non_ev_powertrain_from_cmdlines(vec![cmd(&[
                "/app/bin/ApplicationManager",
                "-cv:12",
                "-vv:18",
                "-et:0",
                "-pvv:0x12",
            ])]),
            Some("-et:0 (ICE)")
        );
    }

    #[test]
    fn arrived_hold_ends_once_without_11s_oscillation_and_resumes_on_new_route() {
        let mut h = Hud::new_for_car("", "2d", "Elantra");
        let mut u = RouteGuidanceUpdate::decode(&demo_route()[4].1).unwrap();
        u.state = Some(2);
        u.distance_to_maneuver = Some(0);
        u.distance_remaining = Some(0);
        let arrived_pkt = u.encode();

        // First arrival update starts HUD guidance with the arrived flag (0x71).
        h.on_frame(&arrived_pkt);
        assert!(h.active);
        assert!(!h.arrived_latched);
        let f = h.frames().expect("arrived frame during 10s hold");
        assert_eq!(f.can[0].1[0], 0x71);

        // Simulate ARRIVED_HOLD (10 s) expiring -> guidance ends cleanly and latches arrival.
        h.arrived_at = Some(Instant::now() - ARRIVED_HOLD - Duration::from_millis(50));
        h.tick();
        assert!(!h.active, "HUD must deactivate after ARRIVED_HOLD");
        assert!(h.arrived_latched, "arrival latch must prevent duplicate state=2 oscillation");

        // Subsequent 1 Hz `state = Some(2)` keepalives from iOS must NOT restart guidance.
        for _ in 0..5 {
            h.on_frame(&arrived_pkt);
            assert!(!h.active, "duplicate post-arrival state=2 must stay quiescent");
            assert!(h.frames().is_none());
        }

        // Starting a new route (`state = Some(1)` or `Some(3)`) immediately clears the latch.
        u.state = Some(3);
        h.on_frame(&u.encode());
        assert!(!h.arrived_latched);
        assert!(h.active);
        assert!(h.frames().is_some());
    }

    #[test]
    fn google_maps_and_apple_maps_multi_maneuver_lists_and_reroute_transitions_stay_in_sync() {
        // 1. Replays Issue #19 (2023 IONIQ 6 AU RHD, driving_side = Some(1), Google Maps on CarPlay):
        //    #0 ProceedToRoute (11), #1 LeftTurn (1), #2 RoundaboutExit3 (+90 deg), #3 RoundaboutExit2 (0 deg),
        //    #4 RightTurn (2), #5 RightTurn (2).
        let gm_man = |i: u16, kind: u8, angle: Option<i16>, road: &str| {
            RouteGuidanceManeuverUpdate {
                display_component_id: Some(0),
                index: Some(i),
                description: None,
                maneuver_type: Some(kind),
                after_maneuver_road_name: Some(road.into()),
                distance_between: None,
                distance_between_display: None,
                distance_between_units: None,
                driving_side: Some(1),
                junction_type: angle.map(|_| 1),
                junction_element_angles: Vec::new(),
                exit_angle: angle,
                linked_lane_guidance: None,
                exit_info: None,
            }
            .encode()
        };
        let gm_upd = |cur: &[u16], to: Option<u32>, state: Option<u8>| {
            let list = (!cur.is_empty()).then(|| {
                cur.iter().flat_map(|v| v.to_be_bytes()).collect::<Vec<u8>>()
            });
            RouteGuidanceUpdate {
                display_component_id: Some(0),
                state,
                maneuver_state: None,
                current_road_name: Some("Approach Rd".into()),
                destination_name: Some("Sydney".into()),
                eta: None,
                time_remaining: Some(300),
                distance_remaining: Some(2000),
                distance_remaining_display: None,
                distance_remaining_units: None,
                distance_to_maneuver: to,
                distance_to_maneuver_display: None,
                distance_to_maneuver_units: None,
                current_maneuver_list: list,
                maneuver_count: Some(6),
                visible_in_app: Some(true),
                lane_guidance_index: None,
                lane_guidance_count: None,
                lane_guidance_shown: Some(false),
                source_name: Some("Google Maps".into()),
                source_supports_route_guidance: Some(true),
                destination_time_zone_offset_minutes: None,
            }
            .encode()
        };

        let mut h = Hud::new_for_car("", "auto", "Ioniq 6");
        assert_eq!(h.profile, Profile::Gen3);
        h.on_frame(&gm_upd(&[], None, Some(3)));
        h.on_frame(&gm_man(0, 11, None, "Start St"));
        h.on_frame(&gm_man(1, 1, None, "Turn 1 Left"));
        h.on_frame(&gm_man(2, 30, Some(90), "Roundabout 1 Right"));
        h.on_frame(&gm_man(3, 29, Some(0), "Roundabout 2 Straight"));
        h.on_frame(&gm_man(4, 2, None, "Turn 4 Right"));
        h.on_frame(&gm_man(5, 2, None, "Turn 5 Right"));

        // At route start `[0, 1]`: skips #0 (ProceedToRoute=11) -> primary is #1 (LeftTurn 0x46, arrow 0x24).
        h.on_frame(&gm_upd(&[0, 1], Some(0), Some(1)));
        let f = h.frames().unwrap();
        assert_eq!(f.can[0], (0x4CC, [0x0D, 0, 0, 0x24, 0, 0, 0, 0]));
        assert_eq!(f.list.as_ref().map(|l| l[..5].to_vec()), Some(vec![0xF2, 0x03, 0x46, 0xC3, 0xC0]));

        // Approaching #1 (`[1, 2]`, 40 m): must show #1 (LeftTurn 40 m), NOT skip ahead to #2!
        h.on_frame(&gm_upd(&[1, 2], Some(40), Some(1)));
        let f = h.frames().unwrap();
        assert_eq!(f.can[0], (0x4CC, [0x0D, 0, 0, 0x24, 40, 0, 0, 0]));
        assert_eq!(f.list.as_ref().map(|l| l[..5].to_vec()), Some(vec![0xF2, 0x03, 0x46, 0xC3, 0xC0]));

        // Approaching #2 (`[2, 3]`, 100 m): must show #2 (LHT clockwise 3D roundabout 0x21 + arrow 0x0C), NOT #3!
        h.on_frame(&gm_upd(&[2, 3], Some(100), Some(1)));
        let f = h.frames().unwrap();
        assert_eq!(f.can[0], (0x4CC, [0x21, 0, 0, 0x0C, 100, 0, 0, 0]));
        assert_eq!(f.list.as_ref().map(|l| l[..5].to_vec()), Some(vec![0xF2, 0x03, 0xC3, 0xC0, 0x43]));

        // Approaching #3 at 500 m (`[3]` -> `[3, 4]` -> `[3]`): must stay on #3 (0xC0 far 500 m) without
        // flickering to #4 (RightTurn 0x43)!
        h.on_frame(&gm_upd(&[3], Some(500), Some(1)));
        assert_eq!(h.frames().unwrap().can[0], (0x4CC, [0xC0, 0, 0, 0xFF, 0xF4, 0x01, 0xF0, 0x00]));
        h.on_frame(&gm_upd(&[3, 4], Some(500), Some(1)));
        let f = h.frames().unwrap();
        assert_eq!(f.can[0], (0x4CC, [0xC0, 0, 0, 0xFF, 0xF4, 0x01, 0xF0, 0x00]));
        assert_eq!(f.list.as_ref().map(|l| l[..5].to_vec()), Some(vec![0xF2, 0x03, 0xC0, 0x43, 0x43]));

        // Transient reroute (`state = 5`) followed by delta `state = 1` (no `current` or `distance` TLV)
        // must resume #3 at 500 m immediately instead of freezing on `0x09` calculating.
        let mut delta_reroute = RouteGuidanceUpdate::decode(&gm_upd(&[], None, Some(5))).unwrap();
        delta_reroute.current_maneuver_list = None;
        delta_reroute.distance_to_maneuver = None;
        h.on_frame(&delta_reroute.encode());
        assert_eq!(h.frames().unwrap().can[0].1[0], 0x0A);

        let mut delta_resume = delta_reroute;
        delta_resume.state = Some(1);
        h.on_frame(&delta_resume.encode());
        assert_eq!(h.frames().unwrap().can[0], (0x4CC, [0xC0, 0, 0, 0xFF, 0xF4, 0x01, 0xF0, 0x00]));

        // 2. Apple Maps compound junction `[4, 5]` (#4 RightTurn 979 m + #5 LeftTurn compound sub-step,
        //    followed 150 m later by #6 LeftTurn): primary turn must be #4 (RightTurn 0x43), NOT #5 (LeftTurn 0x46),
        //    and TBT list next entry must be #6 (150 m).
        let am_man = |i: u16, kind: u8, between: u32| {
            RouteGuidanceManeuverUpdate {
                display_component_id: Some(0),
                index: Some(i),
                description: None,
                maneuver_type: Some(kind),
                after_maneuver_road_name: Some(format!("D{i}")),
                distance_between: Some(between),
                distance_between_display: None,
                distance_between_units: None,
                driving_side: Some(1),
                junction_type: Some(0),
                junction_element_angles: Vec::new(),
                exit_angle: None,
                linked_lane_guidance: None,
                exit_info: None,
            }
            .encode()
        };
        let mut ha = Hud::new_for_car("", "auto", "Ioniq 6");
        ha.on_frame(&am_man(4, 2, 1000)); // RightTurn
        ha.on_frame(&am_man(5, 1, 1000)); // LeftTurn (compound secondary)
        ha.on_frame(&am_man(6, 1, 150));  // LeftTurn 150 m later
        let mut ua = RouteGuidanceUpdate::decode(&demo_route()[4].1).unwrap();
        ua.current_maneuver_list = Some([4u16.to_be_bytes(), 5u16.to_be_bytes()].concat());
        ua.distance_to_maneuver = Some(979);
        ha.on_frame(&ua.encode());
        let fa = ha.frames().unwrap();
        // 979 m -> quantized 980 m (0x03D4 LE = D4 03)
        assert_eq!(fa.can[0], (0x4CC, [0x43, 0, 0, 0xFF, 0xD4, 0x03, 0xF0, 0x00]));
        assert_eq!(fa.list.as_ref().map(|l| l[..5].to_vec()), Some(vec![0xF2, 0x02, 0x43, 0x46, 0x00]));
        assert_eq!(fa.can[1], (0x63E, [0x00, 0x00, 0xD4, 0x03, 0x96, 0x00, 0xFF, 0xFF]));
    }

    #[test]
    fn android_auto_rich_0x8006_and_0x8007_populate_zielinformationen_lanes_and_multistep_list() {
        fn pb_var(out: &mut Vec<u8>, mut v: u64) {
            while v >= 0x80 {
                out.push((v as u8) | 0x80);
                v >>= 7;
            }
            out.push(v as u8);
        }
        fn pb_tag_var(out: &mut Vec<u8>, field: u32, v: u64) {
            pb_var(out, u64::from(field) << 3);
            pb_var(out, v);
        }
        fn pb_tag_bytes(out: &mut Vec<u8>, field: u32, b: &[u8]) {
            pb_var(out, (u64::from(field) << 3) | 2);
            pb_var(out, b.len() as u64);
            out.extend_from_slice(b);
        }
        fn to_hex(b: &[u8]) -> String {
            b.iter().map(|x| format!("{x:02x}")).collect()
        }

        // Build 0x8006 NavigationNotification:
        // - steps[0]: TURN_NORMAL_RIGHT (8) onto "Bahnhofstrasse", 2 lanes (STRAIGHT not rec, STRAIGHT+NORMAL_RIGHT rec)
        // - steps[1]: ROUNDABOUT_ENTER_AND_EXIT_CCW_WITH_ANGLE (35), exit 2, angle 270 (-90 left -> 0x69)
        // - steps[2]: DESTINATION (39) -> 0x71
        // - destinations[0]: "Zürich HB"
        let mut step0 = Vec::new();
        {
            let mut man = Vec::new();
            pb_tag_var(&mut man, 1, 8); // TURN_NORMAL_RIGHT
            pb_tag_bytes(&mut step0, 1, &man);

            // Lane 0: STRAIGHT (1), rec=false
            let mut l0 = Vec::new();
            let mut d0 = Vec::new();
            pb_tag_var(&mut d0, 1, 1);
            pb_tag_var(&mut d0, 2, 0);
            pb_tag_bytes(&mut l0, 1, &d0);
            pb_tag_bytes(&mut step0, 3, &l0);

            // Lane 1: STRAIGHT (1) rec=false + NORMAL_RIGHT (5) rec=true
            let mut l1 = Vec::new();
            let mut d1a = Vec::new();
            pb_tag_var(&mut d1a, 1, 1);
            pb_tag_var(&mut d1a, 2, 0);
            pb_tag_bytes(&mut l1, 1, &d1a);
            let mut d1b = Vec::new();
            pb_tag_var(&mut d1b, 1, 5);
            pb_tag_var(&mut d1b, 2, 1);
            pb_tag_bytes(&mut l1, 1, &d1b);
            pb_tag_bytes(&mut step0, 3, &l1);

            let mut ri = Vec::new();
            pb_tag_bytes(&mut ri, 1, "Bahnhofstrasse".as_bytes());
            pb_tag_bytes(&mut step0, 4, &ri);
        }
        let mut step1 = Vec::new();
        {
            let mut man = Vec::new();
            pb_tag_var(&mut man, 1, 35); // ROUNDABOUT_ENTER_AND_EXIT_CCW_WITH_ANGLE
            pb_tag_var(&mut man, 2, 2);  // exit 2
            pb_tag_var(&mut man, 3, 270); // 180 - 270 = -90 deg (0x69)
            pb_tag_bytes(&mut step1, 1, &man);
        }
        let mut step2 = Vec::new();
        {
            let mut man = Vec::new();
            pb_tag_var(&mut man, 1, 39); // DESTINATION
            pb_tag_bytes(&mut step2, 1, &man);
        }
        let mut dest0 = Vec::new();
        pb_tag_bytes(&mut dest0, 1, "Zürich HB".as_bytes());

        let mut n6 = Vec::new();
        pb_tag_bytes(&mut n6, 1, &step0);
        pb_tag_bytes(&mut n6, 1, &step1);
        pb_tag_bytes(&mut n6, 1, &step2);
        pb_tag_bytes(&mut n6, 2, &dest0);

        // Build 0x8007 NavigationNextTurnDistanceEvent:
        // - step_distance: 650 m (display_text="650", unit=1 METERS)
        // - destination_distances[0]: 12450 m (display_text="12,5", unit=3 KILOMETERS_P1),
        //   eta_text="16:53", time_to_arrival_seconds=900
        let mut n7 = Vec::new();
        {
            let mut td = Vec::new();
            pb_tag_var(&mut td, 1, 650);
            pb_tag_bytes(&mut td, 2, b"650");
            pb_tag_var(&mut td, 3, 1);
            let mut sd = Vec::new();
            pb_tag_bytes(&mut sd, 1, &td);
            pb_tag_var(&mut sd, 2, 45);
            pb_tag_bytes(&mut n7, 1, &sd);

            let mut dtd = Vec::new();
            pb_tag_var(&mut dtd, 1, 12450);
            pb_tag_bytes(&mut dtd, 2, b"12,5");
            pb_tag_var(&mut dtd, 3, 3); // KILOMETERS_P1
            let mut dd = Vec::new();
            pb_tag_bytes(&mut dd, 1, &dtd);
            pb_tag_bytes(&mut dd, 2, b"16:53");
            pb_tag_var(&mut dd, 3, 900);
            pb_tag_bytes(&mut n7, 2, &dd);
        }

        let mut h = Hud::new_for_car("", "auto", "Ioniq 5");
        h.car_tz_file.clear();
        h.now_utc_ms = || (15 * 3600 + 38 * 60) * 1000 + 500; // 15:38 UTC (16:38 CET)
        h.on_aa_nav_packet("S\t1\n");
        h.on_aa_nav_packet(&format!("N6\t{}\n", to_hex(&n6)));
        h.on_aa_nav_packet(&format!("N7\t{}\n", to_hex(&n7)));

        // Legacy T/D arriving afterwards must be ignored once rich 0x8006/0x8007 is active.
        h.on_aa_nav_packet("T\t1\t4\t0\t0\tWrongLegacyRoad\n");

        let f = h.frames().expect("Gen3 rich AA frames");
        // 1. Zielinformationen destination name (0x6E7 F4 UTF-16LE "Zürich HB")
        assert_eq!(f.dest, Some(text_destination("Zürich HB")));
        // 2. Zielinformationen 0x4E8: 12.4 km (12450 m -> whole 12, tenths 4 -> byte0=0x41), ETA 16:53, metric 0x60
        assert_eq!(f.can[3], (0x4E8, [0x41, 16, 53, 0xFF, 12, 0, 0x60, 0]));
        // 3. Multi-step TBT list on 0x6E7 F2: 3 icons [0x43 right, 0x69 roundabout left, 0x71 dest] + "Bahnhofstrasse"
        assert_eq!(f.list, Some(text_list(&[0x43, 0x69, 0x71], "Bahnhofstrasse")));
        // 4. Lane guidance on 0x680/0x681: 2 lanes (lane 0 grey straight, lane 1 highlighted straight+right 0x10/0x12)
        let lanes = f.lanes.expect("Gen3 AA lane guidance");
        assert_eq!(&lanes[..5], &[0xF1, 2, 0, 0x03, 0x05]);
        assert_eq!(&lanes[19..25], &[0x01, 0x00, 0x00, 0x10, 0x12, 0x00]);

        // 5. Fallback ETA via car_tz_file + time_to_arrival_seconds when eta_text is omitted,
        //    plus display_text-only distance `{2: "5,2", 3: 3}` (no field 1 distance_value).
        let tz_tmp = std::env::temp_dir().join(format!("iap2bt-cartz-{}", std::process::id()));
        std::fs::write(&tz_tmp, "60\n").unwrap(); // CET = UTC+60 min
        h.car_tz_file = tz_tmp.to_string_lossy().into_owned();
        let mut n7_no_eta_str = Vec::new();
        {
            let mut dtd = Vec::new();
            pb_tag_bytes(&mut dtd, 2, b"5,2");
            pb_tag_var(&mut dtd, 3, 3); // KILOMETERS_P1 -> 5200 m
            let mut dd = Vec::new();
            pb_tag_bytes(&mut dd, 1, &dtd);
            pb_tag_var(&mut dd, 3, 900); // +15 min from 15:38 UTC + 60 min CET = 16:53!
            pb_tag_bytes(&mut n7_no_eta_str, 2, &dd);
        }
        h.on_aa_nav_packet(&format!("N7\t{}\n", to_hex(&n7_no_eta_str)));
        let _ = std::fs::remove_file(&tz_tmp);
        let f2 = h.frames().unwrap();
        assert_eq!(f2.can[3], (0x4E8, [0x21, 16, 53, 0xFF, 5, 0, 0x60, 0]));

        // 6. Rerouting (0x8003 state=3) shows 0x4CC 0x0A spinner while preserving Zielinformationen destination!
        h.on_aa_nav_packet("S\t3\n");
        let fr = h.frames().unwrap();
        assert_eq!(fr.can[0], (0x4CC, [0x0A, 0xFF, 0xFF, 0x00, 0xFF, 0xFF, 0xFF, 0xF0]));
        assert_eq!(fr.dest, Some(text_destination("Zürich HB")));

        // 7. ETA string parser handles 12h AM/PM (including Android narrow NBSP \u{202f}), 24h, and ISO-8601.
        assert_eq!(parse_eta_hhmm("4:53\u{202f}PM"), Some((16, 53)));
        assert_eq!(parse_eta_hhmm("12:05 AM"), Some((0, 5)));
        assert_eq!(parse_eta_hhmm("12:30 PM"), Some((12, 30)));
        assert_eq!(parse_eta_hhmm("16:53 Uhr"), Some((16, 53)));
        assert_eq!(parse_eta_hhmm("2026-12-24T08:15:00+01:00"), Some((8, 15)));

        // 8. ChargingStationDetails submessage inside NavigationDestination (field 2).
        let mut n6_chg = Vec::new();
        {
            let mut cs = Vec::new();
            // Google Maps on the way to a 300 kW charger, 2026-12-25
            pb_tag_var(&mut cs, 1, 49_203);
            pb_tag_var(&mut cs, 2, 300_000);
            pb_tag_var(&mut cs, 3, u64::MAX); // -1
            let mut dst = Vec::new();
            pb_tag_bytes(&mut dst, 1, b"IONITY Fast Charger");
            pb_tag_bytes(&mut dst, 2, &cs);
            pb_tag_bytes(&mut n6_chg, 2, &dst);
        }
        let parsed = parse_aa_nav_notification(&n6_chg).expect("parse charging destination");
        assert_eq!(parsed.destinations, vec!["IONITY Fast Charger".to_string()]);
        assert_eq!(
            parsed.charging_station,
            Some(AaChargingStation { max_power_kw: Some(300) })
        );

        // 9. Only the next stop counts, with its own time: charger in 10 min, then home in 60 min.
        let mut home = Vec::new();
        pb_tag_bytes(&mut home, 1, b"Home");
        let mut n7_two = Vec::new();
        for secs in [600, 3600] {
            let mut dd = Vec::new();
            pb_tag_var(&mut dd, 3, secs);
            pb_tag_bytes(&mut n7_two, 2, &dd);
        }
        let mut home_first = Vec::new();
        pb_tag_bytes(&mut home_first, 2, &home);
        home_first.extend_from_slice(&n6_chg);
        pb_tag_bytes(&mut n6_chg, 2, &home);
        h.on_aa_nav_packet(&format!("N6\t{}\nN7\t{}\n", to_hex(&n6_chg), to_hex(&n7_two)));
        let want = crate::precond::Charger { kw: 300, secs: Some(600) };
        assert_eq!((h.next_charger(), h.route.time_remaining), (Some(want), Some(3600)));
        h.on_aa_nav_packet(&format!("N6\t{}\n", to_hex(&home_first)));
        assert_eq!(h.next_charger(), None);
        h.on_aa_nav_packet(&format!("N6\t{}\n", to_hex(&n6_chg)));
        assert_eq!(
            h.next_charger(),
            Some(crate::precond::Charger { kw: 300, secs: None }),
            "switching next stop must wait for matching N7 instead of reusing previous stop ETA"
        );
        h.on_aa_nav_packet("S\t2\n");
        assert_eq!(h.next_charger(), None);
    }

    #[test]
    fn rhd_left_hand_traffic_motorway_off_ramp_and_highway_junctions() {
        let mk_man = |i: u16, kind: u8, side: Option<u8>, angle: Option<i16>, between: Option<u32>, road: &str| {
            RouteGuidanceManeuverUpdate {
                display_component_id: Some(0),
                index: Some(i),
                description: None,
                maneuver_type: Some(kind),
                after_maneuver_road_name: Some(road.into()),
                distance_between: between,
                distance_between_display: None,
                distance_between_units: None,
                driving_side: side,
                junction_type: None,
                junction_element_angles: Vec::new(),
                exit_angle: angle,
                linked_lane_guidance: None,
                exit_info: Some("Exit 4".into()),
            }
        };

        // 1. Classic2D (2025 Inster in Ireland, driving_side = Some(1) LHT):
        //    Generic `RampOff` (8) must emit `0xAE` (fork/exit LEFT) far and `0x19` + `0x24` near,
        //    while RHT (`driving_side = Some(0)` or `None` without LHT route) emits `0xAD` + `0x0C`.
        assert_eq!(
            look_for_profile(&mk_man(0, 8, Some(1), None, None, "N52"), Profile::Classic2D),
            Look { code: 0xAE, arrow: 0x24, mode: 0x19 }
        );
        assert_eq!(
            look_for_profile(&mk_man(0, 8, Some(0), None, None, "A3"), Profile::Classic2D),
            Look { code: 0xAD, arrow: 0x0C, mode: 0x19 }
        );
        // Explicit signed `exit_angle` overrides default driving-side assumption (e.g. off-side exit):
        assert_eq!(
            look_for_profile(&mk_man(0, 8, Some(0), Some(-30), None, "Left Exit"), Profile::Classic2D),
            Look { code: 0xAE, arrow: 0x24, mode: 0x19 }
        );
        assert_eq!(
            look_for_profile(&mk_man(0, 8, Some(1), Some(30), None, "Right Exit"), Profile::Classic2D),
            Look { code: 0xAD, arrow: 0x0C, mode: 0x19 }
        );

        // 2. Gen3 far code (`0x42`/`0x47` for MY21+ AR-HUD compatibility, #219) & near-mode arrow direction on generic `RampOff` (8):
        assert_eq!(
            look_for_profile(&mk_man(0, 8, Some(1), None, None, "N52"), Profile::Gen3),
            Look { code: 0x47, arrow: 0x2A, mode: 0x0D }
        );
        assert_eq!(
            look_for_profile(&mk_man(0, 8, Some(0), None, None, "A3"), Profile::Gen3),
            Look { code: 0x42, arrow: 0x06, mode: 0x0D }
        );
        assert_eq!(
            look_for_profile(&mk_man(0, 23, Some(0), None, None, "Ausfahrt 19"), Profile::Gen3),
            Look { code: 0x42, arrow: 0x06, mode: 0x0D }
        );
        assert_eq!(
            look_for_profile(&mk_man(0, 22, Some(0), None, None, "Left Exit"), Profile::Gen3),
            Look { code: 0x47, arrow: 0x2A, mode: 0x0D }
        );

        // 3. Full Inster 2D route with primary `RampOff` (8, `driving_side = None` omitted!) + next
        //    `ChangeHighway` (51, `exit_angle = None`) + later LHT roundabout (`driving_side = Some(1)`):
        //    `route_left_hand()` infers LHT for the whole route, so BOTH `0x115` and `0x49B F2` list
        //    cards render `0xAE` (LEFT) instead of `0xAD` (RIGHT).
        let mut h = Hud::new_for_car("", "auto", "Inster");
        h.on_frame(&mk_man(0, 8, None, None, None, "N52").encode());
        h.on_frame(&mk_man(1, 51, None, None, Some(2000), "M6").encode());
        h.on_frame(&mk_man(2, 28, Some(1), Some(-90), Some(400), "R446").encode());
        let mut u = RouteGuidanceUpdate::decode(&demo_route()[4].1).unwrap();
        u.current_maneuver_list = Some(0u16.to_be_bytes().to_vec());
        u.distance_to_maneuver = Some(4800);
        h.on_frame(&u.encode());
        let f = h.frames().unwrap();
        assert_eq!(f.can[0], (0x115, [0xAE, 0x00, 0x00, 0xFF, 0x00, 0x04, 0x1F, 0xF8]));
        assert_eq!(f.list.as_ref().map(|l| l[..5].to_vec()), Some(vec![0xF2, 0x03, 0xAE, 0xAE, 0xC9]));
    }

    #[test]
    fn blank_display_preserves_route_on_pause_and_stale_and_unknown_dist_is_far() {
        let mut h = Hud::new_with_profile("", Profile::Gen3, "test");
        for (_, frame) in &demo_route()[..5] {
            h.on_frame(frame);
        }
        assert!(h.active && !h.route.maneuvers.is_empty());
        let saved_maneuvers = h.route.maneuvers.len();

        // Paused state (state == 4) blanks display without wiping the maneuver table
        let paused = RouteGuidanceUpdate {
            display_component_id: None,
            state: Some(4),
            maneuver_state: None,
            current_road_name: None,
            destination_name: None,
            eta: None,
            time_remaining: None,
            distance_remaining: None,
            distance_remaining_display: None,
            distance_remaining_units: None,
            distance_to_maneuver: None,
            distance_to_maneuver_display: None,
            distance_to_maneuver_units: None,
            current_maneuver_list: None,
            maneuver_count: None,
            visible_in_app: None,
            lane_guidance_index: None,
            lane_guidance_count: None,
            lane_guidance_shown: None,
            source_name: None,
            source_supports_route_guidance: None,
            destination_time_zone_offset_minutes: None,
        };
        h.on_frame(&paused.encode());
        assert!(!h.active, "state=4 must blank display");
        assert_eq!(h.route.maneuvers.len(), saved_maneuvers, "state=4 must preserve maneuvers");

        // Resuming with delta state=1 restores guidance using preserved maneuver table
        let mut resume = paused;
        resume.state = Some(1);
        h.on_frame(&resume.encode());
        assert!(h.active && h.frames().is_some());

        // Unknown distance while not arrived emits far unknown-distance form (never 0 m "turn now")
        h.route.dist_to_maneuver = None;
        let f_gen3 = h.frames().unwrap();
        assert_eq!(f_gen3.can[0].1[3..8], [0xFF, 0xFF, 0xFF, 0xFF, 0xF0]);
        assert_eq!(f_gen3.can[2].1[7], 0xFF);
        h.profile = Profile::Classic2D;
        let f_2d = h.frames().unwrap();
        assert_eq!(f_2d.can[0].1[3..8], [0xFF, 0xFF, 0xFF, 0xFF, 0xF0]);
        assert_eq!(f_2d.can[1].1[7], 0xFF);
    }

    #[test]
    fn send_full_does_not_mark_sent_and_text_2d_saturating_and_lenient_5202_5204() {
        // VEH-12: when UART channel is full, self.sent must not advance
        let (tx, _rx) = mpsc::sync_channel::<Vec<Out>>(1);
        tx.try_send(Vec::new()).unwrap(); // fill channel
        let mut h = Hud::new_with_profile("", Profile::Gen3, "test");
        h.out = Some(tx);
        for (_, frame) in &demo_route()[..5] {
            h.on_frame(frame);
        }
        assert!(h.out_drops > 0);
        assert!(h.sent.can.is_empty(), "dropped UART write must not advance self.sent");

        // VEH-28: saturating arithmetic on u32::MAX / u64::MAX
        let _ = quantize_small(u32::MAX);
        h.out = None;
        h.now_utc_ms = || u64::MAX;
        h.route.time_remaining = Some(u64::MAX);
        assert!(h.frames().is_some());

        // VEH-29: 2D street TP capped to 72 UTF-16LE bytes (36 code units) + 3 framing bytes = 75 bytes max
        let long = "A".repeat(80);
        let st2d = text_street_2d(&long);
        assert_eq!(st2d.len(), 1 + 72 + 2);
        assert_eq!(st2d[0], 0xF0);

        // LIV-05: lenient_decode_5202 and lenient_decode_5204 recover when strict decode fails
        // (e.g. 4-byte integer for a u16 parameter or invalid UTF-8 byte in an optional string)
        let mut f5202 = vec![0x40, 0x40, 0x00, 0x00, 0x52, 0x02];
        // param 1: index = 3 encoded as 4 bytes (fails strict u16 decode!)
        f5202.extend_from_slice(&[0x00, 0x08, 0x00, 0x01, 0x00, 0x00, 0x00, 0x03]);
        // param 3: maneuver_type = 2 (right)
        f5202.extend_from_slice(&[0x00, 0x05, 0x00, 0x03, 0x02]);
        // param 4: after_maneuver_road_name without trailing NUL
        f5202.extend_from_slice(&[0x00, 0x08, 0x00, 0x04, b'M', b'a', b'i', b'n']);
        let len5202 = f5202.len() as u16;
        f5202[2..4].copy_from_slice(&len5202.to_be_bytes());
        assert!(RouteGuidanceManeuverUpdate::decode(&f5202).is_err());
        let m5202 = lenient_decode_5202(&f5202).expect("lenient 5202");
        assert_eq!(m5202.index, Some(3));
        assert_eq!(m5202.maneuver_type, Some(2));
        assert_eq!(m5202.after_maneuver_road_name.as_deref(), Some("Main"));

        let mut f5204 = vec![0x40, 0x40, 0x00, 0x00, 0x52, 0x04];
        // param 1: index = 1 encoded as 4 bytes (fails strict u16 decode!)
        f5204.extend_from_slice(&[0x00, 0x08, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01]);
        // param 2: lane group with index=0, status=2, angle=0
        let mut grp = Vec::new();
        grp.extend_from_slice(&[0x00, 0x06, 0x00, 0x00, 0x00, 0x00]);
        grp.extend_from_slice(&[0x00, 0x05, 0x00, 0x01, 0x02]);
        grp.extend_from_slice(&[0x00, 0x06, 0x00, 0x02, 0x00, 0x00]);
        let glen = (4 + grp.len()) as u16;
        f5204.extend_from_slice(&glen.to_be_bytes());
        f5204.extend_from_slice(&[0x00, 0x02]);
        f5204.extend_from_slice(&grp);
        // param 3: description without trailing NUL
        f5204.extend_from_slice(&[0x00, 0x08, 0x00, 0x03, b'L', b'a', b'n', b'e']);
        let len5204 = f5204.len() as u16;
        f5204[2..4].copy_from_slice(&len5204.to_be_bytes());
        assert!(LaneGuidanceInformation::decode(&f5204).is_err());
        let m5204 = lenient_decode_5204(&f5204).expect("lenient 5204");
        assert_eq!(m5204.index, Some(1));
        assert_eq!(m5204.lanes.len(), 1);
        assert_eq!(m5204.lanes[0].status, Some(2));
        assert_eq!(m5204.description.as_deref(), Some("Lane"));
    }

    #[test]
    fn apple_maps_ev_charging_stop_drives_precond_charger_and_clears_cleanly() {
        fn put_tlv(buf: &mut Vec<u8>, id: u16, val: &[u8]) {
            let len = (4 + val.len()) as u16;
            buf.extend_from_slice(&len.to_be_bytes());
            buf.extend_from_slice(&id.to_be_bytes());
            buf.extend_from_slice(val);
        }
        fn make_5201(state: Option<u8>, secs: Option<u64>, extra: &[(u16, Vec<u8>)]) -> Vec<u8> {
            let mut f = vec![0x40, 0x40, 0, 0, 0x52, 0x01];
            if let Some(s) = state {
                put_tlv(&mut f, 1, &[s]);
            }
            if let Some(t) = secs {
                put_tlv(&mut f, 6, &t.to_be_bytes());
            }
            for (id, v) in extra {
                put_tlv(&mut f, *id, v);
            }
            let len = f.len() as u16;
            f[2..4].copy_from_slice(&len.to_be_bytes());
            f
        }
        fn connector_group(ctype: u8, volts: Option<u16>, watts: Option<u32>) -> Vec<u8> {
            let mut g = Vec::new();
            put_tlv(&mut g, 0, &[ctype]);
            if let Some(v) = volts {
                put_tlv(&mut g, 1, &v.to_be_bytes());
            }
            if let Some(w) = watts {
                put_tlv(&mut g, 2, &w.to_be_bytes());
            }
            g
        }

        let mut h = Hud::new_for_car("", "3gen", "IONIQ 5");

        // 1. Apple Maps EV stop: type 3 (charging expected), CCS2 (1) 800V 250 kW, arrival 15480 Wh
        let f_dc = make_5201(
            Some(1),
            Some(1200),
            &[
                (22, vec![3]),
                (23, connector_group(4, Some(400), Some(22_000))), // AC Mennekes alongside DC
                (23, connector_group(1, Some(800), Some(250_000))), // CCS2 250 kW
                (24, 15_480u32.to_be_bytes().to_vec()),
            ],
        );
        // Confirm strict iap2-csm RouteGuidanceUpdate::decode accepts unknown params 22..24 without error
        assert!(RouteGuidanceUpdate::decode(&f_dc).is_ok());
        h.on_frame(&f_dc);
        assert_eq!(
            h.next_charger(),
            Some(crate::precond::Charger { kw: 250, secs: Some(1200) })
        );

        // 2. Delta update omitting params 22..24 updates remaining time and keeps the charger
        h.on_frame(&make_5201(None, Some(900), &[]));
        assert_eq!(
            h.next_charger(),
            Some(crate::precond::Charger { kw: 250, secs: Some(900) })
        );

        // 3. AC-only charging stop (Mennekes 11 kW) must NOT trigger DC preconditioning
        h.on_frame(&make_5201(
            Some(1),
            Some(600),
            &[(22, vec![3]), (23, connector_group(4, Some(230), Some(11_000)))],
        ));
        assert_eq!(h.next_charger(), None);

        // 4. DC connector with omitted power field still qualifies at 50 kW floor (type 2 = uncertain)
        h.on_frame(&make_5201(
            Some(1),
            Some(720),
            &[(22, vec![2]), (23, connector_group(1, None, None))],
        ));
        assert_eq!(
            h.next_charger(),
            Some(crate::precond::Charger { kw: 50, secs: Some(720) })
        );

        // 5. Non-charging stop (type 0 unclassified) clears previous charger
        h.on_frame(&make_5201(Some(1), Some(600), &[(22, vec![0])]));
        assert_eq!(h.next_charger(), None);

        // 6. Restore DC charger, then arrive (state 2) -> clears charger
        h.on_frame(&f_dc);
        assert_eq!(
            h.next_charger(),
            Some(crate::precond::Charger { kw: 250, secs: Some(1200) })
        );
        h.on_frame(&make_5201(Some(2), Some(0), &[]));
        assert_eq!(h.next_charger(), None);

        // 7. Restore DC charger, then cancel guidance (state 0) -> clears charger
        h.on_frame(&f_dc);
        assert!(h.next_charger().is_some());
        h.on_frame(&make_5201(Some(0), None, &[]));
        assert_eq!(h.next_charger(), None);

        // 8. Restore DC charger, then CarPlay session ends -> clears charger
        h.on_frame(&f_dc);
        assert!(h.next_charger().is_some());
        h.end("the CarPlay session ended");
        assert_eq!(h.next_charger(), None);

        // 9. Restore DC charger, then Android Auto navigation takes over -> CarPlay charger does not leak
        h.on_frame(&f_dc);
        assert!(h.next_charger().is_some());
        h.on_aa_nav_packet("S\t1\n");
        assert_eq!(h.next_charger(), None);
    }

    #[test]
    fn tbt_onboard_suppresses_uart_and_unlinks_own_while_preserving_next_charger() {
        let dir = std::env::temp_dir().join(format!("iap2bt-tbt-onboard-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let own_path = dir.join("om_hud_own");
        let flag_path = dir.join("tbt_onboard");

        let (tx, rx) = mpsc::sync_channel::<Vec<Out>>(32);
        let mut h = Hud::new("");
        h.out = Some(tx);
        h.own = own_path.to_string_lossy().into_owned();
        h.onboard_tbt_paths = vec![flag_path.to_string_lossy().into_owned()];

        let make_dc_5201 = |secs: u64| -> Vec<u8> {
            let mut cs = Vec::new();
            let mut p = |id: u16, val: &[u8]| {
                cs.extend_from_slice(&((val.len() + 4) as u16).to_be_bytes());
                cs.extend_from_slice(&id.to_be_bytes());
                cs.extend_from_slice(val);
            };
            p(0, &[1]); // DC connector
            p(2, &250_000u32.to_be_bytes()); // 250 kW

            let mut pl = Vec::new();
            let mut add = |id: u16, val: &[u8]| {
                pl.extend_from_slice(&((val.len() + 4) as u16).to_be_bytes());
                pl.extend_from_slice(&id.to_be_bytes());
                pl.extend_from_slice(val);
            };
            add(1, &[1]); // state = Active
            add(6, &secs.to_be_bytes());
            add(9, &400u32.to_be_bytes());
            add(13, &0u16.to_be_bytes()); // maneuver 0
            add(22, &[2]); // stop_type = ChargingStation
            add(23, &cs);
            let len = (6 + pl.len()) as u16;
            let mut f = Vec::with_capacity(len as usize);
            f.extend_from_slice(&[0x40, 0x40]);
            f.extend_from_slice(&len.to_be_bytes());
            f.extend_from_slice(&0x5201u16.to_be_bytes());
            f.extend_from_slice(&pl);
            f
        };

        // 1. Default (phone TBT): sends UART frames, creates om_hud_own, decodes DC charger.
        h.on_frame(&make_dc_5201(1200));
        assert!(rx.try_recv().is_ok(), "expected phone TBT frames on UART");
        assert!(own_path.exists(), "expected om_hud_own to be created");
        assert_eq!(
            h.next_charger(),
            Some(crate::precond::Charger { kw: 250, secs: Some(1200) })
        );
        while rx.try_recv().is_ok() {}

        // 2. Enable tbt_onboard live -> immediately unlinks om_hud_own, emits 0 UART frames
        //    (no blank flash over onboard nav), and still decodes 0x5201 DC charger updates!
        std::fs::write(&flag_path, b"1").unwrap();
        h.onboard_tbt_checked = None;
        h.tick();
        assert!(!own_path.exists(), "tbt_onboard must immediately unlink om_hud_own");
        assert!(rx.try_recv().is_err(), "tbt_onboard must not write any UART frames");
        h.on_frame(&make_dc_5201(900));
        assert!(rx.try_recv().is_err(), "tbt_onboard must suppress subsequent phone TBT writes");
        assert!(!own_path.exists(), "tbt_onboard must not re-create om_hud_own");
        assert_eq!(
            h.next_charger(),
            Some(crate::precond::Charger { kw: 250, secs: Some(900) }),
            "EV battery preconditioning charger decoding must stay live under tbt_onboard"
        );

        // 3. Remove tbt_onboard live -> next tick resumes phone TBT immediately.
        std::fs::remove_file(&flag_path).unwrap();
        h.onboard_tbt_checked = None;
        h.tick();
        assert!(rx.try_recv().is_ok(), "removing tbt_onboard must immediately resume phone TBT");
        assert!(own_path.exists(), "removing tbt_onboard must re-acquire om_hud_own");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn aa_cancel_and_stale_clear_guiding_and_next_charger_even_with_onboard_tbt() {
        let dir = std::env::temp_dir().join(format!("hud-aa-cancel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let tbt_flag = dir.join("tbt_onboard");

        let (tx, _rx) = mpsc::sync_channel::<Vec<Out>>(32);
        let mut hud = Hud::new_with_profile("", Profile::Gen3, "test");
        hud.out = Some(tx);
        hud.onboard_tbt_paths = vec![tbt_flag.to_string_lossy().into_owned()];

        // Build minimal AA NavigationNotification (0x8006) with EV charging station (150 kW = 150000 W)
        // field 2 (destinations): submessage { field 1 (address) = "Ionity", field 2 (charging_station) = { field 2 (rated_power_w) = 150000 } }
        let cs = [0x10u8, 0xf0, 0x93, 0x09]; // field 2 varint 150000 W -> 150 kW
        let mut dest = Vec::new();
        dest.push(0x0a);
        dest.push(6);
        dest.extend_from_slice(b"Ionity");
        dest.push(0x12);
        dest.push(cs.len() as u8);
        dest.extend_from_slice(&cs);
        let mut notif = Vec::new();
        notif.push(0x12);
        notif.push(dest.len() as u8);
        notif.extend_from_slice(&dest);

        // Status=1 (ACTIVE) + charger notification
        hud.on_aa_nav_packet("S\t1\n");
        hud.on_aa_notification(&notif);
        hud.route.aa_next_stop_s = Some(600);
        assert!(hud.is_guiding());
        assert_eq!(
            hud.next_charger(),
            Some(crate::precond::Charger { kw: 150, secs: Some(600) })
        );

        // Explicit cancel via S\t2 (ENDED) clears guiding & next_charger immediately
        hud.on_aa_nav_packet("S\t2\n");
        assert!(!hud.is_guiding());
        assert_eq!(hud.next_charger(), None);

        // Re-start active charger route, then cancel via S\t0 (UNAVAILABLE / empty 0x8003 / disconnect)
        hud.on_aa_nav_packet("S\t1\n");
        hud.on_aa_notification(&notif);
        hud.route.aa_next_stop_s = Some(480);
        assert!(hud.is_guiding());
        assert!(hud.next_charger().is_some());
        hud.on_aa_nav_packet("S\t0\n");
        assert!(!hud.is_guiding());
        assert_eq!(hud.next_charger(), None);

        // Active charger route with tbt_onboard=1: stale > AA_STALE still clears guiding & next_charger
        std::fs::write(&tbt_flag, "1\n").unwrap();
        hud.on_aa_nav_packet("S\t1\n");
        hud.on_aa_notification(&notif);
        hud.route.aa_next_stop_s = Some(480);
        assert!(hud.is_guiding());
        hud.last_rx = Some(Instant::now() - AA_STALE - Duration::from_secs(5));
        assert!(!hud.is_guiding());
        assert_eq!(hud.next_charger(), None);
        hud.tick();
        assert!(!hud.aa_guiding, "tick() must end stale AA route even when tbt_onboard is enabled");
        assert_eq!(hud.next_charger(), None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn active_leg_eta_covers_aa_multistop_carplay_cancel_and_tbt_onboard() {
        let dir = std::env::temp_dir().join(format!("iap2bt-nav-eta-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let tbt_flag = dir.join("tbt_onboard");

        let mut h = Hud::new_with_profile("", Profile::Gen3, "test");
        h.onboard_tbt_paths = vec![tbt_flag.to_string_lossy().into_owned()];
        assert_eq!(h.active_leg_eta(), None);

        fn pb_varint(out: &mut Vec<u8>, mut v: u64) {
            loop {
                let mut b = (v & 0x7f) as u8;
                v >>= 7;
                if v != 0 {
                    b |= 0x80;
                }
                out.push(b);
                if v == 0 {
                    break;
                }
            }
        }
        fn pb_tag_var(out: &mut Vec<u8>, field: u32, v: u64) {
            pb_varint(out, ((field as u64) << 3) | 0);
            pb_varint(out, v);
        }
        fn pb_tag_bytes(out: &mut Vec<u8>, field: u32, payload: &[u8]) {
            pb_varint(out, ((field as u64) << 3) | 2);
            pb_varint(out, payload.len() as u64);
            out.extend_from_slice(payload);
        }
        fn to_hex(b: &[u8]) -> String {
            b.iter().map(|x| format!("{x:02x}")).collect()
        }

        // 1. Android Auto multi-stop route with DC charger stop (first stop = 250 kW charger at
        //    12 min / 15.0 km, final stop = Home at 60 min / 85.0 km), even with tbt_onboard=1.
        std::fs::write(&tbt_flag, "1\n").unwrap();
        let mut n6_chg = Vec::new();
        {
            let mut cs = Vec::new();
            pb_tag_var(&mut cs, 2, 250_000);
            let mut d1 = Vec::new();
            pb_tag_bytes(&mut d1, 1, b"IONITY Fast Charger");
            pb_tag_bytes(&mut d1, 2, &cs);
            let mut d2 = Vec::new();
            pb_tag_bytes(&mut d2, 1, b"Home");
            pb_tag_bytes(&mut n6_chg, 2, &d1);
            pb_tag_bytes(&mut n6_chg, 2, &d2);
        }
        let mut n7_two = Vec::new();
        for (meters, secs) in [(15_000u64, 720u64), (85_000u64, 3600u64)] {
            let mut dist = Vec::new();
            pb_tag_var(&mut dist, 1, meters);
            let mut dd = Vec::new();
            pb_tag_bytes(&mut dd, 1, &dist);
            pb_tag_var(&mut dd, 3, secs);
            pb_tag_bytes(&mut n7_two, 2, &dd);
        }
        h.on_aa_nav_packet(&format!("S\t1\nN6\t{}\nN7\t{}\n", to_hex(&n6_chg), to_hex(&n7_two)));
        assert_eq!(
            h.active_leg_eta(),
            Some(NavEta {
                eta_secs: 720,
                dist_m: 15_000,
                is_charger: true,
                charger_kw: 250,
            })
        );

        // 2. Android Auto non-charger route -> is_charger=false, charger_kw=0, valid ETA + distance
        let mut n6_plain = Vec::new();
        {
            let mut d1 = Vec::new();
            pb_tag_bytes(&mut d1, 1, b"Work");
            pb_tag_bytes(&mut n6_plain, 2, &d1);
        }
        let mut n7_one = Vec::new();
        {
            let mut dist = Vec::new();
            pb_tag_var(&mut dist, 1, 8_400);
            let mut dd = Vec::new();
            pb_tag_bytes(&mut dd, 1, &dist);
            pb_tag_var(&mut dd, 3, 540);
            pb_tag_bytes(&mut n7_one, 2, &dd);
        }
        h.on_aa_nav_packet(&format!("N6\t{}\nN7\t{}\n", to_hex(&n6_plain), to_hex(&n7_one)));
        assert_eq!(
            h.active_leg_eta(),
            Some(NavEta {
                eta_secs: 540,
                dist_m: 8_400,
                is_charger: false,
                charger_kw: 0,
            })
        );
        // Subsequent N6 maneuver update on the same non-charger stop preserves aa_next_stop_s/m
        h.on_aa_nav_packet(&format!("N6\t{}\n", to_hex(&n6_plain)));
        assert_eq!(
            h.active_leg_eta(),
            Some(NavEta {
                eta_secs: 540,
                dist_m: 8_400,
                is_charger: false,
                charger_kw: 0,
            })
        );

        // 3. AA route cancel via S\t0 -> immediately None
        h.on_aa_nav_packet("S\t0\n");
        assert_eq!(h.active_leg_eta(), None);

        // 4. CarPlay 0x5201 EV charger stop vs regular route + state=0 cancel
        let make_5201 = |state: Option<u8>, rem_s: Option<u64>, rem_m: Option<u32>, extra: &[(u16, Vec<u8>)]| {
            let mut f = vec![0x40, 0x40, 0, 0, 0x52, 0x01];
            let push_p = |buf: &mut Vec<u8>, id: u16, val: &[u8]| {
                let len = (4 + val.len()) as u16;
                buf.extend_from_slice(&len.to_be_bytes());
                buf.extend_from_slice(&id.to_be_bytes());
                buf.extend_from_slice(val);
            };
            push_p(&mut f, 0, &0u16.to_be_bytes());
            if let Some(st) = state {
                push_p(&mut f, 1, &[st]);
            }
            if let Some(s) = rem_s {
                push_p(&mut f, 6, &s.to_be_bytes());
            }
            if let Some(m) = rem_m {
                push_p(&mut f, 7, &m.to_be_bytes());
            }
            for (id, v) in extra {
                push_p(&mut f, *id, v);
            }
            let total = f.len() as u16;
            f[2..4].copy_from_slice(&total.to_be_bytes());
            f
        };
        let mut conn_200kw = Vec::new();
        {
            let push_sub = |b: &mut Vec<u8>, id: u16, v: &[u8]| {
                let len = (4 + v.len()) as u16;
                b.extend_from_slice(&len.to_be_bytes());
                b.extend_from_slice(&id.to_be_bytes());
                b.extend_from_slice(v);
            };
            push_sub(&mut conn_200kw, 0, &[1]); // CCS2
            push_sub(&mut conn_200kw, 2, &200_000u32.to_be_bytes());
        }
        h.on_frame(&make_5201(
            Some(1),
            Some(1080),
            Some(22_500),
            &[(22, vec![3]), (23, conn_200kw)],
        ));
        assert_eq!(
            h.active_leg_eta(),
            Some(NavEta {
                eta_secs: 1080,
                dist_m: 22_500,
                is_charger: true,
                charger_kw: 200,
            })
        );
        // Non-charging CarPlay stop -> is_charger=false, charger_kw=0
        h.on_frame(&make_5201(Some(1), Some(900), Some(14_000), &[(22, vec![0])]));
        assert_eq!(
            h.active_leg_eta(),
            Some(NavEta {
                eta_secs: 900,
                dist_m: 14_000,
                is_charger: false,
                charger_kw: 0,
            })
        );
        // CarPlay cancel (state=0) -> immediately None
        h.on_frame(&make_5201(Some(0), None, None, &[]));
        assert_eq!(h.active_leg_eta(), None);
        assert!(h.explicitly_canceled());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn abrp_long_carplay_silence_keeps_eta_counting_down_until_explicit_cancel_or_stale() {
        let make_5201 = |state: Option<u8>, rem_s: Option<u64>, rem_m: Option<u32>| -> Vec<u8> {
            let mut body = Vec::new();
            let push_p = |dst: &mut Vec<u8>, id: u16, val: &[u8]| {
                dst.extend_from_slice(&((val.len() + 4) as u16).to_be_bytes());
                dst.extend_from_slice(&id.to_be_bytes());
                dst.extend_from_slice(val);
            };
            if let Some(s) = state {
                push_p(&mut body, 1, &[s]);
            }
            if let Some(s) = rem_s {
                push_p(&mut body, 6, &(s as u32).to_be_bytes());
            }
            if let Some(m) = rem_m {
                push_p(&mut body, 7, &m.to_be_bytes());
            }
            let mut frame = Vec::with_capacity(6 + body.len());
            frame.extend_from_slice(&[0x40, 0x40]);
            frame.extend_from_slice(&((6 + body.len()) as u16).to_be_bytes());
            frame.extend_from_slice(&0x5201u16.to_be_bytes());
            frame.extend_from_slice(&body);
            frame
        };

        let mut h = Hud::new_with_profile("", Profile::Gen3, "test");
        h.onboard_tbt_paths.clear();

        // ABRP sends 0x5201 with 4008 s remaining and then goes silent for 55 s on a straightaway
        h.on_frame(&make_5201(Some(1), Some(4008), Some(123_000)));
        let t0 = h.last_rx.unwrap();
        assert!(h.is_guiding_at(t0));
        assert!(!h.explicitly_canceled());

        // 55 s later (past old 30 s STALE): still guiding and ETA has ticked down by 55 s
        let t55 = t0 + Duration::from_secs(55);
        assert!(h.is_guiding_at(t55));
        assert_eq!(
            h.active_leg_eta_at(t55),
            Some(NavEta {
                eta_secs: 3953,
                dist_m: 123_000,
                is_charger: false,
                charger_kw: 0,
            })
        );

        // Short remaining ETA clamps cleanly at 0 (never underflows)
        h.on_frame(&make_5201(Some(1), Some(20), Some(400)));
        let t1 = h.last_rx.unwrap();
        assert_eq!(h.active_leg_eta_at(t1 + Duration::from_secs(45)).map(|e| e.eta_secs), Some(0));

        // Past STALE (600 s): expires cleanly
        assert!(!h.is_guiding_at(t1 + STALE + Duration::from_secs(1)));
        assert_eq!(h.active_leg_eta_at(t1 + STALE + Duration::from_secs(1)), None);

        // Link disconnect via end() clears route without setting explicitly_canceled
        h.on_frame(&make_5201(Some(1), Some(900), Some(15_000)));
        h.end("the CarPlay session ended");
        assert!(!h.is_guiding());
        assert!(!h.explicitly_canceled());

        // Cold-reconnect handshake [state=3, state=0, state=3] does not set explicitly_canceled
        h.on_frame(&make_5201(Some(3), None, None));
        h.on_frame(&make_5201(Some(0), None, None));
        assert!(!h.explicitly_canceled());

        // Active route explicitly canceled by phone (state=0) sets explicitly_canceled immediately
        h.on_frame(&make_5201(Some(1), Some(900), Some(15_000)));
        assert!(!h.explicitly_canceled());
        h.on_frame(&make_5201(Some(0), None, None));
        assert!(!h.is_guiding());
        assert_eq!(h.active_leg_eta(), None);
        assert!(h.explicitly_canceled());
    }

    /// 0 m at the turn before the destination is not the arrival: the guidance goes on to the real one.
    #[test]
    fn aa_last_leg_is_not_ended_by_the_zero_of_the_turn_before() {
        fn field(o: &mut Vec<u8>, f: u8, b: &[u8]) {
            o.extend([f << 3 | 2, b.len() as u8]);
            o.extend(b);
        }
        let step = |kind: u8| {
            let (mut s, mut o) = (vec![], vec![]);
            field(&mut s, 1, &[1 << 3, kind]);
            field(&mut o, 1, &s);
            o
        };
        let dist = |m: u32| {
            let (mut s, mut o) = (vec![], vec![]);
            field(&mut s, 1, &[1 << 3, m as u8 & 0x7F | 0x80, (m >> 7) as u8, 3 << 3, 1]);
            field(&mut o, 1, &s);
            o
        };
        let later = |h: &mut Hud| {
            h.arrived_at = h.arrived_at.map(|t| t - ARRIVED_HOLD - Duration::from_secs(1));
            h.tick();
        };
        for p in [Profile::Gen3, Profile::Classic2D] {
            let mut h = Hud::new_with_profile("", p, "test");
            h.onboard_tbt_paths.clear();
            h.on_aa_status(1);
            h.on_aa_notification(&step(8));
            h.on_aa_distance_event(&dist(0));
            h.on_aa_notification(&step(39)); // DESTINATION, still with the old 0 m
            h.on_aa_distance_event(&dist(900));
            later(&mut h);
            assert!(h.active && !h.arrived_latched, "{}: ended 900 m before the destination", p.name());
            h.on_aa_distance_event(&dist(300));
            assert_eq!(h.frames().unwrap().can[0].1[0], 0x71, "{}: destination arrow", p.name());
            h.on_aa_distance_event(&dist(0));
            later(&mut h);
            assert!(!h.active && h.arrived_latched, "{}: the real arrival ends it", p.name());

            // the same with the older messages
            let mut h = Hud::new_with_profile("", p, "test");
            h.onboard_tbt_paths.clear();
            h.on_aa_nav_packet("S\t1\nT\t2\t4\t0\t0\tA\nD\t0\t0\t0\t1\nT\t3\t19\t0\t0\tB\nD\t900\t60\t900000\t1\n");
            later(&mut h);
            assert!(h.active && !h.arrived_latched, "{}: older messages", p.name());
        }
    }

    #[test]
    fn ten_vehicle_matrix_and_late_canservice_upgrade() {
        let cmd = |argv: &[&str]| -> Vec<String> { argv.iter().map(|s| (*s).to_string()).collect() };

        // 1. IONIQ 6 (CE)
        assert_eq!(
            detect_profile_from_cmdlines("auto", "IONIQ 6", vec![
                cmd(&["/app/bin/AppHomeScreen", "-by:0", "-gui:3", "-vv:70", "-dt:4", "-et:8"]),
                cmd(&["/navi/Bin/CANService", "1", "3", "0", "4"]),
            ]).0,
            Profile::Gen3
        );
        // 2. IONIQ 5 (NE)
        assert_eq!(
            detect_profile_from_cmdlines("auto", "IONIQ 5", vec![
                cmd(&["/app/bin/AppHomeScreen", "-by:0", "-gui:3", "-vv:38", "-dt:4", "-et:8"]),
                cmd(&["/navi/Bin/CANService", "1", "2", "0", "4"]),
            ]).0,
            Profile::Gen3
        );
        // 3 & 4. Kia EV6 (CV, built-in Wi-Fi & Wi-Fi-less PCB 12) - -pvv:0x1D must never match 2D
        assert_eq!(
            detect_profile_from_cmdlines("auto", "EV6", vec![
                cmd(&["/app/bin/AppHomeScreen", "-by:1", "-gui:3", "-vv:29", "-pvv:0x1D", "-dt:4", "-et:8"]),
                cmd(&["/navi/Bin/CANService", "1", "3", "0", "4"]),
            ]).0,
            Profile::Gen3
        );
        assert_eq!(
            detect_profile_from_cmdlines("auto", "EV6", vec![
                cmd(&["/app/bin/AppHomeScreen", "-by:1", "-gui:3", "-vv:29", "-pvv:0x1D", "-dt:4", "-et:8"]),
            ]).0,
            Profile::Gen3
        );
        // 5. Hyundai Inster (AX_E)
        assert_eq!(
            detect_profile_from_cmdlines("auto", "Inster", vec![
                cmd(&["/app/bin/AppHomeScreen", "-by:0", "-gui:3", "-vv:85", "-pvv:0x55", "-dt:3", "-et:8"]),
                cmd(&["/navi/Bin/CANService", "1", "1", "0", "4"]),
            ]).0,
            Profile::Classic2D
        );
        // 6. Hyundai Kona Electric 2022-2023 (OS_E_PE)
        assert_eq!(
            detect_profile_from_cmdlines("auto", "Kona", vec![
                cmd(&["/app/bin/AppHomeScreen", "-by:0", "-gui:3", "-vv:36", "-dt:3", "-et:8"]),
                cmd(&["/navi/Bin/CANService", "1", "1", "0", "4"]),
            ]).0,
            Profile::Classic2D
        );
        // 7. Hyundai Tucson 2023 (NX4: -vv:75 -pvv:0x22 -dt:3 -> Gen3 BEFORE and AFTER CANService 1 2 0 0)
        assert_eq!(
            detect_profile_from_cmdlines("auto", "Tucson", vec![
                cmd(&["/app/bin/AppHomeScreen", "-by:0", "-gui:1", "-vv:75", "-pvv:0x22", "-dt:3", "-et:0"]),
            ]).0,
            Profile::Gen3
        );
        assert_eq!(
            detect_profile_from_cmdlines("auto", "Tucson", vec![
                cmd(&["/app/bin/AppHomeScreen", "-by:0", "-gui:1", "-vv:75", "-pvv:0x22", "-dt:3", "-et:0"]),
                cmd(&["/navi/Bin/CANService", "1", "2", "0", "0"]),
            ]).0,
            Profile::Gen3
        );
        // 8. Hyundai Elantra / i30 Sedan (CN7_PE)
        assert_eq!(
            detect_profile_from_cmdlines("auto", "Elantra", vec![
                cmd(&["/app/bin/AppHomeScreen", "-by:0", "-gui:1", "-vv:74", "-pvv:0x12", "-dt:3", "-et:0"]),
                cmd(&["/navi/Bin/CANService", "1", "1", "0", "0"]),
            ]).0,
            Profile::Classic2D
        );
        // 9. Kia Sportage (NQ5)
        assert_eq!(
            detect_profile_from_cmdlines("auto", "Sportage", vec![
                cmd(&["/app/bin/AppHomeScreen", "-by:1", "-gui:1", "-vv:77", "-pvv:0x1A", "-dt:4", "-et:24"]),
                cmd(&["/navi/Bin/CANService", "1", "2", "0", "0"]),
            ]).0,
            Profile::Gen3
        );
        // 10. Genesis (GV60/GV70/G80) + CANService args[2]="4"
        assert_eq!(
            detect_profile_from_cmdlines("auto", "Genesis GV70", vec![
                cmd(&["/app/bin/AppHomeScreen", "-by:2", "-gui:2", "-dt:4", "-et:0"]),
                cmd(&["/navi/Bin/CANService", "1", "4", "0", "4"]),
            ]).0,
            Profile::Gen3
        );
        // 11. Hyundai i30 N Hatchback (PDeN_PE)
        assert_eq!(
            detect_profile_from_cmdlines("auto", "i30 N", vec![
                cmd(&["/app/bin/AppHomeScreen", "-by:0", "-gui:1", "-vv:79", "-pvv:0x0F", "-dt:3", "-et:0"]),
                cmd(&["/navi/Bin/CANService", "1", "0", "0", "0"]),
            ]).0,
            Profile::Classic2D
        );
        // 12. Hyundai i30 petrol 2025-27 EU (PDe_PE2: -vv:79 -pvv:0x0F -> Classic2D before & after CANService)
        assert_eq!(
            detect_profile_from_cmdlines("auto", "i30", vec![
                cmd(&["/app/bin/AppHomeScreen", "-by:0", "-gui:1", "-vv:79", "-pvv:0x0F", "-dt:3", "-et:0"]),
            ]).0,
            Profile::Classic2D
        );
        assert_eq!(
            detect_profile_from_cmdlines("auto", "i30", vec![
                cmd(&["/app/bin/AppHomeScreen", "-by:0", "-gui:1", "-vv:79", "-pvv:0x0F", "-dt:3", "-et:0"]),
                cmd(&["/navi/Bin/CANService", "1", "0", "0", "0"]),
            ]).0,
            Profile::Classic2D
        );
        // 13. Hyundai IONIQ PHEV 2020-21 EU (AE_P_PE: -vv:9 -pvv:0x09 -> Classic2D; bare "Ioniq" must NEVER match Gen3)
        assert_eq!(
            detect_profile_from_cmdlines("auto", "Ioniq", vec![]).0,
            Profile::Unknown,
            "bare VBTConfig name 'Ioniq' (AE_P_PE) must not be misdetected as Gen3"
        );
        assert_eq!(
            detect_profile_from_cmdlines("auto", "Ioniq", vec![
                cmd(&["/app/bin/AppHomeScreen", "-by:0", "-gui:1", "-vv:9", "-pvv:0x09", "-dt:3", "-et:16"]),
            ]).0,
            Profile::Classic2D
        );
        assert_eq!(
            detect_profile_from_cmdlines("auto", "Ioniq", vec![
                cmd(&["/app/bin/AppHomeScreen", "-by:0", "-gui:1", "-vv:9", "-pvv:0x09", "-dt:3", "-et:16"]),
                cmd(&["/navi/Bin/CANService", "1", "0", "0", "3"]),
            ]).0,
            Profile::Classic2D
        );

        // Generic -dt:3 car booted before CANService spawns must upgrade once CANService 1 2 0 0 appears
        let mut h = Hud::new_with_profile("", Profile::Classic2D, "auto: -dt:3");
        h.canservice_confirmed = false;
        h.profile_auto_fallback = true;
        h.redetect_profile_with(vec![
            cmd(&["/app/bin/AppHomeScreen", "-by:0", "-gui:1", "-dt:3", "-et:0"]),
        ]);
        assert_eq!(h.profile, Profile::Classic2D);
        assert!(!h.canservice_confirmed, "must stay unconfirmed until CANService spawns");
        h.redetect_profile_with(vec![
            cmd(&["/app/bin/AppHomeScreen", "-by:0", "-gui:1", "-dt:3", "-et:0"]),
            cmd(&["/navi/Bin/CANService", "1", "2", "0", "0"]),
        ]);
        assert_eq!(h.profile, Profile::Gen3, "CANService 1 2 0 0 must override -dt:3 to Gen3");
        assert!(h.canservice_confirmed);
        assert!(!h.profile_auto_fallback);
    }

    #[test]
    fn aa_distance_before_notification_does_not_latch_rich_nav_and_abrp_unknown_maneuver_renders() {
        let mut h = Hud::new_with_profile("", Profile::Gen3, "test");
        h.onboard_tbt_paths.clear();
        h.on_aa_status(1);

        // 0x8007 arrives while maneuvers is still empty (e.g. 0x8006 absent or delayed)
        // Build minimal 0x8007: field 1 { field 1 { field 1 = 450, field 3 = 1 (meters) } }
        let dist_inner = [0x08u8, 0xC2, 0x03, 0x18, 0x01]; // 450 m
        let mut sd = vec![0x0Au8, dist_inner.len() as u8];
        sd.extend_from_slice(&dist_inner);
        let mut ev = vec![0x0Au8, sd.len() as u8];
        ev.extend_from_slice(&sd);
        h.on_aa_distance_event(&ev);
        assert!(!h.aa_rich_nav, "0x8007 with empty maneuvers must NOT prematurely latch aa_rich_nav");

        // Legacy T\t fallback must still be accepted when aa_rich_nav is false
        h.on_aa_nav_packet("T\t2\t4\t0\t0\tPacific Hwy\n");
        let f = h.frames().expect("legacy T\\t must render");
        assert_ne!(f.can[0].1[0], 0x09, "must not stay stuck on 0x09 Loading");

        // CarAppService (ABRP) 0x8006 with maneuver_type == 0 (UNKNOWN) + road name renders straight 0x41
        let mut h2 = Hud::new_with_profile("", Profile::Gen3, "test");
        h2.onboard_tbt_paths.clear();
        h2.on_aa_status(1);
        // Step: field 1 { field 1 = 0 (UNKNOWN) }, field 4 { field 1 = "A1" }
        let mut step = Vec::new();
        step.extend_from_slice(&[0x0A, 0x02, 0x08, 0x00]); // maneuver_type = 0
        step.extend_from_slice(&[0x22, 0x04, 0x0A, 0x02, b'A', b'1']); // road_name = "A1"
        let mut notif = vec![0x0Au8, step.len() as u8];
        notif.extend_from_slice(&step);
        h2.on_aa_notification(&notif);
        h2.on_aa_distance_event(&ev);
        assert!(h2.aa_rich_nav, "non-empty 0x8006 steps must latch aa_rich_nav");
        let f2 = h2.frames().expect("ABRP maneuver_type=0 step must render");
        assert_eq!(f2.can[0].1[0], 0x41, "ABRP maneuver_type=0 must render straight 0x41, not 0x09");
    }

    #[test]
    fn carplay_highway_survival_no_0x09_ramp_flicker_and_2d_1e7_no_eta() {
        let mut h = Hud::new_with_profile("", Profile::Gen3, "test");
        h.onboard_tbt_paths.clear();
        for (_, frame) in &demo_route()[..5] {
            h.on_frame(frame);
        }
        assert!(h.active && h.route.state == Some(1));

        // 1) Long >600 s Autobahn silence while CarPlay tunnel is alive must NOT blank the HUD
        //    or expire is_guiding() / active_leg_eta() / next_charger() for EV preconditioning.
        h.route.cp_stop = Some(CpChargingStop {
            stop_type: 2,
            is_dc: true,
            max_power_w: 250_000,
            arrival_wh: None,
        });
        h.route.time_remaining = Some(1800);
        h.route.dist_remaining = Some(35_000);
        h.last_rx = Some(Instant::now() - STALE - Duration::from_secs(120));
        h.tick_with_session(true);
        assert!(h.active, "CarPlay state=1 with live tunnel must not blank after 600 s silence");
        assert!(h.frames().is_some());
        assert!(h.is_guiding(), "is_guiding() must stay true past 600 s while CarPlay tunnel is alive");
        assert!(h.active_leg_eta().is_some(), "active_leg_eta() must stay alive past 600 s");
        assert!(h.next_charger().is_some(), "next_charger() must stay alive past 600 s for preconditioning");

        // When tunnel is gone (session_alive=false), stale expiry still blanks & clears guidance
        h.tick_with_session(false);
        assert!(!h.active, "disconnected CarPlay session should expire normally");
        assert!(!h.is_guiding(), "disconnected CarPlay session must expire is_guiding()");

        // 2) 0x5201 advancing current to an index whose 0x5202 has not arrived must keep previous maneuver
        let mut h2 = Hud::new_with_profile("", Profile::Gen3, "test");
        h2.onboard_tbt_paths.clear();
        for (_, frame) in &demo_route()[..5] {
            h2.on_frame(frame);
        }
        let prev_code = h2.frames().unwrap().can[0].1[0];
        assert_ne!(prev_code, 0x09);
        // Send 0x5201 pointing to maneuver 99 before 0x5202(99) arrives
        let ahead = RouteGuidanceUpdate {
            display_component_id: None,
            state: Some(1),
            maneuver_state: None,
            current_road_name: None,
            destination_name: None,
            eta: None,
            time_remaining: None,
            distance_remaining: None,
            distance_remaining_display: None,
            distance_remaining_units: None,
            distance_to_maneuver: Some(800),
            distance_to_maneuver_display: None,
            distance_to_maneuver_units: None,
            current_maneuver_list: Some(vec![0, 99]),
            maneuver_count: None,
            visible_in_app: None,
            lane_guidance_index: None,
            lane_guidance_count: None,
            lane_guidance_shown: None,
            source_name: None,
            source_supports_route_guidance: None,
            destination_time_zone_offset_minutes: None,
        };
        h2.on_frame(&ahead.encode());
        let f_ahead = h2.frames().unwrap();
        assert_ne!(f_ahead.can[0].1[0], 0x09, "must not flash 0x09 Calculating when 0x5201 leads 0x5202");
        assert_eq!(f_ahead.can[0].1[0], prev_code);

        // 3) Classic2D still emits 0x1E7 with 0xFF no-ETA sentinels when time_remaining is None
        h2.profile = Profile::Classic2D;
        h2.route.eta_hhmm = None;
        h2.route.time_remaining = None;
        let f_2d = h2.frames().unwrap();
        let f1e7 = f_2d.can.iter().find(|(id, _)| *id == 0x1E7).expect("0x1E7 must be emitted even without ETA");
        assert_eq!(f1e7.1[1], 0xFF);
        assert_eq!(f1e7.1[2], 0xFF);
    }

    #[test]
    fn driving_side_session_latch_majority_and_rhd_fallback() {
        // 1. Pure freeway route (all driving_side = None) on RHD car falls back to LHT (#50)
        let mut h = Hud::new_with_profile("", Profile::Gen3, "test");
        h.onboard_tbt_paths.clear();
        h.car_rhd_paths.clear();
        h.set_car_rhd(Some(true));

        let g = RouteGuidanceUpdate {
            display_component_id: None,
            state: Some(1),
            maneuver_state: None,
            current_road_name: Some("M1".into()),
            destination_name: Some("Sydney".into()),
            eta: None,
            time_remaining: Some(600),
            distance_remaining: Some(10_000),
            distance_remaining_display: None,
            distance_remaining_units: None,
            distance_to_maneuver: Some(300),
            distance_to_maneuver_display: None,
            distance_to_maneuver_units: None,
            current_maneuver_list: Some(vec![0]),
            maneuver_count: Some(1),
            visible_in_app: None,
            lane_guidance_index: None,
            lane_guidance_count: None,
            lane_guidance_shown: None,
            source_name: Some("Maps".into()),
            source_supports_route_guidance: None,
            destination_time_zone_offset_minutes: None,
        };
        let ramp_off = RouteGuidanceManeuverUpdate {
            display_component_id: None,
            index: Some(0),
            description: None,
            maneuver_type: Some(8), // generic RampOff
            after_maneuver_road_name: Some("Exit 4".into()),
            distance_between: None,
            distance_between_display: None,
            distance_between_units: None,
            driving_side: None, // omitted by Apple Maps on freeway!
            junction_type: None,
            junction_element_angles: Vec::new(),
            exit_angle: None,
            linked_lane_guidance: None,
            exit_info: None,
        };
        h.on_frame(&g.encode());
        h.on_frame(&ramp_off.encode());
        let f = h.frames().expect("Gen3 freeway ramp-off frames");
        let f4cc = f.can.iter().find(|(id, _)| *id == 0x4CC).unwrap().1;
        // Gen3 off_ramp_left = mode 0x0D, arrow 0x2A when near (300 m), code 0x47 when far
        assert_eq!(f4cc[0], 0x0D, "RHD fallback near mode must be 0x0D");
        assert_eq!(f4cc[3], 0x2A, "RHD fallback near arrow must be 0x2A (left exit)");
        let mut g_far = g.clone();
        g_far.distance_to_maneuver = Some(2000);
        h.on_frame(&g_far.encode());
        let f_far = h.frames().expect("Gen3 far freeway ramp-off frames");
        let f4cc_far = f_far.can.iter().find(|(id, _)| *id == 0x4CC).unwrap().1;
        assert_eq!(f4cc_far[0], 0x47, "RHD fallback must emit far off_ramp_left (0x47) on pure freeway route");

        // 2. File-backed RHD fallback (/run/iap2bt/cpaac.rhd)
        let tmp_rhd = std::env::temp_dir().join(format!("hud_rhd_test_{}", std::process::id()));
        std::fs::write(&tmp_rhd, "1\n").unwrap();
        let mut hf = Hud::new_with_profile("", Profile::Classic2D, "test");
        hf.onboard_tbt_paths.clear();
        hf.car_rhd_paths = vec![tmp_rhd.to_string_lossy().into_owned()];
        hf.on_frame(&g_far.encode());
        hf.on_frame(&ramp_off.encode());
        let f2 = hf.frames().expect("2D freeway ramp-off frames");
        let f115 = f2.can.iter().find(|(id, _)| *id == 0x115).unwrap().1;
        let _ = std::fs::remove_file(&tmp_rhd);
        assert_eq!(f115[0], 0xAE, "Classic2D file-backed RHD fallback must emit far off_ramp_left (0xAE)");

        // 3. Session latch across AA TurnEvent maneuvers.clear() (roundabout LHT -> OFF_RAMP UNSPECIFIED)
        let mut haa = Hud::new_with_profile("", Profile::Gen3, "test");
        haa.onboard_tbt_paths.clear();
        haa.car_rhd_paths.clear();
        haa.on_aa_nav_packet("S\t1\nD\t300\t120\t300\t1\nT\t1\t12\t180\t2\tRoundabout\n");
        assert_eq!(haa.session_left_hand, Some(true), "AA LHT roundabout must latch session_left_hand");
        // Subsequent OFF_RAMP with turn_side=0 (UNSPECIFIED) clears maneuvers; session latch preserves LHT
        haa.on_aa_nav_packet("D\t2000\t120\t2000\t1\nT\t0\t8\t0\t0\tM1 Exit\n");
        let faa = haa.frames().expect("AA OFF_RAMP frames");
        let faa4cc = faa.can.iter().find(|(id, _)| *id == 0x4CC).unwrap().1;
        assert_eq!(faa4cc[0], 0x47, "session latch must keep far off_ramp_left (0x47) after AA maneuvers.clear()");
        // Session end clears the latch
        haa.end("test");
        assert_eq!(haa.session_left_hand, None);

        // 4. Majority vote: 2 LHT steps + 1 opposite-side RHT U-turn must not poison route_left_hand()
        let mut r = Route::default();
        for (idx, side) in [(0u16, Some(1u8)), (1, Some(1)), (2, Some(0))] {
            let mut m = ramp_off.clone();
            m.index = Some(idx);
            m.driving_side = side;
            r.maneuvers.insert(idx, m);
        }
        assert_eq!(r.route_left_hand(), Some(true), "majority LHT (2 vs 1) must remain Some(true)");

        // 5. OnRamp (9) respects left_hand when exit_angle is None, keeps straight when Some(0)
        let mut on_ramp = ramp_off.clone();
        on_ramp.maneuver_type = Some(9);
        on_ramp.exit_angle = None;
        assert_eq!(look_for_profile_with_side(&on_ramp, Profile::Gen3, true).code, 0x47);
        assert_eq!(look_for_profile_with_side(&on_ramp, Profile::Gen3, false).code, 0x42);
        on_ramp.exit_angle = Some(0);
        assert_eq!(look_for_profile_with_side(&on_ramp, Profile::Gen3, true).code, 0x41);
    }

    #[test]
    fn right_uturn_3gen_lane_glyphs_carplay_and_aa() {
        // #50: Lucy-verified 3Gen F1 lane glyphs: standalone Right U-turn = 0x22,
        // combined Straight + Right U-turn = (0x10, 0x23) vs Left U-turn 0x05 / (0x09, 0x0A).
        assert_eq!(lane_arrow_for_side(180, false), 0x05, "RHT iAP2 U-turn -> Left 0x05");
        assert_eq!(lane_arrow_for_side(180, true), 0x22, "LHT iAP2 U-turn -> Right 0x22");
        assert_eq!(lane_arrow_for_side(-180, true), 0x22, "LHT iAP2 -180 -> Right 0x22");
        assert_eq!(aa_lane_shape_angle(8), Some(-181));
        assert_eq!(aa_lane_shape_angle(9), Some(181));
        assert_eq!(lane_arrow_for_side(-181, true), 0x05, "AA U_TURN_LEFT stays 0x05 even in LHT");
        assert_eq!(lane_arrow_for_side(181, false), 0x22, "AA U_TURN_RIGHT stays 0x22 even in RHT");

        let lane = |status, angles: &[i16], hi: Option<i16>| LaneInformation {
            index: None,
            status: Some(status),
            angles: angles.to_vec(),
            highlight_angle: hi,
        };
        // LHT CarPlay: lane 0 = active Straight + Right U-turn, lane 1 = inactive Straight + Right U-turn,
        // lane 2 = active standalone Right U-turn.
        let g_cp = LaneGuidanceInformation {
            display_component_id: None,
            index: Some(0),
            lanes: vec![
                lane(2, &[0, 180], Some(180)),
                lane(0, &[0, 180], None),
                lane(1, &[180], Some(180)),
            ],
            description: None,
        };
        let m_lht = lanes_msg_for_side(&g_cp, true);
        assert_eq!(&m_lht[..6], &[0xF1, 3, 0, 0x05, 0x0F, 0x01]);
        assert_eq!(&m_lht[19..28], &[0x10, 0x23, 0x00, 0x10, 0x23, 0x00, 0x22, 0x00, 0x00]);

        // RHT CarPlay with the exact same iAP2 angles stays Left U-turn (0x09/0x0A and 0x05).
        let m_rht = lanes_msg_for_side(&g_cp, false);
        assert_eq!(&m_rht[19..28], &[0x09, 0x0A, 0x00, 0x09, 0x0A, 0x00, 0x05, 0x00, 0x00]);

        // Android Auto GAL explicit U_TURN_RIGHT (181) vs U_TURN_LEFT (-181)
        let g_aa = LaneGuidanceInformation {
            display_component_id: None,
            index: Some(0),
            lanes: vec![
                lane(1, &[0, 181], Some(181)),
                lane(1, &[181], Some(181)),
                lane(0, &[0, -181], None),
            ],
            description: None,
        };
        let m_aa = lanes_msg_for_side(&g_aa, false);
        assert_eq!(&m_aa[..6], &[0xF1, 3, 0, 0x05, 0x01, 0x0F]);
        assert_eq!(&m_aa[19..28], &[0x10, 0x23, 0x00, 0x22, 0x00, 0x00, 0x09, 0x0A, 0x00]);
    }
}
