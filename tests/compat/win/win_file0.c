/* win_file0 (Daraja stage W0, AFR-0001 7.8): Windows-parity file I/O, synchronous ReadFile EOF, and LastErrorValue.
 * Uses relative paths (`data\greeting.txt`, `tmp\w0.txt`) valid in both Windows `$run` and AfriSovera `/tmp`. */
#include <windows.h>

static void write_str(HANDLE h, const char *s) {
    DWORD n = 0;
    DWORD len = 0;
    while (s[len] != '\0') len++;
    WriteFile(h, s, len, &n, NULL);
}

static void write_u32(HANDLE h, DWORD v) {
    char buf[16];
    int i = 0;
    if (v == 0) {
        write_str(h, "0");
        return;
    }
    while (v > 0) {
        buf[i++] = (char)('0' + (v % 10));
        v /= 10;
    }
    while (i > 0) {
        DWORD w = 0;
        WriteFile(h, &buf[--i], 1, &w, NULL);
    }
}

void mainCRTStartup(void) {
    HANDLE out = GetStdHandle(STD_OUTPUT_HANDLE);
    char buf[128];
    DWORD n = 0;

    /* 1. Read bundle file and verify synchronous ReadFile EOF returns TRUE (1) with 0 bytes read. */
    HANDLE h_in = CreateFileW(L"data\\greeting.txt", GENERIC_READ, FILE_SHARE_READ, NULL, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, NULL);
    if (h_in == INVALID_HANDLE_VALUE) {
        write_str(out, "open greeting failed\n");
        ExitProcess(1);
    }
    BOOL ok1 = ReadFile(h_in, buf, sizeof(buf) - 1, &n, NULL);
    if (!ok1 || n == 0) {
        write_str(out, "read greeting failed\n");
        ExitProcess(2);
    }
    WriteFile(out, buf, n, &n, NULL);
    DWORD eof_n = 99;
    BOOL ok_eof = ReadFile(h_in, buf, sizeof(buf) - 1, &eof_n, NULL);
    if (ok_eof && eof_n == 0) {
        write_str(out, "eof: TRUE 0\n");
    } else {
        write_str(out, "eof: BAD\n");
        ExitProcess(3);
    }
    CloseHandle(h_in);

    /* 2. CREATE_ALWAYS on new file sets LastError = 0; OPEN_ALWAYS on existing file sets ERROR_ALREADY_EXISTS (183). */
    GetStdHandle(0); /* seed LastError != 0 using only the 8 W0 calls */
    HANDLE h_w = CreateFileW(L"tmp\\w0.txt", GENERIC_READ | GENERIC_WRITE, 0, NULL, CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, NULL);
    if (h_w == INVALID_HANDLE_VALUE) {
        write_str(out, "create tmp\\w0.txt failed\n");
        ExitProcess(4);
    }
    DWORD err_new = GetLastError();
    write_str(out, "create_always_new: err=");
    write_u32(out, err_new);
    write_str(out, "\n");
    write_str(h_w, "Daraja W0 file\n");
    CloseHandle(h_w);

    HANDLE h_r = CreateFileW(L"tmp\\w0.txt", GENERIC_READ, FILE_SHARE_READ, NULL, OPEN_ALWAYS, FILE_ATTRIBUTE_NORMAL, NULL);
    if (h_r == INVALID_HANDLE_VALUE) {
        write_str(out, "reopen tmp\\w0.txt failed\n");
        ExitProcess(5);
    }
    DWORD err_ex = GetLastError();
    write_str(out, "open_always_existing: err=");
    write_u32(out, err_ex);
    write_str(out, "\n");
    BOOL ok_r = ReadFile(h_r, buf, sizeof(buf) - 1, &n, NULL);
    if (ok_r && n > 0) {
        WriteFile(out, buf, n, &n, NULL);
    }
    CloseHandle(h_r);

    /* 3. LastError preserved across succeeding Win32 calls. */
    HANDLE bad_std = GetStdHandle(0);
    DWORD e_bad = GetLastError();
    HANDLE good_std = GetStdHandle(STD_OUTPUT_HANDLE);
    DWORD e_after = GetLastError();
    if (bad_std == INVALID_HANDLE_VALUE && good_std != INVALID_HANDLE_VALUE && e_bad == e_after) {
        write_str(out, "lasterror_preserved: err=");
        write_u32(out, e_after);
        write_str(out, "\n");
    } else {
        write_str(out, "lasterror_preserved: FAIL\n");
        ExitProcess(6);
    }

    ExitProcess(0);
}
