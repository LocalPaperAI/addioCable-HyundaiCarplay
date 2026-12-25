/* Host stand-in for the unit's framework + libAirPlay + libCoreUtils (scripts/test-corners.sh): Apple's
 * CF-lite from the public plug-in source plus the SDK's AirPlayInfoArrayAddScreenDisplay, same behaviour. */
#include "CFCompat.h"
#include "CFLite.h"
#include <stdint.h>
#include <string.h>
static void set_i64(CFMutableDictionaryRef d, const char *k, int64_t v)
{
	CFStringRef ks = CFStringCreateWithCString(NULL, k, kCFStringEncodingUTF8);
	CFNumberRef n = CFNumberCreate(NULL, kCFNumberSInt64Type, &v);
	CFDictionarySetValue(d, ks, n);
	CFRelease(ks); CFRelease(n);
}
int32_t AirPlayInfoArrayAddScreenDisplay(CFArrayRef *inArray, CFStringRef inUUID, uint32_t feat, uint32_t prim,
	uint32_t fps, uint32_t w, uint32_t h, uint32_t pw, uint32_t ph)
{
	if (*inArray == NULL) *inArray = CFArrayCreateMutable(NULL, 0, &kCFTypeArrayCallBacks);
	CFMutableDictionaryRef dict = CFDictionaryCreateMutable(NULL, 0, &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks);
	CFStringRef ku = CFStringCreateWithCString(NULL, "uuid", kCFStringEncodingUTF8);
	CFDictionarySetValue(dict, ku, inUUID); CFRelease(ku);
	set_i64(dict, "features", feat); set_i64(dict, "primaryInputDevice", prim);
	if (fps) set_i64(dict, "maxFPS", fps);
	set_i64(dict, "widthPixels", w); set_i64(dict, "heightPixels", h);
	set_i64(dict, "widthPhysical", pw); set_i64(dict, "heightPhysical", ph);
	CFArrayAppendValue((CFMutableArrayRef)*inArray, dict);
	CFRelease(dict);
	return 0;
}
int32_t CFArrayEnsureCreatedAndAppendCString(CFMutableArrayRef *io, const char *s, size_t len)
{
	if (!*io) *io = CFArrayCreateMutable(NULL, 0, &kCFTypeArrayCallBacks);
	CFStringRef v = CFStringCreateWithCString(NULL, s, kCFStringEncodingUTF8);
	CFArrayAppendValue(*io, v); CFRelease(v);
	return 0;
}
/* the SDK answers a session SETUP with ports only: an empty dictionary will do */
int32_t AirPlayReceiverSessionSetup(void *session, const void *request, void **response)
{
	*response = CFDictionaryCreateMutable(NULL, 0, &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks);
	return 0;
}
const void *AirPlayReceiverSessionCopyProperty(void *session, uint32_t flags, const void *prop, void *qual, int32_t *out_err)
{
	(void)flags; (void)prop; (void)qual;
	if (out_err) *out_err = 0;
	if (!session) return NULL;
	int32_t tt = 0x02; /* WiFi */
	return CFNumberCreate(NULL, kCFNumberSInt32Type, &tt);
}
