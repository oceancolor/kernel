//! Minimal ESP32-C3 (RV32IMC) kernel, milestone 1.
//! Boot -> UART0 -> TIMG0 10ms tick -> preemptive round-robin context switch.

#![cfg_attr(not(test), no_std)]
#![cfg_attr(not(test), no_main)]

#[cfg(not(test))]
mod board;
#[cfg(not(test))]
mod uart;
#[cfg(not(test))]
mod timer;
mod cap;
mod sched;

#[cfg(not(test))]
use core::arch::{asm, global_asm};
#[cfg(not(test))]
global_asm!(include_str!("start.S"));

#[cfg(not(test))]
use cap::{CapTable, Perm, Resource};
#[cfg(not(test))]
use sched::{State, Scheduler, MAX_TASKS};

#[cfg(not(test))]
const STACK_WORDS: usize = 256; // 1 KiB per task

#[cfg(not(test))]
#[derive(Clone, Copy)]
#[repr(align(16))]
#[allow(dead_code)] // storage only; accessed through its address
struct AlignedStack([u32; STACK_WORDS]);

#[cfg(not(test))]
static mut TASK_STACKS: [AlignedStack; MAX_TASKS] =
    [AlignedStack([0; STACK_WORDS]); MAX_TASKS];
#[cfg(not(test))]
static mut SCHED: Scheduler = Scheduler::new();
#[cfg(not(test))]
static mut CAPS: CapTable = CapTable::new();

#[cfg(not(test))]
unsafe extern "C" {
    fn start_first_task(frame: u32) -> !;
}

#[cfg(not(test))]
#[no_mangle]
pub extern "C" fn kernel_main() -> ! {
    uart::init();
    uart::write_str("kernel boot\n");
    if !cap::selftest() || !sched::selftest() {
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

    // Seed capability table: UART0 belongs exclusively to task 0.
    let caps = unsafe { &mut *core::ptr::addr_of_mut!(CAPS) };
    let _uart_cap = caps.grant(Resource::Uart(0), 0, Perm::Write as u8);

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

#[cfg(not(test))]
#[inline(never)]
fn task_loop(id: usize) -> ! {
    let mut n = 0u32;
    loop {
        uart::critical(|| {
            uart::write_str(if id == 0 { "T0 tick " } else { "T1 tick " });
            uart::write_u32(n);
            uart::write_byte(b'\n');
        });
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
