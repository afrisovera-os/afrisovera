/* win_cli1b (Daraja stage W1b, AFR-0001 7.8): capability-scoped Win32 file/arg CLI test WITHOUT -nostdlib.
 * Modes:
 *   (default)       : full W1b suite (`GetCommandLineA/W`, `CreateFileW/A`, `GetFileSizeEx`, `SetFilePointerEx`,
 *                     `/work` write/read/seek/delete, `ERROR_INVALID_HANDLE`, `ERROR_INVALID_NAME=123`,
 *                     `ERROR_PATH_NOT_FOUND=3`, `ERROR_ACCESS_DENIED=5`, CRT `fopen` confinement).
 *   --cap-args      : verify `MAX_ARGS = 63` / `MAX_ENV = 63` null-terminated limits when >63 supplied.
 */
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <windows.h>

static int has_substr(const char *hay, const char *needle) {
    size_t n = strlen(needle);
    for (size_t i = 0; hay[i] != '\0'; i++) {
        if (strncmp(hay + i, needle, n) == 0) return 1;
    }
    return 0;
}

static int check_denied(const char *path_a, const WCHAR *path_w) {
    HANDLE h = CreateFileW(path_w, GENERIC_READ, FILE_SHARE_READ, NULL, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, NULL);
    if (h != INVALID_HANDLE_VALUE || GetLastError() != ERROR_ACCESS_DENIED) {
        printf("FAIL_DENY_W path=%s h=%p err=%lu\n", path_a, h, (unsigned long)GetLastError());
        if (h != INVALID_HANDLE_VALUE) CloseHandle(h);
        return 0;
    }
    HANDLE ha = CreateFileA(path_a, GENERIC_READ, FILE_SHARE_READ, NULL, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, NULL);
    if (ha != INVALID_HANDLE_VALUE || GetLastError() != ERROR_ACCESS_DENIED) {
        printf("FAIL_DENY_A path=%s ha=%p err=%lu\n", path_a, ha, (unsigned long)GetLastError());
        if (ha != INVALID_HANDLE_VALUE) CloseHandle(ha);
        return 0;
    }
    DWORD attr = GetFileAttributesW(path_w);
    if (attr != INVALID_FILE_ATTRIBUTES || GetLastError() != ERROR_ACCESS_DENIED) {
        printf("FAIL_DENY_ATTR path=%s attr=%lu err=%lu\n", path_a, (unsigned long)attr, (unsigned long)GetLastError());
        return 0;
    }
    return 1;
}

int main(int argc, char **argv, char **envp) {
    if (argc >= 2 && strcmp(argv[1], "--cap-args") == 0) {
        int envc = 0;
        while (envp && envp[envc] != NULL && envc < 128) {
            envc++;
        }
        if (argc != 63 || argv[63] != NULL || envc != 63 || envp[63] != NULL) {
            printf("FAIL_CAP argc=%d argv63=%p envc=%d\n", argc, (void *)argv[63], envc);
            return 10;
        }
        printf("win_cli1b_cap: argc=%d last=%s envc=%d PASS\n", argc, argv[62], envc);
        return 0;
    }

    if (argc != 3 || strcmp(argv[1], "--mode") != 0 || strcmp(argv[2], "w1b") != 0) {
        printf("FAIL_ARGS argc=%d\n", argc);
        return 1;
    }
    const char *cmd_a = GetCommandLineA();
    const WCHAR *cmd_w = GetCommandLineW();
    if (!cmd_a || !has_substr(cmd_a, "w1b") || !cmd_w || wcslen(cmd_w) < 3) {
        printf("FAIL_CMDLINE\n");
        return 2;
    }

    /* 1. GetFileSizeEx on bundle file + NULL/std/invalid handle checks */
    HANDLE hg = CreateFileW(L"data\\greeting.txt", GENERIC_READ, FILE_SHARE_READ, NULL, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, NULL);
    if (hg == INVALID_HANDLE_VALUE) {
        printf("FAIL_OPEN_GREET err=%lu\n", (unsigned long)GetLastError());
        return 3;
    }
    LARGE_INTEGER sz, bad_sz;
    sz.QuadPart = -1;
    if (!GetFileSizeEx(hg, &sz) || sz.QuadPart <= 0) {
        printf("FAIL_SIZE_GREET sz=%lld err=%lu\n", (long long)sz.QuadPart, (unsigned long)GetLastError());
        CloseHandle(hg);
        return 4;
    }
    if (GetFileSizeEx(hg, NULL) || GetLastError() != ERROR_INVALID_PARAMETER) {
        printf("FAIL_SIZE_NULLPTR err=%lu\n", (unsigned long)GetLastError());
        CloseHandle(hg);
        return 5;
    }
    HANDLE h_out = GetStdHandle(STD_OUTPUT_HANDLE);
    if (GetFileSizeEx(h_out, &bad_sz) || GetLastError() != ERROR_INVALID_HANDLE) {
        printf("FAIL_SIZE_STDOUT err=%lu\n", (unsigned long)GetLastError());
        CloseHandle(hg);
        return 6;
    }
    if (GetFileSizeEx(NULL, &bad_sz) || GetLastError() != ERROR_INVALID_HANDLE) {
        printf("FAIL_SIZE_ZERO err=%lu\n", (unsigned long)GetLastError());
        CloseHandle(hg);
        return 7;
    }
    if (GetFileSizeEx(INVALID_HANDLE_VALUE, &bad_sz) || GetLastError() != ERROR_INVALID_HANDLE) {
        printf("FAIL_SIZE_INV err=%lu\n", (unsigned long)GetLastError());
        CloseHandle(hg);
        return 8;
    }
    CloseHandle(hg);

    /* 2. /work file write, GetFileSizeEx, SetFilePointerEx, ReadFile, DeleteFileA */
    HANDLE hw = CreateFileW(L"work\\w1b_out.txt", GENERIC_WRITE | GENERIC_READ, 0, NULL, CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, NULL);
    if (hw == INVALID_HANDLE_VALUE) {
        printf("FAIL_CREATE_WORK err=%lu\n", (unsigned long)GetLastError());
        return 9;
    }
    const char *payload = "AfriSovera-W1b-OK!";
    DWORD wrote = 0;
    if (!WriteFile(hw, payload, (DWORD)strlen(payload), &wrote, NULL) || wrote != (DWORD)strlen(payload)) {
        printf("FAIL_WRITE_WORK wrote=%lu err=%lu\n", (unsigned long)wrote, (unsigned long)GetLastError());
        CloseHandle(hw);
        return 10;
    }
    LARGE_INTEGER wsz;
    if (!GetFileSizeEx(hw, &wsz) || wsz.QuadPart != (LONGLONG)strlen(payload)) {
        printf("FAIL_SIZE_WORK sz=%lld\n", (long long)wsz.QuadPart);
        CloseHandle(hw);
        return 11;
    }
    LARGE_INTEGER dist, np;
    dist.QuadPart = -3;
    if (!SetFilePointerEx(hw, dist, &np, FILE_END) || np.QuadPart != wsz.QuadPart - 3) {
        printf("FAIL_SEEK_WORK np=%lld err=%lu\n", (long long)np.QuadPart, (unsigned long)GetLastError());
        CloseHandle(hw);
        return 12;
    }
    char tail[8] = {0};
    DWORD got = 0;
    if (!ReadFile(hw, tail, 3, &got, NULL) || got != 3 || strcmp(tail, "OK!") != 0) {
        printf("FAIL_READ_WORK tail=%s\n", tail);
        CloseHandle(hw);
        return 13;
    }
    CloseHandle(hw);

    HANDLE ha = CreateFileA("work/w1b_out.txt", GENERIC_READ, FILE_SHARE_READ, NULL, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, NULL);
    if (ha == INVALID_HANDLE_VALUE || !GetFileSizeEx(ha, &wsz) || wsz.QuadPart != (LONGLONG)strlen(payload)) {
        printf("FAIL_REOPEN_A err=%lu\n", (unsigned long)GetLastError());
        if (ha != INVALID_HANDLE_VALUE) CloseHandle(ha);
        return 14;
    }
    CloseHandle(ha);
    if (!DeleteFileA("work/w1b_out.txt")) {
        printf("FAIL_DELETE_WORK err=%lu\n", (unsigned long)GetLastError());
        return 15;
    }

    /* 3. Capability path confinement */
    HANDLE h_bad;
    h_bad = CreateFileW(L"C:\\Windows\\win.ini", GENERIC_READ, FILE_SHARE_READ, NULL, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, NULL);
    if (h_bad != INVALID_HANDLE_VALUE || GetLastError() != ERROR_INVALID_NAME) {
        printf("FAIL_DRIVE err=%lu\n", (unsigned long)GetLastError());
        return 16;
    }
    h_bad = CreateFileW(L"\\\\server\\share\\x", GENERIC_READ, FILE_SHARE_READ, NULL, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, NULL);
    if (h_bad != INVALID_HANDLE_VALUE || GetLastError() != ERROR_INVALID_NAME) {
        printf("FAIL_UNC err=%lu\n", (unsigned long)GetLastError());
        return 17;
    }
    h_bad = CreateFileW(L"..\\secret", GENERIC_READ, FILE_SHARE_READ, NULL, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, NULL);
    if (h_bad != INVALID_HANDLE_VALUE || GetLastError() != ERROR_PATH_NOT_FOUND) {
        printf("FAIL_DOTDOT err=%lu\n", (unsigned long)GetLastError());
        return 18;
    }

    if (!check_denied("/system/secret", L"\\system\\secret")
        || !check_denied("/etc/afrihost/site.conf", L"\\etc\\afrihost\\site.conf")
        || !check_denied("/daraja/stdin", L"\\daraja\\stdin")
        || !check_denied("sibling/secret.txt", L"sibling\\secret.txt")) {
        return 19;
    }

    h_bad = CreateFileW(L"data\\greeting.txt", GENERIC_WRITE, 0, NULL, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, NULL);
    if (h_bad != INVALID_HANDLE_VALUE || GetLastError() != ERROR_ACCESS_DENIED) {
        printf("FAIL_RO_WRITE err=%lu\n", (unsigned long)GetLastError());
        return 20;
    }

    errno = 0;
    FILE *fp_sec = fopen("/etc/afrihost/site.conf", "rb");
    if (fp_sec != NULL || errno != EACCES) {
        printf("FAIL_CRT_DENY fp=%p errno=%d\n", (void *)fp_sec, errno);
        if (fp_sec) fclose(fp_sec);
        return 21;
    }

    printf("win_cli1b: greet_sz=%lld work_sz=%lld PASS\n", (long long)sz.QuadPart, (long long)wsz.QuadPart);
    fprintf(stderr, "w1b_stderr: ok\n");
    return 0;
}
