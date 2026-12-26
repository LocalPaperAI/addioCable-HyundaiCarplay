//! iap2bt - accessory side of wireless CarPlay's Bluetooth bootstrap for the Gen5W_L head unit.
//!
//!   iap2bt run       <conf>   the bridge (listens, runs iAP2 sessions until killed)
//!   iap2bt mfi-test  <conf>   read-only auth-chip probe
//!   iap2bt info-test <conf>   ask the car's CarPlay receiver for its identity (GET /info)
//!   iap2bt dbus-test <conf>   list vbtd's D-Bus objects and SerialPort attributes, change nothing
//!   iap2bt dhcpd     <conf>   DHCP server on the config's wifi_iface (the head unit has none)
//!   iap2bt hud-demo  <conf>   a made-up CarPlay route on the cluster/HUD (hud.rs), ~45 s
//!   iap2bt wlcmd <iface> <cmd...>   one bcmdhd private driver command, e.g. `COUNTRY DK` (no conf)
//!
//! Data path: phone -RFCOMM-> vbtd (patched to tee every received buffer into a FIFO) -> here ->
//! LIVI's iAP2 link + accessory state machine -> replies via vbtd's D-Bus SerialPort.SendData.
//! Everything is logged to stdout with a monotonic timestamp; the car script captures it.

mod aa;
mod conf;
mod dhcpd;
mod ev;
mod fifo;
mod framelog;
mod hud;
mod mdns;
mod mfi;
mod nowplaying;
mod precond;
mod receiver;
mod sniff;
mod tunnel;
mod vbtd;
mod vbtd_patch;
mod wlcmd;

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, OnceLock};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, ReadHalf, WriteHalf};
use tokio::sync::{mpsc, watch};
use zbus::Connection;

use iap2_link::LinkConfig;
use iap2_mfi::{AuthCoprocessor, NoCoprocessor};
use livi_helper_stack::bringup::{BringupEvent, CpConfig, run_accessory};
use livi_helper_stack::driver::spawn_link_stream;
use livi_helper_stack::ident::{Identity, Theme, Transport};
use livi_helper_stack::mfi_async::SharedCoprocessor;
use livi_helper_stack::vehicle::{Fuels, Plugs, Vehicle};
use livi_wifi::{Channel, OnAir, Security};

static START: LazyLock<Instant> = LazyLock::new(Instant::now);
static CONF: OnceLock<conf::Conf> = OnceLock::new();

#[macro_export]
macro_rules! log {
    ($($a:tt)*) => {{
        use std::io::Write;
        let _ = writeln!(
            std::io::stdout().lock(),
            "[{:9.3}] {}",
            $crate::START.elapsed().as_secs_f64(),
            format_args!($($a)*)
        );
    }};
}

static SHUTDOWN_PIPE_WR: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

extern "C" fn handle_shutdown_signal(_sig: libc::c_int) {
    let fd = SHUTDOWN_PIPE_WR.load(std::sync::atomic::Ordering::Relaxed);
    if fd >= 0 {
        let b: u8 = 1;
        unsafe {
            let _ = libc::write(fd, (&b as *const u8).cast(), 1);
        }
    }
}

fn install_shutdown_signal_pipe() -> Option<tokio::net::UnixStream> {
    use std::os::fd::IntoRawFd;
    let (rd, wr) = std::os::unix::net::UnixStream::pair().ok()?;
    rd.set_nonblocking(true).ok()?;
    wr.set_nonblocking(true).ok()?;
    let wr_fd = wr.into_raw_fd();
    SHUTDOWN_PIPE_WR.store(wr_fd, std::sync::atomic::Ordering::SeqCst);
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = handle_shutdown_signal as *const () as usize;
        sa.sa_flags = libc::SA_RESTART;
        libc::sigemptyset(&mut sa.sa_mask);
        libc::sigaction(libc::SIGTERM, &sa, std::ptr::null_mut());
        libc::sigaction(libc::SIGINT, &sa, std::ptr::null_mut());
    }
    tokio::net::UnixStream::from_std(rd).ok()
}

fn hex(d: &[u8], max: usize) -> String {
    let s: String = d.iter().take(max).map(|b| format!("{b:02x}")).collect();
    if d.len() > max { format!("{s}..") } else { s }
}

/// Link header + message id of an iAP2 packet, never its contents (Wi-Fi password, phone name).
/// A read that starts mid-packet has no header, so nothing of it is shown.
fn packet_head(d: &[u8]) -> String {
    if d.starts_with(&[0xFF, 0x5A]) || d.starts_with(&[0xFF, 0x55]) { hex(d, 15) } else { String::new() }
}

/// Milestones, one per line, for the car script's summary.
fn state(stage: &str) {
    let Some(c) = CONF.get() else { return };
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&c.state_file) {
        let _ = writeln!(f, "{:.1} {stage}", START.elapsed().as_secs_f64());
    }
}

fn tool(name: &str) -> String {
    ["/usr/sbin", "/sbin", "/usr/bin", "/bin"]
        .iter()
        .map(|d| format!("{d}/{name}"))
        .find(|p| std::path::Path::new(p).exists())
        .unwrap_or_else(|| name.to_string())
}

fn wpa_ctrl_dir() -> &'static str {
    if std::path::Path::new("/run/iap2bt/usb-wpa").is_dir() {
        "/run/iap2bt/usb-wpa"
    } else {
        "/var/run/wpa_supplicant"
    }
}

/// What the access point is really doing: wpa_supplicant's status, else `iw dev <if> info` (ssid +
/// channel), else the configured values if iw is missing and the interface is up. LIVI's bring-up
/// waits until this reports our SSID.
fn ap_on_air() -> Option<OnAir> {
    let c = CONF.get()?;
    // wpa_supplicant's own view first: this bcmdhd never prints a channel for an AP in `iw`
    // (run 4), and the AP is a wpa_supplicant mode=2 network - "mode=AP" + "wpa_state=COMPLETED"
    let st = std::process::Command::new(tool("wpa_cli"))
        .args(["-p", wpa_ctrl_dir(), "-i", &c.wifi_iface, "status"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default();
    let kv = |k: &str| st.lines().find_map(|l| l.strip_prefix(k)?.strip_prefix('=').map(str::to_string));
    if kv("mode").as_deref() == Some("AP") && kv("wpa_state").as_deref() == Some("COMPLETED") {
        let freq: u32 = kv("freq").and_then(|f| f.parse().ok()).unwrap_or(0);
        let ch = match freq {
            2484 => 14,
            2412..=2472 => (freq - 2407) / 5,
            5000..=5900 => (freq - 5000) / 5,
            _ => c.channel,
        };
        if let Some(ssid) = kv("ssid") {
            return Some(OnAir { ssid, channel: Channel::of_number(ch), security: Security::Wpa2 });
        }
    }
    let out = std::process::Command::new(tool("iw"))
        .args(["dev", &c.wifi_iface, "info"])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default();
    let field = |k: &str| {
        out.lines().find_map(|l| l.trim().strip_prefix(k).map(|v| v.trim().to_string()))
    };
    // an AP that is really beaconing reports its channel; `ssid` alone can be stale (run 3: a killed
    // AP's SSID lingered with no channel line, and the phone was sent that dead network)
    if let Some(ssid) = field("ssid ") {
        let ch: u32 = field("channel ").and_then(|v| v.split_whitespace().next()?.parse().ok())?;
        return Some(OnAir { ssid, channel: Channel::of_number(ch), security: Security::Wpa2 });
    }
    if !out.trim().is_empty() {
        return None; // iw answered: interface known, not an AP on air
    }
    let up = std::fs::read_to_string(format!("/sys/class/net/{}/operstate", c.wifi_iface))
        .is_ok_and(|s| s.trim() == "up");
    up.then(|| OnAir {
        ssid: c.ssid.clone(),
        channel: Channel::of_number(c.channel),
        security: Security::Wpa2,
    })
}

/// Parse `wl -i <iface> assoclist` (Broadcom `bcmdhd`) and fallback `iw dev <iface> station dump`
/// (`cfg80211` USB Wi-Fi drivers) outputs to determine whether zero Wi-Fi stations are associated.
///
/// On Gen5W_L's Broadcom `bcmdhd` `1.363.68-bp16` driver in SoftAP mode, `iw dev wlan0 station dump`
/// exits `0` with empty stdout even while a client IS associated, whereas `wl -i wlan0 assoclist`
/// queries `WLC_GET_ASSOCLIST` directly and prints `assoclist XX:XX:XX:XX:XX:XX` when associated
/// or empty stdout when 0 stations remain. On `cfg80211` USB Wi-Fi adapters (`rtl8812bu`/`rtl8812au`),
/// `wl` exits non-zero (`wl driver adapter not found`) and `iw dev wlan0 station dump` prints
/// `Station XX:XX:...` lines.
fn parse_ap_no_stations(wl_out: Option<(bool, &str)>, iw_out: Option<(bool, &str)>) -> bool {
    if let Some((true, stdout)) = wl_out {
        return !stdout
            .lines()
            .any(|l| l.trim_start().to_ascii_lowercase().starts_with("assoclist "));
    }
    if let Some((true, stdout)) = iw_out {
        return !stdout
            .lines()
            .any(|l| l.trim_start().starts_with("Station "));
    }
    false
}

/// True only when the active Wi-Fi SoftAP driver positively reports zero associated stations
/// (`wl -i <iface> assoclist` on Broadcom `bcmdhd`, falling back to `iw dev <iface> station dump`
/// ONLY on non-Broadcom `cfg80211` USB Wi-Fi adapters where `/sys/module/bcmdhd` is absent or
/// `/run/iap2bt/usb-wifi` is active — calling `iw station dump` on `bcmdhd` SoftAP returns empty
/// stdout with `dhd_prot_ioctl: status ret value is -23` `BCME_UNSUPPORTED`, #61).
fn ap_has_no_stations(iface: &str) -> bool {
    if iface.is_empty() {
        return false;
    }
    let usb_wifi_active = std::path::Path::new("/run/iap2bt/usb-wifi").is_dir();
    let is_bcmdhd = !usb_wifi_active && std::path::Path::new("/sys/module/bcmdhd").exists();
    if !usb_wifi_active {
        if let Ok(out) = std::process::Command::new(tool("wl"))
            .args(["-i", iface, "assoclist"])
            .output()
            && out.status.success()
        {
            let s = String::from_utf8_lossy(&out.stdout);
            return parse_ap_no_stations(Some((true, &s)), None);
        }
        if is_bcmdhd {
            return false;
        }
    }
    let Ok(out) = std::process::Command::new(tool("iw"))
        .args(["dev", iface, "station", "dump"])
        .output()
    else {
        return false;
    };
    let s = String::from_utf8_lossy(&out.stdout);
    parse_ap_no_stations(None, Some((out.status.success(), &s)))
}

fn ap_ready_marker_ok(c: &conf::Conf) -> bool {
    if std::path::Path::new("/run/iap2bt").is_dir() && c.shim_identity.starts_with("/run/iap2bt/") {
        std::path::Path::new("/run/iap2bt/ap.ready").exists()
    } else {
        true
    }
}

fn tcp_table_has_listen_port(table: &str, port: u16) -> bool {
    let want = format!("{port:04X}");
    table.lines().skip(1).any(|l| {
        let mut cols = l.split_whitespace();
        let _sl = cols.next();
        let local = cols.next().unwrap_or("");
        let _rem = cols.next();
        let state = cols.next().unwrap_or("");
        state.eq_ignore_ascii_case("0A")
            && local
                .rsplit_once(':')
                .is_some_and(|(_, p)| p.eq_ignore_ascii_case(&want))
    })
}

fn airplay_port_listening(ports: &[u32]) -> bool {
    let check_ports: &[u32] = if ports.is_empty() { &[7000] } else { ports };
    let tcp = std::fs::read_to_string("/proc/net/tcp").unwrap_or_default();
    let tcp6 = std::fs::read_to_string("/proc/net/tcp6").unwrap_or_default();
    check_ports.iter().any(|&p| {
        let Ok(port) = u16::try_from(p) else { return false };
        tcp_table_has_listen_port(&tcp, port) || tcp_table_has_listen_port(&tcp6, port)
    })
}

fn ap_stack_ready_for_carplay(c: &conf::Conf) -> bool {
    ap_ready_marker_ok(c)
        && iface_has_ll6(&c.wifi_iface)
        && shim_public_key(&c.shim_identity).is_some()
        && airplay_port_listening(&c.airplay_ports)
}

fn ap_on_air_for_carplay() -> Option<OnAir> {
    let c = CONF.get()?;
    if !ap_stack_ready_for_carplay(c) {
        return None;
    }
    ap_on_air()
}

/// Disassociate stuck Wi-Fi clients on `iface` when a post-CarPlayStartSession tunnel stalls so
/// the iPhone cleanly re-associates and re-runs IPv6 ND + DHCP on the immediate retry.
fn disassociate_ap_clients(iface: &str) {
    if iface.is_empty() {
        return;
    }
    let usb_wifi_active = std::path::Path::new("/run/iap2bt/usb-wifi").is_dir();
    let mut macs: Vec<String> = Vec::new();
    if !usb_wifi_active {
        if let Ok(out) = std::process::Command::new(tool("wl"))
            .args(["-i", iface, "assoclist"])
            .output()
            && out.status.success()
        {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                if let Some(m) = line.trim().strip_prefix("assoclist ") {
                    let m = m.trim();
                    if !m.is_empty() {
                        macs.push(m.to_string());
                    }
                }
            }
            for mac in &macs {
                let _ = std::process::Command::new(tool("wl"))
                    .args(["-i", iface, "deauthenticate", mac])
                    .output();
            }
            if !macs.is_empty() {
                log!("recovery: wl deauthenticate {:?} on {iface}", macs);
                return;
            }
        }
    }
    if let Ok(out) = std::process::Command::new(tool("iw"))
        .args(["dev", iface, "station", "dump"])
        .output()
        && out.status.success()
    {
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            if let Some(rest) = line.trim().strip_prefix("Station ") {
                if let Some(m) = rest.split_whitespace().next() {
                    macs.push(m.to_string());
                }
            }
        }
        for mac in &macs {
            let _ = std::process::Command::new(tool("iw"))
                .args(["dev", iface, "station", "del", mac])
                .output();
            let _ = std::process::Command::new(tool("wpa_cli"))
                .args(["-p", wpa_ctrl_dir(), "-i", iface, "deauthenticate", mac])
                .output();
        }
        if !macs.is_empty() {
            log!("recovery: iw/wpa_cli deauthenticate {:?} on {iface}", macs);
        }
    }
}

async fn ap_has_no_stations_async(iface: &str) -> bool {
    if iface.is_empty() {
        return false;
    }
    let iface_owned = iface.to_string();
    tokio::task::spawn_blocking(move || ap_has_no_stations(&iface_owned))
        .await
        .unwrap_or(false)
}

const ULTRA_THEME_SPEC: &str = "44C9FA31EC:985:19.0";

fn ultra_run_dir(shim_identity_path: &str) -> &std::path::Path {
    std::path::Path::new(shim_identity_path)
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("/run/iap2bt"))
}

fn ultra_backoff_present(shim_identity_path: &str) -> bool {
    ultra_run_dir(shim_identity_path)
        .join("cpaac.ultra.backoff")
        .exists()
}

/// Advertise the CarPlay Automaker theme (`44C9FA31EC:985:19.0`) in iAP2 Identification &
/// CarPlayStartSession when (`cpaac.ultra` OR `cpaac.apps`) AND `cpaac.vspi` are staged in
/// `/run/iap2bt`:
/// - `cpaac.ultra` -> full multi-display CarPlay Ultra shell (`Cluster_Display`, `altScreen,uiSync`, sidebar)
/// - `cpaac.apps`  -> single-display "Apps" ("Ultra Light") mode: standalone Climate & Vehicle apps
///                    on the standard CarPlay Home Screen (custom wallpapers, no persistent sidebar)
fn current_ultra_theme(shim_identity_path: &str) -> Option<Theme> {
    let run_dir = ultra_run_dir(shim_identity_path);
    if run_dir.join("cpaac.ultra.backoff").exists() || !run_dir.join("cpaac.vspi").exists() {
        return None;
    }
    if run_dir.join("cpaac.ultra").exists() || run_dir.join("cpaac.apps").exists() {
        Theme::parse(ULTRA_THEME_SPEC)
    } else {
        None
    }
}

fn identity(c: &conf::Conf, ev_profile: &ev::EvProfile) -> Identity {
    Identity {
        name: c.name.clone(),
        ssid: c.ssid.clone(),
        bt_mac: c.bt_mac,
        fuels: Fuels {
            electric: c.ev,
            gasoline: !c.ev,
            ..Default::default()
        },
        plugs: if c.ev { Plugs::parse(&ev_profile.plugs) } else { Plugs::default() },
        theme: current_ultra_theme(&c.shim_identity),
    }
}

fn cp_config(c: &conf::Conf) -> CpConfig {
    CpConfig {
        wifi_iface: c.wifi_iface.clone(),
        ssid: c.ssid.clone(),
        passphrase: c.passphrase.clone(),
        channel: Channel::of_number(c.channel),
        airplay_port: c.airplay_ports.first().copied().unwrap_or(7000),
        source_version: c.source_version.clone(),
        public_key: c.public_key.clone(),
        transport: Transport::Wireless,
        av_iface: None,
        av_address: None,
        av_iface_late: None,
        available_current_ma: 0,
        device_id: c.device_id.clone(),
        ap_mac: None,
        ap_on_air: Some(ap_on_air_for_carplay),
        on_cable: None,
        start_again: None,
        theme: current_ultra_theme(&c.shim_identity),
    }
}

fn open_mfi(c: &conf::Conf) -> Box<dyn AuthCoprocessor + Send> {
    match mfi::FixedCp::open(&c.mfi_dev, c.mfi_addr) {
        Ok((mut cp, how)) => {
            log!("MFi {} @0x{:02x} opened via {how}", c.mfi_dev, c.mfi_addr);
            match cp.selftest() {
                Ok(s) => {
                    log!("MFi self-test OK: {s}");
                    state("mfi_ok");
                }
                Err(e) => {
                    log!("MFi self-test FAILED: {e}");
                    state("mfi_fail");
                }
            }
            Box::new(cp)
        }
        Err(e) => {
            log!("MFi open FAILED: {e} - continuing without a coprocessor (auth will fail)");
            state("mfi_fail");
            Box::new(NoCoprocessor)
        }
    }
}

async fn bus(c: &conf::Conf) -> Option<Connection> {
    let addr = vbtd::session_address(&c.session_env);
    log!("session bus address: {addr:?} (from {})", c.session_env);
    let addr = addr?;
    for i in 0..30 {
        match vbtd::connect(&addr).await {
            Ok(conn) => {
                log!("connected to session bus as {:?}", conn.unique_name());
                return Some(conn);
            }
            Err(e) => {
                log!("bus connect attempt {i}: {e}");
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
    }
    None
}

async fn dump_objects(conn: &Connection, objs: &[vbtd::Obj]) {
    for o in objs {
        log!("  obj {} {} [{}] methods: {}", o.bus, o.path, o.iface, o.methods.join(","));
        if o.has("SendData") || o.has("ConnectSPP") {
            for a in ["getLocalUUIDAttribute", "getRemoteUUIDAttribute", "getDeviceAttribute",
                      "getStatusAttribute", "getServiceNameAttribute", "getInterfaceNameAttribute",
                      "getAddressAttribute", "getNameAttribute", "getConnectedAttribute"] {
                if o.has(a) {
                    log!("      {a} = {:?}", vbtd::attr(conn, o, a).await);
                }
            }
        }
    }
}

async fn wait_for_adapter(conn: &Connection) -> Vec<vbtd::Obj> {
    let deadline = Instant::now() + Duration::from_secs(180);
    let mut last = usize::MAX;
    loop {
        let pid = vbtd::vbtd_pid();
        let objs = match pid {
            Some(p) => vbtd::discover(conn, p).await,
            None => Vec::new(),
        };
        if objs.len() != last {
            log!("vbtd pid {pid:?}: {} D-Bus objects", objs.len());
            last = objs.len();
        }
        if objs.iter().any(|o| o.has("ListenSPP")) || Instant::now() > deadline {
            return objs;
        }
        // short: at boot vbtd starts auto-connecting the phone the moment its objects appear, and
        // our ListenSPP has to be in before the phone looks for the iAP2 record
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// Parse `GET /<endpoint>?addr=AA%3ABB%3A... HTTP/1.1` from the BluetoothHMI QML switcher button.
fn parse_http_query_addr(req: &str, prefix: &str) -> Option<String> {
    let line = req.lines().next()?;
    let path = line.split_whitespace().nth(1)?;
    let query = path.strip_prefix(prefix)?;
    for pair in query.split('&') {
        if let Some(raw) = pair.strip_prefix("addr=") {
            let decoded = raw.replace("%3A", ":").replace("%3a", ":").trim().to_string();
            if decoded.len() >= 12
                && decoded.len() <= 24
                && decoded.bytes().all(|b| b.is_ascii_hexdigit() || b == b':' || b == b'-' || b == b'_')
            {
                return Some(decoded);
            }
        }
    }
    None
}

fn parse_switch_addr(req: &str) -> Option<String> {
    parse_http_query_addr(req, "/switch?")
}

fn is_connect_auto_req(req: &str) -> bool {
    let Some(line) = req.lines().next() else {
        return false;
    } ;
    let Some(path) = line.split_whitespace().nth(1) else {
        return false;
    };
    path == "/connect" || path.starts_with("/connect?")
}

fn parse_proto_addr(req: &str) -> Option<String> {
    parse_http_query_addr(req, "/proto?").and_then(|a| aa::extract_mac(&a))
}

fn mac_eq(a: &str, b: &str) -> bool {
    let mut ia = a.bytes().filter(|x| x.is_ascii_hexdigit()).map(|x| x.to_ascii_uppercase());
    let mut ib = b.bytes().filter(|x| x.is_ascii_hexdigit()).map(|x| x.to_ascii_uppercase());
    let mut n = 0usize;
    loop {
        match (ia.next(), ib.next()) {
            (Some(x), Some(y)) if x == y => n += 1,
            (None, None) => return n == 12,
            _ => return false,
        }
    }
}

/// Loopback HTTP trigger (`127.0.0.1:7099/switch?addr=<MAC>` and `/proto?addr=<MAC>`) called by
/// BluetoothHMI's QML projection button so the driver sees the right per-device CarPlay / AA icon
/// and can switch wireless projection between paired phones from the head unit.
fn spawn_switch_server(
    tx: mpsc::Sender<String>,
    proto_map: Arc<std::sync::RwLock<HashMap<String, aa::SppProto>>>,
) {
    tokio::spawn(async move {
        let listener = match tokio::net::TcpListener::bind("127.0.0.1:7099").await {
            Ok(l) => {
                #[cfg(target_os = "linux")]
                {
                    use std::os::fd::AsRawFd;
                    let fd = l.as_raw_fd();
                    unsafe {
                        let _ = libc::fsetxattr(
                            fd,
                            c"security.SMACK64IPIN".as_ptr(),
                            b"*".as_ptr().cast(),
                            1,
                            0,
                        );
                        let _ = libc::fsetxattr(
                            fd,
                            c"security.SMACK64IPOUT".as_ptr(),
                            b"@".as_ptr().cast(),
                            1,
                            0,
                        );
                    }
                }
                log!("switch: listening on 127.0.0.1:7099 for BluetoothHMI projection switcher + /proto");
                l
            }
            Err(e) => {
                log!("switch: bind 127.0.0.1:7099 failed ({e}) - UI switcher off");
                return;
            }
        };
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { continue };
            let tx = tx.clone();
            let proto_map = proto_map.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 512];
                let n = match tokio::time::timeout(Duration::from_secs(1), sock.read(&mut buf)).await {
                    Ok(Ok(n)) if n > 0 => n,
                    _ => return,
                };
                let req = String::from_utf8_lossy(&buf[..n]);
                let body = if let Some(addr) = parse_switch_addr(&req) {
                    let _ = tx.try_send(addr);
                    "OK"
                } else if is_connect_auto_req(&req) {
                    if tx.try_send("AUTO".to_string()).is_ok() {
                        "CONNECTING"
                    } else {
                        "BUSY"
                    }
                } else if let Some(mac) = parse_proto_addr(&req) {
                    let p = proto_map.read().ok().and_then(|g| g.get(&mac).copied());
                    aa::proto_tag(p)
                } else {
                    "NO"
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nAccess-Control-Allow-Origin: *\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
}

/// Bind `/run/iap2bt/aa_nav.sock` (`AF_UNIX, SOCK_DGRAM`) to receive non-blocking Android Auto
/// `NavigationStatusCallback` updates from `aawireless.c` inside `AppProjection`.
fn spawn_aa_nav_reader(sock_path: &str, tx: mpsc::UnboundedSender<String>) {
    if sock_path.is_empty() {
        return;
    }
    let path = sock_path.to_string();
    let _ = std::fs::remove_file(&path);
    let sock = match tokio::net::UnixDatagram::bind(&path) {
        Ok(s) => s,
        Err(e) => {
            log!("hud(aa): bind {path} failed ({e}) - Wireless AA TBT off");
            return;
        }
    };
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666));
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        if let Ok(cpath) = std::ffi::CString::new(path.as_str()) {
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
        let fd = sock.as_raw_fd();
        unsafe {
            let _ = libc::fsetxattr(
                fd,
                c"security.SMACK64IPIN".as_ptr(),
                b"*".as_ptr().cast(),
                1,
                0,
            );
            let _ = libc::fsetxattr(
                fd,
                c"security.SMACK64IPOUT".as_ptr(),
                b"@".as_ptr().cast(),
                1,
                0,
            );
        }
    }
    log!("hud(aa): listening on {path} for Android Auto navigation updates");
    tokio::spawn(async move {
        let mut buf = vec![0u8; 16384];
        loop {
            match sock.recv(&mut buf).await {
                Ok(n) if n > 0 => {
                    let msg = String::from_utf8_lossy(&buf[..n]).into_owned();
                    if tx.send(msg).is_err() {
                        break;
                    }
                }
                Ok(_) => {}
                Err(e) => {
                    log!("hud(aa): {path} recv error: {e}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }
    });
}

/// True when an unsolicited inbound Bluetooth SPP open should be ignored because a wireless
/// projection session (`tun_active` for CarPlay or `aa_active` for Android Auto) is already
/// running on the head unit screen (prevents a second paired phone in the car from clobbering
/// CarPlay's iAP2 tunnel or tearing down an active session without pressing Switch).
fn should_ignore_bg_spp(
    tun_active: bool,
    aa_active: bool,
    active_mac: Option<&str>,
    incoming_proto: Option<aa::SppProto>,
    incoming_mac: Option<&str>,
) -> bool {
    if tun_active {
        if incoming_proto == Some(aa::SppProto::AndroidAuto) {
            return true;
        }
        if let (Some(act), Some(inc)) = (active_mac, incoming_mac) {
            if !mac_eq(act, inc) {
                return true;
            }
        }
    }
    if aa_active {
        if incoming_proto == Some(aa::SppProto::CarPlay) {
            return true;
        }
        if let (Some(act), Some(inc)) = (active_mac, incoming_mac) {
            if !mac_eq(act, inc) {
                return true;
            }
        }
    }
    false
}

/// How long to hold an unsolicited same-phone AA RFCOMM open while `/run/iap2bt/aa.active` is
/// still true before concluding `:5288` is genuinely healthy and ignoring the duplicate RFCOMM
/// open (instead of connecting `aa_spp.sock` and force-tearing-down a live AA projection).
const AA_ACTIVE_VERIFY_WAIT_MS: u64 = 1800;

/// True when an unsolicited inbound Android Auto RFCOMM channel opened while Wireless AA
/// (`aa_active`) is already established on the same phone and should be deferred briefly to
/// distinguish a genuine `:5288` TCP drop (~600 ms until `aa.active` clears) from a spurious
/// duplicate RFCOMM open during live projection.
fn should_defer_same_peer_aa_spp(
    aa_active: bool,
    incoming_proto: Option<aa::SppProto>,
) -> bool {
    aa_active && incoming_proto == Some(aa::SppProto::AndroidAuto)
}

/// True while the user has BluetoothHMI's "Add new" pairing dialog open (`Discoverable == true`).
async fn adapter_is_discoverable(conn: &Connection, adapters: &[vbtd::Obj]) -> bool {
    for a in adapters {
        if a.has("getDiscoverableAttribute")
            && vbtd::attr_bool(conn, a, "getDiscoverableAttribute").await == Some(true)
        {
            return true;
        }
    }
    false
}

const VBTD_PROJ_TYPE_AA: u32 = 2;
const VBTD_WIRE_TYPE_WIRED: u32 = 1;
const VBTD_PROJ_STATUS_DISCONNECTED: u32 = 1;
const VBTD_PROJ_STATUS_CONNECTED: u32 = 3;

/// Notify `vbtd` (`org.bluez.Adapter.Adapter.v2_0::SetProjectionConnectionState`) when Wireless
/// Android Auto projection starts or ends on a Bluetooth-connected phone.
///
/// During Android Auto, the phone keeps Bluetooth HFP (`service:1`) connected for calls while
/// disconnecting Bluetooth A2DP (`service:2`). Without `SetProjectionConnectionState`, `vbtd`'s
/// `ConnectionStateManager::HasMaxConnectionByProjection` returns `false`, causing `vbtd` to page
/// any absent second paired phone for 5.12 s every 5.22 s (98% Bluetooth baseband duty cycle on
/// the shared Broadcom `BCM4359` Wi-Fi/BT combo chip). Passing `(mac, projType=2 [AA], wireType=1,
/// status=3 [CONNECTED])` immediately cancels `vbtd`'s auto-connect timer and counts the HFP-only
/// AA phone as max-connected while keeping HFP calls active. Opt-out: `/run/iap2bt/aa.no_vbtd_proj`.
async fn set_vbtd_aa_projection_state(
    conn: &Connection,
    adapters: &[vbtd::Obj],
    tracked_mac: &mut Option<String>,
    active_mac: Option<&str>,
    connected: bool,
) {
    if std::path::Path::new("/run/iap2bt/aa.no_vbtd_proj").exists() {
        return;
    }
    if connected {
        let Some(raw_mac) = active_mac.and_then(aa::extract_mac) else {
            return;
        };
        if tracked_mac.as_deref() == Some(raw_mac.as_str()) {
            return;
        }
        if let Some(prev) = tracked_mac.take() {
            for a in adapters.iter().filter(|o| o.has("SetProjectionConnectionState")) {
                let r = vbtd::call_i32(
                    conn,
                    a,
                    "SetProjectionConnectionState",
                    &(
                        prev.as_str(),
                        VBTD_PROJ_TYPE_AA,
                        VBTD_WIRE_TYPE_WIRED,
                        VBTD_PROJ_STATUS_DISCONNECTED,
                    ),
                )
                .await;
                log!(
                    "vbtd: SetProjectionConnectionState({prev}, AA, disconnected) on {}: {r:?}",
                    a.path
                );
            }
        }
        let mut ok = false;
        for a in adapters.iter().filter(|o| o.has("SetProjectionConnectionState")) {
            let r = vbtd::call_i32(
                conn,
                a,
                "SetProjectionConnectionState",
                &(
                    raw_mac.as_str(),
                    VBTD_PROJ_TYPE_AA,
                    VBTD_WIRE_TYPE_WIRED,
                    VBTD_PROJ_STATUS_CONNECTED,
                ),
            )
            .await;
            log!(
                "vbtd: SetProjectionConnectionState({raw_mac}, AA, connected) on {}: {r:?} (halts background BT paging)",
                a.path
            );
            if r.is_ok() {
                ok = true;
            }
        }
        if ok {
            *tracked_mac = Some(raw_mac);
        }
    } else if let Some(prev) = tracked_mac.take() {
        for a in adapters.iter().filter(|o| o.has("SetProjectionConnectionState")) {
            let r = vbtd::call_i32(
                conn,
                a,
                "SetProjectionConnectionState",
                &(
                    prev.as_str(),
                    VBTD_PROJ_TYPE_AA,
                    VBTD_WIRE_TYPE_WIRED,
                    VBTD_PROJ_STATUS_DISCONNECTED,
                ),
            )
            .await;
            log!(
                "vbtd: SetProjectionConnectionState({prev}, AA, disconnected) on {}: {r:?}",
                a.path
            );
        }
    }
}

const BT_AUTOPAUSE_MARKER: &str = "/run/iap2bt/bt_autoconnect_paused";

fn redial_disabled() -> bool {
    std::path::Path::new("/run/iap2bt/no_redial").exists()
        || std::path::Path::new("/rw_data/om/iap2/no_redial").exists()
}

fn bt_autopause_disabled() -> bool {
    std::path::Path::new("/run/iap2bt/no_bt_autopause").exists()
        || std::path::Path::new("/rw_data/om/iap2/no_bt_autopause").exists()
}

/// Pause `vbtd` and `BluetoothHMI` background Bluetooth auto-connect paging (`#34`) while
/// Wireless CarPlay (`tun.is_some()`) or Wireless Android Auto (`aa_active`) is streaming over Wi-Fi.
///
/// Once Wireless CarPlay enters its Wi-Fi tunnel, iOS drops Bluetooth ACL (`disableBluetooth`), leaving
/// `vbtd` with 0 connected Bluetooth devices. When a second absent phone is paired on the head unit,
/// `BluetoothHMI` (`UiFlowGap.qml`) and `vbtd` repeatedly fire `StartAutoConnect(4)` every 1–3 minutes,
/// paging the absent phone over the shared Broadcom `BCM4359` Wi-Fi/BT combo radio and freezing 5 GHz
/// CarPlay video + audio for ~0.5–1 s (`margin 600 ms -> -637 ms`).
///
/// Calling `setAutoConnectableAttribute(false)` sets `ConnectionStateManager::SetAutoConnectable(false)`
/// and broadcasts `onAutoConnectableAttributeChanged(false)` to `BluetoothHMI` (causing every QML
/// `startAutoConnect` check to short-circuit), while `StartAutoConnect(0)` (`AUTO_CONNECT_SEQUENCE_NONE`)
/// aborts any in-flight baseband page immediately. Inbound connections, HFP calls, and pairing remain
/// unaffected, and `setAutoConnectableAttribute(true)` is restored as soon as wireless projection ends.
async fn set_vbtd_autoconnect_paused(
    conn: &Connection,
    adapters: &[vbtd::Obj],
    paused: &mut bool,
    pause: bool,
    reason: &str,
) {
    if bt_autopause_disabled() {
        return;
    }
    if pause == *paused {
        return;
    }
    if pause {
        let mut applied = false;
        for a in adapters.iter().filter(|o| o.has("setAutoConnectableAttribute")) {
            let r = vbtd::call_bool(conn, a, "setAutoConnectableAttribute", &(false,)).await;
            log!(
                "vbtd: setAutoConnectableAttribute(false) on {} ({reason}): {r:?} (pauses background BT paging)",
                a.path
            );
            if r.is_ok() {
                applied = true;
            }
        }
        for a in adapters.iter().filter(|o| o.has("StartAutoConnect")) {
            let r = vbtd::call_i32(conn, a, "StartAutoConnect", &(0u32,)).await;
            log!("vbtd: StartAutoConnect(0/stop) on {} ({reason}): {r:?}", a.path);
        }
        if applied {
            *paused = true;
            let _ = std::fs::write(BT_AUTOPAUSE_MARKER, b"1\n");
        }
    } else {
        let (mut asked, mut applied) = (false, false);
        for a in adapters.iter().filter(|o| o.has("setAutoConnectableAttribute")) {
            let r = vbtd::call_bool(conn, a, "setAutoConnectableAttribute", &(true,)).await;
            asked = true;
            applied |= r.is_ok();
            log!(
                "vbtd: setAutoConnectableAttribute(true) on {} ({reason}): {r:?}",
                a.path
            );
        }
        // vbtd did not answer: it is still off. The idle guard tick tries again, and the marker makes
        // the next start of the daemon do so.
        if applied || !asked {
            *paused = false;
            let _ = std::fs::remove_file(BT_AUTOPAUSE_MARKER);
        }
    }
}

/// True when `vbtd` auto-connect must be (re-)paused during active wireless projection:
/// either `paused` has not succeeded yet, or `BluetoothHMI` (`UiFlowGap.qml:4486`
/// `setAutoConnectable(true)`, e.g. on app restart or settings navigation) flipped `vbtd`'s
/// `AutoConnectable` attribute back to `true`.
fn vbtd_autoconnect_needs_reenforce(paused: bool, adapter_autoconnectable: Option<bool>) -> bool {
    !paused || adapter_autoconnectable == Some(true)
}

async fn ensure_vbtd_autoconnect_paused(
    conn: &Connection,
    adapters: &[vbtd::Obj],
    paused: &mut bool,
    reason: &str,
) {
    if bt_autopause_disabled() {
        return;
    }
    if !*paused {
        set_vbtd_autoconnect_paused(conn, adapters, paused, true, reason).await;
        return;
    }
    let mut current_attr = None;
    for a in adapters.iter().filter(|o| o.has("getAutoConnectableAttribute")) {
        if let Some(v) = vbtd::attr_bool(conn, a, "getAutoConnectableAttribute").await {
            current_attr = Some(v);
            if v {
                break;
            }
        }
    }
    if vbtd_autoconnect_needs_reenforce(*paused, current_attr) {
        log!(
            "vbtd: AutoConnectable drifted back to true ({reason}) - re-pausing background BT paging"
        );
        *paused = false;
        set_vbtd_autoconnect_paused(conn, adapters, paused, true, reason).await;
    }
}

/// Returns `Some(true)` only when a `Device` is BOTH bonded (`Paired != false`) and BT-connected,
/// so `connect_after_bt=1` never fires `ConnectSPP` mid-PIN-exchange on a phone being paired.
async fn device_ready_for_auto_spp(conn: &Connection, d: &vbtd::Obj) -> Option<bool> {
    if d.has("getPairedAttribute")
        && vbtd::attr_bool(conn, d, "getPairedAttribute").await == Some(false)
    {
        return None;
    }
    vbtd::attr_bool(conn, d, "getConnectedAttribute").await
}

async fn disconnect_spp_on(conn: &Connection, dev: &vbtd::Obj, uuid: &str) {
    if dev.has("DisconnectSPP") {
        let r = vbtd::call_i32(conn, dev, "DisconnectSPP", &(uuid,)).await;
        log!("DisconnectSPP({uuid}) on {}: {r:?}", dev.path);
    }
}

async fn wait_spp_closed(conn: &Connection, dev_path: &str, max_wait: Duration) {
    let prefix = format!("{dev_path}/");
    let deadline = Instant::now() + max_wait;
    tokio::time::sleep(Duration::from_millis(350)).await;
    while Instant::now() < deadline {
        if !serial_ports(conn).await.iter().any(|p| p.starts_with(&prefix)) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(120)).await;
    }
}

/// Purge any leftover SPP records queued in `rec_rx` from a closed RFCOMM channel and clear the
/// active UIPC channel before opening a new `ConnectSPP` (must run AFTER `wait_spp_closed` and
/// BEFORE `ConnectSPP` so the new connection's `0xF0` open marker is never discarded).
fn drain_stale_rx(
    rec_rx: &mut mpsc::UnboundedReceiver<fifo::Rec>,
    chan_tx: &watch::Sender<Option<u16>>,
    known_ports: &mut Vec<String>,
    dev_prefix: &str,
) {
    let mut drained = 0usize;
    while rec_rx.try_recv().is_ok() {
        drained += 1;
    }
    let _ = chan_tx.send(None);
    known_ports.retain(|p| !p.starts_with(dev_prefix));
    if drained > 0 {
        log!("purged {drained} stale SPP FIFO record(s) from closed channel before ConnectSPP");
    }
}

/// ConnectSPP with automatic teardown of any stale/zombie RFCOMM SerialPort (fixes `Ok(6)` busy loop).
async fn connect_spp_clean(
    conn: &Connection,
    dev: &vbtd::Obj,
    uuid: &str,
    service_name: &str,
    cleanup_uuids: &[&str],
    rec_rx: &mut mpsc::UnboundedReceiver<fifo::Rec>,
    chan_tx: &watch::Sender<Option<u16>>,
    known_ports: &mut Vec<String>,
) -> Result<i32, String> {
    let prefix = format!("{}/", dev.path);
    if serial_ports(conn).await.iter().any(|p| p.starts_with(&prefix)) {
        log!("stale SerialPort under {} - disconnecting before ConnectSPP", dev.path);
        for cu in cleanup_uuids {
            disconnect_spp_on(conn, dev, cu).await;
        }
        wait_spp_closed(conn, &dev.path, Duration::from_millis(2000)).await;
        drain_stale_rx(rec_rx, chan_tx, known_ports, &prefix);
    }
    let r = vbtd::call_i32_timeout(conn, dev, "ConnectSPP", &(uuid, service_name), Duration::from_secs(6)).await;
    if matches!(r, Ok(6)) {
        log!("ConnectSPP({uuid}, {service_name}) on {} returned Ok(6) (already connected) - forcing DisconnectSPP + retry", dev.path);
        for cu in cleanup_uuids {
            disconnect_spp_on(conn, dev, cu).await;
        }
        wait_spp_closed(conn, &dev.path, Duration::from_millis(2000)).await;
        drain_stale_rx(rec_rx, chan_tx, known_ports, &prefix);
        let r2 = vbtd::call_i32_timeout(conn, dev, "ConnectSPP", &(uuid, service_name), Duration::from_secs(6)).await;
        log!("ConnectSPP({uuid}, {service_name}) retry on {}: {r2:?}", dev.path);
        return r2;
    }
    log!("ConnectSPP({uuid}, {service_name}) on {}: {r:?}", dev.path);
    r
}

/// Resolve a paired phone's wireless projection protocol from authoritative vbtd `Device`
/// attributes (`UUIDs`, `EirUuid128`, `VendorId`, `Modalias`) FIRST, falling back to `PhoneCache`
/// only when vbtd has not populated identifying attributes yet. This guarantees a stale or
/// misclassified cache entry can never override Apple `VendorId` (`0x004C`/`0x05AC`) or SDP UUIDs.
async fn resolve_phone_proto(
    conn: &Connection,
    d: &vbtd::Obj,
    mac: Option<&str>,
    phone_cache: &mut aa::PhoneCache,
) -> Option<aa::SppProto> {
    let cached = mac.and_then(|m| phone_cache.get(m));
    let uuids = if d.has("getUUIDsAttribute") {
        vbtd::attr_vec(conn, d, "getUUIDsAttribute").await.unwrap_or_default()
    } else {
        Vec::new()
    };
    let eir = if d.has("getEirUuid128Attribute") {
        vbtd::attr_vec(conn, d, "getEirUuid128Attribute").await.unwrap_or_default()
    } else {
        Vec::new()
    };
    let vid = if d.has("getVendorIdAttribute") {
        vbtd::attr_u16(conn, d, "getVendorIdAttribute").await
    } else {
        None
    };
    let modalias = if d.has("getModaliasAttribute") {
        vbtd::attr(conn, d, "getModaliasAttribute").await
    } else {
        None
    };
    if let Some(p) = aa::classify_device_attrs(&uuids, &eir, vid, modalias.as_deref()) {
        if cached != Some(p) {
            log!(
                "detected {p:?} for {} from vbtd attributes (vid={vid:?}, modalias={modalias:?}, uuids={}, cached={cached:?})",
                d.path,
                uuids.len() + eir.len()
            );
        }
        if let Some(m) = mac {
            phone_cache.record(m, p);
        }
        return Some(p);
    }
    cached
}

/// Pre-seed `PhoneCache` (and `/proto` UI icon map) from vbtd `Device` attributes for all paired
/// phones so iPhones (`VendorId 0x004C`/`0x05AC`, `iAP2` UUIDs) and Android phones (`AA` UUIDs)
/// have accurate per-device icons and protocol classification before any connection attempt.
async fn refresh_paired_device_protos(
    conn: &Connection,
    devs: &[vbtd::Obj],
    phone_cache: &mut aa::PhoneCache,
) {
    for d in devs {
        let mac = if d.has("getAddressAttribute") {
            vbtd::attr(conn, d, "getAddressAttribute")
                .await
                .and_then(|a| aa::extract_mac(&a))
        } else {
            None
        }
        .or_else(|| aa::extract_mac(&d.path));
        let _ = resolve_phone_proto(conn, d, mac.as_deref(), phone_cache).await;
    }
}

/// Infer the active Bluetooth phone's MAC from vbtd's `SerialPort` or connected `Device` objects
/// when an inbound connection arrived before `ports_tick` recorded `active_bt_mac`.
async fn infer_active_mac(conn: &Connection) -> Option<String> {
    let pid = vbtd::vbtd_pid()?;
    let objs = vbtd::discover(conn, pid).await;
    for o in objs.iter().filter(|o| o.has("SendData")) {
        if o.has("getDeviceAttribute") {
            if let Some(dev) = vbtd::attr(conn, o, "getDeviceAttribute").await {
                if let Some(m) = aa::extract_mac(&dev) {
                    return Some(m);
                }
            }
        }
        if let Some(m) = aa::extract_mac(&o.path) {
            return Some(m);
        }
    }
    for d in objs.iter().filter(|o| o.has("ConnectSPP") && o.has("getConnectedAttribute")) {
        if vbtd::attr_bool(conn, d, "getConnectedAttribute").await == Some(true) {
            if d.has("getAddressAttribute") {
                if let Some(a) = vbtd::attr(conn, d, "getAddressAttribute").await {
                    if let Some(m) = aa::extract_mac(&a) {
                        return Some(m);
                    }
                }
            }
            if let Some(m) = aa::extract_mac(&d.path) {
                return Some(m);
            }
        }
    }
    None
}

/// Resolve the connected Bluetooth peer's wireless projection protocol from vbtd `Device`
/// attributes (`VendorId`, `Modalias`, `UUIDs`, `EirUuid128`) first, then `PhoneCache`.
async fn resolve_connected_peer_proto(
    conn: &Connection,
    hint_mac: Option<&str>,
    phone_cache: &mut aa::PhoneCache,
) -> (Option<aa::SppProto>, Option<String>) {
    let mut mac = hint_mac.map(str::to_string);
    if mac.is_none() {
        mac = infer_active_mac(conn).await;
    }
    let Some(pid) = vbtd::vbtd_pid() else {
        let cached = mac.as_deref().and_then(|m| phone_cache.get(m));
        return (cached, mac);
    };
    let devs: Vec<vbtd::Obj> = vbtd::discover(conn, pid)
        .await
        .into_iter()
        .filter(|o| o.has("ConnectSPP"))
        .collect();

    let mut matched: Option<vbtd::Obj> = None;
    if let Some(target) = mac.as_deref() {
        for d in devs {
            if aa::extract_mac(&d.path).as_deref().is_some_and(|m| mac_eq(m, target)) {
                matched = Some(d);
                break;
            }
            if d.has("getAddressAttribute") {
                if let Some(a) = vbtd::attr(conn, &d, "getAddressAttribute").await {
                    if aa::extract_mac(&a).as_deref().is_some_and(|m| mac_eq(m, target)) {
                        matched = Some(d);
                        break;
                    }
                }
            }
        }
    } else {
        let mut connected = Vec::new();
        for d in devs {
            if d.has("getConnectedAttribute")
                && vbtd::attr_bool(conn, &d, "getConnectedAttribute").await == Some(true)
            {
                connected.push(d);
            }
        }
        if connected.len() == 1 {
            let d = connected.remove(0);
            if d.has("getAddressAttribute") {
                if let Some(a) = vbtd::attr(conn, &d, "getAddressAttribute").await {
                    mac = aa::extract_mac(&a);
                }
            }
            if mac.is_none() {
                mac = aa::extract_mac(&d.path);
            }
            matched = Some(d);
        }
    }

    if let Some(d) = matched {
        let proto = resolve_phone_proto(conn, &d, mac.as_deref(), phone_cache).await;
        return (proto, mac);
    }
    let cached = mac.as_deref().and_then(|m| phone_cache.get(m));
    (cached, mac)
}

/// Fallback protocol when an inbound RFCOMM channel stays silent and neither `SerialPort` UUIDs
/// nor vbtd `Device` attributes identified the peer. iAP2 peers send `FF 55` immediately on open
/// and Apple devices are caught by `VendorId`/`Modalias`, whereas Android Auto WPP mandates that
/// the Head Unit sends `WifiVersionRequest` first.
fn fallback_after_inbound_silence(mode: conf::WirelessMode) -> aa::SppProto {
    if mode.has_aa() {
        aa::SppProto::AndroidAuto
    } else {
        aa::SppProto::CarPlay
    }
}

/// Protocol to label the next inbound channel with after a car-side `ConnectSPP`, or `None` when
/// the dial was only a guess (Both mode, phone type unknown). vbtd's `ConnectSPP` returns `Ok(0)`
/// before SDP confirms the phone offers the service, so a guessed iAP2 dial to an Android phone
/// used to label the phone's own Android Auto channel as CarPlay: ~6 s of iAP2 detect, a failed
/// bring-up, then Android Auto (EV6, 2026-12-22). Unlabelled, the channel takes the deferred path:
/// iAP2 peers send `FF 55` at once, silence for `PENDING_PROTO_WAIT_MS` means Android Auto.
fn outbound_label(
    mode: conf::WirelessMode,
    resolved: Option<aa::SppProto>,
    dialled: aa::SppProto,
) -> Option<aa::SppProto> {
    match (mode, resolved) {
        (conf::WirelessMode::Both, None) => None,
        _ => Some(dialled),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DialOutcome {
    NotReady,
    Connected(aa::SppProto),
    Failed,
}

/// Unified car-side `ConnectSPP` dialer used by `switch_rx`, `bt_due`, and `connect_early`.
/// In `Both` mode for an unknown phone, if protocol 1 fails SDP (non-zero or error), immediately
/// falls back to protocol 2 in the same turn without waiting for a retry timer.
#[allow(clippy::too_many_arguments)]
async fn dial_device_projection(
    conn: &Connection,
    c: &conf::Conf,
    d: &vbtd::Obj,
    mac: Option<String>,
    attempt: u8,
    phone_cache: &mut aa::PhoneCache,
    last_outbound: &mut Option<(aa::SppProto, Option<String>, Instant)>,
    cleanup_uuids: &[&str],
    rec_rx: &mut mpsc::UnboundedReceiver<fifo::Rec>,
    chan_tx: &watch::Sender<Option<u16>>,
    known_ports: &mut Vec<String>,
) -> DialOutcome {
    // the marker first: until it exists there is no need to run wpa_cli/iw on a unit busy booting
    let ap_up = ap_ready_marker_ok(c) && ap_on_air().is_some();
    let cp_ready = c.mode.has_carplay()
        && ap_up
        && iface_has_ll6(&c.wifi_iface)
        && receiver_ready(&c.airplay_ports, &c.shim_identity).await;
    let aa_is_ready = c.mode.has_aa() && ap_up && aa::aa_ready(&c.aa_ready_file, &c.aa_sock);

    let resolved = resolve_phone_proto(conn, d, mac.as_deref(), phone_cache).await;
    let candidates: Vec<aa::SppProto> = match (c.mode, resolved) {
        (conf::WirelessMode::CarPlay, _) | (conf::WirelessMode::Both, Some(aa::SppProto::CarPlay)) => {
            if !cp_ready {
                log!("ConnectSPP deferred: waiting for CarPlay readiness (cp_ready={cp_ready})");
                return DialOutcome::NotReady;
            }
            vec![aa::SppProto::CarPlay]
        }
        (conf::WirelessMode::AndroidAuto, _) | (conf::WirelessMode::Both, Some(aa::SppProto::AndroidAuto)) => {
            if !aa_is_ready {
                log!("ConnectSPP deferred: waiting for Android Auto readiness (aa_ready={aa_is_ready})");
                return DialOutcome::NotReady;
            }
            vec![aa::SppProto::AndroidAuto]
        }
        (conf::WirelessMode::Both, None) => {
            if !cp_ready && !aa_is_ready {
                log!("ConnectSPP deferred: waiting for readiness (cp_ready={cp_ready}, aa_ready={aa_is_ready})");
                return DialOutcome::NotReady;
            }
            let order = if attempt % 2 == 0 {
                [aa::SppProto::AndroidAuto, aa::SppProto::CarPlay]
            } else {
                [aa::SppProto::CarPlay, aa::SppProto::AndroidAuto]
            };
            order
                .into_iter()
                .filter(|p| match p {
                    aa::SppProto::CarPlay => cp_ready,
                    aa::SppProto::AndroidAuto => aa_is_ready,
                })
                .collect()
        }
    };

    for proto in candidates {
        let (uuid, svc) = match proto {
            aa::SppProto::CarPlay => (c.phone_uuid.as_str(), "iAP2"),
            aa::SppProto::AndroidAuto => (c.aa_phone_uuid.as_str(), "Android Auto"),
        };
        *last_outbound = outbound_label(c.mode, resolved, proto).map(|p| (p, mac.clone(), Instant::now()));
        let r = connect_spp_clean(conn, d, uuid, svc, cleanup_uuids, rec_rx, chan_tx, known_ports).await;
        if matches!(r, Ok(0)) {
            // Note: vbtd's ConnectSPP returns Ok(0) asynchronously when the SDP/RFCOMM request is
            // queued, BEFORE verifying the remote phone supports `uuid`. Do NOT persist `proto` in
            // `PhoneCache` here; verified iAP2/WPP handshakes and vbtd attributes record the cache.
            return DialOutcome::Connected(proto);
        }
    }
    DialOutcome::Failed
}

async fn serial_ports(conn: &Connection) -> Vec<String> {
    let Some(pid) = vbtd::vbtd_pid() else { return Vec::new() };
    vbtd::discover(conn, pid)
        .await
        .into_iter()
        .filter(|o| o.has("SendData"))
        .map(|o| o.path)
        .collect()
}

/// Inspect newly-appeared `SerialPort` objects on D-Bus to classify CarPlay vs Android Auto
/// and extract the phone's Bluetooth MAC for `PhoneCache`.
async fn inspect_new_serial_port(
    conn: &Connection,
    known_ports: &[String],
) -> Vec<(String, Option<aa::SppProto>, Option<String>)> {
    let Some(pid) = vbtd::vbtd_pid() else { return Vec::new() };
    let objs = vbtd::discover(conn, pid).await;
    let mut out = Vec::new();
    for o in objs.into_iter().filter(|o| o.has("SendData") && !known_ports.contains(&o.path)) {
        let svc = if o.has("getServiceNameAttribute") {
            vbtd::attr(conn, &o, "getServiceNameAttribute").await
        } else {
            None
        };
        let local = if o.has("getLocalUUIDAttribute") {
            vbtd::attr(conn, &o, "getLocalUUIDAttribute").await
        } else {
            None
        };
        let remote = if o.has("getRemoteUUIDAttribute") {
            vbtd::attr(conn, &o, "getRemoteUUIDAttribute").await
        } else {
            None
        };
        let dev_attr = if o.has("getDeviceAttribute") {
            vbtd::attr(conn, &o, "getDeviceAttribute").await
        } else {
            None
        };
        let proto = aa::classify_serial_port(svc.as_deref(), local.as_deref(), remote.as_deref());
        let mac = dev_attr
            .as_deref()
            .and_then(aa::extract_mac)
            .or_else(|| aa::extract_mac(&o.path));
        out.push((o.path, proto, mac));
    }
    out
}

/// Our replies go to the TX thread the vbtd patch starts (D-Bus SerialPort.SendData is useless in
/// this build: it hands VBTSppManager an empty address, so every send ends in "Not connected"). Fixed
/// 1028-byte FIFO frames - u16 UIPC channel, u16 length, up to 1024 payload bytes - so each atomic
/// write is exactly one frame for the reader. Opened write-only: with no reader the open fails
/// (ENXIO) and is retried, so frames never queue unseen. The handle stays open for the session.
async fn tx_pump(mut rd: ReadHalf<DuplexStream>, mut chan: watch::Receiver<Option<u16>>, path: String) {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut fifo: Option<std::fs::File> = None;
    let mut buf = vec![0u8; 8192];
    loop {
        let n = match rd.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        let data = buf[..n].to_vec();
        log!("TX len={n} {}", packet_head(&data));
        let ch = match tokio::time::timeout(Duration::from_secs(3), chan.wait_for(Option::is_some)).await {
            Ok(Ok(v)) => v.unwrap_or(0),
            _ => {
                log!("TX: no UIPC channel known yet - DROPPED {n} bytes");
                state("tx_fail");
                continue;
            }
        };
        for chunk in data.chunks(1024) {
            let mut frame = [0u8; 1028];
            frame[..2].copy_from_slice(&ch.to_le_bytes());
            frame[2..4].copy_from_slice(&(chunk.len() as u16).to_le_bytes());
            frame[4..4 + chunk.len()].copy_from_slice(chunk);
            let mut ok = false;
            for attempt in 0..50 {
                if fifo.is_none() {
                    match std::fs::OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open(&path) {
                        Ok(f) => fifo = Some(f),
                        Err(e) => {
                            if attempt == 0 {
                                log!("TX: open {path}: {e} (is the vbtd TX thread reading?)");
                            }
                            tokio::time::sleep(Duration::from_millis(100)).await;
                            continue;
                        }
                    }
                }
                match fifo.as_mut().map(|f| f.write(&frame)) {
                    Some(Ok(1028)) => {
                        ok = true;
                        break;
                    }
                    Some(Err(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        tokio::time::sleep(Duration::from_millis(20)).await
                    }
                    other => {
                        log!("TX: FIFO write failed: {other:?}");
                        fifo = None;
                    }
                }
            }
            if !ok {
                log!("TX: DROPPED {} bytes", chunk.len());
                state("tx_fail");
                break;
            }
        }
    }
}

fn event_stage(ev: &BringupEvent) -> Option<&'static str> {
    Some(match ev {
        BringupEvent::Identified => "identified",
        BringupEvent::Authenticated => "authenticated",
        BringupEvent::Subscribed => "subscribed",
        BringupEvent::WifiConfigSent => "wifi_config_sent",
        BringupEvent::CarPlayStartSent { .. } => "carplay_start_sent",
        BringupEvent::Failed(_) => "session_failed",
        BringupEvent::Closed => "session_closed",
        BringupEvent::Incoming { .. } => return None,
    })
}

fn iface_ipv4(iface: &str) -> Option<std::net::Ipv4Addr> {
    let out = std::process::Command::new(tool("ip")).args(["-4", "-o", "addr", "show", "dev", iface]).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let mut it = text.split_whitespace();
    it.find(|t| *t == "inet")?;
    it.next()?.split('/').next()?.parse().ok()
}

/// What the Android Auto receiver needs before it starts WPP: our AP on air and its IPv4 address
/// on the interface (the address goes into `WifiStartRequest`). Started earlier, the car's AA stack
/// takes the phone's `WifiVersionResponse` and then never sends `WifiStartRequest` (EV6, 2026-12-23:
/// WPP began 2 s before the AP came up and that boot never connected).
///
/// Our DHCP server must be answering too: a phone that joins before it is gets no address, backs
/// off and retries (EV6, 2026-12-23: WPP done at 26 s, DHCP up at 31 s, the phone's address at
/// 46 s).
fn aa_network_ready() -> bool {
    let Some(c) = CONF.get() else { return false };
    ap_on_air().is_some()
        && ap_ready_marker_ok(c)
        && iface_ipv4(&c.wifi_iface).is_some()
        && std::fs::read_to_string("/proc/net/udp").is_ok_and(|t| udp_table_has_port(&t, 67))
}

/// Whether a `/proc/net/udp`-format table has a socket bound to local `port`.
fn udp_table_has_port(table: &str, port: u16) -> bool {
    let want = format!("{port:04X}");
    table.lines().skip(1).any(|l| {
        l.split_whitespace()
            .nth(1)
            .and_then(|local| local.rsplit_once(':'))
            .is_some_and(|(_, p)| p.eq_ignore_ascii_case(&want))
    })
}

fn iface_mac_colon(iface: &str) -> Option<String> {
    let raw = std::fs::read_to_string(format!("/sys/class/net/{iface}/address")).ok()?;
    let mac = raw.trim().to_ascii_uppercase();
    let valid = mac.len() == 17
        && mac.split(':').count() == 6
        && mac.split(':').all(|b| b.len() == 2 && b.bytes().all(|c| c.is_ascii_hexdigit()))
        && mac != "00:00:00:00:00:00";
    valid.then_some(mac)
}

/// True once AppProjection has loaded `libcpaac.so` (written `cpaac.pk`) AND is actively listening
/// on its AirPlay RTSP port (:7000) so `CarPlayStartSession` carries a valid key and the iPhone does
/// not hit `Connection refused` while AppManager is starting or restarting AppProjection (e.g. RVC).
async fn receiver_ready(ports: &[u32], shim_pk: &str) -> bool {
    if shim_public_key(shim_pk).is_none() {
        return false;
    }
    let check_ports: &[u32] = if ports.is_empty() { &[7000] } else { ports };
    for &p in check_ports {
        let Ok(port) = u16::try_from(p) else { continue };
        if matches!(
            tokio::time::timeout(
                Duration::from_millis(150),
                tokio::net::TcpStream::connect(("127.0.0.1", port)),
            )
            .await,
            Ok(Ok(_))
        ) {
            return true;
        }
    }
    false
}

/// Parse `/proc/net/if_inet6` (`addr ifindex plen scope flags dev`) and require a non-tentative
/// (`(flags & 0x40) == 0`), non-deprecated (`(flags & 0x20) == 0`) `fe80::` link-local address.
fn if_inet6_has_ready_ll6(text: &str, iface: &str) -> bool {
    text.lines().any(|line| {
        let mut parts = line.split_whitespace();
        let addr = parts.next().unwrap_or("");
        let _ifindex = parts.next();
        let _plen = parts.next();
        let _scope = parts.next();
        let flags = parts.next().and_then(|f| u32::from_str_radix(f, 16).ok());
        let dev = parts.next().unwrap_or("");
        dev == iface
            && addr.len() >= 4
            && addr[..4].eq_ignore_ascii_case("fe80")
            && flags.is_some_and(|f| (f & 0x40) == 0 && (f & 0x20) == 0)
    })
}

/// True once `iface` has a non-tentative, non-deprecated IPv6 link-local (`fe80::`) address, which
/// CarPlayStartSession needs.
fn iface_has_ll6(iface: &str) -> bool {
    let Ok(text) = std::fs::read_to_string("/proc/net/if_inet6") else {
        return false;
    };
    if_inet6_has_ready_ll6(&text, iface)
}

/// A source_version set in the config (the script's 950.7.1) wins over what the receiver reports.
fn conf_srcvers() -> Option<String> {
    CONF.get().map(|c| c.source_version.clone()).filter(|v| !v.is_empty())
}

/// Fill CarPlayStartSession's receiver fields from the car's own receiver: its Bonjour TXT first
/// (this libAirPlay refuses GET /info when idle), then GET /info. Logs only when the outcome
/// changes. True once deviceid and pk are known.
/// The receiver's pairing public key as libcpaac.so wrote it ("pk=<64 hex>"): this SDK puts no pk in
/// its Bonjour record and /info, and LIVI's CarPlayStartSession always carries one (run 26: pk_len=0).
fn shim_public_key(path: &str) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let pk = text.lines().find_map(|l| l.strip_prefix("pk="))?.trim();
    (pk.len() == 64 && pk.bytes().all(|b| b.is_ascii_hexdigit())).then(|| pk.to_ascii_lowercase())
}

fn fw_shim_mounted() -> bool {
    std::fs::read_to_string("/proc/mounts")
        .map(|m| m.contains(" /app/lib/libCarPlayAppFramework.so "))
        .unwrap_or(false)
}

async fn fill_receiver(cp: &mut CpConfig, ports: &[u32], iface: &str, shim: &str, last: &mut String) -> bool {
    if cp.public_key.is_empty() {
        if let Some(pk) = shim_public_key(shim) {
            log!("receiver public key from libcpaac.so ({shim}): {}...", &pk[..16]);
            cp.public_key = pk;
        }
    }
    if cp.device_id.is_none() {
        if let Some(mac) = iface_mac_colon(iface) {
            cp.device_id = Some(mac);
        }
    }
    // Fast path: when libcpaac.so has written `cpaac.pk` and `wlan0` MAC is known (which matches the
    // `deviceID` libcpaac.so injects into `/info`), both fields CarPlayStartSession needs are ready
    // without blocking on mDNS timeouts or hitting libAirPlay's idle `455 Method Not Valid`.
    if !cp.public_key.is_empty() && cp.device_id.is_some() {
        let pk_prefix: String = cp.public_key.chars().take(16).collect();
        let summary = format!(
            "receiver identity ready from shim + {iface}: port={} device_id={:?} pk={pk_prefix}...",
            cp.airplay_port,
            cp.device_id
        );
        if summary != *last {
            log!("{summary}");
            *last = summary;
        }
        state("receiver_info_ok");
        return true;
    }
    let ip = iface_ipv4(iface);
    let m = tokio::task::spawn_blocking(move || mdns::query(ip)).await.unwrap_or_else(|e| Err(e.to_string()));
    let (summary, ok) = match m {
        Ok(f) => {
            let s = format!("mDNS _airplay._tcp: instance={:?} port={:?} deviceid={:?} srcvers={:?} pk={:?} txt={:?}",
                            f.instance, f.port, f.device_id, f.source_version, f.public_key, f.txt);
            if let Some(p) = f.port {
                cp.airplay_port = p as u32;
            }
            if cp.device_id.is_none() {
                cp.device_id = f.device_id.clone();
            }
            if cp.public_key.is_empty() {
                cp.public_key = f.public_key.clone().unwrap_or_default();
            }
            if let Some(v) = f.source_version.filter(|_| conf_srcvers().is_none()) {
                cp.source_version = v;
            }
            (s, f.device_id.is_some() && f.public_key.is_some())
        }
        Err(me) => match receiver::fetch(ports).await {
            Ok(info) => {
                cp.airplay_port = info.port;
                if cp.device_id.is_none() {
                    cp.device_id = info.device_id.clone();
                }
                if cp.public_key.is_empty() {
                    cp.public_key = info.public_key.clone().unwrap_or_default();
                }
                if let Some(v) = info.source_version.as_ref().filter(|_| conf_srcvers().is_none()) {
                    cp.source_version = v.clone();
                }
                (format!("receiver /info: {info:?} (mDNS: {me})"), info.device_id.is_some() && info.public_key.is_some())
            }
            Err(ie) => (format!("receiver identity not available yet - mDNS: {me}; /info: {ie}"), false),
        },
    };
    if summary != *last {
        log!("{summary}");
        *last = summary;
    }
    if ok {
        state("receiver_info_ok");
    }
    ok
}

async fn run(mut c: conf::Conf) {
    state("start");
    let mut phone_cache = aa::PhoneCache::load(&c.phone_cache_file);
    let (switch_tx, mut switch_rx) = mpsc::channel::<String>(8);
    spawn_switch_server(switch_tx, phone_cache.shared_map());
    let (aa_nav_tx, mut aa_nav_rx) = mpsc::unbounded_channel::<String>();
    if c.mode.has_aa() {
        spawn_aa_nav_reader(&c.aa_nav_sock, aa_nav_tx);
    }
    let auth = if c.mode.has_carplay() {
        SharedCoprocessor::new(open_mfi(&c))
    } else {
        log!("MFi: skipped (mode=aa)");
        SharedCoprocessor::new(Box::new(NoCoprocessor))
    };

    if c.ev && !c.ev_pinned {
        if let Some(non_ev) = hud::detect_non_ev_powertrain() {
            c.ev = false;
            log!(
                "ev: non-EV powertrain detected ({non_ev}) - Apple Maps EV routing auto-disabled (set ev=1 in extra.conf to force)"
            );
        }
    }
    let detected_name = c.detected_name.as_deref().unwrap_or("");
    let (hud_prof, _) = hud::detect_profile(&c.hud_profile, detected_name);
    let ev_profile = ev::EvProfile::from_conf(&c, hud_prof);
    let ev_models = ev::EvModels::for_profile(&ev_profile);

    let id = identity(&c, &ev_profile);
    log!("identity: name={:?} bt_mac={} (from {}) ssid={:?}", id.name, hex(&id.bt_mac, 6),
         c.bt_mac_source, id.ssid);
    if id.bt_mac == [0; 6] {
        state("bt_mac_missing");
    }
    // Apple Maps EV routing: what the phone gets when it asks for the vehicle status (ev.rs)
    let vehicle = Arc::new(Vehicle::default());
    if c.ev {
        // When live SocketCAN is enabled, only pre-seed immediately from same-boot tmpfs
        // (`/run/iap2bt/ev-soc`) or a fixed config override so a stale `/rw_data/om/ev-soc`
        // (persisted on >=5% steps) never sends a higher previous-drive SoC before micom answers
        // `SetGreenCarInitialRequest` (~160 ms). `follow_live` falls back to `ev_soc_file` after 3 s
        // only if no live CAN fix arrives.
        let can_on = {
            let s = c.ev_can_iface.trim();
            !s.is_empty() && !s.eq_ignore_ascii_case("none") && !s.eq_ignore_ascii_case("off")
        };
        let live = c
            .ev_soc
            .is_none()
            .then(|| {
                ev::read_soc("/run/iap2bt/ev-soc")
                    .or_else(|| (!can_on).then(|| ev::read_soc(&c.ev_soc_file)).flatten())
            })
            .flatten();
        let init_tel = ev::EvTelemetry {
            soc_pct: live,
            soh_pct: ev::read_soh(&ev_profile, &c.ev_soc_file),
            ..Default::default()
        };
        let st = ev::status_value(&ev_profile, &init_tel, c.ev_soc, c.ev_range);
        log!(
            "ev: EV routing on - battery {} Wh, plugs {}, can {}, charge {}, status {st}",
            init_tel.effective_capacity_wh(&ev_profile),
            ev_profile.plugs,
            c.ev_can_iface,
            match (c.ev_soc, live) {
                (Some(_), _) => "fixed from the config".to_string(),
                (None, Some(_)) => "cached in tmpfs (/run/iap2bt/ev-soc)".to_string(),
                (None, None) if can_on => format!("awaiting live CAN ({}, 3s saved fallback)", c.ev_can_iface),
                (None, None) => format!("saved file ({})", c.ev_soc_file),
            }
        );
        if c.ev_soc.or(live).is_some() {
            ev_models.set_aux_power_w(ev::carplay_aux_power_w(&init_tel));
            vehicle.push_status(&st);
        }
        ev::set_aa_ev_forced(c.ev_pinned);
        ev::write_aa_ev_snapshot(
            ev::AA_EV_BIN_PATH,
            &ev_profile,
            &init_tel,
            c.ev_soc,
            c.ev_range,
        );
        tokio::spawn(ev::follow_live(
            vehicle.clone(),
            ev_models.clone(),
            ev_profile.clone(),
            c.ev_can_iface.clone(),
            c.ev_soc_file.clone(),
            c.ev_soc,
            c.ev_range,
        ));
    } else {
        ev::clear_aa_ev_snapshot(ev::AA_EV_BIN_PATH);
        log!("ev: EV routing off (ev=0)");
    }
    // Without EV routing nothing is ever sent, but the sender has to stay: VehicleFeed::quiet() drops it, and
    // then run_accessory's loop never waits again (a whole CPU core for as long as the session lasts).
    let silent = Vehicle::default();
    let feed = |on: bool| if on { vehicle.feed() } else { silent.feed() };

    let Some(conn) = bus(&c).await else {
        log!("FATAL: no session bus");
        state("bus_fail");
        std::process::exit(1);
    };
    let objs = wait_for_adapter(&conn).await;
    let mut relisten = VbtdRelisten::new(vbtd::vbtd_pid());
    let mut adapters: Vec<_> = objs.iter().filter(|o| o.has("ListenSPP")).cloned().collect();
    if adapters.is_empty() {
        log!("FATAL: no vbtd object offers ListenSPP");
        state("no_adapter");
        std::process::exit(1);
    }
    state("adapter_found");
    for (uuid, name) in &c.listen {
        for a in &adapters {
            // vbtd only refuses a repeat while an earlier call is still in flight (5 s), and it
            // answers at once, so retrying quickly is safe. At boot the first call can come ~0.1 s
            // before vbtd's SPP layer is enabled: Ok(7) (cold start 2026-11-28).
            let mut listened_ok = false;
            for attempt in 0..120 {
                let r = vbtd::call_i32(&conn, a, "ListenSPP", &(uuid.as_str(), name.as_str())).await;
                if r == Ok(0) || attempt % 20 == 0 {
                    log!("ListenSPP({uuid}, {name}) on {} attempt {attempt}: {r:?}", a.path);
                }
                if r == Ok(0) {
                    state(&format!("listen_ok {name}"));
                    listened_ok = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            if !listened_ok {
                log!("FATAL: ListenSPP({uuid}, {name}) on {} failed after 120 attempts", a.path);
                state("listen_fail");
                std::process::exit(1);
            }
        }
    }
    let listened = Instant::now();
    // the object dump and the receiver lookup (~1.5 s) come after ListenSPP: the phone may be
    // connecting already (start at boot)
    dump_objects(&conn, &objs).await;

    // the receiver may still be (re)starting; LIVI's default source version stands in until it answers
    let mut cp = cp_config(&c);
    if cp.source_version.is_empty() {
        cp.source_version = "320.17".to_string();
    }
    // one try now (the receiver may not be up yet at boot); the main loop keeps retrying without holding up advertising
    let mut last_rx_err = String::new();
    let mut have_receiver = if c.mode.has_carplay() {
        let ok = fill_receiver(&mut cp, &c.airplay_ports, &c.wifi_iface, &c.shim_identity, &mut last_rx_err).await;
        if !ok {
            state("receiver_info_pending");
        }
        log!("CarPlayStartSession will say: port={} device_id={:?} pk_len={} srcvers={}",
             cp.airplay_port, cp.device_id, cp.public_key.len(), cp.source_version);
        ok
    } else {
        true
    };

    let (rec_tx, mut rec_rx) = mpsc::unbounded_channel();
    if let Err(e) = fifo::spawn(&c.fifo, rec_tx) {
        log!("FATAL: open {}: {e}", c.fifo);
        state("fifo_fail");
        std::process::exit(1);
    }
    log!("reading {} - waiting for phone (mode={:?})", c.fifo, c.mode);
    state("waiting_for_phone");

    let (ev_tx, mut ev_rx) = mpsc::channel::<BringupEvent>(64);
    let (end_tx, mut end_rx) = mpsc::unbounded_channel::<u64>();
    let (aa_end_tx, mut aa_end_rx) = mpsc::unbounded_channel::<aa::SessionEnd>();
    let mut session: Option<Sess> = None;
    let mut aa_sess: Option<aa::Session> = None;
    let mut sid = 0u64;
    let mut aid = 0u64;
    let mut aa_was_active = false;
    let mut aa_poll_ticks = 0u8;
    let mut bt_guard_ticks = 0u8;
    let mut aa_no_sta_ticks = 0u8;
    let mut aa_sta_seen = false;
    let mut aa_rx_hb = aa::AaRxHeartbeat::default();
    let mut aa_idle_sta_polls = 0u8;
    let mut aa_verify_probed_ms = 0u64;
    let mut last_outbound: Option<(aa::SppProto, Option<String>, Instant)> = None;
    let mut active_bt_mac: Option<String> = None;
    let mut vbtd_aa_proj_mac: Option<String> = None;
    let mut vbtd_autoconnect_paused = std::path::Path::new(BT_AUTOPAUSE_MARKER).exists();
    if vbtd_autoconnect_paused {
        set_vbtd_autoconnect_paused(
            &conn,
            &adapters,
            &mut vbtd_autoconnect_paused,
            false,
            "startup recovery after prior session",
        )
        .await;
    }
    let mut pending_uipc_ch: Option<(u16, Instant)> = None;
    let mut aa_same_peer_verify: Option<(u16, Instant, Vec<Vec<u8>>)> = None;
    let mut ultra_backoff_seen = ultra_backoff_present(&c.shim_identity);
    let cleanup_uuids: Vec<&str> = match c.mode {
        conf::WirelessMode::CarPlay => vec![c.phone_uuid.as_str()],
        conf::WirelessMode::AndroidAuto => vec![c.aa_phone_uuid.as_str()],
        conf::WirelessMode::Both => vec![c.phone_uuid.as_str(), c.aa_phone_uuid.as_str()],
    };
    // A dead link while the phone is still connected would otherwise meet mid-stream bytes (run 5:
    // "peer does not speak iAP2" over and over). So a session started on an OLD connection is
    // gated: it sends the detect marker and drops input until the phone's own marker comes back.
    let mut fresh_conn = true;
    let mut resyncs = 0u32;
    let mut dropped_idle = 0usize;
    // UIPC channel of the current connection, from the tap's open marker (or the first data)
    let (chan_tx, chan_rx) = watch::channel::<Option<u16>>(None);
    let mut tx_confirmed = false;
    let mut connect_tick = tokio::time::interval(Duration::from_secs(30));
    connect_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    connect_tick.tick().await;
    let mut early: Vec<tokio::time::Instant> =
        c.connect_early.iter().map(|s| tokio::time::Instant::from_std(listened) + Duration::from_secs(*s)).collect();
    if !early.is_empty() {
        log!("car-side ConnectSPP {:?} s after ListenSPP unless the phone connects first", c.connect_early);
    }
    // the phone's Device objects (paired phones), polled for Connected while nothing is open. At
    // boot vbtd registers them only after its adapter (car log 2026-11-28: 0 at ListenSPP), so an
    // empty list is looked up again, once a second, for the first 2 minutes, and periodically while
    // idle thereafter so newly paired phones or walk-away reconnects are caught.
    let is_dev = |o: &vbtd::Obj| o.has("ConnectSPP") && o.has("getConnectedAttribute");
    let mut bt_devs: Vec<vbtd::Obj> = objs.iter().filter(|o| is_dev(o)).cloned().collect();
    if !bt_devs.is_empty() {
        refresh_paired_device_protos(&conn, &bt_devs, &mut phone_cache).await;
    }
    let mut bt_watch = BtReconnectWatch::new(c.connect_after_bt);
    let mut bt_poll = tokio::time::interval(Duration::from_millis(500));
    bt_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut bt_poll_slow = false;
    let mut bt_polls = 0u32;
    let mut was_discoverable = false;
    if let Some(n) = c.connect_after_bt {
        log!("car-side ConnectSPP {n} s after the phone's Bluetooth connects unless it opens iAP2 first ({} device object(s))",
             bt_devs.len());
    } else {
        log!("car-side ConnectSPP after Bluetooth reconnect: armed after first session (default {} s, {} device object(s))",
             bt_watch.delay_secs(), bt_devs.len());
    }
    // LIVI's link opens by sending the iAP2 detect marker itself, so a session must start when vbtd
    // reports a new SPP connection, not only once the phone has sent something.
    let mut ports_tick = tokio::time::interval(Duration::from_millis(1500));
    ports_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut receiver_tick = tokio::time::interval(Duration::from_secs(10));
    receiver_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut known_ports = serial_ports(&conn).await;
    log!("SerialPort objects present at start (ignored): {known_ports:?}");
    let link = LinkConfig {
        max_outstanding: 4,
        control_version: 2,
        max_packet_len: c.link_max_packet,
        retransmit_timeout_ms: c.link_rto_ms,
        max_retransmits: c.link_retries,
        ..Default::default()
    };
    log!("iAP2 link: max_packet_len={} retransmit={} ms x {}", link.max_packet_len,
         link.retransmit_timeout_ms, link.max_retransmits);
    let np_path = std::path::Path::new(&c.tunnel_down)
        .parent()
        .map(|p| p.join("cpnp.down").to_string_lossy().into_owned())
        .unwrap_or_else(|| "/run/iap2bt/cpnp.down".to_string());
    let np = if c.mode.has_carplay() {
        nowplaying::Bridge::open(&np_path)
    } else {
        nowplaying::Bridge::open("")
    };
    let start = |why: &str, cp: &CpConfig, sid: u64, gated: bool| -> Sess {
        log!("starting iAP2 session #{sid} ({why}){}", if gated { " - gated until the phone's detect marker" } else { "" });
        state(if gated { "session_resync" } else { "session_start" });
        let (ours, theirs) = tokio::io::duplex(1 << 16);
        let (rd, wr) = tokio::io::split(ours);
        let (channel, mut art_rx) = spawn_link_stream(theirs, link.clone(), false);
        let np_art = np.clone();
        tokio::spawn(async move {
            while let Some(data) = art_rx.recv().await {
                np_art.on_artwork(data);
            }
        });
        tokio::spawn(tx_pump(rd, chan_rx.clone(), c.tx_fifo.clone()));
        let (auth, mut id, cp, ev_tx, end_tx, vfeed, ev_models) = (
            auth.clone(),
            id.clone(),
            cp.clone(),
            ev_tx.clone(),
            end_tx.clone(),
            feed(c.ev),
            ev_models.clone(),
        );
        if !c.name_pinned {
            if let Some(fresh) = conf::vbt_display_name() {
                if id.name != fresh {
                    log!("identity: refreshed vehicle name from VBTConfig.json: {:?} -> {:?}", id.name, fresh);
                    id.name = fresh;
                }
            }
        }
        // at boot the shim may write the receiver key only after our first lookup
        let mut cp = cp;
        let ultra_theme = current_ultra_theme(&c.shim_identity);
        id.theme = ultra_theme.clone();
        cp.theme = ultra_theme;
        if id.theme.is_some() {
            log!("session #{sid}: CarPlay Ultra theme ({ULTRA_THEME_SPEC}) enabled");
        }
        if cp.public_key.is_empty() {
            if let Some(pk) = shim_public_key(&c.shim_identity) {
                log!("receiver public key from libcpaac.so ({}): {}...", c.shim_identity, &pk[..16]);
                cp.public_key = pk;
            }
        }
        if cp.device_id.is_none() {
            if let Some(mac) = iface_mac_colon(&c.wifi_iface) {
                cp.device_id = Some(mac);
            }
        }
        let shim_id_path = c.shim_identity.clone();
        let wifi_if_name = c.wifi_iface.clone();
        tokio::spawn(async move {
            // If the phone initiated SPP inbound at very early cold boot before AppProjection finished
            // writing cpaac.pk, wait briefly (while link-layer SYN/ACK proceeds in spawn_link_stream)
            // so CarPlayStartSession never goes out with pk_len=0.
            if cp.public_key.is_empty() && fw_shim_mounted() && START.elapsed() < Duration::from_secs(35) {
                for _ in 0..48 {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    if cp.device_id.is_none() {
                        cp.device_id = iface_mac_colon(&wifi_if_name);
                    }
                    if let Some(pk) = shim_public_key(&shim_id_path) {
                        log!("receiver public key arrived during early session #{sid}: {}...", &pk[..16]);
                        cp.public_key = pk;
                        break;
                    }
                }
            }
            if cp.device_id.is_none() {
                cp.device_id = iface_mac_colon(&wifi_if_name);
            }
            run_accessory(ev::EvChannel::new(channel, ev_models), auth, id, cp, ev_tx, vfeed).await;
            let _ = end_tx.send(sid);
        });
        Sess { sid, ch: None, wr, gated, dropped: 0, start_sent: None, started_at: Instant::now() }
    };

    // iAP2 inside the CarPlay session (tunnel.rs): the shim's FIFOs exist only when the script set
    // them up; LIVI's tunnel link settings
    let tun_link = LinkConfig { max_outstanding: 4, control_version: 2, zero_ack: true, ..Default::default() };
    let (tun_tx, mut tun_rx) = mpsc::unbounded_channel::<tunnel::Up>();
    let (tun_end_tx, mut tun_end_rx) = mpsc::unbounded_channel::<u64>();
    let (tev_tx, mut tev_rx) = mpsc::channel::<BringupEvent>(64);
    let mut shutdown_rx = install_shutdown_signal_pipe();
    let mut tun_down: Option<mpsc::Sender<Vec<u8>>> = None;
    if c.mode.has_carplay() {
        if std::path::Path::new(&c.tunnel_up).exists() && std::path::Path::new(&c.tunnel_down).exists() {
            match (tunnel::spawn_reader(&c.tunnel_up, tun_tx), tunnel::spawn_writer(&c.tunnel_down)) {
                (Ok(()), Ok(down)) => {
                    log!("tunnel: iAP2 inside the CarPlay session via {} / {}", c.tunnel_up, c.tunnel_down);
                    tun_down = Some(down);
                }
                (r, w) => log!("tunnel: FIFOs unusable ({:?} / {:?}) - off", r.err(), w.err()),
            }
        } else {
            log!("tunnel: no FIFOs ({}) - off", c.tunnel_up);
        }
    }
    let mut tun: Option<WriteHalf<DuplexStream>> = None;
    let mut tun_n = 0u64;
    let mut bt_frames = framelog::FrameLog::new("iAP2", Instant::now());
    let mut tun_frames = framelog::FrameLog::new("tunnel iAP2", Instant::now());
    let mut hud = hud::Hud::new_for_car(&c.hud_tty, &c.hud_profile, c.detected_name.as_deref().unwrap_or(""));
    hud.units = hud::Units::parse(&c.hud_units);
    hud.own = c.hud_own.clone();
    let mut precond = precond::Precond::default();
    let mut hud_tick = tokio::time::interval(Duration::from_millis(200));
    hud_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        let bt_idle = tun.is_none()
            && aa_sess.is_none()
            && !aa_was_active
            && pending_uipc_ch.is_none()
            && session.as_ref().is_none_or(|s| s.gated && s.ch.is_none());
        if !bt_idle {
            bt_watch.cancel_pending();
        }
        let bt_armed = bt_watch.is_enabled(sid + aid, tun_n);
        let bt_due = bt_watch.pending_at();
        let pending_deadline = pending_uipc_ch
            .map(|(_, at)| tokio::time::Instant::from_std(at + Duration::from_millis(PENDING_PROTO_WAIT_MS)));
        let sess_deadline = if tun.is_none() {
            session.as_ref().map(|s| tokio::time::Instant::from_std(session_deadline(s.started_at, s.start_sent)))
        } else {
            None
        };
        tokio::select! {
            biased;
            _ = async {
                if let Some(ref mut rx) = shutdown_rx {
                    let mut b = [0u8; 1];
                    let _ = rx.read(&mut b).await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {
                log!("received shutdown signal - cleaning up HUD and vbtd state");
                hud.end("daemon shutting down");
                set_vbtd_aa_projection_state(&conn, &adapters, &mut vbtd_aa_proj_mac, None, false).await;
                set_vbtd_autoconnect_paused(
                    &conn,
                    &adapters,
                    &mut vbtd_autoconnect_paused,
                    false,
                    "daemon shutting down",
                )
                .await;
                state("shutdown");
                return;
            }
            Some(rec) = rec_rx.recv() => {
                if rec.event != 3 {
                    // markers from the vbtd tap: 0xF0 = channel opened + RX-ready sent (offset field
                    // = ioctl result), 4 = RX_DATA_READY notification, anything else = other UIPC event
                    match rec.event {
                        0xF0 => {
                            log!("TAP: channel {} opened, RX_READY requested (ioctl result {})",
                                 rec.layer_specific, rec.offset);

                            // Always inspect newly-appeared SerialPort(s) to identify the peer MAC
                            // and protocol before deciding whether to accept or isolate this SPP channel.
                            let mut inspected = inspect_new_serial_port(&conn, &known_ports).await;
                            if inspected.is_empty() && (c.mode == conf::WirelessMode::Both || tun.is_some() || aa_was_active) {
                                tokio::time::sleep(Duration::from_millis(60)).await;
                                inspected = inspect_new_serial_port(&conn, &known_ports).await;
                            }
                            let mut sp_proto = None;
                            let mut incoming_mac = None;
                            for (path, p, mac) in inspected {
                                if !known_ports.contains(&path) {
                                    known_ports.push(path);
                                }
                                if incoming_mac.is_none() {
                                    incoming_mac = mac.clone();
                                }
                                if let Some(p) = p {
                                    if let Some(m) = mac {
                                        phone_cache.record(&m, p);
                                    }
                                    if sp_proto.is_none() {
                                        sp_proto = Some(p);
                                    }
                                }
                            }

                            let proto = match c.mode {
                                conf::WirelessMode::CarPlay => Some(aa::SppProto::CarPlay),
                                conf::WirelessMode::AndroidAuto => Some(aa::SppProto::AndroidAuto),
                                conf::WirelessMode::Both => {
                                    if sp_proto.is_some() {
                                        sp_proto
                                    } else if let Some((p, mac, _)) = last_outbound
                                        .as_ref()
                                        .filter(|(_, _, at)| at.elapsed() < Duration::from_secs(8))
                                    {
                                        if incoming_mac.is_none() {
                                            incoming_mac = mac.clone();
                                        }
                                        Some(*p)
                                    } else if tun.is_none() && !aa_was_active {
                                        let (p, resolved_mac) = resolve_connected_peer_proto(
                                            &conn,
                                            incoming_mac.as_deref().or(active_bt_mac.as_deref()),
                                            &mut phone_cache,
                                        )
                                        .await;
                                        if incoming_mac.is_none() {
                                            incoming_mac = resolved_mac;
                                        }
                                        p
                                    } else if let Some(inc) = incoming_mac.as_deref() {
                                        phone_cache.get(inc)
                                    } else {
                                        None
                                    }
                                }
                            };

                            if should_ignore_bg_spp(
                                tun.is_some(),
                                aa_was_active,
                                active_bt_mac.as_deref(),
                                proto,
                                incoming_mac.as_deref(),
                            ) {
                                log!(
                                    "ignoring background SPP open on ch={} (proto={proto:?}, mac={incoming_mac:?}) while wireless projection is active on {active_bt_mac:?} - use Phone connection switch button",
                                    rec.layer_specific
                                );
                                if let (Some(inc_mac), Some(pid)) = (incoming_mac.as_deref(), vbtd::vbtd_pid()) {
                                    for d in vbtd::discover(&conn, pid).await.into_iter().filter(|o| o.has("DisconnectSPP")) {
                                        let dm = aa::extract_mac(&d.path);
                                        if dm.as_deref().is_some_and(|m| mac_eq(m, inc_mac)) {
                                            for cu in &cleanup_uuids {
                                                disconnect_spp_on(&conn, &d, cu).await;
                                            }
                                        }
                                    }
                                }
                                continue;
                            }

                            active_bt_mac = incoming_mac;
                            bt_watch.cancel_pending();
                            pending_uipc_ch = None;

                            let aa_live_now = aa_was_active && aa::aa_active(&c.aa_active_file);
                            if should_defer_same_peer_aa_spp(aa_live_now, proto) {
                                log!(
                                    "AA RFCOMM ch={} opened while Wireless AA is active - verifying for {AA_ACTIVE_VERIFY_WAIT_MS} ms whether :5288 dropped",
                                    rec.layer_specific
                                );
                                aa_same_peer_verify = Some((rec.layer_specific, Instant::now(), Vec::new()));
                                fresh_conn = false;
                                resyncs = 0;
                                dropped_idle = 0;
                                continue;
                            }

                            if proto.is_some() || (!tun.is_some() && !aa_live_now) {
                                let _ = chan_tx.send(Some(rec.layer_specific));
                            }

                            match proto {
                                Some(aa::SppProto::AndroidAuto) => {
                                    aa_same_peer_verify = None;
                                    if let Some(old) = aa_sess.take() {
                                        old.close();
                                    }
                                    if let Some(mut old) = session.take() {
                                        let _ = old.wr.shutdown().await;
                                    }
                                    aid += 1;
                                    state("aa_wpp_start");
                                    aa_sess = Some(aa::Session::spawn(
                                        aid,
                                        rec.layer_specific,
                                        c.aa_sock.clone(),
                                        c.tx_fifo.clone(),
                                        aa_end_tx.clone(),
                                    ));
                                }
                                Some(aa::SppProto::CarPlay) => {
                                    if let Some(old) = aa_sess.take() {
                                        old.close();
                                    }
                                    if session.as_ref().is_some_and(|s| s.ch.is_some() || s.gated) {
                                        if let Some(mut old) = session.take() {
                                            log!("new connection while session #{} runs - closing it", old.sid);
                                            let _ = old.wr.shutdown().await;
                                        }
                                        sid += 1;
                                        session = Some(start(&format!("new connection on channel {}", rec.layer_specific), &cp, sid, false));
                                    } else if let Some(s) = &session {
                                        log!("channel opened for session #{} (no data yet) - keeping it", s.sid);
                                    } else {
                                        sid += 1;
                                        session = Some(start(&format!("new connection on channel {}", rec.layer_specific), &cp, sid, false));
                                    }
                                }
                                None => {
                                    log!("Both mode: deferring session start on ch={} (awaiting first bytes or SerialPort)", rec.layer_specific);
                                    pending_uipc_ch = Some((rec.layer_specific, Instant::now()));
                                }
                            }
                            fresh_conn = false;
                            resyncs = 0;
                            dropped_idle = 0;
                        }
                        0xF1 => {
                            if !tx_confirmed {
                                log!("TAP: vbtd sent our first frame on channel {} (BrcmSpp_send result {})",
                                     rec.layer_specific, rec.offset);
                                tx_confirmed = true;
                                state("tx_sent");
                            }
                            continue;
                        }
                        0xF2 => log!("TAP: vbtd TX thread running"),
                        4 => log!("TAP: RX_DATA_READY on channel {}", rec.layer_specific),
                        e => log!("TAP: UIPC event {e} on channel {}", rec.layer_specific),
                    }
                    state(&format!("tap_event {}", rec.event));
                    continue;
                }
                if chan_rx.borrow().is_none() {
                    let _ = chan_tx.send(Some(rec.layer_specific));
                }

                // Route to active Android Auto WPP session if channel matches
                if let Some(aa) = aa_sess.as_ref() {
                    if rec.layer_specific == aa.uipc_ch {
                        aa.send_rx(rec.data);
                        continue;
                    }
                }

                // Buffer RX bytes if this channel is in the active-AA duplicate-SPP verify window
                if let Some((vch, _, ref mut vbuf)) = aa_same_peer_verify {
                    if rec.layer_specific == vch {
                        if vbuf.len() < 16 {
                            vbuf.push(rec.data);
                        }
                        continue;
                    }
                }

                // Resolve deferred Both-mode channel on first RX bytes
                if let Some((pch, _)) = pending_uipc_ch {
                    if rec.layer_specific == pch {
                        if let Some(proto) = aa::classify_bytes(&rec.data) {
                            pending_uipc_ch = None;
                            if should_ignore_bg_spp(
                                tun.is_some(),
                                aa_was_active,
                                active_bt_mac.as_deref(),
                                Some(proto),
                                None,
                            ) {
                                log!("ignoring classified background SPP bytes on ch={pch} (proto={proto:?}) while projection is active");
                                continue;
                            }
                            let aa_live_now = aa_was_active && aa::aa_active(&c.aa_active_file);
                            if should_defer_same_peer_aa_spp(aa_live_now, Some(proto)) {
                                log!(
                                    "AA WPP bytes on ch={pch} while Wireless AA is active - verifying for {AA_ACTIVE_VERIFY_WAIT_MS} ms whether :5288 dropped"
                                );
                                aa_same_peer_verify = Some((pch, Instant::now(), vec![rec.data]));
                                continue;
                            }
                            let _ = chan_tx.send(Some(pch));
                            if let Some(m) = active_bt_mac.as_deref() {
                                phone_cache.record(m, proto);
                            }
                            match proto {
                                aa::SppProto::AndroidAuto if aa::is_stray_connect_status(&rec.data) => {
                                    if aa::connect_status_code(&rec.data).is_some_and(|n| n != 0) {
                                        state("aa_wifi_join_failed");
                                    }
                                    log!("late WifiConnectStatus on ch={pch} after the WPP session ended ({}, bytes {}) - ignored (a new session would reset the live Android Auto session)", aa::connect_status_text(&rec.data), hex(&rec.data, 32));
                                    continue;
                                }
                                aa::SppProto::AndroidAuto => {
                                    if let Some(mut old) = session.take() {
                                        let _ = old.wr.shutdown().await;
                                    }
                                    aid += 1;
                                    state("aa_wpp_start");
                                    let s = aa::Session::spawn(
                                        aid,
                                        rec.layer_specific,
                                        c.aa_sock.clone(),
                                        c.tx_fifo.clone(),
                                        aa_end_tx.clone(),
                                    );
                                    s.send_rx(rec.data);
                                    aa_sess = Some(s);
                                    continue;
                                }
                                aa::SppProto::CarPlay => {
                                    sid += 1;
                                    session = Some(start(&format!("classified iAP2 on channel {pch}"), &cp, sid, false));
                                }
                            }
                        }
                    }
                }

                // In Both mode (or AA-only mode), a WPP frame arriving after the prior WPP session's
                // 15 s post-info idle window closed (e.g. Android 17's ~36 s WifiConnectStatus(status=-11)
                // when a direct-port EV6 USB Wi-Fi adapter has silent RF) has pending_uipc_ch == None
                // and aa_sess == None: handle it as Android Auto instead of falling through to Apple
                // iAP2 resync and blasting FF 55 02 00 EE 10 at the Android phone.
                if c.mode.has_aa()
                    && aa_sess.is_none()
                    && session.is_none()
                    && aa::classify_bytes(&rec.data) == Some(aa::SppProto::AndroidAuto)
                {
                    if let Some(m) = active_bt_mac.as_deref() {
                        phone_cache.record(m, aa::SppProto::AndroidAuto);
                    }
                    if aa::is_stray_connect_status(&rec.data) {
                        if aa::connect_status_code(&rec.data).is_some_and(|n| n != 0) {
                            state("aa_wifi_join_failed");
                        }
                        log!(
                            "late WifiConnectStatus on ch={} after the WPP session ended ({}, bytes {}) - ignored (a new session would reset the live Android Auto session)",
                            rec.layer_specific,
                            aa::connect_status_text(&rec.data),
                            hex(&rec.data, 32)
                        );
                        continue;
                    }
                    if tun.is_none() && !aa_was_active {
                        if let Some(mut old) = session.take() {
                            let _ = old.wr.shutdown().await;
                        }
                        aid += 1;
                        state("aa_wpp_start");
                        let s = aa::Session::spawn(
                            aid,
                            rec.layer_specific,
                            c.aa_sock.clone(),
                            c.tx_fifo.clone(),
                            aa_end_tx.clone(),
                        );
                        s.send_rx(rec.data);
                        aa_sess = Some(s);
                    }
                    continue;
                }

                if !c.mode.has_carplay() {
                    if aa_sess.is_none() && !aa_was_active {
                        if aa::is_stray_connect_status(&rec.data) {
                            if aa::connect_status_code(&rec.data).is_some_and(|n| n != 0) {
                                state("aa_wifi_join_failed");
                            }
                            log!("late WifiConnectStatus on ch={} after the WPP session ended ({}, bytes {}) - ignored (a new session would reset the live Android Auto session)", rec.layer_specific, aa::connect_status_text(&rec.data), hex(&rec.data, 32));
                            continue;
                        }
                        aid += 1;
                        state("aa_wpp_start");
                        let s = aa::Session::spawn(
                            aid,
                            rec.layer_specific,
                            c.aa_sock.clone(),
                            c.tx_fifo.clone(),
                            aa_end_tx.clone(),
                        );
                        s.send_rx(rec.data);
                        aa_sess = Some(s);
                    }
                    continue;
                }

                if tun.is_some() || aa_was_active {
                    continue;
                }

                log!("RX ch={} ls=0x{:04x} ev={} len={} {}", rec.channel, rec.layer_specific,
                     rec.event, rec.data.len(), packet_head(&rec.data));
                let marker = find(&rec.data, &DETECT_MARKER);
                if session.is_none() {
                    if marker.is_some() || fresh_conn {
                        state("bt_data");
                        sid += 1;
                        fresh_conn = false;
                        bt_watch.cancel_pending();
                        session = Some(start(&format!("data on uipc channel {}", rec.channel), &cp, sid, false));
                    } else if resyncs < MAX_RESYNCS {
                        resyncs += 1;
                        sid += 1;
                        session = Some(start(&format!("resync {resyncs}/{MAX_RESYNCS}: data from a dead link"), &cp, sid, true));
                    } else {
                        if dropped_idle == 0 {
                            log!("no session and resyncs used up - dropping data until a new connection");
                        }
                        dropped_idle += rec.data.len();
                        continue;
                    }
                }
                if let Some(s) = session.as_mut() {
                    let ch = *s.ch.get_or_insert(rec.channel);
                    if rec.channel != ch {
                        log!("(data on uipc channel {} ignored; session is on {ch})", rec.channel);
                        continue;
                    }
                    let mut data = &rec.data[..];
                    if s.gated {
                        match marker {
                            Some(pos) => {
                                log!("resync: the phone's detect marker arrived after {} dropped bytes", s.dropped);
                                s.gated = false;
                                data = &rec.data[pos..];
                            }
                            None => {
                                if s.dropped == 0 {
                                    log!("resync: dropping mid-stream data until the phone answers our detect");
                                }
                                s.dropped += data.len();
                                continue;
                            }
                        }
                    }
                    if let Err(e) = s.wr.write_all(data).await {
                        log!("link input closed: {e}");
                    }
                }
            }
            Some(up) = tun_rx.recv() => match up {
                tunnel::Up::Start => {
                    let Some(down) = tun_down.clone() else { continue };
                    if let Some(mut old) = tun.take() {
                        let _ = old.shutdown().await;
                    }
                    if let Some(mut old) = session.take() {
                        log!(
                            "tunnel started - closing BT iAP2 session #{}{}",
                            old.sid,
                            if old.gated {
                                " (idle resync)"
                            } else {
                                " (handed over to Wi-Fi tunnel)"
                            }
                        );
                        let _ = old.wr.shutdown().await;
                    }
                    np.reset();
                    bt_watch.on_tunnel_start();
                    set_vbtd_aa_projection_state(&conn, &adapters, &mut vbtd_aa_proj_mac, None, false).await;
                    if active_bt_mac.is_none() {
                        active_bt_mac = infer_active_mac(&conn).await;
                    }
                    tun_n += 1;
                    log!("tunnel: CarPlay session started - iAP2 session T{tun_n} inside it");
                    tun_frames.restart(Instant::now());
                    state("tunnel_start");
                    let (ours, theirs) = tokio::io::duplex(1 << 16);
                    let (mut rd, wr) = tokio::io::split(ours);
                    let (channel, mut art_rx) = spawn_link_stream(theirs, tun_link.clone(), true);
                    let np_art = np.clone();
                    tokio::spawn(async move {
                        while let Some(data) = art_rx.recv().await {
                            np_art.on_artwork(data);
                        }
                    });
                    tokio::spawn(async move {
                        let mut buf = vec![0u8; 65536];
                        let mut drops = 0u64;
                        while let Ok(n) = rd.read(&mut buf).await {
                            if n == 0 {
                                break;
                            }
                            let pkt = buf[..n].to_vec();
                            match tokio::time::timeout(Duration::from_millis(250), down.send(pkt)).await {
                                Ok(Ok(())) => {}
                                Ok(Err(_)) => break,
                                Err(_) => {
                                    drops += 1;
                                    if drops == 1 || drops % 100 == 0 {
                                        log!("tunnel: cptun.down stalled/full, dropped {drops} packet(s)");
                                    }
                                }
                            }
                        }
                    });
                    let (auth, mut id, mut cp, tev_tx, vfeed, ev_models) = (auth.clone(), id.clone(), cp.clone(), tev_tx.clone(), feed(c.ev), ev_models.clone());
                    let ultra_theme = current_ultra_theme(&c.shim_identity);
                    id.theme = ultra_theme.clone();
                    cp.theme = ultra_theme;
                    if !c.name_pinned {
                        if let Some(fresh) = conf::vbt_display_name() {
                            if id.name != fresh {
                                log!("identity: refreshed vehicle name from VBTConfig.json: {:?} -> {:?}", id.name, fresh);
                                id.name = fresh;
                            }
                        }
                    }
                    if cp.public_key.is_empty() {
                        if let Some(pk) = shim_public_key(&c.shim_identity) {
                            cp.public_key = pk;
                        }
                    }
                    let tun_end_tx = tun_end_tx.clone();
                    let my_tun_n = tun_n;
                    tokio::spawn(async move {
                        run_accessory(ev::EvChannel::new(channel, ev_models), auth, id, cp, tev_tx, vfeed).await;
                        log!("tunnel: iAP2 session T{my_tun_n} ended");
                        let _ = tun_end_tx.send(my_tun_n);
                    });
                    tun = Some(wr);
                    set_vbtd_autoconnect_paused(
                        &conn,
                        &adapters,
                        &mut vbtd_autoconnect_paused,
                        true,
                        "Wireless CarPlay tunnel active",
                    )
                    .await;
                }
                tunnel::Up::Data(d) => match tun.as_mut() {
                    Some(wr) => {
                        if let Err(e) = wr.write_all(&d).await {
                            log!("tunnel: link input closed: {e}");
                            tun = None;
                            resyncs = 0;
                            dropped_idle = 0;
                            if !aa_was_active {
                                set_vbtd_autoconnect_paused(
                                    &conn,
                                    &adapters,
                                    &mut vbtd_autoconnect_paused,
                                    false,
                                    "Wireless CarPlay tunnel link closed",
                                )
                                .await;
                            }
                            bt_watch.on_tunnel_end(Instant::now());
                        }
                    }
                    None => log!("tunnel: {} bytes from the phone with no tunnel session - dropped", d.len()),
                },
                tunnel::Up::End => {
                    if let Some(mut old) = tun.take() {
                        if let Some(line) = tun_frames.flush(Instant::now()) {
                            log!("{line}");
                        }
                        log!("tunnel: CarPlay session ended - closing iAP2 session T{tun_n}");
                        state("tunnel_end");
                        hud.end("the CarPlay session ended");
                        let _ = old.shutdown().await;
                        if let Some(mut old_sess) = session.take() {
                            log!("tunnel ended - closing stale BT session #{}", old_sess.sid);
                            let _ = old_sess.wr.shutdown().await;
                        }
                        resyncs = 0;
                        dropped_idle = 0;
                        if !aa_was_active {
                            set_vbtd_autoconnect_paused(
                                &conn,
                                &adapters,
                                &mut vbtd_autoconnect_paused,
                                false,
                                "Wireless CarPlay tunnel ended",
                            )
                            .await;
                        }
                        bt_watch.on_tunnel_end(Instant::now());
                        if !redial_disabled() {
                            bt_watch.arm_redial(active_bt_mac.clone());
                        }
                    }
                }
                tunnel::Up::SetupFailed => {
                    if tun.is_none() {
                        let now = Instant::now();
                        let now_backoff = ultra_backoff_present(&c.shim_identity);
                        let stepped_down = now_backoff && !ultra_backoff_seen;
                        ultra_backoff_seen = now_backoff;
                        if let Some(mut old) = session.take() {
                            log!(
                                "tunnel: RTSP session torn down during SETUP before startSession - closing BT iAP2 session #{} for fast retry{}",
                                old.sid,
                                if stepped_down { " (CarPlay Ultra stepped down to Classic -> resetting retry budget)" } else { "" }
                            );
                            state("setup_teardown");
                            let _ = old.wr.shutdown().await;
                            resyncs = 0;
                            dropped_idle = 0;
                            if stepped_down {
                                bt_watch.on_protocol_stepdown(now);
                            } else {
                                bt_watch.on_bringup_failed(now);
                            }
                        } else if stepped_down {
                            log!(
                                "tunnel: RTSP session torn down during SETUP before startSession (CarPlay Ultra stepped down to Classic -> resetting retry budget)"
                            );
                            state("setup_teardown");
                            bt_watch.on_protocol_stepdown(now);
                        } else {
                            log!("tunnel: RTSP session torn down during SETUP before startSession (no active BT session)");
                            bt_watch.shorten_cooldown(now, TUNNEL_END_COOLDOWN_SECS);
                        }
                    }
                }
            },
            Some(ended_tun) = tun_end_rx.recv() => {
                if ended_tun != tun_n || tun.is_none() {
                    continue;
                }
                if let Some(line) = tun_frames.flush(Instant::now()) {
                    log!("{line}");
                }
                log!("tunnel: iAP2 session T{ended_tun} exited without Up::End - cleaning up");
                if let Some(mut old) = tun.take() {
                    let _ = old.shutdown().await;
                }
                state("tunnel_end");
                hud.end("CarPlay tunnel session exited");
                resyncs = 0;
                dropped_idle = 0;
                if !aa_was_active {
                    set_vbtd_autoconnect_paused(
                        &conn,
                        &adapters,
                        &mut vbtd_autoconnect_paused,
                        false,
                        "Wireless CarPlay tunnel task exited",
                    )
                    .await;
                }
                bt_watch.on_tunnel_end(Instant::now());
            }
            Some(ev) = ev_rx.recv() => {
                match &ev {
                    BringupEvent::Incoming { msg_id, frame } => {
                        for line in bt_frames.frame(Instant::now(), *msg_id, frame.len()) {
                            log!("{line}");
                        }
                        hud.on_frame(frame);
                        np.on_frame(*msg_id, frame);
                    }
                    other => log!("BRINGUP: {other:?}"),
                }
                if matches!(ev, BringupEvent::Identified) {
                    resyncs = 0;
                    if active_bt_mac.is_none() {
                        active_bt_mac = infer_active_mac(&conn).await;
                    }
                    if let Some(m) = active_bt_mac.as_deref() {
                        phone_cache.record(m, aa::SppProto::CarPlay);
                    }
                }
                if matches!(ev, BringupEvent::CarPlayStartSent { .. }) {
                    if let Some(s) = session.as_mut() {
                        s.start_sent.get_or_insert_with(Instant::now);
                    }
                    if active_bt_mac.is_none() {
                        active_bt_mac = infer_active_mac(&conn).await;
                    }
                    if let Some(m) = active_bt_mac.as_deref() {
                        phone_cache.record(m, aa::SppProto::CarPlay);
                    }
                }
                if let Some(s) = event_stage(&ev) {
                    state(s);
                }
            }
            Some(ev) = tev_rx.recv() => {
                match &ev {
                    BringupEvent::Incoming { msg_id, frame } => {
                        for line in tun_frames.frame(Instant::now(), *msg_id, frame.len()) {
                            log!("{line}");
                        }
                        hud.on_frame(frame);
                        np.on_frame(*msg_id, frame);
                    }
                    other => log!("tunnel BRINGUP: {other:?}"),
                }
                if let Some(s) = event_stage(&ev) {
                    state(&format!("tunnel_{s}"));
                }
            }
            Some(g) = end_rx.recv() => {
                if session.as_ref().is_none_or(|s| s.sid != g) {
                    continue; // an older session, already replaced
                }
                let prev = session.take();
                let dropped = prev.as_ref().map_or(0, |s| s.dropped);
                let start_sent = prev.as_ref().is_some_and(|s| s.start_sent.is_some());
                log!("iAP2 session #{g} ended{}", if dropped > 0 { format!(" ({dropped} bytes dropped while gated)") } else { String::new() });
                if tun.is_none() {
                    if start_sent {
                        // CarPlayStartSession succeeded over BT: give the iPhone 15 s to join Wi-Fi
                        // before re-arming ConnectSPP as a fallback if Wi-Fi handover fails.
                        log!("CarPlayStartSession was sent - waiting up to {HANDOVER_WAIT_SECS} s for Wi-Fi tunnel");
                        bt_watch.on_cooldown(Instant::now(), HANDOVER_WAIT_SECS);
                    } else {
                        // Do NOT call DisconnectSPP asynchronously here (which races incoming packets
                        // on ChId:13); connect_spp_clean tears down any stale SerialPort synchronously
                        // right before the next ConnectSPP retry.
                        resyncs = 0;
                        dropped_idle = 0;
                        bt_watch.on_bringup_failed(Instant::now());
                    }
                }
                log!("ready for a new connection");
            }
            Some(end) = aa_end_rx.recv() => {
                if aa_sess.as_ref().is_none_or(|s| s.aid != end.aid) {
                    continue;
                }
                aa_sess = None;
                log!("AA WPP session #{} ended (handover_sent={})", end.aid, end.handover_sent);
                if end.wifi_join_failed {
                    state("aa_wifi_join_failed");
                }
                if end.handover_sent || end.wifi_join_failed {
                    if active_bt_mac.is_none() {
                        active_bt_mac = infer_active_mac(&conn).await;
                    }
                    if let Some(m) = active_bt_mac.as_deref() {
                        phone_cache.record(m, aa::SppProto::AndroidAuto);
                    }
                }
                if !aa_was_active {
                    if end.handover_sent {
                        log!("AA WPP handover sent - waiting up to {HANDOVER_WAIT_SECS} s for Wi-Fi :5288");
                        bt_watch.on_cooldown(Instant::now(), HANDOVER_WAIT_SECS);
                    } else {
                        bt_watch.on_bringup_failed(Instant::now());
                    }
                }
            }
            _ = tokio::time::sleep_until(pending_deadline.unwrap_or_else(tokio::time::Instant::now)), if pending_deadline.is_some() => {
                if let Some((pch, _)) = pending_uipc_ch.take() {
                    let inspected = inspect_new_serial_port(&conn, &known_ports).await;
                    let mut found = None;
                    let mut peer_mac = None;
                    for (path, p, mac) in inspected {
                        if !known_ports.contains(&path) {
                            known_ports.push(path);
                        }
                        if peer_mac.is_none() {
                            peer_mac = mac.clone();
                        }
                        if let Some(p) = p {
                            if let Some(m) = mac {
                                phone_cache.record(&m, p);
                            }
                            if found.is_none() {
                                found = Some(p);
                            }
                        }
                    }
                    let chosen = match found {
                        Some(p) => p,
                        None => {
                            let (p, resolved_mac) = resolve_connected_peer_proto(
                                &conn,
                                peer_mac.as_deref().or(active_bt_mac.as_deref()),
                                &mut phone_cache,
                            )
                            .await;
                            if peer_mac.is_none() {
                                peer_mac = resolved_mac;
                            }
                            p.unwrap_or_else(|| fallback_after_inbound_silence(c.mode))
                        }
                    };
                    let aa_live_now = aa_was_active && aa::aa_active(&c.aa_active_file);
                    if should_ignore_bg_spp(
                        tun.is_some(),
                        aa_live_now,
                        active_bt_mac.as_deref(),
                        Some(chosen),
                        peer_mac.as_deref(),
                    ) {
                        log!(
                            "ignoring deferred background SPP open on ch={pch} (proto={chosen:?}, mac={peer_mac:?}) while wireless projection is active on {active_bt_mac:?}"
                        );
                        if let (Some(inc_mac), Some(pid)) = (peer_mac.as_deref(), vbtd::vbtd_pid()) {
                            if active_bt_mac.as_deref().is_none_or(|act| !mac_eq(act, inc_mac)) {
                                for d in vbtd::discover(&conn, pid).await.into_iter().filter(|o| o.has("DisconnectSPP")) {
                                    let dm = aa::extract_mac(&d.path);
                                    if dm.as_deref().is_some_and(|m| mac_eq(m, inc_mac)) {
                                        for cu in &cleanup_uuids {
                                            disconnect_spp_on(&conn, &d, cu).await;
                                        }
                                    }
                                }
                            }
                        }
                        continue;
                    }
                    if active_bt_mac.is_none() {
                        active_bt_mac = peer_mac;
                    }
                    if should_defer_same_peer_aa_spp(aa_live_now, Some(chosen)) {
                        log!(
                            "Both mode: {PENDING_PROTO_WAIT_MS} ms silence on ch={pch} while Wireless AA is active - verifying for {AA_ACTIVE_VERIFY_WAIT_MS} ms whether :5288 dropped"
                        );
                        aa_same_peer_verify = Some((pch, Instant::now(), Vec::new()));
                        continue;
                    }
                    let _ = chan_tx.send(Some(pch));
                    log!("Both mode: {PENDING_PROTO_WAIT_MS} ms silence on ch={pch} -> starting {chosen:?}");
                    match chosen {
                        aa::SppProto::CarPlay => {
                            sid += 1;
                            session = Some(start(&format!("deferred fallback on channel {pch}"), &cp, sid, false));
                        }
                        aa::SppProto::AndroidAuto => {
                            aa_same_peer_verify = None;
                            aid += 1;
                            state("aa_wpp_start");
                            aa_sess = Some(aa::Session::spawn(
                                aid,
                                pch,
                                c.aa_sock.clone(),
                                c.tx_fifo.clone(),
                                aa_end_tx.clone(),
                            ));
                        }
                    }
                }
            }
            Some(target_addr) = switch_rx.recv() => {
                aa_same_peer_verify = None;
                aa_verify_probed_ms = 0;
                log!("switch: UI requested wireless projection on {target_addr}");
                if let Some(pid) = vbtd::vbtd_pid() {
                    let all_devs: Vec<vbtd::Obj> = vbtd::discover(&conn, pid)
                        .await
                        .into_iter()
                        .filter(|o| o.has("ConnectSPP"))
                        .collect();
                    let mut matched = None;
                    if target_addr == "AUTO" {
                        let prefer_mac = active_bt_mac
                            .clone()
                            .or_else(|| phone_cache.most_recent_mac());
                        let mut first_conn = None;
                        let mut prefer_unconn = None;
                        for d in &all_devs {
                            let attr_addr = if d.has("getAddressAttribute") {
                                vbtd::attr(&conn, d, "getAddressAttribute").await
                            } else {
                                None
                            };
                            let resolved = attr_addr
                                .or_else(|| aa::extract_mac(&d.path))
                                .unwrap_or_default();
                            let is_c = d.has("getConnectedAttribute")
                                && vbtd::attr_bool(&conn, d, "getConnectedAttribute").await
                                    == Some(true);
                            let is_pref = prefer_mac
                                .as_deref()
                                .is_some_and(|pm| !resolved.is_empty() && mac_eq(pm, &resolved));
                            if is_c && is_pref {
                                matched = Some((d.clone(), resolved));
                                break;
                            }
                            if is_c && first_conn.is_none() {
                                first_conn = Some((d.clone(), resolved));
                            } else if !is_c && is_pref && prefer_unconn.is_none() {
                                prefer_unconn = Some((d.clone(), resolved));
                            }
                        }
                        if matched.is_none() {
                            matched = first_conn.or(prefer_unconn).or_else(|| {
                                (all_devs.len() == 1).then(|| {
                                    let d = all_devs[0].clone();
                                    let resolved = aa::extract_mac(&d.path).unwrap_or_default();
                                    (d, resolved)
                                })
                            });
                        }
                    } else {
                        for d in &all_devs {
                            let attr_addr = if d.has("getAddressAttribute") {
                                vbtd::attr(&conn, d, "getAddressAttribute").await
                            } else {
                                None
                            };
                            let path_mac = aa::extract_mac(&d.path);
                            let hit = attr_addr.as_deref().is_some_and(|a| mac_eq(a, &target_addr))
                                || path_mac.as_deref().is_some_and(|m| mac_eq(m, &target_addr));
                            if hit {
                                let resolved_addr = attr_addr.or(path_mac).unwrap_or_else(|| target_addr.clone());
                                matched = Some((d.clone(), resolved_addr));
                                break;
                            }
                        }
                    }
                    if let Some((d, addr)) = matched {
                        bt_watch.cancel_pending();
                        bt_watch.set_preferred(d.path.clone(), Instant::now());
                        pending_uipc_ch = None;
                        if let Some(mut old_tun) = tun.take() {
                            log!("switch: closing active/stale Wi-Fi tunnel before switching to {}", d.path);
                            let _ = old_tun.shutdown().await;
                        }
                        if let Some(mut old) = session.take() {
                            log!("switch: closing BT session #{} before switching to {}", old.sid, d.path);
                            let _ = old.wr.shutdown().await;
                        }
                        if let Some(old_aa) = aa_sess.take() {
                            log!("switch: closing AA WPP session #{} before switching to {}", old_aa.aid, d.path);
                            old_aa.close();
                        }
                        hud.end("switching projection device");
                        np.reset();
                        active_bt_mac = aa::extract_mac(&addr).or_else(|| aa::extract_mac(&d.path));
                        resyncs = 0;
                        dropped_idle = 0;
                        state("ui_switch");

                        if c.mode.has_carplay() {
                            let _ = aa::request_ctrl_disconnect(&c.cp_ctrl_sock, "CarPlay").await;
                        }
                        if c.mode.has_aa() {
                            let _ = aa::request_ctrl_disconnect(&c.aa_ctrl_sock, "Android Auto").await;
                            aa_was_active = false;
                            set_vbtd_aa_projection_state(&conn, &adapters, &mut vbtd_aa_proj_mac, None, false).await;
                        }
                        set_vbtd_autoconnect_paused(
                            &conn,
                            &adapters,
                            &mut vbtd_autoconnect_paused,
                            false,
                            "UI device switch",
                        )
                        .await;
                        for other in &all_devs {
                            if other.path != d.path {
                                for cu in &cleanup_uuids {
                                    disconnect_spp_on(&conn, other, cu).await;
                                }
                            }
                        }

                        let mut is_conn = vbtd::attr_bool(&conn, &d, "getConnectedAttribute").await.unwrap_or(false);
                        let target_prefix = format!("{}/", d.path);
                        let mut inbound_opened = false;
                        if !is_conn {
                            log!("switch: target {} is not BT-connected yet - connecting BT profiles/ACL first", d.path);
                            for other in &all_devs {
                                if other.path != d.path
                                    && other.has("Disconnect")
                                    && vbtd::attr_bool(&conn, other, "getConnectedAttribute").await == Some(true)
                                {
                                    let r = vbtd::call_i32_timeout(&conn, other, "Disconnect", &(), Duration::from_secs(4)).await;
                                    log!("switch: Disconnect({}) -> {r:?}", other.path);
                                }
                            }
                            if d.has("Connect") {
                                let r = vbtd::call_i32_timeout(&conn, &d, "Connect", &(), Duration::from_secs(6)).await;
                                log!("switch: Connect({}) -> {r:?}", d.path);
                            }
                            for _ in 0..20 {
                                if vbtd::attr_bool(&conn, &d, "getConnectedAttribute").await == Some(true) {
                                    is_conn = true;
                                    break;
                                }
                                if serial_ports(&conn)
                                    .await
                                    .iter()
                                    .any(|p| p.starts_with(&target_prefix) && !known_ports.contains(p))
                                {
                                    inbound_opened = true;
                                    break;
                                }
                                tokio::time::sleep(Duration::from_millis(250)).await;
                            }
                            log!("switch: target {} BT wait done (connected={is_conn}, inbound_opened={inbound_opened})", d.path);
                        }

                        if !inbound_opened {
                            inbound_opened = serial_ports(&conn)
                                .await
                                .iter()
                                .any(|p| p.starts_with(&target_prefix) && !known_ports.contains(p));
                        }
                        if inbound_opened {
                            log!("switch: target {} already opened inbound SPP - letting main loop handle it", d.path);
                        } else {
                            let mac = aa::extract_mac(&addr).or_else(|| aa::extract_mac(&d.path));
                            let _ = dial_device_projection(
                                &conn,
                                &c,
                                &d,
                                mac,
                                0,
                                &mut phone_cache,
                                &mut last_outbound,
                                &cleanup_uuids,
                                &mut rec_rx,
                                &chan_tx,
                                &mut known_ports,
                            )
                            .await;
                        }
                    } else {
                        log!("switch: no paired vbtd device matched {target_addr}");
                    }
                } else {
                    log!("switch: vbtd not running");
                }
            }
            _ = hud_tick.tick() => {
                hud.tick();
                bt_guard_ticks = bt_guard_ticks.wrapping_add(1);
                if bt_guard_ticks % 25 == 0 {
                    let (soc, temp_c) = ev::battery_now();
                    precond.poll(hud.next_charger(), soc, temp_c);
                    if let Some(cur_pid) = vbtd::vbtd_pid() {
                        if let Some(restarted) = relisten.due(cur_pid) {
                            if restarted {
                                log!(
                                    "vbtd restarted (pid {:?} -> {cur_pid}) - removing stale txlock and re-registering SPP",
                                    relisten.listening_on
                                );
                                let _ = std::fs::remove_file("/run/iap2bt/txlock");
                            }
                            let fresh_objs = vbtd::discover(&conn, cur_pid).await;
                            let fresh_adapters: Vec<_> =
                                fresh_objs.iter().filter(|o| o.has("ListenSPP")).cloned().collect();
                            let mut wanted = Vec::new();
                            let mut last = String::from("no object with ListenSPP yet");
                            if !fresh_adapters.is_empty() {
                                adapters = fresh_adapters;
                                bt_devs = fresh_objs.iter().filter(|o| is_dev(o)).cloned().collect();
                                for (uuid, name) in &c.listen {
                                    for a in &adapters {
                                        let key = format!("{uuid} {}", a.path);
                                        wanted.push(key.clone());
                                        if relisten.done.contains(&key) {
                                            continue;
                                        }
                                        for attempt in 0..5 {
                                            let r = vbtd::call_i32(
                                                &conn,
                                                a,
                                                "ListenSPP",
                                                &(uuid.as_str(), name.as_str()),
                                            )
                                            .await;
                                            if r == Ok(0) {
                                                log!(
                                                    "vbtd restart: ListenSPP({uuid}, {name}) on {} ok (round {}, attempt {attempt})",
                                                    a.path, relisten.rounds
                                                );
                                                relisten.done.push(key);
                                                break;
                                            }
                                            last = format!("ListenSPP({uuid}, {name}) on {}: {r:?}", a.path);
                                            tokio::time::sleep(Duration::from_millis(200)).await;
                                        }
                                    }
                                }
                            }
                            if relisten.finish(&wanted) {
                                if vbtd_autoconnect_paused {
                                    vbtd_autoconnect_paused = false;
                                    set_vbtd_autoconnect_paused(
                                        &conn,
                                        &adapters,
                                        &mut vbtd_autoconnect_paused,
                                        true,
                                        "re-applied after vbtd restart",
                                    )
                                    .await;
                                }
                                if let Some(mac) = vbtd_aa_proj_mac.take() {
                                    set_vbtd_aa_projection_state(
                                        &conn,
                                        &adapters,
                                        &mut vbtd_aa_proj_mac,
                                        Some(&mac),
                                        true,
                                    )
                                    .await;
                                }
                            } else if relisten.rounds == 1 || relisten.rounds % 12 == 0 {
                                log!(
                                    "vbtd restart: phones cannot reach us yet (round {}, {last}) - trying again in about 5 s",
                                    relisten.rounds
                                );
                            }
                        }
                    }
                    if vbtd_autoconnect_paused && tun.is_none() && aa_sess.is_none() && !aa_was_active {
                        set_vbtd_autoconnect_paused(
                            &conn,
                            &adapters,
                            &mut vbtd_autoconnect_paused,
                            false,
                            "retry, the last try failed",
                        )
                        .await;
                    }
                }
                if bt_guard_ticks % BT_PAUSE_GUARD_TICKS == 0 && (tun.is_some() || aa_was_active) {
                    ensure_vbtd_autoconnect_paused(
                        &conn,
                        &adapters,
                        &mut vbtd_autoconnect_paused,
                        if tun.is_some() {
                            "Wireless CarPlay tunnel active (periodic guard)"
                        } else {
                            "Wireless Android Auto active (periodic guard)"
                        },
                    )
                    .await;
                }
                if c.mode.has_aa() {
                    aa_poll_ticks = aa_poll_ticks.wrapping_add(1);
                    if aa_same_peer_verify.is_none() {
                        aa_verify_probed_ms = 0;
                    }
                    if aa_same_peer_verify.is_some() || aa_poll_ticks % 5 == 0 {
                        let mut active = aa::aa_active(&c.aa_active_file);
                        if active {
                            if let Some((vch, vat, _)) = aa_same_peer_verify.as_ref() {
                                let v_ms = vat.elapsed().as_millis() as u64;
                                if ap_has_no_stations_async(&c.wifi_iface).await {
                                    log!(
                                        "AA RFCOMM ch={vch} opened while 0 Wi-Fi stations remain on {} - tearing down zombie :5288 session immediately",
                                        c.wifi_iface
                                    );
                                    let _ = aa::request_ctrl_disconnect(
                                        &c.aa_ctrl_sock,
                                        "Android Auto (0 Wi-Fi stations on reconnect)",
                                    )
                                    .await;
                                    active = aa::aa_active(&c.aa_active_file);
                                } else if v_ms >= 600 && v_ms.saturating_sub(aa_verify_probed_ms) >= 600 {
                                    aa_verify_probed_ms = v_ms;
                                    if aa::probe_ctrl_session_alive(&c.aa_ctrl_sock).await == Some(false) {
                                        active = aa::aa_active(&c.aa_active_file);
                                    }
                                }
                            } else if aa_was_active && aa_poll_ticks % 5 == 0 {
                                // Fast path (#61): while aawireless.c's zero-ioctl TCP_INFO heartbeat
                                // confirms :5288 received Wi-Fi packets within the last 4 s, do NOT
                                // spawn `wl -i wlan0 assoclist` (eliminating 60 PCIe firmware ioctls/min).
                                let rx_fresh = aa_rx_hb.is_fresh(
                                    aa::read_aa_rx_seq(&c.aa_active_file),
                                    Instant::now(),
                                    Duration::from_secs(4),
                                );
                                if rx_fresh {
                                    aa_sta_seen = true;
                                    aa_no_sta_ticks = 0;
                                    aa_idle_sta_polls = 0;
                                } else {
                                    aa_idle_sta_polls = aa_idle_sta_polls.wrapping_add(1);
                                    // Poll SoftAP assoclist at most once every 3 s while :5288 RX is silent
                                    if aa_idle_sta_polls % 3 == 1 {
                                        if !ap_has_no_stations_async(&c.wifi_iface).await {
                                            aa_sta_seen = true;
                                            aa_no_sta_ticks = 0;
                                        } else if aa_sta_seen {
                                            aa_no_sta_ticks = aa_no_sta_ticks.saturating_add(1);
                                            if aa_no_sta_ticks >= 2 {
                                                log!(
                                                    "Wireless AA :5288 silent >=4s and 0 Wi-Fi stations on {} ({} checks) - tearing down orphaned session",
                                                    c.wifi_iface,
                                                    aa_no_sta_ticks
                                                );
                                                let _ = aa::request_ctrl_disconnect(
                                                    &c.aa_ctrl_sock,
                                                    "Android Auto (Wi-Fi client left AP)",
                                                )
                                                .await;
                                                aa_no_sta_ticks = 0;
                                                aa_sta_seen = false;
                                                aa_rx_hb.reset();
                                                active = aa::aa_active(&c.aa_active_file);
                                            }
                                        }
                                    }
                                }
                            }
                        } else {
                            aa_no_sta_ticks = 0;
                            aa_sta_seen = false;
                            aa_idle_sta_polls = 0;
                            aa_rx_hb.reset();
                        }
                        if active && !aa_was_active {
                            aa_no_sta_ticks = 0;
                            aa_idle_sta_polls = 0;
                            let _ = aa_rx_hb.is_fresh(
                                aa::read_aa_rx_seq(&c.aa_active_file),
                                Instant::now(),
                                Duration::from_secs(4),
                            );
                            aa_sta_seen = true;
                            log!("Android Auto wireless projection active (:5288)");
                            state("aa_projection_active");
                            bt_watch.on_tunnel_start();
                            if active_bt_mac.is_none() {
                                active_bt_mac = infer_active_mac(&conn).await;
                            }
                            let (verified_proto, resolved_mac) = resolve_connected_peer_proto(
                                &conn,
                                active_bt_mac.as_deref(),
                                &mut phone_cache,
                            )
                            .await;
                            if active_bt_mac.is_none() {
                                active_bt_mac = resolved_mac;
                            }
                            if verified_proto != Some(aa::SppProto::CarPlay) {
                                if let Some(m) = active_bt_mac.as_deref() {
                                    phone_cache.record(m, aa::SppProto::AndroidAuto);
                                }
                            }
                            set_vbtd_aa_projection_state(
                                &conn,
                                &adapters,
                                &mut vbtd_aa_proj_mac,
                                active_bt_mac.as_deref(),
                                true,
                            )
                            .await;
                            set_vbtd_autoconnect_paused(
                                &conn,
                                &adapters,
                                &mut vbtd_autoconnect_paused,
                                true,
                                "Wireless Android Auto active",
                            )
                            .await;
                        } else if !active && aa_was_active {
                            log!("Android Auto wireless projection ended");
                            state("aa_projection_ended");
                            hud.end("Android Auto session ended");
                            set_vbtd_aa_projection_state(
                                &conn,
                                &adapters,
                                &mut vbtd_aa_proj_mac,
                                None,
                                false,
                            )
                            .await;
                            if tun.is_none() {
                                set_vbtd_autoconnect_paused(
                                    &conn,
                                    &adapters,
                                    &mut vbtd_autoconnect_paused,
                                    false,
                                    "Wireless Android Auto ended",
                                )
                                .await;
                            }
                            bt_watch.on_tunnel_end(Instant::now());
                        }
                        aa_was_active = active;

                        if !active {
                            if let Some((vch, _, vbuf)) = aa_same_peer_verify.take() {
                                log!(
                                    "Wireless AA :5288 ended during RFCOMM verify window - starting WPP reconnect on ch={vch} (buffered={} frame(s))",
                                    vbuf.len()
                                );
                                bt_watch.cancel_pending();
                                let _ = chan_tx.send(Some(vch));
                                if let Some(old) = aa_sess.take() {
                                    old.close();
                                }
                                if let Some(mut old) = session.take() {
                                    let _ = old.wr.shutdown().await;
                                }
                                aid += 1;
                                state("aa_wpp_start");
                                let s = aa::Session::spawn(
                                    aid,
                                    vch,
                                    c.aa_sock.clone(),
                                    c.tx_fifo.clone(),
                                    aa_end_tx.clone(),
                                );
                                for b in vbuf {
                                    s.send_rx(b);
                                }
                                aa_sess = Some(s);
                            }
                        } else if aa_same_peer_verify
                            .as_ref()
                            .is_some_and(|(_, at, _)| at.elapsed() >= Duration::from_millis(AA_ACTIVE_VERIFY_WAIT_MS))
                        {
                            if let Some((vch, _, _)) = aa_same_peer_verify.take() {
                                log!(
                                    "ignoring duplicate AA RFCOMM open on ch={vch} - Wireless AA :5288 session is still healthy after {AA_ACTIVE_VERIFY_WAIT_MS} ms"
                                );
                            }
                        }
                    }
                }
            }
            Some(pkt) = aa_nav_rx.recv() => {
                hud.on_aa_nav_packet(&pkt);
            }
            _ = tokio::time::sleep_until(sess_deadline.unwrap_or_else(tokio::time::Instant::now)), if sess_deadline.is_some() => {
                if tun.is_none() {
                    if let Some(mut old) = session.take() {
                        log!("iAP2 session #{} stalled ({:.1} s, start_sent={}) without Wi-Fi tunnel - closing to allow retry",
                             old.sid, old.started_at.elapsed().as_secs_f32(), old.start_sent.is_some());
                        state("session_timeout");
                        let _ = old.wr.shutdown().await;
                        if old.start_sent.is_some() {
                            let _ = aa::request_ctrl_disconnect(
                                &c.cp_ctrl_sock,
                                "CarPlay (stalled after CarPlayStartSession)",
                            )
                            .await;
                            let iface = c.wifi_iface.clone();
                            tokio::task::spawn_blocking(move || disassociate_ap_clients(&iface));
                        }
                        resyncs = 0;
                        dropped_idle = 0;
                        bt_watch.on_bringup_failed(Instant::now());
                    }
                }
            }
            // Background D-Bus / receiver polling runs ONLY while completely idle (no BT session and
            // no Wi-Fi tunnel) so D-Bus introspection can never starve incoming iAP2 packets or HUD ticks.
            _ = ports_tick.tick(), if session.is_none() && tun.is_none() && aa_sess.is_none() && !aa_was_active => {
                let inspected = inspect_new_serial_port(&conn, &known_ports).await;
                if !inspected.is_empty() {
                    log!("new SPP connection object(s): {:?}", inspected.iter().map(|(p, _, _)| p).collect::<Vec<_>>());
                    state("spp_connected");
                    let mut chosen = None;
                    for (path, proto, mac) in &inspected {
                        if !known_ports.contains(path) {
                            known_ports.push(path.clone());
                        }
                        if let Some(p) = proto {
                            if let Some(m) = mac {
                                phone_cache.record(m, *p);
                            }
                            if chosen.is_none() {
                                chosen = Some(*p);
                            }
                        }
                    }
                    let chosen = match chosen {
                        Some(p) => p,
                        None => {
                            let hint = inspected.iter().find_map(|(_, _, m)| m.as_deref());
                            let (p, resolved_mac) =
                                resolve_connected_peer_proto(&conn, hint, &mut phone_cache).await;
                            if active_bt_mac.is_none() {
                                active_bt_mac = resolved_mac;
                            }
                            p.unwrap_or_else(|| fallback_after_inbound_silence(c.mode))
                        }
                    };
                    fresh_conn = false;
                    bt_watch.cancel_pending();
                    match chosen {
                        aa::SppProto::CarPlay if c.mode.has_carplay() => {
                            sid += 1;
                            session = Some(start(&format!("new SerialPort {:?}", inspected[0].0), &cp, sid, false));
                        }
                        aa::SppProto::AndroidAuto if c.mode.has_aa() => {
                            if let Some(ch) = *chan_rx.borrow() {
                                aid += 1;
                                state("aa_wpp_start");
                                aa_sess = Some(aa::Session::spawn(
                                    aid,
                                    ch,
                                    c.aa_sock.clone(),
                                    c.tx_fifo.clone(),
                                    aa_end_tx.clone(),
                                ));
                            }
                        }
                        _ => {}
                    }
                } else {
                    known_ports = serial_ports(&conn).await;
                }
            }
            _ = bt_poll.tick(), if bt_armed && bt_idle && bt_due.is_none() => {
                if ultra_backoff_seen && !ultra_backoff_present(&c.shim_identity) {
                    ultra_backoff_seen = false;
                }
                if !bt_poll_slow && listened.elapsed() > Duration::from_secs(120) {
                    bt_poll = tokio::time::interval(Duration::from_millis(1500));
                    bt_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                    bt_poll.tick().await;
                    bt_poll_slow = true;
                }
                bt_polls = bt_polls.wrapping_add(1);
                if adapter_is_discoverable(&conn, &adapters).await {
                    was_discoverable = true;
                    bt_watch.on_pairing_active(Instant::now());
                    continue;
                }
                let just_finished_pairing = std::mem::replace(&mut was_discoverable, false);
                if just_finished_pairing
                    || (bt_devs.is_empty() && bt_polls % 2 == 1)
                    || (!bt_devs.is_empty() && bt_polls % 20 == 0)
                {
                    if let Some(p) = vbtd::vbtd_pid() {
                        let fresh_devs: Vec<_> = vbtd::discover(&conn, p).await.into_iter().filter(|o| is_dev(o)).collect();
                        let changed = fresh_devs.len() != bt_devs.len()
                            || fresh_devs.iter().zip(&bt_devs).any(|(a, b)| a.path != b.path || a.bus != b.bus);
                        if changed || just_finished_pairing {
                            log!("{} device object(s) {:.1} s after ListenSPP{}", fresh_devs.len(),
                                 listened.elapsed().as_secs_f32(),
                                 if just_finished_pairing { " (post-pairing refresh)" } else { "" });
                            refresh_paired_device_protos(&conn, &fresh_devs, &mut phone_cache).await;
                        }
                        bt_devs = fresh_devs;
                    }
                }
                let mut states = Vec::with_capacity(bt_devs.len());
                for d in &bt_devs {
                    states.push((d, device_ready_for_auto_spp(&conn, d).await));
                }
                let now = Instant::now();
                if let Some((fire_at, d)) = bt_watch.observe(now, bt_idle, sid + aid, tun_n, &states) {
                    if bt_watch.redialing(&d.path) {
                        log!("redial: {} is not back on Bluetooth after the CarPlay session - ConnectSPP now, once", d.path);
                        state("redial");
                    } else {
                        let n = fire_at.saturating_duration_since(now).as_secs();
                        log!("phone Bluetooth connected ({}) {:.1} s after ListenSPP - car-side ConnectSPP in {n} s unless it opens SPP first",
                             d.path, listened.elapsed().as_secs_f32());
                        state("phone_bt_connected");
                    }
                }
            }
            _ = tokio::time::sleep_until(bt_due.map(tokio::time::Instant::from_std).unwrap_or_else(tokio::time::Instant::now)), if bt_due.is_some() => {
                if adapter_is_discoverable(&conn, &adapters).await {
                    was_discoverable = true;
                    bt_watch.on_pairing_active(Instant::now());
                    continue;
                }
                if let Some(due) = bt_due {
                    let now = Instant::now().max(due);
                    if let Some(d) = bt_watch.take_due(now, bt_idle) {
                        let is_redial = bt_watch.redialing(&d.path);
                        if !is_redial && device_ready_for_auto_spp(&conn, &d).await != Some(true) {
                            log!("skipping scheduled ConnectSPP on {}: device no longer paired+connected", d.path);
                            bt_watch.attempts.remove(&d.path);
                            continue;
                        }
                        let mac = vbtd::attr(&conn, &d, "getAddressAttribute")
                            .await
                            .and_then(|a| aa::extract_mac(&a))
                            .or_else(|| aa::extract_mac(&d.path));
                        let attempt = bt_watch.attempt_count(&d.path);
                        let outcome = dial_device_projection(
                            &conn,
                            &c,
                            &d,
                            mac,
                            attempt,
                            &mut phone_cache,
                            &mut last_outbound,
                            &cleanup_uuids,
                            &mut rec_rx,
                            &chan_tx,
                            &mut known_ports,
                        )
                        .await;
                        match outcome {
                            DialOutcome::NotReady if bt_watch.redialing(&d.path) => bt_watch.clear_redial(),
                            DialOutcome::NotReady => {
                                bt_watch.defer(now, d);
                            }
                            DialOutcome::Connected(_) | DialOutcome::Failed => {
                                state("connect_after_bt");
                                // the fixed timers stay as the backstop, but none sooner than 15 s from now
                                let min = tokio::time::Instant::now() + Duration::from_secs(15);
                                early = early.into_iter().map(|t| t.max(min)).collect();
                                early.dedup();
                            }
                        }
                    }
                }
            }
            _ = tokio::time::sleep_until(early.first().copied().unwrap_or_else(tokio::time::Instant::now)), if !early.is_empty() => {
                // only while the phone has opened nothing at all: no session, no channel
                if sid == 0 && aid == 0 && chan_rx.borrow().is_none() {
                    if adapter_is_discoverable(&conn, &adapters).await {
                        was_discoverable = true;
                        bt_watch.on_pairing_active(Instant::now());
                        early[0] = tokio::time::Instant::now() + Duration::from_millis(BT_DEFER_MS);
                        continue;
                    }
                    if bt_watch.in_pairing_settle(Instant::now()) {
                        early[0] = tokio::time::Instant::now() + Duration::from_millis(BT_DEFER_MS);
                        continue;
                    }
                    let mut dialed_ok = false;
                    let mut any_attempted = false;
                    if let Some(pid) = vbtd::vbtd_pid() {
                        let devs: Vec<_> = vbtd::discover(&conn, pid)
                            .await
                            .into_iter()
                            .filter(|o| o.has("ConnectSPP"))
                            .collect();
                        for d in &devs {
                            if device_ready_for_auto_spp(&conn, d).await != Some(true) {
                                continue;
                            }
                            let mac = if d.has("getAddressAttribute") {
                                vbtd::attr(&conn, d, "getAddressAttribute")
                                    .await
                                    .and_then(|a| aa::extract_mac(&a))
                            } else {
                                None
                            }
                            .or_else(|| aa::extract_mac(&d.path));
                            let outcome = dial_device_projection(
                                &conn,
                                &c,
                                d,
                                mac,
                                0,
                                &mut phone_cache,
                                &mut last_outbound,
                                &cleanup_uuids,
                                &mut rec_rx,
                                &chan_tx,
                                &mut known_ports,
                            )
                            .await;
                            if outcome != DialOutcome::NotReady {
                                any_attempted = true;
                            }
                            if matches!(outcome, DialOutcome::Connected(_)) {
                                dialed_ok = true;
                                break;
                            }
                        }
                    }
                    if dialed_ok {
                        early.remove(0);
                        log!("no SPP connection from the phone {} s after ListenSPP - dialed from the car",
                             listened.elapsed().as_secs());
                        state("connect_early");
                    } else if listened.elapsed() < Duration::from_secs(EARLY_MAX_WINDOW_SECS) {
                        let retry_ms = if any_attempted { 3000 } else { BT_DEFER_MS };
                        early[0] = tokio::time::Instant::now() + Duration::from_millis(retry_ms);
                    } else {
                        early.remove(0);
                        log!("connect_early window ({EARLY_MAX_WINDOW_SECS} s) expired without active BT peer - handing off to bt_watch/connect_tick");
                    }
                } else {
                    early.clear();
                }
            }
            _ = connect_tick.tick(), if session.is_none() && tun.is_none() && aa_sess.is_none() && !aa_was_active && c.connect_out => {
                if adapter_is_discoverable(&conn, &adapters).await {
                    was_discoverable = true;
                    bt_watch.on_pairing_active(Instant::now());
                } else if !bt_watch.in_pairing_settle(Instant::now()) {
                    if let Some(pid) = vbtd::vbtd_pid() {
                        let devs: Vec<_> = vbtd::discover(&conn, pid)
                            .await
                            .into_iter()
                            .filter(|o| o.has("ConnectSPP"))
                            .collect();
                        for d in &devs {
                            if device_ready_for_auto_spp(&conn, d).await != Some(true) {
                                continue;
                            }
                            let mac = if d.has("getAddressAttribute") {
                                vbtd::attr(&conn, d, "getAddressAttribute")
                                    .await
                                    .and_then(|a| aa::extract_mac(&a))
                            } else {
                                None
                            }
                            .or_else(|| aa::extract_mac(&d.path));
                            let outcome = dial_device_projection(
                                &conn,
                                &c,
                                d,
                                mac,
                                0,
                                &mut phone_cache,
                                &mut last_outbound,
                                &cleanup_uuids,
                                &mut rec_rx,
                                &chan_tx,
                                &mut known_ports,
                            )
                            .await;
                            if matches!(outcome, DialOutcome::Connected(_)) {
                                break;
                            }
                        }
                    }
                }
            }
            _ = receiver_tick.tick(), if c.mode.has_carplay() && !have_receiver && session.is_none() && tun.is_none() => {
                have_receiver = fill_receiver(&mut cp, &c.airplay_ports, &c.wifi_iface, &c.shim_identity, &mut last_rx_err).await;
            }
        }
    }
}

const MAX_RESYNCS: u32 = 5;
const DETECT_MARKER: [u8; 6] = [0xFF, 0x55, 0x02, 0x00, 0xEE, 0x10];
const DEFAULT_BT_RECONNECT_DELAY_SECS: u64 = 1;
const TUNNEL_END_COOLDOWN_SECS: u64 = 3;
const HANDOVER_WAIT_SECS: u64 = 15;
const BT_BRINGUP_TIMEOUT_SECS: u64 = 45;
const BT_POST_START_TIMEOUT_SECS: u64 = 20;
const BT_RETRY_MAX: u8 = 4;
const BT_RETRY_INTERVAL_SECS: u64 = 5;
const BT_DEFER_MS: u64 = 500;
/// How often (in 200 ms ticks) an active session checks that `BluetoothHMI` has not switched vbtd's
/// auto-connect back on. Until it is paused again vbtd may page absent phones, and each page takes
/// the shared Wi-Fi/Bluetooth radio away from the audio (#34), so the gap is kept to about 1 s.
const BT_PAUSE_GUARD_TICKS: u8 = 5;
const BT_PREFERRED_SECS: u64 = 30;
const PENDING_PROTO_WAIT_MS: u64 = 400;
const EARLY_MAX_WINDOW_SECS: u64 = 45;
/// Hold-off window for car-side outbound `ConnectSPP` after `BluetoothHMI`'s `"Add new"` pairing
/// dialog was active (`Discoverable == true -> false`, `UiFlowGap.qml:992`), so `vbtd` and
/// `BluetoothHMI` finish post-bonding HFP/A2DP/PBAP setup and modal contact-sync popups cleanly
/// while still accepting phone-initiated inbound iAP2/WPP immediately (#98).
const PAIRING_SETTLE_SECS: u64 = 12;

/// Tracks Bluetooth device connection transitions so the bridge issues bounded car-side
/// `ConnectSPP` attempts (up to `BT_RETRY_MAX` per BT connection episode, spaced by
/// `BT_RETRY_INTERVAL_SECS`) whenever no SPP session or Wi-Fi CarPlay tunnel is active.
/// Keeps working after the first session for walk-away / quick-stop / crash-recovery reconnects.
struct BtReconnectWatch {
    configured_delay: Option<u64>,
    cooldown_until: Option<Instant>,
    pairing_settle_until: Option<Instant>,
    attempts: HashMap<String, (u8, Instant)>,
    pending: Option<(Instant, vbtd::Obj)>,
    preferred_path: Option<(String, Instant)>,
    /// MAC of the phone whose CarPlay session just ended: dial it once after the cooldown.
    redial_mac: Option<String>,
    /// The device being redialed, until it connects or a new session starts.
    redial_path: Option<String>,
    /// The only device last seen connected over Bluetooth. The bridge's session MAC can be an
    /// earlier phone's, so a redial needs both to agree.
    last_seen: Option<String>,
}

impl BtReconnectWatch {
    fn new(configured_delay: Option<u64>) -> Self {
        Self {
            configured_delay,
            cooldown_until: None,
            pairing_settle_until: None,
            attempts: HashMap::new(),
            pending: None,
            preferred_path: None,
            redial_mac: None,
            redial_path: None,
            last_seen: None,
        }
    }

    fn is_enabled(&self, sid: u64, tun_n: u64) -> bool {
        self.configured_delay.is_some() || tun_n > 0 || sid > 0
    }

    fn delay_secs(&self) -> u64 {
        self.configured_delay.unwrap_or(DEFAULT_BT_RECONNECT_DELAY_SECS)
    }

    fn pending_at(&self) -> Option<Instant> {
        self.pending.as_ref().map(|(at, _)| *at)
    }

    fn cancel_pending(&mut self) {
        self.pending = None;
    }

    fn on_pairing_active(&mut self, now: Instant) {
        self.pending = None;
        let until = now + Duration::from_secs(PAIRING_SETTLE_SECS);
        if self.pairing_settle_until.is_none_or(|cur| cur < until) {
            self.pairing_settle_until = Some(until);
        }
    }

    fn in_pairing_settle(&self, now: Instant) -> bool {
        self.pairing_settle_until.is_some_and(|until| now < until)
    }

    /// After a CarPlay session vbtd waits 5 s before it reconnects the phone's Bluetooth, and the
    /// bridge dials only after that. Dial the same phone ourselves, once per session end: if it is
    /// gone, vbtd's own reconnect goes on as before. Opt-out: no_redial. Call after on_tunnel_end.
    fn arm_redial(&mut self, mac: Option<String>) {
        self.redial_mac = mac;
        self.redial_path = None;
    }

    fn redialing(&self, path: &str) -> bool {
        self.redial_path.as_deref() == Some(path)
    }

    fn clear_redial(&mut self) {
        self.redial_mac = None;
        self.redial_path = None;
    }

    fn set_preferred(&mut self, path: String, now: Instant) {
        self.clear_redial();
        self.pending = None;
        self.cooldown_until = None;
        self.pairing_settle_until = None;
        self.attempts.clear();
        self.preferred_path = Some((path, now + Duration::from_secs(BT_PREFERRED_SECS)));
    }

    fn on_tunnel_start(&mut self) {
        self.clear_redial();
        self.pending = None;
        self.cooldown_until = None;
        self.pairing_settle_until = None;
        self.attempts.clear();
        self.preferred_path = None;
    }

    fn on_tunnel_end(&mut self, now: Instant) {
        self.on_cooldown(now, TUNNEL_END_COOLDOWN_SECS);
    }

    fn on_cooldown(&mut self, now: Instant, secs: u64) {
        self.pending = None;
        self.attempts.clear();
        self.cooldown_until = Some(now + Duration::from_secs(secs));
    }

    /// When CarPlay Ultra steps down to Classic (`cpaac.ultra.backoff` newly written after rapid
    /// pre-`startSession` teardowns, #75), clear per-device `attempts` so the Classic fallback
    /// session is always dialed immediately even if prior Ultra attempts reached `BT_RETRY_MAX`.
    fn on_protocol_stepdown(&mut self, now: Instant) {
        self.on_cooldown(now, 2);
    }

    /// Shorten an active `HANDOVER_WAIT_SECS` cooldown when RTSP `SETUP` already failed after the
    /// BT SPP channel closed, without resetting `attempts`.
    fn shorten_cooldown(&mut self, now: Instant, max_secs: u64) {
        let cap = now + Duration::from_secs(max_secs);
        if self.cooldown_until.is_some_and(|until| until > cap) {
            self.cooldown_until = Some(cap);
        }
    }

    /// Called when an SPP bring-up fails or stalls before `CarPlayStartSession`.
    /// Preserves the per-device `attempts` count (capping total retries at `BT_RETRY_MAX` so a
    /// non-CarPlay BT phone never loops forever) while allowing the next retry right after the
    /// 5 s cooldown.
    fn on_bringup_failed(&mut self, now: Instant) {
        self.pending = None;
        let retry_at = now + Duration::from_secs(TUNNEL_END_COOLDOWN_SECS);
        for (_, next_at) in self.attempts.values_mut() {
            if *next_at > retry_at {
                *next_at = retry_at;
            }
        }
        self.cooldown_until = Some(retry_at);
    }

    fn observe(
        &mut self,
        now: Instant,
        idle: bool,
        sid: u64,
        tun_n: u64,
        states: &[(&vbtd::Obj, Option<bool>)],
    ) -> Option<(Instant, vbtd::Obj)> {
        if !idle || !self.is_enabled(sid, tun_n) {
            self.pending = None;
            return None;
        }
        let mut connected = states.iter().filter(|(_, c)| *c == Some(true));
        if let Some((dev, _)) = connected.next() {
            self.last_seen = connected.next().is_none().then(|| dev.path.clone());
        }
        if self.pending.is_some() {
            return None;
        }
        if self.pairing_settle_until.is_some_and(|until| now < until) {
            for (dev, connected) in states {
                if !matches!(connected, Some(true)) {
                    self.attempts.remove(&dev.path);
                }
            }
            return None;
        }
        self.pairing_settle_until = None;
        if self.cooldown_until.is_some_and(|until| now < until) {
            for (dev, connected) in states {
                if !matches!(connected, Some(true)) {
                    self.attempts.remove(&dev.path);
                }
            }
            return None;
        }
        self.cooldown_until = None;

        if states.iter().any(|(_, connected)| *connected == Some(true)) {
            // A phone is back by itself or answered the redial: the normal path takes over.
            self.clear_redial();
        } else if let Some(mac) = self.redial_mac.take() {
            let target = states.iter().find(|(d, connected)| {
                *connected == Some(false)
                    && self.last_seen.as_deref() == Some(d.path.as_str())
                    && aa::extract_mac(&d.path).is_some_and(|m| mac_eq(&m, &mac))
            });
            if let Some((dev, _)) = target {
                self.redial_path = Some(dev.path.clone());
                self.pending = Some((now, (*dev).clone()));
                return self.pending.clone();
            }
        }

        if self.preferred_path.as_ref().is_some_and(|(_, until)| now >= *until) {
            self.preferred_path = None;
        }
        let pref = self.preferred_path.as_ref().map(|(p, _)| p.as_str());

        let delay = self.delay_secs();
        let mut scheduled = None;
        for (dev, connected) in states {
            match connected {
                Some(true) => {
                    if let Some(p) = pref {
                        if dev.path != p {
                            continue;
                        }
                    }
                    if scheduled.is_none() {
                        match self.attempts.get(&dev.path) {
                            None => {
                                let fire_at = now + Duration::from_secs(delay);
                                self.pending = Some((fire_at, (*dev).clone()));
                                scheduled = Some((fire_at, (*dev).clone()));
                            }
                            Some(&(count, next_at)) if count < BT_RETRY_MAX && now >= next_at => {
                                self.pending = Some((now, (*dev).clone()));
                                scheduled = Some((now, (*dev).clone()));
                            }
                            _ => {}
                        }
                    }
                }
                Some(false) | None => {
                    // Keep the redial's attempt: its retry interval stops a second dial while the
                    // phone is still opening the channel.
                    let waiting = self.attempts.get(&dev.path).is_some_and(|(_, next_at)| now < *next_at);
                    if !(waiting && self.redialing(&dev.path)) {
                        self.attempts.remove(&dev.path);
                    }
                }
            }
        }
        scheduled
    }

    fn take_due(&mut self, now: Instant, idle: bool) -> Option<vbtd::Obj> {
        if !idle {
            self.pending = None;
            return None;
        }
        let (fire_at, _) = self.pending.as_ref()?;
        if now < *fire_at {
            return None;
        }
        let (_, dev) = self.pending.take()?;
        let next_at = now + Duration::from_secs(BT_RETRY_INTERVAL_SECS);
        let entry = self.attempts.entry(dev.path.clone()).or_insert((0, next_at));
        entry.0 = entry.0.saturating_add(1);
        entry.1 = next_at;
        Some(dev)
    }

    fn attempt_count(&self, path: &str) -> u8 {
        self.attempts.get(path).map_or(0, |(c, _)| *c)
    }

    /// Re-queue a ConnectSPP that was deferred because Wi-Fi AP / link-local was not ready yet,
    /// without consuming a retry attempt.
    fn defer(&mut self, now: Instant, dev: vbtd::Obj) {
        if let Some(entry) = self.attempts.get_mut(&dev.path) {
            if entry.0 <= 1 {
                self.attempts.remove(&dev.path);
            } else {
                entry.0 -= 1;
            }
        }
        self.pending = Some((now + Duration::from_millis(BT_DEFER_MS), dev));
    }
}

/// One iAP2 session over the SPP channel: input end of LIVI's link, and whether its input is still
/// gated (dropped) until the phone's detect marker shows up.
struct Sess {
    sid: u64,
    ch: Option<u8>,
    wr: WriteHalf<DuplexStream>,
    gated: bool,
    dropped: usize,
    /// when CarPlayStartSession (the Wi-Fi details) went to the phone
    start_sent: Option<Instant>,
    started_at: Instant,
}

/// When a Bluetooth session that has not turned into a Wi-Fi session is given up. The phone gets the
/// full time to join the Wi-Fi from the moment it was told about it: CarPlayStartSession may go out
/// late (it waits up to 30 s for the AP), and counted from the start of the session the limit had then
/// passed already, so the phone was thrown off the Wi-Fi while it was joining.
fn session_deadline(started_at: Instant, start_sent: Option<Instant>) -> Instant {
    match start_sent {
        Some(at) => at + Duration::from_secs(BT_POST_START_TIMEOUT_SECS),
        None => started_at + Duration::from_secs(BT_BRINGUP_TIMEOUT_SECS),
    }
}

/// Registering our SPP services again after vbtd restarted. Its D-Bus objects appear seconds after the
/// process, so one try is not enough: until every service listens, the guard tick tries again.
struct VbtdRelisten {
    listening_on: Option<u32>,
    trying: Option<u32>,
    done: Vec<String>,
    rounds: u32,
}

impl VbtdRelisten {
    fn new(pid: Option<u32>) -> Self {
        Self { listening_on: pid, trying: None, done: Vec::new(), rounds: 0 }
    }

    /// The running vbtd is `pid`: Some(true) = just restarted, Some(false) = try again, None = all well.
    fn due(&mut self, pid: u32) -> Option<bool> {
        if self.listening_on == Some(pid) {
            return None;
        }
        let new = self.trying != Some(pid);
        if new {
            self.trying = Some(pid);
            self.done.clear();
            self.rounds = 0;
        }
        self.rounds += 1;
        Some(new)
    }

    /// `wanted` services (one key per UUID and adapter, none = no adapter yet): true when all listen.
    fn finish(&mut self, wanted: &[String]) -> bool {
        let all = !wanted.is_empty() && wanted.iter().all(|w| self.done.contains(w));
        if all {
            self.listening_on = self.trying.take();
        }
        all
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    LazyLock::force(&START);
    let args: Vec<String> = std::env::args().collect();
    let mode = args.get(1).map(String::as_str).unwrap_or("run");
    if mode == "adapter-check" {
        // Read-only USB diagnostic. Never register listeners or dump device attributes.
        let Some(pid) = args.get(2).and_then(|s| s.parse::<u32>().ok()) else {
            std::process::exit(2);
        };
        let check = async {
            let addr = vbtd::session_address("/tmp/session_appmgr.env")?;
            let conn = vbtd::connect(&addr).await.ok()?;
            let objs = vbtd::discover(&conn, pid).await;
            let has = |method| objs.iter().any(|o| o.has(method));
            println!("ListenSPP={} ConnectSPP={} SendData={}",
                     has("ListenSPP"), has("ConnectSPP"), has("SendData"));
            has("ListenSPP").then_some(())
        };
        if !matches!(tokio::time::timeout(Duration::from_secs(12), check).await, Ok(Some(()))) {
            std::process::exit(1);
        }
        return;
    }
    if mode == "fsync" {
        let mut rc = 0;
        for p in &args[2..] {
            if p.is_empty() {
                continue;
            }
            let opened = std::fs::OpenOptions::new()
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
        return;
    }
    if mode == "patch-vbtd" {
        std::process::exit(vbtd_patch::cli(&args[2.min(args.len())..]));
    }
    if mode == "wlcmd" {
        let iface = args.get(2).map(String::as_str).unwrap_or("wlan0");
        let cmd = args[3.min(args.len())..].join(" ");
        match wlcmd::run(iface, &cmd) {
            Ok((rc, reply)) => println!("wlcmd {iface} '{cmd}' -> rc={rc} reply='{reply}'"),
            Err(e) => {
                println!("wlcmd {iface} '{cmd}' -> FAILED: {e}");
                std::process::exit(1);
            }
        }
        return;
    }
    if mode == "sniff" {
        let iface = args.get(2).map(String::as_str).unwrap_or("wlan0");
        let out = args.get(3).map(String::as_str).unwrap_or("/rw_data/om/iap2-udp.pcap");
        let secs = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(900);
        match sniff::run(iface, out, secs) {
            Ok((n, b)) => println!("sniff {iface}: {n} UDP datagrams, {b} bytes -> {out}"),
            Err(e) => {
                println!("sniff {iface}: FAILED: {e}");
                std::process::exit(1);
            }
        }
        return;
    }
    let path = args.get(2).map(String::as_str).unwrap_or("/rw_data/om/b/iap2bt.conf");
    log!("iap2bt {} mode={mode} conf={path} pid={} uid={} smack={:?}", env!("CARGO_PKG_VERSION"),
         std::process::id(), unsafe { libc::getuid() },
         std::fs::read_to_string("/proc/self/attr/current").ok().map(|s| s.trim().to_string()));
    let c = match conf::Conf::load(path) {
        Ok(c) => c,
        Err(e) => {
            log!("FATAL: config: {e}");
            std::process::exit(2);
        }
    };
    log!("config: {c:?}");
    let _ = CONF.set(c.clone());

    match mode {
        "run" => run(c).await,
        "mfi-test" => drop(open_mfi(&c)),
        "hud-demo" => {
            let mut hud = hud::Hud::new_for_car(&c.hud_tty, &c.hud_profile, c.detected_name.as_deref().unwrap_or(""));
            hud.units = hud::Units::parse(&c.hud_units);
            hud.own = c.hud_own.clone();
            for (ms, frame) in hud::demo_route() {
                tokio::time::sleep(Duration::from_millis(ms)).await;
                hud.on_frame(&frame);
                hud.tick();
            }
            tokio::time::sleep(Duration::from_secs(2)).await; // let the writer finish
            log!("hud-demo done");
        }
        "dhcpd" => {
            // the interface's own address: `ip -4 -o addr show dev <if>` -> "... inet 10.42.0.1/24 ..."
            let out = std::process::Command::new(tool("ip"))
                .args(["-4", "-o", "addr", "show", "dev", &c.wifi_iface])
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
                .unwrap_or_default();
            let cidr = out.split_whitespace().skip_while(|t| *t != "inet").nth(1).unwrap_or("");
            let parsed = cidr.split_once('/').and_then(|(a, p)| Some((a.parse().ok()?, p.parse().ok()?)));
            let Some((addr, prefix)) = parsed else {
                log!("FATAL: dhcpd: no IPv4 address on {}", c.wifi_iface);
                std::process::exit(2);
            };
            if let Err(e) = dhcpd::serve(&c.wifi_iface, addr, prefix) {
                log!("FATAL: dhcpd: {e}");
                std::process::exit(2);
            }
        }
        "info-test" => match receiver::fetch(&c.airplay_ports).await {
            Ok(i) => log!("receiver /info: {i:?}"),
            Err(e) => log!("receiver /info FAILED: {e}"),
        },
        "dbus-test" => {
            let Some(conn) = bus(&c).await else { return };
            let pid = vbtd::vbtd_pid();
            log!("vbtd pid {pid:?}");
            if let Some(p) = pid {
                dump_objects(&conn, &vbtd::discover(&conn, p).await).await;
            }
        }
        other => {
            log!("unknown mode {other}");
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phone_gets_the_full_join_time_after_the_wifi_details() {
        let t = Instant::now();
        let s = Duration::from_secs;
        assert_eq!(session_deadline(t, None), t + s(BT_BRINGUP_TIMEOUT_SECS));
        // sent 28 s into the session (the AP was slow): 20 s from then, not "8 s ago"
        assert_eq!(session_deadline(t, Some(t + s(28))), t + s(28 + BT_POST_START_TIMEOUT_SECS));
    }

    #[test]
    fn vbtd_relisten_goes_on_until_every_service_listens() {
        let (a, b) = ("uuid-a /lge1".to_string(), "uuid-b /lge1".to_string());
        let mut r = VbtdRelisten::new(Some(100));
        assert_eq!(r.due(100), None);
        assert_eq!(r.due(200), Some(true));
        assert!(!r.finish(&[]), "no D-Bus objects yet");
        assert_eq!(r.due(200), Some(false));
        r.done.push(a.clone());
        assert!(!r.finish(&[a.clone(), b.clone()]), "one service refused");
        assert_eq!(r.due(200), Some(false));
        assert!(r.done.contains(&a), "what listens is not registered twice");
        r.done.push(b.clone());
        assert!(r.finish(&[a.clone(), b.clone()]));
        assert_eq!(r.due(200), None);
        // it restarts again, also in the middle of the tries: everything from the start
        assert_eq!(r.due(300), Some(true));
        r.done.push(a.clone());
        assert_eq!(r.due(400), Some(true));
        assert!(r.done.is_empty() && !r.finish(&[a, b]));
    }

    fn dev(path: &str) -> vbtd::Obj {
        vbtd::Obj {
            bus: "com.lge.car.vbt".to_string(),
            path: path.to_string(),
            iface: "com.lge.car.vbt.Device".to_string(),
            methods: vec!["ConnectSPP".to_string(), "getConnectedAttribute".to_string()],
        }
    }

    #[test]
    fn packet_head_hides_message_contents() {
        let mut p = vec![0xFF, 0x5A, 0, 40, 0x40, 1, 1, 1, 0, 0x40, 0x40, 0, 30, 0x57, 0x03];
        p.extend_from_slice(b"MadeUpPassword");
        assert_eq!(packet_head(&p), "ff5a002840010101004040001e5703..");
        assert_eq!(packet_head(b"MadeUpPassword"), "");
    }

    #[test]
    fn shim_public_key_reads_64_hex() {
        let p = std::env::temp_dir().join(format!("iap2bt-pk-{}", std::process::id()));
        std::fs::write(&p, "pk=000102030405060708090A0B0C0D0E0F101112131415161718191a1b1c1d1e1f\npi=x\n").unwrap();
        let path = p.to_str().unwrap();
        assert_eq!(super::shim_public_key(path).as_deref(), Some("000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f"));
        std::fs::write(&p, "pk=0102\n").unwrap();
        assert_eq!(super::shim_public_key(path), None);
        let _ = std::fs::remove_file(&p);
        assert_eq!(super::shim_public_key(path), None);
    }

    #[test]
    fn bt_reconnect_cold_boot_fires_once_without_spam() {
        let mut watch = BtReconnectWatch::new(Some(3));
        let phone = dev("/dev/iphone1");
        let t0 = Instant::now();

        // Phone initially disconnected
        assert!(watch.observe(t0, true, 0, 0, &[(&phone, Some(false))]).is_none());
        assert!(watch.pending_at().is_none());

        // Phone connects BT -> schedules ConnectSPP in 3 s
        let (fire_at, target) = watch
            .observe(t0 + Duration::from_secs(1), true, 0, 0, &[(&phone, Some(true))])
            .expect("should schedule ConnectSPP on initial BT connect");
        assert_eq!(target.path, phone.path);
        assert_eq!(fire_at, t0 + Duration::from_secs(4));

        // Not due before 3 s elapses; polling again while pending does not reschedule
        assert!(watch.take_due(t0 + Duration::from_secs(3), true).is_none());
        assert!(watch.observe(t0 + Duration::from_secs(2), true, 0, 0, &[(&phone, Some(true))]).is_none());

        // Fires once at t = 4 s
        let fired = watch.take_due(t0 + Duration::from_secs(4), true).expect("should fire at deadline");
        assert_eq!(fired.path, phone.path);
        assert!(watch.pending_at().is_none());

        // Phone stays BT-connected without starting CarPlay -> must NOT spam ConnectSPP before retry interval
        for dt in 5..9 {
            assert!(watch.observe(t0 + Duration::from_secs(dt), true, 0, 0, &[(&phone, Some(true))]).is_none());
            assert!(watch.pending_at().is_none());
        }
    }

    #[test]
    fn redial_dials_the_session_phone_once_after_the_cooldown() {
        let phone = dev("/dev_02_00_00_00_00_0A");
        let other = dev("/dev_02_00_00_00_00_0B");
        let s = Duration::from_secs;
        let t0 = Instant::now();
        let ended = |mac: Option<&str>| {
            let mut w = BtReconnectWatch::new(Some(1));
            w.observe(t0 - s(60), true, 0, 0, &[(&other, Some(false)), (&phone, Some(true))]);
            w.on_tunnel_start();
            w.on_tunnel_end(t0);
            w.arm_redial(mac.map(str::to_string));
            w
        };
        let gone = [(&other, Some(false)), (&phone, Some(false))];
        let back = [(&other, Some(false)), (&phone, Some(true))];

        let mut w = ended(Some("02:00:00:00:00:0A"));
        assert!(w.observe(t0 + s(2), true, 1, 1, &gone).is_none(), "not during the cooldown");
        let (at, d) = w.observe(t0 + s(3), true, 1, 1, &gone).expect("redial after the cooldown");
        assert_eq!((at, d.path.as_str()), (t0 + s(3), phone.path.as_str()));
        assert!(w.redialing(&phone.path));
        assert!(w.take_due(t0 + s(3), true).is_some());
        for n in 4..60 {
            assert!(w.observe(t0 + s(n), true, 1, 1, &gone).is_none(), "only once per session end");
        }
        // Back much later: the usual delay and all retries.
        assert_eq!(w.observe(t0 + s(300), true, 1, 1, &back).unwrap().0, t0 + s(301));

        // It answers: no second dial while the channel opens, then the usual retries.
        let mut w = ended(Some("02:00:00:00:00:0A"));
        w.observe(t0 + s(3), true, 1, 1, &gone).unwrap();
        w.take_due(t0 + s(3), true).unwrap();
        assert!(w.observe(t0 + s(4), true, 1, 1, &gone).is_none());
        assert!(w.observe(t0 + s(5), true, 1, 1, &back).is_none());
        assert!(!w.redialing(&phone.path));
        assert!(w.observe(t0 + s(8), true, 1, 1, &back).is_some());

        // Already back, unknown phone, not readable (or not paired any more), new session: no redial.
        let mut w = ended(Some("02:00:00:00:00:0A"));
        assert_eq!(w.observe(t0 + s(3), true, 1, 1, &back).unwrap().0, t0 + s(4), "the normal 1 s delay");
        assert!(!w.redialing(&phone.path));
        assert!(ended(None).observe(t0 + s(3), true, 1, 1, &gone).is_none());
        assert!(ended(Some("02:00:00:00:00:0B")).observe(t0 + s(3), true, 1, 1, &gone).is_none(), "an earlier phone's MAC");
        assert!(ended(Some("02:00:00:00:00:0C")).observe(t0 + s(3), true, 1, 1, &gone).is_none());
        assert!(ended(Some("02:00:00:00:00:0A")).observe(t0 + s(3), true, 1, 1, &[(&phone, None)]).is_none());
        let mut w = ended(Some("02:00:00:00:00:0A"));
        w.on_tunnel_start();
        assert!(w.observe(t0 + s(3), true, 2, 2, &gone).is_none());
    }

    #[test]
    fn bt_reconnect_walk_away_and_return_fires_again() {
        let mut watch = BtReconnectWatch::new(None);
        let phone = dev("/dev/iphone1");
        let t0 = Instant::now();

        // Manual `on` mode (`connect_after_bt = None`) stays opt-in before any session occurs
        assert!(!watch.is_enabled(0, 0));
        assert!(watch.observe(t0, true, 0, 0, &[(&phone, Some(true))]).is_none());

        // First wireless CarPlay session starts (`sid = 1`, `tun_n = 1`) -> clears seen_connected
        watch.on_tunnel_start();
        assert!(watch.is_enabled(1, 1));
        assert!(watch.observe(t0 + Duration::from_secs(10), false, 1, 1, &[(&phone, Some(true))]).is_none());

        // User walks away -> tunnel ends at t = 100 s (5 s cooldown) and BT drops out of range
        let t_end = t0 + Duration::from_secs(100);
        watch.on_tunnel_end(t_end);
        assert!(watch.observe(t_end + Duration::from_secs(6), true, 1, 1, &[(&phone, Some(false))]).is_none());

        // User walks back at t = 300 s -> BT reconnects -> default 3 s delay fires ConnectSPP!
        let t_back = t0 + Duration::from_secs(300);
        let (fire_at, target) = watch
            .observe(t_back, true, 1, 1, &[(&phone, Some(true))])
            .expect("should schedule ConnectSPP on walk-back BT reconnect");
        assert_eq!(target.path, phone.path);
        assert_eq!(fire_at, t_back + Duration::from_secs(DEFAULT_BT_RECONNECT_DELAY_SECS));

        let fired = watch.take_due(fire_at, true).expect("should fire ConnectSPP");
        assert_eq!(fired.path, phone.path);

        // Phone stays BT-connected while ignoring SPP -> no spam
        assert!(watch.observe(fire_at + Duration::from_secs(2), true, 1, 1, &[(&phone, Some(true))]).is_none());

        // Phone briefly drops (attr None or false) and reconnects -> re-arms once
        assert!(watch.observe(fire_at + Duration::from_secs(10), true, 1, 1, &[(&phone, None)]).is_none());
        let (fire2, _) = watch
            .observe(fire_at + Duration::from_secs(12), true, 1, 1, &[(&phone, Some(true))])
            .expect("should re-arm after attribute None");
        assert!(watch.take_due(fire2, true).is_some());
    }

    #[test]
    fn bt_reconnect_tunnel_ends_with_bt_already_connected_respects_cooldown_and_fires_once() {
        let mut watch = BtReconnectWatch::new(Some(3));
        let phone = dev("/dev/iphone1");
        let t0 = Instant::now();

        // Boot connect saw phone before CarPlay started
        assert!(watch.observe(t0, true, 0, 0, &[(&phone, Some(true))]).is_some());
        assert!(watch.take_due(t0 + Duration::from_secs(3), true).is_some());

        // CarPlay tunnel starts -> clears seen_connected
        watch.on_tunnel_start();
        let t_end = t0 + Duration::from_secs(60);
        watch.on_tunnel_end(t_end);

        // BT is already connected when tunnel ends -> held off during 3 s cooldown
        assert!(watch.observe(t_end, true, 1, 1, &[(&phone, Some(true))]).is_none());
        assert!(watch.observe(t_end + Duration::from_secs(2), true, 1, 1, &[(&phone, Some(true))]).is_none());
        assert!(watch.pending_at().is_none());

        // After cooldown expires -> schedules once (fire_at = t_end + 3 + 3)
        let t_after_cd = t_end + Duration::from_secs(TUNNEL_END_COOLDOWN_SECS);
        let (fire_at, _) = watch
            .observe(t_after_cd, true, 1, 1, &[(&phone, Some(true))])
            .expect("should schedule once cooldown expires");
        assert_eq!(fire_at, t_after_cd + Duration::from_secs(3));
        assert!(watch.take_due(fire_at, true).is_some());

        // Remains connected afterwards -> does not spam before retry interval
        assert!(watch.observe(fire_at + Duration::from_secs(4), true, 1, 1, &[(&phone, Some(true))]).is_none());
    }

    #[test]
    fn bt_reconnect_session_start_cancels_pending_connect() {
        let mut watch = BtReconnectWatch::new(Some(3));
        let phone = dev("/dev/iphone1");
        let t0 = Instant::now();

        let (fire_at, _) = watch
            .observe(t0, true, 1, 1, &[(&phone, Some(true))])
            .expect("should schedule");
        assert!(watch.pending_at().is_some());

        // Phone opened SPP itself (`0xF0`) -> session starts -> cancels pending ConnectSPP
        watch.cancel_pending();
        assert!(watch.pending_at().is_none());
        assert!(watch.take_due(fire_at, true).is_none());

        // Even if session becomes non-idle before cancel, take_due rejects non-idle
        watch.observe(t0 + Duration::from_secs(10), true, 2, 1, &[(&phone, Some(false))]);
        let (fire2, _) = watch
            .observe(t0 + Duration::from_secs(11), true, 2, 1, &[(&phone, Some(true))])
            .expect("should schedule");
        assert!(watch.take_due(fire2, false).is_none());
        assert!(watch.pending_at().is_none());
    }

    #[test]
    fn bt_reconnect_bounded_retries_and_defer_without_burning_attempts() {
        let mut watch = BtReconnectWatch::new(Some(3));
        let phone = dev("/dev/iphone1");
        let t0 = Instant::now();

        // Initial schedule at t0 + 3 s
        let (fire1, _) = watch.observe(t0, true, 0, 0, &[(&phone, Some(true))]).expect("attempt 1");
        let d1 = watch.take_due(fire1, true).expect("due 1");

        // Wi-Fi AP not ready yet -> defer by BT_DEFER_MS without consuming attempt #1
        watch.defer(fire1, d1);
        let fire1_deferred = fire1 + Duration::from_millis(BT_DEFER_MS);
        assert!(watch.take_due(fire1 + Duration::from_millis(BT_DEFER_MS / 2), true).is_none());
        assert!(watch.take_due(fire1_deferred, true).is_some(), "attempt 1 fires after defer");

        // Before 5 s retry interval -> no spam
        assert!(watch.observe(fire1_deferred + Duration::from_secs(4), true, 0, 0, &[(&phone, Some(true))]).is_none());

        // Attempt 2 at +20 s
        let t2 = fire1_deferred + Duration::from_secs(BT_RETRY_INTERVAL_SECS);
        let (fire2, _) = watch.observe(t2, true, 0, 0, &[(&phone, Some(true))]).expect("attempt 2");
        assert!(watch.take_due(fire2, true).is_some());

        // Attempt 3 at +40 s
        let t3 = t2 + Duration::from_secs(BT_RETRY_INTERVAL_SECS);
        let (fire3, _) = watch.observe(t3, true, 0, 0, &[(&phone, Some(true))]).expect("attempt 3");
        assert!(watch.take_due(fire3, true).is_some());

        // Attempt 4 at +60 s
        let t4 = t3 + Duration::from_secs(BT_RETRY_INTERVAL_SECS);
        let (fire4, _) = watch.observe(t4, true, 0, 0, &[(&phone, Some(true))]).expect("attempt 4");
        assert!(watch.take_due(fire4, true).is_some());

        // After BT_RETRY_MAX (4) attempts -> stops until BT disconnects or tunnel starts/ends
        let t5 = t4 + Duration::from_secs(BT_RETRY_INTERVAL_SECS + 10);
        assert!(watch.observe(t5, true, 0, 0, &[(&phone, Some(true))]).is_none());
    }

    #[test]
    fn bt_bringup_failure_retries_after_5s_cooldown_and_caps_at_max() {
        let mut watch = BtReconnectWatch::new(Some(3));
        let phone = dev("/dev/iphone1");
        let mut t = Instant::now();

        // Attempt 1 fires at t + 3 s
        let (f1, _) = watch.observe(t, true, 0, 0, &[(&phone, Some(true))]).expect("attempt 1");
        assert!(watch.take_due(f1, true).is_some());
        t = f1 + Duration::from_secs(10);

        // Session #1 fails before CarPlayStartSession -> 3 s cooldown, then retries immediately
        watch.on_bringup_failed(t);
        assert!(watch.observe(t + Duration::from_secs(2), true, 1, 0, &[(&phone, Some(true))]).is_none());
        let (f2, _) = watch
            .observe(t + Duration::from_secs(TUNNEL_END_COOLDOWN_SECS), true, 1, 0, &[(&phone, Some(true))])
            .expect("attempt 2 after 3s cooldown");
        assert!(watch.take_due(f2, true).is_some());

        // Fail attempts 2, 3, 4 -> capped at BT_RETRY_MAX (4), no infinite loop!
        t = f2 + Duration::from_secs(8);
        watch.on_bringup_failed(t);
        let (f3, _) = watch
            .observe(t + Duration::from_secs(TUNNEL_END_COOLDOWN_SECS), true, 2, 0, &[(&phone, Some(true))])
            .expect("attempt 3");
        assert!(watch.take_due(f3, true).is_some());

        t = f3 + Duration::from_secs(8);
        watch.on_bringup_failed(t);
        let (f4, _) = watch
            .observe(t + Duration::from_secs(TUNNEL_END_COOLDOWN_SECS), true, 3, 0, &[(&phone, Some(true))])
            .expect("attempt 4");
        assert!(watch.take_due(f4, true).is_some());

        t = f4 + Duration::from_secs(8);
        watch.on_bringup_failed(t);
        assert!(
            watch.observe(t + Duration::from_secs(30), true, 4, 0, &[(&phone, Some(true))]).is_none(),
            "must stop after BT_RETRY_MAX so non-CarPlay phones never loop forever"
        );
    }

    #[test]
    fn bt_reconnect_pairing_settle_holds_off_outbound_spp_until_settled_unless_ui_switched() {
        let mut watch = BtReconnectWatch::new(Some(1));
        let phone = dev("/dev_11_22_33_44_55_66");
        let t0 = Instant::now();

        // Pending ConnectSPP scheduled right before user taps "Add new" is cancelled immediately
        assert!(watch.observe(t0, true, 0, 0, &[(&phone, Some(true))]).is_some());
        assert!(watch.pending_at().is_some());
        watch.on_pairing_active(t0 + Duration::from_secs(1));
        assert!(watch.pending_at().is_none());
        assert!(watch.in_pairing_settle(t0 + Duration::from_secs(2)));

        // Newly bonded phone flips Discoverable -> false at t0 + 5 s: car-side ConnectSPP waits
        // PAIRING_SETTLE_SECS (12 s) from last Discoverable==true so vbtd & BluetoothHMI finish
        // post-bonding HFP/A2DP/PBAP setup and modal popups cleanly (#98).
        watch.on_pairing_active(t0 + Duration::from_secs(5));
        for dt in 5..(5 + PAIRING_SETTLE_SECS) {
            assert!(
                watch.observe(t0 + Duration::from_secs(dt), true, 0, 0, &[(&phone, Some(true))]).is_none(),
                "must hold off car-side ConnectSPP at +{dt}s while post-pairing setup settles"
            );
        }

        // Once PAIRING_SETTLE_SECS elapses without the phone opening SPP itself, schedules cleanly
        let t_settled = t0 + Duration::from_secs(5 + PAIRING_SETTLE_SECS);
        assert!(!watch.in_pairing_settle(t_settled));
        let (fire_at, target) = watch
            .observe(t_settled, true, 0, 0, &[(&phone, Some(true))])
            .expect("should schedule fallback ConnectSPP after post-pairing settle window");
        assert_eq!(target.path, phone.path);
        assert_eq!(fire_at, t_settled + Duration::from_secs(1));

        // Manual UI Switch button tap overrides pairing_settle_until immediately
        watch.on_pairing_active(t_settled + Duration::from_secs(10));
        assert!(watch.in_pairing_settle(t_settled + Duration::from_secs(11)));
        watch.set_preferred(phone.path.clone(), t_settled + Duration::from_secs(11));
        assert!(!watch.in_pairing_settle(t_settled + Duration::from_secs(11)));
        assert!(watch.observe(t_settled + Duration::from_secs(11), true, 0, 0, &[(&phone, Some(true))]).is_some());
    }

    #[tokio::test]
    async fn feed_without_ev_routing_waits() {
        let wait = Duration::from_millis(50);
        // The library's own quiet feed: every changed() is over at once, with an error.
        let mut gone = livi_helper_stack::vehicle::VehicleFeed::quiet();
        assert!(matches!(tokio::time::timeout(wait, gone.status.changed()).await, Ok(Err(_))));

        let silent = Vehicle::default();
        let mut feed = silent.feed();
        assert!(tokio::time::timeout(wait, feed.location.changed()).await.is_err());
        assert!(tokio::time::timeout(wait, feed.status.changed()).await.is_err());
        assert!(tokio::time::timeout(wait, feed.seek.changed()).await.is_err());
    }

    #[test]
    fn bt_reconnect_preferred_path_ignores_other_devices() {
        let mut watch = BtReconnectWatch::new(Some(1));
        let phone_a = dev("/dev_AA_AA_AA_AA_AA_AA");
        let phone_b = dev("/dev_BB_BB_BB_BB_BB_BB");
        let t0 = Instant::now();

        // User switches to Phone B while Phone A still has BT connected
        watch.set_preferred(phone_b.path.clone(), t0);

        // Phone A is connected, Phone B is not yet connected -> must NOT dial Phone A!
        assert!(
            watch.observe(t0 + Duration::from_secs(1), true, 1, 1, &[(&phone_a, Some(true)), (&phone_b, Some(false))]).is_none()
        );

        // Phone B connects 2 seconds later -> immediately schedules Phone B
        let (fire_at, target) = watch
            .observe(t0 + Duration::from_secs(2), true, 1, 1, &[(&phone_a, Some(true)), (&phone_b, Some(true))])
            .expect("should schedule preferred Phone B");
        assert_eq!(target.path, phone_b.path);
        assert_eq!(fire_at, t0 + Duration::from_secs(3));
        assert!(watch.take_due(fire_at, true).is_some());

        // After 30 s preferred window expires, Phone A is eligible again
        let (_, target_after) = watch
            .observe(t0 + Duration::from_secs(BT_PREFERRED_SECS + 1), true, 1, 1, &[(&phone_a, Some(true)), (&phone_b, Some(false))])
            .expect("Phone A eligible after preferred window expires");
        assert_eq!(target_after.path, phone_a.path);
    }

    #[test]
    fn drain_stale_rx_purges_old_fifo_records_and_known_ports() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (chan_tx, chan_rx) = watch::channel(Some(13u16));
        let mut known_ports = vec![
            "/dev_58_0F_A5_3F_11_96/serial_00000000_deca_fade_deca_deafdecacafe".to_string(),
            "/dev_AA_BB_CC_DD_EE_FF/serial_other".to_string(),
        ];
        tx.send(fifo::Rec { event: 3, channel: 13, offset: 0, layer_specific: 13, data: vec![0xff, 0x5a] }).unwrap();
        tx.send(fifo::Rec { event: 5, channel: 13, offset: 0, layer_specific: 13, data: vec![] }).unwrap();

        super::drain_stale_rx(&mut rx, &chan_tx, &mut known_ports, "/dev_58_0F_A5_3F_11_96/");
        assert!(rx.try_recv().is_err());
        assert_eq!(*chan_rx.borrow(), None);
        assert_eq!(known_ports, vec!["/dev_AA_BB_CC_DD_EE_FF/serial_other".to_string()]);
    }

    #[test]
    fn switch_http_parser_and_mac_matching() {
        assert_eq!(
            super::parse_switch_addr("GET /switch?addr=AA%3ABB%3ACC%3ADD%3AEE%3AFF HTTP/1.1\r\nHost: 127.0.0.1\r\n"),
            Some("AA:BB:CC:DD:EE:FF".to_string())
        );
        assert_eq!(
            super::parse_switch_addr("GET /switch?addr=aa%3abb%3acc%3add%3aee%3aff HTTP/1.1\r\n"),
            Some("aa:bb:cc:dd:ee:ff".to_string())
        );
        assert_eq!(super::parse_switch_addr("GET /other?addr=AA:BB:CC:DD:EE:FF HTTP/1.1\r\n"), None);
        assert_eq!(super::parse_switch_addr("GET /switch?addr=bad! HTTP/1.1\r\n"), None);
        assert_eq!(
            super::parse_proto_addr("GET /proto?addr=aa%3Abb%3Acc%3Add%3Aee%3Aff HTTP/1.1\r\n"),
            Some("AA:BB:CC:DD:EE:FF".to_string())
        );
        assert_eq!(super::parse_proto_addr("GET /proto?addr=invalid HTTP/1.1\r\n"), None);
        assert!(super::mac_eq("AA:BB:CC:DD:EE:FF", "aabbccddeeff"));
        assert!(super::mac_eq("aa-bb-cc-dd-ee-ff", "AA:BB:CC:DD:EE:FF"));
        assert!(!super::mac_eq("AA:BB:CC:DD:EE:FF", "AA:BB:CC:DD:EE:00"));
    }

    #[tokio::test]
    async fn receiver_ready_requires_both_pk_and_listening_port() {
        let pk_file = std::env::temp_dir().join(format!("iap2bt-pk-test-{}", std::process::id()));
        let _ = std::fs::remove_file(&pk_file);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().unwrap().port() as u32;

        // Listener is up, but cpaac.pk missing -> not ready
        assert!(!super::receiver_ready(&[port], pk_file.to_str().unwrap()).await);

        // Write valid 64-hex pk -> now ready!
        std::fs::write(&pk_file, "pk=f6ac9e3cfd1484100123456789abcdef0123456789abcdef0123456789abcdef\n").unwrap();
        assert!(super::receiver_ready(&[port], pk_file.to_str().unwrap()).await);

        // Drop listener (simulating AppProjection killed by AppManager for RVC) -> not ready!
        drop(listener);
        assert!(!super::receiver_ready(&[port], pk_file.to_str().unwrap()).await);
        let _ = std::fs::remove_file(&pk_file);
    }

    #[test]
    fn background_spp_is_isolated_while_carplay_or_aa_is_active() {
        // Active CarPlay on iPhone A blocks background Android Auto WPP and second iPhone B
        assert!(super::should_ignore_bg_spp(
            true,
            false,
            Some("AA:BB:CC:DD:EE:01"),
            Some(aa::SppProto::AndroidAuto),
            Some("11:22:33:44:55:66"),
        ));
        assert!(super::should_ignore_bg_spp(
            true,
            false,
            Some("AA:BB:CC:DD:EE:01"),
            Some(aa::SppProto::CarPlay),
            Some("AA:BB:CC:DD:EE:02"),
        ));
        // Same iPhone A re-bootstrapping is allowed
        assert!(!super::should_ignore_bg_spp(
            true,
            false,
            Some("AA:BB:CC:DD:EE:01"),
            Some(aa::SppProto::CarPlay),
            Some("aa:bb:cc:dd:ee:01"),
        ));

        // Active Android Auto on Phone 1 blocks background iPhone CarPlay and second Android Phone 2
        assert!(super::should_ignore_bg_spp(
            false,
            true,
            Some("11:22:33:44:55:01"),
            Some(aa::SppProto::CarPlay),
            Some("AA:BB:CC:DD:EE:01"),
        ));
        assert!(super::should_ignore_bg_spp(
            false,
            true,
            Some("11:22:33:44:55:01"),
            Some(aa::SppProto::AndroidAuto),
            Some("11:22:33:44:55:02"),
        ));
        // Idle -> allows everything
        assert!(!super::should_ignore_bg_spp(
            false,
            false,
            Some("11:22:33:44:55:01"),
            Some(aa::SppProto::CarPlay),
            Some("AA:BB:CC:DD:EE:01"),
        ));
    }

    #[test]
    fn dhcp_server_detected_from_proc_net_udp() {
        let hdr = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode ref pointer drops\n";
        let dhcp = "  12: 00000000:0043 00000000:0000 07 00000000:00000000 00:00000000 00000000     0        0 31337 2 0000000000000000 0\n";
        let other = "  13: 0100007F:1BBC 00000000:0000 07 00000000:00000000 00:00000000 00000000     0        0 31338 2 0000000000000000 0\n";
        assert!(super::udp_table_has_port(&format!("{hdr}{other}{dhcp}"), 67));
        assert!(!super::udp_table_has_port(&format!("{hdr}{other}"), 67));
        // Port 67 only as a remote port must not count.
        let remote = "  14: 0A2A0001:1F90 0A2A0064:0043 01 00000000:00000000 00:00000000 00000000     0        0 31339 2 0000000000000000 0\n";
        assert!(!super::udp_table_has_port(&format!("{hdr}{remote}"), 67));
        assert!(!super::udp_table_has_port("", 67));
    }

    #[test]
    fn guessed_dial_never_labels_the_inbound_channel() {
        use super::aa::SppProto::{AndroidAuto, CarPlay};
        use super::conf::WirelessMode::{AndroidAuto as AaMode, Both, CarPlay as CpMode};
        // Unknown phone in Both mode: whatever was dialled, leave the channel to first bytes/silence.
        assert_eq!(super::outbound_label(Both, None, CarPlay), None);
        assert_eq!(super::outbound_label(Both, None, AndroidAuto), None);
        // Known phone or single-protocol mode: the dial is authoritative.
        assert_eq!(super::outbound_label(Both, Some(AndroidAuto), AndroidAuto), Some(AndroidAuto));
        assert_eq!(super::outbound_label(Both, Some(CarPlay), CarPlay), Some(CarPlay));
        assert_eq!(super::outbound_label(CpMode, None, CarPlay), Some(CarPlay));
        assert_eq!(super::outbound_label(AaMode, None, AndroidAuto), Some(AndroidAuto));
    }

    #[test]
    fn inbound_silence_fallback_prefers_android_auto_when_enabled() {
        assert_eq!(
            super::fallback_after_inbound_silence(conf::WirelessMode::Both),
            aa::SppProto::AndroidAuto
        );
        assert_eq!(
            super::fallback_after_inbound_silence(conf::WirelessMode::AndroidAuto),
            aa::SppProto::AndroidAuto
        );
        assert_eq!(
            super::fallback_after_inbound_silence(conf::WirelessMode::CarPlay),
            aa::SppProto::CarPlay
        );
    }

    #[test]
    fn same_peer_aa_spp_defers_only_while_wireless_aa_is_active() {
        assert!(super::should_defer_same_peer_aa_spp(
            true,
            Some(aa::SppProto::AndroidAuto),
        ));
        assert!(!super::should_defer_same_peer_aa_spp(
            false,
            Some(aa::SppProto::AndroidAuto),
        ));
        assert!(!super::should_defer_same_peer_aa_spp(
            true,
            Some(aa::SppProto::CarPlay),
        ));
        assert!(!super::should_defer_same_peer_aa_spp(true, None));
    }

    #[tokio::test]
    async fn closing_bt_duplex_write_half_signals_eof_to_link_reader() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (ours, mut theirs) = tokio::io::duplex(1024);
        let (_rd, mut wr) = tokio::io::split(ours);
        // Simulate tunnel::Up::Start shutting down and dropping the old BT session write half
        wr.shutdown().await.unwrap();
        drop(wr);
        let mut buf = [0u8; 16];
        let n = theirs.read(&mut buf).await.unwrap();
        assert_eq!(n, 0, "BT link stream must observe immediate EOF on Wi-Fi tunnel handover");
    }

    #[test]
    fn ultra_theme_requires_both_ultra_or_apps_flag_and_vspi_plist() {
        let dir = std::env::temp_dir().join(format!("iap2bt-ultra-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pk_path = dir.join("cpaac.pk");
        let pk_str = pk_path.to_str().unwrap();

        assert_eq!(super::current_ultra_theme(pk_str), None);
        std::fs::write(dir.join("cpaac.ultra"), "").unwrap();
        assert_eq!(super::current_ultra_theme(pk_str), None, "must not advertise theme without cpaac.vspi");
        std::fs::write(dir.join("cpaac.vspi"), b"bplist00").unwrap();
        let theme = super::current_ultra_theme(pk_str).expect("Ultra theme active");
        assert_eq!((theme.id.as_str(), theme.version, theme.sdk_version.as_str()), ("44C9FA31EC", 985, "19.0"));

        // cpaac.ultra.backoff (after >=2 rapid <8 s Ultra teardowns) suppresses Ultra theme advertisement
        std::fs::write(dir.join("cpaac.ultra.backoff"), "").unwrap();
        assert_eq!(super::current_ultra_theme(pk_str), None, "cpaac.ultra.backoff must fall back to Classic");
        std::fs::remove_file(dir.join("cpaac.ultra.backoff")).unwrap();
        assert!(super::current_ultra_theme(pk_str).is_some());

        // Mode 2 ("Apps" / "Ultra Light"): cpaac.apps + cpaac.vspi advertises 44C9FA31EC without cpaac.ultra
        std::fs::remove_file(dir.join("cpaac.ultra")).unwrap();
        assert_eq!(super::current_ultra_theme(pk_str), None, "Classic mode must not advertise theme");
        std::fs::write(dir.join("cpaac.apps"), "").unwrap();
        let apps_theme = super::current_ultra_theme(pk_str).expect("Apps theme active");
        assert_eq!((apps_theme.id.as_str(), apps_theme.version, apps_theme.sdk_version.as_str()), ("44C9FA31EC", 985, "19.0"));
        std::fs::write(dir.join("cpaac.ultra.backoff"), "").unwrap();
        assert_eq!(super::current_ultra_theme(pk_str), None, "cpaac.ultra.backoff must also step cpaac.apps down to Classic");
        std::fs::remove_file(dir.join("cpaac.ultra.backoff")).unwrap();
        std::fs::remove_file(dir.join("cpaac.vspi")).unwrap();
        assert_eq!(super::current_ultra_theme(pk_str), None, "cpaac.apps without cpaac.vspi must not advertise theme");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn connect_auto_endpoint_matches_get_connect() {
        assert!(super::is_connect_auto_req("GET /connect HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n"));
        assert!(super::is_connect_auto_req("GET /connect?from=bar HTTP/1.1\r\n\r\n"));
        assert!(!super::is_connect_auto_req("GET /switch?addr=AA:BB:CC:DD:EE:FF HTTP/1.1\r\n\r\n"));
        assert!(!super::is_connect_auto_req("GET /proto?addr=AA:BB:CC:DD:EE:FF HTTP/1.1\r\n\r\n"));
    }

    #[test]
    fn parse_ap_no_stations_handles_bcmdhd_wl_and_cfg80211_iw() {
        // Broadcom bcmdhd with client associated: wl exits 0 with assoclist, even though iw station dump is empty
        assert!(!super::parse_ap_no_stations(
            Some((true, "assoclist DA:91:04:11:22:F6\n")),
            Some((true, "")),
        ));
        // Broadcom bcmdhd with 0 clients associated: wl exits 0 with empty stdout
        assert!(super::parse_ap_no_stations(
            Some((true, "")),
            Some((true, "")),
        ));
        // cfg80211 USB Wi-Fi (Realtek): wl fails (false), iw reports associated Station
        assert!(!super::parse_ap_no_stations(
            Some((false, "")),
            Some((true, "Station aa:bb:cc:dd:ee:ff (on wlan0)\n\tinactive time:\t120 ms\n")),
        ));
        // cfg80211 USB Wi-Fi (Realtek): wl fails (false), iw reports 0 stations
        assert!(super::parse_ap_no_stations(
            Some((false, "")),
            Some((true, "")),
        ));
        // Neither tool succeeded: fail open (false = do not tear down)
        assert!(!super::parse_ap_no_stations(None, Some((false, ""))));
    }

    #[test]
    fn vbtd_autoconnect_guard_detects_unpaused_or_drifted_adapter_state() {
        assert!(super::vbtd_autoconnect_needs_reenforce(false, Some(false)));
        assert!(super::vbtd_autoconnect_needs_reenforce(false, None));
        assert!(super::vbtd_autoconnect_needs_reenforce(true, Some(true)));
        assert!(!super::vbtd_autoconnect_needs_reenforce(true, Some(false)));
        assert!(!super::vbtd_autoconnect_needs_reenforce(true, None));
    }

    #[test]
    fn if_inet6_rejects_tentative_and_deprecated_ll6_and_tcp_listen_parses() {
        // Tentative DAD (0x40 / 0xc0) and deprecated (0x20) must be rejected
        let tentative = "fe80000000000000aabbccfffeedbeef 05 40 20 40 wlan0\n";
        let tentative_perm = "fe80000000000000aabbccfffeedbeef 05 40 20 c0 wlan0\n";
        let deprecated = "fe80000000000000aabbccfffeedbeef 05 40 20 20 wlan0\n";
        let ready = "fe80000000000000aabbccfffeedbeef 05 40 20 80 wlan0\n";
        assert!(!super::if_inet6_has_ready_ll6(tentative, "wlan0"));
        assert!(!super::if_inet6_has_ready_ll6(tentative_perm, "wlan0"));
        assert!(!super::if_inet6_has_ready_ll6(deprecated, "wlan0"));
        assert!(super::if_inet6_has_ready_ll6(ready, "wlan0"));
        assert!(!super::if_inet6_has_ready_ll6(ready, "eth0"));

        // /proc/net/tcp LISTEN (0A) on port 7000 (0x1B58)
        let tcp = "  sl  local_address rem_address   st tx_queue rx_queue\n\
                     0: 00000000:1B58 00000000:0000 0A 00000000:00000000\n\
                     1: 0100007F:1B59 0100007F:C000 01 00000000:00000000\n";
        assert!(super::tcp_table_has_listen_port(tcp, 7000));
        assert!(!super::tcp_table_has_listen_port(tcp, 7001));
    }

    #[test]
    fn protocol_stepdown_resets_exhausted_bt_retry_budget_for_classic_fallback() {
        let mut watch = super::BtReconnectWatch::new(Some(1));
        let dev = crate::vbtd::Obj {
            bus: ":1.57".into(),
            path: "/dev_60_0F_6B_11_22_EE".into(),
            iface: "org.bluez.Device.Device.v2_0".into(),
            methods: vec!["ConnectSPP".into()],
        };
        let mut t = std::time::Instant::now();
        let states = [(&dev, Some(true))];

        // Exhaust all BT_RETRY_MAX (4) attempts on failing Ultra SETUP handshakes
        for expected_attempt in 1..=super::BT_RETRY_MAX {
            assert!(
                watch.observe(t, true, 1, 1, &states).is_some(),
                "attempt {expected_attempt} should schedule"
            );
            t += std::time::Duration::from_secs(2);
            assert!(watch.take_due(t, true).is_some());
            assert_eq!(watch.attempt_count(&dev.path), expected_attempt);
            watch.on_bringup_failed(t);
            t += std::time::Duration::from_secs(super::TUNNEL_END_COOLDOWN_SECS + 1);
        }
        // Without protocol step-down, attempt 5 is blocked by BT_RETRY_MAX = 4
        assert!(
            watch.observe(t, true, 1, 1, &states).is_none(),
            "BT_RETRY_MAX must cap ordinary failed bringups"
        );

        // When cpaac.ultra.backoff trips (Ultra -> Classic protocol step-down, #75),
        // on_protocol_stepdown resets attempts and schedules the Classic fallback dial after 2 s.
        watch.on_protocol_stepdown(t);
        assert_eq!(watch.attempt_count(&dev.path), 0);
        assert!(
            watch.observe(t + std::time::Duration::from_secs(1), true, 1, 1, &states).is_none(),
            "still inside 2 s step-down cooldown"
        );
        t += std::time::Duration::from_secs(2);
        assert!(
            watch.observe(t, true, 1, 1, &states).is_some(),
            "Classic fallback session must schedule immediately after step-down cooldown"
        );
    }
}
