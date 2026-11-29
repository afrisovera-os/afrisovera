#!/usr/bin/env python3
"""The report's Wi-Fi privacy check for suite pc-wifi-sim (W6; the security engineer's rule and the architect's
verdict of 21 Nov 2026): no network's BSSID whole and no network's name may leave the PC in a report.

    wifi-report-privacy.py <folder of received reports>   -> "PRIVACY OK ..." or "PRIVACY FAIL: ..." lines
    wifi-report-privacy.py --selftest

The test image's networks (kernel/src/pc/wifisim.rs) are three AfriSim networks and six hostile names. The check is
not empty: the report must hold the latest console with the scan in it (its header line and the BSSIDs cut to their
first three bytes), so a report that simply left the scan out cannot pass.
"""
import os
import re
import sys

NAMES = [
    b"AfriSim",                  # AfriSim, AfriSim-open, AfriSim-wpa3
    b"Mama's net",
    b"x ch 6 y",
    b"passphrase for 'x",
    b"4 network(s) heard",
    b"   leading",
    "ÑÑ".encode(),     # any two letters of the 32-byte name
]
PASS = b"sim-passphrase-1"
FULL_MAC = re.compile(rb"02[:-]5a[:-]51[:-]4d[:-]00[:-]0[0-9a-f]", re.I)
CUT_MAC = b"02:5a:51:--:--:--"
SCAN_HEAD = re.compile(rb"wifi scan: 9 network\(s\) heard")


def check(reports):
    """reports: a list of (name, bytes). Returns a list of failures (empty: passed)."""
    bad = []
    if not reports:
        return ["no report reached the receiver"]
    for name, b in reports:
        if b"== latest console (" not in b:
            bad.append("%s: the latest console is not in the report, so the scan is not either" % name)
        if not SCAN_HEAD.search(b):
            bad.append("%s: the scan's header line is not in the report (nothing to check)" % name)
        if b.count(CUT_MAC) < 9:
            bad.append("%s: fewer than nine BSSIDs cut to their first three bytes" % name)
        if b"\n== end of report (" not in b:
            bad.append("%s: no end line" % name)
        m = FULL_MAC.search(b)
        if m:
            bad.append("%s: a whole BSSID left the PC: %s" % (name, m.group(0).decode()))
        for n in NAMES:
            if n in b:
                bad.append("%s: a network name left the PC: %r" % (name, n.decode("utf-8", "replace")))
        if PASS in b:
            bad.append("%s: the passphrase left the PC" % name)
    return bad


def selftest():
    rows = "\n".join("  %-24s 02:5a:51:--:--:-- ch  6  -40 dBm  open (no password)" % ("*" * 6) for _ in range(9))
    good = ("AfriSovera field report\n== latest console (the last 16 KiB) ==\n"
            "afrisovera> wifi scan\nwifi scan: 9 network(s) heard\n" + rows +
            "\nafrisovera> wifi connect *******\nwifi status: connected to '*******' 02:5a:51:--:--:-- channel 6\n"
            "\n== end of report (900 bytes before this line) ==\n").encode()
    cases = {
        "good": (good, True),
        "whole BSSID": (good.replace(b"02:5a:51:--:--:--", b"02:5a:51:4d:00:04", 1), False),
        "plain name": (good.replace(b"connected to '*******'", b"connected to 'AfriSim'"), False),
        "typed name": (good.replace(b"wifi connect *******", b"wifi connect AfriSim"), False),
        "quote name": (good + b"Mama's net\n", False),
        "ch name": (good + b"  x ch 6 y\n", False),
        "prompt name": (good + b"passphrase for 'x\n", False),
        "header name": (good.replace(b"\nafrisovera> wifi connect", b"\n  4 network(s) heard\nafrisovera> wifi connect"), False),
        "spaces name": (good + b"   leading\n", False),
        "utf8 name": (good + "ÑÑÑ".encode(), False),
        "passphrase": (good + PASS, False),
        "no console": (good.replace(b"== latest console (", b"== latest console: left out"), False),
        "no scan": (good.replace(b"wifi scan: 9 network(s) heard", b"wifi scan: 0 network(s) heard"), False),
        "no end": (good.replace(b"== end of report (", b"== cut ("), False),
    }
    ok = fail = 0
    for k, (b, want) in cases.items():
        got = not check([(k, b)])
        if got == want:
            ok += 1
        else:
            fail += 1
            print("  FAIL selftest: %s was %s" % (k, "accepted" if got else "refused"), check([(k, b)]))
    if check([]) == []:
        fail += 1
        print("  FAIL selftest: no reports was accepted")
    else:
        ok += 1
    print("  privacy selftest: %d ok / %d FAIL" % (ok, fail))
    return fail == 0


def main():
    if sys.argv[1:] == ["--selftest"]:
        sys.exit(0 if selftest() else 1)
    d = sys.argv[1]
    reports = [(f, open(os.path.join(d, f), "rb").read()) for f in sorted(os.listdir(d)) if f.endswith(".txt")]
    bad = check(reports)
    for b in bad:
        print("PRIVACY FAIL: " + b)
    if not bad:
        print("PRIVACY OK: %d report(s); no whole BSSID, no network name, no passphrase; the scan was in each" % len(reports))
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
