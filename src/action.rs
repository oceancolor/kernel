//! Timed action plans executed through the capability-checked broker.
//!
//! A plan is a sequence of `{cap, op, arg, delay_ticks}` steps. Every step
//! goes through `Broker::call` (same capability permissions, pin ownership,
//! rate limit and dry-run checks as real-time agent tool calls).

use crate::broker::{Broker, Error, Op};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Action {
    pub cap: u16,
    pub op: Op,
    pub arg: u32,
    pub delay_ticks: u32, // minimum ticks to wait AFTER this step
}

pub struct PlanRunner {
    pub idx: usize,
    pub cycles: u32,
    next_due: u32,
    started: bool,
    done: bool,
}

pub const MAX_STEPS: usize = 32;

pub const fn default_action() -> Action {
    Action { cap: 0, op: Op::Read, arg: 0, delay_ticks: 1 }
}

impl PlanRunner {
    pub const fn new() -> Self {
        Self {
            idx: 0,
            cycles: 0,
            next_due: 0,
            started: false,
            done: false,
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Advance on tick `now`; executes at most one due step.
    /// Returns the executed action and its broker result (or `None`).
    pub fn tick(
        &mut self,
        plan: &[Action],
        repeat: bool,
        broker: &mut Broker,
        caller: u8,
        now: u32,
    ) -> Option<(usize, Action, Result<u32, Error>)> {
        if plan.is_empty() || self.done {
            return None;
        }
        if self.started && now.wrapping_sub(self.next_due) >= 0x8000_0000 {
            return None; // not due yet
        }
        if self.idx >= plan.len() {
            if !repeat {
                return None;
            }
            self.idx = 0;
        }
        let idx = self.idx;
        let action = plan[idx];
        let result = broker.call(action.cap, caller, action.op, action.arg);
        self.next_due = now.wrapping_add(action.delay_ticks.max(1));
        self.started = true;
        self.idx += 1;
        if self.idx >= plan.len() {
            self.cycles += 1;
            if repeat {
                self.idx = 0;
            } else {
                self.done = true;
            }
        }
        Some((idx, action, result))
    }
}

impl Default for PlanRunner {
    fn default() -> Self {
        Self::new()
    }
}

/// Parse the flash-patched plan blob:
/// magic "AGPLAN01" (8B) | count u16 LE (2B) | repeat u8 (1B) | entries (12B each)
/// entry = cap u16 LE, op u8 (0=R,1=W,2=X), 1B pad, arg u32 LE, delay u32 LE.
#[inline(never)]
pub fn parse_blob(blob: &[u8], out: &mut [Action; MAX_STEPS]) -> Option<(usize, bool)> {
    if blob.len() < 11 || &blob[0..8] != b"AGPLAN01" {
        return None;
    }
    let count = u16::from_le_bytes([blob[8], blob[9]]) as usize;
    let repeat = blob[10] != 0;
    if count == 0 || count > MAX_STEPS || 11 + count * 12 > blob.len() {
        return None;
    }
    for i in 0..count {
        let off = 11 + i * 12;
        let cap = u16::from_le_bytes([blob[off], blob[off + 1]]);
        let op = match blob[off + 2] {
            0 => Op::Read,
            1 => Op::Write,
            2 => Op::Configure,
            _ => return None,
        };
        let arg = u32::from_le_bytes([blob[off + 4], blob[off + 5], blob[off + 6], blob[off + 7]]);
        let delay_ticks =
            u32::from_le_bytes([blob[off + 8], blob[off + 9], blob[off + 10], blob[off + 11]]);
        out[i] = Action { cap, op, arg, delay_ticks };
    }
    Some((count, repeat))
}

/// Default plan when none is patched in: gentle D0 breathing via cap 3.
pub fn default_plan() -> [Action; 20] {
    const DUTIES: [u32; 20] = [10, 20, 30, 45, 60, 75, 90, 100, 90, 75, 60, 45, 30, 20, 10, 0, 0, 10, 20, 15];
    let mut out = [Action { cap: 3, op: Op::Write, arg: 50, delay_ticks: 6 }; 20];
    for (i, d) in DUTIES.iter().enumerate() {
        out[i].arg = *d;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cap::{Perm, Resource};

    #[test]
    fn plan_steps_respect_tick_delays_and_repeat() {
        let mut b = Broker::new();
        let all = (Perm::Read as u8) | (Perm::Write as u8) | (Perm::Configure as u8);
        let cap = b.grant(Resource::Pwm(0), 0, all).unwrap();
        b.on_tick(); // reset rate
        let plan = [
            Action { cap, op: Op::Write, arg: 10, delay_ticks: 3 },
            Action { cap, op: Op::Write, arg: 90, delay_ticks: 2 },
        ];
        let mut r = PlanRunner::new();
        assert!(r.tick(&plan, true, &mut b, 0, 10).is_some()); // step 0 at tick 10
        assert!(r.tick(&plan, true, &mut b, 0, 11).is_none()); // not due
        assert!(r.tick(&plan, true, &mut b, 0, 12).is_none());
        assert!(r.tick(&plan, true, &mut b, 0, 13).is_some()); // step 1 at tick 13
        assert!(r.tick(&plan, true, &mut b, 0, 14).is_none());
        assert!(r.tick(&plan, true, &mut b, 0, 15).is_some()); // repeats step 0 at 15
        assert_eq!(r.cycles, 1);

        // Non-repeating plan stops after its last step.
        r.reset();
        assert!(r.tick(&plan, false, &mut b, 0, 20).is_some());
        assert!(r.tick(&plan, false, &mut b, 0, 30).is_some());
        assert!(r.tick(&plan, false, &mut b, 0, 40).is_none());
    }

    #[test]
    fn plan_blob_roundtrip_and_validation() {
        let mut blob = [0u8; 11 + 12 * 2];
        blob[..8].copy_from_slice(b"AGPLAN01");
        blob[8..10].copy_from_slice(&2u16.to_le_bytes());
        blob[10] = 1;
        // entry 0: cap=3, W(1), arg=75, delay=10
        blob[11..13].copy_from_slice(&3u16.to_le_bytes());
        blob[13] = 1;
        blob[15..19].copy_from_slice(&75u32.to_le_bytes());
        blob[19..23].copy_from_slice(&10u32.to_le_bytes());
        // entry 1: cap=4, X(2), arg=7, delay=5
        blob[23..25].copy_from_slice(&4u16.to_le_bytes());
        blob[25] = 2;
        blob[27..31].copy_from_slice(&7u32.to_le_bytes());
        blob[31..35].copy_from_slice(&5u32.to_le_bytes());

        let mut actions = [default_action(); MAX_STEPS];
        let (count, repeat) = parse_blob(&blob, &mut actions).unwrap();
        assert_eq!(count, 2);
        assert!(repeat);
        assert_eq!(actions[0], Action { cap: 3, op: Op::Write, arg: 75, delay_ticks: 10 });
        assert_eq!(actions[1], Action { cap: 4, op: Op::Configure, arg: 7, delay_ticks: 5 });

        blob[0] = b'X';
        assert!(parse_blob(&blob, &mut actions).is_none());
    }

    #[test]
    fn parse_real_nl_plan_blob() {
        const B: [u8; 107] = [65,71,80,76,65,78,48,49,8,0,0,3,0,2,0,232,3,0,0,1,0,0,0,3,0,1,0,100,0,0,0,16,0,0,0,3,0,1,0,0,0,0,0,16,0,0,0,3,0,1,0,100,0,0,0,16,0,0,0,3,0,1,0,0,0,0,0,16,0,0,0,3,0,1,0,100,0,0,0,16,0,0,0,3,0,1,0,0,0,0,0,16,0,0,0,3,0,1,0,50,0,0,0,50,0,0,0];
        let mut out = [default_action(); MAX_STEPS];
        assert_eq!(parse_blob(&B, &mut out), Some((8, false)));
    }
}