/* Daraja Stage L2b AfriSovera W^X check with preloaded DT_NEEDED shared libraries (`libdep_a.so` -> `libdep_b.so`).
 * Confirms post-start anonymous PROT_EXEC mmap and mprotect(RW->RX) both fail with -EACCES. */
#include <errno.h>
#include <stdio.h>
#include <sys/mman.h>

extern int dep_a_compute(int x);

int main(void) {
    if (dep_a_compute(2) <= 0) {
        return 1;
    }
    errno = 0;
    void *bad = mmap(NULL, 4096, PROT_READ | PROT_EXEC, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (bad != MAP_FAILED || errno != EACCES) {
        printf("wx_fail ptr=%p errno=%d\n", bad, errno);
        return 2;
    }
    char *rw = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (rw == MAP_FAILED) {
        return 3;
    }
    errno = 0;
    if (mprotect(rw, 4096, PROT_READ | PROT_EXEC) == 0 || errno != EACCES) {
        printf("mprotect_wx_fail errno=%d\n", errno);
        return 4;
    }
    munmap(rw, 4096);
    printf("l2b_wx: EACCES PASS\n");
    return 0;
}
