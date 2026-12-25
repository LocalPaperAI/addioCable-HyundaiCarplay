//! Identity of the car's own CarPlay receiver (AppProjection / libAirPlay, up since boot, listening
//! on every interface). CarPlayStartSession must describe it - device id, Ed25519 public key,
//! source version, port - so we ask it directly with GET /info and read the binary plist.

use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

#[derive(Debug, Default, Clone)]
pub struct Info {
    pub port: u32,
    pub device_id: Option<String>,
    pub public_key: Option<String>,
    pub source_version: Option<String>,
    #[allow(dead_code)] // logged through Debug
    pub keys: Vec<String>,
}

pub async fn fetch(ports: &[u32]) -> Result<Info, String> {
    let mut errs = Vec::new();
    for &port in ports {
        for proto in ["RTSP/1.0", "HTTP/1.1"] {
            match tokio::time::timeout(Duration::from_secs(3), get_info(port, proto)).await {
                Ok(Ok(info)) => return Ok(info),
                Ok(Err(e)) => errs.push(format!("{port} {proto}: {e}")),
                Err(_) => errs.push(format!("{port} {proto}: timeout")),
            }
        }
    }
    Err(errs.join("; "))
}

const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_BODY_BYTES: usize = 256 * 1024;

async fn get_info(port: u32, proto: &str) -> Result<Info, String> {
    let port_u16 = u16::try_from(port).map_err(|_| format!("invalid port {port}"))?;
    let mut s = TcpStream::connect(("127.0.0.1", port_u16)).await.map_err(|e| e.to_string())?;
    let req = format!(
        "GET /info {proto}\r\nCSeq: 1\r\nUser-Agent: AirPlay/320.20\r\nX-Apple-ProtocolVersion: 1\r\n\r\n"
    );
    s.write_all(req.as_bytes()).await.map_err(|e| e.to_string())?;

    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        let n = s.read(&mut chunk).await.map_err(|e| e.to_string())?;
        if n == 0 {
            return Err(format!("closed after {} bytes", buf.len()));
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let end = p + 4;
            if end > MAX_HEADER_BYTES {
                return Err(format!("response header too large ({end} bytes)"));
            }
            break end;
        }
        if buf.len() > MAX_HEADER_BYTES {
            return Err(format!("response header exceeds {MAX_HEADER_BYTES} bytes"));
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let status = head.lines().next().unwrap_or("").to_string();
    if !status.contains(" 200") {
        return Err(format!("status '{status}'"));
    }
    let len = head
        .lines()
        .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().to_string()))
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);
    if len > MAX_BODY_BYTES {
        return Err(format!("Content-Length {len} exceeds {MAX_BODY_BYTES} bytes"));
    }
    let total = header_end
        .checked_add(len)
        .ok_or_else(|| "response size overflow".to_string())?;
    while buf.len() < total {
        let n = s.read(&mut chunk).await.map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.len() > total + 4096 {
            break;
        }
    }
    let body = &buf[header_end..total.min(buf.len())];
    let value = plist::Value::from_reader(std::io::Cursor::new(body))
        .map_err(|e| format!("plist: {e} (body {} bytes)", body.len()))?;
    let dict = value.as_dictionary().ok_or("plist is not a dictionary")?;

    let string = |k: &str| dict.get(k).and_then(|v| v.as_string()).map(str::to_string);
    let mut info = Info { port, keys: dict.keys().cloned().collect(), ..Default::default() };
    info.device_id = string("deviceID").or_else(|| string("deviceid"));
    info.source_version = string("sourceVersion").or_else(|| string("srcvers"));
    info.public_key = dict
        .get("pk")
        .and_then(|v| v.as_data())
        .map(|d| d.iter().map(|b| format!("{b:02x}")).collect())
        .or_else(|| string("pk"));
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn rejects_out_of_range_port_and_oversized_headers_or_body() {
        assert!(get_info(70_000, "HTTP/1.1").await.unwrap_err().contains("invalid port"));

        // Oversized header (> 16 KiB without \r\n\r\n)
        let l1 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let p1 = l1.local_addr().unwrap().port() as u32;
        tokio::spawn(async move {
            let (mut s, _) = l1.accept().await.unwrap();
            let mut req = [0u8; 512];
            let _ = s.read(&mut req).await;
            let _ = s.write_all(&vec![b'A'; MAX_HEADER_BYTES + 256]).await;
        });
        assert!(get_info(p1, "HTTP/1.1").await.unwrap_err().contains("header"));

        // Oversized Content-Length (> 256 KiB)
        let l2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let p2 = l2.local_addr().unwrap().port() as u32;
        tokio::spawn(async move {
            let (mut s, _) = l2.accept().await.unwrap();
            let mut req = [0u8; 512];
            let _ = s.read(&mut req).await;
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 99999999\r\n\r\n").await;
        });
        assert!(get_info(p2, "HTTP/1.1").await.unwrap_err().contains("Content-Length"));
    }
}
