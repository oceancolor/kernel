//! ESP32-C3 LEDC low-speed PWM driver (10-bit duty resolution, APB 80 MHz).
//!
//! Channel n uses timer n (0..3), so each channel has an independent frequency.
//! GPIO routing is done by `gpio::configure_pwm`.

use crate::board::{read, write, LEDC_BASE, SYSTEM_BASE};


const CH_STRIDE: u32 = 20;
const CH_CONF0: u32 = 0x00;
const CH_HPOINT: u32 = 0x04;
const CH_DUTY: u32 = 0x08;
const CH_CONF1: u32 = 0x0C;

const TIMER_BASE: u32 = 0xA0;
const TIMER_STRIDE: u32 = 8;

const DUTY_RES: u32 = 10; // 0..1023
const MAX_DUTY: u32 = (1 << DUTY_RES) - 1;

/// GPIO pin bound to each LEDC channel on the LuatOS CORE-ESP32-C3.
/// Channel 0 drives the controllable onboard LED D0 (GPIO13); D4 is a power LED.
pub const PWM_PINS: [u8; 4] = [13, 12, 3, 4];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    BadChannel,
    BadFrequency,
}

/// Fixed-point clock divider: (80_000_000 / (freq * 1024)) * 256.
fn clk_div(freq_hz: u32) -> Option<u32> {
    if freq_hz < 75 || freq_hz > 75_000 {
        return None;
    }
    Some(19_531_250 / freq_hz)
}

pub fn configure(channel: u8, freq_hz: u32, duty_pct: u8) -> Result<(), Error> {
    if channel >= 4 {
        return Err(Error::BadChannel);
    }
    let div = clk_div(freq_hz).ok_or(Error::BadFrequency)?;
    crate::gpio::configure_pwm(PWM_PINS[channel as usize], channel)
        .map_err(|_| Error::BadChannel)?;
    // SYSTEM_PERIP_CLK_EN0 bit11 gates the entire LEDC peripheral (reset=0);
    // without it all LEDC register writes are ignored on real silicon.
    write(SYSTEM_BASE + 0x10, read(SYSTEM_BASE + 0x10) | (1 << 11));
    write(SYSTEM_BASE + 0x18, read(SYSTEM_BASE + 0x18) & !(1 << 11));
    // LEDC_CONF: apb_clk_sel=1 selects 80 MHz APB (IDF ledc_ll_set_slow_clk_sel),
    // clk_en(31)=1 enables the register/clock gate.
    write(LEDC_BASE + 0xD0, (1 << 31) | 1);
    let timer = LEDC_BASE + TIMER_BASE + channel as u32 * TIMER_STRIDE;
    let ch = LEDC_BASE + channel as u32 * CH_STRIDE;

    write(timer, DUTY_RES | (div << 4) | (1 << 23)); // duty_res, clk_div, rst
    write(timer, DUTY_RES | (div << 4) | (1 << 25)); // para_up
    write(ch + CH_HPOINT, 0);
    write(
        ch + CH_CONF0,
        (channel as u32) | (1 << 2) | (1 << 4), // timer_sel, sig_out_en, para_up
    );
    set_duty(channel, duty_pct)
}

pub fn set_duty(channel: u8, duty_pct: u8) -> Result<(), Error> {
    if channel >= 4 || duty_pct > 100 {
        return Err(Error::BadChannel);
    }
    let ch = LEDC_BASE + channel as u32 * CH_STRIDE;
    let ticks = (duty_pct as u32 * (MAX_DUTY + 1) / 100).min(MAX_DUTY);
    // CH_DUTY has 4 fractional bits (IDF: ledc_ll_set_duty_int_part shifts << 4).
    write(ch + CH_DUTY, ticks << 4);
    // IDF _ledc_update_duty order: sig_out_en -> duty_start -> low_speed_update.
    write(ch + CH_CONF0, read(ch + CH_CONF0) | (1 << 2));
    write(
        ch + CH_CONF1,
        (1 << 31) | (1 << 30) | (1 << 10) | (1 << 20), // duty_start, duty_inc, duty_cycle=1, duty_num=1
    );
    write(ch + CH_CONF0, read(ch + CH_CONF0) | (1 << 4));
    Ok(())
}
