#!/usr/bin/env bash
# Safe updates (AFR-0010 section 7, 14 Nov 2026): a build marked for release must trust no demo key. The PC kernel
# with `--features pc,release` refuses to COMPILE while the update key table holds a demo key or the app publisher
# key is still the demo one (pc/update.rs, const checks). This suite proves the check is armed:
#   1. `cargo check --features pc` (the control) passes, so a failure below is the guard and nothing else;
#   2. `cargo check --features pc,release` fails, naming BOTH demo keys (the update key by its flag AND by its
#      bytes), with no other error;
#   3. `cargo check --features pc,releaseguard-plant` (a test-only planted row: the demo update key's bytes marked
#      `demo: false`) fails naming the planted row, so the byte check catches what the flag check cannot.
# When the owner's real keys land, step 2's expectation flips to "passes" in the same change.
#   scripts/pc-releaseguard-test.sh              # grader selftest, then the three checks
#   scripts/pc-releaseguard-test.sh --selftest   # grader selftest only
set -uo pipefail
cd "$(dirname "$0")/.."
T="${TMPDIR:-/tmp}"

UPD='release build refused: it trusts the DEMO update key \(AFR-0010 section 7\)'
APP='release build refused: it trusts the DEMO app publisher key \(AFR-0010 section 7\)'
BYTES="release build refused: a key table row holds the DEMO update key's bytes \(AFR-0010 section 7\)"
CAT='release build refused: it trusts the DEMO driver catalog key \(DRV-AI-2\)'
CAT_BYTES="release build refused: a driver catalog key table row holds the DEMO catalog key's bytes \(DRV-AI-2\)"
SW="release build refused: a test switch \(AFRI_TEST_FAIL or AFRI_RELEASE\) is set \(AFR-0010 section 7\)"
TA="release build refused: the test images' feature test-apps is set \\(AFR-0010 section 7\\)"
BA="release build refused: the bench images' feature bench-apps is set \\(AFR-0010 section 7\\)"
C0="release build refused: the compat test feature compat0 is set \\(AFR-0010 section 7\\)"
W0="release build refused: the Windows compat test feature win0 is set \\(AFR-0010 section 7\\)"
M0="release build refused: the macOS compat test feature mac0 is set \\(AFR-0010 section 7\\)"
WS="release build refused: the Wi-Fi test feature wifi-sim is set \\(AFR-0010 section 7\\)"
PLANT="release build refused: the planted row \(demo: false\) holds the DEMO update key's bytes \(AFR-0010 section 7\)"
CAT_PLANT="release build refused: the planted catalog row \(demo: false\) holds the DEMO catalog key's bytes \(DRV-AI-2\)"


others() { # the errors in a log other than the guard's own refusals
    grep -aE '^error(\[E[0-9]+\])?:' "$1" | grep -avE '^error\[E0080\]|^error: could not compile' || true
}

grade_feat() { # grade_feat <rc> <log> <pattern> <name>: a release build with a test/sim feature does not compile
    local fail=0 other
    [ "$1" -ne 0 ] || { echo "  FAIL: a release build with $4 COMPILED"; fail=1; }
    grep -aqE "$3" "$2" || { echo "  FAIL: the release build with $4 does not name the feature"; fail=1; }
    other="$(others "$2")"
    [ -z "$other" ] || { echo "  FAIL: the release build with $4 has another error: $(head -1 <<< "$other")"; fail=1; }
    return $fail
}

grade_sw() { # grade_sw <rc> <log>: a release build with a test switch set (safe updates U4) does not compile
    local fail=0
    [ "$1" -ne 0 ] || { echo "  FAIL: a release build with AFRI_TEST_FAIL set COMPILED"; fail=1; }
    grep -aqE "$SW" "$2" || { echo "  FAIL: the release build with AFRI_TEST_FAIL set does not name the test switch"; fail=1; }
    return $fail
}

grade_ta() { # grade_ta <rc> <log>: a release build of a test image (test-apps) does not compile (item 9)
    grade_feat "$1" "$2" "$TA" "test-apps"
}

grade_ba() { # grade_ba <rc> <log>: a release build of a bench image (bench-apps) does not compile
    grade_feat "$1" "$2" "$BA" "bench-apps"
}

grade_c0() {
    grade_feat "$1" "$2" "$C0" "compat0"
}

grade_w0() {
    grade_feat "$1" "$2" "$W0" "win0"
}

grade_m0() {
    grade_feat "$1" "$2" "$M0" "mac0"
}

grade_ws() {
    grade_feat "$1" "$2" "$WS" "wifi-sim"
}

grade_rig() { # grade_rig <qemu.rs> <vfs.rs>: release build never honours test-grants/test-* fw_cfg or unmounted fallback fixtures (Condition 3.1)
    python3 - "$1" "$2" << 'PYRIG'
import sys
q = open(sys.argv[1]).read()
v = open(sys.argv[2]).read()
fail = 0
def check_fn(src, name):
    idx = src.find(f"pub fn {name}(")
    if idx < 0:
        print(f"  FAIL: missing pub fn {name}")
        return False
    nxt = src.find("\npub fn ", idx + 1)
    body = src[idx:] if nxt < 0 else src[idx:nxt]
    if '#[cfg(feature = "release")]' not in body or "is_test_rig_fw_cfg" not in body:
        print(f"  FAIL: {name} lacks #[cfg(feature = \"release\")] is_test_rig_fw_cfg guard")
        return False
    return True
ridx = q.find("fn is_test_rig_fw_cfg(")
if ridx < 0:
    print("  FAIL: qemu.rs missing fn is_test_rig_fw_cfg")
    fail = 1
else:
    rnxt = q.find("\npub fn ", ridx + 1)
    rbody = q[ridx:] if rnxt < 0 else q[ridx:rnxt]
    if 'starts_with(b"opt/afrisovera/")' not in rbody:
        print('  FAIL: qemu.rs is_test_rig_fw_cfg missing starts_with(b"opt/afrisovera/")')
        fail = 1
if not check_fn(q, "fw_cfg_file") or not check_fn(q, "fw_cfg_read_file"):
    fail = 1
for fn in ("scope_stat", "scope_read_at"):
    idx = v.find(f"pub fn {fn}(")
    if idx < 0:
        print(f"  FAIL: vfs.rs missing {fn}")
        fail = 1
        continue
    nxt = v.find("\nfn ", idx + 1)
    nxt2 = v.find("\npub fn ", idx + 1)
    ends = [x for x in (nxt, nxt2) if x > 0]
    body = v[idx:min(ends)] if ends else v[idx:]
    if "opt/afrisovera/test-grants" not in body or "fallback_scope_bytes" not in body:
        print(f"  FAIL: vfs.rs {fn} fallback_scope_bytes not gated behind test-grants")
        fail = 1
sys.exit(fail)
PYRIG
}

grade() { # grade <control rc> <control log> <release rc> <release log> <plant rc> <plant log>
    local fail=0 other
    [ "$1" -eq 0 ] || { echo "  FAIL: the control build (--features pc) did not pass"; fail=1; }
    grep -aqE "release build refused" "$2" && { echo "  FAIL: the control build names a release refusal"; fail=1; }
    [ "$3" -ne 0 ] || { echo "  FAIL: the release build COMPILED while it trusts demo keys"; fail=1; }
    grep -aqE "$UPD" "$4" || { echo "  FAIL: the release build does not name the demo update key (flag)"; fail=1; }
    grep -aqE "$BYTES" "$4" || { echo "  FAIL: the release build does not name the demo update key's bytes"; fail=1; }
    grep -aqE "$APP" "$4" || { echo "  FAIL: the release build does not name the demo app publisher key"; fail=1; }
    grep -aqE "$CAT" "$4" || { echo "  FAIL: the release build does not name the demo driver catalog key (flag)"; fail=1; }
    grep -aqE "$CAT_BYTES" "$4" || { echo "  FAIL: the release build does not name the demo driver catalog key's bytes"; fail=1; }
    grep -aqE "$PLANT" "$4" && { echo "  FAIL: the release build names the planted row (the test feature leaked)"; fail=1; }
    grep -aqE "$CAT_PLANT" "$4" && { echo "  FAIL: the release build names the planted catalog row (the test feature leaked)"; fail=1; }
    other="$(others "$4")"
    [ -z "$other" ] || { echo "  FAIL: the release build has another error: $(head -1 <<< "$other")"; fail=1; }
    [ "$5" -ne 0 ] || { echo "  FAIL: the planted-row build COMPILED"; fail=1; }
    grep -aqE "$PLANT" "$6" || { echo "  FAIL: the byte check did not catch the planted row (demo: false)"; fail=1; }
    grep -aqE "$CAT_PLANT" "$6" || { echo "  FAIL: the byte check did not catch the planted catalog row (demo: false)"; fail=1; }
    other="$(others "$6")"
    [ -z "$other" ] || { echo "  FAIL: the planted-row build has another error: $(head -1 <<< "$other")"; fail=1; }
    return $fail
}

selftest() {
    local W pass=0 bad=0
    W="$(mktemp -d "$T/pc-releaseguard-st.XXXXXX")"
    printf '    Finished `dev` profile\n' > "$W/ok.log"
    {
        echo 'error[E0080]: evaluation panicked: release build refused: it trusts the DEMO update key (AFR-0010 section 7)'
        echo "error[E0080]: evaluation panicked: release build refused: a key table row holds the DEMO update key's bytes (AFR-0010 section 7)"
        echo 'error[E0080]: evaluation panicked: release build refused: it trusts the DEMO app publisher key (AFR-0010 section 7)'
        echo 'error[E0080]: evaluation panicked: release build refused: it trusts the DEMO driver catalog key (DRV-AI-2)'
        echo "error[E0080]: evaluation panicked: release build refused: a driver catalog key table row holds the DEMO catalog key's bytes (DRV-AI-2)"
        echo "error: could not compile \`mansa-kernel\` (bin \"mansa-pc\") due to 5 previous errors"
    } > "$W/rel.log"
    {
        cat "$W/rel.log"
        echo "error[E0080]: evaluation panicked: release build refused: the planted row (demo: false) holds the DEMO update key's bytes (AFR-0010 section 7)"
        echo "error[E0080]: evaluation panicked: release build refused: the planted catalog row (demo: false) holds the DEMO catalog key's bytes (DRV-AI-2)"
    } > "$W/plant.log"
    sed '/app publisher/d' "$W/rel.log" > "$W/noapp.log"
    sed '/DEMO update key.*bytes/d' "$W/rel.log" > "$W/nobytes.log"
    sed '/DEMO catalog key.*bytes/d' "$W/rel.log" > "$W/nocatbytes.log"
    { cat "$W/rel.log"; echo 'error[E0425]: cannot find value `x` in this scope'; } > "$W/other.log"
    { cat "$W/plant.log"; echo 'error[E0425]: cannot find value `x` in this scope'; } > "$W/plantother.log"
    arm() { # arm <name> <expect green|red> <control rc> <log> <release rc> <log> <plant rc> <log>
        local got=red
        grade "$3" "$W/$4" "$5" "$W/$6" "$7" "$W/$8" > "$W/out" 2>&1 && got=green
        if [ "$got" = "$2" ]; then pass=$((pass+1)); echo "    arm $1: $got (expected $2) OK"
        else bad=$((bad+1)); echo "    arm $1: $got but expected $2  <-- GRADER BUG"; sed 's/^/      /' "$W/out"; fi
    }
    arm all-good        green 0 ok.log  101 rel.log       101 plant.log
    arm release-built   red   0 ok.log  0   ok.log        101 plant.log
    arm control-red     red   1 ok.log  101 rel.log       101 plant.log
    arm no-app-key      red   0 ok.log  101 noapp.log     101 plant.log
    arm no-bytes-check  red   0 ok.log  101 nobytes.log   101 plant.log
    arm no-cat-bytes    red   0 ok.log  101 nocatbytes.log 101 plant.log
    arm other-error     red   0 ok.log  101 other.log     101 plant.log
    arm control-names   red   0 rel.log 101 rel.log       101 plant.log
    arm plant-built     red   0 ok.log  101 rel.log       0   ok.log
    arm plant-missed    red   0 ok.log  101 rel.log       101 rel.log
    arm plant-leaked    red   0 ok.log  101 plant.log     101 plant.log
    arm plant-other     red   0 ok.log  101 rel.log       101 plantother.log
    { cat "$W/rel.log"; echo 'error[E0080]: evaluation panicked: release build refused: a test switch (AFRI_TEST_FAIL or AFRI_RELEASE) is set (AFR-0010 section 7)'; } > "$W/sw.log"
    if grade_sw 101 "$W/sw.log" > /dev/null 2>&1; then pass=$((pass+1)); echo "    arm switch-refused: green (expected green) OK"; else bad=$((bad+1)); echo "    arm switch-refused: red  <-- GRADER BUG"; fi
    if grade_sw 0 "$W/ok.log" > /dev/null 2>&1; then bad=$((bad+1)); echo "    arm switch-built: green  <-- GRADER BUG"; else pass=$((pass+1)); echo "    arm switch-built: red (expected red) OK"; fi
    if grade_sw 101 "$W/rel.log" > /dev/null 2>&1; then bad=$((bad+1)); echo "    arm switch-unnamed: green  <-- GRADER BUG"; else pass=$((pass+1)); echo "    arm switch-unnamed: red (expected red) OK"; fi
    { cat "$W/rel.log"; echo "error[E0080]: evaluation panicked: release build refused: the test images' feature test-apps is set (AFR-0010 section 7)"; } > "$W/ta.log"
    if grade_ta 101 "$W/ta.log" > /dev/null 2>&1; then pass=$((pass+1)); echo "    arm testapps-refused: green (expected green) OK"; else bad=$((bad+1)); echo "    arm testapps-refused: red  <-- GRADER BUG"; fi
    if grade_ta 101 "$W/rel.log" > /dev/null 2>&1; then bad=$((bad+1)); echo "    arm testapps-unnamed: green  <-- GRADER BUG"; else pass=$((pass+1)); echo "    arm testapps-unnamed: red (expected red) OK"; fi
    { cat "$W/rel.log"; echo "error[E0080]: evaluation panicked: release build refused: the bench images' feature bench-apps is set (AFR-0010 section 7)"; } > "$W/ba.log"
    if grade_ba 101 "$W/ba.log" > /dev/null 2>&1; then pass=$((pass+1)); echo "    arm benchapps-refused: green (expected green) OK"; else bad=$((bad+1)); echo "    arm benchapps-refused: red  <-- GRADER BUG"; fi
    if grade_ba 101 "$W/rel.log" > /dev/null 2>&1; then bad=$((bad+1)); echo "    arm benchapps-unnamed: green  <-- GRADER BUG"; else pass=$((pass+1)); echo "    arm benchapps-unnamed: red (expected red) OK"; fi
    if grade_ba 0 "$W/ok.log" > /dev/null 2>&1; then bad=$((bad+1)); echo "    arm benchapps-built: green  <-- GRADER BUG"; else pass=$((pass+1)); echo "    arm benchapps-built: red (expected red) OK"; fi
    { cat "$W/rel.log"; echo "error[E0080]: evaluation panicked: release build refused: the compat test feature compat0 is set (AFR-0010 section 7)"; } > "$W/c0.log"
    if grade_c0 101 "$W/c0.log" > /dev/null 2>&1; then pass=$((pass+1)); echo "    arm compat0-refused: green (expected green) OK"; else bad=$((bad+1)); echo "    arm compat0-refused: red  <-- GRADER BUG"; fi
    if grade_c0 101 "$W/rel.log" > /dev/null 2>&1; then bad=$((bad+1)); echo "    arm compat0-unnamed: green  <-- GRADER BUG"; else pass=$((pass+1)); echo "    arm compat0-unnamed: red (expected red) OK"; fi
    { cat "$W/rel.log"; echo "error[E0080]: evaluation panicked: release build refused: the Windows compat test feature win0 is set (AFR-0010 section 7)"; } > "$W/w0.log"
    if grade_w0 101 "$W/w0.log" > /dev/null 2>&1; then pass=$((pass+1)); echo "    arm win0-refused: green (expected green) OK"; else bad=$((bad+1)); echo "    arm win0-refused: red  <-- GRADER BUG"; fi
    if grade_w0 101 "$W/rel.log" > /dev/null 2>&1; then bad=$((bad+1)); echo "    arm win0-unnamed: green  <-- GRADER BUG"; else pass=$((pass+1)); echo "    arm win0-unnamed: red (expected red) OK"; fi
    { cat "$W/rel.log"; echo "error[E0080]: evaluation panicked: release build refused: the macOS compat test feature mac0 is set (AFR-0010 section 7)"; } > "$W/m0.log"
    if grade_m0 101 "$W/m0.log" > /dev/null 2>&1; then pass=$((pass+1)); echo "    arm mac0-refused: green (expected green) OK"; else bad=$((bad+1)); echo "    arm mac0-refused: red  <-- GRADER BUG"; fi
    if grade_m0 101 "$W/rel.log" > /dev/null 2>&1; then bad=$((bad+1)); echo "    arm mac0-unnamed: green  <-- GRADER BUG"; else pass=$((pass+1)); echo "    arm mac0-unnamed: red (expected red) OK"; fi
    { cat "$W/rel.log"; echo "error[E0080]: evaluation panicked: release build refused: the Wi-Fi test feature wifi-sim is set (AFR-0010 section 7)"; } > "$W/ws.log"
    if grade_ws 101 "$W/ws.log" > /dev/null 2>&1; then pass=$((pass+1)); echo "    arm wifisim-refused: green (expected green) OK"; else bad=$((bad+1)); echo "    arm wifisim-refused: red  <-- GRADER BUG"; fi
    if grade_ws 101 "$W/rel.log" > /dev/null 2>&1; then bad=$((bad+1)); echo "    arm wifisim-unnamed: green  <-- GRADER BUG"; else pass=$((pass+1)); echo "    arm wifisim-unnamed: red (expected red) OK"; fi
    cat > "$W/qemu_ok.rs" << 'QEOF'
#[cfg(feature = "release")]
fn is_test_rig_fw_cfg(n: &[u8]) -> bool { n.starts_with(b"opt/afrisovera/") }
pub fn fw_cfg_file(name: &[u8]) -> bool { #[cfg(feature = "release")] if is_test_rig_fw_cfg(name) { return false; } false }
pub fn fw_cfg_read_file(name: &[u8], out: &mut [u8]) -> Option<usize> { #[cfg(feature = "release")] if is_test_rig_fw_cfg(name) { return None; } None }
QEOF
    cat > "$W/qemu_bad.rs" << 'QEOF'
pub fn fw_cfg_file(name: &[u8]) -> bool { false }
pub fn fw_cfg_read_file(name: &[u8], out: &mut [u8]) -> Option<usize> { None }
QEOF
    cat > "$W/vfs_ok.rs" << 'VEOF'
pub fn scope_stat() { if !crate::qemu::fw_cfg_file(b"opt/afrisovera/test-grants") { return; } let _ = fallback_scope_bytes(); }
pub fn scope_read_at() { if !crate::qemu::fw_cfg_file(b"opt/afrisovera/test-grants") { return; } let _ = fallback_scope_bytes(); }
fn fallback_scope_bytes() {}
VEOF
    if grade_rig "$W/qemu_ok.rs" "$W/vfs_ok.rs" > /dev/null 2>&1; then pass=$((pass+1)); echo "    arm rig-guarded: green (expected green) OK"; else bad=$((bad+1)); echo "    arm rig-guarded: red  <-- GRADER BUG"; fi
    if grade_rig "$W/qemu_bad.rs" "$W/vfs_ok.rs" > /dev/null 2>&1; then bad=$((bad+1)); echo "    arm rig-unguarded: green  <-- GRADER BUG"; else pass=$((pass+1)); echo "    arm rig-unguarded: red (expected red) OK"; fi
    rm -rf "$W"
    echo "  grader selftest: $pass ok / $bad FAIL"
    [ "$bad" -eq 0 ] && [ "$pass" -eq 30 ]
}

echo "== PC safe updates: release guard against demo keys (AFR-0010 section 7) =="
if ! selftest; then echo "PC RELEASEGUARD TEST FAILED (grader selftest); no build spent"; exit 1; fi
[ "${1:-}" = "--selftest" ] && { echo "PC RELEASEGUARD SELFTEST ONLY; no measurement taken"; exit 0; }

W="$(mktemp -d "$T/pc-releaseguard.XXXXXX")"
# its own target folder, so the main build's artifacts are left as they are
TD=target/releaseguard
chk() { cargo check -p mansa-kernel --bin mansa-pc --features "$1" --target x86_64-unknown-uefi --target-dir "$TD" > "$W/$2.log" 2>&1; }
mkdir -p "$W/compat0" "$W/win0" "$W/mac0"
for f in b hello0.cpio fault0.cpio bench0.cpio mprot0.cpio mprot1.cpio lua_base.cpio clock1.cpio fs0.cpio fs1.cpio fs2.cpio sqlite3_base.cpio busybox_base.cpio; do
    : > "$W/compat0/$f"
done
for f in wb win_hello0.cpio win_file0.cpio win_caps0.cpio win_raw_sys0.cpio; do
    : > "$W/win0/$f"
done
for f in dm mac_hello1.cpio mac_file1.cpio mac_heap_time1.cpio mac_wx_rawsys1.cpio; do
    : > "$W/mac0/$f"
done
chk pc control; crc=$?
chk pc,release release; rrc=$?
chk pc,releaseguard-plant plant; prc=$?
AFRI_TEST_FAIL=selftest chk pc,release testsw; src=$?
chk pc,release,test-apps testapps; trc=$?
chk pc,release,bench-apps benchapps; brc=$?
chk pc,bench-apps benchctl; bcrc=$?
DARAJA_BRIDGE_BIN="$W/compat0/b" DARAJA_BUNDLE_DIR="$W/compat0" chk pc,release,compat0 compat0; c0rc=$?
DARAJA_BRIDGE_BIN="$W/compat0/b" DARAJA_BUNDLE_DIR="$W/compat0" chk pc,compat0 c0ctl; c0crc=$?
DARAJA_WIN_BRIDGE_BIN="$W/win0/wb" DARAJA_WIN_BUNDLE_DIR="$W/win0" chk pc,release,win0 win0; w0rc=$?
DARAJA_WIN_BRIDGE_BIN="$W/win0/wb" DARAJA_WIN_BUNDLE_DIR="$W/win0" chk pc,win0 w0ctl; w0crc=$?
DARAJA_MAC_BRIDGE_BIN="$W/mac0/dm" DARAJA_MAC_BUNDLE_DIR="$W/mac0" chk pc,release,mac0 mac0; m0rc=$?
DARAJA_MAC_BRIDGE_BIN="$W/mac0/dm" DARAJA_MAC_BUNDLE_DIR="$W/mac0" chk pc,mac0 m0ctl; m0crc=$?
chk pc,release,wifi-sim wifisim; wsrc=$?
chk pc,wifi-sim wsctl; wscrc=$?
grep -aE "bench images' feature" "$W/benchapps.log" | sed "s/^/  benchapps | /"
echo "  bench control (pc,bench-apps): exit $bcrc; bench release (pc,release,bench-apps): exit $brc"
grep -aE "compat0 is set" "$W/compat0.log" | sed "s/^/  compat0 | /"
echo "  compat0 control (pc,compat0): exit $c0crc; compat0 release (pc,release,compat0): exit $c0rc"
grep -aE "win0 is set" "$W/win0.log" | sed "s/^/  win0 | /"
echo "  win0 control (pc,win0): exit $w0crc; win0 release (pc,release,win0): exit $w0rc"
grep -aE "mac0 is set" "$W/mac0.log" | sed "s/^/  mac0 | /"
echo "  mac0 control (pc,mac0): exit $m0crc; mac0 release (pc,release,mac0): exit $m0rc"
grep -aE "wifi-sim is set" "$W/wifisim.log" | sed "s/^/  wifisim | /"
echo "  wifi-sim control (pc,wifi-sim): exit $wscrc; wifi-sim release (pc,release,wifi-sim): exit $wsrc"
grep -aE "test images' feature" "$W/testapps.log" | sed "s/^/  testapps | /"
grep -aE "test switch" "$W/testsw.log" | sed "s/^/  testsw | /"
echo "  control (pc): exit $crc; release (pc,release): exit $rrc; planted row (pc,releaseguard-plant): exit $prc"
grep -aE '^error' "$W/release.log" | sed 's/^/  release | /'
grep -aE 'planted' "$W/plant.log" | sed 's/^/  plant | /'
if grade "$crc" "$W/control.log" "$rrc" "$W/release.log" "$prc" "$W/plant.log" && grade_sw "$src" "$W/testsw.log" && grade_ta "$trc" "$W/testapps.log" \
    && grade_ba "$brc" "$W/benchapps.log" && [ "$bcrc" -eq 0 ] \
    && grade_c0 "$c0rc" "$W/compat0.log" && [ "$c0crc" -eq 0 ] \
    && grade_w0 "$w0rc" "$W/win0.log" && [ "$w0crc" -eq 0 ] \
    && grade_m0 "$m0rc" "$W/mac0.log" && [ "$m0crc" -eq 0 ] \
    && grade_ws "$wsrc" "$W/wifisim.log" && [ "$wscrc" -eq 0 ] \
    && grade_rig kernel/src/pc/qemu.rs kernel/src/vfs.rs; then
    rm -rf "$W"
    echo "PC RELEASEGUARD TEST PASSED"
    exit 0
fi
echo "  logs kept in $W"
tail -20 "$W/control.log" | sed 's/^/  control | /'
echo "PC RELEASEGUARD TEST FAILED"
exit 1
