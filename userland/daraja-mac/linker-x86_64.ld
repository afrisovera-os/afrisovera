/* daraja-mac on the PC (x86-64): linked at PC user code address 0x100_0000_0000;
 * read-only code and rodata only so flat binary extraction needs no .bss/.data init. */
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
