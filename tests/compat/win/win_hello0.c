/* win_hello0 (Daraja stage W0, AFR-0001 7.8): Windows-parity console program.
 * Built reproducibly with x86_64-w64-mingw32-gcc -O2 -nostdlib -s -Wl,--no-insert-timestamp,--dynamicbase,--nxcompat,-e,mainCRTStartup -lkernel32.
 * Runs identically on real Windows (compat-ref.yml) and on AfriSovera (pc-win0). */
#include <windows.h>

static void write_str(HANDLE h, const char *s) {
    DWORD n = 0;
    DWORD len = 0;
    while (s[len] != '\0') len++;
    WriteFile(h, s, len, &n, NULL);
}

void mainCRTStartup(void) {
    HANDLE out = GetStdHandle(STD_OUTPUT_HANDLE);
    HANDLE err = GetStdHandle(STD_ERROR_HANDLE);
    LPCWSTR cmd = GetCommandLineW();

    write_str(out, "hello from a Windows program\n");
    if (cmd != NULL && cmd[0] != 0) {
        write_str(out, "GetCommandLineW: non-empty\n");
    } else {
        write_str(out, "GetCommandLineW: empty\n");
    }
    write_str(err, "this line is on stderr\n");
    ExitProcess(7);
}
