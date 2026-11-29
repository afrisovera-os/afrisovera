#!/usr/bin/env bash
# c2-ratchet: C2's count of the places the PC kernel still assumes "virtual equals physical" (the architect's verdict on
# C2_UPPER_HALF_PLAN, 22 Nov 2026, condition 2). It fails if the count rises above the baseline; each step 1a to 1h
# lowers it (and lowers the baseline in the same commit), and step 7 needs 0.
#
# A site is one source line, in the files the PC kernel builds (kernel/src/pc/, and the shared heap.rs, virtio.rs and
# framebuffer.rs), that
#   R1. casts anything to a raw pointer (`as *const` or `as *mut`): a number turned into an address the kernel reads, or
#   R2. turns a pointer into a number (`addr_of!`, `as_ptr()` or `as_mut_ptr()` ... `as u64`, `as usize` or `as u32`):
#       an address handed on, perhaps to a device.
# Not counted: comment-only lines, the helpers themselves (pc/mem.rs, pc/mmio.rs), and a line marked `// c2: <reason>`
# that says why it is not physical (a pointer-to-pointer cast, an offset inside one object). Converting a site to
# mem::virt_of, mem::phys_of or mmio::map removes it; marking one needs its reason.
# 0 IS NOT PROOF BY ITSELF (the architect, 22 Nov 2026): a pointer held in a variable and cast to a number later, on
# another line, is invisible to R2, so a count of 0 at step 7 does not show that no virtual-equals-physical use is
# left. The real backstop is the poison boot (C2 step 3, and again after step 4), which runs the kernel with the 1:1
# map gone. Read 0 here as "the patterns found none", never as "done".
#   scripts/c2-ratchet-test.sh              # the selftest, then the count against scripts/lib/c2-ratchet-baseline.txt
#   scripts/c2-ratchet-test.sh --list       # every site counted, by file and line
#   scripts/c2-ratchet-test.sh --selftest   # the selftest only
set -uo pipefail
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"
BASE_FILE=scripts/lib/c2-ratchet-baseline.txt

R1='as \*(const|mut)\b'
# within one argument: `copy(b.as_ptr(), mem::virt_of(d as u64), n)` pairs the source slice with the next argument's
# cast, a converted line (C2 step 1b found five); a comma ends the match (C2 step 1b, 22 Nov 2026)
R2='(addr_of(_mut)?!|\bas_ptr\(\)|\bas_mut_ptr\(\))[^;,]*\bas (u64|usize|u32)\b'

sites() { # sites <files...>: file:line:text for every counted site
    grep -nHE "$R1|$R2" "$@" 2> /dev/null \
        | grep -vE '^[^:]+:[0-9]+:[[:space:]]*//' \
        | grep -v '// c2: '
}

files() {
    find kernel/src/pc -name '*.rs' ! -name mem.rs ! -name mmio.rs | sort
    printf '%s\n' kernel/src/heap.rs kernel/src/virtio.rs kernel/src/framebuffer.rs
}

selftest() {
    local D n
    D="$(mktemp -d "$T/c2-ratchet-selftest.XXXXXX")" || return 1
    cat > "$D/a.rs" << 'EOF'
let t = pa as *mut u64;
let d = core::ptr::addr_of!(RING) as u64;
let q = buf.as_ptr() as usize + 16;
let p = obj.as_ptr() as *const u8; // c2: a pointer-to-pointer cast inside one object
// let old = pa as *mut u8;
let n = len as u64;
let v = crate::mem::virt_of(pa);
EOF
    # the architect's two cases for R2's comma rule (C2 step 1b, 22 Nov 2026): a pointer in one argument and a
    # number cast in the next is NOT a site (the converted copy; master's rtl8169.rs:378 shape); a real
    # pointer-to-number in a second argument still IS one
    cat > "$D/b.rs" << 'EOF'
core::ptr::copy_nonoverlapping(b.as_ptr(), crate::mem::virt_of(d as u64), b.len());
write_volatile(addr_of_mut!((*dsc).opts1), OWN | end | n as u32);
dma_post(ring, buf.as_ptr() as u64);
EOF
    n="$(sites "$D/a.rs" | wc -l)"
    local nb hit
    nb="$(sites "$D/b.rs" | wc -l)"
    hit="$(sites "$D/b.rs" | grep -c 'dma_post')"
    rm -rf "$D"
    if [ "$n" -eq 3 ] && [ "$nb" -eq 1 ] && [ "$hit" -eq 1 ]; then
        echo "  ratchet selftest: 3 sites in the first sample (a cast to a pointer, two pointers to numbers); in the"
        echo "  comma sample, the two false pairs are not counted and the pointer cast in a second argument is"
        return 0
    fi
    echo "  FAIL ratchet selftest: $n sites in the first sample (want 3); $nb in the comma sample (want 1, the dma_post line: $hit)"
    return 1
}

echo "== c2-ratchet: the PC kernel's virtual-equals-physical sites (C2 condition 2) =="
selftest || { echo "C2 RATCHET TEST FAILED (selftest)"; exit 1; }
[ "${1:-}" = "--selftest" ] && { echo "C2 RATCHET SELFTEST ONLY"; exit 0; }
mapfile -t F < <(files)
if [ "${1:-}" = "--list" ]; then
    sites "${F[@]}"
    exit 0
fi
total="$(sites "${F[@]}" | wc -l)"
# the exemptions, shown beside the count (the architect, 22 Nov): a `// c2:` mark that hides a real site would show
# here as a rising number, so each review sees both
exempt="$(grep -hE '// c2: ' "${F[@]}" 2> /dev/null | wc -l)"
base="$(grep -oE '^[0-9]+' "$BASE_FILE" 2> /dev/null | head -1)"
echo "  sites now: $total; baseline: ${base:-none}; lines marked '// c2:' (exempt): $exempt"
sites "${F[@]}" | cut -d: -f1 | sort | uniq -c | sort -rn | head -12 | sed 's/^/  /'
if [ -z "$base" ]; then
    echo "C2 RATCHET TEST FAILED (no baseline in $BASE_FILE)"
    exit 1
fi
if [ "$total" -gt "$base" ]; then
    echo "  the count rose by $((total - base)): a new raw address. Use mem::virt_of, mem::phys_of or mmio::map, or mark"
    echo "  the line '// c2: <why it is not physical>'. scripts/c2-ratchet-test.sh --list shows every site."
    echo "C2 RATCHET TEST FAILED"
    exit 1
fi
[ "$total" -lt "$base" ] && echo "  lower: set $BASE_FILE to $total in this commit, so the ratchet holds it"
echo "C2 RATCHET TEST PASSED"
exit 0
