"""Build the ESP32-C3 kernel, produce a flash image, and boot it in QEMU.

Usage: python tools/run_qemu.py [--seconds 6]
"""
import argparse
import pathlib
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
BUILD = ROOT / "build"
ELF = ROOT / "target" / "riscv32imc-unknown-none-elf" / "release" / "agent-kernel"
IMG = BUILD / "kernel.bin"
FLASH = BUILD / "flash.bin"
QEMU = ROOT / ".tools" / "qemu" / "bin" / "qemu-system-riscv32.exe"
FLASH_SIZE = 4 * 1024 * 1024
# ESP32-C3 ROM bootloader loads the 2nd-stage image from flash offset 0x0
# (both on QEMU and on real silicon; old ESP-IDF v4.3 docs mentioning 0x1000
# are outdated). Our image runs directly from IRAM, so it can be flashed here.
BOOTLOADER_OFFSET = 0x0


def run(cmd, **kwargs):
    print("+", " ".join(str(c) for c in cmd), flush=True)
    return subprocess.run([str(c) for c in cmd], check=True, **kwargs)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--seconds", type=float, default=6.0)
    args = ap.parse_args()
    BUILD.mkdir(exist_ok=True)

    run(["cargo", "build", "--release", "--target", "riscv32imc-unknown-none-elf"], cwd=ROOT)
    run([
        sys.executable, "-m", "esptool", "--chip", "esp32c3",
        "elf2image", "--version", "2",
        "--flash-mode", "dio", "--flash-freq", "40m", "--flash-size", "4MB",
        "-o", IMG, ELF,
    ], cwd=ROOT)

    app = IMG.read_bytes()
    assert len(app) + BOOTLOADER_OFFSET <= FLASH_SIZE
    flash = bytearray(b"\xff" * FLASH_SIZE)
    flash[BOOTLOADER_OFFSET:BOOTLOADER_OFFSET + len(app)] = app
    FLASH.write_bytes(flash)
    print(f"flash image: {len(app)} bytes @ 0x{BOOTLOADER_OFFSET:x} in {FLASH_SIZE} bytes", flush=True)

    cmd = [
        QEMU, "-nographic", "-M", "esp32c3",
        "-drive", f"file={FLASH},if=mtd,format=raw",
        "-serial", "mon:stdio",
    ]
    print("+", " ".join(str(c) for c in cmd), flush=True)
    try:
        proc = subprocess.run(
            [str(c) for c in cmd],
            cwd=ROOT,
            capture_output=True,
            text=True,
            timeout=args.seconds,
        )
        out = proc.stdout + proc.stderr
        rc = proc.returncode
    except subprocess.TimeoutExpired as e:
        out = (e.stdout or b"")
        if isinstance(out, bytes):
            out = out.decode("utf-8", "replace")
        out += (e.stderr or b"").decode("utf-8", "replace") if isinstance(e.stderr, bytes) else (e.stderr or "")
        rc = None

    t0 = len(re.findall(r"^T0 tick \d+", out, re.M))
    t1 = len(re.findall(r"^T1 tick \d+", out, re.M))
    nul = out.count("\x00")
    print(f"summary: T0={t0} T1={t1} NUL={nul} exceptions={'EXCEPTION' in out} panics={'PANIC' in out}")
    print("--- QEMU output (tail) ---")
    print(out[-4000:])
    print("--- end (exit code:", rc, ") ---")

    required = [
        "kernel boot", "SELFTEST PASS", "CAPS gpio=1 uart=2 pwm=3 rmt=4 ir=5",
        "T0 tick 0", "T1 tick 0", "T0 tick 1", "T1 tick 1",
        "ABI0 C:1:R:0 => OK:0",
        "ABI0 C:1:R:0 => OK:0",
        "ABI0 C:1:X:0 => OK:0",
        "ABI0 C:2:R:0 => ER:DENY",
        "ABI0 C:9:W:1 => ER:CAP",
        "ABI0 C:1:W:2 => ER:ARG",
        "ABI0 C:2:W:10 => ",
        "ABI0 C:3:X:1000 => OK:0",
        "ABI0 C:3:W:100 => OK:0",
        "ABI0 C:3:W:50 => OK:0",
        "ABI0 C:3:R:0 => OK:50",
        "ABI0 C:3:W:101 => ER:ARG",
        "ABI0 C:4:X:9 => ER:ARG",
        "ABI0 C:4:X:3 => ER:INUSE",
        "ABI0 C:4:X:7 => OK:0",
        "ABI0 C:4:W:255000 => OK:0",
        "ABI0 C:5:X:6 => OK:0",
        "ABI0 C:5:W:16777215 => OK:0",
        "ABI1 C:1:R:0 => ER:DENY",
        "ABI1 C:3:W:50 => ER:DENY",
    ]
    missing = [s for s in required if s not in out]
    if missing:
        print("FAIL: missing", missing, file=sys.stderr)
        return 1
    if nul or t0 < 2 or t1 < 2 or "EXCEPTION" in out or "PANIC" in out:
        print("FAIL: unstable output", file=sys.stderr)
        return 1
    if min(t0, t1) * 2 < max(t0, t1):
        print("FAIL: task starved (timer stalled?)", file=sys.stderr)
        return 1
    print("PASS: selftest OK, kernel booted and two tasks alternated under preemption")
    return 0


if __name__ == "__main__":
    sys.exit(main())
