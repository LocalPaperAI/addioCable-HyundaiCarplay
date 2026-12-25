/* drives the shim's hooks the way libAirPlay / the framework do and writes what the phone would get */
#include <stdint.h>
#include <stdio.h>
#include <string.h>
int32_t AirPlayInfoArrayAddScreenDisplay(void **arr, const void *id, uint32_t a, uint32_t b, uint32_t c, uint32_t d, uint32_t e, uint32_t f, uint32_t g);
int32_t AirPlayReceiverSessionSetup(void *session, const void *request, void **response);
int32_t CFArrayEnsureCreatedAndAppendCString(void **io, const char *s, size_t len);
void *CFStringCreateWithCString(void *, const char *, uint32_t);
void *CFDictionaryCreateMutable(void *, long, const void *, const void *);
void CFDictionarySetValue(void *, const void *, const void *);
void *CFPropertyListCreateData(void *, const void *, long, unsigned long, void **);
long CFDataGetLength(const void *);
const unsigned char *CFDataGetBytePtr(const void *);
void CFRelease(const void *);
extern const char kCFLDictionaryKeyCallBacksCFLTypes, kCFLDictionaryValueCallBacksCFLTypes;
static void save(const char *name, const void *plist)
{
	void *d = CFPropertyListCreateData(NULL, plist, 200, 0, NULL);
	FILE *f = fopen(name, "wb");
	fwrite(CFDataGetBytePtr(d), 1, (size_t)CFDataGetLength(d), f);
	fclose(f);
	CFRelease(d);
}
int main(int argc, char **argv)
{
	if (argc < 3) return 2;
	if (!strcmp(argv[1], "info")) {	/* info <out> <width> [again] : one or two /info builds */
		unsigned w = 1920;
		sscanf(argv[3], "%u", &w);
		for (int i = 0; i < (argc > 4 ? 2 : 1); i++) {
			void *arr = NULL, *id = CFStringCreateWithCString(NULL, "531fa731-ece4-4b39-ad87-e928b8c67184", 0x08000100);
			int32_t st = AirPlayInfoArrayAddScreenDisplay(&arr, id, 0x8, 1, 60, w, 720, 243, 91);
			if (st || !arr) return 3;
			save(argv[2], arr);
			CFRelease(arr); CFRelease(id);
		}
	} else {	/* setup <out> <offered feature>... */
		void *req = CFDictionaryCreateMutable(NULL, 0, &kCFLDictionaryKeyCallBacksCFLTypes, &kCFLDictionaryValueCallBacksCFLTypes);
		void *feats = NULL, *k = CFStringCreateWithCString(NULL, "features", 0x08000100), *resp = NULL;
		for (int i = 3; i < argc; i++) CFArrayEnsureCreatedAndAppendCString(&feats, argv[i], (size_t)-1);
		if (feats) CFDictionarySetValue(req, k, feats);
		if (AirPlayReceiverSessionSetup((void *)(uintptr_t)1, req, &resp) || !resp) return 3;
		save(argv[2], resp);
		CFRelease(resp); CFRelease(req); CFRelease(k); if (feats) CFRelease(feats);
	}
	return 0;
}
