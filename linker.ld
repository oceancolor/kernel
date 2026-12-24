ENTRY(_start)

MEMORY
{
    IRAM (rwx) : ORIGIN = 0x3FC80000, LENGTH = 0x50000
}

SECTIONS
{
    . = ORIGIN(IRAM);

    /* ESP32-C3 mtvec.BASE must be 256-byte aligned; MODE=1 (vectored) is hardwired. */
    .vectors ALIGN(256) : {
        KEEP(*(.vectors))
        KEEP(*(.vectors.*))
    } > IRAM

    .text : {
        *(.text.start)
        *(.text .text.*)
    } > IRAM

    .rodata ALIGN(4) : {
        *(.rodata .rodata.*)
        *(.srodata .srodata.*)
    } > IRAM

    .data ALIGN(4) : {
        _data_start = .;
        *(.data .data.*)
        *(.sdata .sdata.*)
        _data_end = .;
    } > IRAM

    .bss ALIGN(4) : {
        _bss_start = .;
        *(.bss .bss.*)
        *(.sbss .sbss.*)
        *(COMMON)
        _bss_end = .;
    } > IRAM

    . = ALIGN(16);
    _heap_start = .;
    . = ORIGIN(IRAM) + LENGTH(IRAM) - 0x2000;
    _stack_top = .;

    /DISCARD/ : {
        *(.eh_frame)
        *(.riscv.attributes)
        *(.comment)
    }
}
