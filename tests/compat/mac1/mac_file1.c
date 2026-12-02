/* mac_file1 (Daraja stage M1, AFR-0001 7.11): tests getcwd, fopen/fseek/ftell/fread/fclose on bundle
 * read-only data/greeting.txt, POSIX open/write/lseek/read/fstat/unlink in tmp/, errno, and confinement. */
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

int main(void) {
    char cwd[128] = {0};
    if (!getcwd(cwd, sizeof(cwd))) {
        printf("BAD_GETCWD err=%d\n", errno);
        return 1;
    }

    FILE *f = fopen("data/greeting.txt", "rb");
    if (!f) {
        printf("BAD_FOPEN err=%d\n", errno);
        return 2;
    }
    fseek(f, 0, SEEK_END);
    long sz = ftell(f);
    fseek(f, 0, SEEK_SET);
    char g[64] = {0};
    size_t nr = fread(g, 1, sizeof(g) - 1, f);
    fclose(f);
    printf("greet=%ld:%zu:%s", sz, nr, g);
    if (sz > 0 && g[nr - 1] != '\n') {
        printf("\n");
    }

    int fd = open("tmp/mac1.dat", O_CREAT | O_RDWR | O_TRUNC, 0644);
    if (fd < 0) {
        printf("BAD_OPEN_TMP err=%d\n", errno);
        return 3;
    }
    const char *msg = "AfriSovera-Mac";
    if (write(fd, msg, 14) != 14) {
        printf("BAD_WRITE_TMP err=%d\n", errno);
        close(fd);
        return 4;
    }
    if (lseek(fd, 4, SEEK_SET) != 4) {
        printf("BAD_LSEEK err=%d\n", errno);
        close(fd);
        return 5;
    }
    char tail[16] = {0};
    ssize_t tr = read(fd, tail, 10);
    struct stat st;
    int fs_rc = fstat(fd, &st);
    close(fd);
    if (tr != 10 || strcmp(tail, "Sovera-Mac") != 0 || fs_rc != 0 || st.st_size != 14) {
        printf("BAD_STAT_READ tr=%zd tail=%s fs=%d sz=%lld\n", tr, tail, fs_rc, (long long)st.st_size);
        return 6;
    }
    if (unlink("tmp/mac1.dat") != 0) {
        printf("BAD_UNLINK err=%d\n", errno);
        return 7;
    }

    errno = 0;
    int bad = open("../secret.txt", O_RDONLY);
    int e_esc = errno;
    errno = 0;
    int bad_ro = open("data/greeting.txt", O_WRONLY);
    int e_ro = errno;
    printf("file1_ok: cwd_ok=%d stat=%lld esc=%d:%d ro=%d:%d\n",
           cwd[0] == '/', (long long)st.st_size, bad, e_esc != 0, bad_ro, e_ro != 0);
    return (bad == -1 && e_esc != 0 && bad_ro == -1 && e_ro != 0) ? 0 : 8;
}
