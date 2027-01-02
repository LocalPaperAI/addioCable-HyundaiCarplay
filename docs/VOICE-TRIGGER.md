# Cabin microphone checks for hands-free Siri (#256)

**Research only.** These changes do not enable hands-free Siri. The shipped
shim never opens an extra microphone. The capture probe is a separate bench
program, excluded from the USB payload.

[Apple's CarPlay audio walkthrough, 10:48–12:36](https://developer.apple.com/videos/play/wwdc2019/252/?time=648)
describes local echo and noise processing, a short audio history, and both
keyword and voice activity detectors. The phone chooses the detector. After
a local trigger, the phone requests recent audio on Aux In and verifies the
phrase. Sending continuous cabin audio to the phone would skip that sequence.

## Observe an existing wireless session

On a test unit running this shim, create the temporary file
`/run/iap2bt/cpaac.mic-trace`. No diagnostic recording mode is required.
While parked, try push-to-talk Siri, end it, place and end a call, then try
Siri again. Disconnect and reconnect once. Remove the file when finished.
Compare these lines with the marker absent and present, including with
`siri-tel` if used.

```sh
grep 'mic-trace:' /run/iap2bt/cpaac.log
```

* Match each capture number to a close. The first successful rate setter
  starts the timer. The close line reports the last observed rate and channel
  settings, milliseconds until close was called, time spent in close and
  its return value. A zero channel count means the hook missed that setting.
  A device outside the allowlist appears as `other`.
* The trace sees handles in this process only. Neither a missing line nor
  a successful close proves that AudioManager has granted us the input.
* On reconnect, look for `SETUP enhancedSiri offers=1`. This counts matches
  in the phone's feature array when the shim builds the wireless reply.
  A missing line is inconclusive (for example if feature handling is off).
  An offer [has been seen](VEHICLE-STATE.md#why) and does not mean acceptance.
* The control hooks pass `startVoiceTrigger`, `stopVoiceTrigger` and
  `enhancedSiriParameters` through and trace only the name and hook.
  One request may cross both hooks, or neither. The first two names come
  from #256. A [separate analysis of iOS 26.6](https://github.com/luka-dev/mib2q-carplay-rgi/blob/a4df69644d4c6c09e048d3bafabd84a848cba1fa/docs/altscreen-and-video/ENHANCED_SIRI_CONTRACT.md)
  suggests the last may instead be a dictionary key on another control
  path. None is confirmed as a command on this receiver.
* Share only the offer count, rates, channel counts, close results and test sequence.
  Other log entries may contain device identifiers or pairing information.

## Capture ownership

[The maintainer’s 260820 notes](https://github.com/LocalPaperAI/addioCable-HyundaiCarplay/pull/262#issuecomment-8305891428)
identify `plughw:0,3` as raw mic plus echo reference for both speech recognition
(source 0x134) and calls (0x132). TseECNR processes this in user space.
An extra open can block PTT, calls, native voice control or Bluetooth HFP.
An idle device is not permission to use it.

An in-process listener would have to yield **before** forwarding an audio
type change, Prepare, Start or AudioManager Connect. Waiting for the first
rate setting is too late. Stop or Disconnect alone cannot rearm it.
AudioManager's NewMainConnection, MainConnectionStateChanged and
RemovedMainConnection are useful for tracking other clients, but we have
no guarantee that these notifications precede an open in another process.
We still need an exclusive grant with a synchronous preemption path, or a
supported shared tap, plus channel order and confirmation on 260128.

## Isolated bench only

Run `sh tests/voice-probe.sh` on a host to test with synthetic audio and a
fake ALSA device. To build for a dedicated Gen5W test bench with Zig 0.14:

```sh
zig cc -target x86_64-linux-gnu.2.25 -O2 diagnostics/voice-probe.c -ldl -o /tmp/voice-probe
```

Use a disconnected bench with exclusive access to the test input, consent
from everyone present, and no active projection, calls or OEM voice assistant.
**Do not run the probe in a live car.** It has no AudioManager ownership
integration. On the bench run `/tmp/voice-probe --bench-capture 16000` and
then repeat with `24000`. It opens only `plug:vr_in` in nonblocking mode.
This tests the proposed alias only. It cannot verify the raw mic/reference
route or the OEM echo canceller. A missing or busy device is a test result. There is no hardware fallback.

The target is three seconds of mono S16_LE in blocks up to 10 ms. The
read loop has a four-second deadline. It stops on an overrun, error or
interrupt, closes the handle and clears the sample buffers. The two-second
ring uses at most 96,000 sample bytes. The probe exercises a delayed read
across the wrap point and prints counters and timings only. It never writes
audio to disk or transmits it. Check the exit status, frame count (48,000
or 72,000), wall time, process CPU time and close status. Confirm a second
open succeeds. These timings exclude the cost of ECNR and detectors.

## Before advertising a capability

1. Confirm the capture route and exclusive ownership handoff for both firmware
   versions. Release and erase history before calls, PTT, native voice control,
   session replacement or opt-out. Require a fresh grant before rearming.
2. Integrate continuous ECNR and local detectors. Measure false triggers
   with music and cabin noise, scheduling gaps and CPU on the Atom E3940.
3. Verify the actual feature keys, detector selection, trigger timestamps,
   Aux In format, history request and transport against a compatible receiver
   or SDK. Test rejection of a false trigger and continuity into live voice.
4. Repeat the parked call and PTT checks, including unplug, abrupt link loss,
   reconnect, wired overlap and another app acquiring the mic. Keep /info
   unchanged until all required pieces are available.
