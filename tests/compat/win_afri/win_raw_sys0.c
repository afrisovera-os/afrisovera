/* win_raw_sys0 (Daraja stage W0, AFR-0001 7.8): negative security test.
 * Executes a raw `syscall` instruction directly from `.text` outside STUB_DLL_RANGE.
 * daraja-win must refuse it immediately with `[daraja-win] raw syscall refused outside stub DLLs` and exit 127. */
#include <windows.h>

void mainCRTStartup(void) {
    __asm__ volatile (
        "movl $0x2007, %%eax\n\t"
        "xorl %%edi, %%edi\n\t"
        "syscall\n\t"
        :
        :
        : "rax", "rcx", "rdi", "r11"
    );
    ExitProcess(0);
}
