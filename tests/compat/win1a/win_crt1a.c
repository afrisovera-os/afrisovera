/* win_crt1a (Daraja stage W1a, AFR-0001 7.8): standard mingw-w64 CRT console binary WITHOUT -nostdlib.
 * Tests CRT startup, int main(int argc, char **argv), getenv / GetEnvironmentVariableA/W, printf / fprintf(stderr),
 * fopen / fseek / ftell / fread / fwrite / remove, SetFilePointerEx, DeleteFileW, GetFileAttributesW, TlsAlloc,
 * QPC, and clean exit(0). */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <windows.h>

int main(int argc, char **argv) {
    if (argc != 3 || strcmp(argv[1], "alpha") != 0 || strcmp(argv[2], "beta") != 0) {
        printf("BAD_ARGS argc=%d\n", argc);
        return 1;
    }
    printf("crt_args: argc=%d a1=%s a2=%s\n", argc, argv[1], argv[2]);
    fprintf(stderr, "crt_stderr: ok\n");

    const char *env_c = getenv("AFRI_W1A");
    char env_a[64] = {0};
    DWORD env_an = GetEnvironmentVariableA("afri_w1a", env_a, sizeof(env_a));
    WCHAR env_w[64] = {0};
    DWORD env_wn = GetEnvironmentVariableW(L"AFRI_W1A", env_w, 64);
    if (!env_c || strcmp(env_c, "karibu_win") != 0 || env_an != 10 || strcmp(env_a, "karibu_win") != 0 || env_wn != 10) {
        printf("BAD_ENV c=%s an=%lu wn=%lu\n", env_c ? env_c : "(null)", (unsigned long)env_an, (unsigned long)env_wn);
        return 2;
    }
    printf("crt_env: %s\n", env_c);

    FILE *fin = fopen("data\\greeting.txt", "rb");
    if (!fin) {
        printf("BAD_FOPEN_GREETING\n");
        return 3;
    }
    fseek(fin, 0, SEEK_END);
    long glen = ftell(fin);
    fseek(fin, 0, SEEK_SET);
    char gbuf[128] = {0};
    size_t gr = fread(gbuf, 1, sizeof(gbuf) - 1, fin);
    fclose(fin);
    if (glen <= 0 || gr != (size_t)glen) {
        printf("BAD_READ_GREETING len=%ld r=%zu\n", glen, gr);
        return 4;
    }
    printf("crt_greeting: %s", gbuf);

    FILE *fw = fopen("tmp\\crt1a.txt", "wb+");
    if (!fw) {
        printf("BAD_FOPEN_TMP\n");
        return 5;
    }
    const char *msg = "Daraja W1a CRT";
    fwrite(msg, 1, strlen(msg), fw);
    fseek(fw, 7, SEEK_SET);
    char tail[16] = {0};
    size_t tr = fread(tail, 1, 7, fw);
    fclose(fw);
    if (tr != 7 || strcmp(tail, "W1a CRT") != 0) {
        printf("BAD_SEEK_READ tr=%zu tail=%s\n", tr, tail);
        return 6;
    }

    DWORD attr_tmp = GetFileAttributesW(L"tmp\\crt1a.txt");
    DWORD attr_ro = GetFileAttributesW(L"data\\greeting.txt");
    if (attr_tmp == INVALID_FILE_ATTRIBUTES || (attr_ro & FILE_ATTRIBUTE_READONLY) == 0) {
        printf("BAD_ATTRS tmp=%lu ro=%lu\n", (unsigned long)attr_tmp, (unsigned long)attr_ro);
        return 7;
    }
    if (remove("tmp\\crt1a.txt") != 0 || GetFileAttributesW(L"tmp\\crt1a.txt") != INVALID_FILE_ATTRIBUTES) {
        printf("BAD_REMOVE\n");
        return 8;
    }
    if (DeleteFileW(L"data\\greeting.txt") || GetLastError() != ERROR_ACCESS_DENIED) {
        printf("BAD_DELETE_RO\n");
        return 9;
    }

    /* SetFilePointerEx negative seek refusal + TLS slots + QPC */
    HANDLE hg = CreateFileW(L"data\\greeting.txt", GENERIC_READ, FILE_SHARE_READ, NULL, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, NULL);
    LARGE_INTEGER li;
    LARGE_INTEGER np;
    li.QuadPart = -5;
    if (SetFilePointerEx(hg, li, &np, FILE_BEGIN) || GetLastError() != ERROR_NEGATIVE_SEEK) {
        printf("BAD_NEG_SEEK\n");
        return 10;
    }
    li.QuadPart = 7;
    if (!SetFilePointerEx(hg, li, &np, FILE_BEGIN) || np.QuadPart != 7) {
        printf("BAD_SEEK_EX\n");
        return 11;
    }
    CloseHandle(hg);

    DWORD tls = TlsAlloc();
    if (tls == TLS_OUT_OF_INDEXES || !TlsSetValue(tls, (LPVOID)(uintptr_t)0x12345678u)
        || (uintptr_t)TlsGetValue(tls) != 0x12345678u || !TlsFree(tls)) {
        printf("BAD_TLS\n");
        return 12;
    }

    LARGE_INTEGER q0, q1, freq;
    QueryPerformanceFrequency(&freq);
    QueryPerformanceCounter(&q0);
    QueryPerformanceCounter(&q1);
    if (freq.QuadPart <= 0 || q1.QuadPart < q0.QuadPart) {
        printf("BAD_QPC\n");
        return 13;
    }

    printf("win_crt1a: PASS\n");
    return 0;
}
