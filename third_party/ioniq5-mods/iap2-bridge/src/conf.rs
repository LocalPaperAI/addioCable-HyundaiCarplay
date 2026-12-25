//! `key=value` config (one per line, `#` comments). Every field has a default; the head unit's own
//! Bluetooth address and name are read from vbtd's VBTConfig.json when the config leaves them out.

use std::collections::HashMap;

pub const IAP_SERVER_UUID: &str = "00000000-DECA-FADE-DECA-DEAFDECACAFF";
pub const IAP_CLIENT_UUID: &str = "00000000-DECA-FADE-DECA-DEAFDECACAFE";
pub const CARPLAY_UUID: &str = "EC884348-CD41-40A2-9727-575D50BF1FD3";
pub const AA_HU_UUID: &str = "4DE17A00-52CB-11E6-BDF4-0800200C9A66";
pub const AA_PHONE_UUID: &str = "669A0C20-0008-F4BD-E611-CB52007AE14D";
const VBT_CONFIG: &str = "/app/data/vbt/VBTConfig.json";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WirelessMode {
    CarPlay,
    AndroidAuto,
    Both,
}

impl WirelessMode {
    pub fn parse(s: &str) -> Result<Self, &'static str> {
        match s.trim().to_ascii_lowercase().as_str() {
            "carplay" | "cp" => Ok(Self::CarPlay),
            "aa" | "androidauto" | "android_auto" | "android-auto" => Ok(Self::AndroidAuto),
            "both" | "all" => Ok(Self::Both),
            _ => Err("bad mode"),
        }
    }

    pub fn has_carplay(self) -> bool {
        matches!(self, Self::CarPlay | Self::Both)
    }

    pub fn has_aa(self) -> bool {
        matches!(self, Self::AndroidAuto | Self::Both)
    }
}

#[derive(Clone)]
pub struct Conf {
    pub mode: WirelessMode,
    pub ssid: String,
    pub passphrase: String,
    pub channel: u32,
    pub wifi_iface: String,
    pub name: String,
    pub detected_name: Option<String>,
    pub name_pinned: bool,
    pub bt_mac: [u8; 6],
    pub bt_mac_source: String,
    pub fifo: String,
    pub tx_fifo: String,
    pub mfi_dev: String,
    pub mfi_addr: u16,
    pub airplay_ports: Vec<u32>,
    pub device_id: Option<String>,
    pub public_key: String,
    pub source_version: String,
    pub session_env: String,
    pub listen: Vec<(String, String)>,
    pub phone_uuid: String,
    pub connect_out: bool,
    /// seconds after ListenSPP for one car-side ConnectSPP each, if the phone has opened nothing yet
    /// (start at boot: the phone may have connected before our iAP2 record existed)
    pub connect_early: Vec<u64>,
    /// seconds after the phone's Bluetooth connects (vbtd Device Connected) for one car-side
    /// ConnectSPP to that device, if the phone has opened nothing by then (start at boot, cold
    /// start 2026-11-28: the phone connected A2DP and joined the Wi-Fi but never opened iAP2)
    pub connect_after_bt: Option<u64>,
    pub state_file: String,
    /// iAP2 link: the largest packet we accept. The phone sends packets up to this size, and over
    /// RFCOMM a 64 KB one (album art, run 5) took ~20 s - longer than the retransmit budget.
    pub link_max_packet: u16,
    pub link_rto_ms: u16,
    pub link_retries: u8,
    /// FIFOs to libcpaac.so for iAP2 inside the CarPlay session (see tunnel.rs); absent = off
    pub tunnel_up: String,
    pub tunnel_down: String,
    /// "pk=<hex>" written by libcpaac.so: the receiver's pairing public key (this SDK advertises none)
    pub shim_identity: String,
    /// the micom UART for CarPlay directions on the cluster/HUD (hud.rs); empty = decode + log only
    pub hud_tty: String,
    /// cluster CAN profile: "auto" (default), "3gen" (IONIQ 5/6: 0x4CC/0x4E8/0x6E7), or "2d" (Inster: 0x115/0x123/0x1E7/0x49B)
    pub hud_profile: String,
    /// distance units on the cluster/HUD: "auto" (default; follow the phone's iAP2 units),
    /// "metric" (m/km) or "imperial" (yards/miles)
    pub hud_units: String,
    /// flag file touched while CarPlay guides, for libhudshim.so in micommanager; empty = none
    pub hud_own: String,
    /// Apple Maps EV routing (ev.rs): plugs in the identification + battery status; `ev=0` = off
    pub ev: bool,
    pub ev_pinned: bool,
    /// a fixed battery charge in % and range in km for the phone, instead of the car's own
    pub ev_soc: Option<f64>,
    pub ev_range: Option<u16>,
    /// the charge from the car (0x2FC), written by the bridge script's DLT keeper
    pub ev_soc_file: String,
    /// SocketCAN interface for live EV telemetry (default "any" across all CAN buses; "can0"/"can1" for one bus; "", "none", or "off" disables)
    pub ev_can_iface: String,
    /// optional battery capacity override in kWh (10..=250); None auto-selects by vehicle profile
    pub ev_battery_kwh: Option<f64>,
    /// optional LIVI Plugs::parse override (e.g. "Combo1:235000,J1772:10900")
    pub ev_plugs: Option<String>,
    /// Android Auto Wireless Phone ConnectSPP UUID
    pub aa_phone_uuid: String,
    /// Unix socket to aawireless.c WPP RFCOMM bridge inside AppProjection
    pub aa_sock: String,
    /// Readiness flag written by aawireless.c once WPP socket is listening
    pub aa_ready_file: String,
    /// Active projection flag written by aawireless.c while :5288 is connected
    pub aa_active_file: String,
    /// Control socket to tear down an active Android Auto :5288 session cleanly
    pub aa_ctrl_sock: String,
    /// Control socket to tear down an active CarPlay :7000 session cleanly
    pub cp_ctrl_sock: String,
    /// Unix datagram socket receiving Android Auto NavigationStatus events from aawireless.c
    pub aa_nav_sock: String,
    /// Persistent MAC -> protocol cache (`ios` / `android`)
    pub phone_cache_file: String,
}

impl std::fmt::Debug for Conf {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let bt_mac_hex = format!(
            "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
            self.bt_mac[0], self.bt_mac[1], self.bt_mac[2],
            self.bt_mac[3], self.bt_mac[4], self.bt_mac[5]
        );
        f.debug_struct("Conf")
            .field("mode", &self.mode)
            .field("ssid", &self.ssid)
            .field("passphrase", &"<redacted>")
            .field("channel", &self.channel)
            .field("wifi_iface", &self.wifi_iface)
            .field("name", &self.name)
            .field("detected_name", &self.detected_name)
            .field("name_pinned", &self.name_pinned)
            .field("bt_mac", &bt_mac_hex)
            .field("bt_mac_source", &self.bt_mac_source)
            .field("fifo", &self.fifo)
            .field("tx_fifo", &self.tx_fifo)
            .field("mfi_dev", &self.mfi_dev)
            .field("mfi_addr", &self.mfi_addr)
            .field("airplay_ports", &self.airplay_ports)
            .field("device_id", &self.device_id)
            .field("public_key", &self.public_key)
            .field("source_version", &self.source_version)
            .field("session_env", &self.session_env)
            .field("listen", &self.listen)
            .field("phone_uuid", &self.phone_uuid)
            .field("connect_out", &self.connect_out)
            .field("connect_early", &self.connect_early)
            .field("connect_after_bt", &self.connect_after_bt)
            .field("state_file", &self.state_file)
            .field("link_max_packet", &self.link_max_packet)
            .field("link_rto_ms", &self.link_rto_ms)
            .field("link_retries", &self.link_retries)
            .field("tunnel_up", &self.tunnel_up)
            .field("tunnel_down", &self.tunnel_down)
            .field("shim_identity", &self.shim_identity)
            .field("hud_tty", &self.hud_tty)
            .field("hud_profile", &self.hud_profile)
            .field("hud_units", &self.hud_units)
            .field("hud_own", &self.hud_own)
            .field("ev", &self.ev)
            .field("ev_pinned", &self.ev_pinned)
            .field("ev_soc", &self.ev_soc)
            .field("ev_range", &self.ev_range)
            .field("ev_soc_file", &self.ev_soc_file)
            .field("ev_can_iface", &self.ev_can_iface)
            .field("ev_battery_kwh", &self.ev_battery_kwh)
            .field("ev_plugs", &self.ev_plugs)
            .field("aa_phone_uuid", &self.aa_phone_uuid)
            .field("aa_sock", &self.aa_sock)
            .field("aa_ready_file", &self.aa_ready_file)
            .field("aa_active_file", &self.aa_active_file)
            .field("aa_ctrl_sock", &self.aa_ctrl_sock)
            .field("cp_ctrl_sock", &self.cp_ctrl_sock)
            .field("aa_nav_sock", &self.aa_nav_sock)
            .field("phone_cache_file", &self.phone_cache_file)
            .finish()
    }
}

impl Conf {
    pub fn load(path: &str) -> Result<Conf, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("read {path}: {e}"))?;
        let kv: HashMap<String, String> = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .filter_map(|l| l.split_once('='))
            .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
            .collect();
        let get = |k: &str, d: &str| kv.get(k).cloned().unwrap_or_else(|| d.to_string());
        let vbt = std::fs::read_to_string(VBT_CONFIG).unwrap_or_default();

        // config, else VBTConfig.json, else the last real BdAddr vbtd logged; a missing address only
        // costs the Bluetooth transport component, so warn and keep going for the diagnostics
        let (bt_mac, bt_mac_source) = [
            (kv.get("bt_mac").cloned(), "config"),
            (json_str(&vbt, "Device Address"), "VBTConfig.json"),
            (vbt_log_bdaddr(), "vbt.log BdAddr"),
        ]
        .into_iter()
        .find_map(|(m, src)| Some((parse_mac(&m?)?, src.to_string())))
        .unwrap_or(([0; 6], "NONE - identification will carry a zero Bluetooth address".to_string()));
        let ssid = get("ssid", "Hyundai-CarPlay");
        let name_pinned = kv.get("name").is_some_and(|s| !s.trim().is_empty());
        let custom_name = parse_vbt_custom_name(&vbt);
        let detected_name = kv
            .get("name")
            .cloned()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| parse_vbt_model_name(&vbt))
            .or_else(|| infer_name_from_ssid(&ssid));
        let name = kv
            .get("name")
            .cloned()
            .filter(|s| !s.trim().is_empty())
            .or(custom_name)
            .or_else(|| detected_name.clone())
            .unwrap_or_else(|| "Ioniq 5".to_string());

        let mode = WirelessMode::parse(&get("mode", "carplay"))?;
        let default_listen = match mode {
            WirelessMode::CarPlay => format!("{IAP_SERVER_UUID}:iAP2,{CARPLAY_UUID}:CarPlay"),
            WirelessMode::AndroidAuto => format!("{AA_HU_UUID}:Android Auto"),
            WirelessMode::Both => {
                format!("{IAP_SERVER_UUID}:iAP2,{CARPLAY_UUID}:CarPlay,{AA_HU_UUID}:Android Auto")
            }
        };
        let listen = get("listen", &default_listen)
            .split(',')
            .filter_map(|e| e.trim().rsplit_once(':'))
            .map(|(u, n)| (u.to_string(), n.to_string()))
            .collect();
        let airplay_ports = get("airplay_ports", "7000")
            .split(',')
            .filter_map(|p| p.trim().parse().ok())
            .collect();

        Ok(Conf {
            mode,
            ssid,
            passphrase: get("passphrase", "change-me-carplay"),
            channel: get("channel", "6").parse().map_err(|_| "bad channel")?,
            wifi_iface: get("wifi_iface", "wlan0"),
            name,
            detected_name,
            name_pinned,
            bt_mac,
            bt_mac_source,
            fifo: get("fifo", "/run/iap2bt/rx"),
            tx_fifo: get("tx_fifo", "/run/iap2bt/tx"),
            mfi_dev: get("mfi_dev", "/dev/i2c-1"),
            mfi_addr: parse_num(&get("mfi_addr", "0x10")).ok_or("bad mfi_addr")? as u16,
            airplay_ports,
            device_id: kv.get("device_id").cloned().filter(|s| !s.is_empty()),
            public_key: get("public_key", ""),
            source_version: get("source_version", ""),
            session_env: get("session_env", "/tmp/session_appmgr.env"),
            listen,
            phone_uuid: get("phone_uuid", IAP_CLIENT_UUID),
            // the phone opens the CAFF channel itself; our extra CAFE connections only muddied run 1
            connect_out: get("connect_out", "0") == "1",
            connect_early: get("connect_early", "")
                .split(',')
                .filter(|s| !s.trim().is_empty())
                .map(|s| s.trim().parse().map_err(|_| "bad connect_early"))
                .collect::<Result<_, _>>()?,
            connect_after_bt: match get("connect_after_bt", "").trim() {
                "" => Some(1),
                s => {
                    let n: u64 = s.parse().map_err(|_| "bad connect_after_bt")?;
                    (n > 0).then_some(n)
                }
            },
            state_file: get("state_file", "/run/iap2bt/state"),
            tunnel_up: get("tunnel_up", "/run/iap2bt/cptun.up"),
            tunnel_down: get("tunnel_down", "/run/iap2bt/cptun.down"),
            shim_identity: get("shim_identity", "/run/iap2bt/cpaac.pk"),
            hud_tty: get("hud_tty", "/dev/ttyS1"),
            hud_profile: get("hud_profile", "auto"),
            hud_units: get("hud_units", "auto"),
            hud_own: get("hud_own", "/run/om_hud_own"),
            ev: get("ev", "1") != "0",
            ev_pinned: kv.contains_key("ev"),
            ev_soc: match get("ev_soc", "").trim() {
                "" => None,
                s => Some(s.parse().ok().filter(|p| (0.0..=100.0).contains(p)).ok_or("bad ev_soc")?),
            },
            ev_range: match get("ev_range", "").trim() {
                "" => None,
                s => Some(s.parse().map_err(|_| "bad ev_range")?),
            },
            ev_soc_file: get("ev_soc_file", "/rw_data/om/ev-soc"),
            ev_can_iface: get("ev_can_iface", "any"),
            ev_battery_kwh: match get("ev_battery_kwh", "").trim() {
                "" => None,
                s => Some(
                    s.parse()
                        .ok()
                        .filter(|k| (10.0..=250.0).contains(k))
                        .ok_or("bad ev_battery_kwh")?,
                ),
            },
            ev_plugs: kv.get("ev_plugs").map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
            link_max_packet: get("link_max_packet", "1024").parse().map_err(|_| "bad link_max_packet")?,
            link_rto_ms: get("link_rto_ms", "3000").parse().map_err(|_| "bad link_rto_ms")?,
            link_retries: get("link_retries", "10").parse().map_err(|_| "bad link_retries")?,
            aa_phone_uuid: get("aa_phone_uuid", AA_PHONE_UUID),
            aa_sock: get("aa_sock", "/run/iap2bt/aa_spp.sock"),
            aa_ready_file: get("aa_ready_file", "/run/iap2bt/aa.ready"),
            aa_active_file: get("aa_active_file", "/run/iap2bt/aa.active"),
            aa_ctrl_sock: get("aa_ctrl_sock", "/run/iap2bt/aa_ctrl.sock"),
            cp_ctrl_sock: get("cp_ctrl_sock", "/run/iap2bt/cp_ctrl.sock"),
            aa_nav_sock: get("aa_nav_sock", "/run/iap2bt/aa_nav.sock"),
            phone_cache_file: get("phone_cache_file", "/rw_data/om/iap2/phones.cache"),
        })
    }
}

/// `"key" : "value"` from VBTConfig.json without pulling in a JSON parser.
fn json_str(json: &str, key: &str) -> Option<String> {
    let rest = &json[json.find(&format!("\"{key}\""))? + key.len() + 2..];
    let rest = &rest[rest.find(':')? + 1..];
    let rest = &rest[rest.find('"')? + 1..];
    Some(rest[..rest.find('"')?].to_string())
}

pub fn infer_name_from_ssid(ssid: &str) -> Option<String> {
    let s = ssid.to_ascii_lowercase();
    if s.contains("ioniq6") || s.contains("ioniq 6") || s.contains("ioniq-6") {
        Some("Ioniq 6".to_string())
    } else if s.contains("ioniq5") || s.contains("ioniq 5") || s.contains("ioniq-5") {
        Some("Ioniq 5".to_string())
    } else if s.contains("inster") {
        Some("Inster".to_string())
    } else if s.contains("ev6") {
        Some("EV6".to_string())
    } else if s.contains("ev9") {
        Some("EV9".to_string())
    } else if s.contains("gv60") {
        Some("GV60".to_string())
    } else if s.contains("i30") {
        Some("i30".to_string())
    } else if s.contains("elantra") {
        Some("Elantra".to_string())
    } else {
        None
    }
}

pub fn parse_vbt_custom_name(vbt: &str) -> Option<String> {
    json_str(vbt, "Device Name")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("Soul"))
}

pub fn parse_vbt_model_name(vbt: &str) -> Option<String> {
    json_str(vbt, "Default Device Name")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("Soul"))
}

/// Hardware model name (`"Default Device Name"`) for CAN/HUD/EV profile classification.
pub fn vbt_device_name() -> Option<String> {
    let vbt = std::fs::read_to_string(VBT_CONFIG).ok()?;
    parse_vbt_model_name(&vbt)
}

/// User-visible vehicle name: prefers custom Bluetooth `"Device Name"` when configured in
/// Hyundai Bluetooth Settings (`ioniqApp#25`), falling back to `"Default Device Name"`.
pub fn vbt_display_name() -> Option<String> {
    let vbt = std::fs::read_to_string(VBT_CONFIG).ok()?;
    parse_vbt_custom_name(&vbt).or_else(|| parse_vbt_model_name(&vbt))
}

/// The adapter address BSA logs at start-up (`[bsa_dm.c:...] BdAddr 02:00:00:00:00:7F`), skipping
/// its BE:EF:BE:EF:00:01 placeholder.
fn vbt_log_bdaddr() -> Option<String> {
    let log = std::fs::read("/log_data/BT/vbt.log").ok()?;
    String::from_utf8_lossy(&log)
        .lines()
        .filter(|l| l.contains("BdAddr"))
        .filter_map(|l| l.split_whitespace().find(|t| parse_mac(t).is_some()).map(str::to_string))
        .filter(|m| !m.eq_ignore_ascii_case("BE:EF:BE:EF:00:01") && m != "00:00:00:00:00:00")
        .last()
}

pub fn parse_mac(s: &str) -> Option<[u8; 6]> {
    let v: Vec<u8> = s
        .split(':')
        .map(|h| u8::from_str_radix(h, 16).ok())
        .collect::<Option<_>>()?;
    v.try_into().ok()
}

fn parse_num(s: &str) -> Option<u32> {
    match s.strip_prefix("0x") {
        Some(h) => u32::from_str_radix(h, 16).ok(),
        None => s.parse().ok(),
    }
}

#[cfg(test)]
mod tests {
    fn load(extra: &str) -> Result<super::Conf, String> {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("iap2bt-conf-{}-{n}", std::process::id()));
        std::fs::write(&path, format!("ssid=x\npassphrase=12345678\n{extra}")).unwrap();
        let c = super::Conf::load(path.to_str().unwrap());
        let _ = std::fs::remove_file(&path);
        c
    }

    #[test]
    fn connect_early_parses() {
        assert_eq!(load("").unwrap().connect_early, Vec::<u64>::new());
        assert_eq!(load("connect_early=20\n").unwrap().connect_early, vec![20]);
        assert_eq!(load("connect_early= 20, 45 \n").unwrap().connect_early, vec![20, 45]);
        assert!(load("connect_early=soon\n").is_err());
    }

    #[test]
    fn connect_after_bt_parses() {
        assert_eq!(load("").unwrap().connect_after_bt, Some(1));
        assert_eq!(load("connect_after_bt=0\n").unwrap().connect_after_bt, None);
        assert_eq!(load("connect_after_bt=3\n").unwrap().connect_after_bt, Some(3));
        assert!(load("connect_after_bt=x\n").is_err());
    }

    #[test]
    fn ev_settings_parse() {
        let c = load("").unwrap();
        assert!(
            c.ev
                && c.ev_soc.is_none()
                && c.ev_range.is_none()
                && c.ev_soc_file == "/rw_data/om/ev-soc"
                && c.ev_can_iface == "any"
                && c.ev_battery_kwh.is_none()
                && c.ev_plugs.is_none()
        );
        let c = load(
            "ev=0\nev_soc=56\nev_range=250\nev_can_iface=off\nev_battery_kwh=49.0\nev_plugs=Combo1:235000,J1772:10900\n",
        )
        .unwrap();
        assert!(!c.ev && c.ev_soc == Some(56.0) && c.ev_range == Some(250));
        assert_eq!(c.ev_can_iface, "off");
        assert_eq!(c.ev_battery_kwh, Some(49.0));
        assert_eq!(c.ev_plugs.as_deref(), Some("Combo1:235000,J1772:10900"));
        assert!(load("ev_soc=101\n").is_err());
        assert!(load("ev_battery_kwh=9.9\n").is_err());
        assert!(load("ev_battery_kwh=250.1\n").is_err());
        assert!(load("ev_battery_kwh=abc\n").is_err());
        let c = load("ev_battery_kwh= \nev_plugs=  \n").unwrap();
        assert!(c.ev_battery_kwh.is_none() && c.ev_plugs.is_none());
    }

    #[test]
    fn debug_redacts_passphrase() {
        let c = load("").unwrap();
        assert_eq!(c.passphrase, "12345678");
        let dbg = format!("{c:?}");
        assert!(!dbg.contains("12345678"), "Debug output must never leak AP passphrase: {dbg}");
        assert!(dbg.contains("passphrase: \"<redacted>\""));
    }

    #[test]
    fn wireless_mode_and_default_listen_lists() {
        use super::{AA_HU_UUID, AA_PHONE_UUID, CARPLAY_UUID, IAP_SERVER_UUID, WirelessMode};

        // Omitted mode defaults to CarPlay
        let c = load("").unwrap();
        assert_eq!(c.mode, WirelessMode::CarPlay);
        assert!(c.mode.has_carplay() && !c.mode.has_aa());
        assert_eq!(
            c.listen,
            vec![
                (IAP_SERVER_UUID.to_string(), "iAP2".to_string()),
                (CARPLAY_UUID.to_string(), "CarPlay".to_string()),
            ]
        );
        assert_eq!(c.aa_phone_uuid, AA_PHONE_UUID);
        assert_eq!(c.aa_sock, "/run/iap2bt/aa_spp.sock");
        assert_eq!(c.aa_ready_file, "/run/iap2bt/aa.ready");
        assert_eq!(c.aa_active_file, "/run/iap2bt/aa.active");
        assert_eq!(c.aa_ctrl_sock, "/run/iap2bt/aa_ctrl.sock");
        assert_eq!(c.cp_ctrl_sock, "/run/iap2bt/cp_ctrl.sock");
        assert_eq!(c.aa_nav_sock, "/run/iap2bt/aa_nav.sock");
        assert_eq!(c.phone_cache_file, "/rw_data/om/iap2/phones.cache");

        // Android Auto mode
        for s in ["aa", "AA", "androidauto", "android_auto", "android-auto"] {
            let c = load(&format!("mode={s}\n")).unwrap();
            assert_eq!(c.mode, WirelessMode::AndroidAuto);
            assert!(!c.mode.has_carplay() && c.mode.has_aa());
            assert_eq!(c.listen, vec![(AA_HU_UUID.to_string(), "Android Auto".to_string())]);
        }

        // Both mode
        for s in ["both", "BOTH", "all"] {
            let c = load(&format!("mode={s}\n")).unwrap();
            assert_eq!(c.mode, WirelessMode::Both);
            assert!(c.mode.has_carplay() && c.mode.has_aa());
            assert_eq!(
                c.listen,
                vec![
                    (IAP_SERVER_UUID.to_string(), "iAP2".to_string()),
                    (CARPLAY_UUID.to_string(), "CarPlay".to_string()),
                    (AA_HU_UUID.to_string(), "Android Auto".to_string()),
                ]
            );
        }

        // Invalid mode
        assert!(load("mode=invalid\n").is_err());
    }

    #[test]
    fn infer_name_from_ssid_and_soul_filter() {
        assert_eq!(super::infer_name_from_ssid("IONIQ6-CarPlay"), Some("Ioniq 6".into()));
        assert_eq!(super::infer_name_from_ssid("Ioniq5-CarPlay"), Some("Ioniq 5".into()));
        assert_eq!(super::infer_name_from_ssid("Inster-CarPlay"), Some("Inster".into()));
        assert_eq!(super::infer_name_from_ssid("EV6-CarPlay"), Some("EV6".into()));
        assert_eq!(super::infer_name_from_ssid("EV9-CarPlay"), Some("EV9".into()));
        assert_eq!(super::infer_name_from_ssid("GV60-CarPlay"), Some("GV60".into()));
        assert_eq!(super::infer_name_from_ssid("Generic-AP"), None);

        // With no VBTConfig.json on host and no `name=`, infer from ssid
        let c = load("ssid=IONIQ6-CarPlay\n").unwrap();
        assert!(!c.name_pinned);
        assert_eq!(c.name, "Ioniq 6");
        assert_eq!(c.detected_name.as_deref(), Some("Ioniq 6"));
        let c2 = load("ssid=IONIQ6-CarPlay\nname=My Car\n").unwrap();
        assert!(c2.name_pinned);
        assert_eq!(c2.name, "My Car");
        assert_eq!(c2.detected_name.as_deref(), Some("My Car"));
        // Generic SSID with no VBTConfig/name keeps "Ioniq 5" display fallback but leaves detected_name None
        let c3 = load("ssid=Hyundai-CarPlay\n").unwrap();
        assert!(!c3.name_pinned);
        assert_eq!(c3.name, "Ioniq 5");
        assert_eq!(c3.detected_name, None);
    }

    #[test]
    fn custom_vbt_bluetooth_name_prefers_device_name_while_preserving_model() {
        let stock = r#"{
            "Default Device Name" : "Ioniq 5",
            "Device Address" : "D0:C2:4E:00:11:22",
            "Device Name" : ""
        }"#;
        assert_eq!(super::parse_vbt_custom_name(stock), None);
        assert_eq!(super::parse_vbt_model_name(stock).as_deref(), Some("Ioniq 5"));

        let custom = r#"{
            "Default Device Name" : "Ioniq 5",
            "Device Address" : "D0:C2:4E:00:11:22",
            "Device Name" : "Charged Particle"
        }"#;
        assert_eq!(super::parse_vbt_custom_name(custom).as_deref(), Some("Charged Particle"));
        assert_eq!(super::parse_vbt_model_name(custom).as_deref(), Some("Ioniq 5"));

        let soul_placeholder = r#"{
            "Default Device Name" : "Soul",
            "Device Name" : "Soul"
        }"#;
        assert_eq!(super::parse_vbt_custom_name(soul_placeholder), None);
        assert_eq!(super::parse_vbt_model_name(soul_placeholder), None);
    }
}
