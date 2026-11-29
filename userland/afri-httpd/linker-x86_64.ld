/* Link userland/afri-httpd at PC user code VA (mmu::USER_BASE = 0x100_0000_0000).
 * Writable statics (.data / .bss) are a link error instead of silently discarded bytes:
 * all runtime state and heap arenas live in kernel-mapped DATA_VA and VMO mappings at MAP_LO. */
ENTRY(_start)

SECTIONS
{
    . = 0x10000000000;

    .text : {
        KEEP(*(.text.entry))
        *(.text .text.*)
    }
    .rodata : { *(.rodata .rodata.*) *(.data.rel.ro .data.rel.ro.*) }
    .got : { *(.got .got.plt) }
    .dynamic : { *(.dynamic) }
    .rela.dyn : { *(.rela.dyn .rela.*) }
    .dynsym : { *(.dynsym) }
    .dynstr : { *(.dynstr) }
    .hash : { *(.hash) }
    .gnu.hash : { *(.gnu.hash) }
    .data : { *(.data .data.*) }
    .bss : { *(.bss .bss.* COMMON) }

    ASSERT(SIZEOF(.data) == 0, "afri-httpd has a writable static (.data): use DATA_VA / VMO")
    ASSERT(SIZEOF(.bss) == 0, "afri-httpd has a writable static (.bss): use DATA_VA / VMO")
    ASSERT(. <= 0x10000100000, "afri-httpd exceeds its 1024 KiB code cap")

    /DISCARD/ : { *(.comment) *(.note*) *(.eh_frame*) *(.ARM.*) }
}
