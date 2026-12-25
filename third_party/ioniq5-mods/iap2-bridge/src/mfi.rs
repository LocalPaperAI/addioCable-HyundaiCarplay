//! Apple auth coprocessor on a fixed i2c bus/address (the HU's chip sits at /dev/i2c-1, 0x10).
//! Register logic follows LIVI's iap2-mfi linux driver; LIVI's version scans every bus and powers
//! the chip through a GPIO v2 line (kernel >= 5.10), neither of which fits this 4.1 head unit.
//!
//! The vendor stack (iAP2Service) uses the same chip for wired CarPlay, so a wired phone must not
//! be authenticating while we do.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::thread::sleep;
use std::time::{Duration, Instant};

use iap2_mfi::*;

const I2C_SLAVE: libc::c_ulong = 0x0703;
const I2C_SLAVE_FORCE: libc::c_ulong = 0x0706;
const IO_TIMEOUT: Duration = Duration::from_secs(2);
const BUSY_RETRY: Duration = Duration::from_micros(500);
const AUTH_TIMEOUT: Duration = Duration::from_secs(3);
const AUTH_POLL: Duration = Duration::from_millis(10);
const SIG_RATE_LIMIT: usize = 32;
const SIG_RATE_WINDOW: Duration = Duration::from_secs(60);

struct SigRateLimiter {
    times: VecDeque<Instant>,
}

impl SigRateLimiter {
    fn new() -> Self {
        Self { times: VecDeque::with_capacity(SIG_RATE_LIMIT) }
    }

    fn check_and_record(&mut self, now: Instant) -> Result<(), MfiError> {
        while let Some(&front) = self.times.front() {
            if now.saturating_duration_since(front) >= SIG_RATE_WINDOW {
                self.times.pop_front();
            } else {
                break;
            }
        }
        if self.times.len() >= SIG_RATE_LIMIT {
            return Err(MfiError::Io("MFi signature rate limit exceeded".into()));
        }
        self.times.push_back(now);
        Ok(())
    }
}

pub struct FixedCp {
    file: File,
    major: Option<u8>,
    limiter: SigRateLimiter,
}

impl FixedCp {
    pub fn open(dev: &str, addr: u16) -> Result<(Self, &'static str), MfiError> {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(dev)
            .map_err(|e| MfiError::Io(format!("open {dev}: {e}")))?;
        // musl declares the request as int, glibc as unsigned long
        let set =
            |req: libc::c_ulong| unsafe { libc::ioctl(file.as_raw_fd(), req as _, addr as libc::c_ulong) };
        let how = if set(I2C_SLAVE) >= 0 {
            "I2C_SLAVE"
        } else if set(I2C_SLAVE_FORCE) >= 0 {
            "I2C_SLAVE_FORCE (address held by a kernel driver)"
        } else {
            return Err(MfiError::Io(format!(
                "I2C_SLAVE 0x{addr:02X}: {}",
                std::io::Error::last_os_error()
            )));
        };
        Ok((FixedCp { file, major: None, limiter: SigRateLimiter::new() }, how))
    }

    fn retry(&mut self, what: &str, mut op: impl FnMut(&mut File) -> bool) -> Result<(), MfiError> {
        let deadline = Instant::now() + IO_TIMEOUT;
        loop {
            if op(&mut self.file) {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(MfiError::Timeout(what.to_string()));
            }
            sleep(BUSY_RETRY);
        }
    }

    fn read_reg(&mut self, reg: u8, n: usize) -> Result<Vec<u8>, MfiError> {
        self.retry(&format!("register select 0x{reg:02X}"), |f| f.write_all(&[reg]).is_ok())?;
        let mut buf = vec![0u8; n];
        self.retry(&format!("read at 0x{reg:02X}"), |f| f.read_exact(&mut buf).is_ok())?;
        Ok(buf)
    }

    fn write_reg(&mut self, reg: u8, data: &[u8]) -> Result<(), MfiError> {
        let mut frame = vec![reg];
        frame.extend_from_slice(data);
        self.retry(&format!("write at 0x{reg:02X}"), |f| f.write_all(&frame).is_ok())
    }

    fn read_len(&mut self, reg: u8) -> Result<usize, MfiError> {
        let v = self.read_reg(reg, 2)?;
        Ok(u16::from_be_bytes([v[0], v[1]]) as usize)
    }

    /// Read-only probe: device version, protocol, error register, certificate length + head.
    pub fn selftest(&mut self) -> Result<String, MfiError> {
        let version = self.read_reg(REG_DEVICE_VERSION, 1)?[0];
        let major = self.protocol_major()?;
        let err = self.read_reg(REG_ERROR_CODE, 1)?[0];
        let cert = self.read_certificate()?;
        let head: String = cert.iter().take(12).map(|b| format!("{b:02x}")).collect();
        Ok(format!(
            "device_version=0x{version:02x} protocol_major={major} error_reg=0x{err:02x} \
             cert_len={} cert_head={head}",
            cert.len()
        ))
    }
}

impl AuthCoprocessor for FixedCp {
    fn protocol_major(&mut self) -> Result<u8, MfiError> {
        if let Some(v) = self.major {
            return Ok(v);
        }
        let v = self.read_reg(REG_PROTOCOL_MAJOR, 1)?[0];
        self.major = Some(v);
        Ok(v)
    }

    fn read_certificate(&mut self) -> Result<Vec<u8>, MfiError> {
        let size = self.read_len(REG_CERT_LENGTH)?;
        self.read_reg(REG_CERT_DATA, size)
    }

    fn generate_challenge_response(&mut self, challenge: &[u8]) -> Result<Vec<u8>, MfiError> {
        self.limiter.check_and_record(Instant::now())?;
        let n = challenge.len();
        if !(CHALLENGE_MIN..=CHALLENGE_MAX).contains(&n) {
            return Err(MfiError::ChallengeSize(n));
        }
        self.write_reg(REG_CHALLENGE_LENGTH, &(n as u16).to_be_bytes())?;
        self.write_reg(REG_CHALLENGE_DATA, challenge)?;
        self.write_reg(REG_AUTH_CONTROL_STATUS, &[AUTH_START])?;
        sleep(Duration::from_millis(10));
        let deadline = Instant::now() + AUTH_TIMEOUT;
        loop {
            if let Ok(s) = self.read_reg(REG_AUTH_CONTROL_STATUS, 1)
                && s[0] == AUTH_DONE
            {
                break;
            }
            if Instant::now() >= deadline {
                let error_code = self.read_reg(REG_ERROR_CODE, 1).ok().map(|v| v[0]);
                return Err(MfiError::AuthFailed { error_code });
            }
            sleep(AUTH_POLL);
        }
        let size = self.read_len(REG_SIGNATURE_LENGTH)?;
        self.read_reg(REG_SIGNATURE_DATA, size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature_rate_limiter_caps_32_per_minute_and_recovers() {
        let mut lim = SigRateLimiter::new();
        let t0 = Instant::now();
        for i in 0..SIG_RATE_LIMIT {
            assert!(lim.check_and_record(t0 + Duration::from_millis(i as u64 * 10)).is_ok());
        }
        // 33rd call within 60 s window must be rejected
        assert!(lim.check_and_record(t0 + Duration::from_secs(10)).is_err());
        // Once the oldest entry leaves the 60 s window, calls succeed again
        assert!(lim.check_and_record(t0 + SIG_RATE_WINDOW + Duration::from_millis(1)).is_ok());
    }
}
