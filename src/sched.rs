//! Static round-robin preemptive scheduler (single-core, no heap).

pub const MAX_TASKS: usize = 4;
/// Bytes per saved context frame: 32 registers (x0..x31) + mepc, 16-byte aligned.
#[cfg(not(test))]
pub const CONTEXT_SIZE: u32 = 136;

/// Build an initial register frame on a fresh task stack so it can be resumed
/// by the exact same trap-return path as a preempted task.
#[cfg(not(test))]
pub fn init_frame(sp_top: u32, entry: u32) -> u32 {
    let frame = sp_top - CONTEXT_SIZE;
    unsafe {
        let p = frame as *mut u32;
        for i in 0..34 {
            p.add(i).write_volatile(0);
        }
        p.add(2).write_volatile(sp_top); // original sp before frame was pushed
        p.add(32).write_volatile(entry); // mepc = task entry
    }
    frame
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Ready,
    Running,
}

#[derive(Clone, Copy, Debug)]
pub struct Task {
    pub sp: u32,
    pub state: State,
    pub ticks: u32,
}

#[derive(Clone, Copy, Debug)]
pub struct Switch {
    pub from: usize,
    pub to: usize,
}

pub struct Scheduler {
    pub tasks: [Task; MAX_TASKS],
    pub count: usize,
    pub current: usize,
}

impl Scheduler {
    pub const fn new() -> Self {
        Self {
            tasks: [Task {
                sp: 0,
                state: State::Ready,
                ticks: 0,
            }; MAX_TASKS],
            count: 0,
            current: 0,
        }
    }

    pub fn add(&mut self, sp: u32) -> Option<usize> {
        if self.count >= MAX_TASKS {
            return None;
        }
        let idx = self.count;
        self.tasks[idx] = Task {
            sp,
            state: State::Ready,
            ticks: 0,
        };
        self.count += 1;
        Some(idx)
    }

    pub fn on_tick(&mut self) -> Option<Switch> {
        if self.count == 0 {
            return None;
        }
        let from = self.current;
        self.tasks[from].ticks += 1;
        self.tasks[from].state = State::Ready;
        let to = (from + 1) % self.count;
        self.current = to;
        self.tasks[to].state = State::Running;
        Some(Switch { from, to })
    }
}

impl Default for Scheduler {
    fn default() -> Self {
        Self::new()
    }
}

/// Runtime invariant check, runnable both on the host and on the target.
pub fn selftest() -> bool {
    let mut s = Scheduler::new();
    if s.add(0x1000) != Some(0) || s.add(0x3000) != Some(1) || s.tasks[0].sp != 0x1000 {
        return false;
    }
    for i in 0..4 {
        let Some(sw) = s.on_tick() else {
            return false;
        };
        if sw.from != i % 2 || sw.to != (i + 1) % 2 {
            return false;
        }
    }
    s.tasks[0].ticks == 2 && s.tasks[1].ticks == 2
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_robin_and_tick_accounting() {
        assert!(selftest());
    }
}
