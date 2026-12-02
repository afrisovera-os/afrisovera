/* Mansa kernel image layout for Apple Silicon (`board-m1`) m1n1 & QEMU bring-up.
 * Linked at VA 0x4020_0000 (2 MiB aligned); _start boots PC-relatively and maps
 * VA 0x4020_0000.. to whatever 2 MiB-aligned physical address firmware placed us at.
 * Keeps exact F7 stack guards and symbol parity with linker.ld. */
ENTRY(_start)

RAM_START = 0x40200000;

SECTIONS
{
    . = RAM_START;

    .text : {
        KEEP(*(.text.boot))
        *(.text .text.*)
    }

    .rodata : { *(.rodata .rodata.*) }
    .data   : { *(.data .data.*) }
    .got    : ALIGN(8) { *(.got .got.*) }

    . = ALIGN(64);
    __bss_start = .;
    .bss : {
        *(.bss .bss.*)
        *(COMMON)
    }
    . = ALIGN(16);
    __bss_end = .;

    . = ALIGN(0x200000);
    __stack_area = .;
    __boot_guard_lo = .;
    . += 0x10000;
    __boot_guard_hi = .;
    __stack_bottom = .;
    . += 0x100000;
    __stack_top = .;
    __sec_guard_lo = .;
    . += 0x10000;
    __sec_guard_hi = .;
    . += 0x10000;
    __stack_top_secondary = .;
    . += 0x4000;
    __emerg_top0 = .;
    . += 0x4000;
    __emerg_top1 = .;
    . = ALIGN(0x1000);
    __stack_area_end = .;
    ASSERT(__stack_area_end - __stack_area <= 0x200000, "F7: the stack area must fit one 2 MiB region (one L3 table)")

    . = ALIGN(0x1000);
    __kernel_end = .;
    __image_size = __kernel_end - RAM_START;

    /DISCARD/ : { *(.comment) *(.note.*) *(.eh_frame*) }
}
