// volume.rs - bridges Gen5W_L audio volumes (org.genivi.audiomanager) to CarPlay's volume page.
//
// Reads all 57 MICOM volume steps (0..=45) via GetListMainSourceSoundVolume() on the system D-Bus
// at startup, every 20 s, and whenever com.lge.car.micom.audio emits a signal (coalesced 150 ms for
// physical volume knob turns).
// When commands are enabled (`cmd-all`), phone slider drags are coalesced and applied via
// SetVolumeSource(source, step) with a safety cap of 35/45 (never louder than 35 unless the car is
// already above 35, in which case turning it down still works).
//
// Uses a minimal zero-dependency D-Bus wire client over UnixStream so static musl `iap2vs` needs no
// async runtime or zbus crate.

use serde_json::{Map, Value, json};
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

const AUDIO: &str = "org.genivi.audiomanager";
const AUDIO_PATH: &str = "/org/genivi/audiomanager/commandinterface";
const AUDIO_IF: &str = "org.genivi.audiomanager.commandinterface";

/// MICOM's highest volume step on Gen5W_L (0..=45).
pub const STEPS: u8 = 45;
/// Default phone slider safety cap (35 of 45) so dragging to 100% never blasts full volume.
pub const DEFAULT_CAP: u8 = 35;
const LIST_LEN: usize = 57;

/// (CarPlay gauge key, byte index in MICOM 57-byte list, AudioManager source ID)
pub const KINDS: [(&str, usize, u16); 5] = [
    ("audioVolume", 28, 144),
    ("navVolume", 11, 309),
    ("callVolume", 8, 306),
    ("voiceAssistantVolume", 10, 308),
    ("volume", 28, 144),
];

/// Convert the 57-byte MICOM volume table into 0.0..=1.0 values for `VehicleState::set_gauges`.
pub fn levels(list: &[u8]) -> Map<String, Value> {
    let mut m = Map::new();
    if list.len() < LIST_LEN {
        return m;
    }
    for (name, at, _) in KINDS {
        if list[at] <= STEPS {
            m.insert(name.into(), json!(f64::from(list[at]) / f64::from(STEPS)));
        }
    }
    m
}

/// Map a phone volume write (`0.0..=1.0`) to `(source, step)`, or `None` if unchanged / invalid.
pub fn wanted(name: &str, level: f64, list: &[u8], cap: u8) -> Option<(u16, u8)> {
    let (_, at, kind) = KINDS.into_iter().find(|(n, ..)| *n == name)?;
    let now = *list.get(at).filter(|_| list.len() >= LIST_LEN)?;
    if now > STEPS || !level.is_finite() {
        return None;
    }
    let step = ((level.clamp(0.0, 1.0) * f64::from(STEPS)).round() as u8).min(cap.min(STEPS).max(now));
    (step != now).then_some((kind, step))
}

/// Parse the D-Bus reply body of `GetListMainSourceSoundVolume` -> `(i16, Vec<u8>)` (signature `nay`).
pub fn parse_volume_list_body(sig: &str, body: &[u8]) -> Option<Vec<u8>> {
    if sig == "ay" {
        if body.len() < 4 {
            return None;
        }
        let n = u32::from_le_bytes([body[0], body[1], body[2], body[3]]) as usize;
        return (n >= LIST_LEN && 4 + n <= body.len()).then(|| body[4..4 + n].to_vec());
    }
    // `(i16, ay)` ("nay"), `(u16, ay)` ("qay"), `(i32, ay)` ("iay"), or empty sig:
    // the u32 array length sits at offset 4 (2-byte int + 2-byte pad, or 4-byte int).
    if body.len() < 8 {
        return None;
    }
    let n = u32::from_le_bytes([body[4], body[5], body[6], body[7]]) as usize;
    (n >= LIST_LEN && 8 + n <= body.len()).then(|| body[8..8 + n].to_vec())
}

/// Parse the D-Bus reply body of `SetVolumeSource` -> `(i16,)` (signature `n` or `i`).
pub fn parse_set_reply_body(body: &[u8]) -> Option<i16> {
    if body.len() >= 2 {
        Some(i16::from_le_bytes([body[0], body[1]]))
    } else {
        None
    }
}

#[cfg(unix)]
mod raw_bus {
    use super::{AUDIO, AUDIO_IF, AUDIO_PATH, parse_set_reply_body, parse_volume_list_body};
    use std::io::{self, Read, Write};
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    const SOCKETS: [&str; 2] = ["/run/dbus/system_bus_socket", "/var/run/dbus/system_bus_socket"];

    fn pad(b: &mut Vec<u8>, to: usize) {
        b.resize(b.len().div_ceil(to) * to, 0);
    }

    fn build_msg(serial: u32, fields: &[(u8, &str, &str)], body: &[u8]) -> Vec<u8> {
        let mut m = vec![b'l', 1, 0, 1];
        m.extend((body.len() as u32).to_le_bytes());
        m.extend(serial.to_le_bytes());
        m.extend([0; 4]);
        for (code, sig, text) in fields {
            pad(&mut m, 8);
            m.extend([*code, 1, sig.as_bytes()[0], 0]);
            if *sig == "g" {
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

    pub struct Msg {
        pub kind: u8,
        pub reply_serial: u32,
        pub iface: String,
        pub member: String,
        pub sig: String,
        pub error: String,
        pub body: Vec<u8>,
    }

    pub struct Bus {
        s: UnixStream,
        serial: u32,
    }

    impl Bus {
        pub fn connect_system() -> io::Result<Self> {
            let s = UnixStream::connect(SOCKETS[0]).or_else(|_| UnixStream::connect(SOCKETS[1]))?;
            Self::handshake(s)
        }

        pub fn connect_path(path: &str) -> io::Result<Self> {
            let s = UnixStream::connect(path)?;
            Self::handshake(s)
        }

        fn handshake(mut s: UnixStream) -> io::Result<Self> {
            s.set_read_timeout(Some(Duration::from_secs(3)))?;
            s.set_write_timeout(Some(Duration::from_secs(3)))?;
            let uid: String = unsafe { libc::getuid() }
                .to_string()
                .bytes()
                .map(|b| format!("{b:02x}"))
                .collect();
            s.write_all(format!("\0AUTH EXTERNAL {uid}\r\n").as_bytes())?;
            let mut line = Vec::new();
            while !line.ends_with(b"\r\n") && line.len() < 512 {
                let mut b = [0u8];
                s.read_exact(&mut b)?;
                line.push(b[0]);
            }
            if !line.starts_with(b"OK ") {
                return Err(io::Error::other(format!(
                    "D-Bus auth: {}",
                    String::from_utf8_lossy(&line).trim()
                )));
            }
            s.write_all(b"BEGIN\r\n")?;
            let mut bus = Self { s, serial: 1 };
            let dbus = "org.freedesktop.DBus";
            let _ = bus.call(
                &[
                    (1, "o", "/org/freedesktop/DBus"),
                    (2, "s", dbus),
                    (3, "s", "Hello"),
                    (6, "s", dbus),
                ],
                &[],
                &mut false,
            )?;
            Ok(bus)
        }

        pub fn next_serial(&mut self) -> u32 {
            self.serial = self.serial.wrapping_add(1).max(1);
            self.serial
        }

        pub fn poll_readable(&self, timeout_ms: i32) -> io::Result<bool> {
            let mut pfd = libc::pollfd {
                fd: self.s.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
            if rc < 0 {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::Interrupted {
                    return Ok(false);
                }
                return Err(e);
            }
            Ok(rc > 0 && (pfd.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0)
        }

        pub fn read_msg(&mut self) -> io::Result<Msg> {
            let bad = || io::Error::new(io::ErrorKind::InvalidData, "unreadable D-Bus message");
            let mut head = [0u8; 16];
            self.s.read_exact(&mut head)?;
            let u = |b: &[u8]| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize;
            let (body_len, fields_len) = (u(&head[4..]), u(&head[12..]));
            if head[0] != b'l' || body_len > 1 << 20 || fields_len > 1 << 16 {
                return Err(bad());
            }
            let padded_fields = fields_len.div_ceil(8) * 8;
            let mut rest = vec![0u8; padded_fields + body_len];
            self.s.read_exact(&mut rest)?;
            let mut msg = Msg {
                kind: head[1],
                reply_serial: 0,
                iface: String::new(),
                member: String::new(),
                sig: String::new(),
                error: String::new(),
                body: rest[padded_fields..].to_vec(),
            };
            let mut at = 0usize;
            while at < fields_len {
                let kind = *rest.get(at + 2).ok_or_else(bad)?;
                let code = rest[at];
                let end = match kind {
                    b'u' => {
                        let v = rest.get(at + 4..at + 8).ok_or_else(bad)?;
                        if code == 5 {
                            msg.reply_serial = u(v) as u32;
                        }
                        at + 8
                    }
                    b's' | b'o' => {
                        let n = u(rest.get(at + 4..at + 8).ok_or_else(bad)?);
                        let text = String::from_utf8_lossy(
                            rest.get(at + 8..at + 8 + n).ok_or_else(bad)?,
                        )
                        .into_owned();
                        match code {
                            2 => msg.iface = text,
                            3 => msg.member = text,
                            4 => msg.error = text,
                            _ => {}
                        }
                        at + 8 + n + 1
                    }
                    b'g' => {
                        let n = usize::from(*rest.get(at + 4).ok_or_else(bad)?);
                        let text = String::from_utf8_lossy(
                            rest.get(at + 5..at + 5 + n).ok_or_else(bad)?,
                        )
                        .into_owned();
                        if code == 8 {
                            msg.sig = text;
                        }
                        at + 5 + n + 1
                    }
                    _ => {
                        // Skip unknown header fields safely if we cannot parse them
                        break;
                    }
                };
                at = end.div_ceil(8) * 8;
            }
            Ok(msg)
        }

        pub fn call(
            &mut self,
            fields: &[(u8, &str, &str)],
            body: &[u8],
            saw_audio_sig: &mut bool,
        ) -> io::Result<Msg> {
            let serial = self.next_serial();
            self.s.write_all(&build_msg(serial, fields, body))?;
            for _ in 0..128 {
                let m = self.read_msg()?;
                if m.kind == 4 && m.iface == "com.lge.car.micom.audio" {
                    *saw_audio_sig = true;
                }
                if m.kind == 2 && m.reply_serial == serial {
                    return Ok(m);
                }
                if m.kind == 3 && m.reply_serial == serial {
                    return Err(io::Error::other(m.error));
                }
            }
            Err(io::Error::other("no D-Bus reply within 128 messages"))
        }

        pub fn add_audio_match(&mut self) -> io::Result<()> {
            let rule = "type='signal',interface='com.lge.car.micom.audio'";
            let mut body = (rule.len() as u32).to_le_bytes().to_vec();
            body.extend_from_slice(rule.as_bytes());
            body.push(0);
            let dbus = "org.freedesktop.DBus";
            let mut sig = false;
            self.call(
                &[
                    (1, "o", "/org/freedesktop/DBus"),
                    (2, "s", dbus),
                    (3, "s", "AddMatch"),
                    (6, "s", dbus),
                    (8, "g", "s"),
                ],
                &body,
                &mut sig,
            )
            .map(|_| ())
        }

        pub fn read_volumes(&mut self, saw_audio_sig: &mut bool) -> io::Result<Option<Vec<u8>>> {
            let m = self.call(
                &[
                    (1, "o", AUDIO_PATH),
                    (2, "s", AUDIO_IF),
                    (3, "s", "GetListMainSourceSoundVolume"),
                    (6, "s", AUDIO),
                ],
                &[],
                saw_audio_sig,
            )?;
            Ok(parse_volume_list_body(&m.sig, &m.body))
        }

        pub fn set_volume(
            &mut self,
            source: u16,
            step: u8,
            saw_audio_sig: &mut bool,
        ) -> io::Result<i16> {
            let mut body = Vec::with_capacity(4);
            body.extend_from_slice(&source.to_le_bytes());
            body.extend_from_slice(&i16::from(step).to_le_bytes());
            let m = self.call(
                &[
                    (1, "o", AUDIO_PATH),
                    (2, "s", AUDIO_IF),
                    (3, "s", "SetVolumeSource"),
                    (6, "s", AUDIO),
                    (8, "g", "qn"),
                ],
                &body,
                saw_audio_sig,
            )?;
            Ok(parse_set_reply_body(&m.body).unwrap_or(0))
        }
    }

    /// Ask Gen5W_L ApplicationManager on the session bus to show the OEM Home Screen
    /// (`request(304, 110, 30, 1, 0)` on `/transition`).
    pub fn request_home_screen() -> Result<(), String> {
        let env_addr = std::env::var("DBUS_SESSION_BUS_ADDRESS")
            .ok()
            .filter(|v| !v.is_empty())
            .or_else(|| {
                std::fs::read_to_string("/tmp/session_appmgr.env")
                    .ok()?
                    .lines()
                    .find_map(|l| {
                        l.trim()
                            .strip_prefix("export ")
                            .unwrap_or(l.trim())
                            .strip_prefix("DBUS_SESSION_BUS_ADDRESS=")
                            .map(|v| v.trim_matches(['\'', '"']).to_string())
                    })
            })
            .unwrap_or_default();

        // Direct Unix socket path if `unix:path=/...`
        if let Some(sock_path) = env_addr
            .strip_prefix("unix:path=")
            .map(|p| p.split(',').next().unwrap_or(p))
            .filter(|p| !p.is_empty())
            && let Ok(mut bus) = Bus::connect_path(sock_path)
        {
            let mut body = Vec::with_capacity(20);
            for v in [304i32, 110, 30, 1, 0] {
                body.extend_from_slice(&v.to_le_bytes());
            }
            let mut sig = false;
            if bus
                .call(
                    &[
                        (1, "o", "/transition"),
                        (2, "s", "com.lge.avn.appmanager.screentransition"),
                        (3, "s", "request"),
                        (6, "s", "com.lge.hyundai.avn.appmanager"),
                        (8, "g", "iiiii"),
                    ],
                    &body,
                    &mut sig,
                )
                .is_ok()
            {
                return Ok(());
            }
        }

        // Fallback to unit's `dbus-send` (supports `unix:abstract=...` too)
        let mut cmd = std::process::Command::new("dbus-send");
        if !env_addr.is_empty() {
            cmd.env("DBUS_SESSION_BUS_ADDRESS", &env_addr);
        }
        let out = cmd
            .args([
                "--session",
                "--print-reply",
                "--reply-timeout=2500",
                "--dest=com.lge.hyundai.avn.appmanager",
                "/transition",
                "com.lge.avn.appmanager.screentransition.request",
                "int32:304",
                "int32:110",
                "int32:30",
                "int32:1",
                "int32:0",
            ])
            .output()
            .map_err(|e| format!("dbus-send: {e}"))?;
        if out.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
        }
    }
}

#[cfg(unix)]
pub fn request_home_screen() -> Result<(), String> {
    raw_bus::request_home_screen()
}

#[cfg(not(unix))]
pub fn request_home_screen() -> Result<(), String> {
    Err("unsupported platform".into())
}

#[cfg(target_os = "linux")]
macro_rules! vol_log {
    ($($a:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout().lock(), $($a)*);
    }};
}

/// Background worker watching `org.genivi.audiomanager` volumes and applying coalesced slider writes.
#[cfg(target_os = "linux")]
pub fn watch(on_list: impl Fn(Vec<u8>) + Send + 'static, set_rx: Receiver<(u16, u8)>) {
    std::thread::spawn(move || {
        let mut logged_err = false;
        let mut last_vol_err = String::new();
        loop {
            let mut bus = match raw_bus::Bus::connect_system() {
                Ok(b) => {
                    logged_err = false;
                    b
                }
                Err(e) => {
                    if !logged_err {
                        logged_err = true;
                        vol_log!("[iap2vs] volume: system D-Bus unavailable ({e}) - retrying");
                    }
                    std::thread::sleep(Duration::from_secs(5));
                    continue;
                }
            };
            if let Err(e) = bus.add_audio_match() {
                vol_log!("[iap2vs] volume: AddMatch failed ({e}) - polling every 20 s");
            }
            let mut last: Option<Vec<u8>> = None;
            let mut next_poll = Instant::now();
            let mut signal_due: Option<Instant> = None;
            let mut failed = 0u32;

            loop {
                let mut need_read = Instant::now() >= next_poll;

                // Drain and coalesce any pending phone volume slider writes
                if let Ok(first) = set_rx.try_recv() {
                    let mut asked = vec![first];
                    while let Ok(more) = set_rx.try_recv() {
                        asked.retain(|(k, _)| *k != more.0);
                        asked.push(more);
                    }
                    let mut saw_sig = false;
                    let mut broke = false;
                    for (kind, step) in asked {
                        if !KINDS.iter().any(|(_, _, k)| *k == kind) || step > STEPS {
                            continue;
                        }
                        match bus.set_volume(kind, step, &mut saw_sig) {
                            Ok(0) => vol_log!(
                                "[iap2vs] volume: source {kind} (0x{:02x}) -> step {step} (taken)",
                                kind & 0xff
                            ),
                            Ok(rc) => vol_log!(
                                "[iap2vs] volume: source {kind} -> step {step} REFUSED ({rc})"
                            ),
                            Err(e) => {
                                vol_log!("[iap2vs] volume: SetVolumeSource error: {e}");
                                broke = true;
                                break;
                            }
                        }
                    }
                    if broke {
                        break;
                    }
                    if saw_sig {
                        signal_due = Some(Instant::now() + Duration::from_millis(150));
                    }
                    std::thread::sleep(Duration::from_millis(80));
                    need_read = true;
                }

                if signal_due.is_some_and(|t| Instant::now() >= t) {
                    signal_due = None;
                    need_read = true;
                }

                if need_read {
                    let mut saw_sig = false;
                    match bus.read_volumes(&mut saw_sig) {
                        Ok(Some(list)) => {
                            failed = 0;
                            last_vol_err.clear();
                            if last.as_ref() != Some(&list) {
                                on_list(list.clone());
                                last = Some(list);
                            }
                        }
                        Ok(None) => {
                            failed += 1;
                            if failed == 1 {
                                vol_log!("[iap2vs] volume: AudioManager returned no 57-byte volume list");
                            }
                        }
                        Err(e) => {
                            let msg = e.to_string();
                            if msg != last_vol_err {
                                last_vol_err = msg;
                                vol_log!("[iap2vs] volume: GetListMainSourceSoundVolume error ({e}) - reconnecting");
                            }
                            break;
                        }
                    }
                    if saw_sig {
                        signal_due = Some(Instant::now() + Duration::from_millis(150));
                    }
                    next_poll = Instant::now() + Duration::from_secs(20);
                }

                // Poll D-Bus socket briefly (50 ms) so incoming micom signals AND phone writes stay responsive
                match bus.poll_readable(50) {
                    Ok(true) => match bus.read_msg() {
                        Ok(m) => {
                            if m.kind == 4 && m.iface == "com.lge.car.micom.audio" {
                                signal_due = Some(Instant::now() + Duration::from_millis(150));
                            }
                        }
                        Err(_) => break,
                    },
                    Ok(false) => {}
                    Err(_) => break,
                }
            }
            std::thread::sleep(Duration::from_secs(2));
        }
    });
}

#[cfg(not(target_os = "linux"))]
pub fn watch(_on_list: impl Fn(Vec<u8>) + Send + 'static, _set_rx: Receiver<(u16, u8)>) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_car_volumes() -> Vec<u8> {
        "0f 0f 25 1b 1e 00 25 1e 25 1b 0f 0f 0f 00 00 00 0f 0f 1b 00 00 00 00 0a 00 04 0a 00 04 04 00 00 00 03 15 02 0f 00 00 04 04 0a 04 04 04 04 00 00 0f 04 25 1b 1b 04 02 0f 1b"
            .split_whitespace()
            .map(|b| u8::from_str_radix(b, 16).unwrap())
            .collect()
    }

    #[test]
    fn levels_decode_57_byte_table() {
        let list = sample_car_volumes();
        assert_eq!(list.len(), 57);
        let l = levels(&list);
        let step = |k: &str| (l[k].as_f64().unwrap() * 45.0).round() as u8;
        assert_eq!(
            (
                step("callVolume"),
                step("voiceAssistantVolume"),
                step("navVolume"),
                step("audioVolume"),
                step("volume"),
            ),
            (37, 15, 15, 4, 4)
        );
        assert!(levels(&list[..40]).is_empty());
    }

    #[test]
    fn wanted_respects_safety_cap_and_existing_louder_step() {
        let list = sample_car_volumes();
        assert_eq!(wanted("audioVolume", 1.0 / 3.0, &list, 35), Some((144, 15)));
        assert_eq!(wanted("volume", 0.0, &list, 35), Some((144, 0)));
        assert_eq!(wanted("audioVolume", 4.0 / 45.0, &list, 35), None);
        // Capped at 35/45 when dragging to 100%
        assert_eq!(wanted("navVolume", 1.0, &list, 35), Some((309, 35)));
        // Call volume is already 37 (> 35): 100% leaves it alone, 50% turns it down to 23
        assert_eq!(wanted("callVolume", 1.0, &list, 35), None);
        assert_eq!(wanted("callVolume", 0.5, &list, 35), Some((306, 23)));
        assert_eq!(wanted("voiceAssistantVolume", 0.4, &list, 35), Some((308, 18)));
        assert_eq!(wanted("unknown", 1.0, &list, 35), None);
        assert_eq!(wanted("audioVolume", f64::NAN, &list, 35), None);
    }

    #[test]
    fn parse_dbus_volume_reply_bodies() {
        let list = sample_car_volumes();
        // `(i16, ay)` -> "nay": i16(0), 2 pad bytes, u32(57), 57 bytes
        let mut nay = vec![0, 0, 0, 0];
        nay.extend_from_slice(&(57u32).to_le_bytes());
        nay.extend_from_slice(&list);
        assert_eq!(parse_volume_list_body("nay", &nay), Some(list.clone()));
        assert_eq!(parse_volume_list_body("", &nay), Some(list.clone()));

        // `"ay"`: u32(57), 57 bytes
        let mut ay = (57u32).to_le_bytes().to_vec();
        ay.extend_from_slice(&list);
        assert_eq!(parse_volume_list_body("ay", &ay), Some(list));
        assert_eq!(parse_set_reply_body(&0i16.to_le_bytes()), Some(0));
        assert_eq!(parse_set_reply_body(&8i16.to_le_bytes()), Some(8));
    }
}
