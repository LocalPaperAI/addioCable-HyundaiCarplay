#!/usr/bin/env python3
"""Generate iap2_bridge.sh from templates/iap2_bridge.sh.in with build-time values.

Usage: gen_iap2_bridge.py TEMPLATE PATCH_INC CPAAC_INC OUT SSID PSK [HUDSHIM_INC]
Every substitution is asserted so a template edit cannot silently produce a broken script.
"""
import os
import re
import shlex
import sys


def main():
    if len(sys.argv) not in (7, 8):
        sys.exit(f"usage: {sys.argv[0]} TEMPLATE PATCH_INC CPAAC_INC OUT SSID PSK [HUDSHIM_INC]")

    tpl, patch_inc, cpaac_inc, out, ssid, psk = sys.argv[1:7]
    hudshim_inc = sys.argv[7] if len(sys.argv) == 8 else None
    patch_260820_inc = os.environ.get(
        "PATCH_260820_INC",
        os.path.join(os.path.dirname(os.path.abspath(__file__)), "vbtd_patch_260820.inc"),
    )
    patch_vbtd63_inc = os.environ.get(
        "PATCH_VBTD63_INC",
        os.path.join(os.path.dirname(os.path.abspath(__file__)), "vbtd_patch_vbtd63.inc"),
    )
    with open(tpl, "r", encoding="utf-8") as f:
        s = f.read()
    with open(patch_inc, "r", encoding="utf-8") as f:
        p = f.read().rstrip("\n")
    with open(patch_260820_inc, "r", encoding="utf-8") as f:
        p260820 = f.read().rstrip("\n")
    with open(patch_vbtd63_inc, "r", encoding="utf-8") as f:
        pvbtd63 = f.read().rstrip("\n")
    with open(cpaac_inc, "r", encoding="utf-8") as f:
        c = f.read().rstrip("\n")
    if hudshim_inc:
        with open(hudshim_inc, "r", encoding="utf-8") as f:
            h = f.read().rstrip("\n")
    else:
        h = 'HUDSHIM_SHA=""\nHUDSHIM_DLT_SHA=""\nHUDSHIM_REAL=/rw_data/om/mm/libdlt.real.so'

    def sub(old, new, why):
        nonlocal s
        n = s.count(old)
        if n != 1:
            sys.exit(f"substitution '{why}': found {n} occurrences (expected 1)")
        s = s.replace(old, new)

    q_ssid = shlex.quote(ssid)
    q_psk = shlex.quote(psk)

    sub("@@PATCH_INC@@", p, "patch blobs (260128)")
    sub("@@PATCH_260820_INC@@", p260820, "patch blobs (260820)")
    sub("@@PATCH_VBTD63_INC@@", pvbtd63, "patch blobs (vbtd-63)")
    sub("@@CPAAC_INC@@", c, "cpaac inc")
    sub("@@HUDSHIM_INC@@", h, "hudshim inc")
    sub("SSID=Hyundai-CarPlay; PSK=change-me-carplay", f"SSID={q_ssid}; PSK={q_psk}", "top SSID/PSK")
    sub("AP_PSK=ChangeMe-OwnerPSK", f"AP_PSK={q_psk}", "AP_PSK default")
    sub("DEFAULT_SSID=Hyundai-CarPlay", f"DEFAULT_SSID={q_ssid}", "DEFAULT_SSID fallback")

    leftover = sorted(set(re.findall(r"@@[A-Z0-9_]+@@", s)))
    if leftover:
        sys.exit(f"unsubstituted template token(s) remaining: {', '.join(leftover)}")

    with open(out, "w", encoding="utf-8") as f:
        f.write(s)
    print(f"wrote {out} ({len(s)} bytes)")


if __name__ == "__main__":
    main()
