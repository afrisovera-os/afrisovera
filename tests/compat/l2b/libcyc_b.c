/* Cycle-dedup test `.so` B (`libcyc_b.so` <-> `libcyc_a.so`). */
extern int cyc_a_val(int n);

int cyc_b_val(int n) {
    if (n <= 0) {
        return 200;
    }
    return cyc_a_val(n - 1) + 2;
}
