/* Leaf helper shared library for Daraja Stage L2b (`libdep_b.so`). */
static int b_state = 11;

int dep_b_mul(int x) {
    b_state += 1;
    return x * 7 + b_state;
}

const char *dep_b_tag(void) {
    return "dep_b_v1";
}
