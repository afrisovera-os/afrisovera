/* l2a_spie (Daraja Stage L2a): static-PIE (ET_DYN without PT_INTERP) parity test.
 * Written from Linux manual pages open(2), read(2), malloc(3), getpid(2), and stdio(3). */
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

int main(void) {
    printf("l2a_spie: hello static-pie\n");
    unsigned char *buf = malloc(4096);
    if (!buf) {
        printf("malloc failed\n");
        return 1;
    }
    for (size_t i = 0; i < 4096; i++) {
        buf[i] = (unsigned char)((i * 13 + 7) & 0xFF);
    }
    for (size_t i = 0; i < 4096; i++) {
        if (buf[i] != (unsigned char)((i * 13 + 7) & 0xFF)) {
            printf("heap verify failed\n");
            free(buf);
            return 2;
        }
    }
    free(buf);

    int fd = open("data/greeting.txt", O_RDONLY);
    if (fd < 0) {
        printf("open failed\n");
        return 3;
    }
    char g[8];
    memset(g, 0, sizeof(g));
    ssize_t n = read(fd, g, 6);
    close(fd);
    if (n != 6 || memcmp(g, "Habari", 6) != 0 || getpid() <= 0) {
        printf("read or pid failed\n");
        return 4;
    }
    printf("l2a_spie: %s\n", g);
    printf("l2a_spie: PASS\n");
    return 0;
}
