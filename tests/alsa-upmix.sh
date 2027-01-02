#!/bin/sh
# tests/alsa-upmix.sh - the mono->stereo / sample-rate conversion of alert and navigation prompts (#2).
# Runs the shipped code of vendor/cpaac.c against a stand-in for libCarPlayMediaFramework.so that is
# loaded with RTLD_LOCAL, so that dlsym(RTLD_DEFAULT) returns NULL for its DeviceALSA symbols. The unit's
# log shows the same result; why it happens there is not known.
# Usage: tests/alsa-upmix.sh [cpaac.c]
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
SRC=${1:-$ROOT/vendor/cpaac.c}
CC=${CC:-cc}
CXX=${CXX:-c++}
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

awk '/^typedef struct \{/ { buf = ""; on = 1 } on { buf = buf $0 "\n" } /^\} ASBD;/ { printf "%s", buf; exit } /^\}/ { on = 0 }' \
	"$SRC" > "$TMP/asbd.inc"
awk '/^typedef long alsa_sframes_t;/ { on = 1 } on { print } on && /^EXPORT alsa_sframes_t snd_pcm_writei\(/ { last = 1 } last && /^\}/ { exit }' \
	"$SRC" > "$TMP/upmix.inc"
grep -q '} ASBD;' "$TMP/asbd.inc" && grep -q 'snd_pcm_writei(' "$TMP/upmix.inc" || {
	echo "FAIL: could not take the conversion code out of $SRC"; exit 1
}

cat > "$TMP/framework.cpp" <<'EOF2'
struct DeviceALSA {
	virtual int open();
	virtual ~DeviceALSA() {}
	void *pcm;
};
int DeviceALSA::open() { return 0; }
extern "C" void *new_device(void *pcm) { DeviceALSA *d = new DeviceALSA; d->pcm = pcm; return d; }
EOF2

cat > "$TMP/test.c" <<'EOF2'
#define _GNU_SOURCE
#include <dlfcn.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#define EXPORT __attribute__((visibility("default")))
#define ERR_PARAM (-1)
#define NOUPMIX_FLAG "./noupmix"
#define MIC_TRACE_FLAG "./mic-trace"
#define CPAAC_ALSA_WRITE_HOOKS 0
#include "asbd.inc"
static char logbuf[8192];
static void L(const char *fmt, ...)
{
	size_t n = strlen(logbuf);
	va_list ap;
	va_start(ap, fmt);
	vsnprintf(logbuf + n, sizeof logbuf - n, fmt, ap);
	va_end(ap);
	strncat(logbuf, "\n", sizeof logbuf - strlen(logbuf) - 1);
}
static int wireless, wired, off, capture, close_status;
static double now;
static double mono_ms(void) { return now; }
static int cpaac_carplay_session_active(void) { return wireless; }
static int wired_active_now(void) { return wired; }
static int disabled(void) { return off; }
static int audio_disabled(void) { return 0; }
static void dly_slot_forget(void *pcm) { (void)pcm; }
static void *next(const char *name);
static void *next_alsa_rc4(const char *name, const char *alias) { (void)alias; return next(name); }
#include "upmix.inc"

/* what the shim's hooks call: the framework and libasound */
static int16_t out[65536];
static unsigned long out_frames;
static unsigned int hw_ch = 2;
static long write_error; static int calls_ok;	/* so many writes still work */
static int32_t fake_prepare(void *s) { (void)s; return 0; }
static void fake_format(void *s, const ASBD *f) { (void)s; (void)f; }
static int fake_channels(snd_pcm_t *p, void *h, unsigned int v) { (void)p; (void)h; (void)v; return 0; }
static int fake_rate(snd_pcm_t *p, void *h, unsigned int v, int d) { (void)p; (void)h; (void)v; (void)d; return 0; }
static int fake_close(snd_pcm_t *p) { (void)p; now += 3; return close_status; }
static int fake_stream(snd_pcm_t *p) { (void)p; return capture != 0; }
static const char *fake_name(snd_pcm_t *p) { (void)p; return capture == 1 ? "private-path" : "plughw:0,3"; }
static alsa_sframes_t fake_writei(snd_pcm_t *p, const void *b, alsa_uframes_t n)
{
	(void)p;
	if (write_error && calls_ok-- <= 0) return write_error;
	memcpy(out + out_frames * hw_ch, b, n * hw_ch * 2);   /* ASan: reads past a mono buffer that was not converted */
	out_frames += n;
	return (alsa_sframes_t)n;
}
static void *next(const char *name)
{
	if (!strcmp(name, "AudioStreamPrepare")) return (void *)fake_prepare;
	if (!strcmp(name, "AudioStreamSetFormat")) return (void *)fake_format;
	if (!strcmp(name, "snd_pcm_hw_params_set_channels")) return (void *)fake_channels;
	if (!strcmp(name, "snd_pcm_hw_params_set_rate")) return (void *)fake_rate;
	if (!strcmp(name, "snd_pcm_close")) return (void *)fake_close;
	if (!strcmp(name, "snd_pcm_stream")) return (void *)fake_stream;
	if (!strcmp(name, "snd_pcm_name")) return (void *)fake_name;
	if (!strcmp(name, "snd_pcm_writei")) return (void *)fake_writei;
	return NULL;
}
static void *ctx[32];
EXPORT void *AudioStreamGetContext(void *stream) { (void)stream; return ctx; }

static int failed;
static void check(int ok, const char *what)
{
	printf("%s %s\n", ok ? "ok  " : "FAIL", what);
	failed |= !ok;
}
static int pcm_mem[2], stream_mem;
static snd_pcm_t *const pcm = (snd_pcm_t *)&pcm_mem[0];

/* returns whether the stream is converted */
static int prepare(void *dev, uint32_t rate, uint32_t ch)
{
	ASBD f;
	memset(&f, 0, sizeof f);
	f.rate = rate; f.channels = ch; f.bits = 16;
	AudioStreamSetFormat(&stream_mem, &f);
	ctx[0x80 / sizeof(void *)] = dev;
	PcmConvSlot s;
	AudioStreamPrepare(&stream_mem);
	out_frames = 0;
	return pcm_conv_begin(pcm, &s);
}

int main(int argc, char **argv)
{
	(void)argc;
	void *fw = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
	void *(*new_device)(void *) = fw ? (void *(*)(void *))dlsym(fw, "new_device") : NULL;
	if (!new_device) { printf("FAIL %s\n", dlerror()); return 1; }
	check(!dlsym(RTLD_DEFAULT, "_ZTV10DeviceALSA") && dlsym(fw, "_ZTV10DeviceALSA"),
	      "DeviceALSA is exported, but not visible through RTLD_DEFAULT (same result as on the unit)");
	void *dev = new_device((void *)pcm);
	snd_pcm_hw_params_set_channels(pcm, NULL, 2);
	snd_pcm_hw_params_set_rate(pcm, NULL, 48000, 0);

	enum { N = 960 };
	int16_t *mono = malloc(N * 2);   /* exactly the framework's period buffer: N mono frames */
	for (int i = 0; i < N; i++) mono[i] = (int16_t)(i * 7 - 3000);

	int on = prepare(dev, 48000, 1);
	check(on, "48 kHz mono on the 48 kHz stereo device is converted");
	if (on) {
		int same = snd_pcm_writei(pcm, mono, N) == N && out_frames == N;
		for (int i = 0; same && i < N; i++) same = out[2 * i] == mono[i] && out[2 * i + 1] == mono[i];
		check(same, "  same number of frames, each sample on both channels");
	}
	on = prepare(dev, 24000, 1);
	check(on, "24 kHz mono is converted");
	if (on) check(snd_pcm_writei(pcm, mono, N) == N && out_frames >= 2 * N - 2 && out_frames <= 2 * N + 2,
		      "  twice the frames (normal speed)");
	prepare(dev, 24000, 1);
	write_error = -32; calls_ok = 0;	/* -EPIPE: only a caller that sees it repairs the device */
	check(snd_pcm_writei(pcm, mono, N) == -32, "  a write error with nothing played is an error");
	write_error = 0;
	check(snd_pcm_writei(pcm, mono, N) == N && out_frames >= 2 * N - 2 && out_frames <= 2 * N + 2, "  and the same sound can be sent again");
	prepare(dev, 24000, 1);
	write_error = -32; calls_ok = 1;
	alsa_sframes_t part = snd_pcm_writei(pcm, mono, N);
	check(part > 0 && part < N, "  an error after the first part tells how much was played");
	write_error = 0;
	check(!prepare(dev, 48000, 2), "48 kHz stereo is left alone");

	FILE *f = fopen(NOUPMIX_FLAG, "w");
	if (f) fclose(f);
	check(!prepare(dev, 48000, 1), "cpaac.noupmix switches the conversion off");
	unlink(NOUPMIX_FLAG);

	check(!prepare(new_device(&pcm_mem[1]), 48000, 1), "a PCM handle the shim has not seen is left alone");
	check(!prepare(NULL, 48000, 1), "a stream without an output device is left alone");
	check(prepare(dev, 48000, 1), "the real device is still converted afterwards");
	snd_pcm_close(pcm);

	wireless = capture = 1;
	pcm_rate_record(pcm, 16000);
	f = fopen(MIC_TRACE_FLAG, "w");
	if (!f) return 1;
	fclose(f);
	wireless = 0; pcm_rate_record(pcm, 16000);
	wireless = wired = 1; pcm_rate_record(pcm, 16000);
	wired = 0; off = 1; pcm_rate_record(pcm, 16000);
	off = capture = 0; pcm_rate_record(pcm, 16000);
	check(!strstr(logbuf, "mic-trace:"), "no trace by default, outside wireless, during wired overlap, when off or on playback");
	capture = 1; now = 100;
	pcm_rate_record(pcm, 16000);
	pcm_ch_record(pcm, 1);
	now = 110; pcm_rate_record(pcm, 24000);
	now = 250; close_status = -5;
	check(snd_pcm_close(pcm) == -5, "preserve ALSA close error");
	check(strstr(logbuf, "capture #1 device=other first_rate=16000") && !strstr(logbuf, "private-path") &&
	      strstr(logbuf, "close #1 rate=24000 channels=1 configured_ms=150.0 close_ms=3.0 status=-5") &&
	      !strstr(logbuf, "capture #2"), "one redacted trace per capture handle with last parameters and close time");
	capture = 2; pcm_rate_record(pcm, 16000);
	unlink(MIC_TRACE_FLAG);
	snd_pcm_close(pcm);
	check(strstr(logbuf, "capture #2 device=plughw:0,3 first_rate=16000") && !strstr(logbuf, "close #2"), "reuse gets a new ID and removing the flag stops tracing");
	if (failed) printf("--- log\n%s", logbuf);
	return failed;
}
EOF2

# shellcheck disable=SC2086
$CXX -shared -fPIC -O1 -o "$TMP/libframework.so" "$TMP/framework.cpp"
$CC -std=gnu11 -O1 -g -Wall -Wno-unused-function ${SAN--fsanitize=address,undefined} -rdynamic -I"$TMP" \
	-o "$TMP/test" "$TMP/test.c" -ldl -lpthread
cd "$TMP"
ASAN_OPTIONS=detect_leaks=0 ./test ./libframework.so
echo "PASS: alsa-upmix"
