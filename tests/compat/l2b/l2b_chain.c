/* Daraja Stage L2b positive test: transitive DT_NEEDED (`l2b_chain` -> `libdep_a.so` -> `libdep_b.so`)
 * and `/work` I/O. Runs identically on Linux and AfriSovera (byte-for-byte stdout/stderr/exit parity). */
#include <errno.h>
#include <stdio.h>

extern int dep_a_compute(int x);
extern const char *dep_a_tag(void);

int main(void) {
    int v1 = dep_a_compute(3);
    int v2 = dep_a_compute(4);
    const char *tag = dep_a_tag();
    printf("chain: v1=%d v2=%d tag=%s\n", v1, v2, tag);

    FILE *fw = fopen("work/l2b_chain.txt", "w+");
    if (!fw) {
        fprintf(stderr, "fopen work failed: %d\n", errno);
        return 2;
    }
    fprintf(fw, "v=%d:%d:%s\n", v1, v2, tag);
    rewind(fw);
    char buf[64] = {0};
    if (!fgets(buf, sizeof(buf), fw)) {
        fclose(fw);
        return 3;
    }
    fclose(fw);
    remove("work/l2b_chain.txt");

    printf("readback: %sl2b_chain: PASS\n", buf);
    return 0;
}
