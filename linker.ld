ENTRY(_start)

/* ESP32-C3 aliases the same 400 KB SRAM on two buses, offset by 0x700000:
 *   D-bus: 0x3FC80000..0x3FCDFFFF (data / stack)
 *   I-bus: 0x40380000..0x403DFFFF (instruction fetch)
 * Code and data MUST occupy different physical offsets, otherwise clearing
 * .bss on D-bus overwrites the code on I-bus. Follow IDF's bootloader layout:
 *   DRAM at physical 0x00000, IRAM at physical 0x40000 (below ROM buffers).
 */
MEMORY
{
    DRAM (rwx) : ORIGIN = 0x3FC80000, LENGTH = 0x40000
    IRAM (rx)  : ORIGIN = 0x403C0000, LENGTH = 0x8000
}

SECTIONS
{
    . = ORIGIN(DRAM);

    .rodata ALIGN(4) : {
        *(.rodata .rodata.*)
        *(.srodata .srodata.*)
    } > DRAM
    .data ALIGN(4) : {
        _data_start = .;
        *(.data .data.*)
        *(.sdata .sdata.*)
        _data_end = .;
    } > DRAM
    .bss ALIGN(4) : {
        _bss_start = .;
        *(.bss .bss.*)
        *(.sbss .sbss.*)
        *(COMMON)
        _bss_end = .;
    } > DRAM

    . = ALIGN(16);
    _heap_start = .;
    . = ORIGIN(DRAM) + LENGTH(DRAM) - 0x2000;
    _stack_top = .;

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

    /DISCARD/ : {
        *(.eh_frame)
        *(.riscv.attributes)
        *(.comment)
    }
}
