//! TIMG0 T0 periodic interrupt (10 ms) routed through the interrupt matrix.

use crate::board::{read, write, INTR_BASE, INTR_TG0_T0_LEVEL, TIMG0_BASE, CPU_INT_TIMER};

const T0CONFIG: u32 = 0x00;
const T0ALARMLO: u32 = 0x10;
const T0ALARMHI: u32 = 0x14;
const T0LOADLO: u32 = 0x18;
const T0LOADHI: u32 = 0x1C;
const T0LOAD: u32 = 0x20;
const INT_ENA: u32 = 0x70;
const INT_CLR: u32 = 0x7C;

const CPU_INT_ENABLE: u32 = 0x104;
const CPU_INT_CLEAR: u32 = 0x10C;

/// TIMG0 T0 alarm interval: ~10-25 ms on real silicon with divider=80.
const TICK_INTERVAL: u32 = 10_000;
// divider=80, ALARM_EN(10), AUTORELOAD(29), INCREASE(30): count 0 -> alarm
const BASE_CFG: u32 = (80 << 13) | (1 << 10) | (1 << 29) | (1 << 30);

pub fn init() {
    let base_cfg = BASE_CFG;
    write(TIMG0_BASE + T0CONFIG, base_cfg);
    write(TIMG0_BASE + T0ALARMLO, TICK_INTERVAL);
    write(TIMG0_BASE + T0ALARMHI, 0);
    write(TIMG0_BASE + T0LOADLO, 0);
    write(TIMG0_BASE + T0LOADHI, 0);
    write(TIMG0_BASE + T0LOAD, 1);
    write(TIMG0_BASE + INT_CLR, 1);
    write(TIMG0_BASE + INT_ENA, 1);
    write(TIMG0_BASE + T0CONFIG, base_cfg | (1 << 31)); // EN

    // Map TG0_T0_LEVEL (source 32) -> CPU interrupt 5
    write(INTR_BASE + 4 * INTR_TG0_T0_LEVEL, CPU_INT_TIMER);
    let _ = read(INTR_BASE + CPU_INT_ENABLE);
    write(INTR_BASE + CPU_INT_ENABLE, 1 << CPU_INT_TIMER);
}

pub fn timer_pending() -> bool {
    (read(TIMG0_BASE + 0x78) & 1) != 0
}

pub fn ack(cpu_int: u32) {
    // Clear peripheral source first, then re-arm ALARM_EN (auto-cleared on
    // alarm), finally deassert the level interrupt at the CPU matrix.
    write(TIMG0_BASE + INT_CLR, 1);
    // AUTORELOAD already reloaded the counter from T0LOADLO on alarm; only
    // re-arm ALARM_EN (cleared automatically by hardware on alarm).
    write(TIMG0_BASE + T0CONFIG, BASE_CFG | (1 << 31));
    write(INTR_BASE + CPU_INT_CLEAR, 1 << cpu_int);
}
