#!/bin/sh
# tests/display-layout.sh - Automated CarPlay /info display, viewAreas, safeArea, dock edge & Square Corners
# layout invariant matrix (#68, #74, #75, #90, #95).
#
# Extracts corners_view_areas(), corners_apply(), struct cfl, dock_info(), ultra_info(), vs_panels(), and
# AirPlayCopyServerInfo() directly from vendor/cpaac.c, links them against an in-memory CoreUtils stand-in,
# and verifies that the session SETUP reply (enable_features()) enables "viewAreas" exactly when /info describes
# them, for all 16 combinations of:
#   {1920x720 Full-Screen, 1280x720 Split-Screen} x {Stock, Classic+VS, Apps, Ultra} x {Stock Corners, Square Corners}
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
SRC=${1:-$ROOT/vendor/cpaac.c}
CC=${CC:-cc}
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

awk '/^static void \*corners_view_areas\(/ { on = 1 } /^static int vs_effective\(/ { exit } on' "$SRC" > "$TMP/corners1.inc"
awk '/^static void corners_apply\(/ { on = 1 } /^typedef int32_t \(\*AddScreenFn\)/ { exit } on' "$SRC" > "$TMP/corners2.inc"
awk '/^struct cfl \{/ { on = 1 } /^static void \*cfl_vspi_holder\(/ { exit } on' "$SRC" > "$TMP/cfl.inc"
awk '/^static void dock_info\(/ { on = 1 } /^EXPORT uint64_t AirPlayGetFeatures\(/ { exit } on' "$SRC" > "$TMP/layout.inc"

awk '/^static int is_type\(/ { on = 1 } on { print } on && /^}/ { exit }' "$SRC" > "$TMP/setup.inc"
awk '/^static void enable_features\(/ { on = 1 } on { print } on && /^}/ { exit }' "$SRC" >> "$TMP/setup.inc"

grep -q 'corners_apply(' "$TMP/corners2.inc" || fail "missing corners_apply"
grep -q 'dock_info(' "$TMP/layout.inc" || fail "missing dock_info"
grep -q 'enable_features(' "$TMP/setup.inc" || fail "missing enable_features"
grep -q 'AirPlayCopyServerInfo(' "$TMP/layout.inc" || fail "missing AirPlayCopyServerInfo"

cat > "$TMP/test_layout.c" <<'EOF'
#define _GNU_SOURCE
#include <dlfcn.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#define EXPORT __attribute__((visibility("default")))
#define STREAM_TYPE_ALT_SCREEN 111
#define FEATURES_ADD ((1ULL << 8) | (1ULL << 20) | (1ULL << 22) | (1ULL << 30))
#define LIVI_ALL_FEATURES ((1ULL << 52) | (1ULL << 53))
#define INFO_DUMPS 10
#define VS_INFO "cpaac.vspi"
#define L(...) ((void)0)

typedef void *(*CopyInfoFn)(void *, void *, void *, void *, void *, void *);
typedef const char *(*CFCStrFn)(const void *, uint32_t);

/* Minimal mutable CoreFoundation stand-in: 1=str, 2=int, 5=bool, 7=arr, 8=dict */
typedef struct O {
	int t;
	long n, cap;
	int64_t i;
	char *s;
	struct O **v;
} O;

static O g_true = {.t = 5, .i = 1}, g_false = {.t = 5, .i = 0};
EXPORT const void *const kCFLBooleanTrue = &g_true;
EXPORT const void *const kCFLBooleanFalse = &g_false;
EXPORT int kCFLDictionaryKeyCallBacksCFLTypes = 1;
EXPORT int kCFLDictionaryValueCallBacksCFLTypes = 1;
EXPORT int kCFLArrayCallBacksCFLTypes = 1;

EXPORT unsigned long CFGetTypeID(const O *o) { return o ? (unsigned long)o->t : 0; }
EXPORT unsigned long CFStringGetTypeID(void) { return 1; }
EXPORT unsigned long CFNumberGetTypeID(void) { return 2; }
EXPORT unsigned long CFBooleanGetTypeID(void) { return 5; }
EXPORT unsigned long CFArrayGetTypeID(void) { return 7; }
EXPORT unsigned long CFDictionaryGetTypeID(void) { return 8; }
EXPORT void CFRelease(const void *p) { (void)p; }

EXPORT void *CFStringCreateWithCString(void *a, const char *s, uint32_t enc)
{
	(void)a; (void)enc;
	O *o = calloc(1, sizeof *o);
	o->t = 1;
	o->s = strdup(s ? s : "");
	return o;
}
EXPORT const char *CFStringGetCStringPtr(const O *o, uint32_t enc)
{
	(void)enc;
	return (o && o->t == 1) ? o->s : NULL;
}
EXPORT int CFStringGetCString(const O *o, char *buf, long cap, uint32_t enc)
{
	(void)enc;
	if (!o || o->t != 1 || !buf || cap <= 0) return 0;
	snprintf(buf, (size_t)cap, "%s", o->s);
	return 1;
}
EXPORT void *CFNumberCreate(void *a, long type, const void *val)
{
	(void)a; (void)type;
	O *o = calloc(1, sizeof *o);
	o->t = 2;
	o->i = *(const int64_t *)val;
	return o;
}
EXPORT uint8_t CFNumberGetValue(const O *o, long type, void *out)
{
	if (!o || o->t != 2 || type != 4) return 0;
	*(int64_t *)out = o->i;
	return 1;
}
EXPORT void *CFArrayCreateMutable(void *a, long cap, const void *cb)
{
	(void)a; (void)cap; (void)cb;
	O *o = calloc(1, sizeof *o);
	o->t = 7;
	return o;
}
EXPORT void CFArrayAppendValue(O *arr, const O *val)
{
	if (!arr || arr->t != 7 || !val) return;
	if (arr->n >= arr->cap) {
		arr->cap = arr->cap ? arr->cap * 2 : 8;
		arr->v = realloc(arr->v, (size_t)arr->cap * sizeof *arr->v);
	}
	arr->v[arr->n++] = (O *)val;
}
EXPORT long CFArrayGetCount(const O *arr) { return (arr && arr->t == 7) ? arr->n : 0; }
EXPORT const void *CFArrayGetValueAtIndex(const O *arr, long idx)
{
	return (arr && arr->t == 7 && idx >= 0 && idx < arr->n) ? arr->v[idx] : NULL;
}
EXPORT void *CFDictionaryCreateMutable(void *a, long cap, const void *kcb, const void *vcb)
{
	(void)a; (void)cap; (void)kcb; (void)vcb;
	O *o = calloc(1, sizeof *o);
	o->t = 8;
	return o;
}
EXPORT void CFDictionarySetValue(O *d, const O *k, const O *v)
{
	if (!d || d->t != 8 || !k || k->t != 1 || !v) return;
	for (long i = 0; i < d->n; i++) {
		if (strcmp(d->v[2 * i]->s, k->s) == 0) {
			d->v[2 * i + 1] = (O *)v;
			return;
		}
	}
	if (d->n >= d->cap) {
		d->cap = d->cap ? d->cap * 2 : 16;
		d->v = realloc(d->v, (size_t)(2 * d->cap) * sizeof *d->v);
	}
	d->v[2 * d->n] = (O *)k;
	d->v[2 * d->n + 1] = (O *)v;
	d->n++;
}
EXPORT const void *CFDictionaryGetValue(const O *d, const O *k)
{
	if (!d || d->t != 8 || !k || k->t != 1) return NULL;
	for (long i = 0; i < d->n; i++) {
		if (strcmp(d->v[2 * i]->s, k->s) == 0) return d->v[2 * i + 1];
	}
	return NULL;
}
EXPORT void *CFDictionaryCreateMutableCopy(void *a, long cap, const O *src)
{
	O *cp = CFDictionaryCreateMutable(a, cap, NULL, NULL);
	if (src && src->t == 8) {
		for (long i = 0; i < src->n; i++) CFDictionarySetValue(cp, src->v[2 * i], src->v[2 * i + 1]);
	}
	return cp;
}

EXPORT int32_t CFArrayEnsureCreatedAndAppendCString(O **arr, const char *s, size_t n)
{
	(void)n;
	if (!*arr) *arr = CFArrayCreateMutable(NULL, 0, NULL);
	CFArrayAppendValue(*arr, CFStringCreateWithCString(NULL, s, 0));
	return 0;
}

/* Test state controls */
static uint32_t g_w, g_h;
static int g_mode; /* 0 = stock, 1 = classic+VS, 2 = apps, 3 = ultra */
static int g_sq_corners;
static int g_dock_cfg = -1;

static int disabled(void) { return 0; }
static void corners_cfg(long *m, long *va, long *feat)
{
	if (m) *m = g_sq_corners ? 1 : 0;
	if (va) *va = g_sq_corners ? 1 : 0;
	if (feat) *feat = 0;
}
static int vs_effective(void) { return g_mode != 0; }
static int ultra_split_stepdown(void) { return g_w <= 1360; }
static int ultra_effective(void) { return g_mode == 3 && !ultra_split_stepdown(); }
static int apps_effective(void) { return g_mode == 2 || (g_mode == 3 && ultra_split_stepdown()); }
static int dock_edge(void) { return g_dock_cfg; }
static void sync_rhd_flag(int r) { (void)r; }
static int resolve_night_mode(int fb) { return fb < 0 ? 1 : fb; }
static void fix_ids(void *info) { (void)info; }
static void dump_plist(const char *w, int n, const void *p) { (void)w; (void)n; (void)p; }
static void vs_info(void *info, int u, int r) { (void)info; (void)u; (void)r; }

#include "corners1.inc"
#include "corners2.inc"
#include "cfl.inc"

static void *real_copy_info(void *a, void *b, void *c, void *d, void *e, void *f)
{
	(void)a; (void)b; (void)c; (void)d; (void)e; (void)f;
	struct cfl cf;
	if (!cfl_load(&cf)) abort();
	void *info = cfl_dict(&cf), *displays = cfl_arr(&cf), *d0 = cfl_dict(&cf);
	int64_t pw = (g_w < 1920) ? ((int64_t)292 * g_w + 960) / 1920 : 292;
	cfl_put(&cf, d0, "uuid", cf.str(NULL, "d282561c-272d-40f3-93f8-b0487fb77b25", 0x08000100));
	cfl_int(&cf, d0, "widthPixels", g_w);
	cfl_int(&cf, d0, "heightPixels", g_h);
	cfl_int(&cf, d0, "widthPhysical", pw);
	cfl_int(&cf, d0, "heightPhysical", 110);
	cfl_int(&cf, d0, "features", 8);
	cf.add(displays, d0);
	corners_apply(displays, g_w, g_h);
	cfl_set(&cf, info, "displays", displays);
	return info;
}
static void *next(const char *name)
{
	(void)name;
	return (void *)real_copy_info;
}

#include "layout.inc"

/* enable_features(): no cpaac.ids file, so it starts from its default list */
#define IDS_FILE "/nonexistent/cpaac.ids"
static pthread_mutex_t g_sess_mu = PTHREAD_MUTEX_INITIALIZER;
static void *g_setup_session;
static double g_setup_start_ms;
static int g_setup_was_ultra, g_setup_was_corners, g_setup_was_vs_dock, g_phone_uisync;
static double mono_ms(void) { return 0; }
static int ultra_on(void) { return g_mode == 3; }
static int ultra_backoff_active(void) { return 0; }
static uint32_t effective_display_width(void) { return g_w; }
#include "setup.inc"

/* Does the reply to a phone that offers everything (uiSync only with a fresh Ultra pairing) enable `name`? */
static int setup_enables(const char *name, int uisync)
{
	void *req = CFDictionaryCreateMutable(0, 0, 0, 0), *resp = CFDictionaryCreateMutable(0, 0, 0, 0);
	static const char *const offer[] = {"iAPChannel", "vehicleStateProtocol", "altScreen", "viewAreas", "cornerMasks", "uiSync"};
	void *list = NULL;
	for (int i = 0; i < 5 + uisync; i++) CFArrayEnsureCreatedAndAppendCString((O **)&list, offer[i], (size_t)-1);
	CFDictionarySetValue(req, CFStringCreateWithCString(0, "features", 0), list);
	enable_features(NULL, req, &resp);
	const O *on = CFDictionaryGetValue(resp, CFStringCreateWithCString(0, "enabledFeatures", 0));
	for (long i = 0; i < CFArrayGetCount(on); i++)
		if (!strcmp(((const O *)CFArrayGetValueAtIndex(on, i))->s, name)) return 1;
	return 0;
}

#define ASSERT_MSG(cond, fmt, ...) do { \
	if (!(cond)) { \
		fprintf(stderr, "FAIL [%ux%u mode=%d sq=%d]: " fmt "\n", g_w, g_h, g_mode, g_sq_corners, ##__VA_ARGS__); \
		return 1; \
	} \
} while (0)

int main(void)
{
	struct cfl c;
	if (!cfl_load(&c)) return 2;
	const uint32_t widths[2] = {1920, 1280};
	for (int wi = 0; wi < 2; wi++) {
		for (int mode = 0; mode < 4; mode++) {
			for (int sq = 0; sq < 2; sq++) {
				g_w = widths[wi];
				g_h = 720;
				g_mode = mode;
				g_sq_corners = sq;

				void *info = AirPlayCopyServerInfo(0, 0, 0, 0, 0, 0);
				ASSERT_MSG(info != NULL, "info is NULL");
				const void *ds = cfl_displays(&c, info);
				ASSERT_MSG(ds != NULL, "displays missing");
				const void *d0 = c.at(ds, 0);
				ASSERT_MSG(d0 != NULL, "displays[0] missing");

				int is_split = (g_w <= 1360);
				int is_vs = (mode != 0);
				int is_ultra_eff = (mode == 3 && !is_split);
				int is_apps_eff = (mode == 2 || (mode == 3 && is_split));
				int is_themed = is_ultra_eff || is_apps_eff;

				/* 1. Square pixel physical aspect ratio invariant (1920:292 == 1280:195) */
				int64_t pw = cfl_num(&c, d0, "widthPhysical");
				int64_t ph = cfl_num(&c, d0, "heightPhysical");
				ASSERT_MSG(ph == 110 && pw == (is_split ? 195 : 292),
				           "unexpected physical size %lldx%lld mm", (long long)pw, (long long)ph);

				/* 2. 44C9FA31EC (Apps & Ultra) must NEVER have cornerMasks=true (#75, #90) */
				const void *cm = cfl_get(&c, d0, "cornerMasks");
				if (is_themed) {
					ASSERT_MSG(cm == *c.no, "44C9FA31EC session had cornerMasks != false");
				} else if (sq) {
					ASSERT_MSG(cm == *c.yes, "Classic/Stock with sq=1 missing cornerMasks=true");
				}

				/* 3. Display count: Ultra full-screen has 2 displays (Center + Cluster); all Split-Screen & single-display modes have 1 (#74) */
				long nd = c.count(ds);
				ASSERT_MSG(nd == (is_ultra_eff ? 2 : 1), "expected %d display(s), got %ld", is_ultra_eff ? 2 : 1, nd);

				/* 4. viewAreas & safeArea & statusBarEdge overlap-prevention invariants (#68, #75, #90, #95) */
				const void *vas = cfl_get(&c, d0, "viewAreas");
				for (int uisync = 0; uisync < 2; uisync++)
					ASSERT_MSG(setup_enables("viewAreas", uisync) == (vas != NULL),
					           "/info %s viewAreas but the SETUP reply %s them (phone uiSync=%d)",
					           vas ? "describes" : "has no", vas ? "does not enable" : "enables", uisync);
				if (!is_vs && !sq) {
					ASSERT_MSG(vas == NULL, "Stock without corners/dock should omit viewAreas");
				} else {
					ASSERT_MSG(vas && c.tid(vas) == c.atid() && c.count(vas) == 1, "missing viewAreas[0]");
					const void *va0 = c.at(vas, 0);
					ASSERT_MSG(cfl_num(&c, va0, "widthPixels") == g_w && cfl_num(&c, va0, "heightPixels") == g_h,
					           "viewAreas[0] dimensions mismatch");
					const void *safe = cfl_get(&c, va0, "safeArea");
					if (!is_vs && sq) {
						/* DiPlay PR #596 full-bleed Square Corners on plain non-VS Classic omits safeArea */
						ASSERT_MSG(safe == NULL, "Stock+sq=1 should omit safeArea");
					} else {
						/* Every VS/Climate/Apps/Ultra session MUST include safeArea & dock edge */
						ASSERT_MSG(safe && c.tid(safe) == c.dtid(), "VS session missing viewAreas[0].safeArea");
						ASSERT_MSG(cfl_num(&c, safe, "widthPixels") == g_w && cfl_num(&c, safe, "heightPixels") == g_h,
						           "safeArea dimensions mismatch");
						int64_t edge = cfl_num(&c, va0, "viewAreaStatusBarEdge");
						if (is_split) {
							/* Split-Screen (1280x720) must NEVER use horizontal bottom climate bar (edge=1), which requires >1380 px (#68, #95) */
							ASSERT_MSG(edge == 2, "Split-Screen 1280x720 must use Side dock (edge=2), got %lld", (long long)edge);
						} else if (is_ultra_eff) {
							ASSERT_MSG(edge == 2, "Ultra Full-Screen must use edge=2, got %lld", (long long)edge);
						} else {
							ASSERT_MSG(edge == 1, "Single-display VS Full-Screen 1920x720 must use Bottom climate dock (edge=1), got %lld", (long long)edge);
						}
					}
				}
			}
		}
	}
	return 0;
}
EOF

"$CC" -std=gnu11 -Wall -Wextra -Wno-unused-function -Wno-unused-but-set-variable -rdynamic -I "$TMP" -o "$TMP/test_layout" "$TMP/test_layout.c" -ldl
"$TMP/test_layout"
echo "display-layout: ok (16 display/mode/corner configurations verified)"
