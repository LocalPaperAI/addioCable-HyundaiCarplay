#!/usr/bin/env python3
"""Correlate playout sample-time jumps with Wi-Fi channel events (read-only).

Usage: correlate-jumps.py <collected-dir> [--radius 10] [--baseline-before 60]

Inputs in the collected dir (all written by the stick `collect`):
  collected/cpaac-run.log   shim log: `[<mono>] jump: ...` and `playout (102, ...)` windows
  collected/chanmon.log     5 s `up <mono> ... chanspec=... chanim_mode=...` lines
  diag/system.txt           `dmesg` tail with `ch_switch` / `WLC_E_` lines

Both the shim and the kernel stamp CLOCK_MONOTONIC seconds, so the numbers are directly
comparable within one boot. Prints the jump rate inside and outside the window around each
channel event; a ratio well above 1 is the CIM/channel lead, near 1 sends the work to the
sync/RT/ALSA levers.
"""
import argparse
import os
import re
import statistics
import sys

JUMP = re.compile(r"^\[\s*(\d+\.\d+)\]\s+jump:.*?\(([+-][\d.]+) ms")
WINDOW = re.compile(r"^\[\s*(\d+\.\d+)\]\s+playout \(102, [\d.]+ s\):.*?(\d+) sample-time jumps")
DMESG = re.compile(r"^\[\s*(\d+\.\d+)\]\s*(.*(?:ch_switch|WLC_E_|start_ap|deauth|disassoc).*)")
CHANMON = re.compile(r"^up (\d+(?:\.\d+)?) .*chanspec=(\S+).*chanim_mode=(\S+)")


def read_lines(path):
    try:
        with open(path, "r", errors="replace") as f:
            return f.read().splitlines()
    except FileNotFoundError:
        return []


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("collected")
    ap.add_argument("--radius", type=float, default=10.0)
    ap.add_argument("--baseline-before", type=float, default=60.0)
    a = ap.parse_args()

    jumps, windows = [], []
    for ln in read_lines(os.path.join(a.collected, "collected", "cpaac-run.log")):
        m = JUMP.match(ln)
        if m:
            jumps.append((float(m.group(1)), float(m.group(2))))
            continue
        m = WINDOW.match(ln)
        if m:
            windows.append((float(m.group(1)), int(m.group(2))))
    events = []
    for ln in read_lines(os.path.join(a.collected, "diag", "system.txt")):
        m = DMESG.match(ln)
        if m:
            events.append((float(m.group(1)), m.group(2).strip()))
    chan_changes = []
    last = None
    for ln in read_lines(os.path.join(a.collected, "collected", "chanmon.log")):
        m = CHANMON.match(ln)
        if not m:
            continue
        if last is not None and m.group(2) != last:
            chan_changes.append((float(m.group(1)), f"chanspec {last} -> {m.group(2)}"))
        last = m.group(2)

    if not jumps and not windows:
        sys.exit("no playout data: cpaac-run.log missing or the playout check was off")

    print(f"jumps: {len(jumps)} (per-jump log)"
          f"{' + %d x 10s windows' % len(windows) if windows else ''}")
    if jumps:
        span = jumps[-1][0] - jumps[0][0]
        if span > 0:
            print(f"rate: {len(jumps) / span:.3f} jumps/s over {span:.0f} s")
        else:
            print(f"rate: n/a ({len(jumps)} jump(s) at t={jumps[0][0]:.1f} s)")
        mags = [abs(d) for _, d in jumps]
        print(f"jump size: median {statistics.median(mags):.1f} ms, max {max(mags):.1f} ms, "
              f"backward {sum(1 for _, d in jumps if d < 0)}/{len(jumps)}")
        gaps = [b[0] - a[0] for a, b in zip(jumps, jumps[1:]) if b[0] - a[0] > 0.01]
        if gaps:
            m = statistics.median(gaps)
            near = min((5, 10, 15, 30), key=lambda p: abs(m - p) / p)
            tag = (f"  <- ~{near} s period: a periodic task (playout window 10 s, dlt keeper 15 s), not the channel"
                   if abs(m - near) / near < 0.2 else "  <- bursty/irregular")
            print(f"jump spacing: median {m:.1f} s{tag}")

    if windows:
        print("\n10 s windows (t, jumps): " + " ".join(f"{t:.0f}:{n}" for t, n in windows))

    all_events = sorted(events + chan_changes)
    if not all_events:
        print("\nno channel events in the capture (dmesg ch_switch / chanspec change): "
              "the CIM lead is not testable from this run")
        return

    if jumps:
        print(f"\nchannel events ({len(all_events)}) and jumps within +/-{a.radius:.0f} s:")
        base_pool = [t for t, _ in jumps]
        for t, what in all_events:
            near = [d for tj, d in jumps if abs(tj - t) <= a.radius]
            before = [1 for tj in base_pool if t - a.baseline_before <= tj < t - a.radius]
            base_rate = len(before) / max(a.baseline_before - a.radius, 1)
            rate = len(near) / (2 * a.radius)
            ratio = rate / base_rate if base_rate else float("inf")
            mags = f" sizes {min((abs(d) for d in near), default=0):.0f}-{max((abs(d) for d in near), default=0):.0f} ms" if near else ""
            print(f"  t={t:9.1f}  jumps={len(near):3d} inside vs {base_rate * 2 * a.radius:5.1f} expected"
                  f"  ratio={ratio:5.2f}{mags}  {what[:90]}")
        hit = sum(1 for t, _ in all_events if any(abs(tj - t) <= a.radius for tj, _ in jumps))
        print(f"\nevents with a jump inside the window: {hit}/{len(all_events)}")
        print("ratio >> 1 -> channel/CIM lead (pin the channel, keep chanim_mode 0)."
              "\nratio ~1 -> not the channel: go to the sync/IO, RT/mlock, C-state levers.")


if __name__ == "__main__":
    main()
