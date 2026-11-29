/* l2a_dyn_wx (Daraja Stage L2a): dynamic ET_DYN + PT_INTERP binary checking that post-start mprotect
 * adding PROT_EXEC is refused with EACCES by daraja-linux and foreign.rs W^X invariant.
 * Written from Linux manual pages mmap(2), mprotect(2), and errno(3). */
#include <errno.h>
#include <stdio.h>
#include <sys/mman.h>

int main(void) {
    void *p = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (p == MAP_FAILED) {
        printf("mmap failed\n");
        return 1;
    }
    errno = 0;
    int r = mprotect(p, 4096, PROT_READ | PROT_EXEC);
    int e = errno;
    munmap(p, 4096);
    if (r == -1 && e == EACCES) {
        printf("l2a_dyn_wx: EACCES PASS\n");
        return 0;
    }
    printf("l2a_dyn_wx: FAIL r=%d errno=%d\n", r, e);
    return 2;
}
