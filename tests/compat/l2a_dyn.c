/* l2a_dyn (Daraja Stage L2a): dynamically linked musl ET_DYN + PT_INTERP (/lib/ld-musl-x86_64.so.1) parity test.
 * Exercises printf, malloc/free, /tmp file I/O, and anonymous mmap without colliding with INTERP_BIAS.
 * Written from Linux manual pages open(2), read(2), write(2), mmap(2), malloc(3), and stdio(3). */
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

int main(void) {
    printf("l2a_dyn: hello dynamic musl\n");

    char *heap = malloc(8192);
    if (!heap) {
        printf("malloc failed\n");
        return 1;
    }
    memset(heap, 'D', 8192);
    heap[8191] = '\0';
    if (heap[0] != 'D' || heap[4096] != 'D') {
        free(heap);
        return 2;
    }
    free(heap);

    const char *msg = "daraja-l2a-tmp-ok\n";
    int fd = open("/tmp/l2a_dyn.txt", O_RDWR | O_CREAT | O_TRUNC, 0644);
    if (fd < 0) {
        printf("open tmp failed\n");
        return 3;
    }
    ssize_t w = write(fd, msg, strlen(msg));
    if (w != (ssize_t)strlen(msg) || lseek(fd, 0, SEEK_SET) != 0) {
        close(fd);
        return 4;
    }
    char rbuf[32];
    memset(rbuf, 0, sizeof(rbuf));
    ssize_t r = read(fd, rbuf, sizeof(rbuf) - 1);
    close(fd);
    unlink("/tmp/l2a_dyn.txt");
    if (r != (ssize_t)strlen(msg) || strcmp(rbuf, msg) != 0) {
        printf("tmp read mismatch\n");
        return 5;
    }

    size_t map_len = 16u * 4096u;
    unsigned char *mp = mmap(NULL, map_len, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (mp == MAP_FAILED) {
        printf("mmap failed\n");
        return 6;
    }
    for (size_t off = 0; off < map_len; off += 4096u) {
        mp[off] = (unsigned char)((off >> 12) + 0x31);
    }
    for (size_t off = 0; off < map_len; off += 4096u) {
        if (mp[off] != (unsigned char)((off >> 12) + 0x31)) {
            munmap(mp, map_len);
            return 7;
        }
    }
    munmap(mp, map_len);

    printf("l2a_dyn: %s", rbuf);
    printf("l2a_dyn: PASS\n");
    return 0;
}
