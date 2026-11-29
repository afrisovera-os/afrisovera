/* win_caps0 (Daraja stage W0, AFR-0001 7.8): AfriSovera-only sandbox & error-code checks.
 * Tests bundle write refusal (ERROR_ACCESS_DENIED=5), dotdot escape (ERROR_PATH_NOT_FOUND=3), drive letter & UNC &
 * unpaired surrogate refusal (ERROR_INVALID_NAME=123), non-zero hTemplateFile / lpOverlapped (ERROR_INVALID_PARAMETER=87),
 * atomic 8 MiB ERROR_DISK_FULL (112), and invalid CloseHandle (ERROR_INVALID_HANDLE=6).
 * Graded directly by scripts/pc-win0-test.sh (never executed on windows-latest). */
#include <windows.h>

static int failures = 0;

static void write_str(HANDLE h, const char *s) {
    DWORD n = 0;
    DWORD len = 0;
    while (s[len] != '\0') len++;
    WriteFile(h, s, len, &n, NULL);
}

static void check(HANDLE out, const char *name, int ok) {
    write_str(out, name);
    write_str(out, ok ? ": PASS\n" : ": FAIL\n");
    if (!ok) failures++;
}

static char big_chunk[65536];

void mainCRTStartup(void) {
    HANDLE out = GetStdHandle(STD_OUTPUT_HANDLE);

    HANDLE h_ro = CreateFileW(L"data\\greeting.txt", GENERIC_WRITE, 0, NULL, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, NULL);
    check(out, "bundle_write_denied", h_ro == INVALID_HANDLE_VALUE && GetLastError() == ERROR_ACCESS_DENIED);

    HANDLE h_esc = CreateFileW(L"tmp\\..\\data\\greeting.txt", GENERIC_READ, 0, NULL, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, NULL);
    check(out, "dotdot_escape", h_esc == INVALID_HANDLE_VALUE && GetLastError() == ERROR_PATH_NOT_FOUND);

    HANDLE h_drv = CreateFileW(L"C:\\tmp\\x.txt", GENERIC_READ, 0, NULL, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, NULL);
    check(out, "drive_letter_denied", h_drv == INVALID_HANDLE_VALUE && GetLastError() == ERROR_INVALID_NAME);

    HANDLE h_unc = CreateFileW(L"\\\\server\\share\\x.txt", GENERIC_READ, 0, NULL, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, NULL);
    check(out, "unc_denied", h_unc == INVALID_HANDLE_VALUE && GetLastError() == ERROR_INVALID_NAME);

    static const WCHAR unpaired[] = { 't', 'm', 'p', '\\', 0xD800, 0 };
    HANDLE h_sur = CreateFileW(unpaired, GENERIC_READ, 0, NULL, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, NULL);
    check(out, "unpaired_surrogate_denied", h_sur == INVALID_HANDLE_VALUE && GetLastError() == ERROR_INVALID_NAME);

    HANDLE h_tpl = CreateFileW(L"tmp\\tpl.txt", GENERIC_READ | GENERIC_WRITE, 0, NULL, CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, (HANDLE)1);
    check(out, "nonzero_template_denied", h_tpl == INVALID_HANDLE_VALUE && GetLastError() == ERROR_INVALID_PARAMETER);

    OVERLAPPED ov;
    ov.Internal = 0;
    ov.InternalHigh = 0;
    ov.Offset = 0;
    ov.OffsetHigh = 0;
    ov.hEvent = NULL;
    DWORD n = 0;
    BOOL ov_ok = WriteFile(out, "x", 1, &n, &ov);
    check(out, "overlapped_write_denied", !ov_ok && GetLastError() == ERROR_INVALID_PARAMETER);

    /* 8 MiB DATA_CAP enforcement -> ERROR_DISK_FULL (112). */
    for (int i = 0; i < (int)sizeof(big_chunk); i++) ((volatile char *)big_chunk)[i] = 'W';
    HANDLE h_cap = CreateFileW(L"tmp\\cap.bin", GENERIC_READ | GENERIC_WRITE, 0, NULL, CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, NULL);
    DWORD total = 0;
    while (h_cap != INVALID_HANDLE_VALUE && total < (8u << 20)) {
        DWORD w = 0;
        if (!WriteFile(h_cap, big_chunk, sizeof(big_chunk), &w, NULL) || w != sizeof(big_chunk)) break;
        total += w;
    }
    DWORD w_over = 0;
    BOOL over_ok = WriteFile(h_cap, "x", 1, &w_over, NULL);
    check(out, "cap_8mib_disk_full", total == (8u << 20) && !over_ok && GetLastError() == ERROR_DISK_FULL);
    if (h_cap != INVALID_HANDLE_VALUE) CloseHandle(h_cap);

    BOOL bad_close = CloseHandle((HANDLE)999);
    check(out, "invalid_closehandle", !bad_close && GetLastError() == ERROR_INVALID_HANDLE);

    write_str(out, failures == 0 ? "win_caps0 failures=0\n" : "win_caps0 failures>0\n");
    ExitProcess(failures == 0 ? 0 : 1);
}
