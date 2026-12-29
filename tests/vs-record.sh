#!/bin/sh
# tests/vs-record.sh - a vehicle-state message to iap2vs that was cut off, because iap2vs did not read for a second,
# must not take the messages after it along. Runs vs_forward() of vendor/cpaac.c on a real pipe.
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
{
	cat <<'C'
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>
#define L(...) ((void)0)
static int g_vs_up = -1;
static uint32_t vs_tag(void) { return 7; }
C
	awk '/^static size_t g_vs_owed/ { print } /^static void vs_forward\(/ { on = 1 } on { print } on && /^}/ { exit }' "$ROOT/vendor/cpaac.c"
	cat <<'C'
static unsigned char all[1 << 22], big[40000];
int main(void)
{
	int p[2];
	if (pipe(p)) return 1;
	fcntl(p[0], F_SETFL, O_NONBLOCK), fcntl(p[1], F_SETFL, O_NONBLOCK);
	g_vs_up = p[1];
	memset(big, 0x55, sizeof big);
	for (int i = 0; i < 3; i++) vs_forward(0, big, sizeof big);	/* nobody reads: the pipe fills up */
	size_t n = 0;
	ssize_t r;
	while ((r = read(p[0], all + n, sizeof all - n)) > 0) n += (size_t)r;	/* now iap2vs reads again */
	for (uint32_t i = 1; i <= 5; i++) {
		vs_forward(1, big, 3000 + i);
		while ((r = read(p[0], all + n, sizeof all - n)) > 0) n += (size_t)r;
	}
	/* header, then as many bytes as it says; iap2vs would search for the next header where this fails */
	size_t at = 0, whole = 0;
	uint32_t last[5] = {0};
	while (at + 12 <= n) {
		const unsigned char *h = all + at;
		size_t len = (size_t)h[8] << 24 | (size_t)h[9] << 16 | (size_t)h[10] << 8 | h[11];
		if (h[0] != 'V' || h[1] != 'S' || h[2] > 2 || h[3] || len > sizeof big) { puts("FAIL: iap2vs reads garbage"); return 1; }
		memmove(last, last + 1, sizeof last - sizeof *last);
		last[4] = (uint32_t)len;
		at += 12 + len, whole++;
	}
	for (uint32_t i = 0; i < 5; i++)
		if (at != n || last[i] != 3001 + i) { printf("FAIL: %zu messages, %zu of %zu bytes, the later ones not all there\n", whole, at, n); return 1; }
	puts("vs-record: ok");
	return 0;
}
C
} > "$TMP/t.c"
cc -Wall -Wextra -o "$TMP/t" "$TMP/t.c" -lpthread
"$TMP/t"
