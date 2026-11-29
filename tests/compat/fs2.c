/* fs2 (Daraja L1.3, DARAJA_L13_AND_W0_PLAN section 2.4): deterministic parity test against Linux for
 * POSIX fcntl byte-range locks (MemNode and read-only bundle file, close-clears-locks), sparse-gap pwrite64 across
 * multi-chunk boundaries, open-unlinked st_nlink=0 and growth, and getrandom(2).
 * Written from the Linux manual pages fcntl(2), pread(2), pwrite(2), unlinkat(2), fstat(2), newfstatat(2),
 * getrandom(2), close(2), dup(2), and errno(3). */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

static void cleanup_paths(void) {
    unlink("/tmp/daraja_l13_lock.bin");
    unlink("/tmp/daraja_l13_sparse.bin");
    unlink("/tmp/daraja_l13_unjournal");
}

int main(void) {
    cleanup_paths();

    /* 1. POSIX fcntl byte-range locks (SQLite PENDING/RESERVED/SHARED offsets + split/coalesce + bundle file) */
    int lfd = open("/tmp/daraja_l13_lock.bin", O_RDWR | O_CREAT | O_TRUNC, 0644);
    write(lfd, "lock-target", 11);
    struct flock fl = {0};
    fl.l_type = F_WRLCK;
    fl.l_whence = SEEK_SET;
    fl.l_start = 0x40000000;
    fl.l_len = 1;
    int r_pend = fcntl(lfd, F_SETLK, &fl);
    fl.l_start = 0x40000001;
    int r_res = fcntl(lfd, F_SETLK, &fl);
    fl.l_type = F_RDLCK;
    fl.l_start = 0x40000002;
    fl.l_len = 510;
    int r_shr = fcntl(lfd, F_SETLKW, &fl);
    fl.l_type = F_UNLCK;
    fl.l_start = 0x40000010;
    fl.l_len = 16;
    int r_spl = fcntl(lfd, F_SETLK, &fl);
    fl.l_type = F_WRLCK;
    fl.l_start = 0x40000000;
    fl.l_len = 0;
    int r_get = fcntl(lfd, F_GETLK, &fl);
    int d_lfd = dup(lfd);
    int r_dup = (d_lfd >= 0 && close(d_lfd) == 0) ? 0 : -1;
    close(lfd);

    int bfd = open("data/greeting.txt", O_RDONLY);
    fl.l_type = F_RDLCK;
    fl.l_whence = SEEK_SET;
    fl.l_start = 0;
    fl.l_len = 4;
    int r_brd = fcntl(bfd, F_SETLK, &fl);
    errno = 0;
    fl.l_type = F_WRLCK;
    int r_bwr = fcntl(bfd, F_SETLK, &fl);
    int bwr_ebadf = (r_bwr == -1 && errno == EBADF) ? 1 : 0;
    fl.l_type = F_UNLCK;
    int r_bun = fcntl(bfd, F_SETLK, &fl);
    close(bfd);
    printf("locks=%d/%d/%d/%d/%d/%d/%d bundle=%d/%d/%d\n",
           r_pend, r_res, r_shr, r_spl, r_get, fl.l_type == F_UNLCK ? 1 : 0, r_dup,
           r_brd, bwr_ebadf, r_bun);

    /* 2. Sparse-gap pwrite64 across > 512 B boundaries and cursor preservation */
    int sfd = open("/tmp/daraja_l13_sparse.bin", O_RDWR | O_CREAT | O_TRUNC, 0644);
    pwrite(sfd, "HEAD", 4, 0);
    unsigned char tail_in[700];
    memset(tail_in, 'T', sizeof(tail_in));
    ssize_t pw = pwrite(sfd, tail_in, sizeof(tail_in), 2000);
    off_t cur = lseek(sfd, 0, SEEK_CUR);
    unsigned char full[2700];
    memset(full, 0xAA, sizeof(full));
    ssize_t pr = pread(sfd, full, sizeof(full), 0);
    int head_ok = memcmp(full, "HEAD", 4) == 0;
    int gap_zero = 1;
    for (int i = 4; i < 2000; i++) {
        if (full[i] != 0) gap_zero = 0;
    }
    int tail_ok = memcmp(full + 2000, tail_in, sizeof(tail_in)) == 0;
    close(sfd);
    printf("sparse pw=%zd cur=%lld pr=%zd head=%d gap0=%d tail=%d\n",
           pw, (long long)cur, pr, head_ok, gap_zero, tail_ok);

    /* 3. Open-unlinked file: st_nlink == 0 via fstat and AT_EMPTY_PATH, sparse grow + pread */
    int ufd = open("/tmp/daraja_l13_unjournal", O_RDWR | O_CREAT | O_TRUNC, 0644);
    unsigned char j1[1024];
    memset(j1, 'J', sizeof(j1));
    write(ufd, j1, sizeof(j1));
    int un_rc = unlink("/tmp/daraja_l13_unjournal");
    struct stat st1, st2;
    memset(&st1, 0x55, sizeof(st1));
    memset(&st2, 0x55, sizeof(st2));
    int fst = fstat(ufd, &st1);
    int fst_at = fstatat(ufd, "", &st2, AT_EMPTY_PATH);
    unsigned char j2[512];
    memset(j2, 'K', sizeof(j2));
    ssize_t upw = pwrite(ufd, j2, sizeof(j2), 2048);
    unsigned char jread[2560];
    memset(jread, 0xAA, sizeof(jread));
    ssize_t upr = pread(ufd, jread, sizeof(jread), 0);
    int j1_ok = memcmp(jread, j1, sizeof(j1)) == 0;
    int jgap_ok = 1;
    for (int i = 1024; i < 2048; i++) {
        if (jread[i] != 0) jgap_ok = 0;
    }
    int j2_ok = memcmp(jread + 2048, j2, sizeof(j2)) == 0;
    close(ufd);
    printf("unlinked rc=%d fst=%d/%d nlink=%llu/%llu pw=%zd pr=%zd ok=%d/%d/%d\n",
           un_rc, fst, fst_at, (unsigned long long)st1.st_nlink, (unsigned long long)st2.st_nlink,
           upw, upr, j1_ok, jgap_ok, j2_ok);

    /* 4. getrandom(2): valid fill, buflen==0, and bad flags checked before buflen==0 */
    unsigned char r1[32], r2[32];
    memset(r1, 0, sizeof(r1));
    memset(r2, 0, sizeof(r2));
    long gr1 = syscall(SYS_getrandom, r1, sizeof(r1), 0);
    long gr2 = syscall(SYS_getrandom, r2, sizeof(r2), 0);
    int nz = 0;
    for (size_t i = 0; i < sizeof(r1); i++) {
        if (r1[i] != 0) nz = 1;
    }
    int diff = memcmp(r1, r2, sizeof(r1)) != 0;
    long gr0 = syscall(SYS_getrandom, r1, 0, 0);
    errno = 0;
    long gr_bad0 = syscall(SYS_getrandom, r1, 0, 0x80);
    int e_bad0 = (gr_bad0 == -1 && errno == EINVAL) ? 1 : 0;
    errno = 0;
    long gr_bad1 = syscall(SYS_getrandom, r1, 16, 0x10);
    int e_bad1 = (gr_bad1 == -1 && errno == EINVAL) ? 1 : 0;
    printf("getrandom gr=%ld/%ld nz=%d diff=%d zero=%ld bad=%d/%d\n",
           gr1, gr2, nz, diff, gr0, e_bad0, e_bad1);

    cleanup_paths();
    printf("fs2=ok\n");
    return 0;
}
