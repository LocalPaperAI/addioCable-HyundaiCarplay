#!/bin/sh
# Exercise the bench capture code without opening a microphone.
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
cat > "$TMP/test.c" <<'C'
#define _POSIX_C_SOURCE 200809L
#include <time.h>
static long ticks, step;
static int fake_clock(clockid_t clock, struct timespec *t)
{
	t->tv_sec = 10;
	t->tv_nsec = 0;
	if (clock == CLOCK_MONOTONIC) t->tv_sec += (ticks += step);
	return 0;
}
#define clock_gettime fake_clock
#define main bench_main
#include "diagnostics/voice-probe.c"
#undef main
#include <assert.h>

static void check_history(unsigned rate)
{
	struct voice_history h;
	int16_t input[48000], out[48000];
	size_t cap = 2 * rate;
	for (size_t i = 0; i < cap; i++) input[i] = (int16_t)(i % 30000);
	assert(voice_arm(&h, rate));
	assert(!voice_read(&h, 0, out, 1));
	assert(voice_push(&h, input, cap));
	assert(voice_push(&h, input, 71));
	assert(!voice_read(&h, 70, out, 1));
	assert(!voice_read(&h, cap, out, 72));
	assert(!voice_read(&h, UINT64_MAX, out, 1));
	assert(!voice_read(&h, 71, out, SIZE_MAX));
	assert(voice_read(&h, 71, out, cap));
	assert(!memcmp(out, input + 71, (cap - 71) * sizeof *out));
	assert(!memcmp(out + cap - 71, input, 71 * sizeof *out));
	assert(!voice_arm(&h, 48000));
	assert(!voice_read(&h, 71, out, 1) && !voice_push(&h, input, 1));
	for (size_t i = 0; i < sizeof h; i++) assert(!((unsigned char *)&h)[i]);
	assert(voice_arm(&h, rate));
	assert(voice_push(&h, input, 42));
	assert(!voice_push(&h, input, cap + 1));
	assert(!voice_read(&h, 0, out, 1));
}

enum scenario { OK, BUSY, PARAMS, XRUN, WAIT_ERROR, STALL, CANCEL, CLOSE_ERROR };
static enum scenario mode;
static unsigned hz, opens, closes, reads, waits;
static int handle;
static int fake_open(pcm_t **p, const char *name, int stream, int flags)
{
	assert(!strcmp(name, "plug:vr_in") && stream == 1 && flags == 1);
	opens++;
	if (mode == BUSY) return -EBUSY;
	*p = (pcm_t *)&handle;
	return 0;
}
static int fake_params(pcm_t *p, int fmt, int access, unsigned ch, unsigned rate, int resample, unsigned latency)
{
	assert(p == (pcm_t *)&handle && fmt == 2 && access == 3 && ch == 1);
	assert(rate == hz && resample == 1 && latency == 40000);
	return mode == PARAMS ? -EINVAL : 0;
}
static long fake_read(pcm_t *p, void *b, unsigned long frames)
{
	assert(p == (pcm_t *)&handle && frames > 0 && frames <= hz / 100);
	if (!reads++ || mode == STALL) return -EAGAIN;
	if (mode == XRUN) return -EPIPE;
	if (mode == CANCEL) stop(SIGINT);
	if (frames > hz / 200) frames = hz / 200; /* partial read */
	memset(b, 1, frames * sizeof(int16_t));
	return (long)frames;
}
static int fake_wait(pcm_t *p, int timeout)
{
	assert(p == (pcm_t *)&handle && timeout == 20);
	waits++;
	return mode == WAIT_ERROR ? -ENODEV : 1;
}
static int fake_close(pcm_t *p)
{
	assert(p == (pcm_t *)&handle);
	closes++;
	return mode == CLOSE_ERROR ? -EIO : 0;
}
static void run(enum scenario scenario, unsigned rate, int expected)
{
	const struct alsa a = { fake_open, fake_params, fake_read, fake_wait, fake_close };
	mode = scenario;
	step = mode == STALL;
	hz = rate;
	opens = closes = reads = waits = stopped = 0;
	assert(probe(&a, rate) == expected);
	assert(opens == 1 && closes == (mode != BUSY));
	if (mode != STALL) assert(waits == (mode != BUSY && mode != PARAMS));
	if (mode == OK) assert(reads == 601);
	if (mode == STALL) { assert(reads == 3 && waits == 3); return; }
	if (mode == XRUN || mode == CANCEL) assert(reads == 2);
}
int main(void)
{
	check_history(16000);
	check_history(24000);
	run(OK, 16000, 0);
	run(OK, 24000, 0);
	run(BUSY, 16000, -EBUSY);
	run(PARAMS, 24000, -EINVAL);
	run(XRUN, 16000, -EPIPE);
	run(WAIT_ERROR, 24000, -ENODEV);
	run(STALL, 16000, -ETIMEDOUT);
	run(CANCEL, 16000, -EINTR);
	run(CLOSE_ERROR, 24000, -EIO);
	puts("PASS: voice-probe");
}
C
# shellcheck disable=SC2086
${CC:-cc} -std=c11 -O2 -Wall -Wextra -Werror ${SAN--fsanitize=address,undefined} -I"$ROOT" \
	-o "$TMP/test" "$TMP/test.c" -ldl
"$TMP/test"
