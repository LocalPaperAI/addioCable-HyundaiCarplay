#!/bin/sh
# tests/fast-info.sh - the shim writes the one /info reply that has the vehicle description in it itself
# (CF-lite is quadratic in the number of dictionaries). Runs the shipped writer of vendor/cpaac.c on a
# small stand-in for CoreUtils and decodes the result with Python's plistlib: every value and type must
# survive. Also: all other plists, and those the writer does not know, go to the original function.
# Usage: tests/fast-info.sh [cpaac.c]
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
SRC=${1:-$ROOT/vendor/cpaac.c}
CC=${CC:-cc}
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
fail() { echo "FAIL: $*"; exit 1; }

awk '/^\/\* ---- the \/info reply as a binary plist/ { on = 1 } /^\/\* \/info gets VS_INFO/ { exit } on' "$SRC" > "$TMP/writer.inc"
grep -A 1 'strcmp(name, "startSession") == 0' "$SRC" | grep -q 'fp_confirmed();' || fail "startSession does not confirm the reply"
grep -q 'fp_write(' "$TMP/writer.inc" || fail "could not take the writer out of $SRC"
grep -A 1 'set(info, k, plist);' "$SRC" | grep -q 'g_vs_info = info;' || fail "vs_info does not hand its /info to the writer"

cat > "$TMP/t.c" <<'EOF2'
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#define EXPORT __attribute__((visibility("default")))
#define ERR_PARAM (-1)
#define CPAAC_RUNDIR "."
#define V void
typedef void *(*PlistDataFn)(void *, const void *, long, unsigned long, void **);
/* the stand-in: 1 string, 2 integer, 3 double, 4 float, 5 boolean, 6 data, 7 array, 8 dictionary, 9 a type nobody knows */
typedef struct O { int t; long n; int64_t i; double d; char *s; struct O **v; } O;
static O yes = {.t = 5};
EXPORT const void *const kCFLBooleanTrue = &yes;
EXPORT unsigned long CFGetTypeID(const O *o) { return o->t == 3 || o->t == 4 ? 2 : (unsigned long)o->t; }
EXPORT unsigned long CFStringGetTypeID(V) { return 1; }
EXPORT unsigned long CFNumberGetTypeID(V) { return 2; }
EXPORT unsigned long CFBooleanGetTypeID(V) { return 5; }
EXPORT unsigned long CFDataGetTypeID(V) { return 6; }
EXPORT unsigned long CFArrayGetTypeID(V) { return 7; }
EXPORT unsigned long CFDictionaryGetTypeID(V) { return 8; }
EXPORT const char *CFStringGetCStringPtr(const O *o, uint32_t e) { (void)e; return o->s; }
EXPORT unsigned char CFLNumberIsFloatType(const O *o) { return o->t != 2; }
EXPORT long CFLNumberGetByteSize(const O *o) { return o->t == 4 ? 4 : 8; }
EXPORT int CFNumberGetValue(const O *o, long type, void *out)
{
	float f = (float)o->d;
	if (type == 4) memcpy(out, &o->i, 8);
	else if (type == 5) memcpy(out, &f, 4);
	else if (type == 6) memcpy(out, &o->d, 8);
	else return 0;
	return 1;
}
EXPORT long CFDataGetLength(const O *o) { return o->n; }
EXPORT const uint8_t *CFDataGetBytePtr(const O *o) { return (const uint8_t *)o->s; }
EXPORT long CFArrayGetCount(const O *o) { return o->n; }
EXPORT const void *CFArrayGetValueAtIndex(const O *o, long i) { return o->v[i]; }
EXPORT long CFDictionaryGetCount(const O *o) { return o->n; }
EXPORT void CFDictionaryGetKeysAndValues(const O *o, const void **k, const void **v)
{
	for (long i = 0; i < o->n; i++) k[i] = o->v[2 * i], v[i] = o->v[2 * i + 1];
}
EXPORT void *CFDataCreate(void *a, const void *p, long n)
{
	(void)a;
	O *o = calloc(1, sizeof *o);
	o->t = 6, o->n = n, o->s = malloc((size_t)n), memcpy(o->s, p, (size_t)n);
	return o;
}
static int original;
static const void *orig_create(const void *p, size_t *n, int32_t *e, void *x, void *y, void *z) { (void)p, (void)n, (void)e; if (x != (void *)4 || y != (void *)5 || z != (void *)6) abort(); original++; return "original"; }
static void *orig_data(const void *p, int32_t *e, void *x, void *y, void *z, void *q) { (void)p, (void)e, (void)q; if (x != (void *)4 || y != (void *)5 || z != (void *)6) abort(); original++; return "original"; }
static void *orig_list(void *a, const void *p, long f, unsigned long o, void **e) { (void)a, (void)p, (void)f, (void)o, (void)e; original++; return "original"; }
static void *next(const char *n)
{
	return !strcmp(n, "CFBinaryPlistV0Create") ? (void *)orig_create : !strcmp(n, "CFBinaryPlistV0CreateData") ? (void *)orig_data : (void *)orig_list;
}
static double mono_ms(void) { return 0; }
static void L(const char *f, ...) { va_list a; va_start(a, f); vfprintf(stderr, f, a); va_end(a); fputc('\n', stderr); }
#include "writer.inc"
#define CREATE(p, n, e) CFBinaryPlistV0Create(p, n, e, (void *)4, (void *)5, (void *)6)
#define DATA(p, e) CFBinaryPlistV0CreateData(p, e, (void *)4, (void *)5, (void *)6, NULL)

/* one object per line: type, then count / value / hex bytes; members follow */
static O *rd(FILE *f)
{
	O *o = calloc(1, sizeof *o);
	if (fscanf(f, "%d %ld", &o->t, &o->n) != 2) exit(3);
	if (o->t == 5 && o->n) return &yes;
	if (o->t == 2 && fscanf(f, "%lld", (long long *)&o->i) != 1) exit(3);
	if ((o->t == 3 || o->t == 4) && fscanf(f, "%lf", &o->d) != 1) exit(3);
	if (o->t == 1 || o->t == 6) {
		o->s = calloc(1, (size_t)o->n + 1);
		for (long i = 0; i < o->n; i++) { unsigned b; if (fscanf(f, "%2x", &b) != 1) exit(3); o->s[i] = (char)b; }
	}
	if (o->t == 7 || o->t == 8) {
		long n = o->n * (o->t - 6);
		o->v = calloc((size_t)n + 1, sizeof *o->v);
		for (long i = 0; i < n; i++) o->v[i] = rd(f);
	}
	return o;
}
static void save(const char *name, const void *p, size_t n) { FILE *f = fopen(name, "wb"); fwrite(p, 1, n, f); fclose(f); }
#define CHECK(c) do { if (!(c)) { printf("FAIL: line %d: %s\n", __LINE__, #c); return 1; } } while (0)
int main(int argc, char **argv)
{
	O *info = rd(fopen("in.txt", "r")), *d;
	size_t n = 0;
	int32_t err = 7;
	void *perr = &err;
	if (argc > 1) {	/* a process that takes the reply and, for "ok", goes on to startSession */
		g_vs_info = info;
		puts(strcmp(CREATE(info, &n, &err), "original") ? "fast" : "original");
		if (!strcmp(argv[1], "ok")) fp_confirmed();
		return 0;
	}
	/* not the marked one: original */
	CHECK(!strcmp(CREATE(info, &n, &err), "original") && original == 1);
	fp_confirmed();
	g_vs_info = info;
	const void *p = CREATE(info, &n, &err);
	CHECK(p && original == 1 && err == 0);
	fp_confirmed();
	save("1.bp", p, n);
	g_vs_info = info;
	CHECK((d = DATA(info, NULL)) && original == 1);
	fp_confirmed();
	save("2.bp", d->s, (size_t)d->n);
	g_vs_info = info;
	CHECK((d = CFPropertyListCreateData(NULL, info, 200, 0, &perr)) && original == 1 && !perr);
	fp_confirmed();
	save("3.bp", d->s, (size_t)d->n);
	/* the mark is used up by the reply, and gone after startSession: a later plist at the same address is not
	 * /info, goes to the original and is not counted as a reply without a session */
	g_vs_info = info;
	CHECK(CREATE(info, &n, NULL) && original == 1 && fp_count(-1) == 1);
	CHECK(!strcmp(CREATE(info, &n, NULL), "original") && original == 2 && fp_count(-1) == 1);
	g_vs_info = info;
	fp_confirmed();
	CHECK(!strcmp(CREATE(info, &n, NULL), "original") && original == 3 && fp_count(-1) == 0);
	original = 1;
	/* another plist, another format, and things the writer does not know */
	g_vs_info = info;
	CHECK(!strcmp(CREATE(info->v[1], &n, NULL), "original") && original == 2);
	fp_confirmed();
	g_vs_info = info;
	CHECK(!strcmp(CFPropertyListCreateData(NULL, info, 100, 0, NULL), "original") && original == 3);
	fp_confirmed();
	info->v[1]->t = 9;
	g_vs_info = info;
	CHECK(!strcmp(CREATE(info, &n, NULL), "original") && original == 4);
	fp_confirmed();
	g_vs_info = info;
	CHECK(!strcmp(DATA(info, NULL), "original") && original == 5);
	fp_confirmed();
	info->v[1]->t = 1, info->v[1]->s = "bad \xc3 utf-8";
	g_vs_info = info;
	CHECK(!strcmp(CREATE(info, &n, NULL), "original") && original == 6);
	fp_confirmed();
	O loop = {.t = 7, .n = 1, .v = (O *[]){&loop}};
	g_vs_info = info, info->v[1] = &loop;
	CHECK(!strcmp(CREATE(info, &n, NULL), "original") && original == 7);
	fp_confirmed();
	return 0;
}
EOF2

cat > "$TMP/make.py" <<'EOF2'
import plistlib, sys
info = {
    "first": "x", "neg": -1, "min": -2**63, "max": 2**63 - 1, "0": 0, "one": 1, "real one": 1.0, "tenth": 0.1,
    "255": 255, "256": 256, "65535": 65535, "65536": 65536, "2^32": 2**32, "yes": True, "no": False,
    "": "", "14": "a" * 14, "15": "a" * 15, "300": "b" * 300, "text": "Ładowanie 21°C 🚗", "15 wide": "ż" * 15,
    "data": bytes(range(256)) * 300, "no data": b"", "dict": {}, "array": [], "deep": [[], [{}], {"a": {"a": {}}}],
    # like the vehicle description: many dictionaries of the same few sizes; > 65535 references and bytes
    "accessories": [{"iid": i, "type": "t%d" % (i % 9), "value": i * 0.5, "perms": ["r", "w"]} for i in range(20000)],
}
def put(o, out):
    if o is True or o is False: out.append("5 %d" % o)
    elif isinstance(o, int): out.append("2 0 %d" % o)
    elif isinstance(o, float): out.append("3 0 %r" % o)
    elif isinstance(o, str): b = o.encode(); out.append("1 %d %s" % (len(b), b.hex()))
    elif isinstance(o, bytes): out.append("6 %d %s" % (len(o), o.hex()))
    elif isinstance(o, list): out.append("7 %d" % len(o)); [put(v, out) for v in o]
    else: out.append("8 %d" % len(o)); [(put(k, out), put(v, out)) for k, v in o.items()]
def typed(o):
    if isinstance(o, dict): return {k: typed(v) for k, v in o.items()}
    return [typed(v) for v in o] if isinstance(o, list) else (type(o).__name__, o)
if sys.argv[1] == "make":
    out = []; put(info, out); open("in.txt", "w").write("\n".join(out))
else:
    for n in ("1.bp", "2.bp", "3.bp"):
        if typed(plistlib.load(open(n, "rb"))) != typed(info): sys.exit("FAIL: %s differs" % n)
EOF2
cd "$TMP"
python3 -I make.py make
"$CC" -std=gnu11 -O1 -Wall -Wextra -Wno-incompatible-pointer-types-discards-qualifiers -Wno-discarded-qualifiers \
	${SAN:-} -rdynamic -o t t.c -ldl 2>cc.err || { cat cc.err; fail "compile"; }
./t 2>t.err || { cat t.err; exit 1; }
grep -q '^vehicle state: /info written in ' t.err && grep -q "left to CoreUtils' plist writer (not writable here)" t.err || { cat t.err; fail "log lines"; }
python3 -I make.py check

# the safety net, one process per connection (= AppProjection started again after a crash)
says() { [ "$(./t "$1" 2>/dev/null)" = "$2" ] || fail "$3"; }
rm -f cpaac.fastinfo
says ok fast "first connection"
says crash fast "after a good one"
says ok fast "one failure is not enough"
says crash fast "count starts again after a session"
says crash fast "second failure"
says ok original "after two failures the original writes"
says ok original "and stays: its sessions prove nothing about ours"
rm -f cpaac.fastinfo; mkdir cpaac.fastinfo
says ok original "no fast writer without its file"
echo "fast-info: ok"
