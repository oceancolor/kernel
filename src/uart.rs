//! Minimal polling UART0 driver (115200 8N1, 80 MHz APB-derived source).

use crate::board::{read, write, UART0_BASE};

const FIFO: u32 = 0x00;
const STATUS: u32 = 0x1C;
const CONF0: u32 = 0x20;
const CLKDIV: u32 = 0x14;
const CLK_CONF: u32 = 0x78;
const TXFIFO_CNT_SHIFT: u32 = 16;

pub fn init() {
    // SCLK_DIV_NUM=1, SCLK_SEL=1 (80 MHz), SCLK_EN, TX_SCLK_EN, RX_SCLK_EN
    write(UART0_BASE + CLK_CONF, (1 << 12) | (1 << 20) | (1 << 22) | (1 << 24) | (1 << 25));
    // 80_000_000 / (16 * 115200) = 43 + 6/16
    write(UART0_BASE + CLKDIV, 43 | (6 << 20));
    // 8N1 (BIT_NUM=3, STOP_BIT_NUM=1), CLK_EN(25), MEM_CLK_EN(28)
    write(UART0_BASE + CONF0, (3 << 2) | (1 << 4) | (1 << 25) | (1 << 28));
}

fn tx_fifo_count() -> u32 {
    (read(UART0_BASE + STATUS) >> TXFIFO_CNT_SHIFT) & 0x3ff
}

pub fn write_byte(b: u8) {
    while tx_fifo_count() != 0 {
        core::hint::spin_loop();
    }
    write(UART0_BASE + FIFO, b as u32);
    for _ in 0..50 {
        core::hint::spin_loop();
    }
}

pub fn write_str(s: &str) {
    for b in s.bytes() {
        if b == b'\n' {
            write_byte(b'\r');
        }
        write_byte(b);
    }
}

/// Run a short device operation with machine interrupts masked.
pub fn critical<F: FnOnce()>(f: F) {
    let mstatus: u32;
    unsafe { core::arch::asm!("csrr {}, mstatus", out(reg) mstatus) };
    unsafe { core::arch::asm!("csrci mstatus, 0x8") };
    f();
    unsafe { core::arch::asm!("csrw mstatus, {}", in(reg) mstatus) };
}

pub fn write_u32(mut n: u32) {
    let mut buf = [0u8; 10];
    let mut i = buf.len();
    if n == 0 {
        write_byte(b'0');
        return;
    }
    while n > 0 {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
    }
    for &b in &buf[i..] {
        write_byte(b);
    }
}
