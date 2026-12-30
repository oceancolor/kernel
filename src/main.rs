//! Minimal ESP32-C3 (RV32IMC) kernel, milestone 3.
//! Boot -> UART0 -> TIMG0 tick -> preemptive round-robin scheduling ->
//! capability-gated device broker + structured agent tool-call ABI ->
//! real GPIO / LEDC PWM devices.

#![cfg_attr(not(test), no_std)]
#![cfg_attr(not(test), no_main)]

#[cfg(not(test))]
mod board;
#[cfg(not(test))]
mod uart;
#[cfg(not(test))]
mod timer;
mod gpio;
#[cfg(not(test))]
mod pwm;
#[cfg(not(test))]
mod rmt;
mod action;
mod net;
mod link;
mod toolcall;
mod adpcm;
mod abi;
mod broker;
mod cap;
mod sched;

#[cfg(not(test))]
use core::arch::{asm, global_asm};
#[cfg(not(test))]
global_asm!(include_str!("start.S"));

#[cfg(not(test))]
use abi::{encode_parse_error, encode_response};
#[cfg(not(test))]
use broker::Broker;
#[cfg(not(test))]
use cap::{Perm, Resource};
#[cfg(not(test))]
use sched::{State, Scheduler, MAX_TASKS};

#[cfg(not(test))]
const STACK_WORDS: usize = 1024; // 4 KiB per task (deep broker/abi frames)

#[cfg(not(test))]
#[derive(Clone, Copy)]
#[repr(align(16))]
#[allow(dead_code)] // storage only; accessed through its address
struct AlignedStack([u32; STACK_WORDS]);

#[cfg(not(test))]
static mut TASK_STACKS: [AlignedStack; MAX_TASKS] =
    [AlignedStack([0; STACK_WORDS]); MAX_TASKS];

#[cfg(not(test))]
static mut PLAN_BUF: [action::Action; action::MAX_STEPS] = [action::default_action(); action::MAX_STEPS];
#[cfg(not(test))]
static mut SCHED: Scheduler = Scheduler::new();
#[cfg(not(test))]
static mut BROKER: Broker = Broker::new();

#[cfg(not(test))]
unsafe extern "C" {
    fn start_first_task(frame: u32) -> !;
}

#[cfg(not(test))]
#[no_mangle]
pub extern "C" fn kernel_main() -> ! {
    uart::init();
    uart::write_str("kernel boot\n");
    if !cap::selftest()
        || !sched::selftest()
        || !broker::selftest()
        || !abi::selftest()
    {
        uart::write_str("SELFTEST FAIL\n");
        panic!("kernel selftest failed");
    }
    uart::write_str("SELFTEST PASS\n");
    timer::init();

    let s = unsafe { &mut *core::ptr::addr_of_mut!(SCHED) };
    let base = core::ptr::addr_of_mut!(TASK_STACKS) as u32;
    for id in 0..2usize {
        let sp = base + ((id + 1) * STACK_WORDS * 4) as u32;
        let entry = if id == 0 {
            task_entry_a as *const () as usize
        } else {
            task_entry_b as *const () as usize
        } as u32;
        let frame = sched::init_frame(sp, entry);
        s.add(frame);
    }
    s.tasks[0].state = State::Running;

    // Seed the capability table: GPIO8, UART0 and PWM0 all belong exclusively
    // to task 0; task 1 has no capabilities.
    let broker = unsafe { &mut *core::ptr::addr_of_mut!(BROKER) };
    let all_perms = (Perm::Read as u8) | (Perm::Write as u8) | (Perm::Configure as u8);
    let gpio_cap = broker.grant(Resource::Gpio(3), 0, all_perms);
    let uart_cap = broker.grant(Resource::Uart(0), 0, Perm::Write as u8);
    let pwm_cap = broker.grant(Resource::Pwm(0), 0, all_perms);
    let rmt_cap = broker.grant(Resource::Rmt(0), 0, all_perms);
    let ir_cap = broker.grant(Resource::Ir(0), 0, all_perms);
    let pwm1_cap = broker.grant(Resource::Pwm(1), 0, all_perms); // GPIO12 (right LED D4)
    uart::write_str("CAPS gpio=");
    uart::write_u32(gpio_cap.unwrap() as u32);
    uart::write_str(" uart=");
    uart::write_u32(uart_cap.unwrap() as u32);
    uart::write_str(" pwm=");
    uart::write_u32(pwm_cap.unwrap() as u32);
    uart::write_str(" rmt=");
    uart::write_u32(rmt_cap.unwrap() as u32);
    uart::write_str(" ir=");
    uart::write_u32(ir_cap.unwrap() as u32);
    uart::write_str(" p1=");
    uart::write_u32(pwm1_cap.unwrap() as u32);
    uart::write_byte(b'\n');

    let frame = s.tasks[0].sp;
    unsafe { start_first_task(frame) }
}

#[cfg(not(test))]
#[no_mangle]
extern "C" fn task_entry_a() -> ! {
    task_loop(0)
}

#[cfg(not(test))]
#[no_mangle]
extern "C" fn task_entry_b() -> ! {
    task_loop(1)
}

/// Canned structured tool calls used to exercise the broker/ABI in QEMU.
/// In a real deployment these frames would arrive from the LLM bridge.
#[cfg(not(test))]
const DEMO_FRAMES_0: &[&[u8]] = &[
    b"C:1:R:0\n", // OK:<physical pin level>
    b"C:1:W:0\n", // OK:<prev> GPIO3 low
    b"C:1:W:1\n", // OK:0      GPIO3 high
    b"C:1:R:0\n", // OK:<pin level>
    b"C:1:X:0\n", // OK:0      (GPIO3 input, no pull)
    b"C:2:R:0\n", // ER:DENY   (UART0 is write-only)
    b"C:9:W:1\n", // ER:CAP    (unknown capability)
    b"C:1:W:2\n", // ER:ARG    (GPIO expects 0 or 1)
    b"C:1:R:0\n", // rate 7
    b"C:1:R:0\n", // rate 8
    b"C:1:R:0\n", // ER:RATE (9th op on cap 1)
    b"C:2:W:10\n",  // OK:0 + real UART0 newline via capability
    b"C:3:X:1000\n", // OK:0   (PWM0 @ 1000 Hz, duty 0 -> D0 off)
    b"C:3:W:100\n",  // OK:0   (D0 full on)
    b"C:3:W:50\n",   // OK:0   (D0 half brightness)
    b"C:3:R:0\n",    // OK:50
    b"C:3:W:101\n",  // ER:ARG (duty must be 0..=100)
    b"C:4:X:9\n",    // ER:ARG (BOOT pin blocked for RMT)
    b"C:4:X:3\n",    // ER:INUSE (GPIO3 owned by cap 1)
    b"C:4:X:7\n",    // OK:0   (bind RMT0 to GPIO7)
    b"C:4:W:255000\n", // OK:0 (WS2812 red)
    b"C:5:X:6\n",    // OK:0   (bind IR0 to GPIO6)
    b"C:5:W:16777215\n", // OK:0 (NEC IR frame)
];

#[cfg(not(test))]
const DEMO_FRAMES_1: &[&[u8]] = &[
    b"C:1:R:0\n",  // ER:DENY (task 1 owns no capabilities)
    b"C:2:W:65\n", // ER:DENY
    b"C:3:W:50\n", // ER:DENY
    b"C:4:W:255000\n", // ER:DENY
];

#[cfg(not(test))]
fn dispatch_frame(caller: u8, frame: &[u8]) {
    let prefix = if caller == 0 { "ABI0 " } else { "ABI1 " };
    uart::write_str(prefix);
    uart::write_str(core::str::from_utf8(&frame[..frame.len() - 1]).unwrap());
    uart::write_str(" => ");
    let mut out = [0u8; abi::MAX_RESPONSE];
    let resp = match abi::parse_call(frame) {
        Ok(call) => {
            let broker = unsafe { &mut *core::ptr::addr_of_mut!(BROKER) };
            encode_response(broker.call(call.cap_id, caller, call.op, call.arg), &mut out)
        }
        Err(e) => encode_parse_error(e, &mut out),
    };
    uart::write_str(resp);
}

#[cfg(not(test))]
fn dispatch_batch(caller: u8, frames: &[&[u8]]) {
    // Atomic batch: one interrupt-disabled window so the rate-limit window
    // cannot reset mid-batch due to preemption.
    uart::critical(|| {
        for frame in frames {
            dispatch_frame(caller, frame);
        }
    });
}

/// Flash-patched action plan (see tools/nl_plan.py); default count=0 -> built-in breathing.
#[no_mangle]
#[used]
#[link_section = ".rodata.plan"]
pub static mut PLAN_BLOB: [u8; 11 + 12 * action::MAX_STEPS] = {
    let mut a = [0u8; 11 + 12 * action::MAX_STEPS];
    a[0] = b'A'; a[1] = b'G'; a[2] = b'P'; a[3] = b'L';
    a[4] = b'A'; a[5] = b'N'; a[6] = b'0'; a[7] = b'1';
    a[10] = 1;
    a
};

#[cfg(not(test))]
#[inline(never)]
fn task_loop(id: usize) -> ! {
    let mut n = 0u32;
    let mut rx = [0u8; 64];
    let mut rx_len = 0usize;
    let mut host_hold = 0u32;
    let plan_buf = unsafe { &mut *core::ptr::addr_of_mut!(PLAN_BUF) };
    plan_buf[..20].copy_from_slice(&action::default_plan());
    let mut count = 20usize;
    let mut repeat = true;
    let mut custom_plan = false;
    if let Some((c, r)) = action::parse_blob(unsafe { &*core::ptr::addr_of!(PLAN_BLOB) }, plan_buf) {
        count = c;
        repeat = r;
        custom_plan = true;
    }
    let mut runner = action::PlanRunner::new();
    loop {
        uart::critical(|| {
            uart::write_str(if id == 0 { "T0 tick " } else { "T1 tick " });
            uart::write_u32(n);
            uart::write_byte(b'\n');
        });
        if n == 0 {
            let frames = if id == 0 { DEMO_FRAMES_0 } else { DEMO_FRAMES_1 };
            dispatch_batch(id as u8, frames);
        } else if id == 0 {
            // Poll UART0 RX for host/agent tool calls (caller = task 0).
            while let Some(b) = uart::read_byte_if_available() {
                if b == b'\n' {
                    if rx_len > 0 {
                        let frame = &mut rx[..rx_len + 1];
                        frame[rx_len] = b'\n';
                        uart::critical(|| dispatch_frame(0, frame));
                        host_hold = 500;
                    }
                    rx_len = 0;
                } else if rx_len < rx.len() - 1 {
                    rx[rx_len] = b;
                    rx_len += 1;
                } else {
                    rx_len = 0; // drop oversized/malformed line
                }
            }
            // Breathing LED on D0 (GPIO13) via capability 3 -> LEDC CH0.
            // Paused while host commands are active so external control wins.
            if host_hold == 0 {
                let broker = unsafe { &mut *core::ptr::addr_of_mut!(BROKER) };
                let now = broker.on_tick_count;
                let exec = runner.tick(&plan_buf[..count], repeat, broker, 0, now);
                if let Some((idx, _a, res)) = exec {
                    if custom_plan {
                        uart::critical(|| {
                            uart::write_str("PLAN ");
                            uart::write_u32(idx as u32);
                            uart::write_str(match res { Ok(_) => " OK\n", Err(_) => " ER\n" });
                        });
                    }
                }
            } else {
                host_hold -= 1;
            }
        }
        n += 1;
    }
}

/// Called with `current_sp` = pointer to the interrupted task's saved context.
/// Returns the saved-context pointer of the task to resume.
#[cfg(not(test))]
#[no_mangle]
pub extern "C" fn trap_handler(current_sp: u32) -> u32 {
    let cause: u32;
    unsafe { asm!("csrr {}, mcause", out(reg) cause) };
    if (cause & 0x8000_0000) == 0 {
        exception_handler(current_sp);
        return current_sp;
    }
    let cpu_int = cause & 0x7f;
    if timer::timer_pending() {
        timer::ack(cpu_int);
        let broker = unsafe { &mut *core::ptr::addr_of_mut!(BROKER) };
        broker.on_tick();
        let s = unsafe { &mut *core::ptr::addr_of_mut!(SCHED) };
        if let Some(sw) = s.on_tick() {
            s.tasks[sw.from].sp = current_sp;
            return s.tasks[sw.to].sp;
        }
    } else {
        board::write(board::INTR_BASE + 0x10C, 1 << cpu_int);
    }
    current_sp
}

#[cfg(not(test))]
#[no_mangle]
pub extern "C" fn exception_handler(frame_sp: u32) {
    let cause: u32;
    unsafe { asm!("csrr {}, mcause", out(reg) cause) };
    let mepc = unsafe { core::ptr::read_volatile((frame_sp + 128) as *const u32) };
    uart::write_str("EXCEPTION mcause=");
    uart::write_u32(cause);
    uart::write_str(" mepc=");
    uart::write_u32(mepc);
    uart::write_byte(b'\n');
}

#[cfg(not(test))]
#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    uart::write_str("PANIC\n");
    loop {
        unsafe { asm!("wfi") }
    }
}
