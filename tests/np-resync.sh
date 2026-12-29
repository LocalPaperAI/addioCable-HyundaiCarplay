#!/bin/sh
# tests/np-resync.sh - Now Playing goes on after half a frame in its FIFO. An artwork is larger than the pipe, so when
# AppProjection connects, iap2bt can be in the middle of one. Runs the proxy of vendor/cpaac.c on a real FIFO.
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
{
	cat <<'C'
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>
#define L(...) ((void)0)
static char NP_DOWN[256];
static unsigned g_np_gen;
static double mono_ms(void)
{
	struct timespec t;
	clock_gettime(CLOCK_MONOTONIC, &t);
	return (double)t.tv_sec * 1e3 + (double)t.tv_nsec / 1e6;
}
static int np_wireless_active(void) { return 1; }
C
	awk '/^#define NP_(MAX|DRAIN_MAX|DRAIN_MS|UPSTREAM_PROBE_MS)/ || /^typedef int \(\*ConnectFn\)/ { print; next }
	     /^static .*np_(le32|put_le32|read_full|send_full|drain|handle_down|proxy_thread)\(/ || /^struct np_proxy \{/ { on = 1 }
	     on { print } on && /^}/ { on = 0 }' "$ROOT/vendor/cpaac.c"
	cat <<'C'
static unsigned char frame[300004];
static int whole_first;
/* iap2bt: the rest of an artwork (or a whole one), then, a moment later, the next title */
static void *iap2bt(void *arg)
{
	int fd = *(int *)arg;
	size_t skip = whole_first ? 0 : 5000;
	for (size_t at = skip; at < sizeof frame;) {
		/* on a busy unit it does not write on at once when there is room again */
		size_t n = sizeof frame - at < 8192 ? sizeof frame - at : 8192;
		ssize_t w = write(fd, frame + at, n);
		usleep(2000);
		if (w <= 0) return NULL;
		at += (size_t)w;
	}
	return NULL;
}
/* the same after a few small frames: the pipe is full with fewer bytes in it, as they leave its pages partly empty */
static const size_t mixed[] = {500, 12402, 500, 26651, 500, 122880};
static void *iap2bt_mixed(void *arg)
{
	int fd = *(int *)arg;
	for (size_t i = 0; i < sizeof mixed / sizeof *mixed; i++)
		for (size_t at = 0; at < mixed[i];) {
			size_t n = i == 5 ? 4096 : mixed[i];
			ssize_t w = write(fd, frame, n);
			if (i == 5) usleep(2000);
			if (w <= 0) return NULL;
			at += (size_t)w;
		}
	return NULL;
}
/* a writer that never pauses for long and never ends */
static int trickling = 1;
static void *trickle(void *arg)
{
	while (__atomic_load_n(&trickling, __ATOMIC_RELAXED)) {
		(void)!write(*(int *)arg, frame, 64);
		usleep(10 * 1000);
	}
	return NULL;
}
static int title(int fd, unsigned char id)
{
	unsigned char t[4 + 64] = {0, 0, 0, 64};
	memset(t + 4, id, 64);
	return write(fd, t, sizeof t) == (ssize_t)sizeof t ? 0 : -1;
}
/* waits until the client gets the title `id`; what else comes is an artwork */
static int gets(int cli, unsigned char id, int ms)
{
	static unsigned char b[1 << 20];
	size_t n = 0;
	double end = mono_ms() + ms;
	while (mono_ms() < end) {
		struct pollfd pf = {cli, POLLIN, 0};
		if (poll(&pf, 1, 100) <= 0) continue;
		ssize_t r = recv(cli, b + n, sizeof b - n, 0);
		if (r <= 0) return 0;
		n += (size_t)r;
		if (n >= 64 && b[n - 64] == id) return 1;
	}
	return 0;
}
int main(int argc, char **argv)
{
	(void)argc;
	snprintf(NP_DOWN, sizeof NP_DOWN, "%s", argv[1]);
	memset(frame, 0x55, sizeof frame);
	frame[0] = 0, frame[1] = 0x04, frame[2] = 0x93, frame[3] = 0xE0;	/* 300000 */
	for (int round = 0; round < 2; round++) {
		unlink(NP_DOWN);
		if (mkfifo(NP_DOWN, 0600)) return 1;
		int up = open(NP_DOWN, O_RDWR), down = open(NP_DOWN, O_RDWR | O_NONBLOCK), sv[2];
		if (up < 0 || down < 0 || socketpair(AF_UNIX, SOCK_STREAM, 0, sv)) return 1;
		pthread_t w, t;
		whole_first = round == 0;
		if (round == 0) {
			/* as connect(): the pipe is full, and iap2bt is still writing the rest */
			pthread_create(&w, NULL, iap2bt, &up);
			usleep(200 * 1000);
			size_t n = np_drain(down);
			if (n != sizeof frame) { printf("FAIL: %zu of %zu stale bytes dropped at the start\n", n, sizeof frame); return 1; }
			pthread_join(w, NULL);
			size_t all = 0;
			for (size_t i = 0; i < sizeof mixed / sizeof *mixed; i++) all += mixed[i];
			pthread_create(&w, NULL, iap2bt_mixed, &up);
			usleep(200 * 1000);
			n = np_drain(down);
			if (n != all) { printf("FAIL: small frames first: %zu of %zu stale bytes dropped\n", n, all); return 1; }
			pthread_join(w, NULL);
		}
		struct np_proxy *p = calloc(1, sizeof *p);
		p->cli_fd = sv[1], p->real_fd = -1, p->np_fd = down;
		pthread_create(&t, NULL, np_proxy_thread, p);
		unsigned char reg[64] = {0xFD, 0x2A};	/* the client registers */
		(void)!send(sv[0], reg, sizeof reg, 0);
		usleep(200 * 1000);
		if (round == 1) {
			/* half a frame in a running proxy: it closes the FIFO and opens it again after 2 s */
			pthread_create(&w, NULL, iap2bt, &up);
			usleep(2600 * 1000);
			struct timespec by;
			clock_gettime(CLOCK_REALTIME, &by);
			by.tv_sec += 3;
			if (pthread_timedjoin_np(w, NULL, &by)) { puts("FAIL: iap2bt is still stuck in the old frame"); return 1; }
			usleep(150 * 1000);	/* the last stale bytes are read by then */
		}
		if (title(up, 0x21) || !gets(sv[0], 0x21, 4000)) { printf("FAIL: round %d: the next title does not arrive\n", round); return 1; }
		__atomic_add_fetch(&g_np_gen, 1u, __ATOMIC_ACQ_REL);
		pthread_join(t, NULL);
		__atomic_store_n(&g_np_gen, 0u, __ATOMIC_RELEASE);
		close(sv[0]), close(up);
	}
	/* a few small stale frames: dropped without waiting */
	int fd = open(NP_DOWN, O_RDWR | O_NONBLOCK);
	if (fd < 0 || title(fd, 1) || title(fd, 2)) return 1;
	double t0 = mono_ms();
	if (np_drain(fd) != 2 * 68 || mono_ms() - t0 > 40) { puts("FAIL: small stale frames"); return 1; }
	/* AppProjection's thread is not held up by one that goes on and on */
	while (write(fd, frame, 4096) > 0) {}
	pthread_t w;
	pthread_create(&w, NULL, trickle, &fd);
	t0 = mono_ms();
	(void)np_drain(fd);
	double took = mono_ms() - t0;
	__atomic_store_n(&trickling, 0, __ATOMIC_RELAXED);
	pthread_join(w, NULL);
	if (took < 300 || took > 1500) { printf("FAIL: %.0f ms in np_drain\n", took); return 1; }
	puts("np-resync: ok");
	return 0;
}
C
} > "$TMP/t.c"
cc -Wall -Wextra -Wno-unused-variable -o "$TMP/t" "$TMP/t.c" -lpthread
# A busy machine can hold a thread up for longer than np_drain waits. A real fault fails every time.
for i in 1 2 3; do
	"$TMP/t" "$TMP/fifo$i" && exit 0
done
exit 1
