//! ESP32-C3 peripheral addresses and interrupt source numbers.
//! Verified against the esp32c3 PAC (svd2rust) and Espressif memory map.

#![allow(dead_code)] // peripheral/IRQ map used incrementally by milestone

pub const UART0_BASE: u32 = 0x6000_0000;
pub const UART1_BASE: u32 = 0x6000_1000;
pub const GPIO_BASE: u32 = 0x6000_4000;
pub const IO_MUX_BASE: u32 = 0x6000_9000;
pub const RMT_BASE: u32 = 0x6001_6000;
pub const LEDC_BASE: u32 = 0x6001_9000;
pub const TIMG0_BASE: u32 = 0x6001_F000;
pub const INTR_BASE: u32 = 0x600C_2000;
pub const SYSTEM_BASE: u32 = 0x600C_0000;

pub const INTR_UART0: u32 = 21;
pub const INTR_TG0_T0_LEVEL: u32 = 32;

pub const CPU_INT_TIMER: u32 = 5;
pub const CPU_INT_UART: u32 = 6;

#[inline(always)]
pub fn read(addr: u32) -> u32 {
    unsafe { core::ptr::read_volatile(addr as *const u32) }
}

#[inline(always)]
pub fn write(addr: u32, val: u32) {
    unsafe { core::ptr::write_volatile(addr as *mut u32, val) }
}
