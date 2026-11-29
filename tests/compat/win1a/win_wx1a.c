/* win_wx1a (Daraja stage W1a, AFR-0001 7.8 Condition 2.5): VirtualAlloc/VirtualProtect/VirtualFree + strict W^X.
 * Verifies MEM_RESERVE -> MEM_COMMIT -> VirtualProtect(PAGE_READONLY) -> MEM_DECOMMIT -> MEM_RELEASE,
 * AND verifies all PAGE_EXECUTE* protections (0x10, 0x20, 0x40, 0x80) and RW re-addition return NULL/0 with
 * GetLastError() == ERROR_ACCESS_DENIED (5). Compiled WITHOUT -nostdlib. */
#include <stdio.h>
#include <windows.h>

int main(void) {
    /* 1. Reserve 64 KiB (0 physical frames), commit 2 pages, write, query, seal 1 page RO, decommit, release. */
    char *base = (char *)VirtualAlloc(NULL, 65536, MEM_RESERVE, PAGE_READWRITE);
    if (!base) {
        printf("RESERVE_FAIL err=%lu\n", (unsigned long)GetLastError());
        return 1;
    }
    char *c = (char *)VirtualAlloc(base + 4096, 8192, MEM_COMMIT, PAGE_READWRITE);
    if (c != base + 4096) {
        printf("COMMIT_FAIL c=%p err=%lu\n", c, (unsigned long)GetLastError());
        return 2;
    }
    c[0] = 'W';
    c[4096] = '1';

    MEMORY_BASIC_INFORMATION mbi;
    if (VirtualQuery(c, &mbi, sizeof(mbi)) != sizeof(mbi) || mbi.State != MEM_COMMIT || mbi.Protect != PAGE_READWRITE) {
        printf("VQUERY_FAIL state=%lu prot=%lu\n", (unsigned long)mbi.State, (unsigned long)mbi.Protect);
        return 3;
    }

    DWORD oldp = 0;
    if (!VirtualProtect(c, 4096, PAGE_READONLY, &oldp) || oldp != PAGE_READWRITE) {
        printf("PROTECT_RO_FAIL old=%lu err=%lu\n", (unsigned long)oldp, (unsigned long)GetLastError());
        return 4;
    }

    /* 2. Negative W^X checks: ALL PAGE_EXECUTE* protections MUST return NULL/0 with ERROR_ACCESS_DENIED (5). */
    const DWORD exec_prots[4] = {
        PAGE_EXECUTE,
        PAGE_EXECUTE_READ,
        PAGE_EXECUTE_READWRITE,
        PAGE_EXECUTE_WRITECOPY,
    };
    for (int i = 0; i < 4; i++) {
        SetLastError(0);
        void *bad = VirtualAlloc(NULL, 4096, MEM_RESERVE | MEM_COMMIT, exec_prots[i]);
        DWORD err = GetLastError();
        if (bad != NULL || err != ERROR_ACCESS_DENIED) {
            printf("WX_VALLOC_FAIL prot=0x%lx ptr=%p err=%lu\n", (unsigned long)exec_prots[i], bad, (unsigned long)err);
            return 5;
        }
    }

    SetLastError(0);
    if (VirtualProtect(c + 4096, 4096, PAGE_EXECUTE_READ, &oldp) || GetLastError() != ERROR_ACCESS_DENIED) {
        printf("WX_VPROTECT_RX_FAIL err=%lu\n", (unsigned long)GetLastError());
        return 6;
    }
    SetLastError(0);
    if (VirtualProtect(c, 4096, PAGE_READWRITE, &oldp) || GetLastError() != ERROR_ACCESS_DENIED) {
        printf("WX_READD_RW_FAIL err=%lu\n", (unsigned long)GetLastError());
        return 7;
    }

    if (!VirtualFree(c, 4096, MEM_DECOMMIT) || !VirtualFree(base, 0, MEM_RELEASE)) {
        printf("VFREE_FAIL err=%lu\n", (unsigned long)GetLastError());
        return 8;
    }

    printf("win_wx1a: PASS\n");
    return 0;
}
