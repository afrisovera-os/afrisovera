"""Make kernel/src/afriui/cluster_data.rs, the Unicode tables of the desk's grapheme cluster segmenter (afriui/cluster.rs;
DIRA_CELLTEXT_PLAN.md, call 69 cell_put_text). Runs in the cloud only. The fetch and pin helpers follow
tools/face/shape_src.py (the scripts engineer's), copied here rather than grown there.

    python3 tools/face/cluster_src.py --fetch <dir>          # download the pinned UCD files into <dir>, print their sha256
    python3 tools/face/cluster_src.py <ucd dir> <out.rs>     # check every pin, then write the tables
    python3 tools/face/cluster_src.py --sha <file>           # print a file's sha256 (pinning)

The kernel parses no Unicode data file. This tool reads, from the Unicode Character Database 16.0.0:
  - auxiliary/GraphemeBreakProperty.txt: Grapheme_Cluster_Break (UAX #29);
  - DerivedCoreProperties.txt: Indic_Conjunct_Break (InCB; rule GB9c, Unicode 15.1 and later);
  - emoji/emoji-data.txt: Extended_Pictographic (rule GB11);
  - EastAsianWidth.txt: W and F are two cells, everything else (A included) one;
and writes one sorted table of (lo, hi, packed) ranges, every code point not listed being Other, no InCB, not
pictographic, one cell. auxiliary/GraphemeBreakTest.txt is pinned too: fuzz-host's tests/grapheme.rs runs all of it.
The tables are from the Unicode Character Database under the Unicode License v3.
"""
import hashlib
import os
import sys
import urllib.request

UCD_VERSION = "16.0.0"
UCD_URL = "https://www.unicode.org/Public/16.0.0/ucd/"
# file: sha256 ("" until pinned: a --fetch run prints them; a build with an unpinned file refuses)
UCD_FILES = {
    "auxiliary/GraphemeBreakProperty.txt": "c29360bd6f7132811d701d29069541e827eb44bfc4c8fbde8c370d6982689dc1",
    "auxiliary/GraphemeBreakTest.txt": "ee2b9354d270ac061b29f09662cafea06341d77e704b8cc6bd72aaeeda363cb5",
    "DerivedCoreProperties.txt": "39d35161f2954497f69e08bdb9e701493f476a3d30222de20028feda36c1dabd",
    "emoji/emoji-data.txt": "f1365a5173eee18e1f98b240cdc492e84a25f1ce7e0c9d1094eb29c41a22696a",
    "EastAsianWidth.txt": "43adc76c0686a42cb370764eb8cfe2b2a45b10b855e5572a2db4a0eecce15d5b",
}

# packed value: bits 0-3 Grapheme_Cluster_Break, bits 4-5 InCB, bit 6 Extended_Pictographic, bit 7 two cells
GCB = ["Other", "CR", "LF", "Control", "Extend", "ZWJ", "Regional_Indicator", "Prepend", "SpacingMark",
       "L", "V", "T", "LV", "LVT"]
INCB = {"None": 0, "Linker": 1, "Consonant": 2, "Extend": 3}
MAX_CP = 0x10FFFF


def sha256(path):
    with open(path, "rb") as f:
        return hashlib.sha256(f.read()).hexdigest()


def fetch(dest):
    for rel in sorted(UCD_FILES):
        out = os.path.join(dest, rel)
        os.makedirs(os.path.dirname(out), exist_ok=True)
        with urllib.request.urlopen(UCD_URL + rel, timeout=60) as r, open(out, "wb") as f:
            f.write(r.read())
        print("%s  %s" % (sha256(out), rel))


def ranges(path, field_ok):
    """(lo, hi, fields) for every data line of a UCD file: `lo..hi ; a ; b # ...` or `cp ; a # ...`."""
    with open(path, encoding="utf-8") as f:
        for line in f:
            line = line.split("#", 1)[0].strip()
            if not line:
                continue
            parts = [p.strip() for p in line.split(";")]
            cps = parts[0]
            lo, hi = (cps.split("..") + [cps])[:2] if ".." in cps else (cps, cps)
            v = parts[1:]
            if field_ok(v):
                yield int(lo, 16), int(hi, 16), v


def check_version(path, base):
    with open(path, encoding="utf-8") as f:
        head = f.readline()
    if ("%s-%s" % (base, UCD_VERSION)) not in head:
        sys.exit("cluster_src: %s is not version %s (%s)" % (path, UCD_VERSION, head.strip()))


def build(ucd, out):
    for rel, pin in sorted(UCD_FILES.items()):
        p = os.path.join(ucd, rel)
        if not pin:
            sys.exit("cluster_src: %s has no pin yet (run --fetch and put its sha256 in UCD_FILES)" % rel)
        got = sha256(p)
        if got != pin:
            sys.exit("cluster_src: %s sha256 %s, pinned %s" % (rel, got, pin))
    write(ucd, out)


def write(ucd, out):
    val = bytearray(MAX_CP + 1)
    gbp = os.path.join(ucd, "auxiliary/GraphemeBreakProperty.txt")
    check_version(gbp, "GraphemeBreakProperty")
    for lo, hi, v in ranges(gbp, lambda v: True):
        g = GCB.index(v[0])
        for c in range(lo, hi + 1):
            val[c] = (val[c] & 0xF0) | g
    dcp = os.path.join(ucd, "DerivedCoreProperties.txt")
    check_version(dcp, "DerivedCoreProperties")
    for lo, hi, v in ranges(dcp, lambda v: v[0] == "InCB"):
        k = INCB[v[1]]
        for c in range(lo, hi + 1):
            val[c] = (val[c] & ~0x30 & 0xFF) | (k << 4)
    emo = os.path.join(ucd, "emoji/emoji-data.txt")
    for lo, hi, v in ranges(emo, lambda v: v[0] == "Extended_Pictographic"):
        for c in range(lo, hi + 1):
            val[c] |= 0x40
    eaw = os.path.join(ucd, "EastAsianWidth.txt")
    check_version(eaw, "EastAsianWidth")
    for lo, hi, v in ranges(eaw, lambda v: v[0] in ("W", "F")):
        for c in range(lo, hi + 1):
            val[c] |= 0x80
    rows = []
    c = 0
    while c <= MAX_CP:
        v = val[c]
        e = c
        while e + 1 <= MAX_CP and val[e + 1] == v:
            e += 1
        if v:
            rows.append((c, e, v))
        c = e + 1
    pins = sorted(UCD_FILES.items())
    with open(out, "w", encoding="utf-8", newline="\n") as f:
        w = lambda s="": f.write(s + "\n")
        w("//! Generated by tools/face/cluster_src.py from the Unicode Character Database %s (%s); do not edit." % (UCD_VERSION, UCD_URL))
        w("//! The tables of the desk's grapheme cluster segmenter (afriui/cluster.rs, UAX #29). Unicode License v3.")
        for rel, pin in pins:
            w("//! %s sha256 %s" % (rel, pin or "(unpinned)"))
        w("#![allow(dead_code)]")
        w("")
        w("/// The Unicode version these tables are from.")
        w('pub const UCD_VERSION: &str = "%s";' % UCD_VERSION)
        w("/// (lo, hi, packed) for every range that is not the default, sorted. packed: bits 0-3 Grapheme_Cluster_Break")
        w("/// (cluster.rs's G_ constants), bits 4-5 Indic_Conjunct_Break (1 Linker, 2 Consonant, 3 Extend), bit 6")
        w("/// Extended_Pictographic, bit 7 two cells (East_Asian_Width W or F).")
        w("pub static PROPS: [(u32, u32, u8); %d] = [" % len(rows))
        for lo, hi, v in rows:
            w("    (0x%05X, 0x%05X, 0x%02X)," % (lo, hi, v))
        w("];")
    print("cluster_src: %d ranges written to %s" % (len(rows), out))


def main():
    a = sys.argv[1:]
    if len(a) == 2 and a[0] == "--fetch":
        fetch(a[1])
    elif len(a) == 2 and a[0] == "--sha":
        print(sha256(a[1]))
    elif len(a) == 3 and a[0] == "--unpinned":
        # the first run only, before the pins exist: the tables from whatever was fetched, marked unpinned
        write(a[1], a[2])
    elif len(a) == 2:
        build(a[0], a[1])
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main()
