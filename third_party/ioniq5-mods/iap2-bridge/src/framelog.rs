//! Log lines for incoming iAP2 messages. During a drive the phone sends the play position (0x5001)
//! every 0.45 s and route guidance (0x5201) every second; one line each was 79 % of a real iap2bt.log
//! and pushed the start of a long session out of the part a bug report can hold. The first few of
//! every id keep their own line, the rest are counted into one line a minute. That line also gives
//! the longest silence, which is how a Wi-Fi blackout shows up here (#34).

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

const OWN_LINES: u32 = 5;
const SUMMARY: Duration = Duration::from_secs(60);

pub struct FrameLog {
    label: &'static str,
    seen: BTreeMap<u16, u32>,
    counted: BTreeMap<u16, u32>,
    since: Instant,
    last: Option<Instant>,
    /// longest time without any message, and when it ended
    silence: Option<(Duration, Instant)>,
}

impl FrameLog {
    pub fn new(label: &'static str, now: Instant) -> Self {
        Self { label, seen: BTreeMap::new(), counted: BTreeMap::new(), since: now, last: None, silence: None }
    }

    /// One message in: the lines to log for it (a due summary, the message's own line, or none).
    pub fn frame(&mut self, now: Instant, id: u16, len: usize) -> Vec<String> {
        self.gap(now);
        self.last = Some(now);
        let mut out = Vec::new();
        let n = self.seen.entry(id).or_insert(0);
        *n = n.saturating_add(1);
        if *n <= OWN_LINES {
            let more = if *n == OWN_LINES { " - counted from here on" } else { "" };
            out.push(format!("{} <- 0x{id:04X} ({len} bytes){more}", self.label));
        } else {
            *self.counted.entry(id).or_insert(0) += 1;
        }
        if now.saturating_duration_since(self.since) >= SUMMARY {
            out.extend(self.flush(now));
        }
        out
    }

    fn gap(&mut self, now: Instant) {
        if let Some(last) = self.last {
            let gap = now.saturating_duration_since(last);
            if self.silence.is_none_or(|(g, _)| gap > g) {
                self.silence = Some((gap, now));
            }
        }
    }

    /// What was counted since the last summary; called at the end of a session too.
    pub fn flush(&mut self, now: Instant) -> Option<String> {
        self.gap(now);
        let secs = now.saturating_duration_since(self.since).as_secs_f32();
        self.since = now;
        let silence = self.silence.take();
        if self.counted.is_empty() {
            return None;
        }
        let ids: Vec<String> =
            std::mem::take(&mut self.counted).iter().map(|(id, n)| format!("0x{id:04X} x{n}")).collect();
        let quiet = silence.map_or(String::new(), |(g, at)| {
            format!(
                ", longest silence {:.1} s (ended {:.1} s ago)",
                g.as_secs_f32(),
                now.saturating_duration_since(at).as_secs_f32()
            )
        });
        Some(format!("{} <- in {secs:.0} s: {}{quiet}", self.label, ids.join(", ")))
    }

    /// A new session: every id gets its own lines again.
    pub fn restart(&mut self, now: Instant) {
        *self = Self::new(self.label, now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_hours_of_position_updates_are_a_line_a_minute() {
        let t0 = Instant::now();
        let mut f = FrameLog::new("tunnel iAP2", t0);
        let mut lines = Vec::new();
        for i in 0..16_000u64 {
            lines.extend(f.frame(t0 + Duration::from_millis(450 * i), 0x5001, 18));
        }
        assert_eq!(lines[0], "tunnel iAP2 <- 0x5001 (18 bytes)");
        assert_eq!(lines[4], "tunnel iAP2 <- 0x5001 (18 bytes) - counted from here on");
        assert!(lines[5].starts_with("tunnel iAP2 <- in 60 s: 0x5001 x1"), "{}", lines[5]);
        assert!((120..=126).contains(&lines.len()), "{} lines", lines.len());
    }

    #[test]
    fn blackout_and_rare_messages_stay_visible() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut f = FrameLog::new("tunnel iAP2", t0);
        for i in 0..60 {
            f.frame(at(500 * i), 0x5201, 184);
        }
        assert_eq!(f.frame(at(29_600), 0xFFFA, 6), ["tunnel iAP2 <- 0xFFFA (6 bytes)"]);
        assert!(f.frame(at(34_600), 0x5201, 184).is_empty());
        assert_eq!(
            f.flush(at(36_000)).unwrap(),
            "tunnel iAP2 <- in 36 s: 0x5201 x56, longest silence 5.0 s (ended 1.4 s ago)"
        );
        assert_eq!(f.flush(at(41_000)), None);
        f.restart(at(50_000));
        assert_eq!(f.frame(at(50_100), 0x5201, 184), ["tunnel iAP2 <- 0x5201 (184 bytes)"]);
    }
}
