/* Cycle-dedup test `.so` A (`libcyc_a.so` <-> `libcyc_b.so`). */
extern int cyc_b_val(int n);

int cyc_a_val(int n) {
    if (n <= 0) {
        return 100;
    }
    return cyc_b_val(n - 1) + 1;
}
