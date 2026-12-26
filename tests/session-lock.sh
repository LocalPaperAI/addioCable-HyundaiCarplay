#!/bin/sh
# tests/session-lock.sh - the audio thread (snd_pcm_delay, ReadAudio) must not wait for a send to the
# phone or for config file reads:
# (1) cpaac_carplay_session_active() returns while SendiAPMessage hangs, and the slow send is logged;
# (2) hot_cfg_get() returns while another thread is stuck reading a config file, and with the control
#     thread's rhythm (poll of 1 s plus its work) it never reads the files itself;
# (3) a tunnel whose FIFOs appear late is opened then, with the session start sent first.
# Runs the shipped code of vendor/cpaac.c with stand-ins around it.
# Usage: tests/session-lock.sh [cpaac.c]
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
SRC=${1:-$ROOT/vendor/cpaac.c}
CC=${CC:-cc}
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
fail() { echo "FAIL: $*"; exit 1; }

{
	awk '/^\/\* key=value lines in a run-dir config file/ { on = 1 } /^\/\* ---- the originals ---- \*\// { exit } on { print }' "$SRC"
	awk '/^static pthread_mutex_t g_tun_mu/ { on = 1 } /^static void release_pairing_session/ { exit } on { print }' "$SRC"
	awk '/^static int read_full\(/ { on = 1 } on { print } on && /^static int tun_send\(/ { last = 1 } last && /^}/ { exit }' "$SRC"
	awk '/^int cpaac_carplay_session_active\(/ { on = 1 } on { print } on && /^}/ { exit }' "$SRC"
} > "$TMP/code.inc"
for w in 'hot_cfg_get(' 'g_sess_mu' 'tun_down_thread(' 'tun_send(' 'cpaac_carplay_session_active('; do
	grep -qF "$w" "$TMP/code.inc" || fail "could not take $w out of $SRC"
done

cat > "$TMP/t.c" <<'E2'
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>
#ifndef PTHREAD_RECURSIVE_MUTEX_INITIALIZER_NP
#define PTHREAD_RECURSIVE_MUTEX_INITIALIZER_NP PTHREAD_RECURSIVE_MUTEX_INITIALIZER
#endif
#define OFF_FLAG "off"
#define DIAG_FLAG "diag"
#define NOUPMIX_FLAG "noupmix"
#define SMOOTH_CONF "smooth"
#define DELAY_CONF "delay"
#define FRAMES_DEFAULT 1
#define DELAY_DEFAULT_MS 60
#define TUN_UP "up"
#define TUN_DOWN "down"
#define TUN_MAX (1 << 20)
typedef int32_t (*SendIapFn)(void *, const void *, void *, void *);
static double skew;	/* moves the shim's clock */
static double mono_ms(void) { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec * 1e3 + t.tv_nsec / 1e6 + skew; }
static void L(const char *f, ...) { va_list a; va_start(a, f); vprintf(f, a); va_end(a); putchar('\n'); fflush(stdout); }
static int reads;
static int is_aa_only_mode(void) { __atomic_add_fetch(&reads, 1, __ATOMIC_SEQ_CST); return 0; }
static int sending;
static int32_t slow_send(void *s, const void *d, void *c, void *x) { (void)s, (void)d, (void)c, (void)x; __atomic_store_n(&sending, 1, __ATOMIC_SEQ_CST); usleep(600000); return 0; }
static void *mkdata(void *a, const void *p, long n) { (void)a, (void)n; return (void *)p; }
static void rel(const void *p) { (void)p; }
static void *fake_dlsym(void *h, const char *n)
{
	(void)h;
	return !strcmp(n, "AirPlayReceiverSessionSendiAPMessage") ? (void *)slow_send : !strcmp(n, "CFDataCreate") ? (void *)mkdata : (void *)rel;
}
#define RTLD_DEFAULT NULL
#define dlsym fake_dlsym
#include "code.inc"

#define CHECK(c, m) do { if (!(c)) { printf("FAIL: %s\n", m); exit(1); } } while (0)
static void *refresh(void *a) { hot_cfg_refresh(); return a; }
int main(void)
{
	pthread_t t;
	double t0;
	long ema = 0;

	/* (3) no FIFOs yet, then they are made */
	CHECK(tun_send(2, "x", 1) == -1, "tun_send without FIFOs");
	mkfifo("up", 0600), mkfifo("down", 0600);
	CHECK(tun_send(2, "x", 1) == -1, "opened again at once: no limit on the tries");
	skew += 2500;
	CHECK(tun_send(2, "x", 1) == 0, "FIFOs that came late were not opened");
	unsigned char b[16] = {0};
	int up = open("up", O_RDONLY | O_NONBLOCK);
	CHECK(read(up, b, sizeof b) == 11 && b[0] == 1 && b[5] == 2 && b[10] == 'x', "the start record is not first");

	/* (1) a send to the phone hangs for 600 ms */
	g_session = b;
	__atomic_store_n(&g_session_wireless, 1, __ATOMIC_RELEASE);
	int down = open("down", O_WRONLY);
	CHECK(write(down, "\0\0\0\1x", 5) == 5, "write down");
	while (!__atomic_load_n(&sending, __ATOMIC_SEQ_CST)) usleep(1000);
	t0 = mono_ms();
	CHECK(cpaac_carplay_session_active() == 1, "session not active");
	CHECK(mono_ms() - t0 < 200, "the audio thread waited for the send to the phone");
	usleep(800000);

	/* (2) the config file is a FIFO nobody writes to: its reader hangs */
	hot_cfg_refresh();
	reads = 0;
	for (int i = 0; i < 5; i++) {
		for (int k = 0; k < 11; k++) skew += 100, hot_cfg_get(NULL, NULL, NULL, NULL, NULL, &ema);
		hot_cfg_refresh();	/* the control thread, 1.1 s later */
	}
	CHECK(reads == 5, "the audio thread read the config files although the control thread runs");
	CHECK(ema == 60, "default delay");
	mkfifo("smooth", 0600);
	pthread_create(&t, NULL, refresh, NULL);
	usleep(200000);
	alarm(5);
	t0 = mono_ms();
	hot_cfg_get(NULL, NULL, NULL, NULL, NULL, &ema);
	CHECK(mono_ms() - t0 < 200, "the audio thread waited for a config file read");
	unlink("smooth");
	FILE *f = fopen("delay", "w"); fputs("ema_ms=25\n", f); fclose(f);
	skew += 4000;		/* the control thread is stuck: the audio thread reads for itself */
	hot_cfg_get(NULL, NULL, NULL, NULL, NULL, &ema);
	CHECK(ema == 25, "a stale cache was not read again");
	puts("all checks passed");
	return 0;
}
E2
$CC -O1 -Wall -Wno-unused-function -Wno-unused-variable -I"$TMP" -o "$TMP/t" "$TMP/t.c" -lpthread || fail "does not compile"
(cd "$TMP" && ./t > out 2>&1) || { cat "$TMP/out"; fail "session-lock (exit)"; }
grep -q '^all checks passed$' "$TMP/out" || { cat "$TMP/out"; fail "session-lock"; }
grep -Eq '^slow send: SendiAPMessage took [0-9]{3,} ms \(#1, ' "$TMP/out" || { cat "$TMP/out"; fail "the slow send is not in the log"; }
[ "$(grep -c '^tunnel: no FIFOs' "$TMP/out")" = 1 ] || fail "missing FIFOs logged more than once"
echo "session-lock: PASS"
