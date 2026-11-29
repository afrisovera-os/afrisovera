/* win_heap1a (Daraja stage W1a, AFR-0001 7.8): dynamic ProcessHeap & CRT malloc/calloc/realloc/free stress,
 * verifying contiguous growth does not exhaust RANGES_PER=128 and >32 MiB OOM returns NULL + ERROR_NOT_ENOUGH_MEMORY (8)
 * without crashing the bridge. Compiled WITHOUT -nostdlib. */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <windows.h>

int main(void) {
    HANDLE heap = GetProcessHeap();
    if (!heap) {
        printf("BAD_HEAP_HANDLE\n");
        return 1;
    }

    /* 1. Multi-MiB contiguous growth across 40 x 256 KiB = 10 MiB blocks + churn. */
    void *ptrs[40];
    for (int i = 0; i < 40; i++) {
        ptrs[i] = HeapAlloc(heap, HEAP_ZERO_MEMORY, 256 * 1024);
        if (!ptrs[i]) {
            printf("HEAP_STRESS_FAIL i=%d err=%lu\n", i, (unsigned long)GetLastError());
            return 2;
        }
        if (HeapSize(heap, 0, ptrs[i]) != 256 * 1024) {
            printf("HEAP_SIZE_FAIL i=%d\n", i);
            return 3;
        }
        ((volatile unsigned char *)ptrs[i])[0] = (unsigned char)(0xA0 + i);
        ((volatile unsigned char *)ptrs[i])[256 * 1024 - 1] = (unsigned char)(0x50 + i);
    }
    for (int i = 0; i < 40; i += 2) {
        if (!HeapFree(heap, 0, ptrs[i])) {
            printf("HEAP_FREE_FAIL i=%d\n", i);
            return 4;
        }
    }

    /* 2. CRT malloc / calloc / realloc / free churn. */
    for (int i = 0; i < 120; i++) {
        size_t sz = (size_t)(128 + (i % 17) * 512);
        unsigned char *c = (unsigned char *)calloc(1, sz);
        if (!c || c[0] != 0 || c[sz - 1] != 0) {
            printf("CALLOC_FAIL i=%d\n", i);
            return 5;
        }
        memset(c, 0x3C, sz);
        unsigned char *r = (unsigned char *)realloc(c, sz * 2);
        if (!r || r[0] != 0x3C || r[sz - 1] != 0x3C) {
            printf("REALLOC_FAIL i=%d\n", i);
            return 6;
        }
        free(r);
    }
    for (int i = 1; i < 40; i += 2) {
        HeapFree(heap, 0, ptrs[i]);
    }

    /* 3. Confirm VirtualAlloc still has plenty of RANGES_PER=128 entries after heap growth. */
    void *va = VirtualAlloc(NULL, 16 * 4096, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
    if (!va) {
        printf("VALLOC_AFTER_HEAP_FAIL err=%lu\n", (unsigned long)GetLastError());
        return 7;
    }
    DWORD oldp = 0;
    if (!VirtualProtect((char *)va + 4096, 4096, PAGE_READONLY, &oldp) || oldp != PAGE_READWRITE) {
        printf("VPROTECT_SPLIT_FAIL\n");
        return 8;
    }
    VirtualFree(va, 0, MEM_RELEASE);

    /* 4. OOM (> 32 MiB VMO_PROC_PAGES) must return NULL + ERROR_NOT_ENOUGH_MEMORY (8), never crash bridge. */
    SetLastError(0);
    void *oom = HeapAlloc(heap, 0, 36u * 1024u * 1024u);
    DWORD oom_err = GetLastError();
    if (oom != NULL || oom_err != ERROR_NOT_ENOUGH_MEMORY) {
        printf("OOM_FAIL ptr=%p err=%lu\n", oom, (unsigned long)oom_err);
        return 9;
    }
    void *m_oom = malloc(36u * 1024u * 1024u);
    if (m_oom != NULL) {
        printf("MALLOC_OOM_FAIL ptr=%p\n", m_oom);
        return 10;
    }

    /* Bridge and heap remain healthy after OOM. */
    char *ok = (char *)malloc(64);
    if (!ok) {
        printf("POST_OOM_MALLOC_FAIL\n");
        return 11;
    }
    strcpy(ok, "heap-alive");
    printf("win_heap1a: %s PASS\n", ok);
    free(ok);
    return 0;
}
