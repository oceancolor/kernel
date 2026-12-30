//! UART1 driver for board-to-board link to the ESP-IDF network core.
//!
//! Default pins: TX = GPIO5 (via GPIO matrix U1TXD_OUT_IDX=9),
//!               RX = GPIO4 (via GPIO matrix U1RXD_IN_IDX=9, input + pull-up).
//! Clock source: XTAL 40 MHz (`sclk_sel=3`), CLKDIV = 347 + 3/16 = 347.1875
//! -> 40 MHz / 347.1875 = 115217 baud (~115200, 0.015% error), matching ROM's
//! proven UART0 configuration. Interrupts disabled (polling only).
//!
//! `tx_byte` uses a bounded spin timeout so an unimplemented model on QEMU
//! can never hang the kernel.

#![allow(dead_code)]

use crate::board::{read, write, GPIO_BASE, IO_MUX_BASE, SYSTEM_BASE, UART1_BASE};

const FIFO: u32 = 0x00;
const INT_RAW: u32 = 0x04;
const INT_ENA: u32 = 0x0C;
const INT_CLR: u32 = 0x10;
const CLKDIV: u32 = 0x14;
const STATUS: u32 = 0x1C;
const CONF0: u32 = 0x20;
const CLK_CONF: u32 = 0x78;

const TXFIFO_CNT_SHIFT: u32 = 16;
const TXFIFO_LIMIT: u32 = 124; // FIFO is 128 bytes deep
const TX_SPIN_LIMIT: u32 = 300_000;

const GPIO_FUNC_IN_SEL_CFG: u32 = 0x154;
const GPIO_FUNC_OUT_SEL_CFG: u32 = 0x554;
const GPIO_ENABLE_W1TS: u32 = 0x20;
const GPIO_ENABLE_W1TC: u32 = 0x28;

const U1_SIGNAL_IDX: u32 = 9; // U1TXD_OUT_IDX == U1RXD_IN_IDX == 9 on ESP32-C3

/// Initialize UART1 at 115200 8N1 routed to `tx_pin` / `rx_pin` via GPIO matrix.
pub fn init(tx_pin: u32, rx_pin: u32) {
    // 1. Enable UART1 peripheral clock and deassert module reset.
    let clk_en = SYSTEM_BASE + 0x10; // SYSTEM_PERIP_CLK_EN0
    write(clk_en, read(clk_en) | (1 << 5)); // reg_uart1_clk_en (bit 5)
    let rst_en = SYSTEM_BASE + 0x18; // SYSTEM_PERIP_RST_EN0
    write(rst_en, read(rst_en) & !(1 << 5));

    // 2. Core reset pulse, then clean XTAL clock configuration.
    write(UART1_BASE + CLK_CONF, (1 << 23)); // rst_core
    write(UART1_BASE + CLK_CONF, (3 << 20) | (1 << 22) | (1 << 24) | (1 << 25)); // sclk_sel=3 (XTAL 40 MHz), sclk_en, tx/rx_sclk_en
    write(UART1_BASE + CLKDIV, 347 | (3 << 20)); // 347.1875 -> ~115200

    // 3. 8N1 (BIT_NUM=3, STOP_BIT_NUM=1) + CLK_EN(25) + MEM_CLK_EN(28), reset FIFOs once.
    write(UART1_BASE + CONF0, (3 << 2) | (1 << 4) | (1 << 25) | (1 << 28) | (1 << 17) | (1 << 18));
    write(UART1_BASE + CONF0, (3 << 2) | (1 << 4) | (1 << 25) | (1 << 28));

    // 4. Disable and clear all UART1 interrupts.
    write(UART1_BASE + INT_ENA, 0);
    write(UART1_BASE + INT_CLR, 0x7fff);

    // 5. TX pin: PIN_FUNC_GPIO (mcu_sel=1), route U1TXD signal (9) out, enable output.
    write(IO_MUX_BASE + 4 * tx_pin, (1 << 12) | (1 << 10));
    write(GPIO_BASE + GPIO_FUNC_OUT_SEL_CFG + 4 * tx_pin, U1_SIGNAL_IDX);
    write(GPIO_BASE + GPIO_ENABLE_W1TS, 1 << tx_pin);

    // 6. RX pin: PIN_FUNC_GPIO (mcu_sel=1), FUN_IE(9) input enable, FUN_PU(8) pull-up;
    //    disable GPIO output on RX pin and feed U1RXD input signal (9) from rx_pin.
    write(IO_MUX_BASE + 4 * rx_pin, (1 << 12) | (1 << 9) | (1 << 8));
    write(GPIO_BASE + GPIO_FUNC_OUT_SEL_CFG + 4 * rx_pin, 128); // SIG_GPIO_OUT_IDX
    write(GPIO_BASE + GPIO_ENABLE_W1TC, 1 << rx_pin);
    write(GPIO_BASE + GPIO_FUNC_IN_SEL_CFG + 4 * U1_SIGNAL_IDX, rx_pin | (1 << 6)); // sel=1 (GPIO matrix), in_sel=rx_pin
}

#[inline(always)]
fn tx_fifo_count() -> u32 {
    (read(UART1_BASE + STATUS) >> TXFIFO_CNT_SHIFT) & 0x3ff
}

pub fn tx_byte(b: u8) -> bool {
    let mut spins = 0u32;
    while tx_fifo_count() >= TXFIFO_LIMIT {
        spins += 1;
        if spins >= TX_SPIN_LIMIT {
            return false; // peripheral stalled or unimplemented (e.g. QEMU)
        }
        core::hint::spin_loop();
    }
    write(UART1_BASE + FIFO, b as u32);
    true
}

pub fn write_bytes(bytes: &[u8]) -> usize {
    let mut sent = 0usize;
    for &b in bytes {
        if tx_byte(b) {
            sent += 1;
        } else {
            break;
        }
    }
    sent
}

pub fn read_byte_if_available() -> Option<u8> {
    let cnt = read(UART1_BASE + STATUS) & 0x3ff;
    if cnt != 0 {
        Some(read(UART1_BASE + FIFO) as u8)
    } else {
        None
    }
}

/// Drain any stale bytes currently in the RX FIFO.
pub fn drain_rx() {
    let mut guard = 0u32;
    while read_byte_if_available().is_some() {
        guard += 1;
        if guard > 256 {
            break;
        }
    }
}

/// Enable/disable UART internal loopback (CONF0 bit14) for on-chip self-test.
pub fn set_loopback(on: bool) {
    let v = read(UART1_BASE + CONF0);
    write(UART1_BASE + CONF0, if on { v | (1 << 14) } else { v & !(1 << 14) });
}
