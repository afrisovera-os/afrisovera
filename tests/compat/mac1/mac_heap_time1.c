/* mac_heap_time1 (Daraja stage M1, AFR-0001 7.11): tests malloc/calloc/realloc/free, mach_timebase_info,
 * mach_absolute_time, clock_gettime, and arc4random_buf. */
#include <mach/mach_time.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

int main(void) {
    uint8_t *z = (uint8_t *)calloc(1, 256);
    if (!z) {
        printf("BAD_CALLOC\n");
        return 1;
    }
    for (int i = 0; i < 256; i++) {
        if (z[i] != 0) {
            printf("BAD_ZERO i=%d\n", i);
            free(z);
            return 2;
        }
        z[i] = (uint8_t)(i ^ 0x5a);
    }
    uint8_t *r = (uint8_t *)realloc(z, 2048);
    if (!r) {
        printf("BAD_REALLOC\n");
        free(z);
        return 3;
    }
    for (int i = 0; i < 256; i++) {
        if (r[i] != (uint8_t)(i ^ 0x5a)) {
            printf("BAD_REALLOC_DATA i=%d\n", i);
            free(r);
            return 4;
        }
    }
    free(r);

    mach_timebase_info_data_t tb = {0, 0};
    mach_timebase_info(&tb);
    uint64_t t0 = mach_absolute_time();
    uint64_t t1 = mach_absolute_time();

    struct timespec ts0 = {0, 0}, ts1 = {0, 0};
    if (clock_gettime(CLOCK_MONOTONIC, &ts0) != 0 || clock_gettime(CLOCK_REALTIME, &ts1) != 0) {
        printf("BAD_CLOCK\n");
        return 5;
    }

    uint8_t rnd[32] = {0};
    arc4random_buf(rnd, sizeof(rnd));
    int any = 0;
    for (int i = 0; i < 32; i++) {
        any |= rnd[i];
    }

    int ok = (tb.denom != 0 && t1 >= t0 && ts1.tv_sec >= 1700000000 && any != 0);
    printf("heap_time1: denom_ok=%d mono_ok=%d real_ok=%d rand_ok=%d\n",
           tb.denom != 0, t1 >= t0, ts1.tv_sec >= 1700000000, any != 0);
    return ok ? 0 : 6;
}
