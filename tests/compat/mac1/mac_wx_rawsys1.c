/* mac_wx_rawsys1 (Daraja stage M1, AFR-0001 7.11): tests strict W^X refusal via mprotect(PROT_EXEC)
 * and, when invoked with argv[1] == "rawsys", executes an unmediated `syscall` instruction outside the stub. */
#include <errno.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>

int main(int argc, char **argv) {
    void *p = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0);
    if (p == MAP_FAILED) {
        printf("BAD_MMAP err=%d\n", errno);
        return 1;
    }
    *(volatile uint8_t *)p = 0xC3; /* ret */

    errno = 0;
    int rc = mprotect(p, 4096, PROT_READ | PROT_WRITE | PROT_EXEC);
    int rwx_denied = (rc == -1 && errno != 0);

    void *q = mmap(NULL, 4096, PROT_READ | PROT_WRITE | PROT_EXEC, MAP_PRIVATE | MAP_ANON, -1, 0);
    int mmap_rwx_denied = (q == MAP_FAILED);

    munmap(p, 4096);
    printf("wx1: rwx_denied=%d mmap_rwx_denied=%d\n", rwx_denied, mmap_rwx_denied);
    fflush(stdout);

    if (argc > 1 && strcmp(argv[1], "rawsys") == 0) {
#if defined(__x86_64__)
        __asm__ volatile("mov $1, %%rax\n\tsyscall\n\t" ::: "rax", "rcx", "r11", "memory");
#endif
        return 99;
    }

    return rwx_denied ? 0 : 2;
}
