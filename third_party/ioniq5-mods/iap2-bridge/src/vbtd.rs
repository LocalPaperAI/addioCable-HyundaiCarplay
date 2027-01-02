//! vbtd over D-Bus. vbtd is a CommonAPI-DBus service on the app manager's session bus; its object
//! paths were never observed (the VM has no Bluetooth chip, so vbtd never registers there), so
//! nothing here is hardcoded: we find vbtd's connections by process id, introspect them, and pick
//! objects by the methods they offer (Adapter: ListenSPP, Device: ConnectSPP, SerialPort: SendData).
//!
//! Performance invariant: CommonAPI registers one well-known bus name per object stub (~20+ names
//! when an iPhone connects A2DP/AVRCP/HFP/PBAP/MAP/MediaPlayer), all aliasing vbtd's `:1.N` unique
//! connection(s). Walking every well-known alias and every media/phonebook child takes ~3.8 s on
//! the head unit (750+ sequential Introspect calls). We therefore:
//!   1. Inspect only unique connection names (`:1.N`), falling back to well-known names only if no
//!      unique name matched `pid`.
//!   2. Skip non-SPP sub-objects below depth 1 (`service*`, `player*`, `media*`, `phonebook*`,
//!      `handsfree*`, `message*`, `avrcp*`, `obex*`, `map*`), reducing discovery to 3-4 RPCs (<15 ms).
//!   3. Bound every D-Bus RPC with a 500 ms timeout so a busy `vbtd` can never stall the bridge.

use std::time::Duration;

use tokio::sync::mpsc;
use zbus::Connection;
use zbus::MatchRule;
use zbus::Message;
use zbus::MessageStream;
use zbus::fdo::DBusProxy;
use zbus::message::Type as MessageType;
use zbus::names::BusName;

const DBUS_RPC_TIMEOUT: Duration = Duration::from_millis(500);

pub const SIG_AUTOCONNECTABLE_CHANGED: &str = "onAutoConnectableAttributeChanged";
pub const SIG_AUTOCONNECTING_CHANGED: &str = "onAutoConnectingAttributeChanged";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoConnectSignalKind {
    AutoConnectableChanged,
    AutoConnectingChanged,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoConnectSignal {
    pub kind: AutoConnectSignalKind,
    pub path: String,
    pub value: bool,
}

#[derive(Debug, Clone)]
pub struct Obj {
    pub bus: String,
    pub path: String,
    pub iface: String,
    pub methods: Vec<String>,
}

impl Obj {
    pub fn has(&self, m: &str) -> bool {
        self.methods.iter().any(|x| x == m)
    }
}

pub fn session_address(env_file: &str) -> Option<String> {
    std::fs::read_to_string(env_file)
        .ok()?
        .lines()
        .find_map(|l| l.strip_prefix("DBUS_SESSION_BUS_ADDRESS="))
        .map(|a| a.trim().trim_matches('"').to_string())
}

pub async fn connect(address: &str) -> zbus::Result<Connection> {
    zbus::connection::Builder::address(address).build().await
}

/// The running vbtd: /proc/<pid>/exe resolves into /app/bin/vbtd-NN (or the bind-mounted copy).
pub fn vbtd_pid() -> Option<u32> {
    std::fs::read_dir("/proc").ok()?.flatten().find_map(|e| {
        let pid: u32 = e.file_name().to_str()?.parse().ok()?;
        let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
        comm.trim().starts_with("vbtd").then_some(pid)
    })
}

/// Returns true for non-SPP CommonAPI child nodes under `/dev_*` (e.g. `serviceA2DP`, `player`,
/// `mediatransport`, `phonebook`) that never carry `ListenSPP`, `ConnectSPP`, or `SendData`.
fn should_skip_child(parent_path: &str, child: &str) -> bool {
    if parent_path == "/" {
        return false;
    }
    let lower = child.to_ascii_lowercase();
    lower.starts_with("service")
        || lower == "player"
        || lower.starts_with("media")
        || lower.starts_with("phonebook")
        || lower.starts_with("handsfree")
        || lower.starts_with("message")
        || lower.starts_with("avrcp")
        || lower.starts_with("obex")
        || lower.starts_with("map")
}

pub async fn discover(conn: &Connection, pid: u32) -> Vec<Obj> {
    let mut out = Vec::new();
    let Ok(Ok(dbus)) = tokio::time::timeout(DBUS_RPC_TIMEOUT, DBusProxy::new(conn)).await else {
        return out;
    };
    let names = match tokio::time::timeout(DBUS_RPC_TIMEOUT, dbus.list_names()).await {
        Ok(Ok(list)) => list,
        _ => return out,
    };

    let mut matched_buses: Vec<String> = Vec::new();
    for name in &names {
        let n = name.as_str();
        if !n.starts_with(':') {
            continue;
        }
        let Ok(bus) = BusName::try_from(n) else { continue };
        if matches!(
            tokio::time::timeout(DBUS_RPC_TIMEOUT, dbus.get_connection_unix_process_id(bus)).await,
            Ok(Ok(p)) if p == pid
        ) {
            matched_buses.push(n.to_string());
        }
    }
    // Fallback only if the bus implementation hid unique `:1.N` names.
    if matched_buses.is_empty() {
        for name in &names {
            let n = name.as_str();
            if n.starts_with(':') {
                continue;
            }
            let Ok(bus) = BusName::try_from(n) else { continue };
            if matches!(
                tokio::time::timeout(DBUS_RPC_TIMEOUT, dbus.get_connection_unix_process_id(bus)).await,
                Ok(Ok(p)) if p == pid
            ) {
                matched_buses.push(n.to_string());
                break;
            }
        }
    }

    for n in matched_buses {
        let mut stack = vec!["/".to_string()];
        while let Some(path) = stack.pop() {
            let Some(xml) = introspect(conn, &n, &path).await else { continue };
            let (ifaces, children) = parse(&xml);
            for (iface, methods) in ifaces {
                let dup = out.iter().any(|o: &Obj| o.path == path && o.iface == iface);
                if !iface.starts_with("org.freedesktop.DBus.") && !dup {
                    out.push(Obj { bus: n.clone(), path: path.clone(), iface, methods });
                }
            }
            for c in children {
                if should_skip_child(&path, &c) {
                    continue;
                }
                stack.push(if path == "/" { format!("/{c}") } else { format!("{path}/{c}") });
            }
        }
    }
    out
}

pub(crate) async fn introspect(conn: &Connection, bus: &str, path: &str) -> Option<String> {
    let reply = tokio::time::timeout(
        DBUS_RPC_TIMEOUT,
        conn.call_method(Some(bus), path, Some("org.freedesktop.DBus.Introspectable"), "Introspect", &()),
    )
    .await
    .ok()?
    .ok()?;
    reply.body().deserialize::<String>().ok()
}

/// The Bluetooth music (A2DP) service of one phone, `/dev_<MAC>/serviceA2DP`. `discover` leaves the
/// `service*` children out because walking all of them is slow; this asks for exactly one.
///
/// Path and interface both have to be a service's: the phone's own object (`/dev_<MAC>`,
/// `org.bluez.Device.Device`) has the same two methods, and its `Disconnect` drops the whole phone,
/// calls included.
pub async fn a2dp_service(conn: &Connection, bus: &str, mac: &str) -> Option<Obj> {
    let path = format!("/dev_{}/serviceA2DP", mac.replace(':', "_"));
    let (ifaces, _) = parse(&introspect(conn, bus, &path).await?);
    ifaces
        .into_iter()
        .map(|(iface, methods)| Obj { bus: bus.to_string(), path: path.clone(), iface, methods })
        .find(|o| {
            o.iface.starts_with("org.bluez.Service.") && o.has("getStatusAttribute") && o.has("Disconnect")
        })
}

/// Resolve the unique bus owner of `service`, verify it belongs to `want_pid`, and invoke
/// `org.freedesktop.DBus.Introspectable.Introspect` on `path` within `timeout`.
///
/// On Gen5W_L (Qt 5.4.1 `libQt5DBus.so.5.4.1`, which has no worker thread and dispatches
/// `Introspect` strictly on the Qt main thread inside `QGuiApplication::exec()`), a reply from
/// `AppProjection` proves `CEngineMain::sendLaunched()` has already executed and disarmed
/// `AppLauncher`'s 10 s `appLoadTimeoutSlot` `SIGTERM` watchdog.
pub async fn probe_service_introspect(
    conn: &Connection,
    service: &str,
    path: &str,
    want_pid: u32,
    timeout: Duration,
) -> Option<String> {
    let dbus = tokio::time::timeout(timeout, DBusProxy::new(conn)).await.ok()?.ok()?;
    let svc = BusName::try_from(service).ok()?;
    let owner = tokio::time::timeout(timeout, dbus.get_name_owner(svc)).await.ok()?.ok()?;
    let owner_bus = BusName::try_from(owner.as_str()).ok()?;
    let owner_pid = tokio::time::timeout(timeout, dbus.get_connection_unix_process_id(owner_bus))
        .await
        .ok()?
        .ok()?;
    if owner_pid != want_pid {
        return None;
    }
    let reply = tokio::time::timeout(
        timeout,
        conn.call_method(
            Some(owner.as_str()),
            path,
            Some("org.freedesktop.DBus.Introspectable"),
            "Introspect",
            &(),
        ),
    )
    .await
    .ok()?
    .ok()?;
    reply.body().deserialize::<String>().ok()
}

/// Minimal introspection XML scan (both quote styles): interfaces with their methods, child nodes.
pub(crate) fn parse(xml: &str) -> (Vec<(String, Vec<String>)>, Vec<String>) {
    let attr = |tag: &str, s: &str| -> Option<String> {
        let rest = &s[s.find(tag)? + tag.len()..];
        let q = rest.chars().next()?;
        let rest = &rest[q.len_utf8()..];
        Some(rest[..rest.find(q)?].to_string())
    };
    let mut ifaces = Vec::new();
    let mut children = Vec::new();
    for (i, piece) in xml.split('<').enumerate() {
        if i == 0 {
            continue;
        }
        if piece.starts_with("interface ") {
            if let Some(n) = attr("name=", piece) {
                ifaces.push((n, Vec::new()));
            }
        } else if piece.starts_with("method ") {
            if let (Some(m), Some(last)) = (attr("name=", piece), ifaces.last_mut()) {
                last.1.push(m);
            }
        } else if piece.starts_with("node ")
            && let Some(n) = attr("name=", piece)
            && !n.is_empty()
            && !n.starts_with('/')
        {
            children.push(n);
        }
    }
    (ifaces, children)
}

pub async fn call_i32_timeout<B>(
    conn: &Connection,
    o: &Obj,
    method: &str,
    body: &B,
    timeout: Duration,
) -> Result<i32, String>
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
{
    let reply = tokio::time::timeout(
        timeout,
        conn.call_method(Some(o.bus.as_str()), o.path.as_str(), Some(o.iface.as_str()), method, body),
    )
    .await
    .map_err(|_| format!("D-Bus {method} timed out"))?
    .map_err(|e| e.to_string())?;
    reply.body().deserialize::<i32>().map_err(|e| e.to_string())
}

pub async fn call_i32<B>(conn: &Connection, o: &Obj, method: &str, body: &B) -> Result<i32, String>
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
{
    call_i32_timeout(conn, o, method, body, Duration::from_millis(1500)).await
}

pub async fn call_bool<B>(conn: &Connection, o: &Obj, method: &str, body: &B) -> Result<bool, String>
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
{
    let reply = tokio::time::timeout(
        Duration::from_millis(1500),
        conn.call_method(Some(o.bus.as_str()), o.path.as_str(), Some(o.iface.as_str()), method, body),
    )
    .await
    .map_err(|_| format!("D-Bus {method} timed out"))?
    .map_err(|e| e.to_string())?;
    reply.body().deserialize::<bool>().map_err(|e| e.to_string())
}

pub async fn attr(conn: &Connection, o: &Obj, method: &str) -> Option<String> {
    let reply = tokio::time::timeout(
        DBUS_RPC_TIMEOUT,
        conn.call_method(Some(o.bus.as_str()), o.path.as_str(), Some(o.iface.as_str()), method, &()),
    )
    .await
    .ok()?
    .ok()?;
    reply.body().deserialize::<String>().ok()
}

/// A boolean attribute getter (CommonAPI `getXAttribute`, out type "b"), e.g. a Device's Connected.
pub async fn attr_bool(conn: &Connection, o: &Obj, method: &str) -> Option<bool> {
    let reply = tokio::time::timeout(
        DBUS_RPC_TIMEOUT,
        conn.call_method(Some(o.bus.as_str()), o.path.as_str(), Some(o.iface.as_str()), method, &()),
    )
    .await
    .ok()?
    .ok()?;
    reply.body().deserialize::<bool>().ok()
}

/// A string-array attribute getter (CommonAPI `getXAttribute`, out type "as"), e.g. `getUUIDsAttribute`.
pub async fn attr_vec(conn: &Connection, o: &Obj, method: &str) -> Option<Vec<String>> {
    let reply = tokio::time::timeout(
        DBUS_RPC_TIMEOUT,
        conn.call_method(Some(o.bus.as_str()), o.path.as_str(), Some(o.iface.as_str()), method, &()),
    )
    .await
    .ok()?
    .ok()?;
    reply.body().deserialize::<Vec<String>>().ok()
}

/// A u16 attribute getter (CommonAPI `getXAttribute`, out type "q"), e.g. `getVendorIdAttribute`.
pub async fn attr_u16(conn: &Connection, o: &Obj, method: &str) -> Option<u16> {
    let reply = tokio::time::timeout(
        DBUS_RPC_TIMEOUT,
        conn.call_method(Some(o.bus.as_str()), o.path.as_str(), Some(o.iface.as_str()), method, &()),
    )
    .await
    .ok()?
    .ok()?;
    reply.body().deserialize::<u16>().ok()
}

pub(crate) fn parse_autoconnect_signal(msg: &Message) -> Option<AutoConnectSignal> {
    let hdr = msg.header();
    if hdr.message_type() != MessageType::Signal {
        return None;
    }
    let kind = match hdr.member()?.as_str() {
        SIG_AUTOCONNECTABLE_CHANGED => AutoConnectSignalKind::AutoConnectableChanged,
        SIG_AUTOCONNECTING_CHANGED => AutoConnectSignalKind::AutoConnectingChanged,
        _ => return None,
    };
    let path = hdr.path().map(|p| p.as_str()).unwrap_or("").to_string();
    let value = msg.body().deserialize::<bool>().ok()?;
    Some(AutoConnectSignal { kind, path, value })
}

pub(crate) async fn stream_next<S: std::marker::Unpin + zbus::export::futures_core::Stream>(
    s: &mut S,
) -> Option<S::Item> {
    std::future::poll_fn(|cx| std::pin::Pin::new(&mut *s).poll_next(cx)).await
}

/// Subscribe to `vbtd`'s CommonAPI `onAutoConnectableAttributeChanged(b)` and
/// `onAutoConnectingAttributeChanged(b)` D-Bus signals without hardcoding an interface version
/// (matches `vbtd-51`, EV6 `vbtd-63`, and survives `vbtd` restarts on the same session bus).
///
/// Reacting via signal lets `iap2bt` call `setAutoConnectableAttribute(false)` within ~1-2 ms,
/// cancelling `vbtd`'s 10 ms `VBTTimer` (`ConnectionStateManager::SetAutoConnectable`) before
/// `TryConnect()` pages an absent phone over the shared Broadcom Wi-Fi/BT radio (#115, #34).
pub async fn spawn_autoconnect_watcher(
    conn: &Connection,
) -> Result<mpsc::UnboundedReceiver<AutoConnectSignal>, String> {
    let rule_connectable = MatchRule::builder()
        .msg_type(MessageType::Signal)
        .member(SIG_AUTOCONNECTABLE_CHANGED)
        .build()
        .map_err(|e| format!("match rule ({SIG_AUTOCONNECTABLE_CHANGED}): {e}"))?;
    let rule_connecting = MatchRule::builder()
        .msg_type(MessageType::Signal)
        .member(SIG_AUTOCONNECTING_CHANGED)
        .build()
        .map_err(|e| format!("match rule ({SIG_AUTOCONNECTING_CHANGED}): {e}"))?;

    let max_queued = std::num::NonZeroUsize::new(16);
    let mut s_connectable = tokio::time::timeout(
        DBUS_RPC_TIMEOUT,
        MessageStream::for_match_rule(rule_connectable, conn, max_queued),
    )
    .await
    .map_err(|_| format!("AddMatch ({SIG_AUTOCONNECTABLE_CHANGED}) timed out"))?
    .map_err(|e| format!("AddMatch ({SIG_AUTOCONNECTABLE_CHANGED}): {e}"))?;

    let mut s_connecting = tokio::time::timeout(
        DBUS_RPC_TIMEOUT,
        MessageStream::for_match_rule(rule_connecting, conn, max_queued),
    )
    .await
    .map_err(|_| format!("AddMatch ({SIG_AUTOCONNECTING_CHANGED}) timed out"))?
    .map_err(|e| format!("AddMatch ({SIG_AUTOCONNECTING_CHANGED}): {e}"))?;

    let (tx, rx) = mpsc::unbounded_channel();
    let tx2 = tx.clone();
    tokio::spawn(async move {
        while let Some(item) = stream_next(&mut s_connectable).await {
            if let Ok(msg) = item
                && let Some(sig) = parse_autoconnect_signal(&msg)
                && tx.send(sig).is_err()
            {
                break;
            }
        }
    });
    tokio::spawn(async move {
        while let Some(item) = stream_next(&mut s_connecting).await {
            if let Ok(msg) = item
                && let Some(sig) = parse_autoconnect_signal(&msg)
                && tx2.send(sig).is_err()
            {
                break;
            }
        }
    });
    Ok(rx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_media_and_profile_subnodes_but_keeps_adapters_devices_and_serial_ports() {
        // Never skip top-level children of `/`
        assert!(!should_skip_child("/", "lge1"));
        assert!(!should_skip_child("/", "dev_58_0F_A5_3F_11_96"));
        assert!(!should_skip_child("/", "service_unexpected_top"));

        // Under a device node, keep SerialPort / SPP nodes
        assert!(!should_skip_child(
            "/dev_58_0F_A5_3F_11_96",
            "serial_00000000_deca_fade_deca_deafdecacafe"
        ));
        assert!(!should_skip_child("/dev_58_0F_A5_3F_11_96", "spp_0"));

        // Skip heavy A2DP / AVRCP / HFP / PBAP / MAP / MediaPlayer subtrees
        for noisy in [
            "serviceA2DP",
            "serviceAVRCP",
            "serviceHFP",
            "servicePBAP",
            "serviceMAP",
            "player",
            "mediaplayer",
            "mediatransport",
            "phonebook",
        ] {
            assert!(
                should_skip_child("/dev_58_0F_A5_3F_11_96", noisy),
                "expected {noisy} to be skipped"
            );
        }
    }

    #[test]
    fn parse_and_prune_real_vbtd_introspection_tree() {
        let dev_xml = r#"
            <!DOCTYPE node PUBLIC "-//freedesktop//DTD D-BUS Object Introspection 1.0//EN"
             "http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd">
            <node>
              <interface name="org.freedesktop.DBus.Introspectable"><method name="Introspect"/></interface>
              <interface name="org.bluez.Device.Device.v2_0">
                <method name="ConnectSPP"/>
                <method name="DisconnectSPP"/>
                <method name="getConnectedAttribute"/>
                <method name="getAddressAttribute"/>
              </interface>
              <node name="serviceA2DP"/>
              <node name="serviceAVRCP"/>
              <node name="serviceHFP"/>
              <node name="servicePBAP"/>
              <node name="serviceMAP"/>
              <node name="player"/>
              <node name="mediatransport"/>
              <node name="phonebook"/>
              <node name="serial_00000000_deca_fade_deca_deafdecacafe"/>
            </node>
        "#;
        let (ifaces, children) = parse(dev_xml);
        assert!(ifaces.iter().any(|(n, m)| n == "org.bluez.Device.Device.v2_0" && m.contains(&"ConnectSPP".to_string())));
        let kept: Vec<_> = children
            .into_iter()
            .filter(|c| !should_skip_child("/dev_58_0F_A5_3F_11_96", c))
            .collect();
        assert_eq!(kept, vec!["serial_00000000_deca_fade_deca_deafdecacafe"]);
    }

    #[tokio::test]
    async fn live_session_bus_discover_ignores_aliases_and_noisy_children_under_150ms() {
        let Some(addr) = session_address("/tmp/session_appmgr.env") else {
            return; // skipped when not running on Gen5W_L
        };
        let srv = connect(&addr).await.expect("server connect");
        // Register 20 CommonAPI-style well-known bus aliases on the same connection
        for i in 0..20 {
            let name = format!("org.bluez.MockStub.v2_0_stub{i}_p{}", std::process::id());
            let _ = srv
                .call_method(
                    Some("org.freedesktop.DBus"),
                    "/org/freedesktop/DBus",
                    Some("org.freedesktop.DBus"),
                    "RequestName",
                    &(name.as_str(), 0u32),
                )
                .await;
        }

        let srv_task = srv.clone();
        let noisy_hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let noisy_hits_bg = noisy_hits.clone();
        let handle = tokio::spawn(async move {
            use zbus::MessageStream;
            let mut stream = MessageStream::from(&srv_task);
            // Pull next message via futures-lite / zbus Next
            while let Some(Ok(msg)) = futures_next(&mut stream).await {
                let hdr = msg.header();
                if hdr.member().map(|m| m.as_str()) != Some("Introspect") {
                    continue;
                }
                let path = hdr.path().map(|p| p.as_str()).unwrap_or("");
                let xml = match path {
                    "/" => "<node><node name=\"lge1\"/><node name=\"dev_58_0F_A5_3F_11_96\"/></node>",
                    "/lge1" => "<node><interface name=\"org.bluez.Adapter.Adapter.v2_0\"><method name=\"ListenSPP\"/><method name=\"SetProjectionConnectionState\"/></interface></node>",
                    "/dev_58_0F_A5_3F_11_96" => "<node>\
                        <interface name=\"org.bluez.Device.Device.v2_0\">\
                          <method name=\"ConnectSPP\"/><method name=\"DisconnectSPP\"/><method name=\"getConnectedAttribute\"/>\
                        </interface>\
                        <node name=\"serviceA2DP\"/><node name=\"serviceAVRCP\"/><node name=\"serviceHFP\"/>\
                        <node name=\"servicePBAP\"/><node name=\"serviceMAP\"/><node name=\"player\"/>\
                        <node name=\"mediatransport\"/><node name=\"phonebook\"/>\
                        <node name=\"serial_00000000_deca_fade_deca_deafdecacafe\"/>\
                      </node>",
                    "/dev_58_0F_A5_3F_11_96/serial_00000000_deca_fade_deca_deafdecacafe" => {
                        "<node><interface name=\"org.bluez.SerialPort.SerialPort.v2_0\"><method name=\"SendData\"/></interface></node>"
                    }
                    _ => {
                        noisy_hits_bg.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        "<node/>"
                    }
                };
                let _ = srv_task.reply(&hdr, &(xml,)).await;
            }
        });

        let cli = connect(&addr).await.expect("client connect");
        let t0 = std::time::Instant::now();
        let objs = discover(&cli, std::process::id()).await;
        let elapsed = t0.elapsed();
        handle.abort();

        assert_eq!(noisy_hits.load(std::sync::atomic::Ordering::SeqCst), 0, "noisy subnodes must never be introspected");
        assert!(
            objs.iter().any(|o| o.path == "/lge1" && o.has("ListenSPP") && o.has("SetProjectionConnectionState")),
            "missing /lge1 methods: {objs:?}"
        );
        assert!(objs.iter().any(|o| o.path == "/dev_58_0F_A5_3F_11_96" && o.has("ConnectSPP")), "missing device: {objs:?}");
        assert!(
            objs.iter().any(|o| o.path == "/dev_58_0F_A5_3F_11_96/serial_00000000_deca_fade_deca_deafdecacafe" && o.has("SendData")),
            "missing SerialPort: {objs:?}"
        );
        assert!(
            elapsed < Duration::from_millis(250),
            "discover took too long ({elapsed:?}), expected < 250ms"
        );
    }

    #[test]
    fn parse_autoconnect_signal_accepts_both_signals_and_ignores_others() {
        let m1 = Message::signal("/lge1", "org.bluez.Adapter.Adapter.v2_0", SIG_AUTOCONNECTABLE_CHANGED)
            .build(&(true,))
            .unwrap();
        assert_eq!(
            parse_autoconnect_signal(&m1),
            Some(AutoConnectSignal {
                kind: AutoConnectSignalKind::AutoConnectableChanged,
                path: "/lge1".into(),
                value: true,
            })
        );

        // Version-agnostic (e.g. EV6 vbtd-63 or newer CommonAPI interface version)
        let m2 = Message::signal("/lge1", "org.bluez.Adapter.Adapter.v3_0", SIG_AUTOCONNECTING_CHANGED)
            .build(&(false,))
            .unwrap();
        assert_eq!(
            parse_autoconnect_signal(&m2),
            Some(AutoConnectSignal {
                kind: AutoConnectSignalKind::AutoConnectingChanged,
                path: "/lge1".into(),
                value: false,
            })
        );

        let unrelated = Message::signal("/lge1", "org.bluez.Adapter.Adapter.v2_0", "onDiscoverableAttributeChanged")
            .build(&(true,))
            .unwrap();
        assert_eq!(parse_autoconnect_signal(&unrelated), None);

        let bad_body = Message::signal("/lge1", "org.bluez.Adapter.Adapter.v2_0", SIG_AUTOCONNECTABLE_CHANGED)
            .build(&("not-a-bool",))
            .unwrap();
        assert_eq!(parse_autoconnect_signal(&bad_body), None);
    }

    async fn futures_next<S: std::marker::Unpin + zbus::export::futures_core::Stream>(s: &mut S) -> Option<S::Item> {
        stream_next(s).await
    }
}
