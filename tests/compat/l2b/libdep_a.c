/* Transitive helper shared library for Daraja Stage L2b (`libdep_a.so` -> `libdep_b.so`). */
extern int dep_b_mul(int x);
extern const char *dep_b_tag(void);

static int a_bias = 5;

int dep_a_compute(int x) {
    return dep_b_mul(x) + a_bias;
}

const char *dep_a_tag(void) {
    return dep_b_tag();
}
