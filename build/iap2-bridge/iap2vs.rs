// iap2vs - answers the iPhone's vehicle-state requests (CarPlay climate, Car Page telemetry &
// controls, Car Volume sliders, and Car Notices) on the Gen5W_L head unit.
//
// The shim (vendor/cpaac.c) terminates the phone's two vehicle-state data streams and passes each
// message here over a FIFO; LIVI's VehicleState answers it (configResponse, registerResponse,
// writeResponse, updateNotify) and the answers go back over a second FIFO.
//
// Read-only by default: climate, seats, battery/range/temperature/odometer telemetry, and the car's
// audio volumes are shown in CarPlay, while taps/sliders snap back to the car's real values (except
// screen navigation buttons like "Car home screen" or Installed IONIQ Tools).
// Only when <allow> says "temp" or "all" (read dynamically, so removing it stops commands at once)
// do climate / steering-wheel / volume writes reach the car.
//
// Built by gen_vspi.sh against LIVI's own source at the pinned revision, as a process of its own so
// that a fault here cannot take the Bluetooth bridge (iap2bt) down.
// Based on LIVI by Lasse Heitgres (https://github.com/f-io/LIVI), GPL-3.0-or-later.
//
//   iap2vs describe [<driver> <passenger>] [<allow>]
//   iap2vs run <up> <down> [<copy> [<allow> <sender> [<info> <seats> [<kept> [<notice_fifo>]]]]]
//   iap2vs call <11 bytes>
//   iap2vs decode <ID#hex>...
#![allow(dead_code, unused_imports, unused_variables)]
mod bplist;
mod climate_can;
mod climate_cmd;
mod drive;
mod image_archive;
mod opack;
mod radio;
mod radio_logo;
mod ui_sync;
mod vehicle_state;
mod volume;

use climate_cmd::{
    Allowed, Commands, Frame, deliver, deliver_pair, hex, parse_hex_frame, request_initial,
    wheel_heat_press,
};
use serde_json::{Map, Value, json};
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::Path;
use std::sync::mpsc::{RecvTimeoutError, Sender, SyncSender, channel, sync_channel};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use vehicle_state::{
    RadioCommand,
    ClusterContent, Engines, HistoryEntry, Lane, Notice, RowKind, Rpm, SettingRow, VehicleState,
};

macro_rules! vs_log {
    ($($a:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout().lock(), $($a)*);
    }};
}

/// ['V' 'S' lane 0][session tag u32 BE][length u32 BE], then the OPACK message (both directions).
/// The answer repeats the tag: the shim drops answers to a session that is gone.
const HEADER: usize = 12;
const MAX_MESSAGE: usize = 4 * 1024 * 1024;
const HISTORY_MAX: usize = 10;
const FOLLOWED_CACHE_PATH: &str = "/run/iap2bt/vs-followed";

fn save_followed_for_tag(path: &str, tag: u32, iids: &[i64]) {
    if iids.is_empty() {
        return;
    }
    let mut s = format!("{tag:08x}");
    for iid in iids {
        s.push(' ');
        s.push_str(&iid.to_string());
    }
    s.push('\n');
    let _ = replace(path, s.as_bytes());
}

fn load_followed_for_tag(path: &str, tag: u32) -> Option<Vec<i64>> {
    let raw = std::fs::read_to_string(path).ok()?;
    parse_followed_for_tag(&raw, tag)
}

fn parse_followed_for_tag(raw: &str, tag: u32) -> Option<Vec<i64>> {
    let mut it = raw.split_whitespace();
    let saved_tag = u32::from_str_radix(it.next()?, 16).ok()?;
    if saved_tag != tag {
        return None;
    }
    let iids: Vec<i64> = it.filter_map(|t| t.parse::<i64>().ok()).collect();
    (!iids.is_empty()).then_some(iids)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum Lang {
    #[default]
    En,
    De,
    Fr,
    It,
    Sv,
    Tr,
    Pl,
    Es,
    Sk,
    Da,
}

impl Lang {
    fn parse(raw: &str) -> Option<Self> {
        let code = raw.trim().to_ascii_lowercase();
        let code = code.strip_prefix("lang=").unwrap_or(&code).trim();
        match code {
            "de" | "de_de" | "de-de" | "deutsch" | "german" => Some(Self::De),
            "fr" | "fr_fr" | "fr-fr" | "francais" | "français" | "french" => Some(Self::Fr),
            "it" | "it_it" | "it-it" | "italiano" | "italian" => Some(Self::It),
            "sv" | "sv_se" | "sv-se" | "svenska" | "swedish" => Some(Self::Sv),
            "tr" | "tr_tr" | "tr-tr" | "turkce" | "türkçe" | "turkish" => Some(Self::Tr),
            "pl" | "pl_pl" | "pl-pl" | "polski" | "polish" => Some(Self::Pl),
            "es" | "es_es" | "es-es" | "espanol" | "español" | "spanish" => Some(Self::Es),
            "sk" | "sk_sk" | "sk-sk" | "slovenčina" | "slovencina" | "slovensky" | "slovak" => Some(Self::Sk),
            "da" | "da_dk" | "da-dk" | "dansk" | "danish" => Some(Self::Da),
            "en" | "en_us" | "en-us" | "en_gb" | "en-gb" | "english" => Some(Self::En),
            _ => None,
        }
    }

    fn code(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::De => "de",
            Self::Fr => "fr",
            Self::It => "it",
            Self::Sv => "sv",
            Self::Tr => "tr",
            Self::Pl => "pl",
            Self::Es => "es",
            Self::Sk => "sk",
            Self::Da => "da",
        }
    }
}

fn detect_lang() -> Lang {
    if let Ok(env_l) = std::env::var("IAP2VS_LANG")
        && let Some(l) = Lang::parse(&env_l)
    {
        return l;
    }
    if let Ok(raw) = std::fs::read_to_string("/rw_data/om/iap2/lang.conf") {
        for line in raw.lines() {
            if let Some(l) = Lang::parse(line) {
                return l;
            }
        }
    }
    if let Ok(raw) = std::fs::read_to_string("/rw_data/ioniqapp/settings.conf") {
        for line in raw.lines() {
            let line = line.trim();
            if let Some(rest) = line.strip_prefix("LANG=")
                && let Some(l) = Lang::parse(rest)
            {
                return l;
            }
        }
    }
    Lang::En
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Profile {
    vehicle_name: String,
    is_ev: bool,
    is_2d: bool,
    rhd: bool,
    ultra: bool,
    /// the "Apps" style: Climate and Vehicle apps without the Ultra theme
    apps: bool,
    lang: Lang,
    seats: [u8; 2],
    rear_seats: [u8; 2],
    cmd_all: bool,
    /// the car's FM tuner in the Radio app (opt-in)
    radio: bool,
    /// IONIQ Tools writes drive data at the moment (drive.rs)
    drive: bool,
    precond_script: Option<String>,
    sli_script: Option<String>,
    tools_script: Option<String>,
}

fn parse_bool_flag(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" | "rhd" => Some(true),
        "0" | "false" | "no" | "off" | "lhd" => Some(false),
        _ => None,
    }
}

fn detect_rhd() -> bool {
    if let Ok(ov) = std::fs::read_to_string("/rw_data/om/iap2/rhd")
        && let Some(b) = parse_bool_flag(&ov)
    {
        return b;
    }
    if let Ok(live) = std::fs::read_to_string("/run/iap2bt/cpaac.rhd")
        && let Some(b) = parse_bool_flag(&live)
    {
        let cached = if b { "1\n" } else { "0\n" };
        if Path::new("/rw_data/om/iap2").is_dir()
            && std::fs::read_to_string("/rw_data/om/iap2/vs_rhd").ok().as_deref() != Some(cached)
        {
            let _ = replace("/rw_data/om/iap2/vs_rhd", cached.as_bytes());
        }
        return b;
    }
    if let Ok(saved) = std::fs::read_to_string("/rw_data/om/iap2/vs_rhd")
        && let Some(b) = parse_bool_flag(&saved)
    {
        return b;
    }
    if let Ok(ver) = std::fs::read_to_string("/etc/version.txt")
        && ver.to_ascii_uppercase().contains(".AUS.")
    {
        return true;
    }
    false
}

fn detect_split_screen() -> bool {
    if Path::new("/run/iap2bt/cpaac.ultra.split_force").exists()
        || Path::new("/rw_data/om/iap2/ultra_split_force").exists()
    {
        return false;
    }
    if let Ok(live) = std::fs::read_to_string("/run/iap2bt/cpaac.split")
        && let Some(b) = parse_bool_flag(&live)
    {
        let cached = if b { "1\n" } else { "0\n" };
        if Path::new("/rw_data/om/iap2").is_dir()
            && std::fs::read_to_string("/rw_data/om/iap2/vs_split").ok().as_deref() != Some(cached)
        {
            let _ = replace("/rw_data/om/iap2/vs_split", cached.as_bytes());
        }
        return b;
    }
    if let Ok(saved) = std::fs::read_to_string("/rw_data/om/iap2/vs_split")
        && let Some(b) = parse_bool_flag(&saved)
    {
        return b;
    }
    false
}

/// Resolve `(ultra, apps)` given the user's configured style and whether Hyundai Split-Screen
/// (`widthPixels <= 1360`, e.g. `1280x720`) is active (#74):
/// Apple's `44C9FA31EC` CarPlay Ultra theme hardcodes `Center_Display` as `[1920, 720]` with
/// `hasDualStatusBar = true`, so when Split-Screen is open we automatically step `Ultra` down to
/// single-display `Apps` mode (`(false, true)`) — keeping `Climate` & `Vehicle` apps + Car Page
/// comfort controls while letting CarPlay adapt cleanly to `1280x720` with the Side dock and zero
/// Bluetooth re-pairing.
fn resolve_style_flags(vs_classic: bool, raw_ultra: bool, raw_apps: bool, split: bool) -> (bool, bool) {
    if vs_classic {
        (false, false)
    } else if raw_ultra {
        if split {
            (false, true)
        } else {
            (true, false)
        }
    } else if raw_apps {
        (false, true)
    } else {
        (false, false)
    }
}

fn raw_ultra_configured() -> bool {
    if std::env::var("IAP2VS_ULTRA").ok().as_deref() == Some("1") {
        return true;
    }
    if Path::new("/rw_data/om/iap2/vs_classic").exists() {
        return false;
    }
    if Path::new("/run/iap2bt").is_dir() && Path::new("/run/iap2bt/cpaac.ids").exists() {
        return Path::new("/run/iap2bt/cpaac.ultra").exists()
            && !Path::new("/run/iap2bt/cpaac.ultra.backoff").exists();
    }
    Path::new("/rw_data/om/iap2/vs_ultra").exists()
}

fn raw_apps_configured() -> bool {
    if Path::new("/rw_data/om/iap2/vs_classic").exists() {
        return false;
    }
    if Path::new("/run/iap2bt").is_dir() && Path::new("/run/iap2bt/cpaac.ids").exists() {
        return Path::new("/run/iap2bt/cpaac.apps").exists()
            && !Path::new("/run/iap2bt/cpaac.ultra.backoff").exists();
    }
    Path::new("/rw_data/om/iap2/vs_apps").exists()
}

fn detect_ultra_and_apps() -> (bool, bool) {
    resolve_style_flags(
        Path::new("/rw_data/om/iap2/vs_classic").exists(),
        raw_ultra_configured(),
        raw_apps_configured(),
        detect_split_screen(),
    )
}

fn detect_vehicle_dark() -> Option<bool> {
    if let Ok(raw) = std::fs::read_to_string("/run/iap2bt/cpaac.theme") {
        let t = raw.trim().to_ascii_lowercase();
        let m = t.strip_prefix("theme=").unwrap_or(&t);
        match m {
            "sensor" | "stock" => return None,
            "dark" | "night" => return Some(true),
            "light" | "day" => return Some(false),
            _ => {}
        }
    }
    if Path::new("/tmp/GUI_THEME_NIGHT").exists() {
        return Some(true);
    }
    if Path::new("/tmp/GUI_THEME_DAY").exists() {
        return Some(false);
    }
    None
}

fn is_hmi_launch_prog(prog: &str) -> bool {
    prog.ends_with("ApplicationManager")
        || prog.ends_with("AppHomeScreen")
        || prog.ends_with("AppVH")
        || prog.ends_with("AppProjection")
        || prog.ends_with("BluetoothHMI")
        || prog.ends_with("AppNavi")
        || prog.ends_with("AppMain")
        || prog.ends_with("AppSetup")
        || prog.ends_with("AppInfo")
        || prog.ends_with("micommanager")
}

/// Extract powertrain (`non_ev`: `-et:<N>` where `8` = EV, `0` = ICE, `16`/`24` = PHEV/HEV) and
/// CAN platform generation (`can_2d`: `CANService <arg1> 0 ...` = `VH_SecondeLowCanParser`, or
/// `-dt:3` vs `-dt:4` when `CANService` has not been seen yet) from one `/proc/<pid>/cmdline`.
/// Note: `-pvv:` is `AppLauncher`'s sequential Parent Vehicle Code (`0x12` = Elantra `CN7`,
/// `0x1D` = Kia EV6 `3DHigh`, `0x22` = Tucson `2D`, `0x26` = IONIQ 5 `3DHigh`) and MUST NOT be
/// bit-shifted to infer `2D`.
fn parse_oem_cmdline(
    args: &[&str],
    non_ev: &mut Option<bool>,
    can_2d: &mut Option<bool>,
    saw_canservice: &mut bool,
) {
    let Some(&prog) = args.first() else { return };
    if prog.ends_with("CANService") {
        // our own helper runs under this name too ("CANService call-pair 120 ..."): the car's has numbers only
        if !args.get(1).is_some_and(|a| a.trim().parse::<u32>().is_ok()) {
            return;
        }
        if let Some(gen_arg) = args.get(2)
            && let Ok(gen_id) = gen_arg.trim().parse::<u32>()
        {
            // AppVH [0x84e404] & CANService argv[2]: 0 = SecondeLow (2D), 1 = ThirdLow,
            // 2 = ThirdHigh (IONIQ 5/EV6), 3 = ThirdExtend (IONIQ 6).
            *can_2d = Some(gen_id == 0);
            *saw_canservice = true;
        }
        return;
    }
    if !is_hmi_launch_prog(prog) {
        return;
    }
    for arg in &args[1..] {
        if let Some(et_str) = arg.strip_prefix("-et:")
            && let Ok(et) = et_str.trim().parse::<u32>()
        {
            *non_ev = Some(et != 8);
        } else if !*saw_canservice
            && can_2d.is_none()
            && let Some(dt_str) = arg.strip_prefix("-dt:")
            && let Ok(dt) = dt_str.trim().parse::<u32>()
        {
            if dt == 3 {
                *can_2d = Some(true);
            } else if dt == 4 {
                *can_2d = Some(false);
            }
        }
    }
}

fn persist_if_changed(path: &str, val: &str) {
    if std::fs::read_to_string(path).ok().as_deref().map(str::trim) == Some(val) {
        return;
    }
    if let Some(parent) = Path::new(path).parent()
        && parent.is_dir()
    {
        let _ = std::fs::write(path, format!("{val}\n"));
    }
}

fn scan_oem_platform() -> (Option<bool>, Option<bool>) {
    let mut non_ev = None;
    let mut can_2d = None;
    let mut saw_canservice = false;
    if let Ok(entries) = std::fs::read_dir("/proc") {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(s) = name.to_str() else { continue };
            if !s.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            let Ok(raw) = std::fs::read(entry.path().join("cmdline")) else {
                continue;
            };
            if raw.is_empty() {
                continue;
            }
            let args: Vec<&str> = raw
                .split(|&b| b == 0)
                .filter_map(|p| std::str::from_utf8(p).ok())
                .filter(|p| !p.is_empty())
                .collect();
            parse_oem_cmdline(&args, &mut non_ev, &mut can_2d, &mut saw_canservice);
        }
    }
    if let Some(ne) = non_ev {
        persist_if_changed("/rw_data/om/iap2/vs_et", if ne { "0" } else { "8" });
    } else {
        for p in ["/rw_data/om/iap2/vs_et", "/rw_data/ioniqapp/vehicle_et"] {
            if let Ok(raw) = std::fs::read_to_string(p)
                && let Ok(et) = raw.trim().parse::<u32>()
            {
                non_ev = Some(et != 8);
                break;
            }
        }
    }
    if let Some(is2d) = can_2d {
        persist_if_changed("/rw_data/om/iap2/vs_2d", if is2d { "1" } else { "0" });
    } else if let Ok(raw) = std::fs::read_to_string("/rw_data/om/iap2/vs_2d") {
        match raw.trim() {
            "1" | "true" => can_2d = Some(true),
            "0" | "false" => can_2d = Some(false),
            _ => {}
        }
    }
    (non_ev, can_2d)
}

/// The parent vehicle code (`-pvv:0x1A`) that AppLauncher gives one of the unit's own programs
fn parse_vehicle_code(args: &[&str]) -> Option<String> {
    if !is_hmi_launch_prog(args.first()?) {
        return None;
    }
    let code = args[1..].iter().find_map(|a| a.strip_prefix("-pvv:"))?.trim();
    code.strip_prefix("0x").is_some_and(|h| u32::from_str_radix(h, 16).is_ok()).then(|| code.to_string())
}

/// the vehicle code of this unit now, None while none of its own programs runs
fn running_vehicle_code() -> Option<String> {
    std::fs::read_dir("/proc").ok()?.flatten().filter(|e| e.file_name().to_str().is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()))).find_map(|e| {
        let raw = std::fs::read(e.path().join("cmdline")).ok()?;
        let args: Vec<&str> = raw.split(|&b| b == 0).filter_map(|p| std::str::from_utf8(p).ok()).filter(|p| !p.is_empty()).collect();
        parse_vehicle_code(&args)
    })
}

/// A Kia Sportage NQ5 with firmware 260319: only there the climate is read and commanded its way (climate_can.rs).
/// The code is kept for a start before those programs run; `wait`: only the very first start has to wait for them.
fn detect_nq5_260319(wait: bool) -> bool {
    const KEPT: &str = "/rw_data/om/iap2/vs_pvv";
    if !std::fs::read_to_string("/etc/version.txt").is_ok_and(|v| climate_can::is_260319(&v)) {
        return false;
    }
    let until = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(code) = running_vehicle_code() {
            persist_if_changed(KEPT, &code);
            return climate_can::is_nq5(&code);
        }
        if let Ok(code) = std::fs::read_to_string(KEPT) {
            return climate_can::is_nq5(&code);
        }
        if !wait || Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

fn detect_ioniqapp_vehicle_override() -> Option<bool> {
    let text = std::fs::read_to_string("/rw_data/ioniqapp/settings.conf").ok()?;
    for line in text.lines() {
        let line = line.trim();
        if let Some((k, v)) = line.split_once('=')
            && k.trim().eq_ignore_ascii_case("vehicle")
        {
            match v.trim().to_ascii_lowercase().as_str() {
                "ev" | "electric" => return Some(false), // non_ev = false
                "other" | "ice" | "hev" | "phev" | "non_ev" => return Some(true), // non_ev = true
                _ => {}
            }
        }
    }
    None
}

fn detect_non_ev_powertrain() -> bool {
    if let Some(override_non_ev) = detect_ioniqapp_vehicle_override() {
        return override_non_ev;
    }
    scan_oem_platform().0.unwrap_or(false)
}

fn detect_vehicle_name_and_2d() -> (String, bool) {
    let (_, can_2d) = scan_oem_platform();
    let mut hud_override: Option<bool> = None;
    let mut conf_ssid = String::new();
    for conf_path in ["/run/iap2bt/iap2bt.conf", "/rw_data/om/b/iap2bt.conf", "/rw_data/om/iap2/extra.conf"] {
        let Ok(text) = std::fs::read_to_string(conf_path) else {
            continue;
        };
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with('#') {
                continue;
            }
            if let Some((k, v)) = line.split_once('=') {
                let (k, v) = (k.trim(), v.trim().trim_matches('"'));
                if k == "hud_profile" {
                    if v.eq_ignore_ascii_case("2d") {
                        hud_override = Some(true);
                    } else if v.eq_ignore_ascii_case("3gen") {
                        hud_override = Some(false);
                    }
                } else if k == "ssid" && !v.is_empty() && conf_ssid.is_empty() {
                    conf_ssid = v.to_string();
                }
            }
        }
    }
    let fallback_2d = hud_override.or(can_2d).unwrap_or(false);
    if !conf_ssid.is_empty() {
        let up = conf_ssid.to_ascii_uppercase();
        if up.contains("IONIQ6") || up.contains("IONIQ 6") || up.contains("IONIQ-6") {
            return ("IONIQ 6".into(), hud_override.unwrap_or(false));
        }
        if up.contains("IONIQ5") || up.contains("IONIQ 5") || up.contains("IONIQ-5") {
            return ("IONIQ 5".into(), hud_override.unwrap_or(false));
        }
        if up.contains("INSTER") || up.contains("CASPER") {
            return ("Hyundai Inster".into(), hud_override.unwrap_or(true));
        }
        if up.contains("EV6") {
            return ("Kia EV6".into(), hud_override.unwrap_or(false));
        }
        if up.contains("ELANTRA") || up.contains("CN7") || up.contains("AVANTE") || up.contains("I30") {
            return ("Hyundai Elantra".into(), hud_override.unwrap_or(true));
        }
        if up.contains("KONA") {
            return ("Hyundai Kona".into(), fallback_2d);
        }
        if up.contains("NIRO") {
            return ("Kia Niro".into(), fallback_2d);
        }
    }
    if let Ok(vbt) = std::fs::read_to_string("/app/data/vbt/VBTConfig.json") {
        let up = vbt.to_ascii_uppercase();
        if up.contains("IONIQ 6") || up.contains("CE_E") {
            return ("IONIQ 6".into(), hud_override.unwrap_or(false));
        }
        if up.contains("IONIQ 5") || up.contains("NE_E") {
            return ("IONIQ 5".into(), hud_override.unwrap_or(false));
        }
        if up.contains("INSTER") || up.contains("AX1") {
            return ("Hyundai Inster".into(), hud_override.unwrap_or(true));
        }
        if up.contains("EV6") || up.contains("CV_E") {
            return ("Kia EV6".into(), hud_override.unwrap_or(false));
        }
        if up.contains("ELANTRA") || up.contains("AVANTE") || up.contains("CN7") || up.contains("I30") {
            return ("Hyundai Elantra".into(), hud_override.unwrap_or(true));
        }
    }
    ("Vehicle".into(), fallback_2d)
}

fn find_existing(paths: &[&str]) -> Option<String> {
    paths
        .iter()
        .find(|p| Path::new(p).is_file())
        .map(|p| (*p).to_string())
}

fn precond_running() -> bool {
    for pid_path in ["/run/ioniqapp/precond.pid", "/rw_data/ioniqapp/run/precond.pid", "/run/om_precond.pid"] {
        if let Ok(raw) = std::fs::read_to_string(pid_path)
            && let Ok(pid) = raw.trim().parse::<u32>()
            && pid > 1
            && Path::new(&format!("/proc/{pid}")).exists()
        {
            return true;
        }
    }
    false
}

fn sli_mode_enabled_text(raw: Option<&str>) -> bool {
    raw.map(str::trim)
        .is_some_and(|s| !s.is_empty() && !s.eq_ignore_ascii_case("off"))
}

fn sli_mode_enabled() -> bool {
    let raw = std::fs::read_to_string("/rw_data/ioniqapp/sli_mode").ok();
    sli_mode_enabled_text(raw.as_deref())
}

impl Profile {
    fn detect(allow_path: Option<&str>) -> Self {
        let (vehicle_name, is_2d) = detect_vehicle_name_and_2d();
        let is_ev = !detect_non_ev_powertrain();
        let allowed = allow_path
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map_or(Allowed::Nothing, |s| Allowed::parse(&s));
        let precond_script = if is_ev {
            find_existing(&["/rw_data/ioniqapp/bin/ioniq-precond.sh", "/rw_data/om/om_precond.sh"])
        } else {
            None
        };
        let sli_script = if sli_mode_enabled() {
            find_existing(&["/rw_data/ioniqapp/bin/ioniq-sli.sh"])
        } else {
            None
        };
        let tools_script = find_existing(&["/rw_data/ioniqapp/bin/ioniq-starkey.sh"]);
        let (ultra, apps) = detect_ultra_and_apps();
        Self {
            vehicle_name,
            is_ev,
            is_2d,
            rhd: detect_rhd(),
            ultra,
            apps,
            lang: detect_lang(),
            seats: climate_can::seats(),
            rear_seats: climate_can::rear_seats(),
            cmd_all: allowed.allows_all(),
            radio: (ultra || apps) && Path::new(RADIO_ON).exists(),
            drive: drive::Drive::read().is_some(),
            precond_script,
            sli_script,
            tools_script,
        }
    }
}

/// Coolant, gearbox, average use, km to service: rows of a 2D petrol car (climate_can.rs)
fn petrol_labels(lang: Lang) -> [&'static str; 4] {
    match lang {
        Lang::En => ["Coolant", "Gearbox", "Average consumption", "Next service in"],
        Lang::De => ["Kühlmittel", "Getriebe", "Durchschnittsverbrauch", "Nächster Service in"],
        Lang::Fr => ["Liquide de refroidissement", "Boîte de vitesses", "Consommation moyenne", "Prochain entretien dans"],
        Lang::It => ["Liquido di raffreddamento", "Cambio", "Consumo medio", "Prossimo tagliando tra"],
        Lang::Sv => ["Kylvätska", "Växellåda", "Medelförbrukning", "Nästa service om"],
        Lang::Tr => ["Motor soğutma suyu", "Şanzıman", "Ortalama tüketim", "Sonraki bakıma kalan"],
        Lang::Pl => ["Płyn chłodniczy", "Skrzynia biegów", "Średnie spalanie", "Do przeglądu"],
        Lang::Es => ["Refrigerante", "Caja de cambios", "Consumo medio", "Próxima revisión en"],
        Lang::Sk => ["Chladiaca kvapalina", "Prevodovka", "Priem. spotreba", "Ďalší servis o"],
        Lang::Da => ["Kølevæske", "Gearkasse", "Gns. forbrug", "Næste service om"],
    }
}

fn car_rows(p: &Profile) -> Vec<SettingRow> {
    let row = |id: &str, label: &str, symbol: &str, section: &str, kind: RowKind| SettingRow {
        id: id.into(),
        label: label.into(),
        symbol: symbol.into(),
        section: section.into(),
        kind,
    };
    let (
        l_home,
        l_tools,
        l_battery,
        l_range,
        l_bat_temp,
        l_outside,
        l_aux,
        l_odo,
        l_seats,
        l_controls,
        l_rear_defog,
        l_wheel,
        l_precond,
        l_sli,
    ) = match p.lang {
        Lang::De => (
            "Startbildschirm Fahrzeug",
            "IONIQ Tools öffnen",
            "Batterie",
            "Reichweite",
            "Batterietemperatur",
            "Außentemperatur",
            "12-V-Batterie",
            "Kilometerstand",
            "Sitze (Fahrer · Beifahrer)",
            "Steuerung",
            "Heckscheibenheizung",
            "Lenkradheizung",
            "Batterie-Vorkonditionierung",
            "Tempolimit-Warnung stummschalten",
        ),
        Lang::Fr => (
            "Accueil véhicule",
            "Ouvrir IONIQ Tools",
            "Batterie",
            "Autonomie",
            "Température batterie",
            "Extérieur",
            "Batterie 12 V",
            "Kilométrage",
            "Sièges (conducteur · passager)",
            "Commandes",
            "Dégivrage lunette arrière",
            "Volant chauffant",
            "Préconditionnement batterie",
            "Couper l'alerte de vitesse",
        ),
        Lang::It => (
            "Schermata Home auto",
            "Apri IONIQ Tools",
            "Batteria",
            "Autonomia",
            "Temperatura batteria",
            "Esterno",
            "Batteria 12 V",
            "Contachilometri",
            "Sedili (guida · passeggero)",
            "Comandi",
            "Sbrinatore lunotto",
            "Volante riscaldato",
            "Precondizionamento batteria",
            "Silenzia avviso limite velocità",
        ),
        Lang::Sv => (
            "Bilens startskärm",
            "Öppna IONIQ Tools",
            "Batteri",
            "Räckvidd",
            "Batteritemperatur",
            "Utomhus",
            "12 V-batteri",
            "Mätarställning",
            "Säten (förare · passagerare)",
            "Kontroller",
            "Bakrutevärme",
            "Rattvärme",
            "Batteriförkonditionering",
            "Tysta hastighetsvarning",
        ),
        Lang::Tr => (
            "Araç ana ekranı",
            "IONIQ Tools'u aç",
            "Batarya",
            "Menzil",
            "Batarya sıcaklığı",
            "Dış sıcaklık",
            "12 V akü",
            "Kilometre sayacı",
            "Koltuklar (sürücü · yolcu)",
            "Kontroller",
            "Arka cam rezistansı",
            "Direksiyon ısıtma",
            "Batarya ön ısıtma",
            "Hız sınırı uyarısını sustur",
        ),
        Lang::Pl => (
            "Ekran główny auta",
            "Otwórz IONIQ Tools",
            "Bateria",
            "Zasięg",
            "Temperatura baterii",
            "Zewnętrzna",
            "Akumulator 12 V",
            "Przebieg",
            "Fotele (kierowca · pasażer)",
            "Sterowanie",
            "Ogrzewanie tylnej szyby",
            "Podgrzewana kierownica",
            "Przygotowanie baterii",
            "Wycisz ostrzeżenie o prędkości",
        ),
        Lang::Es => (
            "Pantalla de inicio del coche",
            "Abrir IONIQ Tools",
            "Batería",
            "Autonomía",
            "Temperatura de la batería",
            "Exterior",
            "Batería de 12 V",
            "Kilometraje",
            "Asientos (conductor · acompañante)",
            "Controles",
            "Luneta térmica trasera",
            "Volante calefactable",
            "Preacondicionamiento de la batería",
            "Silenciar aviso de velocidad",
        ),
        Lang::Sk => (
            "Domovská obrazovka auta",
            "Otvoriť IONIQ Tools",
            "Batéria",
            "Dojazd",
            "Teplota batérie",
            "Vonkajšia",
            "Batéria 12 V",
            "Najazdené",
            "Sedadlá (vodič · spolujazdec)",
            "Ovládanie",
            "Vyhrievanie zadného skla",
            "Vyhrievaný volant",
            "Príprava batérie",
            "Stíšiť upozornenie na rýchlosť",
        ),
        Lang::Da => (
            "Bilens startskærm",
            "Åbn IONIQ Tools",
            "Batteri",
            "Rækkevidde",
            "Batteritemperatur",
            "Udetemperatur",
            "12 V batteri",
            "Kilometertæller",
            "Sæder (fører / passager)",
            "Styring",
            "Elbagrude",
            "Ratvarme",
            "Batteriforvarmning",
            "Slå hastighedsadvarsel fra",
        ),
        Lang::En => (
            "Car home screen",
            "Open IONIQ Tools",
            "Battery",
            "Range",
            "Battery temperature",
            "Outside",
            "12 V battery",
            "Odometer",
            "Seats (driver · passenger)",
            "Controls",
            "Rear window defogger",
            "Heated steering wheel",
            "Battery pre-conditioning",
            "Mute speed-limit warning",
        ),
    };
    let sec = p.vehicle_name.as_str();
    let mut rows = vec![row("home", l_home, "house", sec, RowKind::Button)];
    if p.tools_script.is_some() {
        rows.push(row(
            "ioniq_tools",
            l_tools,
            "wrench.and.screwdriver",
            sec,
            RowKind::Button,
        ));
    }
    if p.is_ev {
        rows.push(row("battery", l_battery, "battery.100", sec, RowKind::Line("-".into())));
    }
    rows.push(row("range", l_range, "gauge", sec, RowKind::Line("-".into())));
    if p.is_ev {
        rows.push(row(
            "battery_temp",
            l_bat_temp,
            "thermometer.medium",
            sec,
            RowKind::Line("-".into()),
        ));
    }
    rows.push(row("outside", l_outside, "thermometer.medium", sec, RowKind::Line("-".into())));
    rows.push(row("aux", l_aux, "bolt", sec, RowKind::Line("-".into())));
    rows.push(row("odometer", l_odo, "road.lanes", sec, RowKind::Line("-".into())));
    let comfort = comfort_rows(p);
    // the levels stand above the seat buttons, which cannot show them
    let seat_section = comfort.last().filter(|r| r.kind == RowKind::Button).map(|r| r.section.clone());
    let at = comfort.iter().position(|r| r.kind == RowKind::Button).unwrap_or(0);
    let mut comfort = comfort;
    comfort.insert(
        at,
        row(
            "seats",
            l_seats,
            if p.rhd { "carseat.right" } else { "carseat.left" },
            seat_section.as_deref().unwrap_or(sec),
            RowKind::Line("-".into()),
        ),
    );
    rows.extend(comfort);
    rows.extend(rear_seat_rows(p));

    // Always advertise Rear window defogger (both 2D 0x038/0x15E and 3DHigh 0x4A1/0x414) and
    // Heated steering wheel (!is_2d) in CarPlay's Car Page regardless of cmd_all:
    //  1) Apple's 6-slot CarPlay Climate left rail hides the 7th button (`rearWindowHeatingLevel`),
    //     so surfacing Rear window defogger here gives every 2D & 3DHigh car a real CarPlay switch.
    //  2) Keeping `car_rows` invariant across View / Temp Only / Full Control prevents `vspi.bplist`
    //     from changing when toggling permissions live in IONIQ Control (#2).
    rows.push(row(
        "rear_defog",
        l_rear_defog,
        "windshield.rear.and.heat.waves",
        l_controls,
        RowKind::Switch(false),
    ));
    if !p.is_2d {
        rows.push(row(
            "wheel",
            l_wheel,
            "steeringwheel",
            l_controls,
            RowKind::Switch(false),
        ));
    }
    if p.precond_script.is_some() {
        rows.push(row(
            "precond",
            l_precond,
            "bolt.car",
            l_controls,
            RowKind::Switch(false),
        ));
    }
    if p.sli_script.is_some() {
        rows.push(row(
            "sli",
            l_sli,
            "speedometer",
            l_controls,
            RowKind::Button,
        ));
    }
    // Last on purpose: the ids of a row follow from its place, so the rows above keep theirs.
    if p.is_2d && !p.is_ev {
        let [coolant, gearbox, average_use, service] = petrol_labels(p.lang);
        for (id, label, symbol) in [
            ("coolant", coolant, "thermometer.medium"),
            ("gearbox", gearbox, "gearshape.2"),
            ("average_use", average_use, "fuelpump"),
            ("service", service, "wrench.and.screwdriver"),
        ] {
            rows.push(row(id, label, symbol, sec, RowKind::Line("-".into())));
        }
    }
    rows
}

/// The Ultra Climate card has room for the seat button or the vents, not both: iOS pins the seat button at the
/// place of the third column, which is the vents' (seen on an IONIQ 6; same rule in the Climate app of iOS 26.1).
/// So with a seat button the vents leave the card and comfort_rows() offers them on the Car page.
fn vents_on_car_page(p: &Profile) -> bool {
    (p.ultra || p.apps) && climate_can::seats().iter().any(|o| climate_can::seat_steps(*o) != (0, 0))
}

/// The vent modes of the car (climate_can.rs) by Car page row
const AIR_ROWS: [(&str, i64); 4] = [("air_face", 1), ("air_face_feet", 2), ("air_feet", 3), ("air_feet_glass", 4)];
/// (row, climate key, heating or else ventilation)
const SEAT_ROWS: [(&str, &str, bool); 4] = [
    ("seat_heat_driver", "driverSeatHeating", true),
    ("seat_vent_driver", "driverSeatHeating", false),
    ("seat_heat_passenger", "passengerSeatHeating", true),
    ("seat_vent_passenger", "passengerSeatHeating", false),
];
const REAR_SEAT_ROWS: [(&str, &str, bool); 4] = [
    ("seat_heat_rear_left", "rearLeftSeatHeating", true),
    ("seat_vent_rear_left", "rearLeftSeatHeating", false),
    ("seat_heat_rear_right", "rearRightSeatHeating", true),
    ("seat_vent_rear_right", "rearRightSeatHeating", false),
];

/// Car page rows for what the side-dock Climate card has no room for (the bottom dock's popover shows it all).
/// The rows are there whatever the permission is, like the others: without cmd-all a tap is refused and the
/// switch goes back. Switches follow the car; a seat button goes one level down per tap, as the car's own does: 3, 2, 1, off.
fn comfort_rows(p: &Profile) -> Vec<SettingRow> {
    if !(p.ultra || p.apps) {
        return Vec::new();
    }
    let l: [&str; 12] = match p.lang {
        Lang::De => [
            "Klima",
            "Klimaanlage an",
            "Frontscheibe entfrosten (MAX)",
            "Luft: Gesicht",
            "Luft: Gesicht + Füße",
            "Luft: Füße",
            "Luft: Füße + Scheibe",
            "Sitze",
            "Sitzheizung Fahrer",
            "Sitzbelüftung Fahrer",
            "Sitzheizung Beifahrer",
            "Sitzbelüftung Beifahrer",
        ],
        Lang::Fr => [
            "Climatisation",
            "Climatisation allumée",
            "Dégivrage avant (MAX)",
            "Air : visage",
            "Air : visage + pieds",
            "Air : pieds",
            "Air : pieds + pare-brise",
            "Sièges",
            "Siège chauffant conducteur",
            "Siège ventilé conducteur",
            "Siège chauffant passager",
            "Siège ventilé passager",
        ],
        Lang::It => [
            "Climatizzazione",
            "Clima acceso",
            "Sbrinamento anteriore (MAX)",
            "Aria: viso",
            "Aria: viso + piedi",
            "Aria: piedi",
            "Aria: piedi + parabrezza",
            "Sedili",
            "Sedile riscaldato guida",
            "Sedile ventilato guida",
            "Sedile riscaldato passeggero",
            "Sedile ventilato passeggero",
        ],
        Lang::Sv => [
            "Klimat",
            "Klimat på",
            "Avfrostning fram (MAX)",
            "Luft: ansikte",
            "Luft: ansikte + fötter",
            "Luft: fötter",
            "Luft: fötter + vindruta",
            "Säten",
            "Stolsvärme förare",
            "Stolsventilation förare",
            "Stolsvärme passagerare",
            "Stolsventilation passagerare",
        ],
        Lang::Tr => [
            "Klima",
            "Klima açık",
            "Ön buz çözme (MAX)",
            "Hava: yüz",
            "Hava: yüz + ayak",
            "Hava: ayak",
            "Hava: ayak + ön cam",
            "Koltuklar",
            "Koltuk ısıtma, sürücü",
            "Koltuk havalandırma, sürücü",
            "Koltuk ısıtma, yolcu",
            "Koltuk havalandırma, yolcu",
        ],
        Lang::Pl => [
            "Klimatyzacja",
            "Klimatyzacja włączona",
            "Odmrażanie przednie (MAX)",
            "Nawiew: twarz",
            "Nawiew: twarz + nogi",
            "Nawiew: nogi",
            "Nawiew: nogi + szyba",
            "Fotele",
            "Grzanie fotela kierowcy",
            "Wentylacja fotela kierowcy",
            "Grzanie fotela pasażera",
            "Wentylacja fotela pasażera",
        ],
        Lang::Es => [
            "Climatización",
            "Climatización activada",
            "Desempañado delantero (MAX)",
            "Aire: cara",
            "Aire: cara + pies",
            "Aire: pies",
            "Aire: pies + parabrisas",
            "Asientos",
            "Calefacción asiento conductor",
            "Ventilación asiento conductor",
            "Calefacción asiento acompañante",
            "Ventilación asiento acompañante",
        ],
        Lang::Sk => [
            "Klimatizácia",
            "Klimatizácia zapnutá",
            "Rozmrazovanie čelného skla (MAX)",
            "Prúdenie: tvár",
            "Prúdenie: tvár + nohy",
            "Prúdenie: nohy",
            "Prúdenie: nohy + čelné sklo",
            "Sedadlá",
            "Vyhrievanie sedadla vodiča",
            "Vetranie sedadla vodiča",
            "Vyhrievanie sedadla spolujazdca",
            "Vetranie sedadla spolujazdca",
        ],
        Lang::Da => [
            "Klima",
            "Klima tændt",
            "Forrudeafrimning (MAX)",
            "Luft: ansigt",
            "Luft: ansigt + fødder",
            "Luft: fødder",
            "Luft: fødder + forrude",
            "Sæder",
            "Sædevarme, fører",
            "Sædeventilation, fører",
            "Sædevarme, passager",
            "Sædeventilation, passager",
        ],
        Lang::En => [
            "Climate",
            "Climate on",
            "Front defrost (MAX)",
            "Air: face",
            "Air: face + feet",
            "Air: feet",
            "Air: feet + windshield",
            "Seats",
            "Heated seat, driver",
            "Ventilated seat, driver",
            "Heated seat, passenger",
            "Ventilated seat, passenger",
        ],
    };
    let row = |id: &str, label: &str, symbol: &str, section: &str, kind: RowKind| SettingRow {
        id: id.into(),
        label: label.into(),
        symbol: symbol.into(),
        section: section.into(),
        kind,
    };
    let switch = |id, label, symbol| row(id, label, symbol, l[0], RowKind::Switch(false));
    let mut rows = vec![
        switch("climate_on", l[1], "power"),
        switch("defrost_front", l[2], "windshield.front.and.heat.waves"),
    ];
    if vents_on_car_page(p) {
        let symbols = [
            "figure.seated.side.air.upper",
            "figure.seated.side.air.upper.and.lower",
            "figure.seated.side.air.lower",
            "figure.seated.side.windshield.front.and.heat.waves",
        ];
        for (n, (id, _)) in AIR_ROWS.iter().enumerate() {
            rows.push(switch(id, l[3 + n], symbols[n]));
        }
    }
    for (n, (id, _, heating)) in SEAT_ROWS.iter().enumerate() {
        let (heat, vent) = climate_can::seat_steps(climate_can::seats()[n / 2]);
        if (if *heating { heat } else { vent }) == 0 {
            continue;
        }
        let symbol = match ((n < 2) != p.rhd, *heating) {
            (true, true) => "carseat.left.and.heat.waves",
            (true, false) => "carseat.left.fan",
            (false, true) => "carseat.right.and.heat.waves",
            (false, false) => "carseat.right.fan",
        };
        rows.push(row(id, l[8 + n], symbol, l[7], RowKind::Button));
    }
    rows
}

/// Rear seat status line and buttons on the Car page whenever 0x438/0x453 reports equipped rear seats.
/// Apple's 2-zone Climate app renders only front temperature cards, so surfacing rear seats in the
/// Car page's Seats section works across Classic, Apps, and Ultra modes.
fn rear_seat_rows(p: &Profile) -> Vec<SettingRow> {
    let rear = if p.rear_seats != [0, 0] { p.rear_seats } else { climate_can::rear_seats() };
    let steps = rear.map(|o| if (1..=6).contains(&o) { climate_can::seat_steps(o) } else { (0, 0) });
    if steps == [(0, 0), (0, 0)] {
        return Vec::new();
    }
    let (section, line_label, labels): (&str, &str, [&str; 4]) = match p.lang {
        Lang::De => (
            "Sitze",
            "Fond-Sitze (links · rechts)",
            [
                "Sitzheizung hinten links",
                "Sitzbelüftung hinten links",
                "Sitzheizung hinten rechts",
                "Sitzbelüftung hinten rechts",
            ],
        ),
        Lang::Fr => (
            "Sièges",
            "Sièges arrière (gauche · droite)",
            [
                "Siège chauffant arrière gauche",
                "Siège ventilé arrière gauche",
                "Siège chauffant arrière droit",
                "Siège ventilé arrière droit",
            ],
        ),
        Lang::It => (
            "Sedili",
            "Sedili posteriori (sinistra · destra)",
            [
                "Sedile riscaldato post. sinistro",
                "Sedile ventilato post. sinistro",
                "Sedile riscaldato post. destro",
                "Sedile ventilato post. destro",
            ],
        ),
        Lang::Sv => (
            "Säten",
            "Baksäten (vänster · höger)",
            [
                "Stolsvärme bak vänster",
                "Stolsventilation bak vänster",
                "Stolsvärme bak höger",
                "Stolsventilation bak höger",
            ],
        ),
        Lang::Tr => (
            "Koltuklar",
            "Arka koltuklar (sol · sağ)",
            [
                "Koltuk ısıtma, arka sol",
                "Koltuk havalandırma, arka sol",
                "Koltuk ısıtma, arka sağ",
                "Koltuk havalandırma, arka sağ",
            ],
        ),
        Lang::Pl => (
            "Fotele",
            "Tylne fotele (lewy · prawy)",
            [
                "Grzanie fotela z tyłu lewy",
                "Wentylacja fotela z tyłu lewy",
                "Grzanie fotela z tyłu prawy",
                "Wentylacja fotela z tyłu prawy",
            ],
        ),
        Lang::Es => (
            "Asientos",
            "Asientos traseros (izquierdo · derecho)",
            [
                "Calefacción asiento trasero izq.",
                "Ventilación asiento trasero izq.",
                "Calefacción asiento trasero der.",
                "Ventilación asiento trasero der.",
            ],
        ),
        Lang::Sk => (
            "Sedadlá",
            "Zadné sedadlá (ľavé · pravé)",
            [
                "Vyhrievanie zadného sedadla ľavé",
                "Vetranie zadného sedadla ľavé",
                "Vyhrievanie zadného sedadla pravé",
                "Vetranie zadného sedadla pravé",
            ],
        ),
        Lang::Da => (
            "Sæder",
            "Bagsæder (venstre / højre)",
            [
                "Sædevarme, bag venstre",
                "Sædeventilation, bag venstre",
                "Sædevarme, bag højre",
                "Sædeventilation, bag højre",
            ],
        ),
        Lang::En => (
            "Seats",
            "Rear seats (left · right)",
            [
                "Heated seat, rear left",
                "Ventilated seat, rear left",
                "Heated seat, rear right",
                "Ventilated seat, rear right",
            ],
        ),
    };
    let mut rows = vec![SettingRow {
        id: "rear_seats".into(),
        label: line_label.into(),
        symbol: "carseat.left".into(),
        section: section.into(),
        kind: RowKind::Line("-".into()),
    }];
    for (n, (id, _, heating)) in REAR_SEAT_ROWS.iter().enumerate() {
        let (heat, vent) = steps[n / 2];
        if (if *heating { heat } else { vent }) == 0 {
            continue;
        }
        let symbol = match (n < 2, *heating) {
            (true, true) => "carseat.left.and.heat.waves",
            (true, false) => "carseat.left.fan",
            (false, true) => "carseat.right.and.heat.waves",
            (false, false) => "carseat.right.fan",
        };
        rows.push(SettingRow {
            id: (*id).into(),
            label: labels[n].into(),
            symbol: symbol.into(),
            section: section.into(),
            kind: RowKind::Button,
        });
    }
    rows
}

/// What the car shows for the comfort_rows() switches; only what it said
fn comfort_switches(frames: &climate_can::Frames) -> Vec<(&'static str, &'static str, bool)> {
    let c = frames.climate();
    let yes = |k: &str| c.get(k).map(|v| v == &json!(true) || v.as_i64().is_some_and(|n| n > 0));
    let mut out = Vec::new();
    for (row, key) in [("climate_on", "on"), ("defrost_front", "maxDefrost")] {
        if let Some(on) = yes(key) {
            out.push((row, key, on));
        }
    }
    if let Some(raw_mode) = frames.vent_mode() {
        let mode = if !climate_can::is_2d() && raw_mode == 12 { 4 } else { raw_mode };
        let running = yes("on") == Some(true);
        out.extend(AIR_ROWS.map(|(row, m)| (row, "ventMode", running && i64::from(mode) == m)));
    }
    out
}

/// A tap on a comfort_rows() row as (climate key, value) for Commands::ask
fn comfort_wish(
    row: &str,
    on: bool,
    frames: &climate_can::Frames,
    goals: &Commands,
) -> Option<(&'static str, Value)> {
    if let Some((_, mode)) = AIR_ROWS.iter().find(|(r, _)| *r == row) {
        // switching the chosen direction off leaves the choice to the car
        return Some(if on { ("ventMode", json!(mode)) } else { ("auto", json!(true)) });
    }
    if let Some((_, key, heating)) = SEAT_ROWS.iter().find(|(r, _, _)| *r == row) {
        let seat = usize::from(*key == "passengerSeatHeating");
        let (heat, vent) = climate_can::seat_steps(frames.seat_options()[seat]?);
        // taps faster than the car answers count from where the last one is going
        let shown = frames.climate().get(*key).cloned();
        let level = goals.target(key).cloned().or(shown)?.as_i64()?;
        let (level, top, sign) = if *heating { (level, heat, 1) } else { (-level, vent, -1) };
        return Some((key, json!(sign * if level > 0 { level - 1 } else { top })));
    }
    if let Some((_, key, heating)) = REAR_SEAT_ROWS.iter().find(|(r, _, _)| *r == row) {
        let seat = usize::from(*key == "rearRightSeatHeating");
        let opt = frames.rear_seat_options()[seat]?;
        if !(1..=6).contains(&opt) {
            return None;
        }
        let (heat, vent) = climate_can::seat_steps(opt);
        let top = if *heating { heat } else { vent };
        if top == 0 {
            return None;
        }
        let shown = frames.climate().get(*key).cloned();
        let level = goals.target(key).cloned().or(shown)?.as_i64()?;
        let (level, sign) = if *heating { (level, 1) } else { (-level, -1) };
        return Some((key, json!(sign * if level > 0 { level - 1 } else { top })));
    }
    match row {
        "climate_on" => Some(("on", json!(on))),
        "defrost_front" => Some(("maxDefrost", json!(on))),
        _ => None,
    }
}

/// The description in `/info` (`cpaac.vspi`) and the `configResponse` answered here must describe the exact same car.
fn build_car(p: &Profile) -> VehicleState {
    climate_can::set_rhd(p.rhd);
    let engines = if p.is_ev {
        Engines {
            combustion: None,
            electric: true,
        }
    } else {
        Engines {
            combustion: Some(Rpm {
                max: 8000,
                redline: 6750,
            }),
            electric: false,
        }
    };
    let cluster = p.ultra.then(|| ClusterContent {
        panel: "Cluster_Display".into(),
        zones: [String::new(), String::new()],
    });
    let car = VehicleState::new(false, "0.2.4", "2026-12-23 20:00");
    let car = if p.radio { car } else { car.without_radio() };
    let mut car = car
        .with_variant(if p.ultra { "DBX" } else { "" })
        .with_climate(true);
    if vents_on_car_page(p) {
        car = car.without_vents();
    }
    let car = car
        .with_cluster_content(cluster.as_ref())
        .with_engines(engines)
        .with_settings(&car_rows(p));
    if p.drive {
        car.with_beta_settings(&drive::rows(p.lang.code(), !p.is_ev))
    } else {
        car
    }
}

fn uptime() -> String {
    std::fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|s| s.split(' ').next().map(str::to_string))
        .unwrap_or_else(|| "?".into())
}

fn next_message(up: &mut File) -> io::Result<(u8, u32, Vec<u8>)> {
    let mut head = [0u8; HEADER];
    up.read_exact(&mut head)?;
    let mut skipped = 0u64;
    loop {
        let len = u32::from_be_bytes([head[8], head[9], head[10], head[11]]) as usize;
        if head[0] == b'V' && head[1] == b'S' && head[2] <= 2 && head[3] == 0 && len <= MAX_MESSAGE {
            if skipped > 0 {
                vs_log!("[iap2vs] {skipped} stray bytes skipped");
            }
            let mut body = vec![0u8; len];
            up.read_exact(&mut body)?;
            let tag = u32::from_be_bytes([head[4], head[5], head[6], head[7]]);
            return Ok((head[2], tag, body));
        }
        head.copy_within(1.., 0);
        up.read_exact(&mut head[HEADER - 1..])?;
        skipped += 1;
    }
}

fn write_info_plist(info: &str, profile: &Profile) -> io::Result<()> {
    replace(info, &bplist::encode(&build_car(profile).info_entry().1))
}

fn save_seats_and_info(info: &str, saved: &str, profile: &Profile) {
    let [d, p] = profile.seats;
    let [rl, rr] = profile.rear_seats;
    let text = if rl == 0 && rr == 0 {
        format!("{d} {p}\n")
    } else {
        format!("{d} {p} {rl} {rr}\n")
    };
    let kept =
        std::fs::read_to_string(saved).is_ok_and(|s| s == text) || std::fs::write(saved, &text).is_ok();
    let result = write_info_plist(info, profile);
    vs_log!(
        "[iap2vs] {} profile {} (ev={}, 2d={}, rhd={}, ultra={}, apps={}, cmd_all={}), seats driver {:?}, passenger {:?}, rear {:?}/{:?}; description {}, {}",
        uptime(),
        profile.vehicle_name,
        profile.is_ev,
        profile.is_2d,
        profile.rhd,
        profile.ultra,
        profile.apps,
        profile.cmd_all,
        climate_can::seat_steps(d),
        climate_can::seat_steps(p),
        if rl == 0 || rl >= 7 { (0, 0) } else { climate_can::seat_steps(rl) },
        if rr == 0 || rr >= 7 { (0, 0) } else { climate_can::seat_steps(rr) },
        result.map_or_else(|e| format!("not written: {e}"), |()| "written".into()),
        if kept { "kept" } else { "not kept" },
    );
}

/// Atomic file replacement preserving permissions and SMACK64 extended attribute.
fn replace(path: &str, data: &[u8]) -> io::Result<()> {
    let new = format!("{path}.new");
    std::fs::write(&new, data)?;
    #[cfg(unix)]
    std::fs::set_permissions(&new, std::os::unix::fs::PermissionsExt::from_mode(0o644))?;
    #[cfg(target_os = "linux")]
    {
        let c = |s: &str| std::ffi::CString::new(s).map_err(io::Error::other);
        let (old, to, name) = (c(path)?, c(&new)?, c("security.SMACK64")?);
        let mut label = [0u8; 256];
        unsafe {
            let n = libc::getxattr(old.as_ptr(), name.as_ptr(), label.as_mut_ptr().cast(), label.len());
            if n > 0 {
                if libc::setxattr(to.as_ptr(), name.as_ptr(), label.as_ptr().cast(), n as usize, 0) != 0 {
                    let e = io::Error::last_os_error();
                    let _ = std::fs::remove_file(&new);
                    return Err(e);
                }
            } else {
                let _ = libc::setxattr(to.as_ptr(), name.as_ptr(), b"*".as_ptr().cast(), 1, 0);
            }
        }
    }
    std::fs::rename(&new, path)
}

fn parse_seats(text: &str) -> Option<([u8; 2], [u8; 2])> {
    let v: Vec<u8> = text.split_whitespace().map_while(|w| w.parse().ok()).collect();
    if !v.iter().all(|o| *o <= 7) {
        return None;
    }
    match v[..] {
        [d, p] => Some(([d, p], [0, 0])),
        [d, p, rl, rr] => Some(([d, p], [rl, rr])),
        _ => None,
    }
}

fn parse_notice(line: &str, default_title: &str) -> Option<Notice> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parts: Vec<&str> = trimmed.splitn(3, '|').map(str::trim).collect();
    let (symbol, title, text) = match parts[..] {
        [s, t, x] => (s, t, x),
        [t, x] => ("car", t, x),
        [x] => ("car", default_title, x),
        _ => return None,
    };
    if text.is_empty() {
        return None;
    }
    Some(Notice {
        title: if title.is_empty() {
            default_title.to_string()
        } else {
            title.to_string()
        },
        text: text.to_string(),
        symbol: if symbol.is_empty() {
            "car".into()
        } else {
            symbol.to_string()
        },
    })
}

fn read_volume_cap() -> u8 {
    std::fs::read_to_string("/rw_data/om/iap2/vs_vol_cap")
        .ok()
        .and_then(|s| s.trim().parse::<u8>().ok())
        .filter(|&c| (1..=volume::STEPS).contains(&c))
        .unwrap_or(volume::DEFAULT_CAP)
}

const VOLUME_LIVE: &str = "/rw_data/om/iap2/vs_volume_live";

/// Whether a volume change made in the car (knob, steering wheel) is sent to the phone at once.
/// In full CarPlay Ultra iOS answers each one with its own volume overlay, on top of the bar that
/// Hyundai's AppOSD already draws (#116). There the new level is only kept, so the phone gets it
/// when it reads the volume. The file VOLUME_LIVE brings the live updates (and both bars) back.
fn tells_car_volume(ultra: bool, live: &Path) -> bool {
    !ultra || live.exists()
}

/// The Radio app, off without the file (marker vs-radio, or IONIQ Tools). "read" in it: show, but do not tune.
const RADIO_ON: &str = "/rw_data/om/iap2/vs_radio";
/// Names and logos of the stations known so far, for the next start
const RADIO_KEPT: &str = "/rw_data/om/iap2/vs_radio_known";
/// The media volume from before a pause of the radio. There as long as the pause lasts.
const RADIO_PAUSED: &str = "/rw_data/om/iap2/vs_radio_paused";
/// The program micommanager takes commands from (templates/iap2_bridge.sh.in puts it there)
const SENDER: &str = "/tmp/CANService";

/// Shown when the car did not bring FM or DAB audio over within START_LIMIT (#147).
fn radio_off_notice(lang: Lang, source: u16) -> Notice {
    let is_dab = source == radio::DAB;
    let (title, text) = if is_dab {
        match lang {
            Lang::En => ("DAB did not start", "Tap the station again or turn on DAB in the car first."),
            Lang::De => ("DAB ist aus", "Erneut tippen oder zuerst DAB im Auto einschalten."),
            Lang::Fr => ("La radio DAB est éteinte", "Touchez à nouveau ou activez d'abord le DAB dans la voiture."),
            Lang::It => ("DAB spento", "Tocca di nuovo oppure accendi prima il DAB nell'auto."),
            Lang::Sv => ("DAB är av", "Tryck igen eller slå först på DAB i bilen."),
            Lang::Tr => ("DAB kapalı", "Tekrar dokunun veya önce araçta DAB'ı açın."),
            Lang::Pl => ("DAB nie gra", "Dotknij ponownie lub najpierw włącz DAB w aucie."),
            Lang::Es => ("DAB está apagado", "Toca de nuevo o enciende primero DAB en el coche."),
            Lang::Sk => ("DAB nehrá", "Ťuknite znova alebo najprv zapnite DAB v aute."),
            Lang::Da => ("DAB er slukket", "Tryk igen eller tænd først DAB i bilen."),
        }
    } else {
        match lang {
            Lang::En => ("FM is not on", "Turn on FM in the car first, then choose the station here."),
            Lang::De => ("UKW ist aus", "Zuerst UKW im Auto einschalten, dann hier den Sender wählen."),
            Lang::Fr => ("La FM est éteinte", "Allumez d'abord la FM dans la voiture, puis choisissez la station ici."),
            Lang::It => ("FM spenta", "Accendi prima la FM nell'auto, poi scegli qui la stazione."),
            Lang::Sv => ("FM är av", "Slå först på FM i bilen och välj sedan station här."),
            Lang::Tr => ("FM kapalı", "Önce araçta FM'i açın, sonra istasyonu buradan seçin."),
            Lang::Pl => ("FM nie gra", "Najpierw włącz FM w aucie, potem wybierz tu stację."),
            Lang::Es => ("La FM está apagada", "Enciende primero la FM en el coche y luego elige aquí la emisora."),
            Lang::Sk => ("FM nehrá", "Najprv zapnite FM v aute, potom tu vyberte stanicu."),
            Lang::Da => ("FM er slukket", "Tænd først FM i bilen, og vælg derefter stationen her."),
        }
    };
    Notice { title: title.into(), text: text.into(), symbol: "radio".into() }
}

struct CarRadio;

impl radio::Tuner for CarRadio {
    fn tune(&mut self, s: radio::Station, on: bool) -> Result<(), String> {
        radio::tune(SENDER, s, on)
    }
    fn start(&mut self, source: u16) -> Result<(), String> {
        radio::start(source)
    }
    fn next_dab(&mut self) -> Result<(), String> {
        radio::next_dab()
    }
    fn prev_dab(&mut self) -> Result<(), String> {
        radio::prev_dab()
    }
    fn pause(&mut self) {
        std::thread::sleep(Duration::from_millis(100));
    }
    fn told(&mut self, what: String, res: Result<(), String>) {
        vs_log!("[iap2vs] {} radio: {what} -> {}", uptime(), res.err().unwrap_or_else(|| "ok".into()));
    }
}

enum Event {
    Logos(radio::Found),
    Phone(u8, u32, Vec<u8>),
    Car(u32, Vec<u8>),
    Volumes(Vec<u8>),
    Radio(String, Vec<u8>),
    Notice(String),
    Stopped(io::Error),
}

fn spawn_initial_can_query(program: Option<String>, why: &'static str) {
    let Some(prog) = program.filter(|p| Path::new(p).exists()) else {
        return;
    };
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(120));
        let res = request_initial(&prog);
        vs_log!(
            "[iap2vs] {} initial CAN request ({why}, DATC + USM via {}): {}",
            uptime(),
            prog,
            res.err().unwrap_or_else(|| "ok".into())
        );
    });
}

/// The CAN listener: a thread of its own that only reads. Without CAN the phone is still answered.
#[cfg(target_os = "linux")]
fn listen_to_car(to: Sender<Event>, initial_prog: Option<String>) {
    let mut last = String::new();
    loop {
        let e = match climate_can::socket::Listener::open() {
            Ok(can) => {
                vs_log!("[iap2vs] {} listening on every CAN interface (read only)", uptime());
                spawn_initial_can_query(initial_prog.clone(), "socket open");
                let mut chatty: Vec<(u32, Instant)> = Vec::new();
                loop {
                    match can.read() {
                        Ok((id, data)) => {
                            if climate_can::is_chatty(id) {
                                match chatty.iter_mut().find(|(i, _)| *i == id) {
                                    Some((_, at)) if at.elapsed() < Duration::from_secs(1) => continue,
                                    Some((_, at)) => *at = Instant::now(),
                                    None => chatty.push((id, Instant::now())),
                                }
                            }
                            if to.send(Event::Car(id, data)).is_err() {
                                return;
                            }
                        }
                        Err(e) => break e,
                    }
                }
            }
            Err(e) => e,
        };
        if e.to_string() != last {
            last = e.to_string();
            vs_log!("[iap2vs] {} CAN: {last} - trying again every 2 s", uptime());
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}
#[cfg(not(target_os = "linux"))]
fn listen_to_car(_: Sender<Event>, _: Option<String>) {}

fn listen_notices(path: String, to: Sender<Event>) {
    std::thread::spawn(move || {
        loop {
            match OpenOptions::new().read(true).write(true).open(&path) {
                Ok(file) => {
                    let mut reader = BufReader::new(file);
                    let mut line = String::new();
                    loop {
                        line.clear();
                        match reader.read_line(&mut line) {
                            Ok(0) => {
                                std::thread::sleep(Duration::from_millis(500));
                                break;
                            }
                            Ok(_) => {
                                let t = line.trim();
                                if !t.is_empty() && to.send(Event::Notice(t.to_string())).is_err() {
                                    return;
                                }
                            }
                            Err(_) => {
                                std::thread::sleep(Duration::from_secs(1));
                                break;
                            }
                        }
                    }
                }
                Err(_) => std::thread::sleep(Duration::from_secs(2)),
            }
        }
    });
}

fn lane_byte(to: Lane) -> u8 {
    u8::from(matches!(to, Lane::High))
}

fn send_raw(down: &mut File, tag: u32, answers: Vec<(u8, Vec<u8>)>) -> io::Result<()> {
    for (lane, answer) in answers {
        let mut frame = vec![b'V', b'S', lane, 0];
        frame.extend(tag.to_be_bytes());
        frame.extend((answer.len() as u32).to_be_bytes());
        frame.extend(answer);
        down.write_all(&frame)?;
    }
    Ok(())
}

fn send(down: &mut File, tag: u32, answers: Vec<(Lane, Vec<u8>)>) -> io::Result<()> {
    send_raw(
        down,
        tag,
        answers.into_iter().map(|(l, a)| (lane_byte(l), a)).collect(),
    )
}

/// Climate characteristic keys written by a phone OPACK `writeRequest`.
fn written(message: &[u8]) -> Vec<&'static str> {
    use opack::Value;
    let request = opack::decode(message)
        .and_then(|o| o.get("pluginData").and_then(Value::as_data).and_then(opack::decode));
    let Some(r) = request.filter(|r| r.get("command").and_then(Value::as_str) == Some("writeRequest")) else {
        return Vec::new();
    };
    let values = r.get("values").and_then(Value::as_dict).unwrap_or(&[]);
    let mut out = Vec::new();
    for iid in values
        .iter()
        .filter_map(|(k, _)| k.as_int())
        // fanOn (524) maps to fanLevel (525); seat on/off (1027/1031/1067/1071) maps to seat level (1026/1030/1066/1070)
        .map(|iid| match iid {
            524 => 525,
            1027 | 1031 | 1067 | 1071 => iid - 1,
            _ => iid,
        })
    {
        if let Some((k, _)) = vehicle_state::CLIMATE_KEYS.iter().find(|(_, i)| *i == iid)
            && !out.contains(k)
        {
            out.push(*k);
        }
    }
    out
}

enum VolWrite {
    Level(&'static str, f64),
    Mute(bool),
}

/// Volume / mute writes in a phone OPACK `writeRequest`.
fn volumes_written(message: &[u8]) -> Vec<VolWrite> {
    use opack::Value;
    let request = opack::decode(message)
        .and_then(|o| o.get("pluginData").and_then(Value::as_data).and_then(opack::decode));
    let Some(r) = request.filter(|r| r.get("command").and_then(Value::as_str) == Some("writeRequest")) else {
        return Vec::new();
    };
    let values = r.get("values").and_then(Value::as_dict).unwrap_or(&[]);
    let mut out = Vec::new();
    for (k, v) in values {
        let Some(iid) = k.as_int() else { continue };
        if iid == vehicle_state::MUTE {
            if let Value::Bool(m) = v {
                out.push(VolWrite::Mute(*m));
            }
        } else if let Some((name, _)) = vehicle_state::VOLUMES.iter().find(|(_, i)| *i == iid)
            && let Some(pct) = v.as_int()
        {
            out.push(VolWrite::Level(*name, (pct.clamp(0, 100) as f64) / 100.0));
        }
    }
    out
}

/// The commands leave from a thread of their own: a slow D-Bus must not hold the phone's answers up.
/// The second frame of a pair is the release, sent atomically by `<program> call-pair` so `SIGTERM`
/// mid-press cannot leave a button held down:
/// 120 ms (seats on 0x4A2 / 2D 0x03D), 20 ms (2D 0x034 blower-off second step), at once (the second frame of the
/// OFF button on 260319), 300 ms (off, defrost, rear window, wheel).
fn sender(program: String, allow_path: Option<String>) -> SyncSender<Vec<Frame>> {
    let (to, frames) = sync_channel::<Vec<Frame>>(8);
    std::thread::spawn(move || {
        let is_allowed = || {
            allow_path
                .as_deref()
                .and_then(|p| std::fs::read_to_string(p).ok())
                .map_or(Allowed::Nothing, |s| Allowed::parse(&s))
                != Allowed::Nothing
        };
        for pair in frames {
            if !is_allowed() {
                vs_log!("[iap2vs] {} to the car: dropped {} frame(s) (commands now disabled)", uptime(), pair.len());
                continue;
            }
            if pair.len() == 2 {
                let release = &pair[1];
                let id = u16::from_be_bytes([release[0], release[1]]);
                let ms = if matches!(id, 0x4A2 | 0x03D) {
                    120
                } else if id == 0x034 && release[7] == 0xF7 {
                    20
                } else if id == 0x49F && release[7] == 0xDF {
                    0
                } else {
                    300
                };
                let result = deliver_pair(&program, ms, &pair[0], release);
                vs_log!(
                    "[iap2vs] {} to the car: {} -> ({ms}ms) {} {}",
                    uptime(),
                    hex(&pair[0]),
                    hex(release),
                    result.err().unwrap_or_else(|| "handed over".into())
                );
                continue;
            }
            for f in &pair {
                let result = deliver(&program, f);
                vs_log!(
                    "[iap2vs] {} to the car: {} {}",
                    uptime(),
                    hex(f),
                    result.err().unwrap_or_else(|| "handed over".into())
                );
            }
        }
    });
    to
}

fn spawn_script(script: String, arg: &'static str, label: &'static str) {
    std::thread::spawn(move || {
        let res = std::process::Command::new("/bin/sh")
            .arg(&script)
            .arg(arg)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        vs_log!(
            "[iap2vs] {} car page: {} ({} {}) -> {}",
            uptime(),
            label,
            script,
            arg,
            res.map_or_else(|e| format!("error: {e}"), |s| format!("{s}"))
        );
    });
}

fn push_notice(
    history: &mut Vec<HistoryEntry>,
    state: &mut VehicleState,
    notice: Notice,
    hide_at: &mut Option<Instant>,
) -> Vec<(Lane, Vec<u8>)> {
    let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    let id = (since.as_millis() as u64).max(history.first().map_or(1, |e| e.id + 1));
    history.insert(
        0,
        HistoryEntry {
            id,
            notice: notice.clone(),
            at_secs: since.as_secs(),
            hidden: false,
        },
    );
    history.truncate(HISTORY_MAX);
    let mut out = state.set_history(history.clone());
    let shown = state.show_notice(&notice);
    if !shown.is_empty() {
        *hide_at = Some(Instant::now() + Duration::from_secs(6));
        out.extend(shown);
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn run(
    up: &str,
    down: &str,
    copy: Option<&str>,
    commands: Option<(&str, &str)>,
    info: Option<(&str, &str)>,
    kept_file: Option<&str>,
    notice_fifo: Option<&str>,
) -> io::Result<()> {
    // 260319 sends a climate frame only when it changes: one kept from an earlier start could be shown for a whole drive
    let kept_file = kept_file.filter(|_| !climate_can::nq5_260319());
    let allow_path = commands.map(|(a, _)| a);
    let sender_prog = commands.map(|(_, p)| p.to_string());
    let allowed = || {
        allow_path
            .and_then(|allow| std::fs::read_to_string(allow).ok())
            .map_or(Allowed::Nothing, |s| Allowed::parse(&s))
    };
    let out = sender_prog
        .clone()
        .map(|p| sender(p, allow_path.map(str::to_string)));
    let mut goals = Commands::default();

    if let Some((_, saved)) = info
        && let Some((front, rear)) = std::fs::read_to_string(saved).ok().as_deref().and_then(parse_seats)
    {
        climate_can::set_seats(front);
        climate_can::set_rear_seats(rear);
    }

    let mut advertised_profile = Profile::detect(allow_path);
    climate_can::set_is_2d(advertised_profile.is_2d);
    goals.set_ultra(advertised_profile.ultra || advertised_profile.apps);

    let mut frames = climate_can::Frames::default();
    let mut last_can_rx: Option<Instant> = None;
    let mut bus_was_quiet = false;
    let mut last_kept_written = String::new();
    let mut last_kept_at: Option<Instant> = None;
    if let Some(text) = kept_file.and_then(|k| std::fs::read_to_string(k).ok()) {
        frames.load(&text);
        last_kept_written = frames.dump_kept();
        vs_log!("[iap2vs] {} from persistent cache: {}", uptime(), last_kept_written);
    }
    if let Some(text) = copy.and_then(|c| std::fs::read_to_string(c).ok()) {
        frames.load(&text);
        vs_log!("[iap2vs] {} from before the restart: {}", uptime(), frames.dump());
    }
    match frames.seat_options() {
        [Some(d), Some(p)] => {
            climate_can::set_seats([d, p]);
        }
        [Some(d), None] => {
            let cur = climate_can::seats();
            climate_can::set_seats([d, if cur[1] != 7 { cur[1] } else { d }]);
        }
        [None, Some(p)] => {
            let cur = climate_can::seats();
            climate_can::set_seats([if cur[0] != 7 { cur[0] } else { p }, p]);
        }
        [None, None] => {}
    }
    match frames.rear_seat_options() {
        [Some(rl), Some(rr)] => {
            climate_can::set_rear_seats([rl, rr]);
        }
        [Some(rl), None] => {
            let cur = climate_can::rear_seats();
            climate_can::set_rear_seats([rl, cur[1]]);
        }
        [None, Some(rr)] => {
            let cur = climate_can::rear_seats();
            climate_can::set_rear_seats([cur[0], rr]);
        }
        [None, None] => {}
    }
    advertised_profile.seats = climate_can::seats();
    advertised_profile.rear_seats = climate_can::rear_seats();
    if let Some((info_path, saved_path)) = info {
        save_seats_and_info(info_path, saved_path, &advertised_profile);
    }

    // read + write: the FIFOs never report an end while the shim is not there
    let open = |p: &str| OpenOptions::new().read(true).write(true).open(p);
    let (mut up, mut down) = (open(up)?, open(down)?);
    vs_log!(
        "[iap2vs] {} ready (profile: {}, ev: {}, rhd: {}, seats: {:?}, commands: {:?})",
        uptime(),
        advertised_profile.vehicle_name,
        advertised_profile.is_ev,
        advertised_profile.rhd,
        advertised_profile.seats,
        allowed()
    );

    let (to, events) = channel();
    let car_events = to.clone();
    let car_initial_prog = sender_prog.clone();
    std::thread::spawn(move || listen_to_car(car_events, car_initial_prog));

    let (vol_set_tx, vol_set_rx) = channel::<(u16, u8)>();
    let vol_events = to.clone();
    volume::watch(
        move |list| {
            let _ = vol_events.send(Event::Volumes(list));
        },
        vol_set_rx,
    );

    if Path::new(RADIO_ON).exists() {
        let radio_events = to.clone();
        radio::watch(move |name, data| radio_events.send(Event::Radio(name, data)).is_ok());
        let app_events = to.clone();
        radio::watch_app(move |name, data| app_events.send(Event::Radio(name, data)).is_ok());
    }

    if let Some(nf) = notice_fifo {
        listen_notices(nf.to_string(), to.clone());
    }

    let phone_events = to.clone();
    std::thread::spawn(move || {
        loop {
            let event = match next_message(&mut up) {
                Ok((lane, tag, message)) => Event::Phone(lane, tag, message),
                Err(e) => Event::Stopped(e),
            };
            let stop = matches!(event, Event::Stopped(_));
            if phone_events.send(event).is_err() || stop {
                return;
            }
        }
    });

    let mut session: Option<u32> = None;
    let mut session_started_at: Option<Instant> = None;
    let mut active_profile = advertised_profile.clone();
    let mut state = build_car(&active_profile);
    let mut ui_sync = ui_sync::UiSync::default();
    let mut logged = 0u32;
    let mut last_logged: Option<(Instant, serde_json::Map<String, Value>)> = None;

    let mut vol_list: Vec<u8> = Vec::new();
    let mut last_non_muted_media: u8 = 10;
    let mut vol_hold_until: Option<Instant> = None;
    // steps sent to the car while the hold runs: its list may not have them yet
    let mut vol_asked: Vec<(u16, u8)> = Vec::new();

    let mut fm = radio::Fm::default();
    let mut fm_kept = std::fs::read_to_string(RADIO_KEPT).unwrap_or_default();
    fm.load(&fm_kept);
    let mut fm_keep_at = Instant::now() + Duration::from_secs(60);
    let mut fm_told = vehicle_state::Radio::default();
    let mut fm_viewed = Instant::now();
    let mut fm_going: Option<(radio::Going, radio::Leave)> = None;
    let fm_gate = radio::Gate::new(RADIO_ON);
    // The car has no known pause for its radio: the media volume goes to 0, and back with Play, another station
    // or another source, and after a restart. The knob in the car ends the pause too.
    let mut fm_silent: Option<volume::Pause> = None;
    let mut fm_restore: Option<volume::Restore> = None;
    let mut fm_left_silent: Option<u8> = std::fs::read_to_string(RADIO_PAUSED).ok().and_then(|s| s.trim().parse().ok());
    let (radio_tx, radio_rx) = channel::<(radio::Go, radio::Leave)>();
    let gate = fm_gate.clone();
    std::thread::spawn(move || radio::work(radio_rx, &gate, &mut CarRadio));
    let (logo_tx, logo_rx) = channel::<radio::Want>();
    let logo_events = to.clone();
    std::thread::spawn(move || {
        let mut finder = radio::Finder::default();
        for want in logo_rx {
            if logo_events.send(Event::Logos(finder.find(&want))).is_err() {
                return;
            }
        }
    });
    let mut logos_note = String::new();
    let mut fm_signals: Vec<(String, usize)> = Vec::new();

    let mut lines_told: Vec<(&'static str, String)> = Vec::new();
    let mut drive_told: Vec<(&'static str, String)> = Vec::new();
    let mut drive_now: Option<drive::Drive> = None;
    let mut gauges_told = Map::new();
    let mut rear_defog_told: Option<bool> = None;
    let mut rear_defog_asked: Option<(bool, Instant)> = None;
    let mut comfort_told: Vec<(&'static str, bool)> = Vec::new();
    let mut wheel_told: Option<bool> = None;
    let mut wheel_asked: Option<(bool, Instant)> = None;
    let mut precond_told: Option<bool> = None;
    let mut precond_asked_at: Option<Instant> = None;
    let mut next_housekeeping = Instant::now() + Duration::from_secs(2);

    let mut notice_history: Vec<HistoryEntry> = Vec::new();
    let mut notice_hide_at: Option<Instant> = None;

    // Hold off pushing stale pre-command CAN values back over updateNotify while a finger drag / tap settles,
    // avoiding same-turn contradicting updateNotify bursts (e.g. auto:false -> auto:true) that drop iOS CAF.
    const DRAG_HOLDOFF: Duration = Duration::from_millis(450);
    let mut drag_quiet_until: Option<Instant> = None;

    loop {
        let now_wait = Instant::now();
        let mut wait = Duration::from_secs(2);
        if !goals.is_empty() {
            wait = wait.min(Duration::from_millis(50));
        }
        if fm_going.is_some() {
            wait = wait.min(Duration::from_millis(250));
        }
        for deadline in [drag_quiet_until, vol_hold_until, notice_hide_at, Some(next_housekeeping)]
            .into_iter()
            .flatten()
        {
            wait = wait.min(
                deadline
                    .saturating_duration_since(now_wait)
                    .max(Duration::from_millis(20)),
            );
        }

        let event = match events.recv_timeout(wait) {
            Ok(e) => Some(e),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        };
        let mut answers = Vec::new();
        let mut raw_answers: Vec<(u8, Vec<u8>)> = Vec::new();
        let mut is_phone_write = false;

        if let Some(event) = event {
            match event {
                Event::Stopped(e) => return Err(e),
                Event::Car(id, data) => {
                    last_can_rx = Some(Instant::now());
                    if std::mem::take(&mut bus_was_quiet) {
                        // the state kept from before the silence may be old (the buttons work meanwhile)
                        spawn_initial_can_query(sender_prog.clone(), "CAN is back after 2 min of silence");
                    }
                    if frames.take(id, &data) {
                        // Every change of what the phone is shown, the raw frames otherwise every 10 s: counters in
                        // them change all the time, and with a line for each the log ended before the drive did.
                        if logged < 3000 {
                            let values = frames.climate();
                            if last_logged.as_ref().is_none_or(|(at, v)| *v != values || at.elapsed() >= Duration::from_secs(10)) {
                                logged += 1;
                                last_logged = Some((Instant::now(), values.clone()));
                                let values = Value::Object(values);
                                vs_log!("[iap2vs] {} car {id:X} | {} | {values}", uptime(), frames.dump());
                            }
                        }
                        if let Some(c) = copy {
                            let _ = std::fs::write(c, frames.dump());
                        }
                        // Persist quiet/event-driven frames across reboots only when changed (throttled to <= 1/60s)
                        if let Some(kpath) = kept_file {
                            let kept = frames.dump_kept();
                            if !kept.is_empty()
                                && kept != last_kept_written
                                && last_kept_at.is_none_or(|t| t.elapsed() >= Duration::from_secs(60))
                                && replace(kpath, format!("{kept}\n").as_bytes()).is_ok()
                            {
                                last_kept_written = kept;
                                last_kept_at = Some(Instant::now());
                            }
                        }
                        let resolved_seats = match frames.seat_options() {
                            [Some(d), Some(p)] => Some([d, p]),
                            [Some(d), None] => {
                                let cur = climate_can::seats();
                                Some([d, if cur[1] != 7 { cur[1] } else { d }])
                            }
                            [None, Some(p)] => {
                                let cur = climate_can::seats();
                                Some([if cur[0] != 7 { cur[0] } else { p }, p])
                            }
                            [None, None] => None,
                        };
                        let resolved_rear = match frames.rear_seat_options() {
                            [Some(rl), Some(rr)] => Some([rl, rr]),
                            [Some(rl), None] => {
                                let cur = climate_can::rear_seats();
                                Some([rl, cur[1]])
                            }
                            [None, Some(rr)] => {
                                let cur = climate_can::rear_seats();
                                Some([cur[0], rr])
                            }
                            [None, None] => None,
                        };
                        let front_changed = resolved_seats.is_some_and(climate_can::set_seats);
                        let rear_changed = resolved_rear.is_some_and(climate_can::set_rear_seats);
                        if (front_changed || rear_changed)
                            && let Some((info_path, saved_path)) = info
                        {
                            advertised_profile = Profile::detect(allow_path);
                            climate_can::set_is_2d(advertised_profile.is_2d);
                            save_seats_and_info(info_path, saved_path, &advertised_profile);
                        }
                    }
                }
                Event::Volumes(list) => {
                    let step = |at: usize| list.get(at).copied().unwrap_or(255);
                    if let Some(&m) = list.get(28)
                        && m > 0
                        && m <= volume::STEPS
                    {
                        last_non_muted_media = m;
                    }
                    vs_log!(
                        "[iap2vs] {} volume: media {}, nav {}, phone {}, Siri {} (of {})",
                        uptime(),
                        step(28),
                        step(11),
                        step(8),
                        step(10),
                        volume::STEPS
                    );
                    vol_list = list;
                    if session.is_some() && vol_hold_until.is_none() {
                        let told = state.set_gauges(&volume::levels(&vol_list));
                        if tells_car_volume(active_profile.ultra, Path::new(VOLUME_LIVE)) {
                            answers.extend(told);
                        }
                    }
                }
                Event::Radio(name, data) if name == radio::SOURCE => {
                    if let Some(s) = data.first().map(|b| u16::from(*b)).filter(|s| fm.source() != Some(*s)) {
                        vs_log!("[iap2vs] {} radio: the car plays source {s}", uptime());
                        fm.set_source(s);
                    }
                }
                Event::Radio(name, data) if name == radio::APP => fm.take_app(radio::App::read(&data)),
                Event::Logos(found) => {
                    if found.note != logos_note {
                        logos_note = found.note.clone();
                        vs_log!("[iap2vs] {} radio: {logos_note}", uptime());
                    }
                    fm.found(found);
                }
                Event::Radio(name, data) => {
                    let known = fm.take(&data, now_wait);
                    // each kind once: which signal carries what has not been seen in a car yet
                    if fm_signals.len() < 24 && !fm_signals.iter().any(|(n, l)| *n == name && *l == data.len()) {
                        vs_log!("[iap2vs] {} radio: {name}, {} B{}", uptime(), data.len(), if known { "" } else { " (not used)" });
                        fm_signals.push((name, data.len()));
                    }
                }
                Event::Notice(line) => {
                    if let Some(notice) = parse_notice(&line, &active_profile.vehicle_name) {
                        vs_log!(
                            "[iap2vs] {} notice: {} | {} ({})",
                            uptime(),
                            notice.title,
                            notice.text,
                            notice.symbol
                        );
                        let updates =
                            push_notice(&mut notice_history, &mut state, notice, &mut notice_hide_at);
                        if session.is_some() {
                            answers.extend(updates);
                        }
                    }
                }
                Event::Phone(lane, tag, message) => {
                    let mut restored_catchup: Vec<(Lane, Vec<u8>)> = Vec::new();
                    if session != Some(tag) {
                        // Refresh advertised profile if vs_cmd, IONIQ Tools, or late-spawning HMI
                        // processes changed vehicle detection before this new connection
                        let mut detected = Profile::detect(allow_path);
                        // the drive rows as the phone has just read them in /info, whatever the file says by now
                        detected.drive = info.and_then(|(i, _)| drive::described(i)).unwrap_or(advertised_profile.drive);
                        if detected != advertised_profile {
                            climate_can::set_is_2d(detected.is_2d);
                            climate_can::set_rhd(detected.rhd);
                            vs_log!(
                                "[iap2vs] {} profile refreshed: {} (ev={}, 2d={}, rhd={}, ultra={}, apps={}, cmd_all={})",
                                uptime(),
                                detected.vehicle_name,
                                detected.is_ev,
                                detected.is_2d,
                                detected.rhd,
                                detected.ultra,
                                detected.apps,
                                detected.cmd_all
                            );
                            advertised_profile = detected;
                            if let Some((info_path, _)) = info {
                                let _ = write_info_plist(info_path, &advertised_profile);
                            }
                        }
                        session = Some(tag);
                        // what the phone before asked for is not started any more; the end of a pause is
                        fm_gate.new_session();
                        fm_going = None;
                        session_started_at = Some(Instant::now());
                        active_profile = advertised_profile.clone();
                        state = build_car(&active_profile);
                        ui_sync.reopen();
                        if let Some(dark) = detect_vehicle_dark() {
                            let _ = ui_sync.set_dark(dark);
                        }
                        goals.clear();
                        goals.set_ultra(active_profile.ultra || active_profile.apps);
                        if !frames.has_live_climate_frames() {
                            spawn_initial_can_query(sender_prog.clone(), "new phone session without live climate frames");
                        }
                        drag_quiet_until = None;
                        vol_hold_until = None;
                        vol_asked.clear();
                        lines_told.clear();
                        drive_told.clear();
                        gauges_told.clear();
                        rear_defog_told = None;
                        rear_defog_asked = None;
                        comfort_told.clear();
                        wheel_told = None;
                        wheel_asked = None;
                        precond_told = None;
                        precond_asked_at = None;

                        // Prime initial state before handling configRequest/registerRequest
                        let _ = state.set_climate(&frames.climate());
                        for (row, text) in frames.car_lines_lang(active_profile.lang.code()) {
                            let _ = state.set_setting(row, &json!(text));
                            lines_told.push((row, text));
                        }
                        if active_profile.drive {
                            drive_now = drive::Drive::read();
                            for (row, text) in drive_now.clone().unwrap_or_default().lines() {
                                let _ = state.set_setting(row, &json!(text));
                                drive_told.push((row, text));
                            }
                        }
                        let g = frames.gauges();
                        if !g.is_empty() {
                            let _ = state.set_gauges(&g);
                            gauges_told = g;
                        }
                        if !vol_list.is_empty() {
                            let _ = state.set_gauges(&volume::levels(&vol_list));
                        }
                        if active_profile.radio {
                            fm_told = fm.view(Instant::now());
                            let _ = state.set_radio(&fm_told);
                        }
                        if let Some(rd) = frames.rear_defog() {
                            let _ = state.set_setting("rear_defog", &json!(rd));
                            rear_defog_told = Some(rd);
                        }
                        for (row, _, on) in comfort_switches(&frames) {
                            let _ = state.set_setting(row, &json!(on));
                            comfort_told.push((row, on));
                        }
                        if let Some(w) = frames.wheel_heat() {
                            let _ = state.set_setting("wheel", &json!(w));
                            wheel_told = Some(w);
                        }
                        if active_profile.precond_script.is_some() {
                            let pr = precond_running();
                            let _ = state.set_setting("precond", &json!(pr));
                            precond_told = Some(pr);
                        }
                        if !notice_history.is_empty() {
                            let _ = state.set_history(notice_history.clone());
                        }
                        // If iap2vs restarted while the same CarPlay session tag remained active,
                        // restore its registerRequest subscriptions so updateNotify keeps flowing (#2).
                        if let Some(saved_iids) = load_followed_for_tag(FOLLOWED_CACHE_PATH, tag) {
                            let count = saved_iids.len();
                            restored_catchup = state.restore_followed(&saved_iids);
                            vs_log!(
                                "[iap2vs] {} restored {count} followed characteristics for active session {tag:08x}",
                                uptime()
                            );
                        }
                        vs_log!(
                            "[iap2vs] {} new phone session {tag:08x} ({}, rhd={}, ultra={})",
                            uptime(),
                            active_profile.vehicle_name,
                            active_profile.rhd,
                            active_profile.ultra
                        );
                    }

                    if lane == 2 {
                        let replies = ui_sync.handle(&message);
                        let bytes_out: usize = replies.iter().map(Vec::len).sum();
                        for r in replies {
                            raw_answers.push((2, r));
                        }
                        if !restored_catchup.is_empty() {
                            answers.extend(restored_catchup);
                        }
                        vs_log!(
                            "[iap2vs] {} lane 2 (uiSync): {} B in, {} answer(s), {} B out",
                            uptime(),
                            message.len(),
                            raw_answers.len(),
                            bytes_out
                        );
                    } else {
                        let vol_writes = volumes_written(&message);
                        let from = if lane == 1 { Lane::High } else { Lane::Normal };
                        let prev_followed_count = state.followed_iids().len();
                        answers = state.handle(from, &message);
                        if !restored_catchup.is_empty() {
                            answers.extend(restored_catchup);
                        }
                        let cur_followed = state.followed_iids();
                        if cur_followed.len() != prev_followed_count {
                            save_followed_for_tag(FOLLOWED_CACHE_PATH, tag, &cur_followed);
                        }

                        // Sync dismissed notification history items
                        for hidden_id in state.take_hidden_by_phone() {
                            if let Some(entry) = notice_history.iter_mut().find(|e| e.id == hidden_id) {
                                entry.hidden = true;
                            }
                        }

                        // only the last station: turning the dial on the phone gives many. A Play with it is no wish of its own.
                        let mut wishes = state.take_radio_commands();
                        let play = radio::plays(&wishes);
                        let last = wishes.iter().rposition(|w| !matches!(w, RadioCommand::Play | RadioCommand::Source(_))).or(wishes.len().checked_sub(1));
                        if let Some(wish) = last.map(|n| wishes.swap_remove(n)) {
                            let now = Instant::now();
                            // the setting is read again for each wish: read-only <-> full needs no new connection
                            let ask = match fm_gate.leave() {
                                Some(leave) => fm.wish(&wish, now).map(|go| (go, leave)),
                                None => {
                                    // a pause from before: Play gives back the volume that we took
                                    fm.paused &= !play;
                                    Err("read-only")
                                }
                            };
                            match ask {
                                Ok((go, leave)) => {
                                    if go == radio::Go::Pause {
                                        if let Some(&step) = vol_list.get(28).filter(|s| (1..=volume::STEPS).contains(*s)) {
                                            // first the file: the volume must not stay at 0 for good
                                            let kept = replace(RADIO_PAUSED, step.to_string().as_bytes());
                                            vs_log!("[iap2vs] {} radio: pause, media volume {step} -> 0 ({kept:?})", uptime());
                                            if kept.is_ok() {
                                                let _ = vol_set_tx.send((144, 0));
                                                fm_silent = Some(volume::Pause::new(step, now));
                                                fm_restore = None; // of the pause before
                                                fm.paused = true;
                                            }
                                        }
                                    } else {
                                        // Play, or another station: the sound is wanted
                                        fm.paused = false;
                                    }
                                    match (&go, fm_going.as_mut()) {
                                        (radio::Go::Start(radio::FM, Some(s)), Some((going, l))) if going.starts() && *l == leave => {
                                            going.instead(*s);
                                        }
                                        (radio::Go::Start(source, s), _) => {
                                            fm_going = Some((radio::Going::new(*source, *s, now), leave.clone()));
                                        }
                                        (radio::Go::Tune(s), _) => {
                                            fm_going = Some((radio::Going::tuning(*s, now), leave.clone()));
                                        }
                                        _ => {}
                                    }
                                    if !matches!(go, radio::Go::Pause | radio::Go::Resume) {
                                        let _ = radio_tx.send((go, leave));
                                    }
                                }
                                Err(why) => vs_log!("[iap2vs] {} radio: phone asked for {wish:?} - nothing sent ({why})", uptime()),
                            }
                        }

                        // 1. Handle Car Page buttons and switches
                        for (row_id, on) in state.take_settings_written() {
                            match row_id.as_str() {
                                "home" => {
                                    std::thread::spawn(|| {
                                        let res = volume::request_home_screen();
                                        vs_log!(
                                            "[iap2vs] {} car page: Car home screen -> {}",
                                            uptime(),
                                            res.err().unwrap_or_else(|| "ok".into())
                                        );
                                    });
                                }
                                "ioniq_tools" => {
                                    if let Some(script) = active_profile.tools_script.clone() {
                                        std::thread::spawn(move || {
                                            let st = std::process::Command::new("/bin/sh")
                                                .arg(&script)
                                                .arg("open_control")
                                                .arg("carplay")
                                                .stdin(std::process::Stdio::null())
                                                .stdout(std::process::Stdio::null())
                                                .stderr(std::process::Stdio::null())
                                                .status();
                                            // Fallback for older ioniq-starkey.sh (< v2.9.0-beta10) lacking `open_control`:
                                            // bump `/run/ioniqapp/starkey.n` directly without overwriting `starkey_mode` (#176).
                                            if !st.is_ok_and(|s| s.success()) {
                                                let prev_cnt = std::fs::read_to_string("/run/ioniqapp/starkey.n")
                                                    .ok()
                                                    .and_then(|s| s.split_whitespace().next()?.parse::<u64>().ok())
                                                    .unwrap_or(0);
                                                let now_s = SystemTime::now()
                                                    .duration_since(UNIX_EPOCH)
                                                    .map_or(0, |d| d.as_secs());
                                                let line = format!("{} {}\n", prev_cnt.saturating_add(1), now_s);
                                                let _ = std::fs::create_dir_all("/run/ioniqapp");
                                                let _ = replace("/run/ioniqapp/starkey.n", line.as_bytes());
                                            }
                                            let res = volume::request_home_screen();
                                            vs_log!(
                                                "[iap2vs] {} car page: Open IONIQ Tools -> {}",
                                                uptime(),
                                                res.err().unwrap_or_else(|| "ok".into())
                                            );
                                        });
                                    }
                                }
                                "sli" => {
                                    if !allowed().allows_all() {
                                        vs_log!("[iap2vs] {} car page: sli refused (read-only)", uptime());
                                    } else if let Some(script) = active_profile.sli_script.clone() {
                                        spawn_script(script, "trigger", "Mute speed-limit warning");
                                        let (nt, nb) = match active_profile.lang {
                                            Lang::De => (
                                                "Tempolimit-Warnung",
                                                "Stummschaltung an Fahrzeugeinstellungen gesendet.",
                                            ),
                                            Lang::Fr => (
                                                "Alerte de survitesse",
                                                "Commande envoyée aux réglages du véhicule.",
                                            ),
                                            Lang::It => (
                                                "Avviso limite velocità",
                                                "Comando inviato alle impostazioni veicolo.",
                                            ),
                                            Lang::Sv => (
                                                "Hastighetsvarning",
                                                "Ljud av skickat till fordonsinställningarna.",
                                            ),
                                            Lang::Tr => (
                                                "Hız sınırı uyarısı",
                                                "Susturma komutu araç ayarlarına gönderildi.",
                                            ),
                                            Lang::Pl => (
                                                "Ostrzeżenie o limicie prędkości",
                                                "Wysłano wyciszenie do ustawień pojazdu.",
                                            ),
                                            Lang::Es => (
                                                "Aviso de límite de velocidad",
                                                "Silencio enviado a los ajustes del vehículo.",
                                            ),
                                            Lang::Sk => (
                                                "Upozornenie na rýchlosť",
                                                "Stíšenie odoslané do nastavení vozidla.",
                                            ),
                                            Lang::Da => (
                                                "Hastighedsadvarsel",
                                                "Lydløs sendt til bilens indstillinger.",
                                            ),
                                            Lang::En => (
                                                "Speed-limit warning",
                                                "Mute sent to vehicle settings.",
                                            ),
                                        };
                                        let notice = Notice {
                                            symbol: "speedometer".into(),
                                            title: nt.into(),
                                            text: nb.into(),
                                        };
                                        answers.extend(push_notice(
                                            &mut notice_history,
                                            &mut state,
                                            notice,
                                            &mut notice_hide_at,
                                        ));
                                    }
                                }
                                "precond" => {
                                    if !allowed().allows_all() {
                                        let actual = precond_running();
                                        vs_log!(
                                            "[iap2vs] {} car page: precond -> {on} refused (read-only), reverting to {actual}",
                                            uptime()
                                        );
                                        answers.extend(state.set_setting("precond", &json!(actual)));
                                        precond_told = Some(actual);
                                    } else if let Some(script) = active_profile.precond_script.clone() {
                                        if precond_running() != on {
                                            spawn_script(
                                                script,
                                                if on { "start" } else { "stop" },
                                                "Battery pre-conditioning",
                                            );
                                            precond_told = Some(on);
                                            precond_asked_at = Some(Instant::now());
                                            let (nt, nb) = match (active_profile.lang, on) {
                                                (Lang::De, true) => (
                                                    "Batterie-Vorkonditionierung",
                                                    "Angefordert — Heizung startet in ~1 Min., falls Akku kalt.",
                                                ),
                                                (Lang::De, false) => ("Batterie-Vorkonditionierung", "Gestoppt."),
                                                (Lang::Fr, true) => (
                                                    "Préconditionnement batterie",
                                                    "Demandé — chauffage dans ~1 min si la batterie est froide.",
                                                ),
                                                (Lang::Fr, false) => ("Préconditionnement batterie", "Arrêté."),
                                                (Lang::It, true) => (
                                                    "Precondizionamento batteria",
                                                    "Richiesto — avvio entro ~1 min se la batteria è fredda.",
                                                ),
                                                (Lang::It, false) => ("Precondizionamento batteria", "Interrotto."),
                                                (Lang::Sv, true) => (
                                                    "Batteriförkonditionering",
                                                    "Begärd — värmning startar inom ~1 min om batteriet är kallt.",
                                                ),
                                                (Lang::Sv, false) => ("Batteriförkonditionering", "Stoppad."),
                                                (Lang::Tr, true) => (
                                                    "Batarya ön ısıtma",
                                                    "İstendi — batarya soğuksa ~1 dk içinde ısıtma başlar.",
                                                ),
                                                (Lang::Tr, false) => ("Batarya ön ısıtma", "Durduruldu."),
                                                (Lang::Pl, true) => (
                                                    "Przygotowanie baterii",
                                                    "Zlecono — grzanie zacznie się za ok. 1 min, jeśli bateria jest zimna.",
                                                ),
                                                (Lang::Pl, false) => ("Przygotowanie baterii", "Zatrzymane."),
                                                (Lang::Es, true) => (
                                                    "Preacondicionamiento de la batería",
                                                    "Solicitado — la calefacción comienza en ~1 min si la batería está fría.",
                                                ),
                                                (Lang::Es, false) => ("Preacondicionamiento de la batería", "Detenido."),
                                                (Lang::Sk, true) => (
                                                    "Príprava batérie",
                                                    "Vyžiadaná — ohrev začne asi o 1 min, ak je batéria studená.",
                                                ),
                                                (Lang::Sk, false) => ("Príprava batérie", "Zastavená."),
                                                (Lang::Da, true) => (
                                                    "Batteriforvarmning",
                                                    "Anmodet - opvarmning starter inden for ca. 1 min., hvis batteriet er koldt.",
                                                ),
                                                (Lang::Da, false) => ("Batteriforvarmning", "Stoppet."),
                                                (Lang::En, true) => (
                                                    "Battery pre-conditioning",
                                                    "Requested — heating starts within ~1 min if pack is cold.",
                                                ),
                                                (Lang::En, false) => ("Battery pre-conditioning", "Stopped."),
                                            };
                                            let notice = Notice {
                                                symbol: "bolt.car".into(),
                                                title: nt.into(),
                                                text: nb.into(),
                                            };
                                            answers.extend(push_notice(
                                                &mut notice_history,
                                                &mut state,
                                                notice,
                                                &mut notice_hide_at,
                                            ));
                                        }
                                    }
                                }
                                "rear_defog" => {
                                    let rear_live_ok = frames.has_live_climate_frames()
                                        && (frames.has_live_rear_defog_frame() || frames.rear_defog().is_none());
                                    if allowed().allows_all() && rear_live_ok {
                                        if frames.rear_defog() != Some(on) {
                                            let mut req = Map::new();
                                            req.insert("rearWindowHeating".into(), json!(i32::from(on)));
                                            let now = Instant::now();
                                            for line in goals.ask(
                                                allowed(),
                                                &["rearWindowHeating"],
                                                &req,
                                                &frames,
                                                now,
                                            ) {
                                                vs_log!("[iap2vs] {} car page: {line}", uptime());
                                            }
                                            rear_defog_asked = Some((on, now));
                                            rear_defog_told = Some(on);
                                        }
                                    } else {
                                        let actual = frames.rear_defog().unwrap_or(false);
                                        vs_log!(
                                            "[iap2vs] {} car page: rear_defog -> {on} refused (read-only or no live climate frames), reverting to {actual}",
                                            uptime()
                                        );
                                        answers.extend(state.set_setting("rear_defog", &json!(actual)));
                                        rear_defog_told = Some(actual);
                                    }
                                }
                                "wheel" => {
                                    if allowed().allows_all()
                                        && !climate_can::is_2d()
                                        && frames.has_live_wheel_frame()
                                    {
                                        if frames.wheel_heat() != Some(on) {
                                            vs_log!(
                                                "[iap2vs] {} car page: wheel_heat -> {on} (car={:?})",
                                                uptime(),
                                                frames.wheel_heat()
                                            );
                                            if let Some(out) = &out {
                                                let _ = out.try_send(wheel_heat_press());
                                            }
                                            wheel_asked = Some((on, Instant::now()));
                                            wheel_told = Some(on);
                                        }
                                    } else {
                                        let actual = frames.wheel_heat().unwrap_or(false);
                                        vs_log!(
                                            "[iap2vs] {} car page: wheel_heat -> {on} refused (read-only or no live 0x418 frame), reverting to {actual}",
                                            uptime()
                                        );
                                        answers.extend(state.set_setting("wheel", &json!(actual)));
                                        wheel_told = Some(actual);
                                    }
                                }
                                row if comfort_wish(row, on, &frames, &goals).is_some() => {
                                    let now = Instant::now();
                                    drag_quiet_until = Some(now + DRAG_HOLDOFF);
                                    // the phone already shows its own tap: remember that, so that the car's
                                    // state goes back to it when nothing comes of the command
                                    if let Some((r, _, _)) =
                                        comfort_switches(&frames).into_iter().find(|(r, _, _)| *r == row)
                                    {
                                        comfort_told.retain(|(t, _)| *t != r);
                                        comfort_told.push((r, on));
                                    }
                                    if let Some((key, target)) = comfort_wish(row, on, &frames, &goals) {
                                        let wish = Map::from_iter([(key.to_string(), target)]);
                                        for line in goals.ask(allowed(), &[key], &wish, &frames, now) {
                                            vs_log!("[iap2vs] {} car page: {line}", uptime());
                                        }
                                    }
                                }
                                other => {
                                    vs_log!("[iap2vs] {} car page: unknown row '{other}' -> {on}", uptime());
                                }
                            }
                        }

                        // 2. Handle Car Volume writes
                        if !vol_writes.is_empty() && !vol_list.is_empty() {
                            let settled = session_started_at
                                .is_some_and(|t| t.elapsed() >= Duration::from_secs(2));
                            if allowed().allows_all() && settled {
                                let cap = read_volume_cap();
                                for vw in vol_writes {
                                    match vw {
                                        VolWrite::Level(name, level) => {
                                            if let Some((kind, step)) =
                                                volume::wanted(name, level, &vol_list, cap, &vol_asked)
                                            {
                                                vs_log!(
                                                    "[iap2vs] {} volume: phone set {name}={level:.2} -> source {kind} step {step} (cap {cap})",
                                                    uptime()
                                                );
                                                let _ = vol_set_tx.send((kind, step));
                                                volume::remember(&mut vol_asked, kind, step);
                                                vol_hold_until =
                                                    Some(Instant::now() + Duration::from_millis(900));
                                            }
                                        }
                                        VolWrite::Mute(mute) => {
                                            let target = if mute {
                                                0
                                            } else {
                                                last_non_muted_media.min(cap)
                                            };
                                            if vol_list.get(28).is_none_or(|&now| volume::differs(144, target, now, &vol_asked)) {
                                                vs_log!(
                                                    "[iap2vs] {} volume: phone mute={mute} -> media step {target}",
                                                    uptime()
                                                );
                                                let _ = vol_set_tx.send((144, target));
                                                volume::remember(&mut vol_asked, 144, target);
                                                vol_hold_until =
                                                    Some(Instant::now() + Duration::from_millis(900));
                                            }
                                        }
                                    }
                                }
                            } else {
                                vs_log!(
                                    "[iap2vs] {} volume: phone moved volume slider ({}) - snapping back to car's volume",
                                    uptime(),
                                    if !settled { "within 2 s of connect" } else { "read-only" }
                                );
                                answers.extend(state.set_gauges(&volume::levels(&vol_list)));
                            }
                        }

                        // 3. Handle Climate writes
                        let keys = written(&message);
                        if !keys.is_empty() {
                            is_phone_write = true;
                            let now = Instant::now();
                            drag_quiet_until = Some(now + DRAG_HOLDOFF);
                            let phone = state.climate().unwrap_or_default();
                            for line in goals.ask(allowed(), &keys, &phone, &frames, now) {
                                vs_log!("[iap2vs] {} {line}", uptime());
                            }
                        }
                        vs_log!(
                            "[iap2vs] {} lane {lane}: {} B in, {} answer(s), {} B out",
                            uptime(),
                            message.len(),
                            answers.len(),
                            answers.iter().map(|(_, m)| m.len()).sum::<usize>()
                        );
                    }
                }
            }
        }

        if !goals.is_empty() {
            if allowed() == Allowed::Nothing {
                goals.clear();
            }
            let (list, log) = goals.next(&frames, Instant::now());
            for line in log {
                vs_log!("[iap2vs] {} {line}", uptime());
            }
            if let (false, Some(out)) = (list.is_empty(), &out) {
                let _ = out.try_send(list);
            }
        }

        let now = Instant::now();
        if now >= next_housekeeping {
            next_housekeeping = now + Duration::from_secs(if session.is_none() { 1 } else { 2 });
            if last_can_rx.is_some_and(|t| now.saturating_duration_since(t) >= Duration::from_secs(120)) {
                last_can_rx = None;
                bus_was_quiet = true;
                let _ = frames.forget_live();
            }
            drive_now = drive::Drive::read();
            // The first session never ends for this program, and the next phone connection reads cpaac.vspi before
            // it says anything here. So the file follows now; the running session keeps the rows it has.
            if session.is_some() && drive_now.is_some() != advertised_profile.drive {
                advertised_profile.drive = drive_now.is_some();
                let res = info.map_or(Ok(()), |(i, _)| write_info_plist(i, &advertised_profile));
                vs_log!(
                    "[iap2vs] {} drive data (beta): rows {} from the next connection on{}",
                    uptime(),
                    if advertised_profile.drive { "there" } else { "gone" },
                    res.err().map_or_else(String::new, |e| format!(" ({e})"))
                );
            }
            // Keep cpaac.vspi synced while no session is active if vs_cmd, cpaac.rhd, or scripts changed
            if session.is_none() {
                let detected = Profile::detect(allow_path);
                if detected != advertised_profile {
                    // here too: the new session compares with this profile and finds nothing to change
                    climate_can::set_is_2d(detected.is_2d);
                    climate_can::set_rhd(detected.rhd);
                    vs_log!(
                        "[iap2vs] {} profile changed before the phone connected: {} (ev={}, 2d={}, rhd={})",
                        uptime(), detected.vehicle_name, detected.is_ev, detected.is_2d, detected.rhd
                    );
                    advertised_profile = detected;
                    if let Some((info_path, _)) = info {
                        let _ = write_info_plist(info_path, &advertised_profile);
                    }
                }
            }
            // Flush delayed persistent quiet-frame cache if pending (throttled to <= 1/60s)
            if let Some(kpath) = kept_file {
                let kept = frames.dump_kept();
                if !kept.is_empty()
                    && kept != last_kept_written
                    && last_kept_at.is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(60))
                    && replace(kpath, format!("{kept}\n").as_bytes()).is_ok()
                {
                    last_kept_written = kept;
                    last_kept_at = Some(now);
                }
            }
        }

        // the end of a pause
        let media = vol_list.get(28).copied();
        if let Some(pause) = fm_silent.as_mut() {
            let goes_on = fm.paused && matches!(fm.source(), Some(radio::FM | radio::DAB));
            let end = pause.next(now, media, goes_on);
            if let Some(end) = end {
                match end {
                    volume::PauseEnd::Knob => {
                        let _ = std::fs::remove_file(RADIO_PAUSED);
                    }
                    volume::PauseEnd::Restore(step) => fm_restore = Some(volume::Restore::new(step, now)),
                }
                vs_log!("[iap2vs] {} radio: end of the pause ({end:?})", uptime());
                fm.paused = false;
                fm_silent = None;
            }
        } else if let (Some(step), Some(m)) = (fm_left_silent, media) {
            // this program or the car went off during a pause
            if m == 0 {
                vs_log!("[iap2vs] {} radio: media volume back to {step} after a pause", uptime());
                fm_restore = Some(volume::Restore::new(step.min(volume::STEPS), now));
            } else {
                let _ = std::fs::remove_file(RADIO_PAUSED);
            }
            fm_left_silent = None;
        }
        // The file goes only when the car says that the sound is back: AudioManager can refuse, or be away
        match fm_restore.as_mut().map(|r| r.next(now, media)) {
            Some(volume::Next::Send(step)) => {
                let _ = vol_set_tx.send((144, step));
            }
            Some(volume::Next::Done(back)) => {
                if !back {
                    vs_log!("[iap2vs] {} radio: the car did not take the media volume back", uptime());
                }
                fm_restore = None;
                let _ = std::fs::remove_file(RADIO_PAUSED);
            }
            Some(volume::Next::Wait) | None => {}
        }

        if Path::new(RADIO_ON).exists() && let Some(want) = fm.want(now) {
            let _ = logo_tx.send(want);
        }
        if now >= fm_keep_at {
            fm_keep_at = now + Duration::from_secs(60);
            let text = fm.keep();
            if !text.is_empty() && text != fm_kept {
                if let Err(e) = replace(RADIO_KEPT, text.as_bytes()) {
                    vs_log!("[iap2vs] {} radio: {RADIO_KEPT}: {e}", uptime());
                }
                fm_kept = text;
            }
        }

        if let Some(tag) = session {
            if drag_quiet_until.is_some_and(|until| now >= until) {
                drag_quiet_until = None;
            }
            if vol_hold_until.is_some_and(|until| now >= until) {
                vol_hold_until = None;
                vol_asked.clear();
                if !vol_list.is_empty() {
                    answers.extend(state.set_gauges(&volume::levels(&vol_list)));
                }
            }
            if notice_hide_at.is_some_and(|until| now >= until) {
                notice_hide_at = None;
                answers.extend(state.hide_notice());
            }

            if let Some((step, leave)) = radio::go_on(&mut fm_going, &fm_gate, &fm, now) {
                match step {
                    // still on the way: the next step looks whether the tuner followed
                    radio::Step::Tune(s) => {
                        let _ = radio_tx.send((radio::Go::Tune(s), leave));
                    }
                    radio::Step::NoSound(src) => {
                        vs_log!("[iap2vs] {} radio: the car did not start source {src} (current {:?})", uptime(), fm.source());
                        let notice = radio_off_notice(active_profile.lang, src);
                        answers.extend(push_notice(&mut notice_history, &mut state, notice, &mut notice_hide_at));
                    }
                    radio::Step::NoStation => vs_log!("[iap2vs] {} radio: the tuner did not follow", uptime()),
                    radio::Step::NotAllowed => vs_log!("[iap2vs] {} radio: not allowed any more, no further try", uptime()),
                    _ => {}
                }
            }

            if active_profile.radio && now.saturating_duration_since(fm_viewed) >= Duration::from_millis(250) {
                fm_viewed = now;
                let now_fm = fm.view(now);
                if now_fm != fm_told {
                    if now_fm.fm.stations.len() != fm_told.fm.stations.len() || now_fm.frequency != fm_told.frequency {
                        vs_log!("[iap2vs] {} radio: {} stations, FM {}", uptime(), now_fm.fm.stations.len(), if now_fm.playing && now_fm.band == vehicle_state::RadioBand::Fm { "on" } else { "off" });
                    }
                    answers.extend(state.set_radio(&now_fm));
                    fm_told = now_fm;
                }
            }

            // Reconcile Car Page telemetry lines and gauges
            for (row, text) in frames.car_lines_lang(active_profile.lang.code()) {
                if !lines_told.iter().any(|(r, t)| *r == row && *t == text) {
                    answers.extend(state.set_setting(row, &json!(text)));
                    lines_told.retain(|(r, _)| *r != row);
                    lines_told.push((row, text));
                }
            }
            // Drive data: read with the housekeeping, so at most every 2 s; "-" once IONIQ Tools has stopped writing
            if active_profile.drive {
                for (row, text) in drive_now.clone().unwrap_or_default().lines() {
                    if !drive_told.contains(&(row, text.clone())) {
                        answers.extend(state.set_setting(row, &json!(text)));
                        drive_told.retain(|(r, _)| *r != row);
                        drive_told.push((row, text));
                    }
                }
            }
            let g = frames.gauges();
            if !g.is_empty() && g != gauges_told {
                answers.extend(state.set_gauges(&g));
                gauges_told = g;
            }

            // Reconcile rear window defogger switch (2D 0x15E/0x038 & 3DHigh 0x414/0x4A1, 4 s timeout)
            if let Some((want, asked_at)) = rear_defog_asked {
                if frames.rear_defog() == Some(want) {
                    rear_defog_asked = None;
                } else if now.duration_since(asked_at) >= Duration::from_secs(4) {
                    rear_defog_asked = None;
                    let actual = frames.rear_defog().unwrap_or(false);
                    vs_log!(
                        "[iap2vs] {} car page: rear_defog did not confirm {want}, reverting switch to {actual}",
                        uptime()
                    );
                    answers.extend(state.set_setting("rear_defog", &json!(actual)));
                    rear_defog_told = Some(actual);
                }
            } else if let Some(actual) = frames.rear_defog()
                && rear_defog_told != Some(actual)
            {
                answers.extend(state.set_setting("rear_defog", &json!(actual)));
                rear_defog_told = Some(actual);
            }

            // Reconcile heated steering wheel switch (with 4 s command timeout)
            if let Some((want, asked_at)) = wheel_asked {
                if frames.wheel_heat() == Some(want) {
                    wheel_asked = None;
                } else if now.duration_since(asked_at) >= Duration::from_secs(4) {
                    wheel_asked = None;
                    let actual = frames.wheel_heat().unwrap_or(false);
                    vs_log!(
                        "[iap2vs] {} car page: wheel_heat did not confirm {want}, reverting switch to {actual}",
                        uptime()
                    );
                    answers.extend(state.set_setting("wheel", &json!(actual)));
                    wheel_told = Some(actual);
                }
            } else if let Some(actual) = frames.wheel_heat()
                && wheel_told != Some(actual)
            {
                answers.extend(state.set_setting("wheel", &json!(actual)));
                wheel_told = Some(actual);
            }

            // Reconcile battery pre-conditioning switch (follows external Star-button / UI toggles too)
            if active_profile.precond_script.is_some()
                && precond_asked_at.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(3))
            {
                precond_asked_at = None;
                let runs = precond_running();
                if precond_told != Some(runs) {
                    answers.extend(state.set_setting("precond", &json!(runs)));
                    precond_told = Some(runs);
                }
            }

            // Reconcile the climate switches of the Car page, except those still on their way
            if drag_quiet_until.is_none() {
                for (row, key, on) in comfort_switches(&frames) {
                    if goals.pending(key) || comfort_told.contains(&(row, on)) {
                        continue;
                    }
                    answers.extend(state.set_setting(row, &json!(on)));
                    comfort_told.retain(|(r, _)| *r != row);
                    comfort_told.push((row, on));
                }
            }

            // Reconcile climate characteristics once any active drag gesture settles
            if !is_phone_write && drag_quiet_until.is_none() {
                let mut values = frames.climate();
                values.retain(|k, _| !goals.pending(k));
                for _ in 0..4 {
                    let updates = state.set_climate(&values);
                    if updates.is_empty() {
                        break;
                    }
                    answers.extend(updates);
                }
            }
            if active_profile.ultra
                && let Some(dark) = detect_vehicle_dark()
            {
                for r in ui_sync.set_dark(dark) {
                    raw_answers.push((2, r));
                }
            }
            if !raw_answers.is_empty() {
                send_raw(&mut down, tag, raw_answers)?;
            }
            if !answers.is_empty() {
                send(&mut down, tag, answers)?;
            }
        }
    }
}

fn probe_climate_can(ms: u64) {
    #[cfg(not(target_os = "linux"))]
    {
        println!("can-probe: unsupported on non-linux ({ms} ms)");
    }
    #[cfg(target_os = "linux")]
    {
        use std::collections::BTreeMap;
        const EFF: u32 = 0x8000_0000;
        const RTR: u32 = 0x4000_0000;
        const ERR: u32 = 0x2000_0000;
        // Read-only candidate HVAC/USM CAN IDs across all 4 Gen5W_L families (2D, 3DLow, 3DHigh, 3DExtend).
        const PROBE_IDS: &[u32] = &[
            // 2D / SecondeLow
            0x12A, 0x131, 0x132, 0x133, 0x134, 0x135, 0x15E, 0x16D, 0x19E, 0x19F, 0x1A0,
            // 3DLow / ThirdLow
            0x30A, 0x30B, 0x30D, 0x30E, 0x30F, 0x310, 0x312, 0x31B, 0x31D, 0x323, 0x324, 0x32D,
            0x337, 0x33A, 0x33F, 0x350, 0x357,
            // 3DHigh / ThirdHigh
            0x380, 0x381, 0x382, 0x383, 0x384, 0x414, 0x418, 0x438, 0x453, 0x475, 0x496,
            // 3DExtend (29-bit CAN-FD)
            0x0E03_8001, 0x0E03_8201, 0x0E03_8301, 0x0E03_8401,
        ];
        unsafe {
            let fd = libc::socket(libc::AF_CAN, libc::SOCK_RAW | libc::SOCK_CLOEXEC, libc::CAN_RAW);
            if fd < 0 {
                println!("can-probe: socket failed: {}", io::Error::last_os_error());
                return;
            }
            let filters: Vec<libc::can_filter> = PROBE_IDS
                .iter()
                .map(|&id| {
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
                })
                .collect();
            let _ = libc::setsockopt(
                fd,
                libc::SOL_CAN_RAW,
                libc::CAN_RAW_FILTER,
                filters.as_ptr().cast(),
                (filters.len() * size_of::<libc::can_filter>()) as libc::socklen_t,
            );
            let tv = libc::timeval {
                tv_sec: 0,
                tv_usec: 100_000,
            };
            let _ = libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_RCVTIMEO,
                (&raw const tv).cast(),
                size_of::<libc::timeval>() as libc::socklen_t,
            );
            let mut addr: libc::sockaddr_can = std::mem::zeroed();
            addr.can_family = libc::AF_CAN as _;
            addr.can_ifindex = 0;
            if libc::bind(
                fd,
                (&raw const addr).cast(),
                size_of::<libc::sockaddr_can>() as libc::socklen_t,
            ) < 0
            {
                println!("can-probe: bind failed: {}", io::Error::last_os_error());
                let _ = libc::close(fd);
                return;
            }
            if Path::new("/tmp/CANService").is_file() {
                let _ = request_initial("/tmp/CANService");
            }
            let deadline = Instant::now() + Duration::from_millis(ms);
            let mut seen: BTreeMap<u32, (u32, Vec<u8>)> = BTreeMap::new();
            while Instant::now() < deadline {
                let mut f = [0u8; 16];
                let n = libc::read(fd, f.as_mut_ptr().cast(), f.len());
                if n == 16 {
                    let raw = u32::from_ne_bytes([f[0], f[1], f[2], f[3]]);
                    if raw & (RTR | ERR) == 0 {
                        let id = raw & 0x1FFF_FFFF;
                        let dlc = usize::from(f[4].min(8));
                        let entry = seen.entry(id).or_insert((0, Vec::new()));
                        entry.0 += 1;
                        entry.1 = f[8..8 + dlc].to_vec();
                    }
                }
            }
            let _ = libc::close(fd);
            let has_2d = seen.keys().any(|id| matches!(id, 0x131..=0x135));
            let has_3dlow = seen.keys().any(|id| matches!(id, 0x30D..=0x310));
            let has_3dhigh = seen.keys().any(|id| matches!(id, 0x380 | 0x382));
            let has_3dext = seen
                .keys()
                .any(|id| matches!(id, 0x0E03_8001 | 0x0E03_8201));
            println!(
                "can-probe ({ms} ms, {} unique IDs): families=[2D={has_2d}, 3DLow={has_3dlow}, 3DHigh={has_3dhigh}, 3DExtend={has_3dext}]",
                seen.len()
            );
            for (id, (cnt, data)) in seen {
                let hx: String = data.iter().map(|b| format!("{b:02X}")).collect();
                println!("  {id:03X}#{hx} (count={cnt})");
            }
        }
    }
}

/// Give the media volume from before a pause of the radio back, without a CarPlay session. AudioManager may not be there
/// yet right after a start. The file stays when it does not come, for the next start.
fn unpause(file: &Path, patience: Duration) {
    let Some(step) = std::fs::read_to_string(file).ok().and_then(|s| s.trim().parse::<u8>().ok()) else {
        let _ = std::fs::remove_file(file);
        return;
    };
    let (to, lists) = channel();
    let (set, asked) = channel();
    volume::watch(move |list: Vec<u8>| drop(to.send(list)), asked);
    let end = Instant::now() + patience;
    let mut back: Option<volume::Restore> = None;
    let mut media = None;
    while Instant::now() < end {
        match lists.recv_timeout(Duration::from_millis(100)) {
            Ok(list) => media = list.get(28).copied(),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(_) => return,
        }
        let Some(now_at) = media else { continue };
        if now_at > 0 {
            vs_log!("[iap2vs] {} radio: media volume is {now_at} after a pause", uptime());
            let _ = std::fs::remove_file(file);
            return;
        }
        let r = back.get_or_insert_with(|| volume::Restore::new(step.min(volume::STEPS), Instant::now()));
        match r.next(Instant::now(), media) {
            volume::Next::Send(step) => drop(set.send((144, step))),
            volume::Next::Done(_) => {
                vs_log!("[iap2vs] {} radio: the car did not take the media volume back", uptime());
                return;
            }
            volume::Next::Wait => {}
        }
    }
}

fn main() {
    // for every command: `call` runs as a child of its own and refuses frames by it
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    climate_can::set_nq5_260319(detect_nq5_260319(args.first() == Some(&"run")));
    match args[..] {
        ["describe", ref rest @ ..] if matches!(rest.len(), 0 | 1 | 2 | 3 | 4 | 5) => {
            let (seat_slice, allow_opt) = match rest.len() {
                0 => (&[][..], None),
                1 => (&[][..], Some(rest[0])),
                2 => (rest, None),
                3 => (&rest[..2], Some(rest[2])),
                4 => (rest, None),
                5 => (&rest[..4], Some(rest[4])),
                _ => unreachable!(),
            };
            if !seat_slice.is_empty()
                && let Some((front, rear)) = parse_seats(&seat_slice.join(" "))
            {
                climate_can::set_seats(front);
                climate_can::set_rear_seats(rear);
            }
            let profile = Profile::detect(allow_opt);
            let (key, value) = build_car(&profile).info_entry();
            eprintln!("key {key}");
            io::stdout().write_all(&bplist::encode(&value)).unwrap();
        }
        ["decode", ref list @ ..] => {
            let mut frames = climate_can::Frames::default();
            frames.load(&list.join(" "));
            let mut out = Map::new();
            out.insert("climate".into(), Value::Object(frames.climate()));
            out.insert("gauges".into(), Value::Object(frames.gauges()));
            let lines: Map<String, Value> = frames
                .car_lines()
                .into_iter()
                .map(|(k, v)| (k.into(), json!(v)))
                .collect();
            out.insert("car_page".into(), Value::Object(lines));
            println!("{}", Value::Object(out));
        }
        ["run", up, down, ref rest @ ..] if matches!(rest.len(), 0 | 1 | 3 | 5 | 6 | 7) => {
            let copy = rest.first().copied();
            let commands = rest.get(1).copied().zip(rest.get(2).copied());
            let info = rest.get(3).copied().zip(rest.get(4).copied());
            let kept = rest.get(5).copied();
            let notice_fifo = rest.get(6).copied();
            if let Err(e) = run(up, down, copy, commands, info, kept, notice_fifo) {
                eprintln!("iap2vs: {e}");
                std::process::exit(1);
            }
        }
        // Ultra was switched off during a pause of the radio: nothing else would bring the volume back
        ["unpause"] => unpause(Path::new(RADIO_PAUSED), Duration::from_secs(180)),
        ["call", ref bytes @ ..] if bytes.len() == 11 => {
            let parsed: Option<Vec<u8>> = bytes.iter().map(|b| b.parse().ok()).collect();
            let Some(frame) = parsed.and_then(|v| Frame::try_from(v).ok()).filter(climate_cmd::known) else {
                eprintln!("iap2vs: not a known climate command");
                std::process::exit(2);
            };
            #[cfg(unix)]
            if let Err(e) = climate_cmd::bus::call(&frame) {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
        ["call-pair", delay_s, press_hex, release_hex] => {
            let Ok(delay_ms) = delay_s.parse::<u64>() else {
                eprintln!("iap2vs: invalid delay_ms");
                std::process::exit(2);
            };
            if delay_ms > 300 {
                eprintln!("iap2vs: delay_ms exceeds 300 ms cap");
                std::process::exit(2);
            }
            let (Some(press), Some(release)) = (parse_hex_frame(press_hex), parse_hex_frame(release_hex)) else {
                eprintln!("iap2vs: invalid hex frame");
                std::process::exit(2);
            };
            if !climate_cmd::known(&press) || !climate_cmd::known(&release) {
                eprintln!("iap2vs: not a known climate command pair");
                std::process::exit(2);
            }
            #[cfg(unix)]
            {
                // Ignore SIGTERM across the <=300 ms hold so press-without-release cannot happen.
                unsafe {
                    libc::signal(libc::SIGTERM, libc::SIG_IGN);
                }
                if let Err(e) = climate_cmd::bus::call(&press) {
                    eprintln!("{e}");
                    std::process::exit(1);
                }
                std::thread::sleep(Duration::from_millis(delay_ms));
                // a button must not stay pressed because one D-Bus call failed
                let mut tries = 1;
                while let Err(e) = climate_cmd::bus::call(&release) {
                    eprintln!("release, try {tries}: {e}");
                    if tries == 4 {
                        std::process::exit(1);
                    }
                    tries += 1;
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
        ["tune", on, khz, pi] => {
            if let Err(e) = radio::tune_here(on, khz, pi) {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
        ["ask-initial"] => {
            #[cfg(unix)]
            if let Err(e) = climate_cmd::bus::ask_initial() {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
        ["can-probe", ref rest @ ..] if rest.len() <= 1 => {
            let ms = rest
                .first()
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(1400)
                .clamp(200, 3000);
            probe_climate_can(ms);
        }
        ["fsync", ref paths @ ..] => {
            let mut rc = 0;
            for p in paths {
                if p.is_empty() {
                    continue;
                }
                let opened = OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(p)
                    .or_else(|_| std::fs::File::open(p));
                match opened {
                    Ok(f) => {
                        if f.sync_all().is_err() {
                            rc = 1;
                        }
                    }
                    Err(_) => rc = 1,
                }
            }
            if rc != 0 {
                std::process::exit(rc);
            }
        }
        _ => {
            eprintln!(
                "usage: iap2vs describe [<driver> <passenger> [<rear_left> <rear_right>]] [<allow>]\n       \
                 iap2vs decode <ID#hex>...\n       \
                 iap2vs call <11 bytes>\n       \
                 iap2vs call-pair <delay_ms> <press_hex> <release_hex>\n       \
                 iap2vs ask-initial\n       \
                 iap2vs can-probe [<ms>]\n       \
                 iap2vs fsync <path>...\n       \
                 iap2vs run <up> <down> [<copy> [<allow> <sender> [<info> <seats> [<kept> [<notice_fifo>]]]]]"
            );
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_volume_bar_in_ultra() {
        let live = std::env::temp_dir().join(format!("vs_volume_live.{}", std::process::id()));
        let _ = std::fs::remove_file(&live);
        assert!(tells_car_volume(false, &live));
        assert!(!tells_car_volume(true, &live));
        std::fs::write(&live, "").unwrap();
        assert!(tells_car_volume(true, &live));
        let _ = std::fs::remove_file(&live);
    }

    #[test]
    fn car_page_schema_and_notice_parsing() {
        let p = Profile {
            vehicle_name: "IONIQ 6".into(),
            is_ev: true,
            is_2d: false,
            rhd: false,
            ultra: true,
            apps: false,
            lang: Lang::En,
            seats: [6, 6],
            rear_seats: [0, 0],
            cmd_all: true,
            radio: false,
            drive: false,
            precond_script: Some("/rw_data/ioniqapp/bin/ioniq-precond.sh".into()),
            sli_script: Some("/rw_data/ioniqapp/bin/ioniq-sli.sh".into()),
            tools_script: Some("/rw_data/ioniqapp/bin/ioniq-starkey.sh".into()),
        };
        let rows = car_rows(&p);
        assert!(rows.iter().any(|r| r.id == "home" && r.kind == RowKind::Button));
        assert!(rows.iter().any(|r| r.id == "ioniq_tools" && r.kind == RowKind::Button));
        assert!(rows.iter().any(|r| r.id == "battery"));
        assert!(rows.iter().any(|r| r.id == "wheel" && matches!(r.kind, RowKind::Switch(false))));
        assert!(rows.iter().any(|r| r.id == "precond" && matches!(r.kind, RowKind::Switch(false))));
        assert!(rows.iter().any(|r| r.id == "sli" && r.kind == RowKind::Button));

        let mut car = build_car(&p);
        let (key, val) = car.info_entry();
        assert_eq!(key, "vehicleStateProtocolInfo");
        let encoded = bplist::encode(&val);
        assert!(encoded.starts_with(b"bplist00"));
        assert!(encoded.len() > 10_000);
        assert!(
            encoded.windows(3).any(|w| w == b"DBX"),
            "Ultra description must carry DBX theme variant"
        );
        assert!(
            encoded.windows(15).any(|w| w == b"Cluster_Display"),
            "Ultra description must carry Cluster_Display content accessory"
        );
        assert!(
            !encoded.windows(19).any(|w| w == b"mediaSourceDisabled"),
            "Unbridged DAB/FM media accessory must not be advertised as Radio Disabled"
        );

        let mut p_de = p.clone();
        p_de.lang = Lang::De;
        let rows_de = car_rows(&p_de);
        assert!(rows_de.iter().any(|r| r.id == "range" && r.label == "Reichweite"));
        assert!(rows_de.iter().any(|r| r.id == "wheel" && r.label == "Lenkradheizung" && r.section == "Steuerung"));
        assert_eq!(Lang::parse("de"), Some(Lang::De));
        assert_eq!(Lang::parse("LANG=fr"), Some(Lang::Fr));
        assert_eq!(Lang::parse("it"), Some(Lang::It));

        let mut p_classic = p.clone();
        p_classic.ultra = false;
        let classic_encoded = bplist::encode(&build_car(&p_classic).info_entry().1);
        assert!(!classic_encoded.windows(15).any(|w| w == b"Cluster_Display"));

        let mut ui = ui_sync::UiSync::default();
        ui.reopen();
        assert!(ui.handle(b"").is_empty());

        // set_setting updates line & switch cleanly
        let _ = car.set_setting("battery", &json!("78 %"));
        let _ = car.set_setting("wheel", &json!(true));

        let n1 = parse_notice("bolt.car|Battery|Heating started", "IONIQ 6").unwrap();
        assert_eq!(
            (n1.symbol.as_str(), n1.title.as_str(), n1.text.as_str()),
            ("bolt.car", "Battery", "Heating started")
        );
        let n2 = parse_notice("Door open", "IONIQ 6").unwrap();
        assert_eq!((n2.symbol.as_str(), n2.title.as_str(), n2.text.as_str()), ("car", "IONIQ 6", "Door open"));
        assert!(parse_notice("   ", "IONIQ 6").is_none());
    }

    #[test]
    fn rhd_swaps_driver_and_passenger_layout_keys_in_climate_and_seats() {
        climate_can::with_2d_for_test(false, || {
        fn zone_and_seat_layout(p: &Profile) -> Vec<(i64, String)> {
            let car = build_car(p);
            let (_, val) = car.info_entry();
            let bplist::Value::Dict(top) = val else { panic!("expected dict") };
            let plugin = top
                .iter()
                .find_map(|(k, v)| (k == "pluginConfigs").then_some(v))
                .and_then(|v| match v {
                    bplist::Value::Array(a) => a.first(),
                    _ => None,
                })
                .and_then(|v| match v {
                    bplist::Value::Dict(d) => Some(d),
                    _ => None,
                })
                .expect("pluginConfigs[0]");
            let accs = plugin
                .iter()
                .find_map(|(k, v)| (k == "accessories").then_some(v))
                .and_then(|v| match v {
                    bplist::Value::Array(a) => Some(a),
                    _ => None,
                })
                .expect("accessories");
            let mut out = Vec::new();
            for acc in accs {
                let bplist::Value::Dict(ad) = acc else { continue };
                let Some(bplist::Value::Array(svcs)) = ad.iter().find_map(|(k, v)| (k == "services").then_some(v)) else {
                    continue;
                };
                for svc in svcs {
                    let bplist::Value::Dict(sd) = svc else { continue };
                    let Some(bplist::Value::Int(iid)) = sd.iter().find_map(|(k, v)| (k == "iid").then_some(v)) else {
                        continue;
                    };
                    let iid = *iid as i64;
                    if !matches!(iid, 518 | 532 | 1025 | 1029) {
                        continue;
                    }
                    let Some(bplist::Value::Array(chars)) =
                        sd.iter().find_map(|(k, v)| (k == "characteristics").then_some(v))
                    else {
                        continue;
                    };
                    for ch in chars {
                        let bplist::Value::Dict(cd) = ch else { continue };
                        let is_layout = cd
                            .iter()
                            .any(|(k, v)| k == "type" && matches!(v, bplist::Value::Int(0x3600_0065)));
                        if is_layout
                            && let Some(bplist::Value::String(s)) =
                                cd.iter().find_map(|(k, v)| (k == "initialValue").then_some(v))
                        {
                            out.push((iid, s.clone()));
                        }
                    }
                }
            }
            out.sort_by_key(|(iid, _)| *iid);
            out
        }

        climate_can::set_seats([6, 6]);
        let lhd = Profile {
            vehicle_name: "IONIQ 5".into(),
            is_ev: true,
            is_2d: false,
            rhd: false,
            ultra: true,
            apps: false,
            lang: Lang::En,
            seats: [6, 6],
            rear_seats: [0, 0],
            cmd_all: true,
            radio: false,
            drive: false,
            precond_script: None,
            sli_script: None,
            tools_script: None,
        };
        assert_eq!(
            zone_and_seat_layout(&lhd),
            vec![
                (518, "seat_front_left".into()),
                (532, "seat_front_right".into()),
                (1025, "seat_front_left".into()),
                (1029, "seat_front_right".into()),
            ]
        );

        let mut rhd = lhd.clone();
        rhd.rhd = true;
        assert_eq!(
            zone_and_seat_layout(&rhd),
            vec![
                (518, "seat_front_right".into()),
                (532, "seat_front_left".into()),
                (1025, "seat_front_right".into()),
                (1029, "seat_front_left".into()),
            ]
        );
        });
    }

    #[test]
    fn vehicle_code_comes_from_the_units_own_programs() {
        let sportage = ["/app/bin/AppHomeScreen", "-gui:1", "-vv:26", "-pvv:0x1A", "-dt:4", "-et:0"];
        assert!(climate_can::is_nq5(&parse_vehicle_code(&sportage).unwrap()));
        let ioniq5 = ["/app/bin/ApplicationManager", "-vv:38", "-pvv:0x26", "-et:8"];
        assert!(!climate_can::is_nq5(&parse_vehicle_code(&ioniq5).unwrap()));
        assert_eq!(parse_vehicle_code(&["/bin/grep", "-pvv:0x1A"]), None);
        assert_eq!(parse_vehicle_code(&["/app/bin/AppHomeScreen", "-pvv:"]), None);
        assert_eq!(parse_vehicle_code(&["/app/bin/AppHomeScreen", "-gui:1"]), None);
        assert_eq!(parse_vehicle_code(&[]), None);
    }

    #[test]
    fn parse_oem_cmdline_distinguishes_elantra_2d_ice_and_ev6_ioniq5_3d_ev() {
        let scan = |cmds: &[&[&str]]| {
            let mut non_ev = None;
            let mut can_2d = None;
            let mut saw_cs = false;
            for c in cmds {
                parse_oem_cmdline(c, &mut non_ev, &mut can_2d, &mut saw_cs);
            }
            (non_ev, can_2d)
        };

        // Elantra CN7_PE early boot: only ApplicationManager running at 14.10 s (-dt:3 -et:0 -pvv:0x12)
        let elantra_early = [
            "/app/bin/ApplicationManager",
            "-cv:5",
            "-vv:74",
            "-sv:4211",
            "-dt:3",
            "-et:0",
            "-gui:1",
            "-pvv:0x12",
            "-pitch:0.1269x0.1269",
        ];
        assert_eq!(scan(&[&elantra_early]), (Some(true), Some(true)));
        // With CANService 1 0 0 0 also running (gen_id = 0 => VH_SecondeLowCanParser)
        let elantra_cs = ["/navi/Bin/CANService", "1", "0", "0", "0"];
        assert_eq!(scan(&[&elantra_early, &elantra_cs]), (Some(true), Some(true)));
        // our helper pressing a seat button at that moment runs as CANService too: "120" is not the generation
        let ours = ["/tmp/CANService", "call-pair", "120", "003D08FFFFFFFFF8FFFFFF", "003D08FFFFFFFFFFFFFFFF"];
        assert_eq!(scan(&[&elantra_early, &elantra_cs, &ours]), (Some(true), Some(true)));
        assert_eq!(scan(&[&ours]), (None, None));

        // Kia EV6 260820 (-vv:29 -dt:4 -et:8 -pvv:0x1D, CANService 1 2 0 4): MUST NOT misdetect -pvv:0x1D as 2D!
        let ev6_mgr = [
            "/app/bin/ApplicationManager",
            "-cv:5",
            "-vv:29",
            "-sv:6259",
            "-dt:4",
            "-et:8",
            "-gui:3",
            "-pvv:0x1D",
        ];
        let ev6_cs = ["/navi2/Bin/CANService", "1", "2", "0", "4"];
        assert_eq!(scan(&[&ev6_mgr]), (Some(false), Some(false)));
        assert_eq!(scan(&[&ev6_mgr, &ev6_cs]), (Some(false), Some(false)));

        // IONIQ 5 (-vv:38 -dt:4 -et:8 -pvv:0x26)
        let ioniq5 = ["/app/bin/AppHomeScreen", "-vv:38", "-dt:4", "-et:8", "-pvv:0x26"];
        assert_eq!(scan(&[&ioniq5]), (Some(false), Some(false)));
    }

    #[test]
    fn set_climate_preserves_auto_sync_and_fan_level_8_on_cn7_pe_updates() {
        climate_can::with_2d_for_test(true, || {
            let p = Profile {
                vehicle_name: "Hyundai Elantra".into(),
                is_ev: false,
                is_2d: true,
                rhd: false,
                ultra: true,
                apps: false,
                lang: Lang::En,
                seats: [0, 0],
                rear_seats: [0, 0],
                cmd_all: true,
                radio: false,
                drive: false,
                precond_script: None,
                sli_script: None,
                tools_script: None,
            };
            let mut state = build_car(&p);
            let mut f = climate_can::Frames::default();
            // Replay @Adrixop95's iap2vs.log (247.94 -> 250.26 -> 251.35): AUTO=true, SYNC=true,
            // fan stepping 7 -> 6 -> 5 and partial map (auto filtered by pending()) must NEVER drop auto or sync
            f.load("131#0600000006000000 132#0401001000000008 134#0000000100000000 135#9000000000000000");
            let _ = state.set_climate(&f.climate());
            assert_eq!(state.climate().unwrap()["auto"], json!(true));
            assert_eq!(state.climate().unwrap()["fanAuto"], json!(true));
            assert_eq!(state.climate().unwrap()["zonesSynced"], json!(true));

            // Car steps fanLevel 7 -> 6 while AUTO goal is pending (so "auto"/"fanAuto" are withheld)
            let _ = f.take(0x132, &[0x04, 0x01, 0x00, 0x10, 0x00, 0x00, 0x00, 0x07]);
            let mut partial = f.climate();
            partial.remove("auto");
            partial.remove("fanAuto");
            let _ = state.set_climate(&partial);
            let cur = state.climate().unwrap();
            assert_eq!(cur["fanLevel"], json!(6));
            assert_eq!(cur["auto"], json!(true), "set_climate must not clobber autoClimateOn");
            assert_eq!(cur["fanAuto"], json!(true), "set_climate must not clobber fanAutoMode");

            // Car steps synced temperatures 17.0 -> 21.5 -> 22.0: zonesSynced stays true
            let _ = f.take(0x131, &[0x10, 0, 0, 0, 0x10, 0, 0, 0]);
            let _ = state.set_climate(&f.climate());
            assert_eq!(state.climate().unwrap()["zonesSynced"], json!(true));

            // MAX A/C fanLevel 8 is preserved without clamping to 7
            let _ = f.take(0x131, &[0x01, 0, 0, 0, 0x01, 0, 0, 0]);
            let _ = f.take(0x132, &[0x04, 0x00, 0x01, 0x10, 0x00, 0x00, 0x00, 0x09]);
            let _ = state.set_climate(&f.climate());
            assert_eq!(state.climate().unwrap()["fanLevel"], json!(8));
            assert_eq!(state.climate().unwrap()["maxAc"], json!(true));
        });
    }

    #[test]
    fn rear_defog_row_is_invariant_across_cmd_all_and_followed_restores_updates() {
        climate_can::with_2d_for_test(true, || {
            let p_read = Profile {
                vehicle_name: "Hyundai Elantra".into(),
                is_ev: false,
                is_2d: true,
                rhd: false,
                ultra: true,
                apps: false,
                lang: Lang::En,
                seats: [0, 0],
                rear_seats: [0, 0],
                cmd_all: false,
                radio: false,
                drive: false,
                precond_script: None,
                sli_script: None,
                tools_script: None,
            };
            let mut p_all = p_read.clone();
            p_all.cmd_all = true;

            let rows_read = car_rows(&p_read);
            assert!(
                rows_read
                    .iter()
                    .any(|r| r.id == "rear_defog" && matches!(r.kind, RowKind::Switch(false))),
                "2D Elantra must expose Rear window defogger switch in Car Page"
            );
            // The petrol rows come last and fit even with every other row a real 2D petrol car can have
            // (Ultra + [6,6] heated/ventilated seats + vents + IONIQ Tools + SLI; precond is EV-only in Profile::detect):
            // 4 sections + 23 rows = 27 (ROWS_MAX). An electric 2D car has none of them.
            let petrol = ["coolant", "gearbox", "average_use", "service"];
            let prev_seats = climate_can::seats();
            climate_can::set_seats([6, 6]);
            let mut full = p_read.clone();
            full.seats = [6, 6];
            full.precond_script = None;
            full.sli_script = Some("x".into());
            full.tools_script = Some("x".into());
            let rows = car_rows(&full);
            assert!(rows[rows.len() - 4..].iter().map(|r| r.id.as_str()).eq(petrol));
            let mut car = build_car(&full);
            let _ = car.restore_followed(&(1312..1600).collect::<Vec<i64>>());
            for id in petrol {
                assert!(!car.set_setting(id, &json!("1 km")).is_empty(), "{id} does not reach the phone");
            }
            full.is_ev = true;
            assert!(!car_rows(&full).iter().any(|r| petrol.contains(&r.id.as_str())));
            climate_can::set_seats(prev_seats);
            // vspi.bplist must stay byte-for-byte identical between View (cmd_all=false) and Full Control (cmd_all=true)
            let b_read = bplist::encode(&build_car(&p_read).info_entry().1);
            let b_all = bplist::encode(&build_car(&p_all).info_entry().1);
            assert_eq!(b_read, b_all, "vspi.bplist must not shift across View vs Full Control");

            // Simulate mid-session iap2vs restart (Issue #2 session 01382002):
            // without restore_followed, set_climate returns 0 updateNotify packets;
            // with restore_followed, CAN updates (21.5/21.5 -> 20.0/16.0 LO) emit live updateNotify packets!
            let mut f = climate_can::Frames::default();
            f.load("131#0F0000000F000000 132#0301001000000003 134#0000000100000000 135#9000000000000000 15E#0000000000000001");
            assert_eq!(f.rear_defog(), Some(true));

            let parsed = parse_followed_for_tag("01382002 514 515 516 517 520 525 526 528 530 534 538 545\n", 0x0138_2002).unwrap();
            assert!(parse_followed_for_tag("01382002 520\n", 0x0138_2003).is_none());

            let mut restarted = build_car(&p_all);
            let _ = restarted.set_climate(&f.climate());
            let catchup = restarted.restore_followed(&parsed);
            assert!(!catchup.is_empty(), "restore_followed must push immediate catch-up updateNotify");
            assert_eq!(restarted.followed_iids().len(), parsed.len());

            // Now physical panel moves to 20.0 / Lo (0x0C / 0x01) + SYNC off (0x02): updateNotify MUST fire!
            let _ = f.take(0x131, &[0x0C, 0, 0, 0, 0x01, 0, 0, 0]);
            let _ = f.take(0x134, &[0, 0, 0, 0x02, 0, 0, 0, 0]);
            let updates = restarted.set_climate(&f.climate());
            assert!(
                !updates.is_empty(),
                "set_climate after mid-session restart must emit updateNotify for 20.0 / Lo"
            );
        });
    }

    #[test]
    fn issue63_fan_on_524_maps_to_fan_level_and_iqa03_sli_mode_gate() {
        // IQA-03: SLI tile only advertised when sli_mode exists and is neither empty nor "off"
        assert!(!sli_mode_enabled_text(None));
        assert!(!sli_mode_enabled_text(Some("")));
        assert!(!sli_mode_enabled_text(Some("   \n")));
        assert!(!sli_mode_enabled_text(Some("off")));
        assert!(!sli_mode_enabled_text(Some("OFF\n")));
        assert!(sli_mode_enabled_text(Some("auto")));
        assert!(sli_mode_enabled_text(Some("manual\n")));

        // Issue #63: OPACK writeRequest targeting fanOn (524) maps to "fanLevel" in written()
        let inner = opack::encode(&opack::Value::Dict(vec![
            (opack::Value::str("command"), opack::Value::str("writeRequest")),
            (
                opack::Value::str("values"),
                opack::Value::Dict(vec![(opack::Value::Int(524), opack::Value::Bool(false))]),
            ),
        ]));
        let outer = opack::encode(&opack::Value::Dict(vec![(
            opack::Value::str("pluginData"),
            opack::Value::Data(inner),
        )]));
        assert_eq!(written(&outer), vec!["fanLevel"]);

        // VEH-05: parse_hex_frame round-trips 11-byte press/release frames
        let press = wheel_heat_press();
        assert_eq!(parse_hex_frame(&climate_cmd::hex_compact(&press[0])), Some(press[0]));
        assert_eq!(parse_hex_frame(&climate_cmd::hex_compact(&press[1])), Some(press[1]));
        assert_eq!(parse_hex_frame("04CA08"), None);
    }

    #[test]
    fn radio_is_described_only_when_switched_on() {
        let off = full_profile();
        let on = Profile { radio: true, ..off.clone() };
        let has = |p: &Profile, iid: i64| format!("{:?}", build_car(p).info_entry().1).contains(&format!("\"iid\", Int({iid})"));
        // DAB source, FM source, its frequency, what is playing, the command to tune
        for iid in [4097, 4112, 4117, 4120, 4353, 4364] {
            assert!(!has(&off, iid) && has(&on, iid), "{iid}");
        }
        // each number once, the notifiers too
        let all = format!("{:?}", build_car(&on).info_entry().1);
        for iid in [4120, 4121] {
            assert_eq!(all.matches(&format!("Int({iid})")).count(), 1, "{iid}");
        }

        let mut car = build_car(&on);
        let mut fm = radio::Fm::default();
        let t = Instant::now();
        let mut station = vec![1, 0, 0x23, 0x32, 30, 0x10, 0x01, 10, 0x40];
        station.extend(b"TEST    ");
        assert!(fm.take(&station, t));
        car.set_radio(&fm.view(t));
        // without the accessory nothing is kept and nothing breaks
        assert!(build_car(&off).set_radio(&fm.view(t)).is_empty());
    }

    fn full_profile() -> Profile {
        Profile {
            vehicle_name: "IONIQ 6".into(),
            is_ev: true,
            is_2d: false,
            rhd: false,
            ultra: true,
            apps: false,
            lang: Lang::Fr,
            seats: [6, 6],
            rear_seats: [0, 0],
            cmd_all: true,
            radio: false,
            drive: false,
            precond_script: Some("p".into()),
            sli_script: Some("s".into()),
            tools_script: Some("t".into()),
        }
    }

    fn names(p: &Profile) -> String {
        format!("{:?}", build_car(p).info_entry().1)
    }

    #[test]
    fn drive_data_rows_come_and_go_without_moving_anything() {
        climate_can::with_2d_for_test(true, || {
            let prev = climate_can::seats();
            for (seats, is_ev, full) in [([0, 0], false, false), ([6, 6], false, true), ([6, 6], true, false)] {
                climate_can::set_seats(seats);
                for style in 0..3 {
                    for lang in ["en", "de", "fr", "it", "sv", "tr", "pl", "es", "sk", "da"] {
                        let off = Profile {
                            is_2d: true,
                            is_ev,
                            seats,
                            rear_seats: [0, 0],
                            ultra: style == 2,
                            apps: style == 1,
                            lang: Lang::parse(lang).unwrap(),
                            precond_script: None,
                            ..full_profile()
                        };
                        let on = Profile { drive: true, ..off.clone() };
                        let ids = |p: &Profile| {
                            let v = build_car(p).info_entry().1;
                            let mut out = Vec::new();
                            all_iids(&v, &mut out);
                            out
                        };
                        let (without, with) = (ids(&off), ids(&on));
                        let mut unique = with.clone();
                        unique.sort_unstable();
                        unique.dedup();
                        assert_eq!(unique.len(), with.len(), "an id twice");
                        // what was there stays, in the same order
                        let new: Vec<i64> = with.iter().copied().filter(|i| !without.contains(i)).collect();
                        assert!(with.iter().filter(|i| !new.contains(i)).eq(&without));
                        assert!(new.iter().all(|i| (1281..1536).contains(i) || (5504..5512).contains(i)), "{new:?}");

                        let rows = drive::rows(lang, !is_ev);
                        let shown = rows.len();
                        assert_eq!(new.len(), 4 + 8 * shown, "{lang} style {style} seats {seats:?} ev {is_ev}");
                        let mut car = build_car(&on);
                        let _ = car.restore_followed(&with);
                        for r in &rows[..shown] {
                            assert!(!car.set_setting(&r.id, &json!("1")).is_empty(), "{}", r.id);
                            assert!(car.set_setting(&r.id, &json!("1")).is_empty(), "no news, no message");
                        }
                        assert!(build_car(&off).set_setting("drive_sprint", &json!("1")).is_empty());
                        assert!(rows.iter().all(|r| r.section.to_lowercase().contains("b")), "marked as beta");
                        // the mark that says what the phone was told
                        let dir = std::env::temp_dir().join(format!("iap2vs-vspi-{}", std::process::id()));
                        let f = dir.to_str().unwrap();
                        assert_eq!(drive::described(f), None);
                        for (p, there) in [(&on, true), (&off, false)] {
                            std::fs::write(f, bplist::encode(&build_car(p).info_entry().1)).unwrap();
                            assert_eq!(drive::described(f), Some(there));
                        }
                        std::fs::remove_file(f).unwrap();
                    }
                }
            }
            climate_can::set_seats(prev);
        });
    }

    /// Every id of accessories, services and characteristics in the description, in its order
    fn all_iids(v: &bplist::Value, out: &mut Vec<i64>) {
        match v {
            bplist::Value::Dict(d) => {
                for (k, v) in d {
                    if k == "iid"
                        && let bplist::Value::Int(i) = v
                    {
                        out.push(*i as i64);
                    }
                    all_iids(v, out);
                }
            }
            bplist::Value::Array(a) => a.iter().for_each(|v| all_iids(v, out)),
            _ => {}
        }
    }

    #[test]
    fn ultra_moves_the_vents_to_the_car_page_and_drops_no_row() {
        climate_can::with_2d_for_test(false, || {
            climate_can::set_seats([6, 6]);
            let p = full_profile();
            let rows = car_rows(&p);
            let all = names(&p);
            for r in &rows {
                assert!(all.contains(&format!("{:?}", r.id)), "{} was dropped", r.id);
            }
            for (id, _) in AIR_ROWS {
                assert!(rows.iter().any(|r| r.id == id));
            }
            for (id, _, _) in SEAT_ROWS {
                assert!(rows.iter().any(|r| r.id == id && r.kind == RowKind::Button && r.section == "Sièges"));
            }
            let vents = |p: &Profile| {
                let state = build_car(p);
                state.climate().unwrap().contains_key("ventUpper")
            };
            assert!(!vents(&p));

            // the classic bottom dock stays as it was: vents in the popover, none of these rows
            let classic = Profile { ultra: false, ..p.clone() };
            // the Apps style has the same Climate and Vehicle apps
            let apps = Profile { ultra: false, apps: true, ..p.clone() };
            assert!(!vents(&apps));
            assert_eq!(car_rows(&apps).len(), car_rows(&p).len());
            assert!(vents(&classic));
            assert!(!car_rows(&classic).iter().any(|r| r.id == "climate_on" || r.id == "air_face"));
            // the permission can change during a session: same description
            let read = Profile { cmd_all: false, ..p.clone() };
            assert_eq!(names(&read), all);
            assert_eq!(rows.iter().filter(|r| r.symbol == "windshield.rear.and.heat.waves").count(), 1);

            // heating only: no ventilation button; no seat heating at all: the vents may stay in the card
            climate_can::set_seats([2, 2]);
            let rows = car_rows(&p);
            assert!(rows.iter().any(|r| r.id == "seat_heat_driver"));
            assert!(!rows.iter().any(|r| r.id == "seat_vent_driver"));
            climate_can::set_seats([0, 0]);
            assert!(vents(&p));
            let rows = car_rows(&p);
            assert!(!rows.iter().any(|r| r.id == "air_face" || r.id == "seat_heat_driver"));
            assert!(rows.iter().any(|r| r.id == "seats"));
            climate_can::set_seats([6, 6]);
        });
    }

    #[test]
    fn car_page_taps_become_the_known_commands() {
        climate_can::with_2d_for_test(false, || {
            let mut f = climate_can::Frames::default();
            // running, face, by hand, seats with heating and ventilation: driver heating 1, passenger off (live CAN frames)
            for (id, d) in "E038001#0000001010101001 E038201#0000000100080800 E038301#0000001001000000 E038401#000000010DFF0003 496#36 475#16 414#0000000000000000"
                .split_whitespace()
                .filter_map(climate_can::parse)
            {
                f.take(id, &d);
            }
            let c = f.climate();
            assert_eq!((c["on"].clone(), c["driverSeatHeating"].clone()), (json!(true), json!(1)));
            let now = Instant::now();
            let mut goals = Commands::default();
            let tap = |goals: &mut Commands, row: &str, on: bool| {
                let (key, v) = comfort_wish(row, on, &f, goals).unwrap();
                let wish = Map::from_iter([(key.to_string(), v.clone())]);
                goals.ask(Allowed::All, &[key], &wish, &f, now);
                (key, v)
            };
            assert_eq!(tap(&mut goals, "seat_heat_driver", true), ("driverSeatHeating", json!(0)));
            // the car has not answered yet: the next tap starts from "off"
            assert_eq!(tap(&mut goals, "seat_heat_driver", true), ("driverSeatHeating", json!(3)));
            assert_eq!(tap(&mut goals, "seat_heat_driver", true), ("driverSeatHeating", json!(2)));
            goals.clear();
            assert_eq!(tap(&mut goals, "seat_vent_driver", true), ("driverSeatHeating", json!(-3)));
            assert_eq!(tap(&mut goals, "seat_vent_driver", true), ("driverSeatHeating", json!(-2)));
            goals.clear();

            for (row, on) in [
                ("climate_on", false),
                ("defrost_front", true),
                ("air_face_feet", true),
                ("air_feet", true),
                ("air_feet_glass", true),
                ("air_face", false),
                ("seat_heat_passenger", true),
                ("seat_vent_passenger", true),
            ] {
                goals.clear();
                tap(&mut goals, row, on);
                let (sent, _) = goals.next(&f, now);
                assert!(!sent.is_empty(), "{row} sends nothing");
                assert!(sent.iter().all(climate_cmd::known), "{row}: {sent:?}");
            }
            // only the chosen direction is lit
            let lit: Vec<_> = comfort_switches(&f).into_iter().filter(|s| s.2).map(|s| s.0).collect();
            assert_eq!(lit, ["climate_on", "air_face"]);
            assert!(comfort_wish("home", true, &f, &goals).is_none());
            // read-only: refused, and nothing is pending, so the switch goes back
            goals.clear();
            let wish = Map::from_iter([("on".to_string(), json!(false))]);
            goals.ask(Allowed::Nothing, &["on"], &wish, &f, now);
            assert!(goals.is_empty() && !goals.pending("on"));
        });
    }

    #[test]
    fn split_screen_steps_ultra_down_to_single_display_apps_without_cluster_references() {
        assert_eq!(resolve_style_flags(false, true, false, false), (true, false));
        assert_eq!(resolve_style_flags(false, true, false, true), (false, true));
        assert_eq!(resolve_style_flags(false, false, true, true), (false, true));
        assert_eq!(resolve_style_flags(false, false, false, true), (false, false));
        assert_eq!(resolve_style_flags(true, true, false, true), (false, false));

        climate_can::with_2d_for_test(false, || {
            climate_can::set_seats([6, 6]);
            let full_ultra = full_profile();
            let (u_split, a_split) = resolve_style_flags(false, true, false, true);
            let split_ultra = Profile {
                ultra: u_split,
                apps: a_split,
                ..full_ultra.clone()
            };
            let full_desc = names(&full_ultra);
            let split_desc = names(&split_ultra);
            assert!(full_desc.contains("Cluster_Display"));
            assert!(full_desc.contains("DBX"));
            assert!(
                !split_desc.contains("Cluster_Display") && !split_desc.contains("DBX"),
                "Split-Screen step-down must strip Cluster_Display and DBX variant from vehicleStateProtocolInfo"
            );
            assert!(split_desc.contains("5Seater"));
            assert_eq!(car_rows(&split_ultra).len(), car_rows(&full_ultra).len());
        });
    }

    #[test]
    fn polish_language_parses_and_localizes_car_rows() {
        assert_eq!(Lang::parse("pl"), Some(Lang::Pl));
        assert_eq!(Lang::parse("lang=Polski"), Some(Lang::Pl));
        assert_eq!(Lang::Pl.code(), "pl");
        let p = Profile {
            lang: Lang::Pl,
            ..full_profile()
        };
        let rows = car_rows(&p);
        assert!(rows.iter().any(|r| r.id == "battery" && r.label == "Bateria"));
        assert!(rows.iter().any(|r| r.id == "precond" && r.label == "Przygotowanie baterii"));

        for alias in ["sk", "sk_sk", "sk-sk", "slovenčina", "Slovencina", "slovensky", "lang=Slovak", "SK_SK"] {
            assert_eq!(Lang::parse(alias), Some(Lang::Sk), "{alias}");
        }
        assert_eq!(Lang::Sk.code(), "sk");
        let p_sk = Profile {
            lang: Lang::Sk,
            ..full_profile()
        };
        let rows_sk = car_rows(&p_sk);
        assert!(rows_sk.iter().any(|r| r.id == "battery" && r.label == "Batéria"));
        assert!(rows_sk.iter().any(|r| r.id == "range" && r.label == "Dojazd"));
        assert!(rows_sk.iter().any(|r| r.id == "precond" && r.label == "Príprava batérie"));
        assert_eq!(rows_sk.len(), car_rows(&p).len());

        assert_eq!(Lang::parse("es"), Some(Lang::Es));
        assert_eq!(Lang::parse("lang=Español"), Some(Lang::Es));
        assert_eq!(Lang::Es.code(), "es");
        let p_es = Profile {
            lang: Lang::Es,
            ..full_profile()
        };
        let rows_es = car_rows(&p_es);
        assert!(rows_es.iter().any(|r| r.id == "range" && r.label == "Autonomía"));
        assert!(rows_es.iter().any(|r| r.id == "precond" && r.label == "Preacondicionamiento de la batería"));

        for alias in ["da", "da_dk", "da-dk", "dansk", "lang=Danish", "DA_DK"] {
            assert_eq!(Lang::parse(alias), Some(Lang::Da), "{alias}");
        }
        assert_eq!(Lang::Da.code(), "da");
        let p_da = Profile {
            lang: Lang::Da,
            ..full_profile()
        };
        let rows_da = car_rows(&p_da);
        assert!(rows_da.iter().any(|r| r.id == "battery" && r.label == "Batteri"));
        assert!(rows_da.iter().any(|r| r.id == "range" && r.label == "Rækkevidde"));
        assert!(rows_da.iter().any(|r| r.id == "precond" && r.label == "Batteriforvarmning"));
        assert_eq!(rows_da.len(), car_rows(&p).len());

        // Band-aware radio start-timeout notices (#147):
        assert_eq!(radio_off_notice(Lang::De, radio::FM).title, "UKW ist aus");
        assert_eq!(radio_off_notice(Lang::De, radio::DAB).title, "DAB ist aus");
        assert_eq!(radio_off_notice(Lang::Da, radio::DAB).title, "DAB er slukket");
    }

    #[test]
    fn rear_seat_vspi_services_are_dynamically_gated() {
        assert_eq!(parse_seats("6 6\n"), Some(([6, 6], [0, 0])));
        assert_eq!(parse_seats("6 6 2 2\n"), Some(([6, 6], [2, 2])));
        assert_eq!(parse_seats("6 6 2"), None);

        let seat_layout = |p: &Profile| -> Vec<(i64, String)> {
            let (_, val) = build_car(p).info_entry();
            let bplist::Value::Dict(top) = val else { panic!("expected dict") };
            let plugin = top
                .iter()
                .find_map(|(k, v)| (k == "pluginConfigs").then_some(v))
                .and_then(|v| match v { bplist::Value::Array(a) => a.first(), _ => None })
                .and_then(|v| match v { bplist::Value::Dict(d) => Some(d), _ => None })
                .expect("pluginConfigs[0]");
            let accs = plugin
                .iter()
                .find_map(|(k, v)| (k == "accessories").then_some(v))
                .and_then(|v| match v { bplist::Value::Array(a) => Some(a), _ => None })
                .expect("accessories");
            let mut out = Vec::new();
            for acc in accs {
                let bplist::Value::Dict(ad) = acc else { continue };
                let aiid = ad.iter().find_map(|(k, v)| match (k.as_str(), v) {
                    ("iid", bplist::Value::Int(n)) => Some(*n),
                    _ => None,
                });
                if aiid != Some(1024) { continue; }
                let Some(bplist::Value::Array(svcs)) = ad.iter().find_map(|(k, v)| (k == "services").then_some(v)) else { continue };
                for svc in svcs {
                    let bplist::Value::Dict(sd) = svc else { continue };
                    let kind = sd.iter().find_map(|(k, v)| match (k.as_str(), v) {
                        ("type", bplist::Value::Int(n)) => Some(*n),
                        _ => None,
                    });
                    if kind != Some(0x2200_0001) { continue; }
                    let siid = sd.iter().find_map(|(k, v)| match (k.as_str(), v) {
                        ("iid", bplist::Value::Int(n)) => Some(*n as i64),
                        _ => None,
                    }).unwrap_or(0);
                    let Some(bplist::Value::Array(chs)) = sd.iter().find_map(|(k, v)| (k == "characteristics").then_some(v)) else { continue };
                    for ch in chs {
                        let bplist::Value::Dict(cd) = ch else { continue };
                        let ctype = cd.iter().find_map(|(k, v)| match (k.as_str(), v) {
                            ("type", bplist::Value::Int(n)) => Some(*n),
                            _ => None,
                        });
                        if ctype == Some(0x3600_0065)
                            && let Some(bplist::Value::String(k)) = cd.iter().find_map(|(k, v)| (k == "initialValue").then_some(v))
                        {
                            out.push((siid, k.clone()));
                        }
                    }
                }
            }
            out
        };

        let prev_front = climate_can::seats();
        let prev_rear = climate_can::rear_seats();
        climate_can::set_seats([6, 6]);
        climate_can::set_rear_seats([0, 0]);
        let p_front_only = Profile { seats: [6, 6], rear_seats: [0, 0], ..full_profile() };
        assert_eq!(
            seat_layout(&p_front_only),
            vec![(1025, "seat_front_left".into()), (1029, "seat_front_right".into())]
        );

        climate_can::set_rear_seats([2, 2]);
        let p_with_rear = Profile { seats: [6, 6], rear_seats: [2, 2], ..full_profile() };
        assert_eq!(
            seat_layout(&p_with_rear),
            vec![
                (1025, "seat_front_left".into()),
                (1029, "seat_front_right".into()),
                (1065, "seat_2ndRow_left".into()),
                (1069, "seat_2ndRow_right".into()),
            ]
        );

        // set_climate updates rear seat levels and written() maps 1067/1071 -> rearLeft/rearRightSeatHeating
        let mut car = build_car(&p_with_rear);
        let mut c = Map::new();
        c.insert("rearLeftSeatHeating".into(), json!(3));
        c.insert("rearRightSeatHeating".into(), json!(1));
        let _ = car.set_climate(&c);
        let got = car.climate().unwrap();
        assert_eq!(got["rearLeftSeatHeating"], json!(3));
        assert_eq!(got["rearRightSeatHeating"], json!(1));

        let req = opack::encode(&opack::dict([("pluginData", opack::Value::Data(opack::encode(&opack::dict([
            ("command", opack::Value::str("writeRequest")),
            ("values", opack::Value::Dict(vec![
                (opack::Value::Int(1067), opack::Value::Bool(true)),
                (opack::Value::Int(1071), opack::Value::Bool(false)),
            ])),
        ]))))]));
        assert_eq!(written(&req), vec!["rearLeftSeatHeating", "rearRightSeatHeating"]);

        climate_can::set_seats(prev_front);
        climate_can::set_rear_seats(prev_rear);
    }

    #[test]
    fn rear_seat_car_page_rows_never_truncate_and_step_0x4a2() {
        climate_can::with_2d_for_test(false, || {
            let prev_front = climate_can::seats();
            let prev_rear = climate_can::rear_seats();
            climate_can::set_seats([6, 6]);

            // Without rear seats ([0, 0]), no rear rows are added.
            climate_can::set_rear_seats([0, 0]);
            let p_no_rear = Profile { seats: [6, 6], rear_seats: [0, 0], drive: true, ..full_profile() };
            let rows_no_rear = car_rows(&p_no_rear);
            assert!(!rows_no_rear.iter().any(|r| r.id == "rear_seats" || r.id.starts_with("seat_heat_rear")));

            // Full EV Ultra profile with drive + all tools + front heat/vent + rear 3-step heat:
            // exceeds 27 services and must overflow cleanly into 5120+ with zero duplicate IIDs or dropped rows.
            climate_can::set_rear_seats([2, 2]);
            let p_full = Profile { seats: [6, 6], rear_seats: [2, 2], drive: true, lang: Lang::En, ..full_profile() };
            let rows = car_rows(&p_full);
            assert!(rows.iter().any(|r| r.id == "rear_seats" && r.section == "Seats" && r.label == "Rear seats (left · right)"));
            assert!(rows.iter().any(|r| r.id == "seat_heat_rear_left" && r.section == "Seats" && r.kind == RowKind::Button));
            assert!(rows.iter().any(|r| r.id == "seat_heat_rear_right" && r.section == "Seats" && r.kind == RowKind::Button));
            assert!(!rows.iter().any(|r| r.id == "seat_vent_rear_left" || r.id == "seat_vent_rear_right"));

            let desc = names(&p_full);
            for r in &rows {
                assert!(desc.contains(&format!("{:?}", r.id)), "row {} truncated from vspi", r.id);
            }
            for r in drive::rows("en", false) {
                assert!(desc.contains(&format!("{:?}", r.id)), "beta row {} missing", r.id);
            }
            let v = build_car(&p_full).info_entry().1;
            let mut iids = Vec::new();
            all_iids(&v, &mut iids);
            let total = iids.len();
            iids.sort_unstable();
            iids.dedup();
            assert_eq!(iids.len(), total, "duplicate IID in overflowed Car Page description");

            // Classic mode also exposes rear seats in its own Seats section when equipped.
            let p_classic = Profile { ultra: false, apps: false, ..p_full.clone() };
            let c_rows = car_rows(&p_classic);
            assert!(c_rows.iter().any(|r| r.id == "rear_seats" && r.section == "Seats"));
            assert!(c_rows.iter().any(|r| r.id == "seat_heat_rear_left" && r.section == "Seats"));
            assert!(c_rows.iter().any(|r| r.id == "seat_heat_rear_right" && r.section == "Seats"));

            // Step behavior: 3-step rear left (opt 2) cycles 0 -> 3 -> 2 -> 1 -> 0 and produces 0x4A2 d5 frames.
            let mut f = climate_can::Frames::default();
            for (id, d) in "E038001#0000001010101001 E038201#0000000100080800 E038301#0000001001000000 E038401#000000010DFF0003 438#12 453#11"
                .split_whitespace()
                .filter_map(climate_can::parse)
            {
                f.take(id, &d);
            }
            let now = Instant::now();
            let mut goals = Commands::default();
            for (want_level, want_d5) in [(3, 0x8Fu8), (2, 0x7Fu8), (1, 0x6Fu8), (0, 0x2Fu8)] {
                let (key, val) = comfort_wish("seat_heat_rear_left", true, &f, &goals).unwrap();
                assert_eq!((key, val.clone()), ("rearLeftSeatHeating", json!(want_level)));
                let wish = Map::from_iter([(key.to_string(), val)]);
                goals.ask(Allowed::All, &[key], &wish, &f, now);
                if want_level == 3 {
                    let (sent, _) = goals.next(&f, now);
                    assert_eq!(sent.len(), 2);
                    assert!(sent.iter().all(climate_cmd::known));
                    assert_eq!((sent[0][0], sent[0][1], sent[0][8]), (0x04, 0xA2, want_d5));
                }
            }
            // Verify each individual target maps to its exact 0x4A2 d5 nibble (including off -> 0x2F).
            for (want_level, want_d5) in [(3, 0x8Fu8), (2, 0x7Fu8), (1, 0x6Fu8)] {
                goals.clear();
                let wish = Map::from_iter([("rearLeftSeatHeating".to_string(), json!(want_level))]);
                goals.ask(Allowed::All, &["rearLeftSeatHeating"], &wish, &f, now);
                let (sent, _) = goals.next(&f, now);
                assert_eq!((sent[0][0], sent[0][1], sent[0][8]), (0x04, 0xA2, want_d5));
                assert_eq!(sent[1][8], 0xFF);
            }
            let mut f_on = f.clone();
            f_on.take(0x438, &[0x42, 0, 0, 0, 0, 0, 0, 0]);
            goals.clear();
            let wish_off = Map::from_iter([("rearLeftSeatHeating".to_string(), json!(0))]);
            goals.ask(Allowed::All, &["rearLeftSeatHeating"], &wish_off, &f_on, now);
            let (sent_off, _) = goals.next(&f_on, now);
            assert_eq!((sent_off[0][0], sent_off[0][1], sent_off[0][8]), (0x04, 0xA2, 0x2Fu8));
            assert_eq!(sent_off[1][8], 0xFF);
            // 2-step rear right (opt 1): cycles 0 -> 2 -> 1 -> 0
            goals.clear();
            for want_level in [2, 1, 0] {
                let (key, val) = comfort_wish("seat_heat_rear_right", true, &f, &goals).unwrap();
                assert_eq!((key, val.clone()), ("rearRightSeatHeating", json!(want_level)));
                let wish = Map::from_iter([(key.to_string(), val)]);
                goals.ask(Allowed::All, &[key], &wish, &f, now);
            }
            assert!(comfort_wish("seat_vent_rear_left", true, &f, &goals).is_none());

            climate_can::set_seats(prev_front);
            climate_can::set_rear_seats(prev_rear);
        });
    }
}
