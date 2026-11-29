#!/bin/sh
# port-held.sh <qemu arguments...>
#
# Is a TCP port this QEMU is about to SERVE already held by a listener (most likely a guest an earlier suite left
# running)? The QEMU wrappers (run-all-tests' shim and scripts/lib/pc-arch) run it before every guest starts, so a
# suite refuses by name instead of driving someone else's guest (22 Nov 2026: perf-bench's SIGKILL orphaned the ARM
# guest, and the next ARM perf run attached to its console and "did not reach the shell"; QEMU_ORPHAN_SPREAD_PLAN.md).
#
# It NEVER connects: a `-serial tcp:...,server` accepts one client, and a probe would take it. It reads the listening
# sockets instead: /proc/net/tcp and tcp6 on Linux (state 0A), `netstat -ano -p tcp` (LISTENING) on Windows.
#
# Prints `<host>:<port>` and exits 1 for the first endpoint already listening; exits 0 when none is (or when this host
# offers neither /proc nor netstat: it cannot tell, and says so on stderr rather than block a walk).
#
# The guard belongs to the walk: a suite run by hand, outside run-all-tests, does not pass through the wrappers.

listening() {   # $1 port -> 0 if something listens on it
    if [ -r /proc/net/tcp ]; then
        hex=$(printf '%04X' "$1")
        # local_address is HEXIP:HEXPORT (column 2), st is column 4; 0A = LISTEN
        awk -v p="$hex" 'NR > 1 { split($2, a, ":"); if (a[2] == p && $4 == "0A") f = 1 } END { exit f ? 0 : 1 }' \
            /proc/net/tcp /proc/net/tcp6 2> /dev/null
        return $?
    fi
    if command -v netstat > /dev/null 2>&1; then
        netstat -ano -p tcp 2> /dev/null | tr -d '\r' | grep -qE "[:.]$1[[:space:]].*LISTENING"
        return $?
    fi
    echo "port-held: cannot tell on this host (no /proc/net/tcp, no netstat)" >&2
    return 1
}

for a in "$@"; do
    case "$a" in
        *tcp:*,server*) ;;
        *) continue ;;
    esac
    ep=${a#*tcp:}          # host:port,server,nowait  (or :port,server)
    ep=${ep%%,*}           # host:port
    port=${ep##*:}
    host=${ep%:*}
    case "$port" in ''|*[!0-9]*) continue ;; esac
    if listening "$port"; then
        echo "${host:-*}:$port"
        exit 1
    fi
done
exit 0
