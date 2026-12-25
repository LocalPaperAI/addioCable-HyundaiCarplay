//! iAP2 inside the CarPlay (AirPlay) session. Once wireless CarPlay runs, the phone asks the car to
//! drop Bluetooth (disableBluetooth) and vbtd closes our SPP link about a second later (run 17), so
//! the accessory's iAP2 has to go on inside the session, as LIVI's does: the phone's iAP2 bytes
//! arrive as `iAPSendMessage` session commands and ours go back the same way. libcpaac.so in
//! AppProjection carries them between the session and two FIFOs (label '*', made by the script):
//!   up   (shim -> us): records [kind u8][len u32 BE][bytes]; 1 = session started, 2 = phone data,
//!                      3 = session ended, 4 = RTSP SETUP torn down before startSession
//!   down (us -> shim): records [len u32 BE][bytes], each sent to the phone as one iAPSendMessage
//!
//! Both FIFOs are opened read+write so neither open blocks and reads never see EOF.

use std::io::{Read, Write};
use tokio::sync::mpsc::{self, UnboundedSender};

pub const DOWN_QUEUE_CAP: usize = 128;
pub const MAX_RECORD_LEN: usize = 256 * 1024;

pub enum Up {
    Start,
    Data(Vec<u8>),
    End,
    SetupFailed,
}

pub fn spawn_reader(path: &str, tx: UnboundedSender<Up>) -> std::io::Result<()> {
    let mut f = std::fs::OpenOptions::new().read(true).write(true).open(path)?;
    std::thread::spawn(move || {
        let mut acc: Vec<u8> = Vec::new();
        let mut buf = vec![0u8; 65536];
        loop {
            let n = match f.read(&mut buf) {
                Ok(n) => n,
                Err(e) => {
                    crate::log!("tunnel fifo read error: {e}");
                    std::thread::sleep(std::time::Duration::from_millis(200));
                    continue;
                }
            };
            acc.extend_from_slice(&buf[..n]);
            while acc.len() >= 5 {
                let kind = acc[0];
                let len = u32::from_be_bytes([acc[1], acc[2], acc[3], acc[4]]) as usize;
                if len > MAX_RECORD_LEN
                    || (kind == 2 && len == 0)
                    || (matches!(kind, 1 | 3 | 4) && len > 0)
                    || 5usize.checked_add(len).is_none()
                {
                    crate::log!("tunnel: invalid record kind {kind} len {len} - dropping the buffer");
                    acc.clear();
                    break;
                }
                if acc.len() < 5 + len {
                    break;
                }
                let up = match kind {
                    1 => Up::Start,
                    2 => Up::Data(acc[5..5 + len].to_vec()),
                    3 => Up::End,
                    4 => Up::SetupFailed,
                    k => {
                        crate::log!("tunnel: unknown record kind {k} ({len} bytes) - dropping the buffer");
                        acc.clear();
                        break;
                    }
                };
                acc.drain(..5 + len);
                if tx.send(up).is_err() {
                    return;
                }
            }
        }
    });
    Ok(())
}

pub fn spawn_writer(path: &str) -> std::io::Result<mpsc::Sender<Vec<u8>>> {
    let mut f = std::fs::OpenOptions::new().read(true).write(true).open(path)?;
    let (tx, mut rx) = mpsc::channel::<Vec<u8>>(DOWN_QUEUE_CAP);
    std::thread::spawn(move || {
        while let Some(data) = rx.blocking_recv() {
            let mut rec = (data.len() as u32).to_be_bytes().to_vec();
            rec.extend_from_slice(&data);
            if let Err(e) = f.write_all(&rec) {
                crate::log!("tunnel fifo write error: {e}");
            }
        }
    });
    Ok(tx)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fifo(name: &str) -> String {
        let p = std::env::temp_dir().join(format!("iap2bt-tun-{}-{name}", std::process::id()));
        let _ = std::fs::remove_file(&p);
        let c = std::ffi::CString::new(p.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        p.to_str().unwrap().to_string()
    }

    #[test]
    fn records_both_ways() {
        let (up, down) = (fifo("up"), fifo("down"));
        let (tx, mut rx) = mpsc::unbounded_channel();
        spawn_reader(&up, tx).unwrap();
        // the shim's records, split across writes the way a pipe may deliver them
        let mut w = std::fs::OpenOptions::new().read(true).write(true).open(&up).unwrap();
        w.write_all(&[1, 0, 0, 0, 0, 2, 0, 0]).unwrap();
        w.write_all(&[0, 3, b'a', b'b', b'c', 3, 0, 0, 0, 0, 4, 0, 0, 0, 0]).unwrap();
        let got: Vec<_> = (0..4).map(|_| rx.blocking_recv().unwrap()).collect();
        assert!(matches!(got[0], Up::Start));
        assert!(matches!(&got[1], Up::Data(d) if d == b"abc"));
        assert!(matches!(got[2], Up::End));
        assert!(matches!(got[3], Up::SetupFailed));

        let out = spawn_writer(&down).unwrap();
        let mut r = std::fs::OpenOptions::new().read(true).write(true).open(&down).unwrap();
        out.try_send(b"hello".to_vec()).unwrap();
        let mut buf = [0u8; 9];
        r.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, &[0, 0, 0, 5, b'h', b'e', b'l', b'l', b'o']);
        let _ = std::fs::remove_file(&up);
        let _ = std::fs::remove_file(&down);
    }

    #[test]
    fn writer_queue_bounded_when_pipe_not_drained() {
        let down = fifo("bounded");
        let out = spawn_writer(&down).unwrap();
        let t0 = std::time::Instant::now();
        let mut dropped = 0usize;
        for _ in 0..DOWN_QUEUE_CAP + 16 {
            if matches!(
                out.try_send(vec![0xAA; 64 * 1024]),
                Err(mpsc::error::TrySendError::Full(_))
            ) {
                dropped += 1;
            }
        }
        assert!(t0.elapsed() < std::time::Duration::from_secs(1), "try_send must not block");
        assert!(dropped >= 14, "expected bounded channel drops, got {dropped}");
        let _ = std::fs::remove_file(&down);
    }

    #[test]
    fn oversized_and_empty_data_records_are_dropped_cleanly() {
        let up = fifo("badlen");
        let (tx, mut rx) = mpsc::unbounded_channel();
        spawn_reader(&up, tx).unwrap();
        let mut w = std::fs::OpenOptions::new().read(true).write(true).open(&up).unwrap();
        // Oversized record (256 KiB + 1) followed by a valid Start record
        let bad_len = (MAX_RECORD_LEN as u32) + 1;
        let mut pkt = vec![2u8];
        pkt.extend_from_slice(&bad_len.to_be_bytes());
        w.write_all(&pkt).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        // Zero-length Data record (kind=2, len=0)
        w.write_all(&[2, 0, 0, 0, 0]).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        // Now a valid Start record must still be received
        w.write_all(&[1, 0, 0, 0, 0]).unwrap();
        let got = rx.blocking_recv().unwrap();
        assert!(matches!(got, Up::Start));
        let _ = std::fs::remove_file(&up);
    }
}
