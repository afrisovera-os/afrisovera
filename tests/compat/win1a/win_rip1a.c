/* win_rip1a (Daraja stage W1a, AFR-0001 7.8): hostile direct syscall attempt outside STUB_DLL_RANGE common_ret_va.
 * Compiled WITHOUT -nostdlib. Must be killed cleanly with exit 127. */
#include <windows.h>

int main(void) {
    __asm__ volatile (
        "movl $0x2007, %%eax\n\t"
        "xorl %%edi, %%edi\n\t"
        "syscall\n\t"
        :
        :
        : "rax", "rcx", "rdi", "r11"
    );
    return 0;
}
