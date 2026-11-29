/* Daraja Stage L2b cycle deduplication test (`l2b_cycle` -> `libcyc_a.so` <-> `libcyc_b.so`). */
#include <stdio.h>

extern int cyc_a_val(int n);

int main(void) {
    int r = cyc_a_val(5);
    printf("cycle: r=%d l2b_cycle: PASS\n", r);
    return 0;
}
