/* fs1 (Daraja L1.2, DARAJA_UNIVERSAL_APPS_PLAN section 6 & architect L1.2 verdict): AfriSovera capability,
 * read-only bundle, escape rejection, /work writable root, atomic 8 MiB ENOSPC cap, and file mmap W^X/MAP_SHARED/
 * MAP_FIXED error-before-teardown checks. Graded on its own (exit 0 when all checks pass through the bridge).
 * Written from the Linux manual pages openat(2), mkdirat(2), unlinkat(2), renameat2(2), pwrite(2), ftruncate(2),
 * mmap(2), and errno(3). */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>

static int failures = 0;

static void check(const char *name, int ok, int got_errno) {
    printf("%s: %s", name, ok ? "PASS" : "FAIL");
    if (!ok) {
        failures++;
        printf(" (errno=%d)", got_errno);
    }
    printf("\n");
}

int main(void) {
    /* 1. Read-only bundle refuses writes and mutations with EROFS */
    errno = 0;
    int ro_open = open("/data/greeting.txt", O_WRONLY);
    check("bundle_open_wronly_EROFS", ro_open == -1 && errno == EROFS, errno);

    errno = 0;
    int ro_creat = open("/data/new.txt", O_WRONLY | O_CREAT, 0644);
    check("bundle_creat_EROFS", ro_creat == -1 && errno == EROFS, errno);

    errno = 0;
    int ro_mk = mkdir("/data/sub", 0755);
    check("bundle_mkdir_EROFS", ro_mk == -1 && errno == EROFS, errno);

    errno = 0;
    int ro_un = unlink("/data/greeting.txt");
    check("bundle_unlink_EROFS", ro_un == -1 && errno == EROFS, errno);

    /* 2. Dotdot escapes fail closed at normalization (ENOENT) before touching /tmp or bundle */
    errno = 0;
    int esc = open("/tmp/../data/greeting.txt", O_WRONLY);
    check("dotdot_bundle_ENOENT", esc == -1 && errno == ENOENT, errno);

    errno = 0;
    int esc2 = open("/../../escape.txt", O_RDWR | O_CREAT, 0644);
    check("dotdot_root_ENOENT", esc2 == -1 && errno == ENOENT, errno);

    /* 3. /work writable root and cross-directory /tmp <-> /work rename */
    int ws = open("/tmp/w_src", O_RDWR | O_CREAT | O_TRUNC, 0644);
    int w_ok = (ws >= 3 && write(ws, "work-move-ok", 12) == 12);
    if (ws >= 3) close(ws);
    int mv_rc = rename("/tmp/w_src", "/work/w_dst");
    struct stat st;
    int gone = (stat("/tmp/w_src", &st) == -1 && errno == ENOENT);
    char wbuf[16];
    memset(wbuf, 0, sizeof(wbuf));
    int wd = open("/work/w_dst", O_RDONLY);
    ssize_t wr = wd >= 3 ? read(wd, wbuf, 12) : -1;
    if (wd >= 3) close(wd);
    check("work_cross_rename",
          w_ok && mv_rc == 0 && gone && wr == 12 && memcmp(wbuf, "work-move-ok", 12) == 0,
          errno);
    unlink("/work/w_dst");

    /* 4. Exact 8 MiB cap across /tmp and /work with atomic ENOSPC */
    const size_t EIGHT_MIB = 8u << 20;
    const size_t CHUNK = 65536u;
    unsigned char chunk[65536];
    memset(chunk, 'B', CHUNK);

    int f8 = open("/tmp/fill8m", O_RDWR | O_CREAT | O_TRUNC, 0644);
    size_t wrote = 0;
    while (f8 >= 3 && wrote < EIGHT_MIB) {
        ssize_t r = write(f8, chunk, CHUNK);
        if (r != (ssize_t)CHUNK) break;
        wrote += (size_t)r;
    }
    check("fill_8mib_exact", wrote == EIGHT_MIB, errno);

    errno = 0;
    ssize_t over_w = write(f8, "x", 1);
    check("overflow_write_ENOSPC", over_w == -1 && errno == ENOSPC, errno);

    errno = 0;
    ssize_t over_pw = pwrite(f8, "x", 1, (off_t)EIGHT_MIB);
    check("overflow_pwrite_ENOSPC", over_pw == -1 && errno == ENOSPC, errno);

    errno = 0;
    int over_tr = ftruncate(f8, (off_t)(EIGHT_MIB + 1));
    check("overflow_ftruncate_ENOSPC", over_tr == -1 && errno == ENOSPC, errno);

    /* Free space split across /tmp and /work, verify overflowing pwrite is atomic */
    ftruncate(f8, 4096);
    unsigned char marker[4096];
    memset(marker, 'M', sizeof(marker));
    pwrite(f8, marker, sizeof(marker), 0);

    int wp = open("/work/part", O_RDWR | O_CREAT | O_TRUNC, 0644);
    if (wp >= 3) {
        write(wp, marker, sizeof(marker));
        close(wp);
    }

    errno = 0;
    ssize_t atomic_pw = pwrite(f8, chunk, CHUNK, (off_t)(EIGHT_MIB - 4096));
    int atomic_pw_enospc = (atomic_pw == -1 && errno == ENOSPC);
    fstat(f8, &st);
    unsigned char verify[4096];
    memset(verify, 0, sizeof(verify));
    pread(f8, verify, sizeof(verify), 0);
    int untouched = (st.st_size == 4096 && memcmp(verify, marker, sizeof(marker)) == 0);
    check("atomic_pwrite_ENOSPC", atomic_pw_enospc && untouched, errno);

    /* 5. File-backed mmap security and MAP_FIXED error-before-teardown */
    errno = 0;
    void *m_sh = mmap(NULL, 4096, PROT_READ, MAP_SHARED, f8, 0);
    check("file_mmap_MAP_SHARED_ENODEV", m_sh == MAP_FAILED && errno == ENODEV, errno);

    errno = 0;
    void *m_ex = mmap(NULL, 4096, PROT_READ | PROT_EXEC, MAP_PRIVATE, f8, 0);
    check("file_mmap_PROT_EXEC_EACCES", m_ex == MAP_FAILED && errno == EACCES, errno);

    unsigned char *slot = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    int fixed_ok = 0;
    if (slot != MAP_FAILED) {
        slot[0] = 0x5A;
        slot[1] = 0xA5;
        errno = 0;
        void *m_fix = mmap(slot, 4096, PROT_READ, MAP_PRIVATE | MAP_FIXED, f8, 1);
        fixed_ok = (m_fix == MAP_FAILED && errno == EINVAL && slot[0] == 0x5A && slot[1] == 0xA5);
        munmap(slot, 4096);
    }
    check("file_mmap_FIXED_preserves_on_error", fixed_ok, errno);

    close(f8);
    unlink("/tmp/fill8m");
    unlink("/work/part");

    /* 6. Open-unlinked file holds DATA_CAP across compaction and frees it immediately on close */
    int ufd = open("/tmp/u_journal", O_RDWR | O_CREAT | O_TRUNC, 0644);
    int kfd = open("/work/u_keep", O_RDWR | O_CREAT | O_TRUNC, 0644);
    size_t u_wrote = 0;
    while (ufd >= 3 && u_wrote < (4u << 20)) {
        ssize_t r = write(ufd, chunk, CHUNK);
        if (r != (ssize_t)CHUNK) break;
        u_wrote += (size_t)r;
    }
    size_t k_wrote = 0;
    while (kfd >= 3 && k_wrote < (4u << 20)) {
        ssize_t r = write(kfd, chunk, CHUNK);
        if (r != (ssize_t)CHUNK) break;
        k_wrote += (size_t)r;
    }
    int u_un = unlink("/tmp/u_journal");
    struct stat ust;
    int u_st = fstat(ufd, &ust);
    errno = 0;
    ssize_t u_over = write(kfd, chunk, CHUNK);
    int u_enospc = (u_over == -1 && errno == ENOSPC);
    close(ufd);
    size_t k_after = 0;
    while (k_after < (2u << 20)) {
        ssize_t r = write(kfd, chunk, CHUNK);
        if (r != (ssize_t)CHUNK) break;
        k_after += (size_t)r;
    }
    unsigned char k_chk[64];
    ssize_t k_rd = pread(kfd, k_chk, sizeof(k_chk), 0);
    int k_head_ok = (k_rd == (ssize_t)sizeof(k_chk) && k_chk[0] == 'B' && k_chk[63] == 'B');
    close(kfd);
    unlink("/work/u_keep");
    check("open_unlinked_cap_and_reclaim",
          u_wrote == (4u << 20) && k_wrote == (4u << 20) &&
          u_un == 0 && u_st == 0 && ust.st_nlink == 0 && u_enospc &&
          k_after == (2u << 20) && k_head_ok,
          errno);

    printf("fs1 failures=%d\n", failures);
    return failures == 0 ? 0 : 1;
}
