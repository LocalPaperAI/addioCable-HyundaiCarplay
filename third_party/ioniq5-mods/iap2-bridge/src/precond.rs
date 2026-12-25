//! Automatic battery preconditioning on the way to a DC fast charger in Google Maps (Android Auto).
//!
//! Off unless `FLAG` exists (stick marker `aa-precond-on`). The CAN frames come from the IONIQ Tools
//! script behind the preconditioning button, so the button shows and stops an automatic start too.

use std::path::Path;
use std::time::{Duration, Instant};

use crate::log;

const FLAG: &str = "/rw_data/om/aa-precond";
const SCRIPT: &str = "/rw_data/ioniqapp/bin/ioniq-precond.sh";
/// There while the script runs, also after a start with the button.
const RUNNING: &str = "/run/ioniqapp/precond.pid";

const MIN_KW: i32 = 50;
const MIN_SOC: f64 = 20.0;
const SKIP_C: f32 = 20.0;
const TARGET_C: f32 = 21.0;
/// Google Maps can leave the charger out for a moment, for example while it calculates a new route.
const GONE: Duration = Duration::from_secs(30);
/// The script stops by itself after 30 minutes. Earlier than this, the user stopped it.
const FULL_RUN: Duration = Duration::from_secs(29 * 60);
const START_WAIT: Duration = Duration::from_secs(20);

/// The next stop, when it is a charging station.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Charger {
    pub kw: i32,
    pub secs: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Do {
    Start,
    Stop,
}

#[derive(Default)]
enum State {
    #[default]
    Idle,
    On {
        since: Instant,
        again: bool,
    },
    /// Nothing more to do for this charger.
    Done,
}

#[derive(Default)]
pub struct Precond {
    state: State,
    seen: Option<Instant>,
}

/// The coldest part gains about 0.4 C per minute, so a cold battery starts earlier.
fn lead_secs(temp_c: f32) -> u64 {
    (((TARGET_C - temp_c) * 2.5 + 1.0).clamp(10.0, 45.0) * 60.0) as u64
}

fn due(c: Charger, soc: Option<f64>, temp_c: Option<f32>) -> bool {
    let (Some(secs), Some(soc), Some(t)) = (c.secs, soc, temp_c) else {
        return false;
    };
    soc >= MIN_SOC && t < SKIP_C && secs <= lead_secs(t)
}

fn script_running_at(pid_path: &Path, proc_root: &Path) -> bool {
    let Ok(raw) = std::fs::read_to_string(pid_path) else {
        return false;
    };
    let Ok(pid) = raw.trim().parse::<u32>() else {
        return false;
    };
    if pid == 0 {
        return false;
    }
    if !proc_root.is_dir() {
        return true;
    }
    std::fs::read(proc_root.join(pid.to_string()).join("cmdline"))
        .map(|cmd| cmd.windows(b"ioniq-precond".len()).any(|w| w == b"ioniq-precond"))
        .unwrap_or(false)
}

impl Precond {
    /// Called every few seconds. `soc` and `temp_c` (coldest part) are `None` while unknown.
    pub fn poll(&mut self, charger: Option<Charger>, soc: Option<f64>, temp_c: Option<f32>) {
        let enabled = Path::new(FLAG).exists() && Path::new(SCRIPT).is_file();
        let charger = charger.filter(|_| enabled);
        let running = script_running_at(Path::new(RUNNING), Path::new("/proc"));
        let Some(what) = self.step(Instant::now(), charger, soc, temp_c, running) else {
            return;
        };
        log!("precond: {what:?} ({charger:?}, battery {soc:?} % / {temp_c:?} C)");
        // `toggle` also shows the message on the screen; it only runs here while the script does not
        let args: &[&str] = match what {
            Do::Start => &[SCRIPT, "toggle", "maps"],
            Do::Stop => &[SCRIPT, "stop"],
        };
        std::thread::spawn(move || match std::process::Command::new("/bin/sh").args(args).output() {
            Ok(o) => log!("precond: {}", String::from_utf8_lossy(&o.stdout).trim()),
            Err(e) => log!("precond: {SCRIPT} failed: {e}"),
        });
    }

    fn step(
        &mut self,
        now: Instant,
        charger: Option<Charger>,
        soc: Option<f64>,
        temp_c: Option<f32>,
        running: bool,
    ) -> Option<Do> {
        let charger = charger.filter(|c| c.kw >= MIN_KW);
        if charger.is_some() {
            self.seen = Some(now);
        }
        let gone = self.seen.is_none_or(|t| now - t >= GONE);
        let due = charger.is_some_and(|c| due(c, soc, temp_c));
        match self.state {
            State::Idle if due && running => self.state = State::Done, // started with the button
            State::Idle if due => {
                self.state = State::On { since: now, again: false };
                return Some(Do::Start);
            }
            State::On { since, again } if !running && now - since >= START_WAIT => {
                if due && !again && now - since >= FULL_RUN {
                    self.state = State::On { since: now, again: true };
                    return Some(Do::Start);
                }
                self.state = State::Done;
            }
            State::On { .. } if running && (gone || temp_c.is_some_and(|t| t >= TARGET_C)) => {
                self.state = State::Done;
                return Some(Do::Stop);
            }
            State::Done if gone => self.state = State::Idle,
            _ => {}
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAR: Option<Charger> = Some(Charger { kw: 300, secs: Some(3600) });
    const NEAR: Option<Charger> = Some(Charger { kw: 300, secs: Some(600) });

    /// (minute, charger, coldest part, script runs, expected)
    fn run(steps: &[(f64, Option<Charger>, f32, bool, Option<Do>)]) {
        let (t0, mut p) = (Instant::now(), Precond::default());
        for (i, &(min, c, temp, running, want)) in steps.iter().enumerate() {
            let now = t0 + Duration::from_secs_f64(min * 60.0);
            assert_eq!(p.step(now, c, Some(60.0), Some(temp), running), want, "step {i}");
        }
    }

    #[test]
    fn starts_when_near_enough_for_the_temperature() {
        assert_eq!([-5.0, 6.0, 15.0, 19.0].map(|t| lead_secs(t) / 60), [45, 38, 16, 10]);
        let c = |kw, min: u64| Charger { kw, secs: Some(min * 60) };
        assert!(due(c(300, 38), Some(60.0), Some(6.0)));
        assert!(!due(c(300, 39), Some(60.0), Some(6.0)));
        assert!(!due(c(300, 5), Some(60.0), Some(20.0)));
        assert!(!due(c(300, 5), Some(19.5), Some(6.0)));
        assert!(!due(c(300, 5), None, Some(6.0)) && !due(c(300, 5), Some(60.0), None));
        assert!(!due(Charger { kw: 300, secs: None }, Some(60.0), Some(6.0)));
        run(&[(0.0, Some(c(22, 5)), 6.0, false, None)]);
    }

    #[test]
    fn starts_once_and_stops_when_the_charger_is_gone() {
        run(&[
            (0.0, FAR, 12.0, false, None),
            (1.0, NEAR, 12.0, false, Some(Do::Start)),
            (1.1, NEAR, 12.0, false, None), // the script is still starting
            (2.0, NEAR, 12.0, true, None),
            (2.3, None, 12.0, true, None), // new route
            (2.4, NEAR, 12.0, true, None),
            (3.0, None, 12.0, true, Some(Do::Stop)),
            (3.1, None, 12.0, false, None),
            (9.0, NEAR, 12.0, false, Some(Do::Start)), // the next charger
            (10.0, NEAR, 21.0, true, Some(Do::Stop)),  // warm
            (11.0, NEAR, 19.0, false, None),
        ]);
    }

    #[test]
    fn leaves_the_button_alone() {
        // Stopped by the user: not again for this charger
        run(&[
            (0.0, NEAR, 12.0, false, Some(Do::Start)),
            (1.0, NEAR, 12.0, true, None),
            (2.0, NEAR, 12.0, false, None),
            (3.0, NEAR, 12.0, false, None),
        ]);
        // Started by the user: never stopped here
        run(&[
            (0.0, NEAR, 12.0, true, None),
            (5.0, None, 12.0, true, None),
            (6.0, None, 12.0, true, None),
        ]);
    }

    #[test]
    fn starts_one_more_time_after_30_minutes() {
        run(&[
            (0.0, NEAR, 2.0, false, Some(Do::Start)),
            (15.0, NEAR, 6.0, true, None),
            (30.1, NEAR, 12.0, false, Some(Do::Start)),
            (31.0, NEAR, 12.0, true, None),
            (60.2, NEAR, 17.0, false, None),
            (61.0, NEAR, 17.0, false, None),
        ]);
    }

    #[test]
    fn pid_file_check_ignores_missing_or_stale_pid() {
        let dir = std::env::temp_dir().join(format!("precond-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let proc_dir = dir.join("proc");
        let pid_file = dir.join("precond.pid");
        std::fs::create_dir_all(proc_dir.join("4242")).unwrap();
        std::fs::create_dir_all(proc_dir.join("9999")).unwrap();
        std::fs::write(proc_dir.join("4242").join("cmdline"), b"/bin/sh\0/rw_data/ioniqapp/bin/ioniq-precond.sh\0session\0").unwrap();
        std::fs::write(proc_dir.join("9999").join("cmdline"), b"/usr/bin/wpa_supplicant\0").unwrap();

        assert!(!script_running_at(&pid_file, &proc_dir));
        std::fs::write(&pid_file, "4242\n").unwrap();
        assert!(script_running_at(&pid_file, &proc_dir));
        // Reused PID belonging to another process or dead PID must report false
        std::fs::write(&pid_file, "9999\n").unwrap();
        assert!(!script_running_at(&pid_file, &proc_dir));
        std::fs::write(&pid_file, "7777\n").unwrap();
        assert!(!script_running_at(&pid_file, &proc_dir));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
