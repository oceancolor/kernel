//! Capability-gated device broker: the only path from an agent call to hardware.
//!
//! On ESP32-C3 (M-mode only, no MMU) there is no hardware privilege boundary,
//! so every device access is mediated here: ownership + permission bits from
//! `CapTable`, per-capability rate limiting, argument validation, a strict
//! device whitelist, an optional dry-run switch, and audit counters.

use crate::cap::{CapTable, Perm, Resource};

/// Maximum number of broker operations allowed per capability per tick.
pub const MAX_RATE: u8 = 64;
/// GPIO state slots and PWM channel count.
pub const MAX_GPIOS: usize = 16;
pub const MAX_PWM: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Op {
    Read,
    Write,
    Configure,
}

impl Op {
    pub fn perm(self) -> Perm {
        match self {
            Op::Read => Perm::Read,
            Op::Write => Perm::Write,
            Op::Configure => Perm::Configure,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    InvalidCap,
    Denied,
    RateLimited,
    BadArg,
    Unsupported,
    DryRun,
    InUse,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PinOwner {
    Gpio,
    Pwm,
    Rmt,
    Ir,
}

const NUM_PINS: usize = 22;

pub struct Broker {
    caps: CapTable,
    gpio_state: [u8; MAX_GPIOS],
    pwm_freq: [u32; MAX_PWM],
    pwm_duty: [u8; MAX_PWM],
    rmt_pin: [Option<u8>; 2],
    ir_pin: [Option<u8>; 2],
    pin_owner: [Option<(u16, PinOwner)>; NUM_PINS],
    pub dry_run: bool,
    pub on_tick_count: u32,
    pub calls_total: u32,
    pub calls_ok: u32,
    pub calls_denied: u32,
}

impl Broker {
    pub const fn new() -> Self {
        Self {
            caps: CapTable::new(),
            gpio_state: [0; MAX_GPIOS],
            pwm_freq: [0; MAX_PWM],
            pwm_duty: [0; MAX_PWM],
            rmt_pin: [None; 2],
            ir_pin: [None; 2],
            pin_owner: [None; NUM_PINS],
            dry_run: false,
            on_tick_count: 0,
            calls_total: 0,
            calls_ok: 0,
            calls_denied: 0,
        }
    }

    pub fn grant(&mut self, resource: Resource, owner: u8, perms: u8) -> Option<u16> {
        self.caps.grant(resource, owner, perms)
    }

    pub fn revoke(&mut self, id: u16) -> bool {
        if !self.caps.revoke(id) {
            return false;
        }
        // Release pins held by this capability and cascade-revoked children.
        for slot in self.pin_owner.iter_mut() {
            if let Some((cap, _)) = slot {
                if !self.caps.is_active(*cap) {
                    *slot = None;
                }
            }
        }
        true
    }

    /// Delegate a sub-capability on the same resource with a subset of
    /// permissions to `new_owner`; parent revocation cascades to it.
    pub fn delegate(&mut self, parent_id: u16, new_owner: u8, perms: u8) -> Option<u16> {
        self.caps.delegate(parent_id, new_owner, perms)
    }

    /// Exclusive physical-pin ownership check across all device types.
    fn claim_pin(&mut self, pin: u8, cap_id: u16, kind: PinOwner) -> Result<(), Error> {
        if !crate::gpio::is_allowed(pin) {
            return Err(Error::BadArg);
        }
        match self.pin_owner[pin as usize] {
            Some((owner_cap, _)) if owner_cap != cap_id => {
                // Parent and delegated children share lineage pin ownership.
                if self.caps.root_of(owner_cap) != self.caps.root_of(cap_id) {
                    Err(Error::InUse)
                } else {
                    Ok(())
                }
            }
            _ => {
                self.pin_owner[pin as usize] = Some((cap_id, kind));
                Ok(())
            }
        }
    }

    pub fn on_tick(&mut self) {
        self.caps.reset_rates();
        self.on_tick_count += 1;
    }

    /// Execute one capability-checked, rate-limited device operation.
    pub fn call(&mut self, cap_id: u16, caller: u8, op: Op, arg: u32) -> Result<u32, Error> {
        self.calls_total += 1;
        let resource = self.caps.resource_of(cap_id).ok_or_else(|| {
            self.calls_denied += 1;
            Error::InvalidCap
        })?;
        if !self.caps.check(cap_id, caller, op.perm()) {
            self.calls_denied += 1;
            return Err(Error::Denied);
        }
        if !self.caps.charge_rate(cap_id, MAX_RATE) {
            self.calls_denied += 1;
            return Err(Error::RateLimited);
        }

        if self.dry_run {
            return Err(Error::DryRun);
        }

        let result = match resource {
            Resource::Uart(_) => match op {
                Op::Write if arg <= 0xff => {
                    uart_write_byte(arg as u8);
                    Ok(0)
                }
                Op::Write => Err(Error::BadArg),
                _ => Err(Error::Unsupported),
            },
            Resource::Gpio(pin) => self.gpio_dispatch(cap_id, pin, op, arg),
            Resource::Pwm(ch) => self.pwm_dispatch(cap_id, ch, op, arg),
            Resource::Rmt(ch) => self.rmt_dispatch(cap_id, ch, op, arg),
            Resource::Ir(ch) => self.ir_dispatch(cap_id, ch, op, arg),
            // Not yet exposed to agents: no arbitrary peripheral register access.
            _ => Err(Error::Unsupported),
        };
        if result.is_ok() {
            self.calls_ok += 1;
        } else {
            self.calls_denied += 1;
        }
        result
    }

    fn gpio_dispatch(&mut self, cap_id: u16, pin: u8, op: Op, arg: u32) -> Result<u32, Error> {
        let idx = pin as usize;
        if idx >= MAX_GPIOS {
            return Err(Error::BadArg);
        }
        self.claim_pin(pin, cap_id, PinOwner::Gpio)?;
        #[cfg(not(test))]
        {
            if !crate::gpio::is_allowed(pin) {
                return Err(Error::BadArg);
            }
            match op {
                Op::Read => crate::gpio::level(pin).map_err(|_| Error::BadArg),
                Op::Write if arg <= 1 => {
                    crate::gpio::configure_output(pin).map_err(|_| Error::BadArg)?;
                    crate::gpio::set_high(pin, arg != 0).map_err(|_| Error::BadArg)?;
                    self.gpio_state[idx] = arg as u8;
                    Ok(0)
                }
                Op::Write => Err(Error::BadArg),
                Op::Configure if arg <= 2 => {
                    let r = match arg {
                        0 => crate::gpio::configure_input(pin, false),
                        1 => crate::gpio::configure_input(pin, true),
                        _ => crate::gpio::configure_output(pin),
                    };
                    r.map_err(|_| Error::BadArg).map(|_| 0)
                }
                Op::Configure => Err(Error::BadArg),
            }
        }
        #[cfg(test)]
        {
            match op {
                Op::Read => Ok(self.gpio_state[idx] as u32),
                Op::Write if arg <= 1 => {
                    let prev = self.gpio_state[idx];
                    self.gpio_state[idx] = arg as u8;
                    Ok(prev as u32)
                }
                Op::Write => Err(Error::BadArg),
                Op::Configure if arg <= 2 => Ok(0),
                Op::Configure => Err(Error::BadArg),
            }
        }
    }

    fn pwm_dispatch(&mut self, cap_id: u16, ch: u8, op: Op, arg: u32) -> Result<u32, Error> {
        let idx = ch as usize;
        if idx >= MAX_PWM {
            return Err(Error::BadArg);
        }
        #[cfg(not(test))]
        let pin = crate::pwm::PWM_PINS[idx];
        #[cfg(test)]
        let pin = [12u8, 13, 3, 4][idx];
        self.claim_pin(pin, cap_id, PinOwner::Pwm)?;
        match op {
            Op::Configure => {
                if !(75..=75_000).contains(&arg) {
                    return Err(Error::BadArg);
                }
                #[cfg(not(test))]
                crate::pwm::configure(ch, arg, 0).map_err(|_| Error::BadArg)?;
                self.pwm_freq[idx] = arg;
                Ok(0)
            }
            Op::Write if arg <= 100 => {
                #[cfg(not(test))]
                crate::pwm::set_duty(ch, arg as u8).map_err(|_| Error::BadArg)?;
                self.pwm_duty[idx] = arg as u8;
                Ok(0)
            }
            Op::Write => Err(Error::BadArg),
            Op::Read => Ok(self.pwm_duty[idx] as u32),
        }
    }

    fn rmt_dispatch(&mut self, cap_id: u16, ch: u8, op: Op, arg: u32) -> Result<u32, Error> {
        let idx = ch as usize;
        if idx >= 2 {
            return Err(Error::BadArg);
        }
        match op {
            Op::Configure => {
                if arg > 21 || !crate::gpio::is_allowed(arg as u8) {
                    return Err(Error::BadArg);
                }
                self.claim_pin(arg as u8, cap_id, PinOwner::Rmt)?;
                #[cfg(not(test))]
                crate::rmt::bind_pin(ch, arg as u8).map_err(|_| Error::BadArg)?;
                self.rmt_pin[idx] = Some(arg as u8);
                Ok(0)
            }
            Op::Write if self.rmt_pin[idx].is_some() => {
                let pin = self.rmt_pin[idx].unwrap();
                self.claim_pin(pin, cap_id, PinOwner::Rmt)?;
                #[cfg(not(test))]
                crate::rmt::ws2812(ch, pin, arg & 0x00ff_ffff).map_err(|_| Error::BadArg)?;
                Ok(0)
            }
            Op::Write => Err(Error::BadArg), // must Configure pin first
            Op::Read => Ok(0),
        }
    }

    fn ir_dispatch(&mut self, cap_id: u16, ch: u8, op: Op, arg: u32) -> Result<u32, Error> {
        let idx = ch as usize;
        if idx >= 2 {
            return Err(Error::BadArg);
        }
        match op {
            Op::Configure => {
                if arg > 21 || !crate::gpio::is_allowed(arg as u8) {
                    return Err(Error::BadArg);
                }
                self.claim_pin(arg as u8, cap_id, PinOwner::Ir)?;
                #[cfg(not(test))]
                crate::rmt::bind_pin(ch, arg as u8).map_err(|_| Error::BadArg)?;
                self.ir_pin[idx] = Some(arg as u8);
                Ok(0)
            }
            Op::Write if self.ir_pin[idx].is_some() => {
                let pin = self.ir_pin[idx].unwrap();
                self.claim_pin(pin, cap_id, PinOwner::Ir)?;
                #[cfg(not(test))]
                crate::rmt::ir_nec(ch, pin, arg).map_err(|_| Error::BadArg)?;
                Ok(0)
            }
            Op::Write => Err(Error::BadArg),
            Op::Read => Ok(0),
        }
    }
}

impl Default for Broker {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(not(test))]
fn uart_write_byte(b: u8) {
    crate::uart::critical(|| crate::uart::write_byte(b));
}

#[cfg(test)]
fn uart_write_byte(_b: u8) {}

/// Runtime invariant check, runnable both on the host and on the target.
pub fn selftest() -> bool {
    let mut b = Broker::new();
    let uart_id = b.grant(Resource::Uart(0), 0, Perm::Write as u8).unwrap();
    let gpio_id = b
        .grant(
            Resource::Gpio(8),
            0,
            (Perm::Read as u8) | (Perm::Write as u8) | (Perm::Configure as u8),
        )
        .unwrap();

    // Dry-run must be enforced before any device side effect (no stray 'A').
    b.dry_run = true;
    if b.call(uart_id, 0, Op::Write, b'A' as u32) != Err(Error::DryRun) {
        return false;
    }
    b.dry_run = false;
    if b.call(uart_id, 0, Op::Read, 0) != Err(Error::Denied)
        || b.call(uart_id, 1, Op::Write, 65) != Err(Error::Denied)
        || !matches!(b.call(gpio_id, 0, Op::Read, 0), Ok(_))
        || !matches!(b.call(gpio_id, 0, Op::Write, 1), Ok(_))
        || b.call(gpio_id, 0, Op::Write, 2) != Err(Error::BadArg)
        || b.call(gpio_id, 0, Op::Configure, 0) != Ok(0)
        || b.call(gpio_id, 0, Op::Configure, 2) != Ok(0)
        || b.call(gpio_id, 0, Op::Configure, 99) != Err(Error::BadArg)
        || b.call(99, 0, Op::Read, 0) != Err(Error::InvalidCap)
    {
        return false;
    }

    b.on_tick();
    for _ in 0..MAX_RATE {
        if !matches!(b.call(gpio_id, 0, Op::Read, 0), Ok(_)) {
            return false;
        }
    }
    if b.call(gpio_id, 0, Op::Read, 0) != Err(Error::RateLimited) {
        return false;
    }
    b.on_tick();
    b.dry_run = true;
    if b.call(gpio_id, 0, Op::Write, 0) != Err(Error::DryRun) {
        return false;
    }
    b.dry_run = false;
    if !matches!(b.call(gpio_id, 0, Op::Read, 0), Ok(_)) {
        return false;
    }
    if !b.revoke(gpio_id) || b.call(gpio_id, 0, Op::Read, 0) != Err(Error::Denied) {
        return false;
    }

    // PWM capability: configure frequency and duty, reject out-of-range values.
    let pwm_id = b
        .grant(
            Resource::Pwm(0),
            0,
            (Perm::Read as u8) | (Perm::Write as u8) | (Perm::Configure as u8),
        )
        .unwrap();
    if b.call(pwm_id, 0, Op::Configure, 1000) != Ok(0)
        || b.call(pwm_id, 0, Op::Write, 50) != Ok(0)
        || b.call(pwm_id, 0, Op::Read, 0) != Ok(50)
        || b.call(pwm_id, 0, Op::Write, 101) != Err(Error::BadArg)
        || b.call(pwm_id, 0, Op::Configure, 10) != Err(Error::BadArg)
    {
        return false;
    }

    // RMT/IR capabilities: pin binding and reserved-pin validation.
    let all_perms = (Perm::Read as u8) | (Perm::Write as u8) | (Perm::Configure as u8);
    let rmt_id = b.grant(Resource::Rmt(0), 0, all_perms).unwrap();
    let ir_id = b.grant(Resource::Ir(0), 0, all_perms).unwrap();
    if b.call(rmt_id, 0, Op::Write, 0xff0000) != Err(Error::BadArg)
        || b.call(rmt_id, 0, Op::Configure, 9) != Err(Error::BadArg)
        || b.call(rmt_id, 0, Op::Configure, 7) != Ok(0)
        || b.call(rmt_id, 0, Op::Write, 0xff0000) != Ok(0)
        || b.call(ir_id, 0, Op::Configure, 6) != Ok(0)
        || b.call(ir_id, 0, Op::Write, 0x00ff_40bf) != Ok(0)
    {
        return false;
    }

    // A second capability cannot claim a pin already owned by RMT0 (GPIO7).
    let ir2 = b.grant(Resource::Ir(1), 0, all_perms).unwrap();
    if b.call(ir2, 0, Op::Configure, 7) != Err(Error::InUse) {
        return false;
    }
    // Revoking RMT0 releases GPIO7 so IR1 can take it over.
    if !b.revoke(rmt_id) || b.call(ir2, 0, Op::Configure, 7) != Ok(0) {
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capability_broker_enforces_boundaries() {
        assert!(selftest());
    }

    #[test]
    fn delegation_subset_and_cascade_revoke() {
        let mut b = Broker::new();
        let write = Perm::Write as u8;
        let all = (Perm::Read as u8) | write | (Perm::Configure as u8);
        let parent = b.grant(Resource::Gpio(2), 0, write).unwrap();

        // Cannot escalate beyond the parent's permissions.
        assert!(b.delegate(parent, 1, all).is_none());
        // Task 1 gets a write-only sub-capability on the same GPIO.
        let child = b.delegate(parent, 1, write).unwrap();
        assert_eq!(b.call(child, 1, Op::Write, 1), Ok(0));
        assert_eq!(b.call(child, 1, Op::Read, 0), Err(Error::Denied));
        assert_eq!(b.call(child, 1, Op::Configure, 2), Err(Error::Denied));
        assert_eq!(b.call(child, 0, Op::Write, 1), Err(Error::Denied)); // wrong owner
        assert_eq!(b.call(child, 1, Op::Write, 2), Err(Error::BadArg));

        // Sub-capability on a sub-resource (PWM duty write only) works too.
        let pwm_parent = b.grant(Resource::Pwm(0), 0, all).unwrap();
        let pwm_child = b.delegate(pwm_parent, 2, write).unwrap();
        assert_eq!(b.call(pwm_child, 2, Op::Write, 60), Ok(0));
        assert_eq!(b.call(pwm_child, 2, Op::Configure, 1000), Err(Error::Denied));

        // Grandchild + cascading revocation of the parent chain.
        let grandchild = b.delegate(child, 3, write).unwrap();
        assert_eq!(b.call(grandchild, 3, Op::Write, 0), Ok(1));
        assert!(b.revoke(parent));
        assert_eq!(b.call(child, 1, Op::Write, 1), Err(Error::Denied));
        assert_eq!(b.call(grandchild, 3, Op::Write, 1), Err(Error::Denied));
        // GPIO2 was released on revoke so another root capability can claim it.
        let fresh = b.grant(Resource::Gpio(2), 4, write).unwrap();
        assert_eq!(b.call(fresh, 4, Op::Write, 1), Ok(0));
    }
}
