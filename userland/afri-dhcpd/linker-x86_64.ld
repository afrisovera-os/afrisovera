/* Link userland/afri-dhcpd at PC user code VA (mmu::USER_BASE = 0x100_0000_0000). */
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

    /DISCARD/ : {
        *(.data) *(.data.[!r]*) *(.bss*) *(.comment) *(.note*) *(.eh_frame*) *(.ARM.*)
    }
}
