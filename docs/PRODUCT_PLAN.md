# VIGIL · 守望 —— 竖屏顶部系统状态条

> 产品调研 / 技术选型 / 设计定稿（与 [`DEV_PLAN.md`](DEV_PLAN.md) 配套执行）
>
> 版本 v1.1 · 2026-12-03 · 状态：设计已确认 · 环境：Windows 11 26300 / Ryzen 9 7945HX / RTX 4080 Laptop + AMD 610M / 竖屏 1440×2560

---

## 阅读路线

| 你的身份 | 请你读 | 预计 |
|---|---|---|
| 想拍板"值不值得做" | §0 一页纸 + §1 问题定义 + §11 里程碑 | 5 min |
| 要动手写代码 | §4 功能 + §5 指标契约 + §7 选型 + §8 架构 + §10 落地 | 25 min |
| 要做视觉 | §6 视觉规范 + `design/mockup.html` + `research/03-visual-ux.md` | 15 min |
| 要验收/测试 | §3.3 成功指标 + §12 测试 + §13 风险 | 10 min |

**目录**：§0 摘要 ｜ §1 问题定义 ｜ §2 调研摘要 ｜ §3 产品定义 ｜ §4 功能设计 ｜ §5 指标口径 ｜ §6 视觉规范 ｜ §7 技术选型 ｜ §8 架构 ｜ §9 性能 ｜ §10 工程落地 ｜ §11 里程碑 ｜ §12 测试 ｜ §13 风险 ｜ §14 附录 ｜ §15 待拍板

---

## 0. 一页纸结论（TL;DR）

| 维度 | 结论 |
|---|---|
| **做什么** | 一条固定在竖屏显示器顶部的**横向窄条**（目标 1440×200 物理像素），默认以 **AppBar 模式预留顶部工作区**（不遮挡最大化窗口，也支持 Overlay 点击穿透模式），常驻显示 CPU / 内存 / GPU / 网络 / 磁盘 + Top 进程（接入温度桥后自动显示 TEMP 块）。 |
| **语言** | **Rust**。本机已有 `rustc 1.82`（需先升至 ≥1.95）与 MSVC 14.41（`E:\MSVC\MSVC`）；选 Rust 是出于常驻多线程内存安全、无运行时单 exe 分发、以及 `windows-rs` + `serde/toml` 的开发效率。 |
| **GUI** | **eframe / egui + glow 优先验证（S1/S2 Spike），不达标则直切 `windows-rs` + Direct2D/DirectWrite**。主条为实色不透明窗口（无需透明 swapchain）；右键菜单用原生 `TrackPopupMenuW`，口径解释浮层（含 32 核热力图）用独立弹出窗口，避免被 200 px 主窗裁剪。 |
| **采集** | **`NtQuerySystemInformation`（单核时间 + 全部进程，单次 syscall 免权限）+ PDH 通配符数组 + `GetIfTable2`**；绕开 WMI 延迟；NVML 仅在独显活跃时按需读取，**绝不唤醒休眠态 RTX 4080**。 |
| **准确性** | 不跟任务管理器抢同一口径，而是**把口径显式化**：MEM 主数字显示物理已用 %，L3 条形显示"已提交 / 提交上限"两段压力条，进程榜按**进程名聚合的私有工作集**排序，并在独立浮层里解释差值来源。 |
| **性能预算** | 常驻 RSS ≤ 45 MB（Direct2D 路线 ≤ 20 MB）、CPU ≤ 0.3 %（单核 @1 Hz）、exe ≤ 10 MB、冷启 ≤ 600 ms；**主数字与条形 1 Hz 硬切零补间**，真正做到常驻 1 fps、空闲 GPU 0 %、隐藏/锁屏/息屏时挂起采样。 |
| **工程量与并行** | **≈ 14 人日**（M0~M5），详细的多 Agent 单会话任务拆分、并发波次与文件所有权边界见 [`docs/DEV_PLAN.md`](DEV_PLAN.md)。 |
| **最大风险** | ① 温度/风扇读数需内核驱动（WinRing0 已上黑名单）→ **不内嵌驱动**，P0 默认隐藏 `TEMP` 块，P1 走可选外部桥；② 混合显卡下 OpenGL / NVML 唤醒 dGPU 与 100% DPI 小字清晰度 → 通过前置 Spike（S1/S2）验证，不达标即切 Direct2D。 |

---

## 1. 问题定义

### 1.1 实测环境（不是假设，是本机 PowerShell 实测）

| 项 | 实测值 | 对本项目的约束 |
|---|---|---|
| 竖屏 | `\\.\DISPLAY2` 1440×2560，原点 (-1440, -572)，工作区高 2512 | 条状窗口定位 `x=-1440, y=-572`，尺寸 1440×200；默认以 AppBar 预留顶部 200 px 工作区，不遮挡竖屏最大化窗口 |
| 主屏 | `\\.\DISPLAY1` 2560×1440 @ 240 Hz | 避免在主屏误创建窗口；需按设备名而非"第 2 块屏"索引 |
| 缩放 | 竖屏 100 %（per-monitor DpiValue=0） | 200 px 高度里 11 px 字号即 11 物理像素，是"能看清/看不清"的分水岭 |
| CPU | Ryzen 9 7945HX，16 核 32 线程，基频 2.5 GHz | 需要 32 格迷你热力图，且必须一次 syscall 取全核 |
| 内存 | 31.2 GB（31,959 MB 可见） | 提交上限 38.6 GB（含页面文件），口径差异会被放大到 10 GB 级 |
| GPU | RTX 4080 Laptop（独显）+ AMD 610M（核显） | 双适配器，PDH 需按 LUID 聚合；温度只能走 NVML / 外部桥 |
| 工具链 | `cargo 1.82.0` + `x86_64-pc-windows-msvc`；MSVC 14.41 **已装**于 `E:\MSVC\MSVC`（含 `cl.exe`/`link.exe`，只是不在 PATH） | 两条语言路线都通；真正阻塞是 rustc 1.82 太旧（见 ADR-001、R1） |

### 1.2 痛点一：形态不匹配

Windows 自带的入口没有一个是为"**1440×200 的超宽扁比**"设计的：

- **任务管理器**：最小窗口宽度约 300+ px，内容纵向堆叠，塞进 200 px 高度只能看到两三行；且它是个"要主动打开的窗口"，不是常驻信息层。
- **Win11 小组件 / 锁屏/桌面小组件**：卡片是方形或 2:1，横向排列会被系统边距、标题栏、拖拽区吃掉高度，做不满 1440 宽。
- **第三方 Rainmeter 皮肤**：能做出贴边条，但普遍是"圆形仪表 + 圆角卡片 + 高饱和渐变"的拟物/赛博风，与"简洁硬朗"相反；且 Rainmeter 本体是 C++/Direct2D 的老引擎，皮肤是 INI + Lua，布局能力受限于"皮肤"模型，做渐变细线和等宽数字对齐很别扭。
- 结果：用户想要的是**一根信息带**，而系统给的是**一堆窗口**。

> 设计含义：本项目本质是"**一个窗口 = 一个信息带**"，所有信息必须在 200 px 高度内横向排布完毕，任何纵向滚动/展开都是失败设计。

### 1.3 痛点二：数值口径不可信（本项目最有价值的差异化）

在本机 3 次 1 秒采样，同一台机器、同一时刻：

| 指标 | 实测 | 说明 |
|---|---|---|
| `\Processor Information(_Total)\% Processor Time` | **10.48 %** | 时间片占比，物理意义上的"忙" |
| `\Processor Information(_Total)\% Processor Utility` | **15.52 %** | 频率折算后的"产能占用"，**任务管理器用的就是它** |
| 两者相差 | **+4.9 个百分点（相对虚高 48 %）** | 笔记本 / 异构核 / Boost 场景下会更大 |
| 系统"已用"（Total − Available） | **18,523 MB / 58.0 %** | 任务管理器"内存"页的口径 |
| 所有进程 `WorkingSet64` 求和 | **20,476 MB** | 比"已用"多 **1,953 MB**：共享 DLL/内存被每个进程各算一次 |
| 所有进程 `Working Set - Private` 求和 | **9,643 MB** | 不含共享页，所以**远小于**系统已用（差 9.8 GB 是内核/驱动/系统缓存/共享页） |
| 所有进程 `PrivateMemorySize64` 求和 | **21,196 MB** | 与上一行又差 720 MB：私有工作集 ≠ 私有提交 |
| 系统 `Committed Bytes` | **29,129 MB / 91 % of 31.9 GB** | 真实内存压力；比"已用"多 **10.6 GB** |
| `Commit Limit` | 38,615 MB | 提交上限（物理 + 页面文件） |

**为什么会这样（三条根因）**：

1. **CPU 有两个合法口径**。`% Processor Time` = 有效时间片 / 总时间；`% Processor Utility` = 再乘当前频率相对标称基频的比例。现代 CPU 常态 Boost 到 4~5 GHz（基频 2.5 GHz），于是 Utility 可到 Time 的 2 倍；反之降频时 Utility 又会低于 Time。任务管理器选 Utility 是为了"反映实际耗电/发热产能"，但它跟"CPU 有多忙"直觉不符。
2. **内存有四个合法口径**，任务管理器同时用了其中三个，但界面上没有区分：
   - `已用 = Total − Available`（系统视角，共享页只算一次，且 Available 已扣除被压缩/待机缓存）
   - 进程 `Memory` 列 = **Private Working Set**（不含共享页，所以加起来 < 已用，常见误解）
   - `已提交` = 承诺给进程的虚拟内存（含已换出、含页面文件），可超过物理内存
   - 进程 `Private Bytes` = 私有提交（含已换出部分），合计会 > 已用
3. **采样节律不同**：任务管理器约 1 s 一次且自身开销计入；`Get-Process` 走 WMI/PDH 又有额外延迟；不同工具采样时刻错开，数字自然对不上。

> 设计含义：**"更准"不是换一个 API，而是把口径讲清楚**。我们的做法（见 §5）：
> - 主数字用 `% Processor Time`，副标注"Utility 口径 15.5 %"，并给出频率；
> - 内存主数字给"**物理已用 / 总量**"（符合用户直觉），副信息给"已提交 / 提交上限"（真实压力）与进程私有工作集合计；
> - 进程榜按**私有工作集**（Private Working Set）排序——这是"此刻真实占着物理内存"的进程；hover 再给私有提交。
> - 并在浮层里解释"为什么进程列相加 ≠ 系统已用"（共享页只算一次 + 已换出部分不在物理内存里）。

### 1.4 需求边界

**做**：

- 一个固定贴边的窗口：默认 **AppBar 模式**预留竖屏顶部工作区（最大化窗口自动避让，直接可 hover/右键），可选 **Overlay 模式**（置顶 + 点击穿透）；不抢焦点、不进任务栏 / Alt+Tab；**仅当状态条所在显示器进入全屏时自动隐藏**（主屏全屏玩游戏时副屏常驻）。
- 7 个默认核心模块（`CLOCK / CPU / MEM / GPU / NET / DISK / PROC`，接入温度桥后自动展开 `TEMP`）的"值 + 趋势 + 状态色"三件套，1 Hz 硬切刷新，秒级可读。
- 口径显式化、可配置、可解释（独立弹出浮层展示口径说明与 32 核热力图）。
- 极简 Win32 托盘图标（显示/隐藏/配置/退出 + 报错提示）、单 exe、免安装、开机自启、配置文件热重载。

**不做**（明确砍掉，避免变成全家桶）：

- ❌ 硬件控制（风扇曲线、超频、RGB）——需要内核驱动，风险收益比极差。
- ❌ 完整进程管理器（结束进程、CPU 亲和性、句柄查看）。
- ❌ 历史数据库 / 长周期报表（如需要，导出 CSV 交给你自己的 Grafana）。
- ❌ 跨平台（首版只做 Windows；架构上采集层留 trait 接口，方便以后接 Linux）。
- ❌ 托盘常驻的复杂菜单体系（只做"显示/隐藏/设置/退出"四项）。

---

## 2. 开源与竞品调研摘要

> 完整横评（16 个项目、含技术栈/体积/可借鉴点/40+ 引用）见 [`docs/research/01-oss-landscape.md`](research/01-oss-landscape.md)。
> 本节只保留**会影响我们决策**的结论，事实与推断分开标注。

### 2.1 结论一：没有现成项目能直接抄

调研覆盖 16 个项目后，**没有一个同时满足"1440×200 扁条 + 数值可信 + 极轻量"**：

- **桌面挂件派**（Rainmeter / TrafficMonitor / Sidebar Diagnostics）都是**方块或全高侧栏**，没有为 6:1~8:1 的扁比做过信息密度设计。
- 形态最接近的是 **Zebar**（Rust + WebView2，官方自称 "similar to Electron, but more lightweight"）与 **YASB**（Python + QML 状态栏）——前者正是我们要避开的 WebView 常驻，后者运行时太重。
- 结论：**形态要自己设计，工程可以借。**

### 2.2 横评速览（与决策相关的 10 个）

| 项目 | 形态 | 技术栈 | 可借鉴 | 不适合我们的点 |
|---|---|---|---|---|
| Rainmeter | 桌面挂件 | C++/Win32, GPL-2.0, 6.2k★ | **引擎/皮肤二层结构**、度量与显示解耦、皮肤即文件夹 | 通用脚本引擎是纯负担；无扁条范式 |
| TrafficMonitor | 悬浮窗 + 任务栏条 | C++/MFC, 47k★ | **标准版/Lite 版双策略**（免管理员）、字段级皮肤、间隔可调 | 温度已移出主程序且不再维护 |
| Sidebar Diagnostics | 全高侧栏 | C#/WPF .NET 4.7.2 | 指标清单完整、阈值告警、多 DPI 是经典坑 | 必须管理员 + LHM；未声明支持 Win11 |
| YASB | 顶部/底部状态栏 | Python + QML | **栏的三段分区信息架构**、主题集中定义 | Python 运行时重 |
| Zebar | 桌面 widget | Rust + WebView2 | Rust 侧窗口工程化、provider 独立 refresh | WebView2 常驻内存 |
| LibreHardwareMonitor | 传感器库 + GUI | C#, MPL-2.0 | Windows 传感器事实标准 | 部分传感器需管理员 |
| OpenHardwareMonitor | 同上前身 | C# | 历史参考 | 停滞 2 年+，1,093 open issues |
| HWiNFO | GUI + 共享内存 | 闭源 | **SHM 作为传感器总线** | 免费版 SHM 限时，需第二个常驻进程 |
| btop | 终端 TUI | C++23, Apache-2.0 | **趋势图图元、阈值配色、2 s 默认采样** | 不支持 Windows |
| sysinfo | Rust 库 | Rust, MIT | 按需采集、实例复用、采样下限 | GPU/温度覆盖不足，API 变动快 |

### 2.3 结论二：没有一家公布内存基线

调研中**没有任何项目在 README/官网给出可引用的常驻内存数字**（Rainmeter 只说 "minimal"，TrafficMonitor 只说"会更高"）。网上零散截图不可复现。

→ 因此本项目的性能数字**必须自己实测并写进 README**（协议见 §9.3），不引用任何第三方数字。

### 2.4 吸收的 6 条设计决策（每条都有出处）

| # | 决策 | 依据 |
|---|---|---|
| D1 | **不引 WebView / 不引 Python 运行时** | Zebar 官方承认 WebView 有成本；YASB/Glances 印证运行时重量 |
| D2 | **温度/风扇做成可选外部桥，默认关闭** | TrafficMonitor 把温度剥离且停止维护；LHM 需管理员；HWiNFO 免费版限时 |
| D3 | **信息密度靠"对齐"而不是"多"** | btop/bottom 的等宽槽位排版是"耐看"的关键 |
| D4 | **刷新分级 + 数值变化才重绘** | btop 默认 2 s、nvitop 默认 2 s、sysinfo 有最小更新间隔 |
| D5 | **布局外置（TOML）+ 固定槽位 + tabular 数字** | Rainmeter/TrafficMonitor/btop 都证明"布局外置"是生命线 |
| D6 | **免管理员、便携单 exe、内置 `--dump-json` 自证** | TrafficMonitor 的 Lite 版是主推；Glances 的 JSON 输出思路 |

---

## 3. 产品定义

### 3.1 一句话定位

> **一块 1440×200 的常驻指标条：开机就在，眼睛一抬就知道机器状态。**

不是"监控软件"，是**桌面上的一个信息层**；不做完整仪表盘，只做"一眼可读的机器心电图"。

### 3.2 目标场景（决定信息优先级）

| 场景 | 用户在这一刻想问什么 | 对应设计决策 |
|---|---|---|
| 白天写代码 / 开会 | "我卡是不是因为内存爆了？" | CPU、内存必须放最左，视觉权重最高 |
| 编译 / 跑模型 | "温度多少、有没有降频？" | CPU 频率 + Utility 口径常驻，hover 浮层展示 32 核热力图；GPU 温度/功耗在独显活跃时显示 |
| 下载 / 虚拟机 / 远程（本机装有 ToDesk 虚拟显示器） | "网速、磁盘是不是瓶颈？" | 网络、磁盘用速率 + 链路/忙时双读数 |
| 玩游戏 / 全屏看片 | "主屏全屏时副屏要能看状态，副屏全屏时别挡画面" | 按目标显示器检测全屏（主屏全屏不隐藏副屏条；仅竖屏自身全屏才隐藏） |
| 深夜挂机 | "别刺眼、别烧屏" | 近黑底、低亮度模式、无大面积纯白/高饱和 |

### 3.3 成功指标（可测量，作为验收基线）

| 类别 | 指标 | 目标值 | 测量方式 |
|---|---|---|---|
| 轻量 | 常驻内存 RSS | ≤ 45 MB | 任务管理器 / `Get-Process` 运行 1 h 采样 |
| 轻量 | CPU 占用（平均） | ≤ 0.3 %（单核折算） | `\Process(*)\% Processor Time` 自身进程 |
| 轻量 | 空闲 GPU 占用 | 0 %（无动画时不重绘） | `\GPU Engine(*)\Utilization` 自身进程 |
| 轻量 | 分发包体积 | ≤ 10 MB（单 exe，无运行时） | release 产物 |
| 轻量 | 冷启动到首帧 | ≤ 600 ms | `QueryPerformanceCounter` 打点 |
| 准确 | 与原生 PDH 读数偏差 | ≤ 1 %（同一采样时刻） | 单元测试 + 对拍脚本 |
| 准确 | 三种内存口径可区分 | UI 上必须能看出"已用 ≠ 已提交 ≠ 私有合计" | 设计评审 |
| 稳定 | 连续 72 h | 无崩溃，RSS 漂移 < 5 % | soak 脚本 |
| 稳定 | 焦点/输入干扰 | 打字、游戏、切窗口时焦点不被抢 | 手工验证清单 |
| 可读 | 主数字字号 | ≥ 40 px（1 m 距离可读，字高约 29 px） | 设计规范 |
| 可读 | 8 项指标扫读时间 | ≤ 3 s | 5 人可用性快测 |

### 3.4 与现有方案的位置关系

| 维度 | 任务管理器 | Rainmeter + 皮肤 | 本项目 |
|---|---|---|---|
| 形态 | 独立窗口，最小尺寸大 | 桌面挂件，可贴边 | **固定贴边信息带，为扁比而生** |
| 高度占用 | 纵向堆叠 | 可控但受皮肤模型限制 | **200 px 一次性排完** |
| 口径 | 混用且不解释 | 各皮肤自己算，质量参差 | **口径显式化 + UI 解释** |
| 视觉 | 系统风 | 拟物/赛博重装饰 | **简洁硬朗，信息密度靠对齐** |
| 性能 | 自身开销明显 | 引擎较重 | **单 exe，空闲 0 重绘** |
| 可配置 | 低 | 高（但学习成本高） | **中：一套布局 + token 覆盖** |

---

## 4. 功能设计

### 4.1 P0 · 窗口层能力（这是产品能不能用的地基）

| # | 需求 | 验收标准 | 实现要点 |
|---|---|---|---|
| W1 | 无边框 / 无标题栏 / 无系统阴影 | 截图上无任何系统装饰像素；主条为实色不透明矩形（无需每像素透明 swapchain） | `WS_POPUP`、`with_decorations(false)`、`DWMWA_NCRENDERING_POLICY`；淡入淡出仅用 `WS_EX_LAYERED` + `LWA_ALPHA` |
| W2 | **双定位模式：AppBar（默认） / Overlay（可选）** | AppBar 模式下竖屏最大化窗口自动从 `y=-572+200` 开始，永不遮挡标题栏/标签页；Overlay 模式下保持 `HWND_TOPMOST` 置顶（低频 1/10 周期自愈） | AppBar：`SHAppBarMessage`（`ABM_NEW` / `ABM_QUERYPOS` / `ABM_SETPOS` / `ABM_REMOVE`）；Overlay：`HWND_TOPMOST` |
| W3 | 不抢焦点 | 点击条上的空白处，前台窗口焦点不变 | `WS_EX_NOACTIVATE`；不调用 `SetForegroundWindow` |
| W4 | 不进任务栏 / Alt+Tab | 任务栏无图标，Alt+Tab 列表无它 | `WS_EX_TOOLWINDOW` + `with_taskbar(false)` |
| W5 | 点击穿透（Overlay 默认开 / AppBar 默认关） | Overlay 穿透态下鼠标可穿透；按热键切到可交互态后顶边 1 px 常亮青色指示，按 `Esc` 或闲置 10 s 自动恢复穿透 | 仅切换 `WS_EX_TRANSPARENT` 一位，不重建窗口 |
| W6 | **按目标显示器全屏自动隐藏 + 不可见暂停采样** | 仅状态条所在显示器（`DISPLAY2`）进入全屏/无边框全屏时 1 s 内隐藏，主屏全屏玩游戏时副屏常驻；隐藏/锁屏/息屏时挂起采样线程 | 检测前台窗口的 `MonitorFromWindow` == 状态条所在 `HMONITOR` 且覆盖整屏；监听 `WM_WTSSESSION_CHANGE` / 电源显示状态 |
| W7 | 指定显示器 + 顶部对齐 | 配置写 `DISPLAY2`，重启后仍落在 1440×2560 那块屏的顶部 | `EnumDisplayMonitors` + `GetMonitorInfoW` 按设备名匹配，不用"第 N 块" |
| W8 | Per-Monitor DPI v2 | 100%/125%/150% 缩放下不模糊、不发虚 | 应用清单声明 + `SetProcessDpiAwarenessContext` |
| W9 | 多屏热插拔 | 插拔显示器/改分辨率后 2 s 内自动重新定位（AppBar 重新 `ABM_SETPOS`） | 处理 `WM_DISPLAYCHANGE` 与 AppBar 回调 `ABN_POSCHANGED` |
| W10 | 睡眠唤醒恢复 | 唤醒后 3 s 内恢复刷新，不出现速率尖峰 | 处理 `WM_POWERBROADCAST`，重置差分基线并丢弃首帧 |
| W11 | 单实例 | 重复启动只把已有窗口唤起/提示，不新开进程 | 命名互斥体 **`Local\VigilStrip`**（单用户会话，无 `Global\` 权限坑） |
| W12 | 开机自启 | 设置项开关写 `HKCU\...\Run`，路径带引号 | 不需要管理员权限 |
| W13 | 优雅退出 | 托盘菜单/快捷键退出后注销 AppBar（`ABM_REMOVE`）、移除托盘图标、无残留进程 | Drop 顺序 + 事件循环收尾 + `PanicHook` 兜底注销 AppBar |
| W14 | **极简 Win32 托盘图标** | 托盘显示 16×16/32×32 单色图标；右键提供显示/隐藏、切换模式、打开配置、重载配置、退出；配置报错时弹气泡 | 原生 `Shell_NotifyIconW`，零额外重量级依赖 |
| W15 | **独立弹出层（不被 200 px 裁剪）** | hover 口径浮层（含 CPU 32 核热力图）与右键菜单均完整显示在状态条下方，不被主窗口边界截断 | 右键用原生 `TrackPopupMenuW`；hover 浮层用独立无边框 `WS_EX_NOACTIVATE` 弹出窗口（定位在条底下方 `y = strip_bottom + 4`） |

### 4.2 P0 · 指标模块（默认 7 块；接入温度桥自动展开第 8 块 `TEMP`）

| 块 | 主读数 | 副读数 | 图形与 Y 轴规则 | 状态色触发 |
|---|---|---|---|---|
| **CLOCK** | `HH:MM`（44 px 等宽） | 日期 / 主机名 / 已运行时长 | 无 | 无 |
| **CPU** | 总占用 %（1 位小数，`Processor Time`） | 实时频率 GHz · Utility % | 4 px 条 + 60 s 火花线（固定 0~100%）；**32 格单核热力图放进 CPU hover 独立浮层** | >70 % 琥珀，>90 % 危险 |
| **MEM** | 物理已用 %（1 位小数） | `已用/总量 GB · 提交 GB` | **两段式提交条（已提交 / 提交上限：私有提交亮色 + 共享/系统暗色）** + 60 s 火花线（固定 0~100%） | >80 % 琥珀，>92 % 危险 |
| **GPU** | **3D 引擎利用率 %**（同卡同引擎跨 PID 求和后跨引擎取 max） | 显存 GB · 温度/功耗（仅独显活跃时查 NVML，休眠显示 `SLEEP`） | 4 px 条 + 60 s 火花线（固定 0~100%） | >85 % 琥珀，>97 % 危险 |
| **NET** | ↓ 纯数字速率（**单位 `KB/s` / `MB/s` / `GB/s` 上移至 L1 标签行右侧**防溢出） | `↑ 速率 · 链路/宽带 %` | 4 px 条（按物理链路或配置 `bandwidth_mbps` 归一化）+ 60 s 火花线（带地板动态上限 `0..max(1 MB/s, 1.2×max)`） | 达上限 80 % 琥珀 |
| **DISK** | **忙时 %**（整数，`% Disk Time`） | `读+写 MB/s · Q 队列长度` | 4 px 条 + 60 s 火花线（固定 0~100%） | 忙 >90 % 持续 3 s 琥珀 |
| **TEMP** *(按需)* | CPU 封装温度 °C（**P0 默认隐藏不占槽，接入 LHM/HWiNFO 桥且有读数时自动出现**） | GPU 温度 / 风扇 RPM | 4 px 条 + 60 s 火花线（固定 30~100°C） | >80 °C 琥珀，>92 °C 危险 |
| **PROC** | Top 5 进程（**默认按进程名聚合且隐藏 `.exe`**，如 `Code (12)` / 私有工作集 / CPU %） | `私有WS 合计 · 系统已用` 差值 | 5 行等宽三列表格，表头与标签均 ≥ AA 对比度 | 单进程/组 >2 GB 高亮 |

> **克制的取舍**：首版不加"电池/电压/主板温度/网络延迟/天气"等，任何新增块都必须能回答"用户在这一刻会因此做决定吗"。

### 4.3 P0 · 交互与快捷键

| 操作 | 行为 | 备注 |
|---|---|---|
| `Ctrl+Alt+D` | Overlay 模式下切换"点击穿透 ↔ 可交互" | 全局热键 `RegisterHotKey`（`[hotkeys]` 可自定义，冲突不崩溃并托盘提示）；可交互态期间**顶边 1 px 边框常亮青色**，按 `Esc` 或闲置 10 s 自动恢复穿透 |
| `Ctrl+Alt+H` | 隐藏 / 显示（同步挂起/恢复采样） | 隐藏后热键仍生效；AppBar 模式下隐藏时临时释放工作区 |
| `Ctrl+Alt+Q` | 退出 | 与托盘菜单一致，安全注销 AppBar |
| 悬停指标块（AppBar 直接生效 / Overlay 可交互态生效） | 描边高亮 + 200 ms 后在状态条下方弹出**独立 HWND 浮层**解释口径 | 不受 200 px 窗口高度裁剪；CPU 浮层内嵌 32 核迷你热力图 |
| 右键（主条或托盘图标） | 原生 Win32 菜单：模式切换（AppBar/Overlay）/ 主题 / 布局 / 开机自启 / 打开配置 / 重载 / 关于 / 退出 | 使用 `TrackPopupMenuW`，不被 200 px 裁剪 |
| 双击 CLOCK | 打开"关于"面板 | 防误触，不做其他双击行为 |

### 4.4 P0 · 配置与数据持久化

- 单文件 `config.toml`，位于 `%APPDATA%\Vigil\config.toml`，首次运行生成带注释的默认文件。
- 支持 `--config <path>` 覆盖；文件保存后 300 ms 内热重载（`notify` crate），解析失败**保留旧配置**并在日志/托盘提示，绝不崩溃。
- 不写注册表（除开机自启那一项）、不落数据库；历史曲线只在内存环形缓冲区（60 s / 1 Hz = 60 点/指标）。

### 4.5 P1 / P2 路线（首版不做，但架构要留口子）

| 优先级 | 功能 | 预留方式 |
|---|---|---|
| P1 | 主题（暗/更暗/琥珀单色/高对比） | 全部颜色走 token，`theme.toml` 覆盖 |
| P1 | 布局预设（精简 4 块 / 全套 8 块 / 仅时钟+CPU+内存） | 块序列由配置数组驱动 |
| P1 | 温度/风扇外部桥 | 采集层 `TempProvider` trait，实现见 §5.7 |
| P1 | 告警（阈值 → 视觉脉冲 + 可选 Windows 通知） | `[alerts]` 段已定义 schema |
| P1 | 导出 CSV（按小时滚动） | 独立线程，环形缓冲 → 磁盘，不影响 UI |
| P2 | 远程聚合（一台条上显示两台机器） | 采集层抽象成 `MetricSource`，允许 UDP/HTTP 源 |
| P2 | 屏幕保护式"极简模式"（只留数字，无图形） | 主题的一种 |
| P2 | 多语言 | 文案集中在 `i18n.rs`，首版中文 + 英文 |

### 4.6 信息架构：1440×200 里到底放什么

**P0 默认 7 块布局（无 CPU 温度源时自动收拢，呼吸感更优）**：

```
┌────────┬───────┬───────┬───────┬───────┬───────┬──────────────────┐
│ CLOCK  │  CPU  │  MEM  │  GPU  │  NET  │ DISK  │ PROCESSES        │
│ 160px  │ 140px │ 140px │ 140px │ 140px │ 140px │ 460px            │
└────────┴───────┴───────┴───────┴───────┴───────┴──────────────────┘
水平：24 边距 + (160 + 140×5 + 460 = 1320) + 6×12 间隙(72) + 24 边距 = 1440 整
```

**接入外部温度桥后的 8 块布局（`TEMP` 自动展开）**：

```
┌────────┬──────┬──────┬──────┬──────┬──────┬──────┬────────────────┐
│ CLOCK  │ CPU  │ MEM  │ GPU  │ NET  │ DISK │ TEMP │ PROCESSES      │
│ 160px  │ 124  │ 124  │ 124  │ 124  │ 124  │ 112  │ 416px          │
└────────┴──────┴──────┴──────┴──────┴──────┴──────┴────────────────┘
水平：24 边距 + (160 + 124×5 + 112 + 416 = 1308) + 7×12 间隙(84) + 24 边距 = 1440 整
```

**每个指标块的纵向 5 行节奏（200 px 内）**：

| 行 | y 区间 | 内容 | 字号/样式 |
|---|---|---|---|
| L1 标签 | 18–30 | `CPU` / `MEM` 大写，字距 +0.08em；**速率类（如 `NET`）右侧对齐放自适应单位 `MB/s`** | 12 px，`text/label`（`#7A8288`） |
| L2 主数字 | 34–86 | `42.7` + 小号 `%`（`NET` 纯数字无尾缀防溢出） | 40 px 等宽粗体，tabular，1 Hz 硬切 |
| L3 条形 | 92–96 | 4 px 硬边条，无圆角（`MEM` 为两段提交条） | 语义色填充，1 Hz 硬切 |
| L4 火花线 | 102–142 | 60 s 历史，1 px 线宽，末端 2×2 实心点；**百分比固定 0~100%，温度 30~100°C，速率带地板动态上限** | 强调色 60 % 透明 |
| L5 副信息 | 152–166 | `3.9GHz · U 61%` | 11~12 px，`text/secondary` |
| 分隔 | 全高 24–176 | 1 px 竖线 + 上下 6 px 断口（"开槽"感） | `#17191C` |

> 为什么是"标签在上、数字在中、副信息在下"：扁条里视线是水平扫的，主数字必须落在同一条水平基线上（L2），这样所有指标块能形成一条"数字带"，扫读速度最快；32 核热力图不强塞进这 200 px 纵向槽位，而放在 CPU hover 独立浮层中完整呈现。

---

## 5. 指标口径与准确性设计（本产品的核心章节）

> 结论先行：**"更准"不是换一个 API，而是三件事——用单次系统调用拿全量数据减少采样错位、把差分算法写死并单测、把口径标注在 UI 上不让用户猜。**

### 5.1 先复现"不准"：三个内存、两个 CPU

本机实测脚本（PowerShell，可直接跑）：

```powershell
# CPU 两个口径：任务管理器用 Processor Utility，物理"忙不忙"看 Processor Time
Get-Counter -Counter @(
  '\Processor Information(_Total)\% Processor Time',
  '\Processor Information(_Total)\% Processor Utility'
) -SampleInterval 1 -MaxSamples 3

# 内存四档
$os = Get-CimInstance Win32_OperatingSystem
$used = ($os.TotalVisibleMemorySize - $os.FreePhysicalMemory)/1KB      # 系统"已用"
$ws   = (Get-Process | Measure-Object WorkingSet64 -Sum).Sum/1MB        # 工作集求和
$priv = (Get-Process | Measure-Object PrivateMemorySize64 -Sum).Sum/1MB # 私有提交求和
$cmt  = (Get-CimInstance Win32_PerfRawData_PerfOS_Memory).CommittedBytes/1MB
"{0:N0} / {1:N0} / {2:N0} / {3:N0}" -f $used, $ws, $priv, $cmt
```

实测输出（2026-12-03，本机）：`18,523 / 20,476 / 21,196 / 29,129` MB——同一个"内存"，四个数字，最大相差 **10.6 GB**。

### 5.2 指标契约表（开发按此实现，测试按此对拍）

| # | UI 名称 | 数据源 | 计算公式 | 单位/精度 | 周期 | 降级策略 |
|---|---|---|---|---|---|---|
| M1 | CPU 占用 | `GetSystemTimes`（或每核 `NtQuerySystemInformation` class 8） | `100 × (1 − ΔIdle/Δ(Kernel+User))`；**Kernel 已含 Idle** | % / 1 位 | 1 Hz | PDH `% Processor Time` |
| M2 | CPU Utility | PDH `\Processor Information(_Total)\% Processor Utility` | 原值（允许 >100%） | % / 1 位 | 1 Hz | 隐藏（不编造） |
| M3 | CPU 实时频率 | PDH `Processor Frequency` × `% Processor Performance` | `BaseFreqMHz × (PerfPct / 100) / 1000`（`Processor Frequency` 自身仅为静态基频） | GHz / 1 位 | 1 Hz | 标称基频并置灰 |
| M4 | 单核占用 ×N | 同 M1，逐 `PROCESSOR_PERF_INFORMATION` | 每核同上（在 CPU hover 独立浮层绘制 32 格热力图） | % / 整数 | 1 Hz | 按实际逻辑核数渲染 |
| M5 | 物理已用 | `GlobalMemoryStatusEx` | `(ullTotalPhys − ullAvailPhys)/ullTotalPhys` | % / 1 位 + GB | 1 Hz | — |
| M6 | 已提交 | `GetPerformanceInfo` 的 `CommitTotal / CommitLimit` | `×PageSize/1GB`（驱动 MEM L3 两段条形） | GB/GB + % | 1 Hz | 用 `\Memory\Committed Bytes` |
| M7 | 可用内存 | `GlobalMemoryStatusEx.ullAvailPhys` | 原值 | GB / 1 位 | 1 Hz | — |
| M8 | GPU 3D 引擎利用率 | PDH 通配符 `\GPU Engine(*)\Utilization Percentage` + `PdhGetFormattedCounterArrayW` | **两级聚合**：① 按 `(LUID, phys, eng, engtype)` 跨 PID 求和并 clamp 100%；② 跨引擎取 `max`（绝不跨引擎求和） | % / 整数 | 1 Hz | 隐藏该块（不显示 0 %） |
| M9 | 显存占用 | PDH `\GPU Adapter Memory(*)\Dedicated Usage` 按 LUID（或 DXGI 预算参考） | 专用显存已用 / 总专用显存（绝不加 Shared） | GB / 1 位 + % | 1 Hz | 隐藏副读数 |
| M10 | GPU 温度/功耗 | NVML（动态加载 `nvml.dll`） | **防唤醒策略**：默认仅当 PDH 显示独显有活跃负载时轮询，休眠显示 `SLEEP`（可配置 `always/off`） | °C / W | 2 s | 隐藏副读数 |
| M11 | 网络速率 | `GetIfTable2` 差分 + `GetBestInterfaceEx` 选主出口（支持 `[net].interface` 手动指定，兼容代理 TUN） | `Δ(InOctets)/Δt`；单位放 L1 标签行右侧 | 自适应 KB/MB/GB/s | 1 Hz | PDH `\Network Interface(*)` |
| M12 | 链路/宽带利用率 | `GetIfTable2` 链路速率或 `[net].bandwidth_mbps` 配置上限 | `速率 / 基准带宽` | % / 整数 | 1 Hz | 隐藏 |
| M13 | 磁盘吞吐（副读数） | PDH `\PhysicalDisk(_Total)\Disk Read/Write Bytes/sec` | 读+写 | MB/s / 1 位 | 1 Hz | `IOCTL_DISK_PERFORMANCE` |
| M14 | 磁盘忙时（主读数） | PDH `\PhysicalDisk(_Total)\% Disk Time` + `Current Disk Queue Length` | 原值（截断 0~100） | % / 整数 | 1 Hz | 隐藏 |
| M15 | CPU 温度（按需块） | 外部桥（LHM / HWiNFO，见 §5.7） | 原值；无源时整块隐藏不占槽 | °C / 整数 | 2 s | 隐藏整块 |
| M16 | 进程 Top5 | **主路径：`NtQuerySystemInformation(SystemProcessInformation)`**（1 次 syscall、免权限覆盖 `MemCompression`/系统进程） | **按 `WorkingSetPrivateSize` 排序**；默认按进程名聚合（隐藏 `.exe`），可切单 PID；CPU 用 `Δ(Kernel+User)/(Δt×N核)`；身份键 `(PID, CreateTime)` | MB / % | 2 s | 降级 Toolhelp32 + `GetProcessMemoryInfo(EX2)` |
| M17 | 时钟/运行时长 | `GetLocalTime` / `GetTickCount64` | 原值 | `HH:MM` / `Nd Nh` | 1 Hz | — |

**统一约束**：

- 所有速率类指标用 **`u64` 差分 + 溢出保护**（`if cur >= prev { cur - prev } else { 0 }`），并且**第一帧永远丢弃**（没有基线）。
- 时间基准用 `QueryPerformanceCounter`，不用 `SystemTime`（睡眠会跳变）。
- 采样在**一个专用线程**（`THREAD_PRIORITY_BELOW_NORMAL`）里顺序执行，单轮预算 ≤ 5 ms；慢指标（进程表、温度）降频到 2 s；**状态条隐藏 / 锁屏 / 息屏时自动挂起采样线程**，恢复时重置基线。
- 任何单个计数器失败只影响该指标，**不得 panic、不得中断整轮采样**。
- `GetSystemTimes` 的 `KernelTime` **已经包含 `IdleTime`**，分母必须是 `ΔKernel + ΔUser`，写成 `ΔUser+ΔKernel+ΔIdle` 会得出错误结果（官方文档明确的坑）。
- `% Processor Utility` **可以超过 100 %**（睿频折算），UI 要允许三位数，不要当异常截断。

### 5.3 CPU：为什么主数字用 Processor Time，而不是任务管理器那个

| 口径 | 含义 | 优点 | 缺点 |
|---|---|---|---|
| `% Processor Time` | 有效时间片 / 总时间 | 与"CPU 有多忙"直觉一致，跨机器可比 | 不反映频率，降频时看起来"很忙" |
| `% Processor Utility` | 再按频率折算的"产能" | 接近功耗/发热感受，任务管理器采用 | 本机实测虚高 **48 %**，异构核/Boost 下更失真 |

**决定**：主数字 = `Processor Time`；副读数同时给出 `Utility` 与频率 GHz。两个数都在屏幕上，用户不必再怀疑"到底哪个是真的"。hover 浮层写一句话：*"主数字=时间片占比；U=按频率折算的任务管理器口径，两者不同源。"*

### 5.4 内存：把"三个数"摆在一起，并解释差值

**UI 表达**（MEM 块）：

- 主数字：**物理已用 %**（与任务管理器一致，符合用户既有心智）
- 主数字下方小字：`18.5 / 32.0 GB`
- L3 条形：**按"已提交 / 提交上限"** 画（承诺内存才是真实压力），内部分两段——`私有提交` 亮色、`共享/系统` 暗色
- L5 副信息：`提交 29.1/38.6 GB` + `私有合计 21.2 GB`
- hover 浮层：

  > **同一时刻的四个"内存"（本机实测）**：
  > - 系统已用 **18.5 GB** = Total − Available（共享页只算一次）
  > - 进程私有工作集合计 **9.6 GB**（不含共享页，所以远小于已用）
  > - 进程工作集合计 **20.5 GB**（共享页被每个进程重复计数，所以大于已用）
  > - 已提交 **29.1 GB**（含已换出到页面文件的部分，可以远超物理内存）
  >
  > **没有一个数字是错的，只是含义不同**。任务管理器把其中几档混在一页且不标注，你才会觉得"对不上"。

**这样做的收益**：用户第一次能理解"为什么我加起来的进程内存比系统显示的多"，这正是原痛点。

### 5.5 GPU：没有"总利用率"这个东西，必须两级聚合 + 防独显唤醒

这是本次调研与复审最重要的两个纠正：

- `\GPU Engine(*)\Utilization Percentage` 的实例名由 OS/驱动决定（形如 `pid_1234_luid_0x..._phys_0_eng_0_engtype_3D`）。不要每轮调用 `PdhEnumObjectItems` 手动增删计数器（高进程数下耗时 10~50 ms，击穿 5 ms 预算）；**改用通配符计数器 + `PdhGetFormattedCounterArrayW`** 一次性拉取全部当前活跃实例。
- 每个实例的语义是"**某进程在某张卡的某个物理引擎上的忙时占比**"。因此必须执行**两级聚合**：
  1. **同引擎跨 PID 求和**：按 `(LUID, phys, eng, engtype)` 分组，把同引擎上不同进程（PID）的利用率相加并 clamp 到 100 %（若直接取单实例 max，两个进程各占 3D 40 % 时会漏报为 40 % 而非 80 %）；
  2. **跨引擎取 `max`**：同一张卡上的不同引擎（3D 100 % + Copy 60 %）**绝不求和**，取 `max`（或默认主显 `engtype_3D`），hover 浮层展开各引擎（3D / Copy / VideoDecode）。
- **按 LUID 分组**，绝不跨适配器相加；双卡时显示当前活跃卡（利用率更高者），hover 列出 RTX 4080 Laptop 与 AMD 610M 各自的值。
- 显存用 `\GPU Adapter Memory(*)\Dedicated Usage`；**不加 `Shared Usage`**（那是 WDDM 从系统 RAM 借的，不是显存）。
- **不依赖 `D3DKMTQueryStatistics`**：微软文档只有一句 "Reserved for system use"，ABI 无契约。
- **NVML 防唤醒策略（双显卡笔记本关键）**：在 MSHybrid / Optimus 笔记本上，每 2 s 轮询 `nvml.dll` 会持续唤醒处于 D3cold 休眠态的 RTX 4080（空耗 15~30 W）。因此默认 `nvml_policy = "on_active"`——先通过 PDH 确认 RTX 4080 活跃（利用率 > 0 % 或专用显存显著变化）后再查 NVML 温度/功耗；独显休眠时副读数显示 `SLEEP`，绝不为了读温度把独显叫醒。AMD 核显不查 NVML。
- 计数器不可用（远程桌面/虚拟机/老驱动）时**隐藏整块**，不显示假的 0 %。

### 5.6 网络：主出口识别、代理兼容与量程归一化

- 主出口通过 **`GetBestInterfaceEx`**（查询公网目标路由）结合 `GetIfTable2` 自动识别，过滤 `OperStatus != IfOperStatusUp`、`Loopback`、`Hyper-V`、`WSL`、`ToDesk Virtual Display` 等无关接口。
- **兼容代理（Clash/Mihomo TUN、WireGuard、Tailscale）**：在 `config.toml` 提供 `[net].interface = "auto" | "<适配器名>"` 允许用户手动锁定物理网卡或 TUN 网卡，避免代理分流导致速率显示异常。
- **进度条归一化基准**：千兆/2.5G 网卡按物理链路算日常进度条永远只有 1~2 %，提供 `[net].bandwidth_mbps`（如填 `300` 表示 300 Mbps 宽带上限；留 `0` 则回退物理链路速率）。
- **单位自适应**：`<1 MB/s` 显示 `KB/s`；`≥1 MB/s` 显示 `MB/s`；`≥1 GB/s` 显示 `GB/s`，**单位放在 L1 标签行右侧**，L2 仅留纯数字防溢出。

### 5.7 温度：明确"不做内核驱动"，走降级链

| 层级 | 方案 | 成本 | 风险 | 采用 |
|---|---|---|---|---|
| ① | 读取本机已运行的 **LibreHardwareMonitor** 暴露的 WMI（`root\LibreHardwareMonitor`）或 Web 端点 | 极低（HTTP/WMI 客户端） | 需用户自行装 LHM | ✅ P1 首选 |
| ② | **HWiNFO** 的 Shared Memory 支持（HWiNFO 勾选 Shared Memory Support） | 低（读共享内存结构体） | 需用户开选项，结构体版本耦合 | ✅ P1 备选 |
| ③ | `MSAcpi_ThermalZoneTemperature`（WMI） | 低 | 绝大多数消费级主板/笔记本**返回不支持** | ⚠️ 试一次，失败即弃 |
| ④ | NVML 读 GPU 温度 | 低 | 只有 NVIDIA GPU 温度，拿不到 CPU | ✅ P0 可用 |
| ⑤ | 自研/内嵌 **WinRing0** 系驱动读 MSR | 高 | **已被微软列入易受攻击驱动黑名单**，触发 Defender、需 PPL/签名，安全风险大 | ❌ 明确不做 |
| ⑥ | 都没有 | — | — | 显示 `--`，不报错、不弹窗 |

> 设计立场：一个"桌面小条"不值得为温度读数往内核里塞驱动。宁可少一个数，也不要给用户装一个会被杀软拦、需要管理员权限、还会随 Windows 更新失效的东西。

### 5.8 异常与降级矩阵

| 情况 | 行为 | 用户可见表现 |
|---|---|---|
| 计数器不存在（如无独显） | 该块隐藏，写一条 info 日志 | 布局自动收拢，不留空槽 |
| 权限不足（部分进程 CPU 读不到） | 用 0 占位并标记 | 进程行末尾标 `·` 提示 |
| 单轮采样超时（> 20 ms） | 本轮结果丢弃，沿用上次 | 数字角标显示 `STALE` 微标记 |
| 超过 15 s 无更新 | 整条置灰 40 % 不透明度 | 明显但不吓人 |
| 睡眠唤醒 | 重置所有差分基线，丢弃第一帧 | 不出现 99999 % 尖峰 |
| 配置解析失败 | 保留旧配置 | 托盘气泡提示一次 |
| DPI / 分辨率变化 | 重算布局，字号按 DPI 取整 | 不重影、不模糊 |

### 5.9 对拍验证（怎么证明我们比任务管理器准）

1. **单元测试**：把原始计数器样例（固定在 `tests/fixtures/*.json`）喂给计算函数，断言输出。覆盖：首帧、计数器回绕、零时间差、32 核不等长。
2. **对拍脚本**：`scripts/parity.ps1` 同时调用本程序 CLI 模式（`vigil --dump-json`）与原生 `Get-Counter`，同一秒采样 100 次，计算相对误差，CI 阈值 1 %。
3. **口径回归**：用 `Windows Performance Recorder` 抓 30 s 的 ETL，和我们的曲线叠图，人工确认拐点一致（一次性验证，进文档）。

---

## 6. 视觉与交互规范

> 完整规范、参考来源与色板推导见 [`docs/research/03-visual-ux.md`](research/03-visual-ux.md)；可运行的视觉稿见 [`design/mockup.html`](../design/mockup.html)，渲染预览 [`design/mockup.png`](../design/mockup.png)。本节是**可直接写进代码的 token 表**（已合并视觉调研的 10 项修正）。

### 6.1 三条设计原则

1. **信息带，不是卡片墙**——所有指标共享同一条主数字基线，靠"对齐"而不是"边框/圆角/阴影"分区。
2. **硬边优先**——0~2 px 圆角、1 px 描边、直角刻度。发光线只用于"危险"，不用于装饰。
3. **静止即默认**——画面 99 % 时间不动；只有数值跳变、告警、指针划过时有动效。

### 6.2 栅格与布局

- 基准单位 **8 px**；所有 y 坐标是 8 的倍数（18/34/92/102/152 中仅主数字行取 34 以压紧行距）。
- 外边距 24 px（左/右），上 16 / 下 16。
- 块间距 12 px；块内左对齐，标签与数字左边缘对齐。
- 分隔线：1 px 竖线，顶部 24 px、底部 24 px 留断口（"开槽"），颜色 `#17191C`。

### 6.3 色彩 token

| Token | HEX | 用途 |
|---|---|---|
| `bg/base` | `#07080A` | 条底（不透明；不做毛玻璃，省 GPU、避免糊字） |
| `bg/raise` | `#0C0E11` | 浮层/菜单底 |
| `line/hair` | `#17191C` | 分隔线、网格 |
| `text/primary` | `#E8ECEF` | 主数字 |
| `text/secondary` | `#9AA3AA` | 副读数、单位（7.8:1） |
| `text/label` | `#7A8288` | 标签（12 px 大写，字距 +0.08em；5.1:1，满足 AA） |
| `accent/cyan` | `#22D3EE` | 主强调（柱、火花线、时钟冒号） |
| `accent/warn` | `#F5A524` | 琥珀：>70 % / 温度 >80 °C |
| `accent/danger` | `#FF5A3C` | 朱红：>90 % / 温度 >92 °C（纯红在 protanopia 下偏黑，改用 vermilion） |
| `accent/magenta` | `#F472B6` | **仅辅助序列**（NET 上行、第二块 GPU），禁止当告警色 |
| `state/ok` | `#3DDC97` | 极少量使用（如网络正常、电压稳定） |
| `grid/faint` | `#FFFFFF08` | 可选 8 px 点阵底纹（可关） |

**用色纪律**：

- 一条里高饱和色面积 **≤ 8 %**；主数字默认是近白，只有越界才染色（数字 + 条同步换色）。
- 不用纯红 `#FF0000`、不用纯青 `#00FFFF`（LCD 上会晕边）；不用渐变填充条。
- 色盲友好：正常/警告/危险不仅靠色相区分，**同时改变条形填充纹理与边缘标记**（实心 / 斜线 / 实心+3 px 左边缘）。

### 6.4 字体与字号

| 角色 | 字体栈 | 字号/字重 | 备注 |
|---|---|---|---|
| 主数字 | `JetBrains Mono` → `IBM Plex Mono` → `Consolas` | 40 px / 600 | **必须 tabular figures**；124 px 块宽下 42 px 会挤掉单位 |
| 单位 | 同主数字 | 14 px / 500 | 与主数字底对齐，颜色 `text/secondary` |
| 标签 | `HarmonyOS Sans SC` → `Microsoft YaHei UI` → `Noto Sans SC` | 12 px / 500，大写，letter-spacing 0.08em | 11 px 在 0.7 m 视距下约 8.8 arcmin，低于舒适阈值 |
| 副读数 | 同标签字体 | 11 px / 400 | `text/secondary` |
| 进程名 | 同标签字体 | 12 px / 400 | 中英混排按视觉宽度截断 |

> 落地要点：`egui` 自带字体无中文，需在启动时注册字体（见 §8.6）；等宽数字建议直接内嵌 **JetBrains Mono 子集**（SIL OFL 1.1，可商用、可内嵌），中文回落系统字体，避免分发包多 5~10 MB。

### 6.5 组件规格

| 组件 | 规格 |
|---|---|
| 主数字 | 左对齐；**1 Hz 直接硬切更新（零补间插值）**，**位数不变时只换字符不位移**；严禁对文字加 `text-shadow` / blur（高 DPI 糊字） |
| 4 px 条 | 直角；轨道 `#14161A`；**1 Hz 直接更新（零补间）**；`MEM` 为两段式提交条（私有提交亮色 + 共享/系统暗色）；越界不整条闪烁，改为"实心 + 3 px 左边缘 + 1 px 边框呼吸" |
| 火花线 | 60 点，1 px 线宽，`accent` 60 % 透明度；末点 2×2 实心点；**不填充面积**；Y 轴：百分比固定 `0..100%`，温度固定 `30..100°C`，速率带地板动态上限 `0..max(1 MB/s, 1.2×max)` |
| 32 格核热力图 | **移至 CPU hover 独立浮层**（不挤占主条 200 px 高度）；2 行 × 16 列（32 线程）；每格 6×12 px，间隔 2 px；颜色按 5 档（`#14161A`→cyan→amber→danger） |
| 进程行 | 3 列：名（**默认按进程名聚合且隐藏 `.exe`**，如 `Code (12)`，按视觉宽度截断）、内存（右对齐）、CPU %（右对齐）；行高 22 px；无斑马纹；表头 `NAME/MEM/CPU` 与 `私有工作集` 标签对比度均 ≥ AA（`text/label` `#7A8288`） |
| 独立浮层 | 独立无边框 `WS_EX_NOACTIVATE` 弹出窗口（定位在状态条正下方 `y = strip_bottom + 4`，不被 200 px 裁剪），260~320 px 宽，`bg/raise`，1 px `line/hair` 边框，8 px 内边距，无阴影 |
| 托盘图标 | 保留极简 Win32 托盘（`Shell_NotifyIconW`），16×16 单色线稿（三段竖条），高 DPI 提供 32×32 |

### 6.6 动效（坚持 1 fps 常驻原则）

| 场景 | 时长 | 曲线 | 说明 |
|---|---|---|---|
| **数值与条形更新** | **0 ms（硬切）** | — | **取消 120/180 ms 补间插值**，避免每秒触发 60+ fps 连续重绘，确保常驻 1 fps、空闲 GPU 0 % |
| 块高亮（hover） | 120 ms | `linear`（仅改透明度） | 仅交互时触发 |
| 独立浮层出现 / 消失 | 120 / 80 ms | `easeOut` | 仅 hover 时触发 |
| 全屏自动隐藏 / 恢复 | 150 ms | `linear`（`LWA_ALPHA`） | 仅所在屏全屏切换时触发 |
| 危险脉冲 | 1200 ms 周期，透明度 100 %↔55 % | `sine` | 只动 1 px 边框/左边缘，10 s 后转静默染色 |

> 核心原则：常态 1 Hz 采样 → 重绘 1 帧 → 立即休眠（`request_repaint_after` / 定时器驱动）。常态绝对不启动 60 fps 补间循环，否则会击穿轻快目标。

### 6.7 可读性硬指标

| 项 | 标准 | 原因 |
|---|---|---|
| 主数字字号 | ≥ 40 px（1440 宽屏，视觉字高 ≈29 px） | 竖屏通常距离 60~80 cm，斜视也要可读 |
| 最小字号 | 11 px @100 % DPI；@125 % 时按比例放大到 14 px | 100 % 下 10 px 中文会糊成灰块 |
| 对比度 | 主文字对底 ≥ 12:1；次要文字 ≥ 4.5:1 | WCAG AA 起步，暗环境取更高 |
| 描边 | 只用 1 px，且不与文字重叠 | 2 px 以上在 4K 竖屏上会显得笨重 |
| 辉光 | 仅危险态，模糊半径 ≤ 6 px | 大半径辉光在高 DPI 下会糊掉字边 |
| 底纹 | 点阵间距 8 px，透明度 ≤ 4 % | 超过 6 % 会干扰细支线读取 |

### 6.8 三个布局预案（以 `design/mockup.html` 为唯一基准）

```
A. 全量版（默认）   CLOCK | CPU | MEM | GPU | NET | DISK | PROC×5（接通温度桥后自动展开 TEMP 为 8 块）
B. 极简版（CALM）  CLOCK | CPU | MEM | GPU | PROC×3               （56 px 超大主数字，留白 35%）
C. 数字流版（AMBIENT）仅一行超大数字带：CPU 42.7% · MEM 58.0% · GPU 97% · NET 12.4 MB/s · CLOCK
```

> 注：早期调研文档 `03-visual-ux.md` §5 中的 *Flight Deck* / *Dot Ledger* 为探索期概念稿，已统一收束为 `design/mockup.html` 中的 B 极简版与 C 数字流版。

---

## 7. 技术选型（ADR：架构决策记录）

### 7.0 决策总览

| ADR | 决策 | 一句话理由 |
|---|---|---|
| ADR-001 | 语言：**Rust** | 常驻多线程内存安全 + `windows-rs` 直调 Win32 + 单 exe 与 serde/toml 生态（MSVC 14.41 仅作链接器） |
| ADR-002 | GUI：**eframe/egui（glow）前置验证 + `windows-rs` Direct2D/DirectWrite 逃生舱** | S1/S2 Spike 实测 100% DPI 12 px 中文清晰度、RSS 与双显卡核显绑定，不达标立即切原生 Direct2D |
| ADR-003 | 采集：**`NtQuerySystemInformation`（主）+ PDH 通配符数组 + `GetIfTable2`** | 单次 syscall 免权限拿全进程与单核时间，绕过 WMI 与 Toolhelp32 权限限制 |
| ADR-004 | 温度：**外部桥，不内嵌内核驱动；NVML 按需不唤醒独显** | 安全与笔记本续航优先级 > 一个静态读数；P0 默认隐藏 `TEMP` 块 |
| ADR-005 | 窗口层：**默认 AppBar 预留工作区 + 可选 Overlay 穿透 + 独立弹出层** | 避免遮挡竖屏最大化窗口；主条实色不透明免透明 swapchain 坑；浮层/菜单独立弹出不被 200 px 裁剪 |
| ADR-006 | 配置：**TOML + serde + 热重载** | 人能读、能手改、能版本控制 |
| ADR-007 | 字体：**内嵌等宽数字子集 + 系统中文回落** | 包体与一致性折中 |
| ADR-008 | 图形：**全部自绘**，不引图表库 | 图表库的默认样式与"硬朗 HUD"冲突 |
| ADR-009 | 打包：**单 exe，无安装器** | 绿色软件，符合"轻快"心智 |

### ADR-001 · 语言选 Rust 而非 C++

**背景（实测约束，含一次自我纠正）**：

- 本机 `cargo 1.82.0` + `rustc 1.82.0 (x86_64-pc-windows-msvc)` 已可用，但**版本过旧**：eframe 0.38 / slint 1.19 / sysinfo 0.40 的 MSRV 都是 **1.95**；三轮构建探针全部因 `edition2024` 失败。
- **C++ 路线其实是可行的**：MSVC 14.41 已装在 `E:\MSVC\MSVC`（`cl.exe`、`link.exe` 都在），只是不在 PATH，`vcvars64.bat` 一下就能用。*（初版本文档曾断言"本机没有 C++ 编译器"，这是 PATH 造成的误判，已由调研线 B 核实并纠正。）*
- 目标产物是"常驻、单线程采样 + 1 Hz 重绘"的小程序，不需要极致底层优化。

**选项对比**：

| 维度 | Rust | C++（MSVC + Direct2D） |
|---|---|---|
| 环境就绪 | ⚠️ 已有 1.82，需升到 ≥1.95 | ✅ MSVC 14.41 已装（需 `vcvars64.bat` 或设 PATH） |
| 分发体积 | 5~10 MB（静态 CRT） | 0.5~2 MB（可用系统 DLL） |
| Win32 调用 | `windows-rs` 官方维护，PDH/`NtQuerySystemInformation` 绑定齐全 | 原生头文件，最直接 |
| 内存安全 | 编译期保证，长跑无 UAF | 自担；常驻 + 多线程采样风险更高 |
| 配置/序列化/日志生态 | serde/toml/log 一条龙 | 需自选 nlohmann/json 等，样板代码多 |
| 迭代速度 | 快 | 慢（尤其 UI 自绘） |
| 团队门槛 | 中 | 中高 |

**决策**：Rust。**注意：这里不是"因为 C++ 装不了"才选 Rust——两条路都能走**，选 Rust 的真正理由是：常驻 + 多线程采样的内存安全、单 exe 无 CRT 依赖、以及配置/序列化/日志的现成生态能把 14 人日压住。

**后果**：

- 体积比纯 C++ 大 3~8 MB，仍在"≤10 MB 单 exe"预算内，可接受。
- **必须先 `rustup update stable`（≥1.95）**：这不是可选优化，是硬前提（见 §13 风险 R1）。
- 若未来极端追求 1~2 MB 体积，可只把渲染层换成 `windows-rs + Direct2D`，采集/配置层不改（见 ADR-002 的"逃生舱"）。

### ADR-002 · GUI 选型：eframe/egui 前置验证 + Direct2D 决策闸门

**先明确这 6 条硬需求**（不满足的直接淘汰）：

1. 无边框 + 实色不透明底 + AppBar 工作区预留（默认）/ Overlay 置顶点击穿透（可选）
2. 1 Hz 硬切刷新时**不持续占 GPU**（空闲 0 %），且**绝不唤醒混合显卡笔记本的独显 RTX 4080**
3. **100% DPI 下 12 px 中文清晰锐利**，数字等宽 tabular 对齐
4. 能低成本自绘：1 px 折线、4 px 两段条、独立浮层内 32 格热力图、1 px 边框
5. 常驻内存 ≤ 45 MB，冷启 ≤ 600 ms
6. Windows 上成熟稳定，支持独立弹出浮层与原生右键菜单（不被 200 px 高度裁剪）

**横评**（版本按 2026-12 crates.io 最新：egui 0.38 / iced 0.14 / slint 1.19 / gpui 0.2.2 / floem 0.2.0 / tauri 2.13；体积与内存为社区报告量级，需 Spike 实测校准）：

| 方案 | 语言 | exe 量级 | RSS 量级 | 透明/穿透 | 自绘自由度高 | 中文字体 | 成熟度（Win） | 结论 |
|---|---|---|---|---|---|---|---|---|
| **eframe/egui（glow）** | Rust | 5~9 MB | 30~55 MB | ✅ 需补 Win32 样式 | ★★★★★ | 需注册系统字体 | 高 | ✅ **首选** |
| slint | Rust | 2~5 MB | 15~30 MB | ⚠️ 部分支持 | ★★★ | 好（内置支持） | 中高 | 备选（体积更小，但 HUD 自绘受限） |
| iced | Rust | 5~10 MB | 30~50 MB | ⚠️ 弱 | ★★★ | 好 | 中 | 次选（弹性布局写 HUD 别扭） |
| gpui | Rust | 10 MB+ | 高 | ⚠️ | ★★★★ | 好 | 低（Windows 支持较晚） | 不选 |
| tauri 2（WebView2） | Rust + HTML/CSS | 3 MB + WebView2 | 80~150 MB | ✅ | ★★★★★ | 易 | 高 | 不选（内存超预算 3 倍） |
| winit + wgpu + cosmic-text 全自研 | Rust | 3~5 MB | 25~40 MB | ✅ | ★★★★★ | 需自建布局 | 中 | 长期备选（工作量 ×2） |
| Win32 + Direct2D | C++ 或 Rust(`windows-rs`) | 0.5~2 MB | 10~20 MB | ✅ | ★★★★★ | DirectWrite 很好 | 高 | 体积冠军，但开发成本最高 |

**决策**：采用 **"eframe/egui 0.38（glow）前置验证 + `windows-rs` Direct2D/DirectWrite 决策闸门"** 策略：

- **第一阶段（Spike S1/S2，0.5 天）**：用 `eframe/egui 0.38`（显式 `glow`，关闭每像素透明 swapchain，主条为不透明实色窗）跑出 1440×200 样条，在目标机（`DISPLAY2` 100% DPI + 双显卡）上硬性实测 3 项指标：
  1. 100% DPI 下 12 px 中文字体与 1 px 细线是否锐利不发虚；
  2. 静置 5 分钟真实常驻 RSS 是否 ≤ 45 MB；
  3. 静置期间通过 `nvidia-smi` / 任务管理器确认进程**没有唤醒 RTX 4080 独显**。
- **闸门判决**：3 项全部通过则继续沿用 `eframe/egui`（开发速度最快）；**任意 1 项不达标，立即切换为 `windows-rs` + Direct2D / DirectWrite**（原生核显绑定、ClearType 顶级中文清晰度、RSS ~15 MB、exe ~1.5 MB），因为整个渲染层被严格隔离在 `ui/` 模块内，切换不影响采集、配置与平台层。
- **Gate 1 实测最终结论（2026-12-03，详见 [`SPIKE_DECISION.md`](SPIKE_DECISION.md)）**：实测触发闸门，锁定 `windows-rs + Direct2D/DirectWrite`（显式绑定核显）。

**后果 / 风险**：

- egui 默认字体**不含中文**，必须自己注册（见 §8.6），否则中文显示为方框。
- egui 的 SDF 字形图集在高 DPI 下偶有发虚，需设置 `pixels_per_point` 为精确 DPI 比例，避免非整数缩放。
- **逃生舱**：把渲染封在 `ui/` 模块，接口只有 `fn render(&mut self, &Snapshot, &Theme)`。若最终性能不达标，可把该模块换 Direct2D 而不动采集/配置层。

### ADR-003 · 采集用 PDH + NtQuerySystemInformation

| 通道 | 延迟 | 一次能拿多少 | 坑 | 用途 |
|---|---|---|---|---|
| **PDH**（`PdhOpenQuery` + `\Processor Information` 等） | 低（本地内存） | 按计数器 | 实例名要做前缀匹配；计数器可能不存在 | CPU Utility/频率/磁盘/GPU 引擎 |
| **NtQuerySystemInformation** | 极低（单 syscall） | 全部进程 + 全部核 | 非文档化 API，结构体随版本变化（用 `windows` crate 的稳定定义） | 进程表、单核时间 |
| `GetSystemTimes` | 极低 | 全局 CPU | 只有总量 | M1 的降级路径 |
| `GetPerformanceInfo` / `GlobalMemoryStatusEx` | 极低 | 内存全局 | 口径多，需明确用哪个字段 | M5~M7 |
| `GetIfTable2` | 低 | 所有网卡 | 虚拟网卡混入 | M11 |
| WMI | **100~300 ms** | 任意 | 每次查询起 COM，常驻会周期性卡顿 | ❌ 不用（温度除外，走外部桥） |

**决策**：主通道 PDH + `NtQuerySystemInformation`；WMI 完全不用；`sysinfo` crate 仅作为**测试期对拍参考**，不进生产依赖（它的口径与我们定义的不同，且可能引入额外分配）。

### ADR-004 · 温度走外部桥

见 §5.7。决策：**不内嵌、不加载、不分发任何内核驱动**；P0 只做 NVML（GPU 温度），P1 做 LHM WMI / HWiNFO 共享内存两个可选适配器。

### ADR-005 · 窗口层：AppBar 默认 + Overlay 可选 + 独立弹出层

窗口层不依赖透明交换链，而是用原生 Win32 样式精准控制：

```rust
// 窗口创建后拿到 HWND
use windows::Win32::UI::WindowsAndMessaging::*;

// 1) 通用样式：不进 Alt+Tab / 任务栏、点击不抢焦点、无阴影
let cur = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
let mut ex = cur | WS_EX_TOOLWINDOW.0 as isize | WS_EX_NOACTIVATE.0 as isize;
// 2) Overlay 模式下叠加点击穿透（WS_EX_LAYERED + WS_EX_TRANSPARENT，不启每像素透明 swapchain）
if mode == WindowMode::Overlay {
    ex |= WS_EX_LAYERED.0 as isize | WS_EX_TRANSPARENT.0 as isize;
}
SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex);

// 3) AppBar 模式（默认）：通过 SHAppBarMessage(ABM_NEW / ABM_QUERYPOS / ABM_SETPOS)
//    向系统预留 DISPLAY2 顶部 200 px 工作区，最大化窗口自动从 y = top + 200 开始
// 4) Overlay 模式：SetWindowPos(hwnd, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE)
```

要点：
- **不启用透明 swapchain**：主条背景为实色 `#07080A`；全屏隐藏淡出时临时用 `SetLayeredWindowAttributes(hwnd, 0, alpha, LWA_ALPHA)`，彻底规避 DWM 每像素透明黑底与文字发虚。
- **独立弹出层**：右键菜单用 `TrackPopupMenuW`，指标口径浮层（含 32 核热力图）用独立无边框 `WS_EX_NOACTIVATE` 弹出窗口，定位在主条正下方，彻底避免被 200 px 窗口高度裁剪。
- **AppBar 清理保障**：正常退出与 `PanicHook` 均必须调用 `SHAppBarMessage(ABM_REMOVE)`，防止程序异常退出后竖屏顶部留下 200 px 死区。
- **穿透切换**：Overlay 模式下仅改 `WS_EX_TRANSPARENT` 一位，不重建窗口；进入可交互态时顶边 1 px 变青色，按 `Esc` 或闲置 `interact_timeout_secs`（默认 10 s）自动恢复穿透。

### ADR-006 ~ ADR-009（简述）

| ADR | 决策 | 细节 |
|---|---|---|
| ADR-006 | TOML + `serde` + `notify` 热重载 | schema 见 §8.7；解析失败保留旧值，禁止 `unwrap` |
| ADR-007 | 内嵌 **JetBrains Mono 数字子集**（SIL OFL 1.1，仅 `0-9 . : % / -` 与少量拉丁，约 20~40 KB woff2/ttf），中文回落 `Microsoft YaHei UI` | 一致性 + 体积双赢；不可用系统字体时再退 `Noto Sans SC` |
| ADR-008 | 不引 `egui_plot` / `plotters` | 自绘 60 点折线约 30 行；引库反而多 1~2 MB 且样式难控 |
| ADR-009 | 单 exe，release 开 `lto="fat"`, `codegen-units=1`, `panic="abort"`, `strip=true` | 预计 5~8 MB；不打包安装器，zip + `--install-autostart` 子命令即可 |

---

## 8. 架构设计

### 8.1 模块划分

```mermaid
flowchart TB
    subgraph OS[Windows 系统层]
        PDH[PDH 计数器<br/>Processor/GPU/Disk]
        NQSI[NtQuerySystemInformation<br/>进程表 + 单核时间]
        GM[GlobalMemoryStatusEx<br/>GetPerformanceInfo]
        IF[GetIfTable2]
        NV[NVML / LHM WMI / HWiNFO SHM]
    end

    subgraph CORE[核心层]
        SAMPLER[采样线程<br/>1 Hz 快通道 / 0.5 Hz 慢通道]
        SNAP[(Snapshot<br/>不可变快照)]
        HIST[(环形历史 60 点)]
    end

    subgraph UI[展示层]
        LAYOUT[布局计算<br/>1440×200 分区]
        THEME[主题 token]
        WIDGET[自绘组件<br/>数字/条/火花线/热力图/进程表]
        WIN[Win32 窗口层<br/>置顶/穿透/不抢焦点/全屏隐藏]
    end

    CFG[config.toml<br/>热重载]

    PDH --> SAMPLER
    NQSI --> SAMPLER
    GM --> SAMPLER
    IF --> SAMPLER
    NV --> SAMPLER
    SAMPLER --> SNAP
    SAMPLER --> HIST
    SNAP --> LAYOUT
    HIST --> LAYOUT
    LAYOUT --> WIDGET
    THEME --> WIDGET
    WIDGET --> WIN
    CFG --> LAYOUT
    CFG --> THEME
```

### 8.2 线程模型（尽量少线程）

| 线程 | 职责 | 频率 | 备注 |
|---|---|---|---|
| **主线程** | winit 事件循环 + egui 渲染 | 事件驱动 + 1 Hz 定时重绘 | 绝不做阻塞 IO |
| **采样线程** | 所有指标采集与差分计算 | 1 Hz；进程/温度 0.5 Hz | 单轮预算 ≤ 5 ms，超时丢弃本轮 |
| **配置 watcher** | `notify` 监听文件变化 | 事件驱动 | 防抖 300 ms |
| **热键/托盘** | `global-hotkey` 或消息专用窗口 | 事件驱动 | 与主线程用 channel 通信 |

> 明确**不引入**：async 运行时（tokio）、线程池、任务队列。这个程序的并发模型简单到"两个线程 + 一个 `ArcSwap`"就够，引入运行时只会增加内存与不确定性。

### 8.3 数据流

```
[采集线程] --(ArcSwap::store(Snapshot))--> [共享最新快照] <--(load)--- [UI 线程]
                                              |
                                      [环形历史缓冲]（每个指标 60 点 f32）
```

- 快照**不可变**（`Arc<Snapshot>`），UI 只读，天然无锁竞争。
- UI 每帧只做一件事：`let snap = shared.load_full();`
- 历史曲线在采集线程写入（与快照同一时刻），避免 UI 线程做差分。

### 8.4 核心数据结构

```rust
// metrics/mod.rs
#[derive(Clone, Default)]
pub struct Snapshot {
    pub ts: std::time::Instant,
    pub cpu:  Cpu,
    pub mem:  Mem,
    pub gpu:  Option<Gpu>,
    pub net:  Net,
    pub disk: Disk,
    pub temp: Option<Temp>,
    pub top:  Vec<ProcRow>,   // 固定容量 8，复用不重建
    pub uptime_s: u64,
}

#[derive(Clone, Default)]
pub struct Cpu {
    pub total: f32,              // % Processor Time 口径
    pub utility: Option<f32>,    // 任务管理器口径，可缺失
    pub freq_mhz: Option<u32>,
    pub per_core: [f32; 64],     // 最多 64 逻辑核，用 len 标记实际数量
    pub core_count: u8,
}

#[derive(Clone, Default)]
pub struct Mem {
    pub phys_used: u64,          // bytes: Total - Available
    pub phys_total: u64,
    pub commit: u64,             // bytes: CommitTotal * PageSize
    pub commit_limit: u64,       // bytes: CommitLimit * PageSize
    pub avail: u64,
    pub private_ws_sum: u64,     // 所有进程私有工作集之和（主展示对比）
    pub working_set_sum: u64,    // 所有进程工作集之和（浮层解释共享页重复计数）
    pub private_commit_sum: u64, // 所有进程私有提交之和（驱动 MEM L3 两段条亮色段）
}

#[derive(Clone, Default)]
pub struct ProcRow {
    pub name: String,            // 聚合后已剥离 .exe，如 "Code"
    pub pid: Option<u32>,        // 单 PID 模式有效，聚合模式为 None
    pub instance_count: u16,     // 聚合实例数（>1 时 UI 显示 "Code (12)"）
    pub private_ws_bytes: u64,
    pub private_commit_bytes: u64,
    pub cpu_pct: f32,
}
```

```rust
// util.rs —— 定长环形缓冲，零分配
pub struct Hist<const N: usize> {
    buf: [f32; N],
    head: usize,
    len: usize,
}
impl<const N: usize> Hist<N> {
    pub const fn new() -> Self { Self { buf: [0.0; N], head: 0, len: 0 } }
    pub fn push(&mut self, v: f32) {
        self.buf[self.head] = v;
        self.head = (self.head + 1) % N;
        self.len = (self.len + 1).min(N);
    }
    pub fn iter(&self) -> impl Iterator<Item = f32> + '_ {
        (0..self.len).map(move |i| self.buf[(self.head + N - self.len + i) % N])
    }
}
```

### 8.5 采样调度（一帧内做什么）

| 步骤 | 内容 | 预算 |
|---|---|---|
| 1 | `PdhCollectQueryData`（一次调用刷新整组计数器，含 CPU Utility / `% Processor Performance` / 磁盘 / GPU 通配符数组 `PdhGetFormattedCounterArrayW`） | 0.4 ms |
| 2 | `NtQuerySystemInformation(SystemProcessorPerformanceInformation)` | 0.1 ms |
| 3 | 差分计算 → 写入 `cpu`（含 32 核热力图数组） | 0.1 ms |
| 4 | `GlobalMemoryStatusEx` + `GetPerformanceInfo` | 0.05 ms |
| 5 | `GetIfTable2` + `GetBestInterfaceEx`（按配置锁定或自动识别主出口网卡） | 0.2 ms |
| 6 | 每 2 次：**`NtQuerySystemInformation(SystemProcessInformation)`**（1 次 syscall 免权限拿全部进程 `WorkingSetPrivateSize`/CPU 时间，含 `MemCompression`），按名聚合（可切单 PID）并取 Top-5 | 0.8~1.5 ms |
| 7 | 每 2 次：NVML（**仅当 PDH 检测到独显活跃时调用**，休眠态跳过）+ 可选外部温度桥 | 0.3 ms |
| 8 | 组装 `Snapshot` → `ArcSwap::store`（若窗口隐藏/锁屏/息屏则跳过整轮并挂起等待唤醒信号） | 0.02 ms |

> 关键点：**PDH 一次 `CollectQueryData` 刷新所有计数器**，不要为每个指标单独开查询，否则每轮 6~8 次 syscall，CPU 占用会翻 3 倍。

### 8.6 中文字体与 DPI（egui 的必修课）

```rust
fn install_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();

    // 1) 等宽数字：内嵌子集，保证 tabular 与他人机器一致
    fonts.font_data.insert(
        "mono".into(),
        egui::FontData::from_static(include_bytes!("../assets/fonts/JetBrainsMono-Subset.ttf")),
    );
    fonts.families.get_mut(&egui::FontFamily::Monospace).unwrap()
        .insert(0, "mono".into());

    // 2) 中文：优先系统雅黑，缺失则 Noto Sans SC
    if let Some(bytes) = platform::load_first_available(&["msyh.ttc", "msyhl.ttc", "NotoSansSC-Regular.otf"]) {
        fonts.font_data.insert("cjk".into(), egui::FontData::from_owned(bytes));
        let prop = fonts.families.entry(egui::FontFamily::Proportional).or_default();
        prop.insert(0, "cjk".into());
    }
    ctx.set_fonts(fonts);
}
```

DPI 处理：

```rust
// 取显示器真实 DPI，避免 125% 缩放下 font/坐标取整导致发虚
let dpi = platform::monitor_dpi(hwnd);      // 例如 120
ctx.set_pixels_per_point(dpi as f32 / 96.0); // 1.25
```

### 8.7 配置 schema

```toml
# %APPDATA%\Vigil\config.toml
[window]
mode                  = "appbar"     # appbar（默认预留顶部工作区） | overlay（置顶+点击穿透）
display               = "DISPLAY2"   # 显示器设备名，留空=主屏
anchor                = "top"        # top | bottom
height_px             = 200
click_through         = true         # 仅 overlay 模式生效
interact_timeout_secs = 10           # overlay 可交互态闲置自动恢复穿透（0=不自动）
hide_on_fullscreen    = true         # 仅检测当前所在显示器，主屏全屏不影响副屏
topmost_recheck_secs  = 10           # 仅 overlay 模式生效

[hotkeys]
toggle_interact = "Ctrl+Alt+D"
toggle_visible  = "Ctrl+Alt+H"
quit            = "Ctrl+Alt+Q"

[sampling]
fast_hz = 1.0
slow_hz = 0.5
pause_when_hidden = true             # 隐藏/锁屏/息屏时挂起采样线程

[layout]
preset = "full"                      # full（A） | minimal（B） | stream（C）
blocks = ["clock", "cpu", "mem", "gpu", "net", "disk", "proc"] # 接通温度桥时自动插入 "temp"

[theme]
name       = "steel"                 # steel | mono-amber | high-contrast
accent     = "#22D3EE"
night_mode = false                   # 22:00-07:00 自动启用夜间低亮度 token
oled_shift = false                   # 每 10 分钟 ±2 px 像素防烧屏位移

[alerts]
cpu_warn    = 70.0
cpu_danger  = 90.0
mem_warn    = 80.0
mem_danger  = 92.0
gpu_warn    = 85.0
gpu_danger  = 97.0
temp_warn   = 80.0
temp_danger = 92.0

[gpu]
nvml_policy = "on_active"            # on_active（默认不唤醒休眠独显） | always | off

[net]
interface      = "auto"              # auto（GetBestInterfaceEx） | 指定适配器名（兼容代理 TUN）
bandwidth_mbps = 0                   # 0=按物理链路速率；可填自家宽带上限如 300

[temp]
bridge = "none"                      # none | lhm_wmi | hwinfo_shm
url    = ""                          # lhm 端点可选

[proc]
count             = 5
sort_by           = "private_ws"     # private_ws | private_commit
aggregate_by_name = true             # true=按进程名聚合，false=单 PID
strip_exe_suffix  = true             # 隐藏 .exe 后缀省空间

[ui]
font_cjk_fallbacks = ["Microsoft YaHei UI", "Noto Sans SC"]
show_grid          = false
```

### 8.8 仓库结构

```
Dashboard/
├── Cargo.toml
├── build.rs                      # 嵌入 icon、UAC/DPI 清单
├── assets/
│   ├── fonts/JetBrainsMono-Subset.ttf
│   └── icon.ico
├── src/
│   ├── main.rs                   # CLI、日志、单实例、启动
│   ├── app.rs                    # eframe::App 实现
│   ├── config.rs                 # 配置 + 热重载
│   ├── metrics/
│   │   ├── mod.rs                # Snapshot / trait MetricSource
│   │   ├── sampler.rs            # 调度线程
│   │   ├── cpu.rs  mem.rs  gpu.rs
│   │   ├── net.rs  disk.rs  proc.rs  temp.rs
│   ├── ui/
│   │   ├── mod.rs                # 渲染统一接口 render(&Snapshot, &Theme)（可切 egui / Direct2D）
│   │   ├── layout.rs  theme.rs
│   │   ├── widgets/{metric_cell,sparkline,bar,heatmap,ticker}.rs
│   │   └── popup.rs              # 独立 HWND 口径浮层（含 32 核热力图）与原生菜单桥接
│   └── platform/
│       ├── window.rs  appbar.rs  monitor.rs  fullscreen.rs
│       ├── hotkey.rs  autostart.rs  instance.rs  tray.rs  power.rs
├── tests/{contract_cpu,contract_mem,contract_net}.rs
├── tests/fixtures/*.json
├── scripts/parity.ps1
└── docs/
```

### 8.9 依赖清单（尽量短）

| crate | 用途 | 备注 |
|---|---|---|
| `eframe` / `egui` | 窗口 + 渲染 | **0.38**；`default-features=false`，只开 `glow` + `default_fonts` |
| `windows` | Win32/PDH/NtQuery 绑定 | **0.101**（MSRV 1.85）；按需开 feature，别全开（体积） |
| `serde` + `toml` | 配置 | derive |
| `notify` | 配置热重载 | 仅 watcher |
| `log` + `simplelog` | 文件日志 | 写 `%LOCALAPPDATA%\Vigil\logs`，按天滚动，保留 3 份 |
| `thiserror` | 错误类型 | 不用 `anyhow`（减少泛型膨胀） |
| `arc-swap` | 无锁快照共享 | 极小依赖 |
| `pico-args` | 命令行 | 不用 clap（省 300 KB+） |
| `nvml`（FFI 手写） | GPU 温度/功耗 | 动态 `LoadLibrary("nvml.dll")`，缺失自动降级 |

> 目标：**直接依赖 ≤ 12 个**。每加一个依赖都要在 PR 里写一句"为什么不能用 30 行手写替代"。

---

## 9. 性能设计

### 9.1 预算拆分（RSS ≤ 45 MB）

| 组成 | 预估 | 说明 |
|---|---|---|
| egui 上下文 + 字体图集 | 12~20 MB | 中文按需加载，图集只收 ASCII + 常用 500 字 |
| glow/OpenGL 上下文 + 驱动 DLL 映射 | 8~12 MB | 无法避免，已是 Windows 上最小的一档 |
| 帧缓冲 1440×200×4 B | 1.15 MB | 窗口极小，这里几乎不花钱 |
| 指标数据 + 环形缓冲 | < 1 MB | 定长数组，零增长 |
| 依赖代码段 | 3~5 MB | 已砍掉 image/wgpu/tokio 等大户 |
| 余量 | 5 MB | 给日志与临时分配 |

### 9.2 硬性优化规则（Code Review 检查项）

1. **禁止每帧分配**：所有格式化字符串在采样线程完成，UI 线程只读 `&str`。数字格式化用栈上 `heapless`/手写 `itoa` 风格。
2. **禁止每帧 `format!`**：进程名三列表格复用上一帧的 `Vec<ProcRow>`，长度不变就不重建。
3. **1 Hz 硬切与按需重绘**：主数字与条形零补间，常态下仅在 1 Hz 采样快照更新时重绘 1 帧（`request_repaint_after`），确保常驻 1 fps、空闲 GPU 0 %；仅 hover/全屏淡出/10 s 危险脉冲时临时请求高频帧，结束立即停。
4. **不读磁盘**：日志异步写（`log` + 后台 writer），UI 线程零文件 IO。
5. **PDH 单查询 + 通配符数组**：所有计数器挂在同一个 query 上，一次 `CollectQueryData`，GPU 引擎走 `PdhGetFormattedCounterArrayW`。
6. **进程表零循环 syscall**：通过 `NtQuerySystemInformation(SystemProcessInformation)` 一次取回全部进程名、私有工作集与 CPU 时间，并维护 `(PID, CreateTime)` 差分表与名称聚合表。
7. **不可见挂起**：隐藏、锁屏或息屏时挂起采样线程，不空跑。
8. **release profile**：`lto = "fat"`、`codegen-units = 1`、`panic = "abort"`、`strip = true`、`opt-level = 3`。

### 9.3 性能验证方法

```powershell
# 启动后静置 5 分钟，采样本进程的 CPU 与内存
$p = Get-Process vigil
1..10 | ForEach-Object {
  Start-Sleep 30
  "{0:N1} MB  {1:N2}%" -f ($p.WorkingSet64/1MB), $p.CPU
}
```

- 验收：10 次采样中 RSS 最大值 ≤ 45 MB，`\Process(vigil)\% Processor Time` 平均 ≤ 0.3 %。
- 泄漏判据：1 h 与 24 h 的 RSS 差 < 2 MB。

---

## 10. 工程落地

### 10.1 开发环境准备（M0 第一步）

```powershell
# 1) 升级工具链（硬前提；本机 1.82 连依赖清单都解析不了）
rustup update stable
rustc --version      # 期望 >= 1.95（eframe 0.38 / slint 1.19 / sysinfo 0.40 的 MSRV）

# 2) 工程初始化
cargo new vigil --bin
cd vigil
cargo add eframe@0.38 --no-default-features --features "glow,default_fonts"
cargo add windows@0.101 --features "Win32_Foundation,Win32_UI_WindowsAndMessaging,Win32_UI_HiDpi,Win32_Graphics_Gdi,Win32_Graphics_Dwm,Win32_System_Performance,Win32_System_ProcessStatus,Win32_System_Threading,Win32_System_SystemInformation,Win32_NetworkManagement_IpHelper,Win32_Storage_FileSystem"
cargo add serde --features derive ; cargo add toml notify log simplelog thiserror arc-swap pico-args
```

### 10.2 构建产物与发布

```toml
[profile.release]
lto = "fat"
codegen-units = 1
panic = "abort"
strip = true
opt-level = 3
```

发布形态：

- `vigil.exe`（单文件）+ `config.toml`（首次自动生成）→ 打 zip，约 2~4 MB 压缩后。
- 可选子命令：
  - `vigil --install-autostart` / `--uninstall-autostart`
  - `vigil --dump-json`（输出一帧快照 JSON，供对拍脚本/调试）
  - `vigil --config <path>`
- 不开机弹 UAC：**全程不需要管理员权限**（不读 MSR、不改系统设置）。
- 签名与误报：未签名单 exe 有较大概率被 Defender/SmartScreen 提示。M5 处理顺序：① 提交 [Microsoft 误报报告](https://www.microsoft.com/en-us/wdsi/filesubmission)；② 若长期分发，考虑 EV 代码签名证书；③ 发布页必须给出 SHA256 与 VirusTotal 链接。

### 10.3 CI（可选但推荐）

```yaml
# .github/workflows/ci.yml 要点
- windows-latest
- cargo fmt --check
- cargo clippy -- -D warnings
- cargo test
- cargo build --release
- upload artifact
```

### 10.4 启动时序

```mermaid
sequenceDiagram
    participant M as main
    participant I as 单实例互斥
    participant C as 配置
    participant S as 采样线程
    participant W as 窗口
    participant H as 热键

    M->>I: CreateMutexW("Local\\VigilStrip")
    alt 已存在
        I-->>M: 激活/提示已有实例并退出
    end
    M->>C: 读取/生成 config.toml（失败→默认值 + 托盘气泡）
    M->>S: 启动采样线程（预热 2 帧）
    M->>W: 创建实色不透明窗口（先隐藏）
    M->>W: 注册 AppBar 预留 DISPLAY2 顶部 200px（或 Overlay 样式）
    M->>H: RegisterHotKey（可配置） + 注册 Win32 托盘图标
    S-->>M: 首个 Snapshot 就绪
    M->>W: ShowWindow（避免先闪一块空白）
```

---

## 11. 里程碑与 WBS（≈ 14 人日）

> **面向多 Agent 并发开发的细化拆分**（单会话任务粒度、并发波次、依赖 DAG、文件所有权边界与验收标准）请直接执行主开发计划文档：[**`docs/DEV_PLAN.md`**](DEV_PLAN.md)。本节保留高层阶段总览与前置 Spike 门禁。

| 阶段 | 目标 | 关键任务 | DoD（完成定义） | 估时 |
|---|---|---|---|---|
| **M0 骨架 & Spike 闸门** | 验证渲染栈与窗口地基 | 升级 rustc ≥1.95 / 工程初始化 / **S1 AppBar+Overlay 窗口验证** / **S2 字体 DPI+RSS+双显卡验证（决定 egui 还是直切 Direct2D）** / **S3 PDH 通配符与频率采集验证** / 单实例 / 日志 | 选定渲染后端；竖屏顶部出现 1440×200 实色条且 AppBar 不遮挡最大化窗口；100% DPI 12 px 中文清晰；静置不唤醒 RTX 4080 | 1.5 d |
| **M1 采集层** | 数据真实且可对拍 | PDH 封装（`PdhAddEnglishCounterW` + 通配符数组）/ CPU 差分+实时频率 / 内存四档 / GPU 两级聚合+NVML 防唤醒 / 网络主出口+宽带基准 / 磁盘 / `NtQuerySystemInformation` 进程聚合 / `--dump-json` / 单测 | `--dump-json` 与 `Get-Counter` 同秒对比 100 次，相对误差 < 1 %；单轮采样 < 5 ms | 3 d |
| **M2 渲染** | 默认 7 块都显示真数据 | token 化主题 / 7 块与 8 块自适应布局 / 自绘组件（两段提交条、三类 Y 轴火花线、聚合进程表）/ 字体与 DPI / 1 Hz 硬切绑定 | 与 `design/mockup.html` 方案 A 1:1 还原，中文字锐利、数字等宽对齐、无溢出 | 3.5 d |
| **M3 交互与多预设** | 完整可用与多形态 | 独立 HWND 口径浮层（含 CPU 32 核热力图）/ 原生 Win32 右键菜单 / 告警阈值与换色 / 方案 B（极简）与 C（数字流）布局 / Overlay 可交互态指示与超时恢复 | 浮层与右键菜单不被 200 px 裁剪；三种布局可配置热切；色盲冗余编码齐全 | 2 d |
| **M4 健壮性** | 能长期无感挂机 | 按目标屏检测全屏隐藏 / 隐藏·锁屏·息屏暂停采样 / 多屏热插拔与 AppBar 自愈 / 睡眠唤醒基线重置 / 配置热重载 / 可配置全局热键 / Win32 托盘 / 72 h soak | 72 h 不崩、RSS 漂移 < 5 %、主屏全屏游戏时副屏常驻、副屏全屏 1 s 隐藏 | 2.5 d |
| **M5 发布** | 绿色单 exe 交付 | icon、开机自启、`PanicHook` AppBar 兜底、zip 打包、README 实测性能基线、SHA256 | 干净机器解压即用，开启自启后重启可见，无残余工作区死区 | 1.5 d |

### 11.1 开工前 3 个 Spike（闸门验证，产物直接并入主工程）

| Spike | 要验证的假设 | 通过标准 | 失败预案 | 估时 |
|---|---|---|---|---|
| **S1 窗口层** | 无边框不透明 1440×200 窗口在 `DISPLAY2` 顶部完成 AppBar 工作区预留与 Overlay 穿透切换，且无任务栏/Alt+Tab 残留 | 最大化窗口自动停在状态条下方；切 Overlay 可穿透；异常退出后 AppBar 干净释放 | 调整 Win32 消息子类化或绕开框架直调 `CreateWindowExW` | 0.5 d |
| **S2 渲染栈闸门** | `eframe/egui`（glow）在 100% DPI 下 12 px 中文清晰、静置 5 min RSS ≤ 45 MB、且**不唤醒 RTX 4080 独显** | 截图与 `mockup.png` 同区域对比清晰；RSS ≤ 45 MB；`nvidia-smi` 无本进程 | **立即切换为 `windows-rs` + Direct2D / DirectWrite**（接口已隔离在 `ui/`） | 0.5 d |
| **S3 采集验证** | PDH 通配符 `PdhGetFormattedCounterArrayW` 两级聚合 GPU、`Processor Frequency × % Processor Performance` 实时频率、`NtQuerySystemInformation` 全部进程在 < 5 ms 内完成 | `--dump-json` 与 `Get-Counter` 对拍误差 < 1 %；无管理员也能读到 `MemCompression` | 针对性调整单计数器降级分支 | 0.5 d |

---

## 12. 测试与验收

### 12.1 自动化

| 层级 | 内容 | 工具 |
|---|---|---|
| 单元测试 | CPU 差分（首帧/回绕/零间隔）、内存三档计算、单位格式化（999 KB→1.0 MB）、环形缓冲、布局分区（各宽度下不重叠） | `cargo test` |
| 集成测试 | `feature = "mock"` 注入固定数据源，断言渲染树 | `cargo test` + `egui_kittest`（可选） |
| 对拍 | 本程序 `--dump-json` vs `Get-Counter`，100 次采样 | `scripts/parity.ps1` |
| 性能回归 | 1 h 内 RSS/CPU 曲线，超阈值即失败 | PowerShell + 阈值断言 |
| 静态检查 | `cargo clippy -D warnings`、`cargo fmt --check` | CI |

### 12.2 兼容性矩阵（手工）

| 维度 | 取值 |
|---|---|
| 缩放 | 100 % / 125 % / 150 % / 175 % / 200 % |
| 显示器 | 单屏 / 双屏（横+竖）/ 三屏 / 竖屏换边 |
| 分辨率 | 1440×2560（本机）/ 2160×3840 / 1080×1920 |
| GPU | 双适配器（本机）/ 仅核显 / 仅独显 |
| 应用 | 全屏独占游戏 / 无边框全屏 / DWM 全屏视频 / 多桌面切换 |
| 电源 | 睡眠唤醒 / 快速启动 / 电池模式 |

### 12.3 手工验收清单（发布前必过）

- [ ] AppBar 模式下竖屏最大化浏览器/IDE，窗口自动避让顶部 200 px，标题栏与标签页完整可见
- [ ] 打字时点击条空白处，前台窗口焦点不变
- [ ] `Win+Tab` / `Alt+Tab` 列表中无本程序
- [ ] **主屏**开全屏游戏时，副屏状态条保持常驻；**副屏（所在屏）**开全屏视频时 1 s 内隐藏、退出 1 s 内恢复
- [ ] 悬停 CPU 块，独立浮层完整显示在状态条下方（不被 200 px 裁剪）且能看清 32 核热力图；右键菜单完整可见
- [ ] 拔掉竖屏再插回，2 s 内回到正确位置并重新注册 AppBar
- [ ] 改缩放 125 %，重启后位置与字号正确
- [ ] 睡眠 30 min 唤醒，无 99999 % 尖峰
- [ ] 修改 `config.toml` 保存，3 s 内生效且不重启
- [ ] 配置写坏（故意删引号），程序不崩、保留旧配置并弹托盘气泡提示
- [ ] 静置 10 min，`nvidia-smi` 不显示本程序唤醒 RTX 4080；连续挂 72 h，RSS 与 CPU 在预算内
- [ ] 正常退出及强制崩溃测试后，AppBar 工作区完整恢复，无顶部 200 px 死区

---

## 13. 风险登记

| # | 风险 | 概率 | 影响 | 已观察到的证据 | 对策 |
|---|---|---|---|---|---|
| R1 | **工具链过旧导致依赖无法解析** | 已发生 | 高 | 本机 `cargo 1.82` 编译 eframe 三轮探针全部报 `feature edition2024 is required`；eframe 0.38 / slint 1.19 / sysinfo 0.40 的 MSRV 均为 1.95 | M0 第一件事 `rustup update stable`（≥1.95）；提交 `Cargo.lock` |
| R2 | egui 100% DPI 12 px 中文发虚或 RSS 超预算 | 中 | 高 | egui 默认走软件光栅化字体图集；OpenGL 驱动映射常占 20+ MB | S2 Spike 设硬闸门：100% DPI 截图核验 + RSS 实测，不达标即直切 `windows-rs` + Direct2D/DirectWrite |
| R3 | 温度读数拿不到 | 高 | 低 | 消费级主板 `MSAcpi_ThermalZoneTemperature` 普遍不支持；WinRing0 已被微软列入易受攻击驱动黑名单 | P0 默认隐藏 `TEMP` 块不占槽，P1 外部桥接通后自动展开；绝不内嵌驱动（§5.7） |
| R4 | 未签名 exe 被杀软/SmartScreen 拦 | 中 | 中 | 单 exe 分发常见 | 提交误报、发布 SHA256、长期考虑签名 |
| R5 | **双显卡笔记本独显 RTX 4080 被误唤醒** | 高 | 高 | OpenGL 选卡不可控 + 每 2 s 轮询 NVML 会打断 dGPU D3cold 休眠，空耗 15~30 W | NVML 默认 `on_active`（仅 PDH 显示独显活跃时查询）；S2 Spike 验证渲染层不唤醒 dGPU，否则切 Direct2D 绑定核显 |
| R6 | **全屏检测误判（双屏误隐藏 / 无边框全屏）** | 中 | 中 | `SHQueryUserNotificationState` 不分显示器，主屏玩游戏会误隐藏副屏条 | 改为按状态条所在 `HMONITOR` 判定前台窗口是否全屏覆盖该屏，主屏全屏不影响副屏 |
| R7 | **中文系统上 PDH 计数器路径本地化** | 高 | 中 | 中文 Windows 的计数器名是"处理器信息"等 | 一律用 `PdhAddEnglishCounterW`，不要用 `PdhAddCounterW` |
| R8 | 显示器热插拔后坐标或 AppBar 失效 | 中 | 中 | 多屏坐标可为负（本机 DISPLAY2 原点 y=-572）；异常退出可能残留 AppBar 工作区 | 监听 `WM_DISPLAYCHANGE` + `ABN_POSCHANGED` 重新定位；退出与 `PanicHook` 均调用 `ABM_REMOVE` 兜底 |
| R9 | 用户仍觉得"数字不对" | 中 | 中 | 口径差异天然存在 | UI 显式标注口径 + 独立浮层解释 + 提供对拍脚本 |
| R10 | 需求蔓延成"全家桶" | 高 | 中 | 监控类项目通病 | 严守 §1.4 边界；新功能必须回答"用户此刻会因此做决定吗" |
| R11 | **"GPU 总利用率"与频率计数器误用** | 已确认 | 中 | GPU 同引擎跨 PID 需先求和再跨引擎取 max；`Processor Frequency` 返回静态基频 | 实现两级 GPU 聚合与 `Processor Frequency × % Processor Performance`（§5.2 / §5.5），S3 对拍验证 |

---

## 14. 附录

### 14.1 参考实现与文档

- 详细调研：[`01-oss-landscape.md`](research/01-oss-landscape.md)、[`02-tech-apis.md`](research/02-tech-apis.md)、[`03-visual-ux.md`](research/03-visual-ux.md)
- 视觉稿：[`../design/mockup.html`](../design/mockup.html)
- 微软官方：PDH 计数器、`NtQuerySystemInformation`、`GlobalMemoryStatusEx`、`GetPerformanceInfo`、`SHAppBarMessage`、`MonitorFromWindow`、`Shell_NotifyIconW`、`WS_EX_TRANSPARENT`
- 社区项目：Rainmeter、TrafficMonitor、LibreHardwareMonitor、btop、bottom、nvitop、egui examples

### 14.2 术语表（写进 UI 浮层，解决"看不懂"）

| 术语 | 含义 | 我们怎么显示 |
|---|---|---|
| 工作集 Working Set | 进程当前驻留物理内存的页（含共享） | 进程榜 hover 时给 |
| 私有工作集 Private Working Set | 只属于该进程、当前驻留物理内存的页 | **默认排序依据**（"现在谁在吃我的内存"） |
| 私有提交 Private Commit | 承诺给该进程、含已换出的私有内存 | hover 显示（"它未来可能占用多少"） |
| 提交 Commit | 虚拟内存承诺总量（物理 + 页面文件） | MEM 条的主刻度 |
| 提交上限 Commit Limit | 系统还能承诺多少（物理 + 页面文件大小） | MEM 条分母 |
| Processor Utility | 按频率折算的"产能占用" | CPU 副读数 `U` |
| STALE | 数据超时未更新 | 数字右上角小标记 |

### 14.3 单位与格式规范

| 类型 | 规则 | 示例 |
|---|---|---|
| 百分比 | 1 位小数，不补零 | `42.7%` |
| 字节速率 | 自适应 KB/s / MB/s / GB/s，1 位小数 | `12.4MB/s` |
| 容量 | GB，1 位小数 | `18.5/32.0 GB` |
| 时间 | `HH:MM`，秒只在 tooltip 给 | `14:32` |
| 温度 | 整数 + `°C` | `67°C` |
| 频率 | GHz，1 位小数 | `4.2GHz` |
| 空值 | `--`（两个短横），绝不留空 | `--` |

### 14.4 变更记录

| 版本 | 日期 | 变更 |
|---|---|---|
| v1.0 | 2026-12-03 | 初稿：痛点实测、选型、架构、WBS |
| v1.1 | 2026-12-03 | 设计评审修订定稿：确立 AppBar 默认+Overlay 可选、按目标屏检测全屏、不透明主条+独立浮层/原生右键菜单、egui Spike 闸门+Direct2D 逃生舱、NVML 按需防唤醒 dGPU、1 Hz 硬切零补间、P0 默认 7 块（TEMP 按需展开）+ 32 核热力图入浮层、GPU 两级聚合、CPU 实时频率修正、`NtQuerySystemInformation` 进程聚合主路径、Win32 极简托盘、补全 `config.toml` |

---

## 15. 已拍板决策记录（2026-12-03 全部确认）

| # | 事项 | 最终决议 | 状态 |
|---|---|---|---|
| D1 | 窗口定位模式 | **默认 AppBar 预留竖屏顶部 200 px 工作区**（最大化窗口自动避让），保留 Overlay 穿透模式作为配置项；主条不透明，浮层与右键菜单独立弹出不被裁剪 | ✅ 已确认 |
| D2 | 渲染技术栈 | **先用 `eframe/egui`（glow）跑 S1/S2 Spike（0.5 天）**；若 100% DPI 12 px 中文发虚、RSS > 45 MB 或唤醒 RTX 4080，立即切 **`windows-rs` + Direct2D/DirectWrite** | ✅ 已确认 |
| D3 | `TEMP` 块与 32 核热力图 | **P0 默认 7 块**（隐藏无源 `TEMP`，接通温度桥后自动展开 8 块）；**32 核热力图移入 CPU hover 独立浮层** | ✅ 已确认 |
| D4 | MEM 条形与 DISK 主读数 | **MEM 主数字=物理已用 %，L3 条形=已提交/上限两段压力条；DISK 主读数=忙时 %，副读数=读+写 MB/s** | ✅ 已确认 |
| D5 | 进程榜聚合方式 | **默认按进程名聚合（如 `Code (12)`）且隐藏 `.exe` 后缀**，主路径走 `NtQuerySystemInformation`，配置可切单 PID | ✅ 已确认 |
| D6 | 动效与刷新策略 | **主数字与条形 1 Hz 硬切零补间**，确保常驻 1 fps、空闲 GPU 0 %；隐藏/锁屏/息屏时挂起采样 | ✅ 已确认 |
| D7 | 托盘图标与方案 B/C | **保留极简 Win32 托盘图标**（`Shell_NotifyIconW`）；方案 B（极简版）与 C（数字流版）以 `design/mockup.html` 为唯一基准 | ✅ 已确认 |
| D8 | 项目代号与条高 | **VIGIL / 守望**，默认条高 **200 px**（配置目录 `%APPDATA%\Vigil`） | ✅ 已确认 |

**下一步**：按照 [**`docs/DEV_PLAN.md`**](DEV_PLAN.md) 的多 Agent 并发波次推进开发（从 Wave 0 工具链升级与工程脚手架开始）。







