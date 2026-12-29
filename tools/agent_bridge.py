#!/usr/bin/env python3
"""Host-side agent bridge for the ESP32-C3 kernel.

Translates LLM tool calls (or simple natural-language intents) into the
kernel's structured capability ABI over UART0, and audits every call.

Protocol (115200 8N1):
    host -> kernel:  C:<cap_id>:<R|W|X>:<arg>\\n
    kernel -> host:  ABI0 C:<cap_id>:<op>:<arg> => OK:<u32> | ER:<CODE>

Capabilities seeded by the kernel (task 0 owns all of them):
    1  Gpio(3)   R/W/X   W: 0|1; X: 0=input, 1=input+pullup, 2=output
    2  Uart(0)   W       W: single byte (0..255)
    3  Pwm(0)    R/W/X   X: frequency 75..75000 Hz; W: duty 0..100 (GPIO13 / D0 LED)
    4  Rmt(0)    R/W/X   X: GPIO pin; W: 0x00RRGGBB WS2812 frame
    5  Ir(0)     R/W/X   X: GPIO pin; W: 32-bit NEC IR command (38 kHz carrier)
"""

from __future__ import annotations

import argparse
import datetime as dt
import json
import subprocess
import queue
import re
import sys
import threading
import time
from pathlib import Path

try:
    import serial
except ImportError:
    print("pyserial is required: pip install pyserial", file=sys.stderr)
    sys.exit(1)


TOOL_SCHEMA = [
    {
        "name": "gpio_write",
        "description": "Set a GPIO pin level (cap 1 = GPIO3).",
        "parameters": {"cap": 1, "op": "W", "arg": "0 or 1"},
    },
    {
        "name": "gpio_configure",
        "description": "Configure GPIO direction (cap 1 = GPIO3).",
        "parameters": {"cap": 1, "op": "X", "arg": "0=input, 1=input_pullup, 2=output"},
    },
    {
        "name": "uart_write",
        "description": "Write one byte through UART0 (cap 2).",
        "parameters": {"cap": 2, "op": "W", "arg": "byte 0..255"},
    },
    {
        "name": "pwm_configure",
        "description": "Set LEDC PWM frequency on GPIO13 (D0 LED).",
        "parameters": {"cap": 3, "op": "X", "arg": "frequency 75..75000 Hz"},
    },
    {
        "name": "pwm_set_duty",
        "description": "Set D0 LED brightness (cap 3, GPIO13).",
        "parameters": {"cap": 3, "op": "W", "arg": "duty 0..100 percent"},
    },
    {
        "name": "pwm_get_duty",
        "description": "Read last D0 LED duty (cap 3).",
        "parameters": {"cap": 3, "op": "R", "arg": 0},
    },
    {
        "name": "ws2812_set",
        "description": "Bind RMT0 to a pin via X, then send 24-bit RGB via W.",
        "parameters": {"cap": 4, "op": "X|W", "arg": "pin 0..21 | 0x00RRGGBB"},
    },
    {
        "name": "ir_send",
        "description": "Bind IR0 to a pin via X, then send NEC frame via W.",
        "parameters": {"cap": 5, "op": "X|W", "arg": "pin 0..21 | 32-bit command"},
    },
]

FRAME_RE = re.compile(r"^C:(\d+):([RWX]):(\d+)$")


def nl_to_frame(text: str) -> list[str]:
    """Deterministic local intent -> ABI frame mapping (no LLM needed)."""
    t = text.strip().lower()
    if not t:
        return []
    if t in ("帮助", "help", "?"):
        return ["__HELP__"]
    if any(k in t for k in ("熄灭", "关灯", "灭", "off", "dark")):
        return ["C:3:W:0"]
    if any(k in t for k in ("点亮", "开灯", "全亮", "亮起", "on", "bright")):
        return ["C:3:W:100"]
    if any(k in t for k in ("一半", "半亮", "50%", "half", "dim")):
        return ["C:3:W:50"]
    if any(k in t for k in ("呼吸", "渐变", "自动", "breathe", "fade")):
        return ["C:3:W:50"]
    m = re.search(r"(\d{1,3})\s*%", t)
    if m:
        return [f"C:3:W:{int(m.group(1))}"]
    if any(k in t for k in ("红", "red")):
        return ["C:4:W:255000"]
    if any(k in t for k in ("绿", "green")):
        return ["C:4:W:65280"]
    if any(k in t for k in ("蓝", "blue")):
        return ["C:4:W:255"]
    if any(k in t for k in ("白", "white")):
        return ["C:4:W:16777215"]
    if any(k in t for k in ("红外", "ir", "遥控")):
        return ["C:5:W:16777215"]
    if FRAME_RE.match(text.strip()):
        return [text.strip()]
    return ["__UNKNOWN__"]


class Bridge:
    def __init__(self, port: str, baud: int, audit_path: Path, timeout: float):
        self.port = port
        self.baud = baud
        self.audit_path = audit_path
        self.timeout = timeout
        self.lines: queue.Queue[str] = queue.Queue()
        self._buf = bytearray()
        self.ser = None
        self.running = False

    def _connect(self) -> None:
        try:
            from esp_pylib.serial_reset import hard_reset
        except ImportError:
            hard_reset = None
        self.ser = serial.Serial(
            self.port, self.baud, timeout=0.05, dsrdtr=False, rtscts=False
        )
        self.ser.setDTR(False)
        self.ser.setRTS(False)
        if hard_reset:
            try:
                hard_reset(self.ser)
            except Exception:
                pass

    def _read_chunk(self) -> bytes:
        return self.ser.read(4096) if self.ser else b""

    def _write_frame(self, data: bytes) -> None:
        self.ser.write(data)
        self.ser.flush()

    def open(self) -> None:
        self._connect()
        self.running = True
        threading.Thread(target=self._reader, daemon=True).start()
        # Let the kernel boot and print CAPS / SELFTEST PASS.
        deadline = time.time() + 3.0
        while time.time() < deadline:
            try:
                line = self.lines.get(timeout=0.1)
            except queue.Empty:
                continue
            if "CAPS " in line or "SELFTEST PASS" in line:
                print(f"[kernel] {line}")
                if "CAPS " in line:
                    time.sleep(0.5)  # let boot settle before sending commands
                    break

    def _reader(self) -> None:
        while self.running:
            try:
                raw = self._read_chunk()
            except Exception:
                break
            if not raw:
                continue
            self._buf.extend(raw)
            while b"\n" in self._buf:
                line, _, self._buf = self._buf.partition(b"\n")
                line = line.decode("utf-8", "replace").strip("\r")
                if line:
                    self.lines.put(line)

    def close(self) -> None:
        self.running = False
        if self.ser:
            self.ser.close()


class QemuBridge(Bridge):
    """Run the same bridge protocol against QEMU over stdin/stdout."""

    def __init__(self, audit_path: Path, timeout: float, root: Path):
        super().__init__("qemu", 115200, audit_path, timeout)
        self.root = root
        self.proc = None

    def _connect(self) -> None:
        qemu = self.root / ".tools" / "qemu" / "bin" / "qemu-system-riscv32.exe"
        flash = self.root / "build" / "flash.bin"
        self.proc = subprocess.Popen(
            [
                str(qemu), "-nographic", "-M", "esp32c3",
                "-drive", f"file={flash},if=mtd,format=raw",
                "-serial", "mon:stdio",
            ],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
        )

    def _read_chunk(self) -> bytes:
        return self.proc.stdout.read1(4096) if self.proc else b""

    def _write_frame(self, data: bytes) -> None:
        self.proc.stdin.write(data)
        self.proc.stdin.flush()

    def close(self) -> None:
        super().close()
        if self.proc:
            try:
                self.proc.stdin.write(b"quit\n")
                self.proc.stdin.flush()
                self.proc.wait(timeout=2)
            except Exception:
                self.proc.kill()

    def audit(self, frame: str, response: str, dry_run: bool, source: str) -> None:
        record = {
            "ts": dt.datetime.now(dt.timezone.utc).isoformat(),
            "source": source,
            "frame": frame,
            "response": response,
            "dry_run": dry_run,
            "ok": response.startswith("OK:"),
        }
        self.audit_path.parent.mkdir(parents=True, exist_ok=True)
        with self.audit_path.open("a", encoding="utf-8") as f:
            f.write(json.dumps(record, ensure_ascii=False) + "\n")

    def send(self, frame: str, dry_run: bool = False, source: str = "cli") -> str:
        if not FRAME_RE.match(frame):
            resp = "ER:FRAME"
            print(f"[{frame}] => {resp} (invalid syntax)")
            self.audit(frame, resp, dry_run, source)
            return resp
        if dry_run:
            resp = "OK:0 (dry-run, not sent)"
            print(f"[{frame}] => {resp}")
            self.audit(frame, resp, True, source)
            return resp
        prefix = f"ABI0 {frame} => "
        # Drain stale output before sending so we match our own response.
        while True:
            try:
                self.lines.get_nowait()
            except queue.Empty:
                break
        self._write_frame((frame + "\n").encode("ascii"))
        deadline = time.time() + self.timeout
        resp = "ER:TIMEOUT"
        while time.time() < deadline:
            try:
                line = self.lines.get(timeout=max(0.01, deadline - time.time()))
            except queue.Empty:
                break
            if line.startswith(prefix):
                resp = line[len(prefix):]
                break
            if "EXCEPTION" in line or "PANIC" in line:
                print(f"[kernel] {line}")
        print(f"[{frame}] => {resp}")
        self.audit(frame, resp, False, source)
        return resp


def run_demo(bridge: Bridge, dry_run: bool) -> None:
    frames = [
        "C:3:X:1000",      # PWM0 1000 Hz on GPIO13 (D0)
        "C:3:W:0",         # D0 off
        "C:3:W:100",       # D0 full on
        "C:3:W:50",        # D0 half brightness
        "C:3:R:0",         # read duty -> OK:50
        "C:4:X:7",         # bind RMT0 to GPIO7
        "C:4:W:255000",    # WS2812 red
        "C:5:X:6",         # bind IR0 to GPIO6
        "C:5:W:16777215",  # NEC IR frame
        "C:3:W:50",        # restore half brightness
    ]
    for frame in frames:
        bridge.send(frame, dry_run=dry_run, source="demo")
        time.sleep(0.05)


def main() -> int:
    ap = argparse.ArgumentParser(description="Agent tool-call bridge for ESP32-C3")
    ap.add_argument("--port", default="COM4")
    ap.add_argument("--qemu", action="store_true", help="run against QEMU instead of serial")
    ap.add_argument("--baud", type=int, default=115200)
    ap.add_argument("--timeout", type=float, default=2.0)
    ap.add_argument("--audit", default="build/agent_audit.jsonl")
    ap.add_argument("--dry-run", action="store_true", help="preview frames without sending")
    ap.add_argument("--schema", action="store_true", help="print JSON tool schema and exit")
    ap.add_argument("--demo", action="store_true", help="run a canned device demo")
    ap.add_argument("--once", metavar="FRAME_OR_INTENT", help="send one frame or intent")
    args = ap.parse_args()

    if args.schema:
        print(json.dumps(TOOL_SCHEMA, ensure_ascii=False, indent=2))
        return 0

    root = Path(__file__).resolve().parent.parent
    if args.qemu:
        bridge = QemuBridge(Path(args.audit), args.timeout, root)
    else:
        bridge = Bridge(args.port, args.baud, Path(args.audit), args.timeout)
    if not args.dry_run:
        try:
            bridge.open()
        except Exception as e:
            print(f"failed to open bridge: {e}", file=sys.stderr)
            return 1
    try:
        if args.demo:
            run_demo(bridge, args.dry_run)
            return 0
        if args.once:
            for frame in nl_to_frame(args.once):
                if frame == "__HELP__":
                    print(json.dumps(TOOL_SCHEMA, ensure_ascii=False, indent=2))
                elif frame == "__UNKNOWN__":
                    print("unknown intent; pass C:<cap>:<R|W|X>:<arg> or --schema")
                    return 2
                else:
                    bridge.send(frame, args.dry_run, source="once")
            return 0
        print("agent bridge ready. Enter tool frames (C:3:W:50) or intents; 'quit' exits.")
        while True:
            try:
                line = input("agent> ")
            except (EOFError, KeyboardInterrupt):
                break
            if line.strip().lower() in ("quit", "exit"):
                break
            for frame in nl_to_frame(line):
                if frame == "__HELP__":
                    print(json.dumps(TOOL_SCHEMA, ensure_ascii=False, indent=2))
                elif frame == "__UNKNOWN__":
                    print("unknown intent; see --schema")
                else:
                    bridge.send(frame, args.dry_run, source="repl")
    finally:
        bridge.close()
    return 0


if __name__ == "__main__":
    sys.exit(main())
