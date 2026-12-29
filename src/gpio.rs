//! Real ESP32-C3 GPIO driver via IO_MUX + GPIO matrix.
//!
//! Only pins usable on the LuatOS CORE-ESP32-C3 are permitted:
//! 0..=8, 10, 12, 13. Blocked: BOOT(9), VDD_SPI(11, needs efuse unlock),
//! flash(14..17), USB-JTAG(18..19), UART0(20..21).
//! Onboard LED D0=GPIO13 (active high) is software-controllable; D4 is a
//! hardwired power LED. GPIO12/13 are safe because the board runs SPI flash
//! in DIO mode (they are not wired to flash).

#[cfg(not(test))]
use crate::board::{read, write, GPIO_BASE, IO_MUX_BASE};

#[cfg(not(test))]
const OUT_W1TS: u32 = 0x08;
const OUT_W1TC: u32 = 0x0C;
#[cfg(not(test))]
const ENABLE: u32 = 0x20;
#[cfg(not(test))]
const ENABLE_W1TS: u32 = 0x24;
#[cfg(not(test))]
const ENABLE_W1TC: u32 = 0x28;
#[cfg(not(test))]
const IN: u32 = 0x3C;
#[cfg(not(test))]
const FUNC_OUT_SEL_CFG: u32 = 0x554;

#[cfg(not(test))]
const GPIO_OUT_SIGNAL: u32 = 128; // ESP32-C3 SIG_GPIO_OUT_IDX = 128 (8-bit func_sel!)
#[cfg(not(test))]
const LEDC_SIG_OUT0: u32 = 45;    // LEDC_LS_SIG_OUT0..5 = 45..50
#[cfg(not(test))]
const RMT_SIG_OUT0: u32 = 51;     // RMT_SIG_OUT0..1 = 51..52

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    PinReserved,
}

/// Pins safe to expose to agents on this board.
pub fn is_allowed(pin: u8) -> bool {
    matches!(pin, 0..=8 | 10 | 12 | 13)
}

#[cfg(not(test))]
fn iomux(pin: u8) -> u32 {
    IO_MUX_BASE + 0x04 + 4 * pin as u32
}

#[cfg(not(test))]
fn out_sel(pin: u8) -> u32 {
    GPIO_BASE + FUNC_OUT_SEL_CFG + 4 * pin as u32
}

#[cfg(not(test))]
pub fn configure_output(pin: u8) -> Result<(), Error> {
    if !is_allowed(pin) {
        return Err(Error::PinReserved);
    }
    let mask = 1u32 << pin;
    // mcu_sel=0 (GPIO), fun_ie=1, fun_drv=1 (~10 mA)
    write(iomux(pin), (1 << 12) | (1 << 9) | (1 << 10)); // mcu_sel=1 (PIN_FUNC_GPIO), fun_ie, fun_drv=1
    write(out_sel(pin), GPIO_OUT_SIGNAL); // oen_sel=0 (IDF gpio_matrix_out)
    write(GPIO_BASE + ENABLE_W1TS, mask);
    Ok(())
}

#[cfg(not(test))]
pub fn configure_input(pin: u8, pullup: bool) -> Result<(), Error> {
    if !is_allowed(pin) {
        return Err(Error::PinReserved);
    }
    let mask = 1u32 << pin;
    let mut cfg = (1 << 12) | (1 << 9); // PIN_FUNC_GPIO + fun_ie
    if pullup {
        cfg |= 1 << 8; // fun_wpu
    }
    write(iomux(pin), cfg);
    write(out_sel(pin), GPIO_OUT_SIGNAL); // oen_sel=0 (IDF gpio_matrix_out)
    write(GPIO_BASE + ENABLE_W1TC, mask);
    Ok(())
}

#[cfg(not(test))]
pub fn configure_pwm(pin: u8, channel: u8) -> Result<(), Error> {
    if !is_allowed(pin) || channel >= 6 {
        return Err(Error::PinReserved);
    }
    let mask = 1u32 << pin;
    write(iomux(pin), (1 << 12) | (1 << 9) | (1 << 10)); // mcu_sel=1 (PIN_FUNC_GPIO), fun_ie, fun_drv=1
    // Route LEDC channel signal to this pin, use GPIO_ENABLE_REG for OE.
    write(out_sel(pin), LEDC_SIG_OUT0 + channel as u32); // oen_sel=0 (IDF ledc_set_pin)
    write(GPIO_BASE + ENABLE_W1TS, mask);
    Ok(())
}

#[cfg(not(test))]
pub fn configure_rmt(pin: u8, channel: u8) -> Result<(), Error> {
    if !is_allowed(pin) || channel >= 2 {
        return Err(Error::PinReserved);
    }
    let mask = 1u32 << pin;
    write(iomux(pin), (1 << 12) | (1 << 9) | (1 << 10)); // mcu_sel=1 (PIN_FUNC_GPIO), fun_ie, fun_drv=1
    write(out_sel(pin), RMT_SIG_OUT0 + channel as u32); // oen_sel=0
    write(GPIO_BASE + ENABLE_W1TS, mask);
    Ok(())
}

#[cfg(not(test))]
pub fn set_high(pin: u8, high: bool) -> Result<(), Error> {
    if !is_allowed(pin) {
        return Err(Error::PinReserved);
    }
    write(
        GPIO_BASE + if high { OUT_W1TS } else { OUT_W1TC },
        1u32 << pin,
    );
    Ok(())
}

#[cfg(not(test))]
pub fn level(pin: u8) -> Result<u32, Error> {
    if !is_allowed(pin) {
        return Err(Error::PinReserved);
    }
    Ok((read(GPIO_BASE + IN) >> pin) & 1)
}

#[allow(dead_code)]
#[cfg(not(test))]
pub fn output_enabled(pin: u8) -> bool {
    (read(GPIO_BASE + ENABLE) & (1u32 << pin)) != 0
}
