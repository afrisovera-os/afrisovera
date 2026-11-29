/* fs0 (Daraja L1.2, DARAJA_UNIVERSAL_APPS_PLAN section 6): deterministic file, directory, descriptor, lock, and
 * private file mmap test. Compares byte for byte against Linux (compat-linux-ref vs pc-compat0).
 * Uses only /tmp/daraja_l12 and read-only bundle data/, and cleans up its temporary files before exiting.
 * Written from the Linux manual pages openat(2), mkdirat(2), unlinkat(2), renameat2(2), pread(2), pwrite(2),
 * lseek(2), ftruncate(2), getdents64(2), dup(2), fcntl(2), readlinkat(2), faccessat(2), fstat(2), newfstatat(2),
 * getcwd(3), chdir(2), umask(2), fsync(2), mmap(2), and errno(3). */
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

struct linux_dirent64 {
    uint64_t d_ino;
    int64_t d_off;
    unsigned short d_reclen;
    unsigned char d_type;
    char d_name[];
};

static int cmp_str(const void *a, const void *b) {
    return strcmp(*(const char *const *)a, *(const char *const *)b);
}

int main(void) {
    const char *base = "/tmp/daraja_l12";
    char cwd[256];
    char buf[64];
    int rc;

    /* clean any stale tree from an earlier run on Linux */
    unlink("/tmp/daraja_l12/a.txt");
    unlink("/tmp/daraja_l12/b.txt");
    unlink("/tmp/daraja_l12/sub/x.txt");
    unlink("/tmp/daraja_l12/sub2/y.txt");
    unlink("/tmp/daraja_l12/mmap.bin");
    rmdir("/tmp/daraja_l12/sub");
    rmdir("/tmp/daraja_l12/sub2");
    rmdir(base);

    int root_fd = open(".", O_RDONLY | O_DIRECTORY);

    rc = mkdir(base, 0755);
    printf("mkdir_base=%d\n", rc == 0 ? 0 : -errno);
    errno = 0;
    rc = mkdir(base, 0755);
    printf("mkdir_dup=%d errno=%s\n", rc, errno == EEXIST ? "EEXIST" : "OTHER");

    rc = chdir(base);
    printf("chdir=%d cwd=%s\n", rc, getcwd(cwd, sizeof(cwd)) ? cwd : "ERR");

    mode_t old_um = umask(0027);
    mode_t prev_um = umask(old_um);
    printf("umask_round=%03o\n", (unsigned)prev_um);

    int fd = openat(AT_FDCWD, "a.txt", O_RDWR | O_CREAT | O_EXCL, 0644);
    printf("creat_ok=%d\n", fd >= 3 ? 1 : 0);
    errno = 0;
    int dup_excl = openat(AT_FDCWD, "a.txt", O_RDWR | O_CREAT | O_EXCL, 0644);
    printf("creat_excl=%d errno=%s\n", dup_excl, errno == EEXIST ? "EEXIST" : "OTHER");

    ssize_t n = write(fd, "abcdef", 6);
    ssize_t pw = pwrite(fd, "XYZ", 3, 2);
    off_t cur = lseek(fd, 0, SEEK_CUR);
    memset(buf, 0, sizeof(buf));
    ssize_t pr = pread(fd, buf, 6, 0);
    buf[6] = '\0';
    off_t end = lseek(fd, 0, SEEK_END);
    printf("rw n=%zd pw=%zd cur=%lld pr=%zd data=%s end=%lld\n",
           n, pw, (long long)cur, pr, buf, (long long)end);

    int ap = open("a.txt", O_WRONLY | O_APPEND);
    write(ap, "!", 1);
    close(ap);

    rc = ftruncate(fd, 12);
    memset(buf, 0x55, 16);
    pr = pread(fd, buf, 12, 0);
    int tail_zero = 1;
    for (int i = 7; i < 12; i++) {
        if (buf[i] != 0) tail_zero = 0;
    }
    rc |= ftruncate(fd, 5);
    struct stat st;
    fstat(fd, &st);
    memset(buf, 0, sizeof(buf));
    pread(fd, buf, 5, 0);
    printf("trunc rc=%d tail_zero=%d size=%lld head=%s fsync=%d fdatasync=%d\n",
           rc, tail_zero, (long long)st.st_size, buf, fsync(fd), fdatasync(fd));

    /* dup, dup2, dup3, fcntl fd/fl/dup/locks */
    int d1 = dup(fd);
    int d2 = dup2(fd, 12);
    int d3 = syscall(SYS_dup3, fd, 14, O_CLOEXEC);
    lseek(fd, 1, SEEK_SET);
    off_t d1_off = lseek(d1, 0, SEEK_CUR);
    int fl12 = fcntl(d2, F_GETFD);
    int fl14 = fcntl(d3, F_GETFD);
    fcntl(d2, F_SETFD, FD_CLOEXEC);
    int fl12_after = fcntl(d2, F_GETFD);
    int d4 = fcntl(fd, F_DUPFD_CLOEXEC, 18);
    int fl_d4 = fcntl(d4, F_GETFD);
    struct flock lk = {.l_type = F_WRLCK, .l_whence = SEEK_SET, .l_start = 0, .l_len = 5, .l_pid = 0};
    int lk_set = fcntl(fd, F_SETLK, &lk);
    struct flock probe = {.l_type = F_WRLCK, .l_whence = SEEK_SET, .l_start = 0, .l_len = 5, .l_pid = 0};
    int lk_get = fcntl(d1, F_GETLK, &probe);
    lk.l_type = F_UNLCK;
    int lk_un = fcntl(fd, F_SETLK, &lk);
    printf("dup off=%lld fd12=%d fd14=%d fd12_after=%d d4ge18=%d fl_d4=%d lk=%d/%d/%d/%d\n",
           (long long)d1_off, fl12, fl14, fl12_after, d4 >= 18 ? 1 : 0, fl_d4,
           lk_set, lk_get, probe.l_type == F_UNLCK ? 1 : 0, lk_un);
    close(d4);
    close(d3);
    close(d2);
    close(d1);
    close(fd);

    /* mkdir, cross-dir rename, overwrite rename, non-empty rmdir, unlink */
    mkdir("sub", 0755);
    mkdir("sub2", 0755);
    int xf = open("sub/x.txt", O_WRONLY | O_CREAT | O_TRUNC, 0644);
    write(xf, "from-x", 6);
    close(xf);
    int r1 = rename("a.txt", "b.txt");
    int r2 = syscall(SYS_renameat2, AT_FDCWD, "sub/x.txt", AT_FDCWD, "sub2/y.txt", 0);
    int r3 = rename("b.txt", "sub2/y.txt");
    errno = 0;
    int rm_ne = rmdir("sub2");
    int e_ne = errno;
    memset(buf, 0, sizeof(buf));
    int yf = open("sub2/y.txt", O_RDONLY);
    ssize_t yr = read(yf, buf, 16);
    close(yf);
    printf("rename=%d/%d/%d rmdir_ne=%d(%s) y=%zd:%s\n",
           r1, r2, r3, rm_ne, e_ne == ENOTEMPTY ? "ENOTEMPTY" : "OTHER", yr, buf);

    /* getdents64 (verify . and .. exist, print non-dot sorted names + types) */
    int dfd = open(".", O_RDONLY | O_DIRECTORY);
    mkdirat(dfd, "at_dir", 0755);
    int at_f = openat(dfd, "at_dir/at.txt", O_WRONLY | O_CREAT | O_TRUNC, 0644);
    write(at_f, "ok", 2);
    close(at_f);
    fchdir(dfd);
    unlinkat(dfd, "at_dir/at.txt", 0);
    unlinkat(dfd, "at_dir", AT_REMOVEDIR);
    char dbuf[1024];
    int saw_dot = 0, saw_dotdot = 0;
    const char *names[16];
    char name_store[16][64];
    int n_names = 0;
    for (;;) {
        long nread = syscall(SYS_getdents64, dfd, dbuf, sizeof(dbuf));
        if (nread <= 0) break;
        for (long pos = 0; pos < nread;) {
            struct linux_dirent64 *d = (struct linux_dirent64 *)(dbuf + pos);
            if (strcmp(d->d_name, ".") == 0) saw_dot = 1;
            else if (strcmp(d->d_name, "..") == 0) saw_dotdot = 1;
            else if (n_names < 16) {
                snprintf(name_store[n_names], sizeof(name_store[n_names]), "%s:%s",
                         d->d_name, d->d_type == DT_DIR ? "d" : "r");
                names[n_names] = name_store[n_names];
                n_names++;
            }
            pos += d->d_reclen;
        }
    }
    close(dfd);
    qsort(names, n_names, sizeof(names[0]), cmp_str);
    printf("dents dots=%d/%d count=%d", saw_dot, saw_dotdot, n_names);
    for (int i = 0; i < n_names; i++) printf(" %s", names[i]);
    printf("\n");

    /* bundle read, stat, readlinkat, access */
    struct stat bst;
    int bstat = fstatat(root_fd, "data/greeting.txt", &bst, 0);
    errno = 0;
    ssize_t rl = readlinkat(root_fd, "data/greeting.txt", buf, sizeof(buf));
    int rl_e = errno;
    int acc_ok = faccessat(root_fd, "data/greeting.txt", R_OK, 0);
    errno = 0;
    int acc_no = faccessat(root_fd, "data/no_such_file", F_OK, 0);
    printf("bundle stat=%d size=%lld rl=%zd(%s) acc=%d/%d(%s)\n",
           bstat, (long long)bst.st_size, rl, rl_e == EINVAL ? "EINVAL" : "OTHER",
           acc_ok, acc_no, errno == ENOENT ? "ENOENT" : "OTHER");

    /* file-backed MAP_PRIVATE mmap: page offset, zero tail past EOF, COW write isolation, bad offset */
    int mf = open("mmap.bin", O_RDWR | O_CREAT | O_TRUNC, 0644);
    unsigned char pat[4106];
    memset(pat, 'A', 4096);
    memcpy(pat + 4096, "PAGE2_DATA", 10);
    write(mf, pat, sizeof(pat));

    unsigned char *m0 = mmap(NULL, 8192, PROT_READ | PROT_WRITE, MAP_PRIVATE, mf, 0);
    int tail0 = 1;
    for (int i = 4106; i < 8192; i++) {
        if (m0[i] != 0) tail0 = 0;
    }
    char cow_before = (char)m0[4096];
    m0[4096] = 'Z';
    char file_after = 0;
    pread(mf, &file_after, 1, 4096);
    munmap(m0, 8192);

    unsigned char *m1 = mmap(NULL, 4096, PROT_READ, MAP_PRIVATE, mf, 4096);
    char p2[11];
    memcpy(p2, m1, 10);
    p2[10] = '\0';
    int m1_zero = 1;
    for (int i = 10; i < 4096; i++) {
        if (m1[i] != 0) m1_zero = 0;
    }
    munmap(m1, 4096);

    errno = 0;
    void *mbad = mmap(NULL, 4096, PROT_READ, MAP_PRIVATE, mf, 1);
    printf("mmap tail0=%d cow=%c->%c p2=%s p2z=%d bad=%d(%s)\n",
           tail0, cow_before, file_after, p2, m1_zero,
           mbad == MAP_FAILED ? 1 : 0, errno == EINVAL ? "EINVAL" : "OTHER");
    close(mf);

    /* cleanup */
    unlink("mmap.bin");
    unlink("sub2/y.txt");
    rmdir("sub");
    rmdir("sub2");
    fchdir(root_fd);
    close(root_fd);
    int rmdir_end = rmdir(base);
    printf("cleanup=%d\n", rmdir_end);
    return 0;
}
