# Audio fix — state as of 2026-12-06

How the wireless-CarPlay pops were diagnosed and fixed, what is deployed **now**, what was tried and
rejected, and how to verify or revert it. Raw evidence: `docs/FINDINGS-2026-12-06.md`; session entry
point: `docs/HANDOFF-AUDIO-2026-12-05.md`.

## TL;DR

- The position the receiver passes to `AirPlayReceiverSessionReadAudio` is
  `samplesWritten − DeviceALSA::getDelay()`. `snd_pcm_delay` on this unit is **quantised to whole
  milliseconds** (18,002/18,002 calls multiples of 48 frames) and swings **21..39 ms** because the
  phone delivers audio in bursts, so the timeline stepped by 1 ms continuously and up to 18 ms in
  pairs.
- **Shipped:** an **exact-frame timeline** (`cpaac.smooth frames=1`, default) plus a **smoothed
  delay** (`cpaac.delay ema_ms=500`, default). Measured on the car: **0 AirPlay glitches and 0
  sample-time jumps**, margins unchanged, no underruns. User: "no defects".
- Both are **compiled defaults**: no configuration file, no stick, nothing to install beyond the
  normal deploy. Verified with a stick-less boot.
- Historical work (3 ms clamp, regime guard, learned cadence) is **rejected** — see below; do not
  reintroduce it.

## Symptom and what it is not

Intermittent creaks/pops in wireless CarPlay media audio, worst at the start of a session and after
a call. Excluded with measurements:

| hypothesis | evidence |
|---|---|
| packet loss / reordering | 12,528 RTP packets: 0 loss, 0 out-of-order, ts +1024 exact, 18-packet bursts |
| buffer underrun | margin 600–1000 ms, **0 reads below zero**, glitches are not underruns |
| Wi-Fi channel / CIM | no `ch_switch`, chanspec 149 fixed, `chanim OK` for whole sessions with hundreds of jumps |
| sniff / mean CPU | no-sniff sessions show the same jumps; 28–30 % idle |
| stream restart at track change | one audio SETUP per session; track changes do not recreate the stream |
| output-loop jitter (first reading) | corr −0.03 was an artefact of two outlier windows; over the other 155 it is **+0.68** |
| wired CarPlay | different transport (iAP2 over USB, the phone is the clock master) and a different code path; the defect is a property of the burst-fed AirPlay buffer |

## Root cause (measured, then confirmed by RE)

- **RE (`libCarPlayMediaFramework.so`, Ghidra):** the audio output thread computes the callback
  argument as `pos = samplesWritten − vtable[0x68](device)`, where that getter is
  `DeviceALSA::getDelay` (`0x1adb2` = `snd_pcm_avail_update` + `snd_pcm_status` + `snd_pcm_delay`),
  and passes it with `host = UpTicks()` to the single callback at `0xdbc4`. `samplesWritten` starts
  from the buffer size and advances by the frames written.
- **Measured on the unit:** every `snd_pcm_delay` return is a **multiple of 48 frames** (1 ms at
  48 kHz), range 1008..1872 frames (21..39 ms). The phone writes in 18-packet bursts (~384 ms), so
  the delay — and therefore the position — swings 18 ms.
- **The receiver counts corrections, not damage:** its glitch counter (`0x1a68`) increments for every
  position step, including sub-ms ones; the audible damage tracks the *magnitude* (1–18 ms), not the
  count.
- Scheduling is a secondary contributor: `SCHED_FIFO 30` removed the ±18 ms pairs (45 → 30 jumps/10 s,
  max read gap 67 → 13 ms) because the quantisation arithmetic is fed by arrival time.

## The fix as shipped

`libcpaac.so` wraps `AirPlayReceiverSessionReadAudio` (type 102 only) and ships two compiled defaults:

1. **`frames=1` — exact-frame timeline.** The shim ignores the caller's step and hands the receiver a
   position that advances by exactly the frames delivered (`used = exact; exact += frames`). It
   anchors on the caller's value at the first read and on any stream reset, and slews ±2 frames/read
   (~4 ms/s) if it drifts more than 1200 frames (25 ms), so it cannot run away and cannot step backwards.
2. **`ema_ms=500` — smoothed delay.** `snd_pcm_delay`'s return is filtered (EMA) before the caller
   sees it, so the value used for anchoring and slewing is continuous instead of flipping by ±1 frame
   tens of times per second.

Why both: smoothing the delay alone still leaves integer-frame rounding, and the caller's position
then steps *backwards* by 1 frame ~73×/s (728 glitches / 10 s, audible as fine crackle). The
exact-frame timeline removes the dependence on the caller's step entirely; the smoothed delay keeps
the anchor honest.

Measured on the car, with both on and no other smoothing:

| metric | old (clamp 3 ms) | shipped |
|---|---|---|
| AirPlay glitches | 2,183 | **0** |
| sample-time jumps | 2,222 | **0** |
| margin min/avg/max | 598/839/1068 ms | 628/838/1068 ms |
| underruns (below zero) | 0 | 0 |
| per-read deviation | ±3 ms clamp, resyncs | ~2 ms, 0 slews, 1–2 anchors |

Two code defects in the first version (found 2026-12-06, fixed in `dbc4d8ba`): the slew wrote
`P.exact`, which `P.exact = used + nframes` then overwrote, so it never ran and drift was only
corrected by the 100 ms anchor; and `SMOOTH_DEFAULT_MS` was still 3, so on a boot without
`smooth.conf` the legacy clamp ran *after* the frames block and could override its position. Now the
slew lands on `used`, the legacy clamp defaults to off and is skipped while frames mode is active, and
the threshold is documented as 1200 frames (25 ms).

A stream reset (music after a call/Siri, an app switch) re-anchors once — one `frames: anchor at …`
line in the log — and continues at 0 glitches.

## Tried and rejected (history — do not repeat)

| variant | what happened |
|---|---|
| margin `+40 ms` alone | applied, then **silently lost at every stream reset** (call/Siri). The re-arm was added; it does not remove the pops |
| de-jitter `max_ms=3` + regime guard | 6.5 jumps/10 s when the delay was quiet, but with the real 18 ms swing **every read resynced** (6,955 resyncs / 90 s = heavy crackle) |
| de-jitter `max_ms=8` | the frame-based counter drifts **9 ms per read** when the caller switches to 480-frame steps with 912-frame windows → 7,515 resyncs, audio destroyed |
| de-jitter from `host_time`, learned cadence, `max_ms=20` | the read step is **bimodal** (480 and 912 frame steps inside one session): deviation 28–57 ms, 3,138 resyncs in 82 s, audio destroyed |
| host-clock position (unvalidated) | written, off by default, never validated on the car |
| scheduling-only fix (`SCHED_FIFO`) | real defect, but leaves the ±1 ms quantisation: kept as an optional marker, not the fix |

## Operating it

Stick markers (no SSH, no reboot unless stated):

| marker | effect |
|---|---|
| `frames-off` / `frames-on` | live: exact-frame timeline off (caller's value) / on (default) |
| `delay-off` / `delay-on` | live: raw `snd_pcm_delay` / 500 ms smoothed (default) |
| `smooth-off` / `smooth-max3` / `smooth-max6` / `smooth-max15` | live: legacy clamp variants, for A/B only |
| `margin-off` / `margin-on` | live: `extra_ms=0` / `300`, the default (the re-arm A/B) |
| `rt-on` / `rt-off` | live: `SCHED_FIFO 30` / normal on the audio thread found in `cpaac.log` |
| `finalize` | write `finalize-out/state.txt`, reset the config to the compiled defaults, re-arm autostart, trial 0 |
| `reboot` | restart the head unit (no pinhole) |
| `collect-keep` | copy the logs on every insert, previous set kept in `collected-prev/` |
| `pull-libs` | copy the receiver binaries to `libtake/` for offline RE |
| `deploy` | install a bundle and reboot (re-arms `collect`) |

**Verify:** boot log `play-position mode: exact frames` and `delay smoothing: default`; in
`collected/cpaac-run.log` `glitches +0 (0 session)`, `frames: N reads exact`, margins 600–1100 ms.
**Revert:** `frames-off` (live) if the timeline is ever suspected; `delay-off` for the raw delay. A
stick-less reboot returns to the compiled defaults.

## Open problems

1. **One re-anchor per stream reset** — expected, not a defect. It never caused an audible click in
   the measured sessions (0 glitches across a reset).
2. **Post-call storm** (63,143 jumps / 19 min, seen 2026-12-03) was the old clamp fighting the 18 ms
   swing; with the exact-frame timeline it no longer reproduces. If it returns, `reboot` is the
   fallback and the log lines are `frames: anchor at …` repeated with `dev` in the millions.
3. **`SCHED_FIFO`** for the audio thread is still optional (`rt-on`); it removes a real scheduling
   defect but is not required for the fix.

## RE appendix (per-build, 260128)

- Position call site: `libCarPlayMediaFramework.so` `audioOutputThread`, callback call at `+0xdbc4`
  (`edi = samplesWritten − getDelay`, `rsi = UpTicks()`, `rdx = buf`, `rcx = len`, `r8 = ctx`).
- `DeviceALSA::getDelay` at `+0x1adb2`; the vtable slot is `+0x68` of the device object (single
  `.rela.dyn` addend for `0x1adb2` at file offset `0x21e8`).
- Counter init from vtable `+0x98`, advance at `+0xd888` / `+0xdc38`; the callback wrapper lives in
  `libAirPlay.so` at `+0xaa4d` (`AirPlayReceiverSessionReadAudio` at `+0x183df`).
- Session offsets the shim reads: `0x61c` rate, `0x624` bytes/frame, `0x1a10` latency, `0x394` rtp
  offset, `0x1a24` newest rx ts, `0x1a2c` playing ts, `0x1a68` glitch counter, `0x18f4` sender
  latency.

## Artifacts

| item | value |
|---|---|
| shim shipped | `dbc4d8ba569c24b802e6597f10be4f2b0a34909a6a049dda2f868fbc8832f4ce` (previous `05adbf2f`) |
| play position | `cpaac.smooth frames=1` default (exact frames); `frames=0` = the caller's value |
| delay smoothing | `cpaac.delay ema_ms=500` default; `0` = raw `snd_pcm_delay` |
| code | `vendor/cpaac.c` (`FRAMES_DEFAULT`, `DELAY_DEFAULT_MS`, the delay hook, the wrapper) |
| commits | `05adbf2f` default build, `f3783b2` frames mode, `d424a02` delay smoothing, `0c5f778` docs |
| rejected | `36a87513` (3 ms clamp), `13c6f81a` (default-on, broke after reset), `2044f7b6` (learned cadence, bimodal steps) |
| evidence | `docs/FINDINGS-2026-12-06.md`, `diagnostics/`, stick sets `collected-*` |
