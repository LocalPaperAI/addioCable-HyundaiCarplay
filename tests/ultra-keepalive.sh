#!/bin/sh
# tests/ultra-keepalive.sh - while the phone's CarPlay Ultra cluster stream (type 111) is connected, the
# shim keeps the SDK's idle session alive (#2). Runs the shipped alt_screen_* code of vendor/cpaac.c with
# real sockets: a UDP listener stands in for the SDK's keepAlivePort, a TCP client for the phone.
# It does not show that the SDK accepts the datagram. Usage: tests/ultra-keepalive.sh [cpaac.c]
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
SRC=${1:-$ROOT/vendor/cpaac.c}
CC=${CC:-cc}
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

awk '/^struct alt_sink \{/ { on = 1 } /^static int alt_screen_filter_request\(/ { exit } on { print }' "$SRC" > "$TMP/alt.inc"
grep -q '^static int alt_screen_listen(' "$TMP/alt.inc" || { echo "FAIL: could not take the type 111 code out of $SRC"; exit 1; }
grep -q 'g_keepalive_port' "$TMP/alt.inc" || { echo "FAIL: no keepalive for the type 111 stream"; exit 1; }

cat > "$TMP/test.c" <<'EOF2'
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>
#define NOALTKA_FLAG "./noaltka"
#define ULTRA_LOG "./ultra.log"
#define ALT_KA_MS 200.0
static int off;
static int disabled(void) { return off; }
static double mono_ms(void) { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec * 1e3 + t.tv_nsec / 1e6; }
static void L(const char *f, ...) { va_list a; va_start(a, f); printf("     log: "); vprintf(f, a); puts(""); va_end(a); }
static pthread_mutex_t g_ds_owner_mu = PTHREAD_MUTEX_INITIALIZER;
static volatile unsigned g_alt_gen;
static void *g_alt_owner;
static int g_alt_cfd = -1;
#include "alt.inc"

static int failed;
static void check(int ok, const char *what) { printf("%s %s\n", ok ? "ok  " : "FAIL", what); failed |= !ok; }
static int udp_bind(int *port)
{
	int fd = socket(AF_INET6, SOCK_DGRAM, 0);
	struct sockaddr_in6 a = {.sin6_family = AF_INET6};
	socklen_t n = sizeof a;
	if (bind(fd, (struct sockaddr *)&a, n) || getsockname(fd, (struct sockaddr *)&a, &n)) exit(1);
	*port = ntohs(a.sin6_port);
	return fd;
}
static int udp4_bind(int *port)
{
	int fd = socket(AF_INET, SOCK_DGRAM, 0);
	struct sockaddr_in a = {.sin_family = AF_INET};
	a.sin_addr.s_addr = htonl(INADDR_ANY);
	socklen_t n = sizeof a;
	if (bind(fd, (struct sockaddr *)&a, n) || getsockname(fd, (struct sockaddr *)&a, &n)) exit(1);
	*port = ntohs(a.sin_port);
	return fd;
}
static int phone(int port)
{
	int fd = socket(AF_INET6, SOCK_STREAM, 0);
	struct sockaddr_in6 a = {.sin6_family = AF_INET6, .sin6_port = htons((uint16_t)port), .sin6_addr = IN6ADDR_LOOPBACK_INIT};
	if (connect(fd, (struct sockaddr *)&a, sizeof a)) exit(1);
	return fd;
}
static int beats(int fd, int ms)	/* datagrams that arrive within ms */
{
	int n = 0;
	char b[64];
	for (double end = mono_ms() + ms, now; (now = mono_ms()) < end;) {
		struct pollfd p = {fd, POLLIN, 0};
		if (poll(&p, 1, (int)(end - now) + 1) == 1 && recv(fd, b, sizeof b, 0) > 0) n++;
	}
	return n;
}

static int logged(const char *what)
{
	char b[512];
	int n = 0;
	FILE *f = fopen(ULTRA_LOG, "r");
	while (f && fgets(b, sizeof b, f)) n += strstr(b, what) != NULL;
	if (f) fclose(f);
	return n;
}

int main(void)
{
	int kport, port, session;
	int sdk = udp_bind(&kport);
	g_keepalive_port = kport;
	if (alt_screen_listen(&session, &port)) return 1;
	check(beats(sdk, 1200) == 0, "no keepalive before the phone has connected");
	int ph = phone(port);
	check(beats(sdk, 3500) >= 2, "keepalives while the connection is up, even without video data");
	check(logged(" bytes unread, 0 drops") >= 2 && logged(": 0 bytes unread") >= 2, "the log shows that they are read");
	usleep(3500 * 1000);
	check(logged("unread") > logged(": 0 bytes unread"), "  and shows it when nobody reads them");
	beats(sdk, 300);
	int on = 0, idle = 0;
	socklen_t n = sizeof on;
	pthread_mutex_lock(&g_ds_owner_mu);
	getsockopt(g_alt_cfd, SOL_SOCKET, SO_KEEPALIVE, &on, &n);
	getsockopt(g_alt_cfd, IPPROTO_TCP, TCP_KEEPIDLE, &idle, &n);
	pthread_mutex_unlock(&g_ds_owner_mu);
	check(on && idle == 5, "TCP keepalive is on, so a phone that is gone is noticed");
	int f = open(NOALTKA_FLAG, O_CREAT | O_WRONLY, 0600);
	close(f);
	beats(sdk, 1200);
	check(beats(sdk, 2500) == 0, "cpaac.noaltka stops them");
	unlink(NOALTKA_FLAG);
	check(beats(sdk, 2500) >= 1, "  and they go on without it");
	close(ph);
	beats(sdk, 300);
	check(beats(sdk, 2500) == 0, "none after the phone has closed the stream");
	check(logged("(closed by the phone)") == 1, "  and the log says who closed it");
	ph = phone(port);
	check(beats(sdk, 2500) >= 1, "they start again when it reconnects");
	__atomic_add_fetch(&g_alt_gen, 1u, __ATOMIC_ACQ_REL);	/* what ds_shutdown_session() does */
	beats(sdk, 1500);
	check(beats(sdk, 2500) == 0, "none after the session has ended");
	close(ph);
	g_keepalive_port = 0;
	if (alt_screen_listen(&session, &port)) return 1;
	ph = phone(port);
	check(beats(sdk, 2500) == 0, "none if the SDK gave no keepAlivePort");
	close(ph);
	close(sdk);
	if (access("/proc/net/udp", R_OK) == 0) {
		int kport4 = 0;
		int sdk4 = udp4_bind(&kport4);
		g_keepalive_port = kport4;
		if (alt_screen_listen(&session, &port)) return 1;
		ph = phone(port);
		check(beats(sdk4, 2500) >= 2, "IPv4 keepAlivePort (/proc/net/udp) receives 127.0.0.1 keepalives too");
		close(ph);
		close(sdk4);
	}
	return failed;
}
EOF2
$CC -std=gnu11 -O1 -g -Wall -Wno-unused-function -I"$TMP" -o "$TMP/test" "$TMP/test.c" -lpthread
cd "$TMP"
./test || { cat ultra.log; exit 1; }
head -4 ultra.log
echo "PASS: ultra-keepalive"
