// Keep the target's long double ABI on the C side of the Rust boundary.
// Rust passes byte storage with no alignment guarantee and supplies only
// a validated single numeric conversion to snprintf.
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

_Static_assert(sizeof(long double) <= 16, "printf long double storage is too small");

void jsh_printf_strtold(unsigned char *result, const char *text, char **end) {
    long double n = strtold(text, end);
    memcpy(result, &n, sizeof n);
}

void jsh_printf_from_code(unsigned char *result, uint32_t code) {
    long double n = code;
    memcpy(result, &n, sizeof n);
}

int jsh_printf_format_float(char *dst, size_t size, const char *format,
                            const unsigned char *value) {
    long double n;
    memcpy(&n, value, sizeof n);
    return snprintf(dst, size, format, n);
}
