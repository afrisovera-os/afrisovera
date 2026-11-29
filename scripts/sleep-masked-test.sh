#!/usr/bin/env bash
# sleep-masked: an EL0 SYS_SLEEP does not hold IRQs masked, and a process ended while asleep is never woken (the
# architect's finding of 22 Nov 2026 and his choice (A), SLEEP_IRQ_PLAN.md). Before the fix, SYS_SLEEP spun at EL1
# with IRQs masked for up to 5 s; now the process is BlockedSleep and idle waits on wfi with IRQs open.
#
# One boot, two commands:
#   `sleepgap`: an EL0 process sleeps 1000 ms. Graded: the kernel's "slept" line says 1000 to 1020 ms (asked 1000ms),
#     and the longest gap between core 0's timer ticks meanwhile is at most 20 ms (the masked-time rule).
#   `sleepgap kill`: the sleeper is ended about 200 ms in (as Close anyway ends a process), the slot runs the 300 ms
#     sleep app, and the run waits past the ended sleeper's wake time. Graded: it was asleep when ended; exactly one
#     sleeper was woken in all (the new program); the new program slept ~300 ms; no "asked 1000ms" line after the
#     kill; P3 is dead at the end.
# The control is the old code (the masked spin): the gap is then about 1000 ms and this suite must fail.
set -uo pipefail
cd "$(dirname "$0")/.."

BIN="target/aarch64-unknown-none/debug/mansa-kernel"
cargo build -p mansa-kernel 2>&1 | tail -1

qemu-system-aarch64 -M virt -cpu cortex-a72 -smp 1 -m 256M \
    -global virtio-mmio.force-legacy=false -device ramfb -display none \
    -serial tcp:127.0.0.1:4692,server,nowait \
    -qmp tcp:127.0.0.1:4693,server,nowait -kernel "$BIN" &
QPID=$!
. "$(dirname "$0")/lib/afrish-boot.sh"
afrish_wait_boot
OUT="${TMPDIR:-/tmp}/sleep-masked.out"
python3 scripts/shell-demo.py 4692 4693 "${TMPDIR:-/tmp}/sleep-masked.png" "sleepgap" "sleepgap kill" "echo alive" > "$OUT" 2>&1
kill "$QPID" 2>/dev/null
wait "$QPID" 2>/dev/null

grep -aE '^\s*\[P[0-9]+ @EL0\] slept|^\[sleep\]' "$OUT" | sed 's/^/  | /'

python3 - "$OUT" <<'PY'
import re, sys
s = open(sys.argv[1], "rb").read().decode("latin1").replace("\r", "")
fail = []
if "KERNEL PANIC" in s or "panicked" in s:
    fail.append("the kernel panicked")
# split at the second command: what `sleepgap` printed, then what `sleepgap kill` printed
i = s.find("sleepgap kill")
a, b = (s[:i], s[i:]) if i >= 0 else (s, "")
m = re.search(r"slept (\d+)ms \(asked 1000ms\)", a)
if not m:
    fail.append("sleepgap: no 'slept <n>ms (asked 1000ms)' line")
elif not 1000 <= int(m.group(1)) <= 1020:
    fail.append("sleepgap: slept %s ms, not 1000 to 1020" % m.group(1))
g = re.search(r"\[sleep\] P3 slept by SYS_SLEEP\(1000\); the run took (\d+) ms; the longest gap between ticks (\d+) us", a)
if not g:
    fail.append("sleepgap: no '[sleep] ... the longest gap between ticks' line")
else:
    gap = int(g.group(2))
    if gap > 20000:
        fail.append("sleepgap: the longest gap between ticks was %d us (over 20 ms: IRQs were masked that long)" % gap)
    print("  graded: slept %s ms; the run took %s ms; the longest gap between ticks %d us" % (m.group(1) if m else "?", g.group(1), gap))
if not b:
    fail.append("sleepgap kill: it did not run")
else:
    if not re.search(r"\[sleep\] P3 ended while asleep \(it was asleep\), \d+ ms in", b):
        fail.append("sleepgap kill: P3 was not asleep when ended, or no line")
    w = re.search(r"\[sleep\] (\d+) ms in, past the ended sleeper's wake time: (\d+) sleeper\(s\) woken in all; P3 is (\w+)", b)
    if not w:
        fail.append("sleepgap kill: no closing line")
    else:
        if int(w.group(1)) < 1100:
            fail.append("sleepgap kill: the run ended at %s ms, before the ended sleeper's wake time" % w.group(1))
        if w.group(2) != "1":
            fail.append("sleepgap kill: %s sleepers woken, want exactly 1 (the new program; the ended one never)" % w.group(2))
        if w.group(3) != "dead":
            fail.append("sleepgap kill: P3 is %s at the end, not dead" % w.group(3))
    if "(asked 1000ms)" in b:
        fail.append("sleepgap kill: the ended sleeper printed its 'slept' line: it was woken")
    n = re.search(r"slept (\d+)ms \(asked 300ms\)", b)
    if not n or not 300 <= int(n.group(1)) <= 320:
        fail.append("sleepgap kill: the slot's new program did not sleep ~300 ms (%s)" % (n.group(1) if n else "no line"))
if "alive" not in s.split("echo alive")[-1]:
    fail.append("the shell stopped answering")
for f in fail:
    print("  FAIL: " + f)
print("SLEEP MASKED TEST " + ("FAILED" if fail else "PASSED"))
sys.exit(1 if fail else 0)
PY
