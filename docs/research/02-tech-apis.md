# 线 B 调研：Rust GUI 框架 × Windows 指标采集与准确性

> 项目：Windows 11 竖屏顶部横向窄条仪表盘（约 1440×200，透明无边框常驻，科技硬朗风）
> 调研日期：2026-12-03 ｜ 调研人：tech-scout ｜ 阶段：只做选型，不写实现
> 约束：版本号、API 行为均以 crates.io / docs.rs / learn.microsoft.com / 项目仓库为准；体积、内存这类无法在本机实测的数字，只给"社区报告"并注明来源，查不到的写"未查到"。

---

## 0. 先给结论（TL;DR）

| 决策点 | 结论 |
|---|---|
| 语言 | **Rust**。本机 rustc 1.82 是 MSVC host，MSVC 14.41 其实已装在 `E:\MSVC\MSVC`（只是不在 PATH），Rust MSVC 链接可行；只需 `rustup update` 到 ≥1.95（egui 0.38 的 MSRV）。 |
| GUI | **egui/eframe 0.38**（首选）。4 项窗口能力全部一等支持、即时模式天然适合 1Hz 局部重绘、0.38 默认带系统字体按需回退（中文不再必须手工塞字体）、社区有 2.1MB / 28MB 空闲的实测博客。渲染后端建议显式用 **glow** 起步（体积小、绕开 wgpu/DX12 在双显卡透明窗上的未知数），再 A/B 试 wgpu。 |
| 备选 | **iced 0.14**（保留模式、同样支持透明/无边框/置顶/点击穿透，MSRV 1.88）；若"极轻量"是硬指标（空闲 <20MB、单文件 <1MB），**windows-rs + Direct2D/DirectWrite 原生自绘**是 Plan C。 |
| 指标采集 | **自写薄封装（windows 0.101）+ PDH**：CPU/内存用 `GetSystemTimes` / `GlobalMemoryStatusEx` / `GetPerformanceInfo`；进程用 `GetProcessTimes` + `GetProcessMemoryInfo(EX2)`；GPU 用 `\GPU Engine` 按引擎取 max（**绝不求和**）；网络 `GetIfTable2`；磁盘 PDH PhysicalDisk。不引 WMI 进热路径，不引 LibreHardwareMonitor（.NET + 管理员 + 内核驱动）。 |
| 口径 | 物理内存 = `Total - Available`（主）；提交 = `CommitTotal/CommitLimit`（副，单独显示）；进程内存 = **Private Working Set**（主）+ Private Commit（副），**禁止用 Working Set 加总**；CPU = **时间口径**（主），Utility 仅作"任务管理器同款"备选并明确标注可 >100%。 |

---

## 1. 本机环境核实（2026-12-03 实测）

| 项 | 实测结果 | 影响 |
|---|---|---|
| rustc | `1.82.0 (f6e511eec 2024-10-15)`，host `x86_64-pc-windows-msvc` | 低于本轮所有主流 GUI 框架的 MSRV（见 §2.1），必须先升级工具链 |
| cargo | `1.82.0` | **硬阻塞**：edition 2024 需要 Rust 1.85 才认识，cargo 1.82 连解析依赖清单都会失败。Lead 实测"编译 eframe 三轮全部因 `edition2024` 失败"，与此一致——这不是框架的问题，是工具链太老。**推荐 eframe 0.38 的最低 rustc = 1.95**（crates.io 标注），所以直接 `rustup update stable` 到最新即可，不要尝试"绕过 edition2024" |
| 已装 target | 仅 `x86_64-pc-windows-msvc` | 够用 |
| `cl.exe` / `link.exe` | **不在 PATH**，但 `vswhere` 报 VS 安装于 `E:\MSVC\MSVC`，其中 `VC\Tools\MSVC\14.41.34120\bin\Hostx64\x64\cl.exe`、`link.exe` 均存在 | "没有 cl"只是 PATH 假象；rustc 会通过 VS 安装信息找到 link.exe。若遇到 `LNK1104/link.exe not found`，再 `vcvars64.bat` 或设 `CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER` |
| 系统 | Windows 11 `10.0.26300` | 高于 `SystemBasicProcessInformation` 要求的 26100.4770（见 §3.3），也满足 `PROCESS_MEMORY_COUNTERS_EX2` 的 Win11 22H2+ 要求 |
| GPU | RTX 4080 Laptop + AMD Radeon 610M（双显卡） | GPU 指标必须**按适配器/LUID 分开**，不能把两块卡加成一个数 |
| 仓库 | 工作目录为空（无既有 docs 约定） | 本文件新建于 `docs/research/`，后续文档沿用此目录 |

**行动项（不阻塞调研）**：`rustup update stable`。egui 0.38 / slint 1.19 / sysinfo 0.40 均标 `rust-version = 1.95`，`windows` 0.101 标 1.85；本机 1.82 一个都满足不了。

---

## 2. 一、Rust GUI 框架横评

### 2.1 版本与 MSRV（crates.io API 核实，2026-12-03）

| crate | 最新稳定版 | 发布日期 | 标注 MSRV | 累计下载 |
|---|---|---|---|---|
| egui / eframe | 0.38.0 | 2026-12-01 | 1.95 | 34.5M / 27.4M |
| iced | 0.14.0 | 2025-12-07 | 1.88 | 3.63M |
| slint | 1.19.1 | 2026-11-24 | 1.95 | 2.97M |
| gpui | 0.2.2 | 2025-10-22 | 未标 | 0.64M |
| floem | 0.2.0 | **2024-11-14** | 1.80 | 0.049M |
| tauri | 2.13.0 | 2026-11-28 | — | 50.3M |
| winit | 0.30.13 | 2026-10-24 | — | 71.6M |
| wgpu | 30.0.2 | 2026-11-12 | 1.87 | 57.5M |
| windows | 0.101.0 | 2026-11-30 | 1.85 | 440M |
| egui_plot | 0.39.0 | 2026-12-01 | — | — |

来源：`https://crates.io/api/v1/crates/<name>` 与 `/versions`（可复现）。注意 egui_plot 版本号已与 egui 不再一一对齐，落地时需核兼容版本。

### 2.2 能力矩阵（✅ 一等支持 / ⚠️ 需绕路 / ❓ 未核实 / ❌ 不支持）

| 方案 | 透明 | 无边框 | 置顶 | 点击穿透 | 中文字体 | 自绘图表 | 维护活跃度 | 适配本项目的判断 |
|---|---|---|---|---|---|---|---|---|
| **egui / eframe 0.38** | ✅ `ViewportCommand::Transparent` | ✅ `Decorations(false)` | ✅ `WindowLevel::AlwaysOnTop` | ✅ `MousePassthrough(bool)` | ✅ 0.38 默认 feature `system_fonts` 按需加载系统字体（内置字体只有 Ubuntu-Light/Hack/NotoEmoji/emoji-icons，**不含 CJK**） | ✅ `Painter` 画线/矩形即可；生态有 egui_plot | 高（2026-12 仍在发版） | **首选** |
| iced 0.14 | ✅ `Settings.transparent` | ✅ `Settings.decorations` | ✅ `Settings.level` + `set_level` | ✅ `window::enable_mouse_passthrough` | ❓（cosmic-text 系统字体回退，需 1 天 spike） | ✅ canvas/自绘 | 中高（一年一发） | 备选 |
| slint 1.19 | ❓ 窗口背景 brush 可透明，但 swapchain alpha 未核实 | ✅ 语言层 `no-frame` | ✅ 语言层 `always-on-top` | ❓ 无声明式 API，需拿 winit 窗口再改 Win32 样式 | ✅ `default-font-family` 可指定系统字体（渲染行为需实测） | ✅ 自绘/Path | 高 | 不优先（透明/穿透要绕到 winit 层） |
| gpui 0.2.2 | ❓ | ❓ | ❓ | ❓ | ❓ | ❓ | Zed 主仓极活跃，但 crate 仍是 0.2，社区有"先跟 Zed main 构建、等 crates.io 修复"的 ADR | 不推荐（API 不稳、依赖重） |
| floem 0.2.0 | ❓ | ❓ | ❓ | ❓ | ❓ | ❓ | 仓库有 commit，但**两年无新版本** | 不推荐 |
| tauri 2.13 | ✅ 但社区实测带 alpha 的 WebView2 窗口在拖动/DPI 切换时闪烁 | ✅ | ✅ | ⚠️ 需 Win32 扩展样式 | ✅（WebView2 自带） | ⚠️ 用 HTML/Canvas，重绘成本高 | 高 | 不适合"极轻量常驻" |
| winit + wgpu 自绘 | ✅ `with_transparent` | ✅ `with_decorations` | ✅ `with_window_level` | ✅ `Window::set_cursor_hittest`（平台相关，Windows 可用） | ⚠️ 自己接 cosmic-text / DirectWrite | ⚠️ 全部自己写 | 高（底层库） | 可控但开发量最大 |
| windows-rs + Direct2D/DirectWrite | ✅ `WS_EX_LAYERED` + DWM | ✅ `WS_POPUP` | ✅ `WS_EX_TOPMOST` | ✅ `WS_EX_TRANSPARENT` + `WS_EX_NOACTIVATE` | ✅ DirectWrite 系统字体，天然中文 | ⚠️ D2D 几何自己画（200px 条其实不难） | 稳定（Win32 不变） | Plan C：体积/内存最优，工时最高 |

依据链接：
- egui `ViewportCommand`（0.38）：https://docs.rs/egui/latest/egui/viewport/enum.ViewportCommand.html
- eframe 0.38 默认 features 含 `wgpu`、`system_fonts`（crates.io API 可查 `eframe/0.38.0` 的 features）
- egui 内置字体清单（无 CJK）：https://github.com/emilk/egui/tree/main/crates/epaint_default_fonts/fonts
- `egui_system_font_provider`（"Load system fonts on demand for characters the egui fonts lack"）：https://crates.io/crates/egui_system_font_provider
- iced `Settings`（transparent/decorations/level）：https://docs.rs/iced/latest/iced/window/struct.Settings.html
- iced `window` 模块（enable/disable_mouse_passthrough）：https://docs.rs/iced/latest/iced/window/index.html
- Slint `Window` 元素属性（always-on-top、no-frame）：https://github.com/slint-ui/slint/blob/e9c1ca2/docs/astro/src/content/docs/reference/window/window.mdx
- Slint Rust `Window` API 无 transparent/置顶 setter（需 winit 访问）：https://docs.rs/slint/latest/slint/struct.Window.html
- winit `WindowAttributes`：https://docs.rs/winit/latest/winit/window/struct.WindowAttributes.html
- gpui 版本与"跟 main 构建"的社区 ADR：https://github.com/logical-works-inc/logicalworks-crates/blob/main/docs/adr/0073-gpui-builds-from-zed-main-until-it-ships.md

### 2.3 体积 / 内存 / 启动（**社区报告，非本机实测**）

唯一找到的可比数据来自一篇 2026-11 的中文实践博客（Windows 11、i7-12700H、16GB、1080p，静置 10 分钟读任务管理器；注意测试机不是本机）：

| 方案 | 空闲内存 | 冷启动 | 安装/单文件体积 |
|---|---:|---:|---:|
| Electron + React | 148MB | 1200ms | 82MB |
| Tauri 2.x + WebView2 | 84MB | 460ms | 3.8MB |
| Rust + egui | 28MB | 110ms | 2.1MB |
| 纯 C++ + Win32 | 18MB | 80ms | 0.8MB |

来源：https://blog.csdn.net/weixin_31240035/article/details/170711083
标注：单机、单项目、任务管理器读数；只能当量级参考，不能当承诺。iced / slint / gpui / floem / winit+wgpu **未查到**同环境可比数据，需在目标机 spike 实测（建议统一测：release + `lto="fat"` + `codegen-units=1` + `strip`，冷启动用 ETW/`QueryPerformanceCounter` 打点，内存读 Private Working Set）。

同一博客还有两个与选型强相关的实测坑：
1. Tauri 的"无边框 + 半透明 + WebView"在 Windows 上会闪烁，且**中文输入法候选框定位错乱**，换输入法也无法根治；
2. 该 egui 项目的启动/内存优化手段是：延迟加载 DB、只注册一个中文 fallback 字体、清纹理缓存、监听电源事件重建资源——说明 egui 的 28MB 不是白来的，是调过的。

### 2.4 推荐与理由

**首选：egui/eframe 0.38**

理由（按权重）：
1. **需求逐条命中**：透明、无边框、置顶、点击穿透在 `ViewportCommand` 里是一等公民（有文档可查），不需要像 slint 那样绕 winit、也不需要像 tauri 那样赌 WebView2 的合成行为。
2. **形态契合**：1440×200 的条状仪表盘 = 固定布局 + 每秒刷数字 + 少量折线。即时模式每帧重建 UI，没有保留模式的 diff/状态同步成本，代码量和心智负担都低。
3. **中文不再是拦路虎**：0.38 默认启用 `system_fonts`，缺字时按需加载系统字体；本机是 Win11 中文环境，等于开箱可用（仍需实测字重/行高/抗锯齿）。
4. **生态与维护**：0.38 在调研前 2 天刚发版，下载量 34M，例子/主题/图表库齐全。
5. **可退化**：若体积/内存不达标，同一个 UI 思路可平移到 windows-rs + Direct2D，不需要换交互设计。

**必须显式做的三个决定**（否则默认值会坑你）：
- **渲染后端**：eframe 0.38 默认 features 是 `wgpu`（D3D12）。双显卡 + 透明窗 + 常驻 1Hz，建议第一版显式 `default-features=false` 换成 `glow`（OpenGL），拿到"能跑、体积小、功耗可控"的基线；再开 wgpu 做 A/B。理由：wgpu/DX12 在混合显卡上选哪块卡、透明交换链的 alpha 行为、以及是否会让 dGPU 常醒，都需要实测，不能默认接受。
- **重绘节奏**：不要 `request_repaint()` 每帧跑。用 `request_repaint_after(1s)`（或 500ms）把空闲 CPU 压到 0；只有数据变化才重绘。
- **窗口样式**：`with_decorations(false)` + `WindowLevel::AlwaysOnTop`；穿透用 `MousePassthrough(true)`，但**要留一个可交互的"设置/退出"入口**（例如按住某修饰键时临时关闭穿透），否则用户只能杀进程。

**备选：iced 0.14** —— 透明/无边框/置顶/点击穿透四项也都有 API（见 §2.2 链接），保留模式写复杂交互更舒服；但版本节奏慢（0.14 发布于 2025-12），且中文回退需要自己验证。

**Plan C：windows-rs + Direct2D/DirectWrite** —— 若验收线是"空闲 ≤20MB、单文件 ≤1.5MB、启动 ≤100ms"，这是唯一稳的路。代价：布局、文本排版、图表、DPI、主题全自己写；但 200px 高的横条其实只有 6~10 个数字 + 2~3 条折线，工作量可控（估 3~5 人日，未实测）。

**不推荐**：
- tauri：内存量级 80MB+，且透明/输入法在 Windows 的坑与本项目形态正面冲突；
- gpui：crate 0.2 且 API 随 Zed 主仓漂移，做常驻小工具不值得；
- floem：两年没发版；
- winit+wgpu 纯自绘：除非你确定要做自定义渲染管线，否则等于先造一个 egui。

---

## 3. 二、Windows 指标采集与准确性

### 3.1 为什么"任务管理器 CPU/内存不准"——机理拆解

#### 3.1.1 CPU 侧（5 个独立原因，别混为一谈）

1. **计数器类型不同（最根本）**：Windows 8 起，任务管理器的 CPU 数字对应 `\Processor Information(_Total)\% Processor Utility` 和 `% Privileged Utility`，**不是** Win7 时代的 `% Processor Time` / `% Privileged Time`。Utility 是"做了多少功"，会把处理器性能状态和 Turbo Boost 折进去，所以**满载 + 睿频时可以 >100%**；时间计数器只是"忙了多久"，永远 ≤100%。这是微软官方文档明说的（KB 3200459）。
   → 这就是"任务管理器 80%、Perfmon 60%"最常见的来源，不是谁坏了。
2. **归一化分母不同**：进程页的 CPU% 是"占系统总容量"，分母是**逻辑处理器数**；而 Perfmon 的 `Process(*)\% Processor Time` 是"100% = 一个核"。同一个进程，两边可以差 N 倍（N=逻辑处理器数）。拿单核百分比去和任务管理器的总百分比对比，必然对不上。
3. **采样窗口不同**：任务管理器约 1s 平均；瞬时峰值会被抹平，短命进程甚至完全采不到。你自己的采集如果也是 1s，抖动方向还不一定一致。
4. **中断/DPC 的归属**：`GetProcessTimes` 只给进程内核+用户时间，硬件中断和 DPC 不记在任何普通进程头上（任务管理器把它们挂在 "System Interrupts" 伪进程）。系统总量里这部分是真实开销，但按进程加总永远加不回来。
5. **异构 P/E 核 + 频率差异**：同样"100% 时间占用"，P 核和 E 核干的活不一样；Utility 计数器按当前频率/性能状态归一，时间计数器不归一。再加上线程会在核间迁移，"16 个核都 100%"与"总算力 100%"不是一回事。要展示频率，用 `CallNtPowerInformation(ProcessorInformation)` 拿每核 `CurrentMhz/MaxMhz/MhzLimit`。
6. **任务管理器自身的 UI bug（少见但要会排查）**：微软 Q&A 有 Win11 25H2 案例——16 个逻辑核全 100%，总利用率却显示 41%，**关掉重开任务管理器即恢复**。这是聚合显示值 stale，不是系统在骗你；排查时先重启任务管理器。
   链接：https://learn.microsoft.com/en-my/answers/questions/6020071/task-manager-shows-41-cpu-utilization-while-all-16

#### 3.1.2 内存侧（4 个独立原因）

1. **"进程内存"和"物理内存"根本不是同一个量**：任务管理器进程页的"内存"列是**私有工作集（Private Working Set）**——只算这个进程独占、当前驻留在物理内存里的页；而"性能"页的"使用中"是**物理内存总量 − 可用**，还包含内核/驱动/共享页/压缩页。拿"所有进程内存加起来"去对"使用中"，天然少一块（微软未公开任务管理器实现，但 API 层面对应的就是 `PrivateWorkingSetSize`；这是工程共识，标"实现未公开"）。
2. **共享页重复计数**：`WorkingSetSize` 包含共享 DLL/共享内存页；每个进程各算一遍，**把各进程 WorkingSet 相加会远大于物理内存**。所以任何"进程内存排行榜"用 WorkingSet 排序，都会把共享多的进程（浏览器、Electron）虚高。
3. **提交量（Commit）≠ 物理占用**：`PagefileUsage/PrivateUsage` 是"已提交的私有内存"，包含**已提交但还没真正访问**的页，也可以被页面文件支撑，所以 Commit 可以超过物理内存。把 Committed 当"内存占用"显示，用户会看到"用了 120% 内存"。
4. **压缩内存 / 共享提交 / 驱动内存**：Win10+ 的内存压缩把冷页压进系统进程，任务管理器显示"使用中(已压缩)"；`SharedCommitUsage` 是跨进程共享的提交量，逐进程相加会重复；非分页池、驱动锁定页算进"使用中"但不属于任何用户进程。三者叠加，就是"任务管理器内存加起来对不上"的剩余部分。
5. **GPU 共享内存（WDDM）**：任务管理器的"共享 GPU 内存"是借系统 RAM 的显存，会计入分配进程的提交/工作集，但不计入"专用 GPU 内存"。别把两者相加当显存。

### 3.2 口径定义（照这个做，不要再自创）

| 展示项 | 精确定义 | 公式 / 字段 | 数据源 |
|---|---|---|---|
| 物理内存使用中 | 已用物理内存 | `TotalPhys - AvailPhys` | `GlobalMemoryStatusEx`（`ullAvailPhys` = standby + free + zero 三个链表之和，官方定义） |
| 物理内存占用率 | 已用 / 总物理 | 上式 / `TotalPhys` | 同上 |
| 提交（Commit） | 系统已提交页 | `CommitTotal * PageSize` / `CommitLimit * PageSize` | `GetPerformanceInfo` |
| 进程内存（主） | 私有工作集 | `PrivateWorkingSetSize` | `GetProcessMemoryInfo` + `PROCESS_MEMORY_COUNTERS_EX2` |
| 进程内存（副） | 私有提交 | `PrivateUsage`（= `PagefileUsage`） | 同上 |
| 进程共享提交 | 共享提交量（只做提示） | `SharedCommitUsage` | 同上 |
| 系统 CPU（主） | 时间口径利用率 | `1 - ΔIdle / (ΔKernel + ΔUser)` | `GetSystemTimes`（**kernel 时间包含 idle**，这是官方文档明确的坑） |
| 每逻辑核 CPU | 时间口径 | `1 - ΔIdle_i / (ΔKernel_i + ΔUser_i)` | `NtQuerySystemInformation(SystemProcessorPerformanceInformation)` |
| 系统 CPU（任务管理器同款，可选） | Utility 口径 | 直接读计数器，可 >100% | PDH `\Processor Information(_Total)\% Processor Utility` |
| 进程 CPU（占总容量） | 归一化 | `Δ(Kernel+User) / (Δt × N_logical) × 100` | `GetProcessTimes` 两次采样 |
| 进程 CPU（占单核，可选） | 单核口径 | `Δ(Kernel+User) / Δt × 100` | 同上 |
| GPU 引擎利用率 | **按引擎** | 每个实例的 `Utilization Percentage` | PDH `\GPU Engine(<instance>)\Utilization Percentage` |
| GPU 总体（自定义） | 同一适配器下 3D 引擎取 max | `max(util_3D_engine_i)` | 同上 |
| 显存（适配器） | 专用显存已用 / 预算 | `Dedicated Usage` 或 DXGI `CurrentUsage/Budget` | PDH `GPU Adapter Memory`（以本机枚举为准）/ `IDXGIAdapter3::QueryVideoMemoryInfo` |
| 磁盘吞吐 | 字节/秒 | PDH rate | `\PhysicalDisk(_Total)\Disk Read/Write Bytes/sec` |
| 网络吞吐 | 字节/秒 | 各接口求和 | `GetIfTable2`（64 位计数器，最省） |
| 每核频率 | 当前 MHz | `CurrentMhz` | `CallNtPowerInformation(ProcessorInformation)` |

**四句话回答任务里的四个问题**：
1. **物理内存用 Total−Available 还是 Committed？** → 主指标用 `TotalPhys − ullAvailPhys`（与"使用中"同义）；Committed 单独一栏，绝不参与物理内存百分比。
2. **进程内存用 Private Working Set 还是 Working Set？** → 主显示 **Private Working Set**（`PrivateWorkingSetSize`）；Working Set 只适合看"这个进程总共摸过多少物理页"，不能排序、不能加总；需要"未来可能占用"再看 Private Commit。
3. **CPU 用哪个计数器？** → 主显示用**时间口径**（`GetSystemTimes` / 每核 class 8），语义稳定、可解释；若要和任务管理器对齐，另开一栏 Utility（PDH），并标注"可 >100%，含睿频折算"。
4. **GPU 用 PDH `\GPU Engine` 求和还是 D3DKMT？** → **都不求和**。PDH 是受支持路径，但每个实例是"某进程在某引擎上的忙时占比"，多引擎并发时求和会 >100% 且重复计数；正确做法是**按引擎展示，总体取 3D 引擎（或所有引擎）最大值并标注口径**。D3DKMT 微软文档写的是 "Reserved for system use. Do not use in your driver."，不适合做产品依赖（详见 §3.4）。

### 3.3 API 对照表（推荐来源 / 成本 / 权限 / 坑）

| 数据 | 首选 | 备选 | 采样成本（量级） | 权限 | 主要坑 |
|---|---|---|---|---|---|
| 系统 CPU 总量 | `GetSystemTimes` | PDH `% Processor Time` | 一次 syscall，µs 级 | 无 | kernel 含 idle；>64 逻辑处理器只返回当前 processor group |
| 每逻辑核 CPU | `NtQuerySystemInformation(SystemProcessorPerformanceInformation)` | PDH `\Processor Information(*)\% Processor Time` | 一次 syscall，µs 级 | 无 | `NtQuery*` 文档声明"可能变更"，需动态加载 `ntdll` |
| 主频 | `CallNtPowerInformation(ProcessorInformation)` | PDH `% Processor Performance` | 一次调用 | 无 | 结构体不在 WinNT.h（官方文档要求自行定义） |
| 进程 CPU 时间 | `GetProcessTimes` 增量 | `NtQuerySystemInformation(SystemProcessInformation)` | 每进程一次 syscall，N 个进程毫秒级 | `PROCESS_QUERY_LIMITED_INFORMATION` 即可 | 公开结构体把 KernelTime/UserTime 藏在 Reserved 区，硬解析属未文档化 |
| 进程枚举 | `CreateToolhelp32Snapshot` / `EnumProcesses` | `NtQuerySystemInformation` | 毫秒级 | 无 | 进程可能在两次采样间消失；PID 会复用，必须带 CreateTime |
| 物理内存 | `GlobalMemoryStatusEx` | `GetPerformanceInfo` | µs 级 | 无 | `ullTotalPageFile` 是"系统或当前进程较小者"，不是系统提交上限；要提交上限用 `CommitLimit` |
| 提交量 | `GetPerformanceInfo` | PDH `\Memory\Committed Bytes` | µs 级 | 无 | 字段单位是**页**，要乘 `PageSize`；`SystemCache` 是 standby + system working set，别和"缓存"混 |
| 进程内存 | `GetProcessMemoryInfo` + `PROCESS_MEMORY_COUNTERS_EX2` | `NtQuerySystemInformation`（WorkingSetPrivateSize） | 每进程一次，µs~ms | 进程句柄查询权限 | EX2 的 `PrivateWorkingSetSize` 要求 Win10 22H2/Win11 22H2 + 2023-09 更新；老系统要退回 EX（无私有工作集）或 QueryWorkingSetEx |
| GPU 利用率 | PDH `\GPU Engine` | ETW（GPUView 路线） | 枚举实例 + 每引擎一次采样；**实例会随进程生灭变化** | 无 | 实例名形如 `pid_1234_engtype_3D_0`，由驱动定义，**必须枚举，不能拼**；不能求和；双显卡要按 LUID 分开；WMI 的 `Win32_PerfFormattedData_GPUPerformanceCounters_GPUEngine` 在部分机器上恒 0 |
| GPU 每进程 | 同上，按 `pid_` 前缀过滤 | D3DKMT（不推荐） | 同上，实例多时较重 | 无 | 进程退出后实例消失，PDH 会返回 `PDH_INVALID_DATA`，要容错 |
| 显存 | DXGI `IDXGIAdapter3::QueryVideoMemoryInfo`（进程预算/用量） | PDH `GPU Adapter Memory`（适配器级） | COM 调用，µs 级 | 无 | DXGI 返回值是"调用进程"的预算，不是全卡；WDDM 的"共享 GPU 内存"不是显存 |
| 磁盘 IO | PDH `\PhysicalDisk` / `\LogicalDisk` | `DeviceIoControl(IOCTL_DISK_PERFORMANCE)` | 一次 collect，ms 级 | 本地无 | 计数器损坏时需 `lodctr /R` 重建；NVMe 上 PhysicalDisk 与 LogicalDisk 口径不同 |
| 网络 | `GetIfTable2`（iphlpapi） | PDH `\Network Interface` | µs~ms | 无 | 虚拟网卡（VPN/Hyper-V/WSL）会重复计数，按 `IF_TYPE`/`OperStatus` 过滤 |
| 温度/风扇/功耗 | NVIDIA：NVML（`nvml-wrapper` 0.13.0） | LHM sidecar（.NET，需管理员） | NVML 调用 µs~ms | 部分传感器需管理员 | AMD 610M 没有 NVML；LHM 需要 .NET 运行时 + 内核驱动（PawnIO），与"极轻量常驻"冲突；WMI 热区通常只有 1 个且常不支持 |
| 句柄/线程数 | `GetPerformanceInfo` / `GetProcessHandleCount` | `NtQuerySystemInformation` | µs 级 | 无 | 可选指标，不建议挤进 200px 条 |

**已验证的关键文档**：
- `PROCESS_MEMORY_COUNTERS_EX2`（PrivateWorkingSetSize / SharedCommitUsage / PagefileUsage=commit）：https://learn.microsoft.com/en-us/windows/win32/api/psapi/ns-psapi-process_memory_counters_ex2
- `MEMORYSTATUSEX`（`ullAvailPhys` = standby+free+zero；`ullTotalPageFile` 的"较小者"语义）：https://learn.microsoft.com/en-us/windows/win32/api/sysinfoapi/ns-sysinfoapi-memorystatusex
- `PERFORMANCE_INFORMATION`（CommitTotal/CommitLimit/PhysicalAvailable 单位是页）：https://learn.microsoft.com/en-us/windows/win32/api/psapi/ns-psapi-performance_information
- `GetSystemTimes`（kernel 含 idle；多处理器求和）：https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getsystemtimes
- `GetProcessTimes`（100ns；多核可超过墙钟）：https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocesstimes
- `NtQuerySystemInformation`（含 SystemProcessInformation、SystemProcessorPerformanceInformation、Win11 新增 SystemBasicProcessInformation 26100.4770+）：https://learn.microsoft.com/en-us/windows/win32/api/winternl/nf-winternl-ntquerysysteminformation
- `CallNtPowerInformation`（ProcessorInformation）：https://learn.microsoft.com/en-us/windows/win32/api/powerbase/nf-powerbase-callntpowerinformation
- `PROCESSOR_POWER_INFORMATION`：https://learn.microsoft.com/en-us/windows/win32/power/processor-power-information-str
- 任务管理器 CPU = Processor Utility 的官方说明：https://learn.microsoft.com/en-us/troubleshoot/windows-client/performance/cpu-usage-exceeds-100

### 3.4 GPU 专项：PDH `\GPU Engine` vs D3DKMT vs DXGI

**(a) PDH `\GPU Engine` —— 推荐，但必须按引擎解释**
- 实例命名由 OS/驱动决定，形如 `pid_<PID>_engtype_<3D|Copy|VideoDecode|...>_...`；**要用 `PdhEnumObjectItems` 枚举后拼路径**，硬编码 `\GPU Engine(PID#0)` 必然失败（微软 Q&A 实例：https://learn.microsoft.com/en-ie/answers/questions/5641645/how-to-get-the-special-process-gpu-usage-with-the）。
- 每个实例的 `Utilization Percentage` = 该引擎在采样窗口内的忙时占比。**多个引擎可以同时忙**（3D 100% + Copy 60%），求和 = 160% 是"引擎忙时总和"，不是"GPU 总体利用率"。
- 已知历史行为：Win10 上任务管理器的"GPU 总利用率"被用户观察到**跟着 3D 引擎走**，当负载落在 Graphics_1/Copy 引擎时总利用率严重偏低（微软 Q&A：https://learn.microsoft.com/zh-cn/answers/questions/4179182/windows-gpu-bug）。这说明"GPU 总体"本身没有唯一物理定义，连微软的 UI 也只是一个近似。
- **结论**：仪表盘上写清楚是哪个引擎（例如"GPU 3D"），总体数字取 `max` 并标注"引擎峰值"。不要显示一个来源不明的"GPU 总利用率"。
- 双显卡：实例名里带 LUID，`\GPU Engine` 会把 iGPU 和 dGPU 的引擎都列出来；**按 LUID 分组**，分别显示 4080 Laptop 与 610M，绝不跨适配器相加。

**(b) D3DKMTQueryStatistics —— 不作为产品依赖**
- 微软文档只有一句话："Reserved for system use. Do not use in your driver."（https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/d3dkmthk/nf-d3dkmthk-d3dkmtquerystatistics）。结构体 ABI、查询类型、权限语义都不在公开契约里，Windows 版本升级可能变。
- GPUView/WPA 这类工具能用，是因为它们和驱动/内核一起演进、并且接受"解析器跟着系统升级"。一个常驻仪表盘不值得背这个维护成本。
- 若将来确实需要"每进程精确 GPU 时间"，优先考虑 ETW（Microsoft-Windows-DxgKrnl）离线/实时消费，而不是 D3DKMT。

**(c) DXGI `QueryVideoMemoryInfo` —— 显存用这个**
- 官方文档：https://learn.microsoft.com/en-us/windows/win32/api/dxgi1_4/nf-dxgi1_4-idxgiadapter3-queryvideomemoryinfo
- 返回当前进程在 Local/NonLocal 段上的 `Budget / CurrentUsage / AvailableReservation`。适合做"本进程/本卡显存预算"；要"整卡专用显存已用"，用 PDH `GPU Adapter Memory` 的 `Dedicated Usage`（集合名以本机 `Get-Counter -ListSet 'GPU*'` 为准，不同驱动可能缺项）。
- 注意：任务管理器的"共享 GPU 内存"是 WDDM 从系统 RAM 借的，不是显存，别加进 VRAM 分子。

### 3.5 采样架构与成本预算（可直接照做）

```
线程模型（1 个采集线程即可，不需要 async runtime）：
  loop:
    t0 = QueryPerformanceCounter()
    sample_fast()      // 1Hz: GetSystemTimes, 每核 class 8, GlobalMemoryStatusEx,
                       //      GetPerformanceInfo, GetIfTable2, PDH collect(disk, gpu)
    if now - last_proc >= 2s: sample_processes()   // Top-N + 进程 CPU/内存
    publish(snapshot)  // 双缓冲/ArcSwap，UI 线程只读，不阻塞
    sleep_until(t0 + 1s)
```

要点：
1. **第一次采样只做基线，不出数**。所有 rate/百分比都需要两次采样，首帧显示 "—"。
2. **进程身份用 (PID, CreateTime)**，不要只用 PID；`NtQuerySystemInformation` 的新 `SequenceNumber` 也能防 PID 复用（26100.4770+，本机 26300 满足）。
3. **PDH 初始化一次，热路径只 `PdhCollectQueryData`**。GPU Engine 实例会随进程生灭，新增实例要 `PdhAddCounter`；实例消失后 `PdhGetFormattedCounterValue` 返回 `PDH_INVALID_DATA`，当成"该引擎空闲/消失"处理即可。
4. **不要 WMI**：`Win32_PerfFormattedData_*` 走 CIM provider，单次查询几十~几百 ms 且可能被 provider 卡住；只适合一次性硬件信息（主板/BIOS），不进 1Hz 循环。
5. **不要让采集线程抢 CPU**：`SetThreadPriority(THREAD_PRIORITY_BELOW_NORMAL)`，1Hz 的抖动对仪表盘无意义，对游戏帧率有意义。
6. **成本量级（工程经验，需在目标机用 ETW/`QueryPerformanceCounter` 实测）**：单个 Win32 计数调用 µs 级；一次完整进程快照（300 进程）ms 级；PDH 首次 `PdhAddCounter`/枚举实例可达数十~数百 ms（冷启动一次性），不要在 UI 帧里做。
7. **降级策略**：GPU 计数器不可用（远程桌面、虚拟机、老驱动）时隐藏 GPU 区块，不要显示 0%；温度/功耗不可用时同理。

### 3.6 推荐落地方案（v1）

| 层 | 选型 | 说明 |
|---|---|---|
| 语言/工具链 | Rust + `rustup update`（≥1.95）+ 现有 MSVC 14.41 | 不需要装 VS 工作负载 |
| 窗口/渲染 | eframe 0.38，先 glow 后 A/B wgpu | 透明 + 无边框 + 置顶 + 穿透 |
| CPU | `GetSystemTimes` + 每核 `SystemProcessorPerformanceInformation` | 时间口径；可选 PDH Utility 作"任务管理器同款" |
| 内存 | `GlobalMemoryStatusEx` + `GetPerformanceInfo` | 物理与提交分栏 |
| 进程 Top-N | `CreateToolhelp32Snapshot` + `GetProcessTimes` + `GetProcessMemoryInfo(EX2)` | Private Working Set 排序；2s 一次；带 CreateTime 防 PID 复用 |
| GPU | PDH `\GPU Engine`（按 LUID 分组、按引擎取 max）+ DXGI 显存 | 不求和；不依赖 D3DKMT |
| 磁盘/网络 | PDH PhysicalDisk；`GetIfTable2` | 过滤虚拟网卡 |
| 温度/风扇/功耗 | v1 不做；需要时 NVIDIA 用 NVML，其他走 LHM sidecar 并明确要求管理员 | 不把内核驱动塞进常驻进程 |
| 可选交叉验证 | `sysinfo` 0.40.5 仅作开发期对照 | 其口径封装不透明，不作为最终展示来源 |

### 3.7 本机实测交叉验证（Lead 实测，2026-12-03，3×1s 采样均值）

这组数字正好把 §3.1 的机理全部对上，建议直接拿去当 UI 验收用例：

| 指标 | 实测值 | 口径 | 关键解读 |
|---|---:|---|---|
| 物理内存总量 | 31,959 MB | `ullTotalPhys` | — |
| 物理已用 | 18,523 MB | Total − Available | 物理使用率 **57.96%** |
| 各进程工作集合计 | 20,476 MB | Σ `WorkingSetSize` | 比物理已用还多 **1,953 MB**（+10.5%）→ 共享页被重复计数的直接证据 |
| 各进程私有提交合计 | 21,196 MB | Σ `PrivateUsage` | 只统计到用户进程；与系统提交差 7,933 MB |
| 系统已提交 | 29,129 MB | `CommitTotal` | 提交率 **75.43%**（29,129 / 38,615） |
| 提交上限 | 38,615 MB | `CommitLimit` | 提交可远超物理总量（29,129 vs 31,959） |
| `% Processor Time` | 10.48% | 时间口径（忙时占比） | 仪表盘主指标应取这个 |
| `% Processor Utility` | 15.52% | 任务管理器同款（频率/性能状态归一） | 轻载下已是时间口径的 **1.48×**；重载/睿频可 >100% |

三条可直接写进设计的结论：
1. **"内存占用"必须分两栏**：物理使用率 58% 与提交率 75% 在同一时刻相差 17 个百分点。只显示一个百分比，无论选哪个都会被另一半用户质疑；两个都显示，并把"提交"标成"含页面文件承诺"。
2. **进程榜只能用私有工作集**：工作集合计（20,476）已经大于物理已用（18,523），任何"进程内存加到 20GB 但系统只用 18GB"的展示都是自相矛盾。私有提交合计（21,196）同样不等于系统提交（29,129），因为内核/会话/共享部分不归属于用户进程。
3. **CPU 两个口径同时存在且都不是 bug**：轻载 10.48% vs 15.52% 说明 Utility 在低负载就已经偏移；如果 UI 同时给两个数，必须写清标签（"时间口径" / "任务管理器口径"），否则就是自找"你抄错了吧"的反馈。

---

## 4. 三个最大的坑（与投喂给 Lead 的版本一致）

1. **工具链版本（本机已实测踩中）**：cargo 1.82 不认识 edition 2024（需要 ≥1.85），Lead 实测 eframe 三轮全部因此失败；而 egui 0.38 的 MSRV 是 1.95。结论：直接 `rustup update stable`，不要尝试降级依赖绕过。好在 MSVC 链接器是齐的（`E:\MSVC\MSVC`），不需要装 VS 工作负载。
2. **"GPU 总利用率"不存在**：PDH 的 `\GPU Engine` 是"每进程×每引擎"的忙时占比，求和会 >100% 且重复计数；任务管理器自己也只是跟着某个引擎走。产品上必须定义并标注口径（建议："GPU 3D 引擎利用率"，总体取 max），否则永远会被用户质疑"不准"。
3. **口径混用**：物理内存（Total−Available）、提交（Commit）、私有工作集（Private WS）、工作集（WS）是四个不同的量；一旦把"进程内存加总"或"Commit"当"内存占用"，就会出现"进程加起来 40GB，系统只用 16GB"或"内存用了 120%"。按 §3.2 的表固定口径，UI 上把"提交"单独放。

---

## 5. 未核实 / 待 spike 清单（诚实交代）

| 项 | 状态 | 建议验证方式 |
|---|---|---|
| iced / slint / gpui / floem / winit+wgpu 的体积、内存、冷启动 | **未查到**可比公开数据 | 各写一个 1440×200 空窗 + 1Hz 数字的 demo，统一 release profile 实测 |
| slint 透明窗口 + 点击穿透在 Windows 的实际行为 | **未核实**（语言层只有 always-on-top/no-frame，透明要绕 winit/Win32） | 1 天 spike：`slint_borderless_windows` + winit 访问 |
| iced 的 CJK 回退质量 | **未核实** | 同一段中文 + 数字混排，对比 egui |
| eframe glow vs wgpu 在双显卡透明窗上的功耗/选卡 | **未核实** | 分别跑 30 分钟，看 `nvidia-smi` 是否有本进程、任务管理器 GPU 引擎、`powercfg /energy` |
| PDH GPU 计数器在 4080 Laptop + 610M 上的实例命名/可用性 | **未核实** | 本机 `Get-Counter -ListSet 'GPU*'` + `PdhEnumObjectItems` 打印全部实例 |
| AMD 610M 的温度/功耗 | **未查到**公开 API 路径 | 需要 AMD ADLX SDK；v1 不做 |
| 任务管理器进程"内存"列 = 私有工作集的官方文档 | 微软**未公开**实现，业界一致观察 | 用 Process Explorer 的 Private Bytes/Working Set 对照 API 值 |
| egui 0.38 `system_fonts` 在中文下的字重/行高 | **未实测** | 渲染"内存/处理器/温度"等中文 + 数字，检查基线对齐 |

---

## 6. 引用汇总

**框架 / 版本**
- crates.io API：`https://crates.io/api/v1/crates/{egui,eframe,iced,slint,gpui,floem,tauri,winit,wgpu,windows,sysinfo,nvml-wrapper,egui_plot}`
- egui ViewportCommand：https://docs.rs/egui/latest/egui/viewport/enum.ViewportCommand.html
- eframe 0.38 features（默认含 wgpu/system_fonts）：https://crates.io/crates/eframe/0.38.0
- egui 内置字体（无 CJK）：https://github.com/emilk/egui/tree/main/crates/epaint_default_fonts/fonts
- egui 系统字体回退：https://crates.io/crates/egui_system_font_provider
- iced window Settings：https://docs.rs/iced/latest/iced/window/struct.Settings.html
- iced window 模块：https://docs.rs/iced/latest/iced/window/index.html
- Slint Window 属性：https://github.com/slint-ui/slint/blob/e9c1ca2/docs/astro/src/content/docs/reference/window/window.mdx
- Slint Rust Window API：https://docs.rs/slint/latest/slint/struct.Window.html
- winit WindowAttributes：https://docs.rs/winit/latest/winit/window/struct.WindowAttributes.html
- gpui 版本/稳定性 ADR：https://github.com/logical-works-inc/logicalworks-crates/blob/main/docs/adr/0073-gpui-builds-from-zed-main-until-it-ships.md
- 社区实测（egui 2.1MB/28MB/110ms，Tauri 3.8MB/84MB/460ms，Win32 0.8MB/18MB/80ms）：https://blog.csdn.net/weixin_31240035/article/details/170711083
- egui_plot（图表生态）：https://crates.io/crates/egui_plot
- slint_borderless_windows（Slint 无边框社区方案）：https://crates.io/crates/slint_borderless_windows

**Windows 指标**
- PROCESS_MEMORY_COUNTERS_EX2：https://learn.microsoft.com/en-us/windows/win32/api/psapi/ns-psapi-process_memory_counters_ex2
- MEMORYSTATUSEX：https://learn.microsoft.com/en-us/windows/win32/api/sysinfoapi/ns-sysinfoapi-memorystatusex
- PERFORMANCE_INFORMATION：https://learn.microsoft.com/en-us/windows/win32/api/psapi/ns-psapi-performance_information
- GetSystemTimes：https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getsystemtimes
- GetProcessTimes：https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocesstimes
- NtQuerySystemInformation：https://learn.microsoft.com/en-us/windows/win32/api/winternl/nf-winternl-ntquerysysteminformation
- CallNtPowerInformation：https://learn.microsoft.com/en-us/windows/win32/api/powerbase/nf-powerbase-callntpowerinformation
- PROCESSOR_POWER_INFORMATION：https://learn.microsoft.com/en-us/windows/win32/power/processor-power-information-str
- 任务管理器 CPU = Processor Utility（KB 3200459）：https://learn.microsoft.com/en-us/troubleshoot/windows-client/performance/cpu-usage-exceeds-100
- CPU 口径差异 Q&A：https://learn.microsoft.com/en-ca/answers/questions/6084126/discrepancy-in-cpu-utilization-between-windows-tas
- 任务管理器 41% 聚合 stale 案例：https://learn.microsoft.com/en-my/answers/questions/6020071/task-manager-shows-41-cpu-utilization-while-all-16
- GPU Engine 实例必须枚举：https://learn.microsoft.com/en-ie/answers/questions/5641645/how-to-get-the-special-process-gpu-usage-with-the
- 任务管理器 GPU 总利用率跟 3D 引擎的观察：https://learn.microsoft.com/zh-cn/answers/questions/4179182/windows-gpu-bug
- D3DKMTQueryStatistics（"Reserved for system use"）：https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/d3dkmthk/nf-d3dkmthk-d3dkmtquerystatistics
- IDXGIAdapter3::QueryVideoMemoryInfo：https://learn.microsoft.com/en-us/windows/win32/api/dxgi1_4/nf-dxgi1_4-idxgiadapter3-queryvideomemoryinfo
- LibreHardwareMonitor（需管理员；.NET；MPL 2.0）：https://github.com/LibreHardwareMonitor/LibreHardwareMonitor
- LHM 最新版 v0.9.6（2026-02，已用 PawnIO 模块）：https://github.com/LibreHardwareMonitor/LibreHardwareMonitor/releases
- 扩展窗口样式（WS_EX_LAYERED/TRANSPARENT/TOPMOST/NOACTIVATE）：https://learn.microsoft.com/en-us/windows/win32/winmsg/extended-window-styles
