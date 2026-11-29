/* l2a_path (Daraja Stage L2a): verifies 256-byte 4 KiB page-clipped read_path at a mapped page boundary
 * before an unmapped guard page, -EFAULT on unmapped reads, and -ENAMETOOLONG at 260 non-NUL bytes.
 * Written from Linux manual pages mmap(2), mprotect(2), open(2), stat(2), and errno(3). */
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>

int main(void) {
    unsigned char *pages = mmap(NULL, 8192, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (pages == MAP_FAILED) {
        printf("mmap failed: %d\n", errno);
        return 1;
    }
    if (mprotect(pages + 4096, 4096, PROT_NONE) != 0) {
        printf("mprotect guard failed: %d\n", errno);
        return 2;
    }

    const char *rel = "data/greeting.txt";
    size_t len_with_nul = strlen(rel) + 1;
    char *edge_path = (char *)(pages + 4096 - len_with_nul);
    memcpy(edge_path, rel, len_with_nul);

    int fd = open(edge_path, O_RDONLY);
    if (fd < 0) {
        printf("edge open failed: %d\n", errno);
        return 3;
    }
    char buf[16];
    memset(buf, 0, sizeof(buf));
    ssize_t rd = read(fd, buf, 6);
    close(fd);
    if (rd != 6 || memcmp(buf, "Habari", 6) != 0) {
        printf("edge read mismatch\n");
        return 4;
    }

    struct stat st;
    if (stat(edge_path, &st) != 0 || st.st_size != 49) {
        printf("edge stat failed: %d size=%lld\n", errno, (long long)st.st_size);
        return 5;
    }

    /* Replace trailing NUL with 'X' so string has no NUL before entering PROT_NONE guard page -> EFAULT. */
    edge_path[len_with_nul - 1] = 'X';
    errno = 0;
    if (open(edge_path, O_RDONLY) != -1 || errno != EFAULT) {
        printf("cross-guard expected EFAULT, got errno=%d\n", errno);
        return 6;
    }

    errno = 0;
    if (open((const char *)(pages + 4096), O_RDONLY) != -1 || errno != EFAULT) {
        printf("guard expected EFAULT, got errno=%d\n", errno);
        return 7;
    }

    char too_long[262];
    memset(too_long, 'a', 260);
    too_long[260] = '\0';
    errno = 0;
    if (open(too_long, O_RDONLY) != -1 || errno != ENAMETOOLONG) {
        printf("too_long expected ENAMETOOLONG, got errno=%d\n", errno);
        return 8;
    }

    munmap(pages, 8192);
    printf("l2a_path: PASS\n");
    return 0;
}
