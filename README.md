# agent-kernel

面向边缘设备的自研高性能最小内核，当前目标板为 **合宙 LuatOS CORE-ESP32-C3 经典款**（ESP32-C3, RV32IMC, 160 MHz）。
本项目为私有项目。

长期愿景：在内核之上提供专用于运行 agent 的环境，让 agent 以结构化 tool call 的方式操作硬件、与 LLM 通信，并能在端侧积累个性化经验与小模型。

核心设计与产品扩展文档：[docs/core-design.md](docs/core-design.md)（自研 agent 内核核心架构、路线 A 网络协处理器方案、拍鸟器 + App 与赛博哈基米落地设计、硬件与通信成本测算）。

---

## 1. 硬件平台与内核约束

| 项目 | 事实 |
|---|---|
| SoC | ESP32-C3 (QFN32)，单核 RV32IMC 160 MHz，40 MHz 晶振 |
| 内存 | 400 KB SRAM（16 KB 作 cache），无 MMU、无虚拟内存 |
| 特权级 | 仅 M-mode，无 U-mode；内存保护只能依赖软件 capability 与后续 PMS/MEMPROT |
| 板卡资源 | 外置 4 MB SPI flash（DIO / 40 MHz），CH343P USB-UART（UART0: GPIO21 TX / GPIO20 RX），BOOT=GPIO9 / RST，板载 LED D4=常亮电源灯、D0=GPIO13 可控（高电平有效），邮票孔引出约 15 个 GPIO |
| 镜像加载 | ROM 从 flash `0x0` 加载二级镜像；本内核全段驻留 IRAM，不依赖 flash cache |
| 总线布局 | `0x3FC80000`(D-bus) 与 `0x40380000`(I-bus) 是同一块 SRAM 的别名（相差 `0x700000`）；代码放在 I-bus `0x403C0000`，数据/栈放在 D-bus `0x3FC80000`，避免清 `.bss` 覆盖代码 |
| 真机校准 | UART0 源时钟 160 MHz（`CLKDIV = 86 + 13/16` → 115200）；`_start` 关闭 ROM 遗留的 RTC WDT / TIMG0-1 MWDT / RTC SWD |

### 安全边界（三层）

1. **内核层 capability 句柄**：单一所有者、权限位（Read/Write/Configure）、范围检查、速率限制、可撤销可转移，审计计数。
2. **设备 broker**：`src/broker.rs` 是 agent 访问硬件的唯一通路；白名单化设备类型，禁止任意寄存器访问，支持 `dry_run`。
3. **安全兜底**：每 tick 速率窗口、原子批量执行、超时/看门狗、操作审计与回滚（后续扩展）。

### 结构化 agent ABI

```text
上行（host/LLM -> kernel）: C:<cap_id>:<R|W|X>:<arg>\n
下行（kernel -> host）:     OK:<u32>\n | ER:<CAP|DENY|RATE|ARG|UNSUP|DRY|FRAME>\n
```

调用者身份永远由调度器提供，不从报文解析，agent 无法冒充其他任务。

---

## 2. 已完成里程碑

- **M1**：no_std Rust + 自写启动/陷阱汇编与链接脚本、UART0 输出、TIMG0 周期中断、每任务独立栈完整上下文、静态轮转抢占式调度。
- **M2**：`CapTable` 扩展、capability 化设备 broker、结构化 ABI、启动自检（cap/sched/broker/abi）、`tools/run_qemu.py` 自动验收。

验证状态：QEMU 6 秒双任务均衡交替、宿主 `cargo test` 4/4 通过、合宙真机 COM4 115200 连续稳定运行（无复位、无异常、无 NUL）。

---

## 3. 设备能力评估（ESP32-C3 上）

| 能力 | 可行性 | 实现路径 |
|---|---|---|
| LED（单色 / WS2812） | 高 | GPIO + RMT / 位操作 |
| 蜂鸣器 / PWM / 舵机 / 直流电机 | 高 | LEDC PWM + 外部驱动（H 桥、独立供电与共地） |
| 红外收发 / 激光模块 | 高 | RMT 38 kHz 载波与 NEC 编解码；激光为 GPIO 开关 + PWM 调功率 |
| 温湿度 / IMU 等传感器 | 高 | I2C / SPI / ADC |
| SPI OLED / I2C 小屏 | 中高 | 单色小屏可行；RGB 大屏 / 高刷屏受 GPIO 与带宽限制 |
| MIDI / 简易合成器 | 中 | MIDI 为 31250 baud UART；无 FPU 上适合低采样率单声道简单波形 |
| I2S 音频输入/输出 | 中 | I2S + DMA，工程量中等 |
| Wi-Fi / BLE | 需决策 | 见下节路线分叉 |
| 端侧 LLM / 训练 | 低 | 仅 KB～几十 KB 级量化意图路由；推理与微调放上位机 / 边缘服务器 |

---

## 4. Wi-Fi 路线决策（待拍板）

芯片支持 Wi-Fi/BLE，但协议栈依赖乐鑫闭源二进制组件及完整时钟/PMU/cache 初始化。三条路线：

1. **引入 ESP-IDF 的 Wi-Fi/BLE 组件**：联网最快，但内核将逐步向 IDF 靠拢。
2. **外挂 Wi-Fi 模块（如 ESP-01S / UART 透传）**：保持自研最小内核纯净，内核只负责结构化设备与 agent ABI，联网交给模块。
3. **自研 802.11 协议栈**：长期目标，投入极大。

推荐先走 ② 保持架构清晰，或在明确需要片上 Wi-Fi 时选 ①。

---

## 5. 后续里程碑

### M3 — 真实设备层（已完成）

目标：把 broker 的虚拟 `Gpio` 接到真实引脚，补 PWM 与 RMT，让 agent 通过 ABI 真正驱动 LED、灯带与红外。

- 板载 LED 实测：**右侧 D4 为常亮电源灯，左侧 D0 = GPIO13（高电平有效）** 是唯一可控 LED；GPIO12/13 因 flash 为 DIO 模式未接 flash，可安全使用。
- `src/gpio.rs`：IO_MUX 功能选择 + GPIO 方向/输出/输入/上下拉，以及 PWM/RMT 信号路由；两处 ESP32-C3 特有坑：`mcu_sel=1` 才是 `PIN_FUNC_GPIO`（0 是 SPIWP/SPIHD 等外设功能，会挡住 GPIO 矩阵输出），`SIG_GPIO_OUT_IDX = 128`（`func_sel` 仅 8 位，写 ESP32 的 256 会截断为 0 导致输出失效）；白名单 `0..=8, 10, 12, 13`，阻断 BOOT(9)、VDD_SPI(11)、flash(14–17)、USB(18–19)、UART0(20–21)。
- `src/pwm.rs`：LEDC 4 通道 10-bit PWM（75 Hz–75 kHz），通道 0–3 绑定 `GPIO13/12/3/4`；开启 `SYSTEM_PERIP_CLK_EN0` bit11 与 `LEDC_CONF.clk_en`、`apb_clk_sel=1`，占空比按 IDF 左移 4 位并依次置 `sig_out_en`/`duty_start`/`low_speed_update`；任务 0 每 tick 经 capability 3 更新占空比，实现 D0 呼吸灯。
- `src/rmt.rs`：RMT TX 驱动，WS2812（800 kHz，GRB）与 NEC 红外（38 kHz 载波）；QEMU 未实现 RMT（`RMT_DATE=0`）时跳过硬件完成等待。
- broker/ABI 扩展：`Op::Configure` 用于 GPIO 模式、PWM 频率与 RMT/IR 引脚绑定；新增 `ER:INUSE` 引脚互斥错误码，physical pin 按 capability 独占持有，`revoke` 时释放；`dry_run` 与速率限制保留。
- 验收：QEMU 自检与 4 项宿主测试通过；真机 115200 输出 `CAPS gpio=1 uart=2 pwm=3 rmt=4 ir=5`，`C:4:X:3 => ER:INUSE`，`C:4:W:255000` / `C:5:W:16777215` 均返回 `OK:0`，D0 呼吸灯运行。

### M4 — 上位机 Agent 桥（已完成，真机 UART0 RX 待查）

- 内核侧 `src/uart.rs` + `src/main.rs` 任务 0：非阻塞轮询 UART0 RX，按行接收 `C:<cap>:<op>:<arg>` 帧，经 `abi::parse_call` → `broker.call` → `ABI0 ... => OK/ER` 响应，并暂停呼吸灯 500 tick 让外部控制生效。
- `tools/agent_bridge.py`：JSON tool schema（`--schema`）、本地自然语言映射（`--once "点亮灯"`）、单次/交互/演示模式（`--demo`）、`--dry-run` 预览、JSONL 审计日志（`build/agent_audit.jsonl`）、`--qemu` 端到端模式。
- 验收：`python tools/agent_bridge.py --qemu --demo` 10 条帧全部 `OK:0`，审计日志正确；`--dry-run` 与自然语言映射通过。
- **未决**：真机 CH343 的 TX 信号已确认到达 GPIO20 焊盘（连续零字节采样 `179991/200000` 为低），UART 内部 loopback 也正常，QEMU 命令路径完全正常，但真机 UART0 RX FIFO 收不到主机字节；作为独立问题继续排查时钟/波特率或 CH343 交互。
- **补充（无 UART RX 也可用的控制路径）**：
  - 能力委托 `Broker::delegate(parent, new_owner, perms)`：权限只能收窄不能提权，支持多级委托，撤销父能力级联撤销所有子能力并释放引脚，父与子共享同一物理引脚。
  - 动作计划执行器 `src/action.rs`：`{cap, op, arg, delay_ticks}` 步骤按 tick 推进，全部经 `Broker::call` 受权限/引脚互斥/速率限制约束。
  - `tools/nl_plan.py`：自然语言编译成动作计划写入 ELF 的 `PLAN_BLOB` 符号并重打包烧录（无命令通道也能闭环，USB-TTL 到货前过渡方案）。支持 `--loop`、`--dry-run`、`--no-flash` 与 115200 降速重试；真机已验证 `闪三下然后半亮` 输出 8 行 `PLAN 0..7 OK`、`EXCEPTION=0`、`PANIC=0`。
  - **关键坑（已修复）**：后补丁写入的 `PLAN_BLOB` 必须声明为 `static mut`——若用不可变 `static`，LLVM 会在编译期按初始值（`count=0`）把 `parse_blob` 常量折叠成 `None`，运行时不读补丁字节。同时任务栈由 1 KiB 扩至 4 KiB、`plan_buf` 改为静态缓冲，避免深栈帧溢出 `.bss` 污染相邻 `.rodata`。

### 网络栈纯软件层（已完成，不依赖 Wi-Fi 驱动）

- `src/net/`：`ipv4.rs`（头编解码 + Internet 校验和）、`arp.rs`（以太网帧、ARP 请求/应答、8 项 ARP 缓存）、`udp.rs`（带伪首部校验和的编解码）、`dhcp.rs`（Discover→Offer→Request→ACK→租约续期客户端状态机）、`tcp.rs`（段编解码 + 客户端状态机：三次握手、数据收发、主动/被动关闭、超时重传、TIME_WAIT）。
- `src/net.rs`：`NetStack` 集成 ARP 解析、IPv4 收发、ICMP ping 应答、UDP socket 绑定/收发队列、DHCP 自动配 IP/掩码/网关，以及 `TcpSegment` 封装发送；驱动侧只需喂 `receive_frame()`、取 `next_tx_frame()`。
- `src/net/dns.rs`：DNS A 查询构造与压缩名称解码（防指针环）、响应解析（CNAME 后 A 记录、TTL、NXDOMAIN 错误码与事务 ID 校验）。
- `src/net/http.rs`：HTTP/1.1 请求构造与增量响应解析（`Content-Length`、`chunked`、EOF-delimited 三种 body），`HttpSession` 绑定 `TcpConnection` 完成握手→发请求→收响应→关闭全流程。
- 全部 `no_std`、定长缓冲无堆分配；宿主 **21 项单元测试**全部通过（覆盖 ARP/UDP/ping/DHCP、TCP 握手重传双端关闭、DNS 压缩指针与防环、HTTP 分段/分块/EOF 响应、DNS→HTTP 端到端串联）。测试过程修复了 TCP `parse` 漏算 payload 校验和、HTTP close-delimited body 漏拷贝数据两处缺陷。

### M5 — 传感器与执行器

- I2C / SPI / ADC 驱动；温度、IMU 等传感器；电机 / 舵机 capability 化控制与速率限制。

### M6 — 多媒体与联网

- 按第 4 节决策接入网络；叠加 MIDI / 简易合成器、红外、I2S 音频、小屏显示。

---

## 6. 开发命令

```bash
# 构建并跑 QEMU 验收
python tools/run_qemu.py --seconds 6

# 宿主单元测试（PowerShell）
cargo test --target x86_64-pc-windows-msvc

# 烧录到合宙 CORE-ESP32-C3（COM 口按实际替换）
python -m esptool --chip esp32c3 --port COM4 --baud 460800 write-flash --flash-mode dio --flash-freq 40m --flash-size 4MB 0x0 build/kernel.bin
python -m serial.tools.miniterm --rts 0 --dtr 0 COM4 115200
```
