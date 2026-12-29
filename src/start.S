// ESP32-C3 (RV32IMC) minimal kernel startup and trap vectors.
// mtvec.MODE is hardwired to 1 (vectored); BASE must be 256-byte aligned.
// Context frames live on each task's own stack, so every task gets a full
// register context (x1..x31 + mepc); no shared trap frame is used.

.section .vectors, "ax"
.global _vector_table
_vector_table:
    j trap_exception            // cause 0: exceptions jump to BASE
    .rept 31                    // causes 1..31: external CPU interrupts
    j trap_interrupt
    .endr

.section .text.start, "ax"
.global _start
_start:
    // Disable ROM-enabled watchdogs: RTC WDT + TIMG0/1 MWDT. Both WDT_EN and
    // FLASHBOOT_MOD_EN must be cleared, otherwise flash-boot protection keeps
    // resetting the chip ~1s after boot.
    li t1, 0x50d83aa1           // common WDT write-protect key
    li t0, 0x60008000           // RTC_CNTL_BASE
    sw t1, 0xa8(t0)             // RTC_CNTL_WDTWPROTECT unlock
    lw t2, 0x90(t0)             // RTC_CNTL_WDTCONFIG0
    li t3, 0x7fffefff           // clear WDT_EN(31) + FLASHBOOT_MOD_EN(12)
    and t2, t2, t3
    sw t2, 0x90(t0)
    sw zero, 0xa8(t0)           // lock
    // Disable RTC super watchdog (SWD): unlock with 0x8F1D312A, set
    // SWD_DISABLE(30), clear SWD_AUTO_FEED_EN(31).
    li t2, 0x8f1d312a
    sw t2, 0xb0(t0)             // RTC_CNTL_SWD_WPROTECT unlock
    lw t2, 0xac(t0)             // RTC_CNTL_SWD_CONF
    li t3, 0x40000000
    or t2, t2, t3
    li t3, 0x7fffffff
    and t2, t2, t3
    sw t2, 0xac(t0)
    sw zero, 0xb0(t0)           // lock
    li t4, 0x6001f000           // TIMG0_BASE
1:
    sw t1, 0x64(t4)             // TIMG_WDTWPROTECT unlock
    lw t2, 0x48(t4)             // TIMG_WDTCONFIG0
    li t3, 0x7fffbfff           // clear WDT_EN(31) + FLASHBOOT_MOD_EN(14)
    and t2, t2, t3
    sw t2, 0x48(t4)
    sw zero, 0x64(t4)           // lock
    li t5, 0x1000
    add t4, t4, t5              // TIMG1_BASE
    li t6, 0x60021000
    bltu t4, t6, 1b
    la sp, _stack_top
    la a0, _bss_start
    la a1, _bss_end
1:
    bgeu a0, a1, 2f
    sw zero, 0(a0)
    addi a0, a0, 4
    j 1b
2:
    li t0, 0x1880               // MPP=3 (M-mode), MPIE=1, MIE=0
    csrw mstatus, t0
    la t0, _vector_table
    ori t0, t0, 1               // MODE=1 vectored
    csrw mtvec, t0
    call kernel_main
3:
    wfi
    j 3b

.section .text, "ax"
.global start_first_task
.global trap_interrupt
.global trap_exception

// Save the full interrupted context onto the interrupted task's own stack.
// Frame layout: x1..x31 at word offsets 1..31, mepc at word 32 (128 bytes).
.macro SAVE_CONTEXT_ON_TASK_STACK
    addi sp, sp, -136           // 34 words, 16-byte aligned
    sw x1, 4(sp)
    sw x5, 20(sp)               // save original t0 before using it
    addi t0, sp, 136            // original sp before pushing the frame
    sw t0, 8(sp)
    sw x3, 12(sp)
    sw x4, 16(sp)
    sw x6, 24(sp)
    sw x7, 28(sp)
    sw x8, 32(sp)
    sw x9, 36(sp)
    sw x10, 40(sp)
    sw x11, 44(sp)
    sw x12, 48(sp)
    sw x13, 52(sp)
    sw x14, 56(sp)
    sw x15, 60(sp)
    sw x16, 64(sp)
    sw x17, 68(sp)
    sw x18, 72(sp)
    sw x19, 76(sp)
    sw x20, 80(sp)
    sw x21, 84(sp)
    sw x22, 88(sp)
    sw x23, 92(sp)
    sw x24, 96(sp)
    sw x25, 100(sp)
    sw x26, 104(sp)
    sw x27, 108(sp)
    sw x28, 112(sp)
    sw x29, 116(sp)
    sw x30, 120(sp)
    sw x31, 124(sp)
    csrr t0, mepc
    sw t0, 128(sp)
.endm

.macro RESTORE_CONTEXT_FROM_TASK_STACK
    lw t0, 128(sp)
    csrw mepc, t0
    lw x1, 4(sp)
    lw x3, 12(sp)
    lw x4, 16(sp)
    lw x5, 20(sp)
    lw x6, 24(sp)
    lw x7, 28(sp)
    lw x8, 32(sp)
    lw x9, 36(sp)
    lw x10, 40(sp)
    lw x11, 44(sp)
    lw x12, 48(sp)
    lw x13, 52(sp)
    lw x14, 56(sp)
    lw x15, 60(sp)
    lw x16, 64(sp)
    lw x17, 68(sp)
    lw x18, 72(sp)
    lw x19, 76(sp)
    lw x20, 80(sp)
    lw x21, 84(sp)
    lw x22, 88(sp)
    lw x23, 92(sp)
    lw x24, 96(sp)
    lw x25, 100(sp)
    lw x26, 104(sp)
    lw x27, 108(sp)
    lw x28, 112(sp)
    lw x29, 116(sp)
    lw x30, 120(sp)
    lw x31, 124(sp)
    lw sp, 8(sp)                // restore original sp last
.endm

trap_interrupt:
    SAVE_CONTEXT_ON_TASK_STACK
    mv a0, sp                   // a0 = interrupted task's saved context
    la sp, _stack_top           // handler runs on kernel stack
    call trap_handler           // returns next task's saved context in a0
    mv sp, a0
    RESTORE_CONTEXT_FROM_TASK_STACK
    mret

trap_exception:
    SAVE_CONTEXT_ON_TASK_STACK
    mv a0, sp
    la sp, _stack_top
    call exception_handler
1:
    wfi
    j 1b

// a0 = initial context frame pointer created by sched::init_frame
start_first_task:
    mv sp, a0
    RESTORE_CONTEXT_FROM_TASK_STACK
    li t0, 0x1888               // MPP=3 (M-mode), MPIE=1, MIE=1
    csrw mstatus, t0
    mret
