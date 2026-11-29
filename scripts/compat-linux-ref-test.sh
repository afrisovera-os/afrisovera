#!/usr/bin/env bash
# compat-linux-ref (Daraja stage 0, COMPAT_STAGE0_PLAN.md section 7, steps 1 and 2): the Linux side of the first
# end-to-end test. On a Linux machine (the cloud job's), with nothing prebuilt:
#   1. fetch musl 1.2.5's release tarball and check it: against MUSL_SHA256 below once pinned, and against a second,
#      independent source (Alpine's published sha512 for the same tarball) every time;
#   2. build musl, then our own tests/compat/hello0.c, fault0.c and bench0.c with it: static, not position-independent,
#      linked at USER_BASE + 0x40_0000 (0x10000400000), so the same binaries run on Linux and in AfriSovera's
#      foreign area (AFR-0001 7.7); record each binary's sha256;
#   3. run them on Linux exactly as the bridge will: in a copy of tests/compat/bundle, `env -i`, stdin from
#      /dev/null, `hello0 one two`; keep stdout, stderr and the exit code, and the system call list from strace;
#   4. check the reference is what the programs promise (hello0 exits 7 and prints its file, fault0 gives 139, bench0
#      exits 0), and that each binary is static, ET_EXEC and inside the foreign area.
# The reference lands in build/compat-ref/ (out1, out2, exit, calls, sha256 for each program), the input of the
# AfriSovera side (pc-compat0, step 3). Graded by the checks in 4; prints the musl hash for pinning while unpinned.
#   scripts/compat-linux-ref-test.sh
set -uo pipefail
cd "$(dirname "$0")/.."
ROOT="$PWD"
OUT="$ROOT/build/compat-ref"
MUSL_VER=1.2.5
MUSL_URL="https://musl.libc.org/releases/musl-$MUSL_VER.tar.gz"
# Pinned 15 Nov 2026 after a cloud run confirmed it against the second source (Alpine 3.22-stable's sha512).
MUSL_SHA256="a9a118bbe84d8764da0ea0d28b3ab3fae8477fc7e4085d90102b8596fc7c75e4"
# Second sources for the tarball's sha512, tried in turn (one site refusing automated fetches must not stop the run):
# Alpine's package recipe on its stable branches 3.22 and 3.21, which ship musl 1.2.5 (master and Gentoo have moved to
# 1.2.6), through its GitHub mirror and then its GitLab. Each publishes the sha512 of exactly this upstream file.
SECOND_SOURCES=(
    "https://raw.githubusercontent.com/alpinelinux/aports/3.22-stable/main/musl/APKBUILD"
    "https://raw.githubusercontent.com/alpinelinux/aports/3.21-stable/main/musl/APKBUILD"
    "https://gitlab.alpinelinux.org/alpine/aports/-/raw/3.22-stable/main/musl/APKBUILD"
)
LINK_AT=0x10000400000
# Daraja L1.1 (COMPAT_L1_PLAN 6 step 1): lua 5.4.7 from lua.org, pinned; Alpine's lua5.4 recipe on its 3.21 and 3.22
# stable branches publishes the sha512 of the same upstream file
LUA_VER=5.4.7
LUA_URL="https://www.lua.org/ftp/lua-$LUA_VER.tar.gz"
LUA_SHA256="9fbf5e28ef86c69858f6d3d34eccc32e911c1a28b4120ff3e84aaa70cfbf1e30"
LUA_SECOND=(
    "https://raw.githubusercontent.com/alpinelinux/aports/3.21-stable/main/lua5.4/APKBUILD"
    "https://raw.githubusercontent.com/alpinelinux/aports/3.22-stable/main/lua5.4/APKBUILD"
)
# Daraja L1.2 (DARAJA_UNIVERSAL_APPS_PLAN 6): BusyBox 1.36.1 from busybox.net / CDN mirrors, pinned; Alpine's
# busybox recipe publishes the sha512 of the same upstream file (reference/test build only, never shipped).
BB_VER=1.36.1
BB_URLS=(
    "https://sources.buildroot.net/busybox/busybox-$BB_VER.tar.bz2"
    "https://downloads.yoctoproject.org/mirror/sources/busybox-$BB_VER.tar.bz2"
    "https://busybox.net/downloads/busybox-$BB_VER.tar.bz2"
)
BB_SHA256="b8cc24c9574d809e7279c3be349795c5d5ceb6fdf19ca709f80cde50e47de314"
BB_SECOND=(
    "https://raw.githubusercontent.com/alpinelinux/aports/3.20-stable/main/busybox/APKBUILD"
    "https://raw.githubusercontent.com/alpinelinux/aports/3.19-stable/main/busybox/APKBUILD"
    "https://raw.githubusercontent.com/alpinelinux/aports/3.18-stable/main/busybox/APKBUILD"
)
# Daraja L1.3 (DARAJA_L13_AND_W0_PLAN 2.4): SQLite 3.47.2 amalgamation from sqlite.org / Buildroot mirror, pinned
# by sha256 and checked against Alpine aports main/sqlite/APKBUILD (reference/test build only, never shipped).
SQLITE_VER=3470200
SQLITE_URLS=(
    "https://www.sqlite.org/2024/sqlite-autoconf-$SQLITE_VER.tar.gz"
    "https://sources.buildroot.net/sqlite/sqlite-autoconf-$SQLITE_VER.tar.gz"
)
SQLITE_SHA256="f1b2ee412c28d7472bc95ba996368d6f0cdcf00362affdadb27ed286c179540b"
SQLITE_SECOND=(
    "https://raw.githubusercontent.com/alpinelinux/aports/db1b0e654c043cc69a909bfb2c3f64567ce901ac/main/sqlite/APKBUILD"
    "https://gitlab.alpinelinux.org/alpine/aports/-/raw/db1b0e654c043cc69a909bfb2c3f64567ce901ac/main/sqlite/APKBUILD"
)

fail() { echo "  FAIL: $*"; echo "COMPAT-LINUX-REF TEST FAILED"; exit 1; }
W="$(mktemp -d "${TMPDIR:-/tmp}/compat-ref.XXXXXX")"
rm -rf "$OUT"; mkdir -p "$OUT"

echo "  --- musl $MUSL_VER: fetch and check ---"
curl -fsSL --retry 3 -o "$W/musl.tgz" "$MUSL_URL" || fail "could not fetch $MUSL_URL"
got256="$(sha256sum "$W/musl.tgz" | cut -d' ' -f1)"
got512="$(sha512sum "$W/musl.tgz" | cut -d' ' -f1)"
echo "  musl-$MUSL_VER.tar.gz sha256 $got256"
if [ -n "$MUSL_SHA256" ]; then
    [ "$got256" = "$MUSL_SHA256" ] || fail "musl tarball sha256 $got256, pinned $MUSL_SHA256"
    echo "  pinned sha256: matches"
fi
second=""; from=""
for u in "${SECOND_SOURCES[@]}"; do
    curl -fsSL --retry 2 -A "afrisovera-ci" -o "$W/second" "$u" 2> /dev/null || { echo "  second source unreachable: $u"; continue; }
    # Alpine: "<sha512>  musl-1.2.5.tar.gz"; Gentoo: "DIST musl-1.2.5.tar.gz <size> BLAKE2B <hex> SHA512 <hex>"
    second="$(grep -E "^[0-9a-f]{128}  musl-$MUSL_VER\.tar\.gz$" "$W/second" | cut -d' ' -f1 | head -1)"
    [ -n "$second" ] || second="$(grep -E "^DIST musl-$MUSL_VER\.tar\.gz " "$W/second" | sed -nE 's/.* SHA512 ([0-9a-f]{128}).*/\1/p' | head -1)"
    if [ -n "$second" ]; then from="$u"; break; fi
    echo "  second source does not list musl-$MUSL_VER.tar.gz: $u"
done
if [ -n "$second" ]; then
    [ "$second" = "$got512" ] || fail "musl tarball sha512 differs from the one published at $from"
    echo "  second source ($from): sha512 matches"
elif [ -z "$MUSL_SHA256" ]; then
    fail "not pinned and no second source for musl-$MUSL_VER.tar.gz could be read; pin by hand"
else
    echo "  second source: none readable; the pin alone is used"
fi
[ -z "$MUSL_SHA256" ] && echo "  TO PIN: MUSL_SHA256=\"$got256\" (confirmed by the second source)"

echo "  --- musl: build ---"
tar -xzf "$W/musl.tgz" -C "$W" || fail "could not unpack musl"
( cd "$W/musl-$MUSL_VER" && ./configure --prefix="$W/musl" --disable-shared > "$W/musl-configure.log" 2>&1 \
    && make -j"$(nproc)" > "$W/musl-build.log" 2>&1 && make install > /dev/null 2>&1 ) \
    || { tail -20 "$W/musl-configure.log" "$W/musl-build.log"; fail "musl did not build"; }
CC="$W/musl/bin/musl-gcc"
[ -x "$CC" ] || fail "no musl-gcc"

echo "  --- our test programs ---"
for p in hello0 fault0 bench0 mprot0 mprot1 clock1 fs0 fs1 fs2; do
    # musl-gcc's own start file is Scrt1.o (position-independent), whose reference to the undefined weak _DYNAMIC
    # (address 0) cannot reach from 0x10000400000 with a 32-bit relative relocation. A static, not
    # position-independent program takes musl's crt1.o instead, given here by hand around the program.
    L="$W/musl/lib"
    # Two more link flags for a program this high (second run, 15 Nov): crt1.o's _start also takes the address of the
    # weak _DYNAMIC (unused by crt1's _start_c, only by the static-PIE rcrt1), so it is given an address inside the
    # program; and the linker's relaxation of GOT loads into 32-bit immediates cannot work above 2 GiB, so it is off.
    "$CC" -static -no-pie -Os -nostartfiles -Wl,-Ttext-segment=$LINK_AT -Wl,--no-relax -Wl,--defsym=_DYNAMIC=$LINK_AT \
        -o "$OUT/$p" \
        "$L/crt1.o" "$L/crti.o" "tests/compat/$p.c" "$L/crtn.o" 2> "$W/$p.cc.log" \
        || { cat "$W/$p.cc.log"; fail "$p did not build"; }
    sha256sum "$OUT/$p" | cut -d' ' -f1 > "$OUT/$p.sha256"
    hdr="$(readelf -h "$OUT/$p")"
    grep -q 'Type: *EXEC' <<< "$hdr" || fail "$p is not ET_EXEC"
    grep -q 'Machine: *Advanced Micro Devices X86-64' <<< "$hdr" || fail "$p is not x86-64"
    # a here-string, not a pipe: under pipefail a `readelf | grep -q` can lose to SIGPIPE and skip this failure
    grep -qE 'INTERP|DYNAMIC' <<< "$(readelf -l "$OUT/$p")" && fail "$p is not static"
    low="$(readelf -lW "$OUT/$p" | awk '$1=="LOAD"{print $3}' | sort | head -1)"
    [ $(( low )) -ge $(( 0x10000000000 )) ] || fail "$p loads at $low, below the foreign area"
    echo "  $p: $(stat -c %s "$OUT/$p") bytes, sha256 $(cat "$OUT/$p.sha256"), lowest segment $low"
done

echo "  --- lua $LUA_VER (Daraja L1.1): fetch, check, build ---"
# lua.org's release tarball, pinned by sha256 and checked against a second source (Alpine's sha512 for the same file)
curl -fsSL --retry 3 -o "$W/lua.tgz" "$LUA_URL" || fail "could not fetch $LUA_URL"
lua256="$(sha256sum "$W/lua.tgz" | cut -d' ' -f1)"; lua512="$(sha512sum "$W/lua.tgz" | cut -d' ' -f1)"
echo "  lua-$LUA_VER.tar.gz sha256 $lua256"
lsecond=""; lfrom=""
for u in "${LUA_SECOND[@]}"; do
    curl -fsSL --retry 2 -A "afrisovera-ci" -o "$W/lsecond" "$u" 2> /dev/null || { echo "  second source unreachable: $u"; continue; }
    lsecond="$(grep -E "^[0-9a-f]{128}  lua-$LUA_VER\.tar\.gz$" "$W/lsecond" | cut -d' ' -f1 | head -1)"
    if [ -n "$lsecond" ]; then lfrom="$u"; break; fi
    echo "  second source does not list lua-$LUA_VER.tar.gz: $u"
done
if [ -n "$lsecond" ]; then
    [ "$lsecond" = "$lua512" ] || fail "lua tarball sha512 differs from the one published at $lfrom"
    echo "  second source ($lfrom): sha512 matches"
fi
if [ "$lua256" != "$LUA_SHA256" ]; then
    [ -n "$lsecond" ] && echo "  TO PIN: LUA_SHA256=\"$lua256\" (confirmed by the second source)"
    fail "lua tarball sha256 $lua256, pinned $LUA_SHA256"
fi
echo "  pinned sha256: matches"
tar -xzf "$W/lua.tgz" -C "$W" || fail "could not unpack lua"
mkdir -p "$W/luao"
for c in "$W/lua-$LUA_VER"/src/*.c; do
    case "$(basename "$c")" in luac.c) continue ;; esac   # the interpreter only (lua.c), not the compiler
    "$CC" -std=gnu99 -O2 -DLUA_USE_POSIX -c "$c" -o "$W/luao/$(basename "${c%.c}").o" 2> "$W/lua-cc.log" \
        || { cat "$W/lua-cc.log"; fail "lua: $(basename "$c") did not compile"; }
done
L="$W/musl/lib"
"$CC" -static -no-pie -nostartfiles -Wl,-Ttext-segment=$LINK_AT -Wl,--no-relax -Wl,--defsym=_DYNAMIC=$LINK_AT \
    -o "$OUT/lua" "$L/crt1.o" "$L/crti.o" "$W"/luao/*.o -lm "$L/crtn.o" 2> "$W/lua-ld.log" \
    || { cat "$W/lua-ld.log"; fail "lua did not link"; }
sha256sum "$OUT/lua" | cut -d' ' -f1 > "$OUT/lua.sha256"
hdr="$(readelf -h "$OUT/lua")"
grep -q 'Type: *EXEC' <<< "$hdr" || fail "lua is not ET_EXEC"
grep -qE 'INTERP|DYNAMIC' <<< "$(readelf -l "$OUT/lua")" && fail "lua is not static"
low="$(readelf -lW "$OUT/lua" | awk '$1=="LOAD"{print $3}' | sort | head -1)"
[ $(( low )) -ge $(( 0x10000000000 )) ] || fail "lua loads at $low, below the foreign area"
echo "  lua: $(stat -c %s "$OUT/lua") bytes, sha256 $(cat "$OUT/lua.sha256"), lowest segment $low"

echo "  --- busybox $BB_VER (Daraja L1.2): fetch, check, build ---"
bb_fetched=""
for u in "${BB_URLS[@]}"; do
    if curl -fsSL --connect-timeout 15 --max-time 90 --retry 2 -o "$W/busybox.tbz2" "$u" 2> /dev/null; then
        bb_fetched="$u"
        break
    fi
    echo "  mirror unreachable: $u"
done
[ -n "$bb_fetched" ] || fail "could not fetch busybox-$BB_VER.tar.bz2 from any mirror"
echo "  busybox-$BB_VER.tar.bz2 fetched from $bb_fetched"
bb256="$(sha256sum "$W/busybox.tbz2" | cut -d' ' -f1)"; bb512="$(sha512sum "$W/busybox.tbz2" | cut -d' ' -f1)"
echo "  busybox-$BB_VER.tar.bz2 sha256 $bb256"
bbsecond=""; bbfrom=""
for u in "${BB_SECOND[@]}"; do
    curl -fsSL --retry 2 -A "afrisovera-ci" -o "$W/bbsecond" "$u" 2> /dev/null || { echo "  second source unreachable: $u"; continue; }
    bbsecond="$(grep -E "^[0-9a-f]{128}  busybox-$BB_VER\.tar\.bz2$" "$W/bbsecond" | cut -d' ' -f1 | head -1)"
    if [ -n "$bbsecond" ]; then bbfrom="$u"; break; fi
    echo "  second source does not list busybox-$BB_VER.tar.bz2: $u"
done
if [ -n "$bbsecond" ]; then
    [ "$bbsecond" = "$bb512" ] || fail "busybox tarball sha512 differs from the one published at $bbfrom"
    echo "  second source ($bbfrom): sha512 matches"
fi
if [ "$bb256" != "$BB_SHA256" ]; then
    fail "busybox tarball sha256 $bb256, pinned $BB_SHA256"
fi
echo "  pinned sha256: matches"
tar -xjf "$W/busybox.tbz2" -C "$W" || fail "could not unpack busybox"
cat > "$W/bb-cc" <<EOF
#!/usr/bin/env bash
has_o=0
for a in "\$@"; do
    case "\$a" in
        -c|-S|-E|-M|-MM|-shared|-r|-dumpversion|-dumpmachine|--version|-v|-print-*) exec "$CC" "\$@" ;;
        -o) has_o=1 ;;
    esac
done
[ "\$has_o" = 1 ] || exec "$CC" "\$@"
exec "$CC" -static -no-pie -nostartfiles -Wl,-Ttext-segment=$LINK_AT -Wl,--no-relax -Wl,--defsym=_DYNAMIC=$LINK_AT \
    "$L/crt1.o" "$L/crti.o" "\$@" "$L/crtn.o"
EOF
chmod +x "$W/bb-cc"
(
    cd "$W/busybox-$BB_VER" || exit 1
    make allnoconfig > "$W/bb-cfg.log" 2>&1 || { tail -40 "$W/bb-cfg.log"; exit 1; }
    python3 - <<'PYEOF' || exit 1
import pathlib, re
want = {
    "CONFIG_STATIC": "y",
    "CONFIG_LFS": "y",
    "CONFIG_FEATURE_VERBOSE": "y",
    "CONFIG_ASH": "y",
    "CONFIG_ASH_INTERNAL_GLOB": "y",
    "CONFIG_ASH_OPTIMIZE_FOR_SIZE": "y",
    "CONFIG_SH_IS_ASH": "y",
    "CONFIG_SH_IS_NONE": "n",
    "CONFIG_ASH_ECHO": "y",
    "CONFIG_ASH_PRINTF": "y",
    "CONFIG_ASH_TEST": "y",
    "CONFIG_FEATURE_SH_MATH": "y",
    "CONFIG_FEATURE_SH_MATH_64": "y",
    "CONFIG_FEATURE_SH_NOFORK": "y",
    "CONFIG_ECHO": "y",
    "CONFIG_PRINTF": "y",
    "CONFIG_TEST": "y",
    "CONFIG_SORT": "y",
    "CONFIG_UNIQ": "y",
    "CONFIG_WC": "y",
    "CONFIG_CUT": "y",
    "CONFIG_TR": "y",
    "CONFIG_SED": "y",
    "CONFIG_AWK": "y",
    "CONFIG_GREP": "y",
    "CONFIG_HEAD": "y",
    "CONFIG_TAIL": "y",
    "CONFIG_MD5SUM": "y",
    "CONFIG_SHA256SUM": "y",
    "CONFIG_BASE64": "y",
    "CONFIG_OD": "y",
    "CONFIG_FIND": "y",
    "CONFIG_FEATURE_FIND_TYPE": "y",
    "CONFIG_FEATURE_FIND_NAME": "y",
    "CONFIG_LS": "y",
    "CONFIG_FEATURE_LS_TIMESTAMPS": "y",
    "CONFIG_FEATURE_LS_FILETYPES": "y",
    "CONFIG_FEATURE_LS_SORTFILES": "y",
    "CONFIG_FEATURE_LS_FOLLOWLINKS": "y",
    "CONFIG_FEATURE_LS_USERNAME": "n",
    "CONFIG_CAT": "y",
    "CONFIG_CP": "y",
    "CONFIG_MV": "y",
    "CONFIG_TAR": "y",
    "CONFIG_FEATURE_TAR_LONG_OPTIONS": "y",
    "CONFIG_FEATURE_SEAMLESS_GZ": "y",
    "CONFIG_GZIP": "y",
    "CONFIG_GUNZIP": "y",
    "CONFIG_MKDIR": "y",
    "CONFIG_CMP": "y",
    "CONFIG_FEATURE_UTMP": "n",
    "CONFIG_FEATURE_WTMP": "n",
    "CONFIG_FEATURE_USE_BSS_TAIL": "n",
}
p = pathlib.Path(".config")
lines = p.read_text().splitlines()
seen = set()
out = []
for line in lines:
    m = re.match(r"^(?:# )?(CONFIG_[A-Z0-9_]+)(?:=| is not set)", line)
    if m and m.group(1) in want:
        k = m.group(1)
        seen.add(k)
        out.append(f"# {k} is not set" if want[k] == "n" else f"{k}={want[k]}")
    else:
        out.append(line)
for k, v in want.items():
    if k not in seen:
        out.append(f"# {k} is not set" if v == "n" else f"{k}={v}")
p.write_text("\n".join(out) + "\n")
PYEOF
    python3 -c 'import subprocess, sys; r = subprocess.run(["make", "oldconfig"], input=b"\n" * 4000, capture_output=True); open(sys.argv[1], "ab").write(r.stdout + r.stderr); sys.exit(r.returncode)' "$W/bb-cfg.log" || { tail -40 "$W/bb-cfg.log"; exit 1; }
    grep -q '^CONFIG_ASH=y$' .config || { tail -40 "$W/bb-cfg.log"; echo "CONFIG_ASH missing"; exit 1; }
    grep -q '^CONFIG_FEATURE_SH_MATH=y$' .config || { tail -40 "$W/bb-cfg.log"; echo "CONFIG_FEATURE_SH_MATH missing"; exit 1; }
    grep -q '^# CONFIG_FEATURE_LS_USERNAME is not set$' .config || { grep FEATURE_LS_USERNAME .config || true; echo "CONFIG_FEATURE_LS_USERNAME unexpectedly enabled"; exit 1; }
    make -j"$(nproc)" CC="$W/bb-cc" STRIP=strip > "$W/bb-build.log" 2>&1 || { tail -40 "$W/bb-build.log"; exit 1; }
) || fail "busybox did not build"
cp "$W/busybox-$BB_VER/busybox" "$OUT/busybox"
sha256sum "$OUT/busybox" | cut -d' ' -f1 > "$OUT/busybox.sha256"
hdr="$(readelf -h "$OUT/busybox")"
grep -q 'Type: *EXEC' <<< "$hdr" || fail "busybox is not ET_EXEC"
grep -qE 'INTERP|DYNAMIC' <<< "$(readelf -l "$OUT/busybox")" && fail "busybox is not static"
low="$(readelf -lW "$OUT/busybox" | awk '$1=="LOAD"{print $3}' | sort | head -1)"
[ $(( low )) -ge $(( 0x10000000000 )) ] || fail "busybox loads at $low, below the foreign area"
echo "  busybox: $(stat -c %s "$OUT/busybox") bytes, sha256 $(cat "$OUT/busybox.sha256"), lowest segment $low"

echo "  --- sqlite3 3.47.2 (Daraja L1.3): fetch, check, build ---"
sq_fetched=""
for u in "${SQLITE_URLS[@]}"; do
    if curl -fsSL --connect-timeout 15 --max-time 90 --retry 2 -o "$W/sqlite.tgz" "$u" 2> /dev/null; then
        sq_fetched="$u"
        break
    fi
    echo "  mirror unreachable: $u"
done
[ -n "$sq_fetched" ] || fail "could not fetch sqlite-autoconf-$SQLITE_VER.tar.gz from any mirror"
echo "  sqlite-autoconf-$SQLITE_VER.tar.gz fetched from $sq_fetched"
sq256="$(sha256sum "$W/sqlite.tgz" | cut -d' ' -f1)"; sq512="$(sha512sum "$W/sqlite.tgz" | cut -d' ' -f1)"
echo "  sqlite-autoconf-$SQLITE_VER.tar.gz sha256 $sq256"
sqsecond=""; sqfrom=""
for u in "${SQLITE_SECOND[@]}"; do
    curl -fsSL --retry 2 -A "afrisovera-ci" -o "$W/sqsecond" "$u" 2> /dev/null || { echo "  second source unreachable: $u"; continue; }
    sqsecond="$(grep -E "^[0-9a-f]{128}  sqlite-autoconf-$SQLITE_VER\.tar\.gz$" "$W/sqsecond" | cut -d' ' -f1 | head -1)"
    if [ -n "$sqsecond" ]; then sqfrom="$u"; break; fi
    echo "  second source does not list sqlite-autoconf-$SQLITE_VER.tar.gz: $u"
done
if [ -n "$sqsecond" ]; then
    [ "$sqsecond" = "$sq512" ] || fail "sqlite tarball sha512 differs from the one published at $sqfrom"
    echo "  second source ($sqfrom): sha512 matches"
else
    fail "sqlite second source ($SQLITE_SECOND) unavailable or missing sqlite-autoconf-$SQLITE_VER.tar.gz"
fi
[ "$sq256" = "$SQLITE_SHA256" ] || fail "sqlite tarball sha256 $sq256, pinned $SQLITE_SHA256"
echo "  pinned sha256: matches"
tar -xzf "$W/sqlite.tgz" -C "$W" || fail "could not unpack sqlite"
"$CC" -static -no-pie -Os -nostartfiles -DSQLITE_THREADSAFE=0 -DSQLITE_OMIT_LOAD_EXTENSION \
    -Wl,-Ttext-segment=$LINK_AT -Wl,--no-relax -Wl,--defsym=_DYNAMIC=$LINK_AT \
    -o "$OUT/sqlite3" "$L/crt1.o" "$L/crti.o" \
    "$W/sqlite-autoconf-$SQLITE_VER/shell.c" "$W/sqlite-autoconf-$SQLITE_VER/sqlite3.c" \
    -lm "$L/crtn.o" 2> "$W/sqlite-cc.log" \
    || { tail -40 "$W/sqlite-cc.log"; fail "sqlite3 did not build"; }
sha256sum "$OUT/sqlite3" | cut -d' ' -f1 > "$OUT/sqlite3.sha256"
hdr="$(readelf -h "$OUT/sqlite3")"
grep -q 'Type: *EXEC' <<< "$hdr" || fail "sqlite3 is not ET_EXEC"
grep -qE 'INTERP|DYNAMIC' <<< "$(readelf -l "$OUT/sqlite3")" && fail "sqlite3 is not static"
low="$(readelf -lW "$OUT/sqlite3" | awk '$1=="LOAD"{print $3}' | sort | head -1)"
[ $(( low )) -ge $(( 0x10000000000 )) ] || fail "sqlite3 loads at $low, below the foreign area"
echo "  sqlite3: $(stat -c %s "$OUT/sqlite3") bytes, sha256 $(cat "$OUT/sqlite3.sha256"), lowest segment $low"

echo "  --- run on Linux, as the bridge will ---"
command -v strace > /dev/null || (DEBIAN_FRONTEND=noninteractive apt-get install -y -qq strace > /dev/null 2>&1)
printf '%s %s\n' "$(id -u)" "$(id -g)" > "$OUT/ref_ids"
# The program is started exactly as the bridge starts it: argv[0] is its bare name (as in the bundle's daraja/argv), no
# environment at all. A tiny execve wrapper does that; its own calls come before the program's execve in strace's
# list, and the judge reads from the last execve on (first pc-compat0 run, 15 Nov: argv[0] was the full path).
EXECV='import os, sys; os.execve(sys.argv[1], sys.argv[2:], {})'
run_as() { # run_as <ref_name> <bin_path> <argv0> <stdin_file> <args...>
    local name="$1" bin="$2" argv0="$3" sin="$4"; shift 4
    rm -rf "$W/run"; cp -r tests/compat/bundle "$W/run"
    find "$W/run/data" -exec touch -h -d "@1768478400" {} +
    rm -rf /tmp/daraja_l12 /tmp/daraja_l13_* /tmp/l13.db /tmp/l13.db-journal /tmp/g_copy.txt /tmp/d1 /tmp/sh_out.txt /tmp/hello.txt /tmp/sub /tmp/w_src /tmp/fill8m
    ( cd "$W/run" && python3 -c "$EXECV" "$bin" "$argv0" "$@" < "$sin" > "$OUT/$name.out1" 2> "$OUT/$name.out2" ); echo $? > "$OUT/$name.exit"
    if command -v strace > /dev/null; then
        rm -rf /tmp/daraja_l12 /tmp/daraja_l13_* /tmp/l13.db /tmp/l13.db-journal /tmp/g_copy.txt /tmp/d1 /tmp/sh_out.txt /tmp/hello.txt /tmp/sub /tmp/w_src /tmp/fill8m
        ( cd "$W/run" && strace -f -qq -o "$OUT/$name.strace" python3 -c "$EXECV" "$bin" "$argv0" "$@" < "$sin" > /dev/null 2>&1 )
        sed -E 's/^[0-9]+ +//; s/\(.*$//' "$OUT/$name.strace" | grep -vE '^(\+\+\+|---)' > "$W/all.calls"
        # keep from the last execve (the program's own) on
        awk '{ l[NR] = $0; if ($0 == "execve") last = NR } END { for (i = last; i <= NR; i++) print l[i] }' "$W/all.calls" > "$OUT/$name.calls"
    fi
    rm -rf /tmp/daraja_l12 /tmp/daraja_l13_* /tmp/l13.db /tmp/l13.db-journal /tmp/g_copy.txt /tmp/d1 /tmp/sh_out.txt /tmp/hello.txt /tmp/sub /tmp/w_src /tmp/fill8m
}
run() { local p="$1"; shift; run_as "$p" "$OUT/$p" "$p" /dev/null "$@"; }
run_bb() { local name="$1" sin="$2"; shift 2; run_as "$name" "$OUT/busybox" busybox "$sin" "$@"; }

run hello0 one two
run fault0
run bench0
run mprot0
run mprot1
run lua data/lua1.lua
run clock1
run fs0
run fs2
run_as sqlite3 "$OUT/sqlite3" sqlite3 "$ROOT/tests/compat/bundle/data/sql_test.sql" -init data/empty.sql /tmp/l13.db

# BusyBox 1.36.1 applets (Daraja L1.2)
run_bb bb_sort /dev/null sort data/words.txt
run_bb bb_uniq /dev/null uniq -c data/dups.txt
run_bb bb_wc /dev/null wc -lwc data/words.txt
run_bb bb_cut /dev/null cut -d, -f2 data/table.csv
run_bb bb_tr "$ROOT/tests/compat/bundle/data/tr_in.txt" tr a-z A-Z
run_bb bb_sed /dev/null sed s/apple/pear/g data/words.txt
run_bb bb_awk /dev/null awk -F, 'NR>1{s+=$3}END{print s}' data/table.csv
run_bb bb_grep /dev/null grep -n apple data/words.txt
run_bb bb_head /dev/null head -n 3 data/words.txt
run_bb bb_tail /dev/null tail -n 2 data/words.txt
run_bb bb_md5 /dev/null md5sum data/words.txt
run_bb bb_sha256 /dev/null sha256sum data/words.txt
run_bb bb_b64 /dev/null base64 data/greeting.txt
run_bb bb_od /dev/null od -x data/tr_in.txt
run_bb bb_find /dev/null find data/solo
run_bb bb_ls /dev/null ls -l data/solo/sub/leaf.txt
run_bb bb_cat /dev/null cat data/words.txt
run_bb bb_cp /dev/null cp -v data/greeting.txt /tmp/g_copy.txt
run_bb bb_mv /dev/null mv /tmp/missing_src /tmp/missing_dst
run_bb bb_tar_t /dev/null tar -tvf data/sample.tar
run_bb bb_tar_x /dev/null tar -xvf data/sample.tar -C /tmp
run_bb bb_gzip /dev/null gzip -dc data/sample.txt.gz
run_bb bb_gunzip /dev/null gunzip -c data/sample.txt.gz
run_bb bb_sh /dev/null sh data/ash_test.sh
run_bb bb_mkdir /dev/null mkdir -pv /tmp/d1/d2
run_bb bb_cmp /dev/null cmp data/greeting.txt data/words.txt

for p in hello0 fault0 bench0 mprot0 mprot1 lua clock1 fs0 fs2 sqlite3 bb_sort bb_uniq bb_wc bb_cut bb_tr bb_sed bb_awk bb_grep bb_head bb_tail bb_md5 bb_sha256 bb_b64 bb_od bb_find bb_ls bb_cat bb_cp bb_mv bb_tar_t bb_tar_x bb_gzip bb_gunzip bb_sh bb_mkdir bb_cmp; do
    echo "  $p: exit $(cat "$OUT/$p.exit"), stdout $(wc -c < "$OUT/$p.out1") bytes, stderr $(wc -c < "$OUT/$p.out2") bytes"
done
echo "  L1.2 unique syscalls (strace across fs0 and BusyBox): $(cat "$OUT"/fs0.calls "$OUT"/bb_*.calls | sort -u | tr '\n' ' ')"
echo "  L1.3 unique syscalls (strace across fs2 and sqlite3): $(cat "$OUT"/fs2.calls "$OUT"/sqlite3.calls | sort -u | tr '\n' ' ')"
if command -v strace > /dev/null; then
    ( cd "$W" && rm -rf "$W/run"; cp -r "$ROOT/tests/compat/bundle" "$W/run"; strace -f -c -o "$OUT/fs0.strace_c" python3 -c "$EXECV" "$OUT/fs0" fs0 < /dev/null > /dev/null 2>&1 )
    sed 's/^/  | /' "$OUT/fs0.strace_c"
    ( cd "$W" && rm -rf "$W/run" /tmp/l13.db /tmp/l13.db-journal; cp -r "$ROOT/tests/compat/bundle" "$W/run"; strace -f -c -o "$OUT/sqlite3.strace_c" python3 -c "$EXECV" "$OUT/sqlite3" sqlite3 -init data/empty.sql /tmp/l13.db < "$ROOT/tests/compat/bundle/data/sql_test.sql" > /dev/null 2>&1; rm -f /tmp/l13.db /tmp/l13.db-journal )
    sed 's/^/  | /' "$OUT/sqlite3.strace_c"
fi

echo "  --- checks ---"
[ "$(cat "$OUT/hello0.exit")" = 7 ] || fail "hello0 exit $(cat "$OUT/hello0.exit"), want 7"
grep -qx 'hello from a Linux program' "$OUT/hello0.out1" || fail "hello0 did not greet"
grep -qx 'argv\[0\] hello0' "$OUT/hello0.out1" || fail "hello0's argv[0] is not its bare name"
grep -qx 'argv\[2\] two' "$OUT/hello0.out1" || fail "hello0 did not print its arguments"
grep -qF "$(cat tests/compat/bundle/data/greeting.txt)" "$OUT/hello0.out1" || fail "hello0 did not print its file"
grep -qx 'this line is on stderr' "$OUT/hello0.out2" || fail "hello0's stderr line is missing"
[ "$(cat "$OUT/fault0.exit")" = 139 ] || fail "fault0 exit $(cat "$OUT/fault0.exit"), want 139"
[ "$(cat "$OUT/bench0.exit")" = 0 ] || fail "bench0 exit $(cat "$OUT/bench0.exit"), want 0"
[ -s "$OUT/hello0.calls" ] || fail "no strace call list for hello0"
# L1.1: mprot0 removes rights (0 on both systems); mprot1 adds them, which Linux allows (exit 1: all three allowed)
[ "$(cat "$OUT/mprot0.exit")" = 0 ] || fail "mprot0 exit $(cat "$OUT/mprot0.exit"), want 0"
[ "$(cat "$OUT/mprot1.exit")" = 1 ] || fail "mprot1 exit $(cat "$OUT/mprot1.exit"), want 1 (Linux allows adding rights)"
[ "$(cat "$OUT/lua.exit")" = 3 ] || fail "lua exit $(cat "$OUT/lua.exit"), want 3 (lua1.lua's os.exit(3))"
grep -qxF "$(printf 'sum of squares 1..1000\t333833500')" "$OUT/lua.out1" || fail "lua1.lua's first line is not as expected"
# call 79: clock1 checks its own clocks and prints only verdicts; on Linux all seven hold (exit 0)
[ "$(cat "$OUT/clock1.exit")" = 0 ] || { cat "$OUT/clock1.out1"; fail "clock1 exit $(cat "$OUT/clock1.exit"), want 0"; }
grep -q WRONG "$OUT/clock1.out1" && fail "clock1 printed WRONG on Linux"
# L1.2: fs0 and BusyBox reference checks
[ "$(cat "$OUT/fs0.exit")" = 0 ] || { cat "$OUT/fs0.out1" "$OUT/fs0.out2"; fail "fs0 exit $(cat "$OUT/fs0.exit"), want 0"; }
grep -qx 'cleanup=0' "$OUT/fs0.out1" || { cat "$OUT/fs0.out1"; fail "fs0 did not clean up on Linux"; }
for bb in bb_sort bb_uniq bb_wc bb_cut bb_tr bb_sed bb_awk bb_grep bb_head bb_tail bb_md5 bb_sha256 bb_b64 bb_od bb_find bb_ls bb_cat bb_cp bb_tar_t bb_tar_x bb_gzip bb_gunzip bb_sh bb_mkdir; do
    [ "$(cat "$OUT/$bb.exit")" = 0 ] || { cat "$OUT/$bb.out1" "$OUT/$bb.out2"; fail "$bb exit $(cat "$OUT/$bb.exit"), want 0"; }
done
[ "$(cat "$OUT/bb_mv.exit")" = 1 ] || fail "bb_mv exit $(cat "$OUT/bb_mv.exit"), want 1"
[ "$(cat "$OUT/bb_cmp.exit")" = 1 ] || fail "bb_cmp exit $(cat "$OUT/bb_cmp.exit"), want 1"
grep -qx 'mul=42' "$OUT/bb_sh.out1" || fail "bb_sh missing mul=42"
grep -qx 'line1+line2' "$OUT/bb_sh.out1" || fail "bb_sh missing line1+line2"
# L1.3: fs2 and sqlite3 reference checks
[ "$(cat "$OUT/fs2.exit")" = 0 ] || { cat "$OUT/fs2.out1" "$OUT/fs2.out2"; fail "fs2 exit $(cat "$OUT/fs2.exit"), want 0"; }
grep -qx 'fs2=ok' "$OUT/fs2.out1" || { cat "$OUT/fs2.out1"; fail "fs2 did not finish cleanly on Linux"; }
[ "$(cat "$OUT/sqlite3.exit")" = 0 ] || { cat "$OUT/sqlite3.out1" "$OUT/sqlite3.out2"; fail "sqlite3 exit $(cat "$OUT/sqlite3.exit"), want 0"; }
grep -q '^10000|1|10000|' "$OUT/sqlite3.out1" || { cat "$OUT/sqlite3.out1"; fail "sqlite3 missing 10000-row aggregate"; }
grep -qx 'ok' "$OUT/sqlite3.out1" || { cat "$OUT/sqlite3.out1"; fail "sqlite3 PRAGMA integrity_check did not print ok"; }
sed 's/^/  | /' "$OUT/hello0.out1"
rm -rf "$W"
echo "COMPAT-LINUX-REF TEST PASSED"
exit 0
