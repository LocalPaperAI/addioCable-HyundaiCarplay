//! Wireless Android Auto WPP RFCOMM bridge, protocol classifier, and per-MAC phone cache.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, RwLock as StdRwLock};
use std::time::{Duration, Instant as StdInstant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::sync::{mpsc, oneshot};

const AA_HU_UUID_LC: &str = "4de17a00-52cb-11e6-bdf4-0800200c9a66";
const AA_PHONE_UUID_LC: &str = "669a0c20-0008-f4bd-e611-cb52007ae14d";
const IAP_SERVER_UUID_LC: &str = "00000000-deca-fade-deca-deafdecacaff";
const IAP_CLIENT_UUID_LC: &str = "00000000-deca-fade-deca-deafdecacafe";
const CARPLAY_UUID_LC: &str = "ec884348-cd41-40a2-9727-575d50bf1fd3";
const IAP2_DETECT: [u8; 6] = [0xFF, 0x55, 0x02, 0x00, 0xEE, 0x10];

const MAX_CACHE_ENTRIES: usize = 32;
const WPP_OVERALL_TIMEOUT: Duration = Duration::from_secs(25);
/// After WifiInfoResponse the phone joins our AP, then sends WifiConnectStatus - the normal end of
/// WPP. Joining can take a while (8 s on the EV6, 2026-12-23): the old 4 s quiet close shut the
/// RFCOMM channel first, so the phone redid WPP from the start (~4 s lost). Silence this long
/// still ends a session whose phone never sends WifiConnectStatus.
const WPP_POST_INFO_IDLE: Duration = Duration::from_secs(15);

/// Readiness and timings for one WPP session (tests pass short ones).
#[derive(Clone, Copy)]
struct WppTiming {
    ready: fn() -> bool,
    network_wait: Duration,
    network_poll: Duration,
    overall: Duration,
    post_info_idle: Duration,
}

impl WppTiming {
    fn car() -> Self {
        Self {
            ready: aa_network_ready_now,
            network_wait: AA_NETWORK_WAIT,
            network_poll: AA_NETWORK_POLL,
            overall: WPP_OVERALL_TIMEOUT,
            post_info_idle: WPP_POST_INFO_IDLE,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SppProto {
    CarPlay,
    AndroidAuto,
}

pub fn proto_tag(proto: Option<SppProto>) -> &'static str {
    match proto {
        Some(SppProto::CarPlay) => "ios",
        Some(SppProto::AndroidAuto) => "android",
        None => "unknown",
    }
}

/// Classify an RFCOMM `SerialPort` D-Bus object by its UUIDs and service name.
pub fn classify_serial_port(
    service_name: Option<&str>,
    local_uuid: Option<&str>,
    remote_uuid: Option<&str>,
) -> Option<SppProto> {
    let uuids = [local_uuid, remote_uuid];
    for u in uuids.into_iter().flatten() {
        let lc = u.to_ascii_lowercase();
        if lc.contains(AA_HU_UUID_LC) || lc.contains(AA_PHONE_UUID_LC) {
            return Some(SppProto::AndroidAuto);
        }
        if lc.contains(IAP_SERVER_UUID_LC)
            || lc.contains(IAP_CLIENT_UUID_LC)
            || lc.contains(CARPLAY_UUID_LC)
        {
            return Some(SppProto::CarPlay);
        }
    }
    if let Some(name) = service_name {
        let lc = name.to_ascii_lowercase();
        if lc.contains("android") {
            return Some(SppProto::AndroidAuto);
        }
        if lc.contains("iap2") || lc.contains("carplay") {
            return Some(SppProto::CarPlay);
        }
    }
    None
}

/// Classify a paired `org.bluez.Device` from its vbtd attributes (`UUIDs`, `EirUuid128`,
/// `VendorId`, `Modalias`) so we know CarPlay vs Android Auto before dialing `ConnectSPP`.
pub fn classify_device_attrs(
    uuids: &[String],
    eir_uuids: &[String],
    vendor_id: Option<u16>,
    modalias: Option<&str>,
) -> Option<SppProto> {
    let mut has_aa = false;
    let mut has_cp = false;
    for u in uuids.iter().chain(eir_uuids.iter()) {
        let lc = u.to_ascii_lowercase();
        if lc.contains(AA_HU_UUID_LC) || lc.contains(AA_PHONE_UUID_LC) {
            has_aa = true;
        }
        if lc.contains(IAP_SERVER_UUID_LC)
            || lc.contains(IAP_CLIENT_UUID_LC)
            || lc.contains(CARPLAY_UUID_LC)
        {
            has_cp = true;
        }
    }
    if has_cp && !has_aa {
        return Some(SppProto::CarPlay);
    }
    if has_aa && !has_cp {
        return Some(SppProto::AndroidAuto);
    }
    // Apple Bluetooth SIG Company ID (0x004C) and Apple USB Vendor ID (0x05AC)
    if matches!(vendor_id, Some(0x004C | 0x05AC)) {
        return Some(SppProto::CarPlay);
    }
    if let Some(m) = modalias {
        let lc = m.to_ascii_lowercase();
        if lc.contains("v004c") || lc.contains("v05ac") {
            return Some(SppProto::CarPlay);
        }
    }
    None
}

/// Ask an active projection shim (`aawireless.so` or `libcpaac.so`) to tear down its active TCP
/// session via its Unix control socket (`DISCONNECT\n` -> `OK\n`). Returns `true` if acknowledged.
pub async fn request_ctrl_disconnect(sock_path: &str, label: &str) -> bool {
    if sock_path.is_empty() {
        return false;
    }
    let Ok(Ok(mut stream)) =
        tokio::time::timeout(Duration::from_millis(400), UnixStream::connect(sock_path)).await
    else {
        return false;
    };
    let io_res = tokio::time::timeout(Duration::from_millis(800), async {
        stream.write_all(b"DISCONNECT\n").await?;
        let mut buf = [0u8; 32];
        let n = stream.read(&mut buf).await?;
        Ok::<_, std::io::Error>(String::from_utf8_lossy(&buf[..n]).into_owned())
    })
    .await;
    if let Ok(Ok(reply)) = io_res {
        if reply.contains("OK") {
            crate::log!("switch: {label} active session torn down via {sock_path}");
            return true;
        }
    }
    false
}

/// Non-destructively probe `aawireless.so`'s active `:5288` TCP socket via `PROBE\n` on
/// `aa_ctrl.sock` (`TCP_INFO` retransmit / last-ACK / last-data check). If `:5288` is a dead
/// zombie left behind after the phone turned off Wi-Fi without sending `FIN`/`RST`, `aawireless`
/// immediately tears it down and replies `DEAD\n` (`Some(false)`). Replies `ALIVE\n` (`Some(true)`)
/// when `:5288` is healthy, or `None` if the control socket did not answer.
pub async fn probe_ctrl_session_alive(sock_path: &str) -> Option<bool> {
    if sock_path.is_empty() {
        return None;
    }
    let Ok(Ok(mut stream)) =
        tokio::time::timeout(Duration::from_millis(400), UnixStream::connect(sock_path)).await
    else {
        return None;
    };
    let io_res = tokio::time::timeout(Duration::from_millis(800), async {
        stream.write_all(b"PROBE\n").await?;
        let mut buf = [0u8; 32];
        let n = stream.read(&mut buf).await?;
        Ok::<_, std::io::Error>(String::from_utf8_lossy(&buf[..n]).into_owned())
    })
    .await;
    if let Ok(Ok(reply)) = io_res {
        if reply.contains("DEAD") {
            crate::log!("AA probe: zombie :5288 session detected and torn down via {sock_path}");
            return Some(false);
        }
        if reply.contains("ALIVE") {
            return Some(true);
        }
    }
    None
}

/// Classify raw initial RFCOMM payload bytes as CarPlay (iAP2) or Android Auto (WPP).
pub fn classify_bytes(data: &[u8]) -> Option<SppProto> {
    if data.starts_with(&[0xFF, 0x55]) || data.windows(IAP2_DETECT.len()).any(|w| w == IAP2_DETECT) {
        return Some(SppProto::CarPlay);
    }
    if data.len() >= 4 {
        let payload_len = u16::from_be_bytes([data[0], data[1]]) as usize;
        let msg_hi = data[2];
        let msg_id = data[3];
        if msg_hi == 0x00
            && (1..=7).contains(&msg_id)
            && payload_len <= 1024
            && data.len() == 4 + payload_len
            && (payload_len >= 2 || msg_id == 2)
        {
            return Some(SppProto::AndroidAuto);
        }
    }
    None
}

/// Human-readable WPP message name for diagnostic logging (never exposes payload contents).
pub fn wpp_msg_name(msg_id: u8) -> &'static str {
    match msg_id {
        1 => "WifiStartRequest",
        2 => "WifiInfoRequest",
        3 => "WifiInfoResponse",
        4 => "WifiVersionRequest",
        5 => "WifiVersionResponse",
        6 => "WifiConnectStatus",
        7 => "WifiStartResponse",
        _ => "Unknown",
    }
}

/// Format an AA TX log line without ever leaking raw payload bytes (e.g. WPA2 PSK in WifiInfoResponse).
pub fn format_tx_log(uipc_ch: u16, data: &[u8]) -> String {
    let msg = if data.len() >= 4 && data[2] == 0x00 {
        wpp_msg_name(data[3])
    } else {
        "Raw"
    };
    format!("AA TX ch={uipc_ch} len={} msg={msg}", data.len())
}

/// Format an AA RX log line without leaking raw payload bytes.
pub fn format_rx_log(uipc_ch: u16, data: &[u8]) -> String {
    let msg = if data.len() >= 4 && data[2] == 0x00 {
        wpp_msg_name(data[3])
    } else {
        "Raw"
    };
    format!("AA RX ch={uipc_ch} len={} msg={msg}", data.len())
}

/// Extract and normalize a 6-octet Bluetooth MAC address (`AA:BB:CC:DD:EE:FF`) from a raw MAC
/// string or a D-Bus device path such as `/dev_AA_BB_CC_DD_EE_FF`.
pub fn extract_mac(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    if bytes.len() < 17 {
        return None;
    }
    for i in 0..=bytes.len() - 17 {
        let sep = bytes[i + 2];
        if sep != b':' && sep != b'_' && sep != b'-' {
            continue;
        }
        let mut ok = true;
        for g in 0..6 {
            let base = i + g * 3;
            if !bytes[base].is_ascii_hexdigit() || !bytes[base + 1].is_ascii_hexdigit() {
                ok = false;
                break;
            }
            if g < 5 && bytes[base + 2] != sep {
                ok = false;
                break;
            }
        }
        if ok {
            let mut out = String::with_capacity(17);
            for g in 0..6 {
                if g > 0 {
                    out.push(':');
                }
                let base = i + g * 3;
                out.push((bytes[base] as char).to_ascii_uppercase());
                out.push((bytes[base + 1] as char).to_ascii_uppercase());
            }
            return Some(out);
        }
    }
    None
}

/// Persistent `MAC -> SppProto` cache so dual-mode reconnects dial the right protocol immediately,
/// paired with a lock-free/RwLock in-memory map served to BluetoothHMI over `127.0.0.1:7099/proto`.
pub struct PhoneCache {
    path: String,
    entries: Vec<(String, SppProto)>,
    live: Arc<StdRwLock<HashMap<String, SppProto>>>,
}

impl PhoneCache {
    pub fn load(path: &str) -> Self {
        let mut entries = Vec::new();
        if let Ok(text) = std::fs::read_to_string(path) {
            for line in text.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                if let Some((raw_mac, raw_proto)) = line.split_once('=') {
                    if let Some(mac) = extract_mac(raw_mac.trim()) {
                        let proto = match raw_proto.trim().to_ascii_lowercase().as_str() {
                            "ios" | "carplay" => Some(SppProto::CarPlay),
                            "android" | "aa" => Some(SppProto::AndroidAuto),
                            _ => None,
                        };
                        if let Some(p) = proto {
                            entries.retain(|(m, _)| m != &mac);
                            entries.push((mac, p));
                        }
                    }
                }
            }
        }
        if entries.len() > MAX_CACHE_ENTRIES {
            let drop_n = entries.len() - MAX_CACHE_ENTRIES;
            entries.drain(..drop_n);
        }
        let map: HashMap<String, SppProto> = entries.iter().cloned().collect();
        Self {
            path: path.to_string(),
            entries,
            live: Arc::new(StdRwLock::new(map)),
        }
    }

    pub fn shared_map(&self) -> Arc<StdRwLock<HashMap<String, SppProto>>> {
        self.live.clone()
    }

    pub fn get(&self, mac_or_path: &str) -> Option<SppProto> {
        let mac = extract_mac(mac_or_path)?;
        self.entries.iter().rev().find(|(m, _)| m == &mac).map(|(_, p)| *p)
    }

    pub fn most_recent_mac(&self) -> Option<String> {
        self.entries.last().map(|(m, _)| m.clone())
    }

    pub fn record(&mut self, mac_or_path: &str, proto: SppProto) {
        let Some(mac) = extract_mac(mac_or_path) else {
            return;
        };
        if let Ok(mut guard) = self.live.write() {
            guard.insert(mac.clone(), proto);
        }
        if self.entries.last().is_some_and(|(m, p)| m == &mac && *p == proto) {
            return;
        }
        let changed = self.entries.iter().find(|(m, _)| m == &mac).map(|(_, p)| *p) != Some(proto);
        self.entries.retain(|(m, _)| m != &mac);
        self.entries.push((mac, proto));
        if self.entries.len() > MAX_CACHE_ENTRIES {
            let drop_n = self.entries.len() - MAX_CACHE_ENTRIES;
            self.entries.drain(..drop_n);
        }
        if changed {
            self.save();
        }
    }

    fn save(&self) {
        if self.path.is_empty() {
            return;
        }
        let path = Path::new(&self.path);
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let mut out = String::new();
        for (mac, proto) in &self.entries {
            let tag = match proto {
                SppProto::CarPlay => "ios",
                SppProto::AndroidAuto => "android",
            };
            out.push_str(&format!("{mac}={tag}\n"));
        }
        let tmp = format!("{}.tmp", self.path);
        if std::fs::write(&tmp, out).is_ok() {
            let _ = std::fs::rename(&tmp, &self.path);
        }
    }
}

/// A WPP frame whose message is WifiConnectStatus (id 6): the phone's last message of a handshake.
/// Arriving with no session open, it is the tail of one that already ended - the phone sends it
/// once its TCP :5288 session is up. Opening a receiver session for it makes the receiver start a
/// new WPP and tear down the live Android Auto session (EV6, 2026-12-23: `force_teardown_aa` 0.2 s
/// after ESTABLISHED, and the phone then only showed "Android Auto is available").
pub fn is_stray_connect_status(data: &[u8]) -> bool {
    data.len() >= 4 && data[2] == 0x00 && data[3] == 6
}

/// The `status` (protobuf field 1, int32) of a WifiConnectStatus frame: 0 means the phone joined the
/// Wi-Fi, anything else is its reason for giving up. None if the frame carries no readable status.
pub fn connect_status_code(data: &[u8]) -> Option<i32> {
    let mut b = data.get(4..)?.iter();
    if *b.next()? != 0x08 {
        return None;
    }
    let mut v: u64 = 0;
    for shift in (0..64).step_by(7) {
        let byte = *b.next()?;
        v |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(v as i64 as i32);
        }
    }
    None
}

/// "status=N" for the log, or "status unreadable".
pub fn connect_status_text(data: &[u8]) -> String {
    match connect_status_code(data) {
        Some(0) => "status=0 (joined)".to_string(),
        Some(n) => format!("status={n} (phone did not join)"),
        None => "status unreadable".to_string(),
    }
}

pub fn aa_ready(ready_file: &str, sock_path: &str) -> bool {
    Path::new(ready_file).exists() && Path::new(sock_path).exists()
}

/// The receiver writes `active_file` when a session is ESTABLISHED and removes it on a normal
/// teardown, but not when AppManager kills AppProjection (EV6, 2026-12-23: AppProjection was
/// SIGTERMed every ~10 s and the stale file made iap2bt answer the phone's every retry with
/// "session is still healthy" for the rest of the boot). So also require a live TCP connection on
/// the receiver's :5288.
pub fn aa_active(active_file: &str) -> bool {
    Path::new(active_file).exists() && aa_tcp_established()
}

/// Read the 8-byte monotonic `:5288` TCP RX sequence counter (`aa.rx_seq`) maintained in tmpfs by
/// `aawireless.c` via `getsockopt(TCP_INFO)` once per second while Wi-Fi frames are flowing (#61).
pub fn read_aa_rx_seq(active_file: &str) -> Option<u64> {
    use std::io::Read;
    let dir = Path::new(active_file)
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("/run/iap2bt"));
    let mut f = std::fs::File::open(dir.join("aa.rx_seq")).ok()?;
    let mut buf = [0u8; 8];
    f.read_exact(&mut buf).ok()?;
    Some(u64::from_le_bytes(buf))
}

/// Monotonic `:5288` RX liveness gate: keeps `iap2bt` from spawning `wl -i wlan0 assoclist`
/// (60 PCIe firmware ioctls/min) while Wireless Android Auto is actively receiving frames (#61).
#[derive(Debug, Default, Clone, Copy)]
pub struct AaRxHeartbeat {
    last_seq: Option<u64>,
    last_advance_at: Option<StdInstant>,
}

impl AaRxHeartbeat {
    pub fn reset(&mut self) {
        self.last_seq = None;
        self.last_advance_at = None;
    }

    pub fn is_fresh(&mut self, cur_seq: Option<u64>, now: StdInstant, max_idle: Duration) -> bool {
        let Some(seq) = cur_seq.filter(|&s| s != 0) else {
            self.reset();
            return false;
        };
        if self.last_seq != Some(seq) {
            self.last_seq = Some(seq);
            self.last_advance_at = Some(now);
            return true;
        }
        self.last_advance_at
            .is_some_and(|at| now.saturating_duration_since(at) < max_idle)
    }
}

const AA_TCP_PORT: u16 = 5288;

fn aa_tcp_established() -> bool {
    ["/proc/net/tcp", "/proc/net/tcp6"]
        .iter()
        .any(|f| std::fs::read_to_string(f).is_ok_and(|t| tcp_table_has_established(&t, AA_TCP_PORT)))
}

/// Whether a `/proc/net/tcp`-format table has an ESTABLISHED (state 01) socket on local `port`.
fn tcp_table_has_established(table: &str, port: u16) -> bool {
    let want = format!("{port:04X}");
    table.lines().skip(1).any(|l| {
        let mut f = l.split_whitespace();
        let local = f.nth(1);
        let state = f.nth(1);
        state == Some("01")
            && local.and_then(|a| a.rsplit_once(':')).is_some_and(|(_, p)| p.eq_ignore_ascii_case(&want))
    })
}

#[derive(Debug, Clone, Copy)]
pub struct SessionEnd {
    pub aid: u64,
    pub handover_sent: bool,
    pub wifi_join_failed: bool,
}

pub struct Session {
    pub aid: u64,
    pub uipc_ch: u16,
    rx_tx: mpsc::UnboundedSender<Vec<u8>>,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl Session {
    pub fn spawn(
        aid: u64,
        uipc_ch: u16,
        aa_sock: String,
        tx_fifo: String,
        end_tx: mpsc::UnboundedSender<SessionEnd>,
    ) -> Self {
        let (rx_tx, rx_rx) = mpsc::unbounded_channel();
        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        tokio::spawn(run_session(aid, uipc_ch, aa_sock, tx_fifo, rx_rx, shutdown_rx, end_tx, WppTiming::car()));
        Self { aid, uipc_ch, rx_tx, shutdown_tx: Some(shutdown_tx) }
    }

    pub fn send_rx(&self, data: Vec<u8>) {
        let _ = self.rx_tx.send(data);
    }

    pub fn close(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

async fn write_tx_fifo(
    fifo: &mut Option<std::fs::File>,
    path: &str,
    uipc_ch: u16,
    data: &[u8],
) -> bool {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    let mut all_ok = true;
    for chunk in data.chunks(1024) {
        let mut frame = [0u8; 1028];
        frame[..2].copy_from_slice(&uipc_ch.to_le_bytes());
        frame[2..4].copy_from_slice(&(chunk.len() as u16).to_le_bytes());
        frame[4..4 + chunk.len()].copy_from_slice(chunk);
        let mut ok = false;
        for attempt in 0..50 {
            if fifo.is_none() {
                // Write-only on purpose: with no vbtd TX thread reading, the open fails (ENXIO) and is
                // retried instead of frames silently queueing in a pipe nobody drains. On the car the
                // first ENXIO cleared on the next 100 ms retry (2026-12-22 logs).
                match std::fs::OpenOptions::new()
                    .write(true)
                    .custom_flags(libc::O_NONBLOCK)
                    .open(path)
                {
                    Ok(f) => *fifo = Some(f),
                    Err(e) => {
                        if attempt == 0 {
                            crate::log!("AA TX: open {path}: {e}");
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
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                other => {
                    crate::log!("AA TX: FIFO write failed: {other:?}");
                    *fifo = None;
                }
            }
        }
        if !ok {
            crate::log!("AA TX: DROPPED {} bytes on ch={uipc_ch}", chunk.len());
            all_ok = false;
        }
    }
    all_ok
}

const AA_SOCK_CONNECT_ATTEMPTS: usize = 150;
/// How long a phone-opened session waits for the AP before giving up. The car-side dial is gated
/// on the same readiness and retries afterwards.
const AA_NETWORK_WAIT: Duration = Duration::from_secs(45);
const AA_NETWORK_POLL: Duration = Duration::from_millis(250);

#[derive(Debug, PartialEq, Eq)]
enum Wait {
    Ready,
    TimedOut,
    Shutdown,
}

/// Poll `ready` (it may block: it runs `wpa_cli`/`ip`) until it holds, `max` passes, or shutdown.
async fn wait_until<F>(ready: F, max: Duration, poll: Duration, shutdown_rx: &mut oneshot::Receiver<()>) -> Wait
where
    F: Fn() -> bool + Clone + Send + 'static,
{
    let deadline = tokio::time::Instant::now() + max;
    loop {
        let check = ready.clone();
        if tokio::task::spawn_blocking(check).await.unwrap_or(false) {
            return Wait::Ready;
        }
        if tokio::time::Instant::now() >= deadline {
            return Wait::TimedOut;
        }
        tokio::select! {
            _ = &mut *shutdown_rx => return Wait::Shutdown,
            _ = tokio::time::sleep(poll) => {}
        }
    }
}

fn aa_network_ready_now() -> bool {
    crate::aa_network_ready()
}

async fn run_session(
    aid: u64,
    uipc_ch: u16,
    aa_sock: String,
    tx_fifo: String,
    mut rx_rx: mpsc::UnboundedReceiver<Vec<u8>>,
    mut shutdown_rx: oneshot::Receiver<()>,
    end_tx: mpsc::UnboundedSender<SessionEnd>,
    t: WppTiming,
) {
    // The receiver starts WPP the moment we connect. A phone that opens its channel before our AP
    // is up must wait here, or the car's AA stack stalls after WifiVersionResponse for the boot.
    let t0 = std::time::Instant::now();
    if !(t.ready)() {
        crate::log!("AA session #{aid}: AP not on air yet - holding WPP until it is (up to {} s)", t.network_wait.as_secs());
    }
    match wait_until(t.ready, t.network_wait, t.network_poll, &mut shutdown_rx).await {
        Wait::Ready => {
            if t0.elapsed() > Duration::from_millis(300) {
                crate::log!("AA session #{aid}: AP on air after {:.1} s - starting WPP", t0.elapsed().as_secs_f64());
            }
        }
        Wait::TimedOut => {
            crate::log!("AA session #{aid}: AP still not on air after {} s - not starting WPP (it would stall); the car-side dial retries", t.network_wait.as_secs());
            let _ = end_tx.send(SessionEnd { aid, handover_sent: false, wifi_join_failed: false });
            return;
        }
        Wait::Shutdown => {
            crate::log!("AA session #{aid}: shutdown requested while waiting for the AP");
            let _ = end_tx.send(SessionEnd { aid, handover_sent: false, wifi_join_failed: false });
            return;
        }
    }
    let mut stream = None;
    for attempt in 0..AA_SOCK_CONNECT_ATTEMPTS {
        match UnixStream::connect(&aa_sock).await {
            Ok(s) => {
                stream = Some(s);
                break;
            }
            Err(e) => {
                if attempt == 0 {
                    crate::log!("AA session #{aid}: connect {aa_sock} failed ({e}), retrying up to 15.0 s");
                }
                tokio::select! {
                    _ = &mut shutdown_rx => {
                        crate::log!("AA session #{aid}: shutdown requested while waiting for {aa_sock}");
                        let _ = end_tx.send(SessionEnd { aid, handover_sent: false, wifi_join_failed: false });
                        return;
                    }
                    _ = tokio::time::sleep(Duration::from_millis(100)) => {}
                }
            }
        }
    }
    let Some(mut sock) = stream else {
        crate::log!("AA session #{aid}: could not connect to {aa_sock}");
        let _ = end_tx.send(SessionEnd { aid, handover_sent: false, wifi_join_failed: false });
        return;
    };

    crate::log!("AA session #{aid}: connected to {aa_sock} for UIPC ch={uipc_ch}");
    let mut fifo: Option<std::fs::File> = None;
    let mut buf = vec![0u8; 4096];
    let overall_deadline = tokio::time::Instant::now() + t.overall;
    let mut post_info_deadline: Option<tokio::time::Instant> = None;
    let mut handover_sent = false;
    let mut wifi_join_failed = false;

    loop {
        tokio::select! {
            _ = &mut shutdown_rx => {
                crate::log!("AA session #{aid}: shutdown requested");
                break;
            }
            // Caps the exchange up to WifiInfoResponse; after it the phone is joining the AP, and
            // only WifiConnectStatus or post_info_idle of silence ends the session.
            _ = tokio::time::sleep_until(overall_deadline), if post_info_deadline.is_none() => {
                crate::log!("AA session #{aid}: WPP overall timeout ({} s)", t.overall.as_secs());
                break;
            }
            _ = tokio::time::sleep_until(post_info_deadline.unwrap_or(overall_deadline)), if post_info_deadline.is_some() => {
                crate::log!("AA session #{aid}: WPP handover assumed ({:.0} s quiet after WifiInfoResponse, no WifiConnectStatus)", t.post_info_idle.as_secs_f64());
                handover_sent = true;
                break;
            }
            res = sock.read(&mut buf) => {
                match res {
                    Ok(0) => {
                        crate::log!("AA session #{aid}: {aa_sock} closed by AppProjection");
                        break;
                    }
                    Ok(n) => {
                        let data = &buf[..n];
                        crate::log!("{}", format_tx_log(uipc_ch, data));
                        if n >= 4 && data[2] == 0x00 && data[3] == 3 {
                            handover_sent = true;
                            post_info_deadline = Some(tokio::time::Instant::now() + t.post_info_idle);
                        } else if post_info_deadline.is_some() {
                            post_info_deadline = Some(tokio::time::Instant::now() + t.post_info_idle);
                        }
                        let _ = write_tx_fifo(&mut fifo, &tx_fifo, uipc_ch, data).await;
                    }
                    Err(e) => {
                        crate::log!("AA session #{aid}: {aa_sock} read error: {e}");
                        break;
                    }
                }
            }
            maybe_rx = rx_rx.recv() => {
                let Some(data) = maybe_rx else {
                    break;
                };
                crate::log!("{}", format_rx_log(uipc_ch, &data));
                let is_connect_status = data.len() >= 4 && data[2] == 0x00 && data[3] == 6;
                if let Err(e) = sock.write_all(&data).await {
                    crate::log!("AA session #{aid}: {aa_sock} write error: {e}");
                    break;
                }
                if is_connect_status {
                    let code = connect_status_code(&data);
                    crate::log!("AA session #{aid}: WifiConnectStatus received ({}) - closing WPP RFCOMM session", connect_status_text(&data));
                    if code.is_some_and(|n| n != 0) {
                        wifi_join_failed = true;
                        handover_sent = false;
                    } else {
                        handover_sent = true;
                    }
                    break;
                }
                if post_info_deadline.is_some() {
                    post_info_deadline = Some(tokio::time::Instant::now() + t.post_info_idle);
                }
            }
        }
    }

    let _ = sock.shutdown().await;
    let _ = end_tx.send(SessionEnd { aid, handover_sent, wifi_join_failed });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aa_session_needs_an_established_5288_connection() {
        let hdr = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n";
        // The receiver listening on :5288 (0A) - no session yet.
        let listen = "   0: 00000000:14A8 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 4101 1\n";
        // The phone's Android Auto connection to 10.42.0.1:5288.
        let est = "   1: 01002A0A:14A8 64002A0A:B3C2 01 00000000:00000000 00:00000000 00000000     0        0 4102 1\n";
        // An established connection where 5288 is only the remote port does not count.
        let remote = "   2: 01002A0A:B3C2 64002A0A:14A8 01 00000000:00000000 00:00000000 00000000     0        0 4103 1\n";
        // A dying connection (TIME_WAIT 06) does not count.
        let tw = "   3: 01002A0A:14A8 64002A0A:B3C3 06 00000000:00000000 00:00000000 00000000     0        0 0 1\n";
        assert!(tcp_table_has_established(&format!("{hdr}{listen}{est}"), 5288));
        assert!(!tcp_table_has_established(&format!("{hdr}{listen}"), 5288));
        assert!(!tcp_table_has_established(&format!("{hdr}{remote}"), 5288));
        assert!(!tcp_table_has_established(&format!("{hdr}{tw}"), 5288));
        assert!(!tcp_table_has_established("", 5288));
        // A tcp6 line for the same connection.
        let est6 = "   0: 0000000000000000FFFF000001002A0A:14A8 0000000000000000FFFF000064002A0A:B3C2 01 00000000:00000000 00:00000000 00000000     0        0 4104 1\n";
        assert!(tcp_table_has_established(&format!("{hdr}{est6}"), 5288));
    }

    #[test]
    fn aa_rx_heartbeat_suppresses_station_polls_while_seq_advances() {
        let mut hb = AaRxHeartbeat::default();
        let t0 = StdInstant::now();
        let max_idle = Duration::from_secs(4);

        // No heartbeat file yet -> not fresh (fall back to station check).
        assert!(!hb.is_fresh(None, t0, max_idle));
        assert!(!hb.is_fresh(Some(0), t0, max_idle));

        // Sequence 1 arrives -> fresh across the 4 s grace window even between 1 s updates.
        assert!(hb.is_fresh(Some(1), t0, max_idle));
        assert!(hb.is_fresh(Some(1), t0 + Duration::from_millis(2500), max_idle));

        // Stale after >= 4 s without sequence advance -> triggers orphan station check.
        assert!(!hb.is_fresh(Some(1), t0 + Duration::from_secs(4), max_idle));

        // Advancing sequence immediately restores freshness; unlinking aa.rx_seq (None) clears it immediately.
        assert!(hb.is_fresh(Some(2), t0 + Duration::from_secs(5), max_idle));
        assert!(!hb.is_fresh(None, t0 + Duration::from_secs(5) + Duration::from_millis(200), max_idle));
        hb.reset();
        assert!(!hb.is_fresh(None, t0 + Duration::from_secs(6), max_idle));
    }

    #[test]
    fn connect_status_code_is_read() {
        assert_eq!(connect_status_code(&[0x00, 0x04, 0x00, 0x06, 0x08, 0x00]), Some(0));
        assert_eq!(connect_status_code(&[0x00, 0x04, 0x00, 0x06, 0x08, 0x05]), Some(5));
        let minus_one = [0x00, 0x0d, 0x00, 0x06, 0x08, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01];
        assert_eq!(connect_status_code(&minus_one), Some(-1));
        let minus_eleven = [0x00, 0x0b, 0x00, 0x06, 0x08, 0xf5, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01];
        assert_eq!(connect_status_code(&minus_eleven), Some(-11));
        assert_eq!(classify_bytes(&minus_eleven), Some(SppProto::AndroidAuto));
        assert!(is_stray_connect_status(&minus_eleven));
        assert_eq!(connect_status_code(&[0x00, 0x02, 0x00, 0x06]), None);
        assert_eq!(connect_status_code(&[0x00, 0x04, 0x00, 0x06, 0x10, 0x00]), None);
        assert!(connect_status_text(&[0x00, 0x04, 0x00, 0x06, 0x08, 0x05]).contains("did not join"));
    }

    #[test]
    fn stray_connect_status_is_recognised() {
        // WifiConnectStatus as the phone sent it on the EV6 (len 2, id 6, status 0).
        assert!(is_stray_connect_status(&CONNECT_STATUS));
        // The opening messages of a real handshake must still start a session.
        assert!(!is_stray_connect_status(&[0x00, 0x0B, 0x00, 0x05, 0x08, 0x01])); // WifiVersionResponse
        assert!(!is_stray_connect_status(&[0x00, 0x00, 0x00, 0x02])); // WifiInfoRequest
        assert!(!is_stray_connect_status(&INFO_RESPONSE));
        assert!(!is_stray_connect_status(&[0x00, 0x02, 0x00]));
        // In Both mode the stray status classifies as Android Auto, so the guard on that arm catches it.
        assert_eq!(classify_bytes(&CONNECT_STATUS), Some(SppProto::AndroidAuto));
    }

    /// Fake receiver + FIFO with a reader, then run the real session loop with short timings.
    async fn wpp_harness(tag: &str) -> (std::path::PathBuf, tokio::net::UnixListener, String, std::fs::File) {
        use std::os::unix::fs::OpenOptionsExt;
        let dir = std::env::temp_dir().join(format!("aawpp-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("aa.sock");
        let listener = tokio::net::UnixListener::bind(&sock).unwrap();
        let fifo = dir.join("tx");
        let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        // A reader must exist or the session's write-only open fails (that is the point of it).
        let reader = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(&fifo).unwrap();
        (dir, listener, fifo.to_str().unwrap().to_string(), reader)
    }

    fn short_timing() -> WppTiming {
        WppTiming {
            ready: || true,
            network_wait: Duration::from_millis(100),
            network_poll: Duration::from_millis(10),
            overall: Duration::from_millis(300),
            post_info_idle: Duration::from_millis(1500),
        }
    }

    const INFO_RESPONSE: [u8; 8] = [0x00, 0x04, 0x00, 0x03, 0, 0, 0, 0];
    const CONNECT_STATUS: [u8; 6] = [0x00, 0x02, 0x00, 0x06, 0x08, 0x00];

    #[tokio::test]
    async fn wpp_waits_for_connect_status_after_info() {
        let (dir, listener, fifo, _reader) = wpp_harness("late").await;
        let (rx_tx, rx_rx) = mpsc::unbounded_channel();
        let (_shut_tx, shut_rx) = oneshot::channel();
        let (end_tx, mut end_rx) = mpsc::unbounded_channel();
        let sock = dir.join("aa.sock").to_str().unwrap().to_string();
        tokio::spawn(run_session(1, 11, sock, fifo, rx_rx, shut_rx, end_tx, short_timing()));
        let (mut aaw, _) = listener.accept().await.unwrap();
        aaw.write_all(&INFO_RESPONSE).await.unwrap();
        // The phone takes longer than the overall cap to join the AP (8 s on the EV6, scaled down).
        tokio::time::sleep(Duration::from_millis(600)).await;
        rx_tx.send(CONNECT_STATUS.to_vec()).unwrap();
        let mut got = [0u8; 6];
        tokio::time::timeout(Duration::from_secs(2), aaw.read_exact(&mut got)).await.unwrap().unwrap();
        assert_eq!(got, CONNECT_STATUS, "WifiConnectStatus must reach the receiver");
        let end = tokio::time::timeout(Duration::from_secs(2), end_rx.recv()).await.unwrap().unwrap();
        assert!(end.handover_sent);
        assert!(!end.wifi_join_failed);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn wpp_flags_nonzero_connect_status_as_wifi_join_failed() {
        let (dir, listener, fifo, _reader) = wpp_harness("joinfail").await;
        let (rx_tx, rx_rx) = mpsc::unbounded_channel();
        let (_shut_tx, shut_rx) = oneshot::channel();
        let (end_tx, mut end_rx) = mpsc::unbounded_channel();
        let sock = dir.join("aa.sock").to_str().unwrap().to_string();
        tokio::spawn(run_session(4, 13, sock, fifo, rx_rx, shut_rx, end_tx, short_timing()));
        let (mut aaw, _) = listener.accept().await.unwrap();
        aaw.write_all(&INFO_RESPONSE).await.unwrap();
        let minus_eleven = [0x00, 0x0b, 0x00, 0x06, 0x08, 0xf5, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01];
        rx_tx.send(minus_eleven.to_vec()).unwrap();
        let mut got = [0u8; 15];
        tokio::time::timeout(Duration::from_secs(2), aaw.read_exact(&mut got)).await.unwrap().unwrap();
        assert_eq!(got, minus_eleven);
        let end = tokio::time::timeout(Duration::from_secs(2), end_rx.recv()).await.unwrap().unwrap();
        assert!(!end.handover_sent);
        assert!(end.wifi_join_failed);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn wpp_ends_after_quiet_without_connect_status() {
        let (dir, listener, fifo, _reader) = wpp_harness("quiet").await;
        let (_rx_tx, rx_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let (_shut_tx, shut_rx) = oneshot::channel();
        let (end_tx, mut end_rx) = mpsc::unbounded_channel();
        let sock = dir.join("aa.sock").to_str().unwrap().to_string();
        let t0 = std::time::Instant::now();
        tokio::spawn(run_session(2, 11, sock, fifo, rx_rx, shut_rx, end_tx, short_timing()));
        let (mut aaw, _) = listener.accept().await.unwrap();
        aaw.write_all(&INFO_RESPONSE).await.unwrap();
        let end = tokio::time::timeout(Duration::from_secs(4), end_rx.recv()).await.unwrap().unwrap();
        assert!(end.handover_sent);
        let took = t0.elapsed();
        assert!(took >= Duration::from_millis(1400), "ended after {took:?}, before the quiet window");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn wpp_overall_cap_still_ends_a_stalled_exchange() {
        let (dir, listener, fifo, _reader) = wpp_harness("stall").await;
        let (_rx_tx, rx_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let (_shut_tx, shut_rx) = oneshot::channel();
        let (end_tx, mut end_rx) = mpsc::unbounded_channel();
        let sock = dir.join("aa.sock").to_str().unwrap().to_string();
        tokio::spawn(run_session(3, 11, sock, fifo, rx_rx, shut_rx, end_tx, short_timing()));
        let (_aaw, _) = listener.accept().await.unwrap();
        // No WifiInfoResponse ever: the 300 ms cap ends it, with no handover.
        let end = tokio::time::timeout(Duration::from_secs(2), end_rx.recv()).await.unwrap().unwrap();
        assert!(!end.handover_sent);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn wpp_waits_for_the_network() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let ms = Duration::from_millis;
        // Ready at once: no waiting.
        let (_tx, mut rx) = oneshot::channel::<()>();
        assert_eq!(wait_until(|| true, ms(200), ms(5), &mut rx).await, Wait::Ready);
        // The AP comes up on the fourth check: the session proceeds then, not before.
        let n = Arc::new(AtomicUsize::new(0));
        let c = n.clone();
        let (_tx, mut rx) = oneshot::channel::<()>();
        let r = wait_until(move || c.fetch_add(1, Ordering::SeqCst) >= 3, ms(2000), ms(5), &mut rx).await;
        assert_eq!(r, Wait::Ready);
        assert_eq!(n.load(Ordering::SeqCst), 4);
        // Never up: give up instead of starting a WPP that would stall.
        let (_tx, mut rx) = oneshot::channel::<()>();
        assert_eq!(wait_until(|| false, ms(30), ms(5), &mut rx).await, Wait::TimedOut);
        // A newer channel replaces this session while it waits.
        let (tx, mut rx) = oneshot::channel::<()>();
        tx.send(()).unwrap();
        assert_eq!(wait_until(|| false, ms(2000), ms(5), &mut rx).await, Wait::Shutdown);
    }

    #[test]
    fn classify_bytes_identifies_iap2_wpp_and_noise() {
        // iAP2 detect marker
        assert_eq!(classify_bytes(&[0xFF, 0x55, 0x02, 0x00, 0xEE, 0x10]), Some(SppProto::CarPlay));
        // Fragmented iAP2 starting with FF 55
        assert_eq!(classify_bytes(&[0xFF, 0x55, 0x00, 0x10]), Some(SppProto::CarPlay));
        // iAP2 detect marker embedded after prefix
        assert_eq!(
            classify_bytes(&[0x00, 0x01, 0xFF, 0x55, 0x02, 0x00, 0xEE, 0x10]),
            Some(SppProto::CarPlay)
        );

        // Valid WPP messages 1..=7
        for msg_id in 1..=7u8 {
            let frame = [0x00, 0x04, 0x00, msg_id, 0x08, 0x01, 0x10, 0x01];
            assert_eq!(classify_bytes(&frame), Some(SppProto::AndroidAuto));
        }
        // Empty payload WPP frame (e.g. WifiInfoRequest len=0)
        assert_eq!(classify_bytes(&[0x00, 0x00, 0x00, 0x02]), Some(SppProto::AndroidAuto));

        // Random noise / invalid msg_id / length mismatch (mid-stream iAP2 chunk must not match WPP)
        assert_eq!(classify_bytes(&[0x00, 0x02, 0x00, 0x00, 0x01, 0x02]), None);
        assert_eq!(classify_bytes(&[0x00, 0x02, 0x00, 0x08, 0x01, 0x02]), None);
        assert_eq!(classify_bytes(&[0x00, 0x04, 0x00, 0x01, 0x08, 0x01, 0x10, 0x01, 0xFF]), None);
        assert_eq!(classify_bytes(&[0x00, 0x01, 0x00, 0x01, 0x08]), None);
        assert_eq!(classify_bytes(&[0x12, 0x34, 0x56, 0x78]), None);
        assert_eq!(classify_bytes(&[0x01, 0x02]), None);
    }

    #[test]
    fn classify_serial_port_handles_uuids_and_service_names() {
        assert_eq!(
            classify_serial_port(None, Some("4DE17A00-52CB-11E6-BDF4-0800200C9A66"), None),
            Some(SppProto::AndroidAuto)
        );
        assert_eq!(
            classify_serial_port(None, None, Some("669a0c20-0008-f4bd-e611-cb52007ae14d")),
            Some(SppProto::AndroidAuto)
        );
        assert_eq!(
            classify_serial_port(Some("Android Auto"), None, None),
            Some(SppProto::AndroidAuto)
        );
        assert_eq!(
            classify_serial_port(None, Some("00000000-DECA-FADE-DECA-DEAFDECACAFF"), None),
            Some(SppProto::CarPlay)
        );
        assert_eq!(
            classify_serial_port(None, None, Some("00000000-deca-fade-deca-deafdecacafe")),
            Some(SppProto::CarPlay)
        );
        assert_eq!(
            classify_serial_port(None, Some("EC884348-CD41-40A2-9727-575D50BF1FD3"), None),
            Some(SppProto::CarPlay)
        );
        assert_eq!(classify_serial_port(Some("iAP2"), None, None), Some(SppProto::CarPlay));
        assert_eq!(classify_serial_port(Some("CarPlay"), None, None), Some(SppProto::CarPlay));
        assert_eq!(classify_serial_port(Some("HandsFree"), Some("0000111e"), None), None);
    }

    #[test]
    fn extract_mac_and_phone_cache_roundtrip_and_eviction() {
        assert_eq!(extract_mac("aa:bb:cc:dd:ee:ff").as_deref(), Some("AA:BB:CC:DD:EE:FF"));
        assert_eq!(
            extract_mac("/com/lge/car/vbt/dev_58_0f_a5_3f_11_96/serial0").as_deref(),
            Some("58:0F:A5:3F:11:96")
        );
        assert_eq!(extract_mac("11-22-33-44-55-66").as_deref(), Some("11:22:33:44:55:66"));
        assert_eq!(extract_mac("not-a-mac"), None);

        let p = std::env::temp_dir().join(format!("iap2bt-phone-cache-{}", std::process::id()));
        let _ = std::fs::remove_file(&p);
        let path = p.to_str().unwrap();

        let mut cache = PhoneCache::load(path);
        let shared = cache.shared_map();
        cache.record("aa:bb:cc:dd:ee:01", SppProto::CarPlay);
        cache.record("/dev_aa_bb_cc_dd_ee_02", SppProto::AndroidAuto);
        assert_eq!(proto_tag(shared.read().unwrap().get("AA:BB:CC:DD:EE:01").copied()), "ios");
        assert_eq!(proto_tag(shared.read().unwrap().get("AA:BB:CC:DD:EE:02").copied()), "android");
        assert_eq!(proto_tag(None), "unknown");

        let reloaded = PhoneCache::load(path);
        assert_eq!(reloaded.get("AA:BB:CC:DD:EE:01"), Some(SppProto::CarPlay));
        assert_eq!(reloaded.get("AA:BB:CC:DD:EE:02"), Some(SppProto::AndroidAuto));

        // Eviction beyond 32 entries
        let mut cache2 = reloaded;
        for i in 0..40u8 {
            cache2.record(&format!("00:11:22:33:44:{i:02X}"), SppProto::AndroidAuto);
        }
        let reloaded2 = PhoneCache::load(path);
        assert_eq!(reloaded2.get("AA:BB:CC:DD:EE:01"), None);
        assert_eq!(reloaded2.get("00:11:22:33:44:27"), Some(SppProto::AndroidAuto));
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn wpp_tx_log_never_leaks_wifi_info_response_payload() {
        let secret = b"SuperSecretWPA2Passphrase";
        let mut frame = vec![0x00, secret.len() as u8, 0x00, 0x03];
        frame.extend_from_slice(secret);
        let line = format_tx_log(13, &frame);
        assert!(line.contains("WifiInfoResponse"), "line={line}");
        assert!(!line.contains("SuperSecret"), "WPP TX log must never leak PSK: {line}");
        assert!(!line.contains("5375706572"), "WPP TX log must never hex-dump PSK: {line}");
    }

    #[test]
    fn classify_device_attrs_detects_apple_and_android_auto() {
        let hfp = vec!["0000111e-0000-1000-8000-00805f9b34fb".to_string()];
        // Apple Bluetooth SIG Company ID 0x004C
        assert_eq!(classify_device_attrs(&hfp, &[], Some(0x004C), None), Some(SppProto::CarPlay));
        // Apple USB Vendor ID 0x05AC
        assert_eq!(classify_device_attrs(&hfp, &[], Some(0x05AC), None), Some(SppProto::CarPlay));
        // Apple modalias
        assert_eq!(
            classify_device_attrs(&hfp, &[], None, Some("bluetooth:v004Cp6F01d0100")),
            Some(SppProto::CarPlay)
        );
        assert_eq!(
            classify_device_attrs(&hfp, &[], None, Some("usb:v05ACp12A8d0100")),
            Some(SppProto::CarPlay)
        );
        // iAP2 UUID in EIR
        assert_eq!(
            classify_device_attrs(&hfp, &["00000000-DECA-FADE-DECA-DEAFDECACAFE".to_string()], None, None),
            Some(SppProto::CarPlay)
        );
        // Android Auto UUID
        assert_eq!(
            classify_device_attrs(&["669A0C20-0008-F4BD-E611-CB52007AE14D".to_string()], &[], Some(0x00E0), None),
            Some(SppProto::AndroidAuto)
        );
        // Neutral HFP/A2DP UUIDs only -> None
        assert_eq!(classify_device_attrs(&hfp, &[], Some(0x00E0), Some("bluetooth:v00E0p1234")), None);
    }

    #[tokio::test]
    async fn request_ctrl_disconnect_handshakes_and_handles_missing_socket() {
        let missing = std::env::temp_dir().join(format!("iap2bt-missing-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&missing);
        assert!(!request_ctrl_disconnect(missing.to_str().unwrap(), "Test").await);

        let sock_path = std::env::temp_dir().join(format!("iap2bt-ctrl-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&sock_path);
        let listener = tokio::net::UnixListener::bind(&sock_path).expect("bind ctrl sock");
        let srv = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.expect("accept");
            let mut buf = [0u8; 32];
            let n = s.read(&mut buf).await.expect("read");
            assert_eq!(&buf[..n], b"DISCONNECT\n");
            s.write_all(b"OK\n").await.expect("write");
        });

        assert!(request_ctrl_disconnect(sock_path.to_str().unwrap(), "Android Auto").await);
        srv.await.expect("server task");
        let _ = std::fs::remove_file(&sock_path);
    }

    #[tokio::test]
    async fn probe_ctrl_session_alive_parses_alive_and_dead_replies() {
        let missing = std::env::temp_dir().join(format!("iap2bt-probe-miss-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&missing);
        assert_eq!(probe_ctrl_session_alive(missing.to_str().unwrap()).await, None);

        let sock_path = std::env::temp_dir().join(format!("iap2bt-probe-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&sock_path);
        let listener = tokio::net::UnixListener::bind(&sock_path).expect("bind probe sock");
        let srv = tokio::spawn(async move {
            for reply in [&b"ALIVE\n"[..], &b"DEAD\n"[..]] {
                let (mut s, _) = listener.accept().await.expect("accept");
                let mut buf = [0u8; 32];
                let n = s.read(&mut buf).await.expect("read");
                assert_eq!(&buf[..n], b"PROBE\n");
                s.write_all(reply).await.expect("write");
            }
        });

        assert_eq!(probe_ctrl_session_alive(sock_path.to_str().unwrap()).await, Some(true));
        assert_eq!(probe_ctrl_session_alive(sock_path.to_str().unwrap()).await, Some(false));
        srv.await.expect("probe server");
        let _ = std::fs::remove_file(&sock_path);
    }

    // Regression: the phone's first WPP frame must not be lost when the patched vbtd TX thread has
    // not opened its read end of the TX FIFO yet. A write-only O_NONBLOCK open would return ENXIO
    // and drop the frame; the read+write open buffers it for the vbtd reader to drain in order.
}
