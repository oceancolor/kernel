#!/usr/bin/env python3
"""Natural language -> timed action plan -> ESP32-C3 image (no UART RX needed).

Compiles a phrase like "闪三下，然后半亮，再熄灭" into a list of
`{cap, op, arg, delay_ticks}` steps, patches them into the kernel's
`PLAN_BLOB` symbol inside the release ELF, re-packs the flash image and
flashes it. On the board, task 0 runs the plan through the same capability
broker as real-time agent calls, printing `PLAN <idx> OK|ER` per step.

Tick period on real hardware is roughly 16 ms (broker tick_count).
"""

from __future__ import annotations

import argparse
import re
import struct
import subprocess
import sys
import time
from dataclasses import dataclass
from pathlib import Path

TICK_MS = 16
MAX_STEPS = 32

# Resource/op mapping on the seeded broker:
#   cap 3 = PWM0 -> GPIO13 (D0 LED); cap 4 = RMT0 (WS2812); cap 5 = IR0 (NEC IR)
OP_CODE = {"R": 0, "W": 1, "X": 2}

CN_NUM = {"零": 0, "一": 1, "二": 2, "两": 2, "三": 3, "四": 4, "五": 5,
          "六": 6, "七": 7, "八": 8, "九": 9, "十": 10}


def ms_to_ticks(ms: int) -> int:
    return max(1, round(ms / TICK_MS))


def parse_count(text: str, default: int = 1) -> int:
    m = re.search(r"(\d+)", text)
    if m:
        return max(1, int(m.group(1)))
    for ch, val in CN_NUM.items():
        if ch in text:
            return max(1, val)
    return default


@dataclass(frozen=True)
class Step:
    cap: int
    op: str
    arg: int
    delay_ms: int


def led_on(duty: int, hold_ms: int = 500) -> list[Step]:
    return [Step(3, "X", 1000, 20), Step(3, "W", duty, hold_ms)]


def pwm_set(duty: int, hold_ms: int = 500) -> list[Step]:
    return [Step(3, "W", duty, hold_ms)]


def blink(count: int, on_ms: int, off_ms: int) -> list[Step]:
    steps: list[Step] = [Step(3, "X", 1000, 20)]
    for _ in range(count):
        steps.append(Step(3, "W", 100, on_ms))
        steps.append(Step(3, "W", 0, off_ms))
    return steps


def breathe(cycles: int = 2) -> list[Step]:
    levels = [0, 15, 30, 50, 70, 85, 100, 85, 70, 50, 30, 15]
    steps = [Step(3, "X", 1000, 20)]
    for _ in range(cycles):
        for lv in levels:
            steps.append(Step(3, "W", lv, 120))
    return steps


def phrase_steps(phrase: str) -> list[Step]:
    p = phrase.strip().lower()
    if not p:
        return []

    # Connectors that separate sequential intents ("闪三下后常亮" -> 2 phrases).
    for sep in ("然后", "接着", "之后", "再", "最后"):
        if sep in p:
            parts = [x for x in p.split(sep) if x.strip()]
            out: list[Step] = []
            for part in parts:
                out.extend(phrase_steps(part))
            return out

    n = parse_count(p, default=1)

    # RGB LED colors via RMT0 (GPIO7).
    colors = {"红": 255000, "red": 255000, "绿": 65280, "green": 65280,
              "蓝": 255, "blue": 255, "白": 16777215, "white": 16777215}
    for word, rgb in colors.items():
        if word in p:
            return [Step(4, "X", 7, 20), Step(4, "W", rgb, 800)]

    if "红外" in p or "ir" in p:
        return [Step(5, "X", 6, 20), Step(5, "W", 16777215, 500)]

    if "慢闪" in p or "慢速" in p:
        return blink(n, 600, 600)
    if "快闪" in p or "快速" in p:
        return blink(n, 120, 120)
    if "闪" in p or "blink" in p:
        return blink(n, 250, 250)
    if "呼吸" in p or "breathe" in p or "渐变" in p:
        return breathe(max(1, n))

    m = re.search(r"(\d{1,3})\s*%", p)
    if m:
        duty = min(100, int(m.group(1)))
        return pwm_set(duty, 800)
    if "半亮" in p or "一半" in p or "half" in p or "dim" in p:
        return pwm_set(50, 800)
    if any(k in p for k in ("熄灭", "关灯", "关闭", "灭", "off", "dark")):
        return pwm_set(0, 800)
    if any(k in p for k in ("点亮", "开灯", "常亮", "亮", "on", "bright")):
        return pwm_set(100, 800)
    raise ValueError(f"无法识别的短语: {phrase!r}（试试：闪三下 / 慢闪五次 / 半亮 / 呼吸 / 熄灭 / 常亮 / 红色）")


def compile_plan(text: str, loop: bool) -> tuple[list[Step], bool]:
    steps = phrase_steps(text)
    if not steps or len(steps) > MAX_STEPS:
        raise ValueError(f"动作步数 {len(steps)} 超出 1..{MAX_STEPS} 限制")
    return steps, loop


def patch_elf(src: Path, dst: Path, steps: list[Step], loop: bool) -> None:
    data = bytearray(src.read_bytes())
    if data[:4] != b"\x7fELF" or data[4] != 1 or data[5] != 1:
        raise ValueError("expected 32-bit little-endian ELF")

    e_phoff = struct.unpack_from("<I", data, 28)[0]
    e_shoff = struct.unpack_from("<I", data, 32)[0]
    e_phentsize, e_phnum = struct.unpack_from("<HH", data, 42)
    e_shentsize, e_shnum, e_shstrndx = struct.unpack_from("<HHH", data, 46)

    # PT_LOAD mapping: virtual address -> file offset.
    loads = []
    for i in range(e_phnum):
        t, off, va, pa, fsz, msz, fl, al = struct.unpack_from(
            "<IIIIIIII", data, e_phoff + i * e_phentsize
        )
        if t == 1:
            loads.append((va, fsz, off))

    def va_to_off(addr: int) -> int:
        for va, fsz, off in loads:
            if va <= addr < va + fsz:
                return off + (addr - va)
        raise ValueError(f"address 0x{addr:x} not in PT_LOAD")

    # Section headers + shstrtab names to locate .symtab and .strtab.
    secs = []
    for i in range(e_shnum):
        sh = struct.unpack_from("<IIIIIIIIII", data, e_shoff + i * e_shentsize)
        secs.append(sh)
    shstr_off = secs[e_shstrndx][4]

    def name_at(off: int) -> str:
        end = data.index(b"\0", shstr_off + off)
        return data[shstr_off + off:end].decode()

    plan_va = None
    for sh in secs:
        if name_at(sh[0]) != ".symtab":
            continue
        str_off, str_size = secs[sh[6]][4], secs[sh[6]][5]
        sym_off, sym_size, entsz = sh[4], sh[5], sh[9] or 16
        for pos in range(0, sym_size, entsz):
            st_name, st_value, st_size, st_info, st_other, st_shndx = struct.unpack_from(
                "<IIIBBH", data, sym_off + pos
            )
            end = data.index(b"\0", str_off + st_name)
            name = data[str_off + st_name:end].decode()
            if name == "PLAN_BLOB":
                plan_va = st_value
                break

    if plan_va is None:
        raise ValueError("PLAN_BLOB symbol not found in ELF")

    off = va_to_off(plan_va)
    if bytes(data[off:off + 8]) != b"AGPLAN01":
        raise ValueError("PLAN_BLOB magic mismatch")

    blob = bytearray(11 + 12 * MAX_STEPS)
    blob[:8] = b"AGPLAN01"
    struct.pack_into("<HB", blob, 8, len(steps), 1 if loop else 0)
    for i, s in enumerate(steps):
        entry = struct.pack("<HBxII", s.cap, OP_CODE[s.op], s.arg, ms_to_ticks(s.delay_ms))
        blob[11 + i * 12:11 + (i + 1) * 12] = entry
    data[off:off + len(blob)] = blob
    dst.parent.mkdir(parents=True, exist_ok=True)
    dst.write_bytes(data)


def main() -> int:
    ap = argparse.ArgumentParser(description="Natural-language action plan compiler/flasher")
    ap.add_argument("intent", help='e.g. "闪三下然后半亮" or "慢闪五次后呼吸"')
    ap.add_argument("--loop", action="store_true", help="repeat the plan forever")
    ap.add_argument("--port", default="COM4")
    ap.add_argument("--baud", default="460800")
    ap.add_argument("--dry-run", action="store_true", help="print steps without flashing")
    ap.add_argument("--no-flash", action="store_true", help="patch and pack image but skip flashing")
    args = ap.parse_args()

    root = Path(__file__).resolve().parent.parent
    try:
        steps, loop = compile_plan(args.intent, args.loop)
    except ValueError as e:
        print(f"error: {e}", file=sys.stderr)
        return 2

    print(f"plan ({len(steps)} steps, loop={loop}):")
    for i, s in enumerate(steps):
        print(f"  {i:2d}: cap={s.cap} op={s.op} arg={s.arg} delay={s.delay_ms}ms")

    elf_src = root / "target" / "riscv32imc-unknown-none-elf" / "release" / "agent-kernel"
    elf_dst = root / "build" / "plan_kernel.elf"
    bin_dst = root / "build" / "plan_kernel.bin"
    if not elf_src.exists():
        print(f"build kernel first: {elf_src} missing", file=sys.stderr)
        return 1
    patch_elf(elf_src, elf_dst, steps, loop)
    print(f"patched ELF -> {elf_dst}")

    if args.dry_run:
        return 0

    subprocess.run(
        [
            sys.executable, "-m", "esptool", "--chip", "esp32c3",
            "elf2image", "--version", "2", "--flash-mode", "dio",
            "--flash-freq", "40m", "--flash-size", "4MB",
            "-o", str(bin_dst), str(elf_dst),
        ],
        check=True,
        cwd=root,
    )
    if args.no_flash:
        print(f"image ready at {bin_dst}")
        return 0
    for baud in [args.baud, "115200"]:
        r = subprocess.run(
            [
                sys.executable, "-m", "esptool", "--chip", "esp32c3",
                "--port", args.port, "--baud", baud,
                "write-flash", "--flash-mode", "dio", "--flash-freq", "40m",
                "--flash-size", "4MB", "0x0", str(bin_dst),
            ],
            cwd=root,
        )
        if r.returncode == 0:
            break
    else:
        print("flash failed at both baud rates; unplug/replug USB", file=sys.stderr)
        return 1

    # Verify execution trace over UART0.
    import serial
    from esp_pylib.serial_reset import hard_reset

    s = serial.Serial(args.port, 115200, timeout=0.05, dsrdtr=False, rtscts=False)
    s.setDTR(False)
    s.setRTS(False)
    hard_reset(s)
    t0 = time.time()
    buf = b""
    while time.time() - t0 < 4.0:
        chunk = s.read(4096)
        if chunk:
            buf += chunk
    s.close()
    text = buf.decode("utf-8", "replace")
    plan_lines = [l for l in text.splitlines() if l.startswith("PLAN ")]
    print(f"serial verification: {len(plan_lines)} PLAN lines, "
          f"EXCEPTION={text.count('EXCEPTION')}, PANIC={text.count('PANIC')}")
    for l in plan_lines[:20]:
        print("  " + l)
    if text.count("EXCEPTION") or text.count("PANIC"):
        return 1
    if not loop and len(plan_lines) < len(steps):
        print("warning: fewer PLAN lines than expected", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
