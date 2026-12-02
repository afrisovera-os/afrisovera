/* mac_hello1 (Daraja stage M1, AFR-0001 7.11): clean-room macOS CLI binary testing argc/argv,
 * printf/puts/snprintf, fprintf(stderr), getenv, stack protector cookie, and exit code 7. */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

int main(int argc, char **argv) {
    char buf[64];
    const char *a1 = (argc > 1) ? argv[1] : "(none)";
    const char *a2 = (argc > 2) ? argv[2] : "(none)";
    const char *env = getenv("AFRI_MAC1");

    puts("hello from daraja-mac");
    snprintf(buf, sizeof(buf), "args=%d:%s:%s env=%s", argc, a1, a2, env ? env : "(null)");
    printf("%s\n", buf);
    fprintf(stderr, "mac_stderr: ok\n");
    return 7;
}
