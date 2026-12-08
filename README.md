# VIGIL · 守望

> 竖屏显示器顶部的**系统状态横条**（1440×200），默认 **AppBar 工作区预留**（不遮挡最大化窗口，亦支持 Overlay 点击穿透）、口径可解释、常驻 1 fps 零补间、单 exe 免安装运行。
> 目标：替代 Win11 自带小组件在扁长区域的不适配，以及任务管理器"数字对不上"的问题。

![视觉稿](design/mockup.png)

---

## 核心特性

- **原生轻量架构**：纯 Rust + `windows-rs` + **Direct2D / DirectWrite**（Gate 1 锁定，显式绑定核显/低功耗适配器，零 WebView / 零 OpenGL 唤醒独显）。
- **AppBar / Overlay 双模式**：默认以 `SHAppBarMessage` 预留竖屏顶部工作区（最大化窗口自动避让），也支持热切 Overlay 置顶 + 点击穿透；不抢焦点、不进任务栏与 Alt+Tab；仅当状态条所在显示器全屏时自动隐藏，隐藏/锁屏/息屏时自动挂起采样。
- **口径显式化**：
  - **CPU**：主读数 `% Processor Time`（时间片占比），副读数同屏给出实时频率（GHz）与任务管理器同源 `% Processor Utility`，悬停独立浮层展示 32 核热力图；
  - **MEM**：主读数物理已用 %，条形展示"已提交 / 提交上限"两段压力条，副读数与独立浮层拆解物理已用 / 私有工作集合计 / 已提交三档差值；
  - **GPU**：PDH 通配符两级聚合（同卡同引擎跨 PID 求和后跨引擎取 `max`），NVML 默认 `on_active` 仅独显活跃时查询，绝不唤醒休眠态 RTX 4080；
  - **PROC**：单次 `NtQuerySystemInformation(SystemProcessInformation)` 免管理员覆盖系统与压缩内存进程，默认按进程名聚合（去 `.exe`）并按私有工作集排序。
- **零依赖绿色交付**：单文件 `vigil.exe`（**1.16 MB**），无需管理员权限，首次运行自动生成带注释的 `%APPDATA%\Vigil\config.toml` 并支持保存热重载。

---

## 实测性能与准确性基线

以下全部为本机 Release 产物 `target\release\vigil.exe`（2026-12-05）的真实实测值，未做任何修饰；可通过仓库自带脚本一键复现。

### 实测环境

| 项 | 配置 |
|---|---|
| 操作系统 | Windows 11 26300（`zh-CN`） |
| CPU | AMD Ryzen 9 7945HX（16C / 32T，2.5 GHz 基频） |
| 内存 | 31.2 GB（31,959 MB 可见） |
| GPU | NVIDIA GeForce RTX 4080 Laptop GPU（驱动 596.49）+ AMD Radeon(TM) 610M（VIGIL 绑定核显渲染） |
| 显示器 | 竖屏 `\\.\DISPLAY2` 1440×2560（原点 `-1440, -572`，100% DPI）+ 主屏 `\\.\DISPLAY1` 2560×1440 @ 240 Hz |
| 工具链 | `rustc 1.100.1` / `cargo 1.100.1`（`x86_64-pc-windows-msvc`，release profile：`lto="fat"`, `strip=true`, `panic="abort"`） |

### 性能与稳定性基线（`scripts\bench_soak.ps1 -DurationMinutes 5`，10 × 30 s）

| 指标 | 预算 / 目标 | 本机实测 | 状态 | 说明 |
|---|---|---|---|---|
| **单 exe 体积** | ≤ 10.0 MB | **1.16 MB**（1,218,560 bytes） | ✅ PASS | 绿色压缩包 `dist/vigil-v1.0-win-x64.zip` 仅 **0.54 MB** |
| **冷启动到首帧** | ≤ 600 ms | **966.7 ms**（实时采样）/ **268.4 ms**（`--mock`） | ⚠️ 实录 | 实时模式在显示窗口前等待 2 帧 PDH 基线预热以消除白屏/零值闪烁 |
| **Private Working Set** | ≤ 45.0 MB（D2D 理想 ≤ 20 MB） | min **27.36** / avg **28.20** / max **28.68 MB** | ✅ PASS | 含 D2D/DWrite + AMD 610M DXGI 驱动与 PDH 缓冲区；`WorkingSet64` 均值 **52.03 MB** |
| **5 min RSS 漂移** | < +2.0 MB 且 < +5.0% | **+1.32 MB（+4.83%）** | ✅ PASS | 第 5 次采样起稳定在 `28.39–28.68 MB` |
| **CPU 占用（32 线程折算）** | ≤ 0.30% | avg **0.019%** / max **0.048%** | ✅ PASS | 30 s `TotalProcessorTime` 差分均值 **0.029%**（单核口径均值 **0.617%**） |
| **GPU 占用（本进程 PID）** | ~0%（1 fps） | avg **0.03%** / max **0.04%** | ✅ PASS | 运行于 AMD Radeon 610M 核显 |
| **RTX 4080 零唤醒** | `nvidia-smi` 0 次命中 | **0 / 10 次检测**（`--query-compute-apps` + `pmon`） | ✅ PASS | 独显零绑定、零唤醒 |
| **句柄 / GDI / USER 稳定性** | 无持续增长 | Handles **319 → 319** / GDI **4 → 4** / USER **11 → 11** | ✅ PASS | 全程 Δ = 0，无泄漏 |

### 指标对拍精度（`scripts\parity.ps1 -Samples 30`，1 Hz 同步对齐原生 `Get-Counter`）

| 指标 | 阈值 | 平均绝对误差 | P95 误差 | 最大误差 | 状态 |
|---|---|---|---|---|---|
| **CPU**（`% Processor Time`） | < 1.00% | **0.507%** | 0.958% | 1.264% | ✅ PASS |
| **MEM**（物理已用 %） | < 1.00% | **0.001%** | 0.003% | 0.007% | ✅ PASS |
| **DISK**（`% Disk Time`） | < 1.00% | **0.002%** | 0.024% | 0.024% | ✅ PASS |

- **单轮采样耗时**（n=30）：全轮 min **3.91 ms** / avg **9.14 ms** / P95 **12.14 ms** / max **40.52 ms**（快周期 avg **5.06 ms** / P95 **6.64 ms**；慢周期 avg **13.22 ms**，首轮动态加载 NVML 出现单次 40.52 ms 峰值，预算硬限 < 20 ms）。

---

## 快速使用与绿色发布包

### 绿色发布包

本地构建产物位于 [`dist/vigil-v1.0-win-x64.zip`](dist/vigil-v1.0-win-x64.zip)（含 `vigil.exe` + `SHA256SUMS.txt`），解压至任意目录双击 `vigil.exe` 即可运行：

```text
c81c0074fe97cc28fc12a8effea63370a705c957e09e66d66b702279998d0cbe  vigil.exe
29a8bc04cafa98e8aeadd0b1cb8548125e8c17a6d0fcbfb070a7ccf2294e6f7e  vigil-v1.0-win-x64.zip
```

校验 SHA256（PowerShell）：

```powershell
Get-FileHash .\vigil.exe -Algorithm SHA256
```

### 命令行参数

```powershell
vigil.exe                          # 正常启动（首次自动生成 %APPDATA%\Vigil\config.toml）
vigil.exe --config C:\path\cfg.toml # 指定自定义配置文件路径
vigil.exe --dump-json              # 采集一帧实时快照并输出 JSON（供对拍/脚本调试）
vigil.exe --mock                   # 使用内置确定性数据预览 UI
vigil.exe --install-autostart      # 写入 HKCU\...\Run 开机自启（无需管理员）
vigil.exe --uninstall-autostart    # 移除开机自启项
vigil.exe --version / --help       # 查看版本与帮助
```

### 默认快捷键与交互

| 操作 | 行为 |
|---|---|
| `Ctrl+Alt+D` | Overlay 模式下切换「点击穿透 ↔ 可交互」（可交互态顶边亮青线，`Esc` 或闲置 10 s 自动恢复） |
| `Ctrl+Alt+H` | 隐藏 / 显示状态条（同步暂停/恢复采样，AppBar 隐藏时归还工作区） |
| `Ctrl+Alt+Q` | 安全退出（注销 AppBar 与托盘图标） |
| 悬停任意指标块 | 200 ms 后在状态条下方弹出独立口径解释浮层（CPU 浮层内嵌 32 核热力图） |
| 右键主条或托盘图标 | 原生 Win32 菜单：显示/隐藏、切换 AppBar/Overlay、切换布局预设（A/B/C）、开机自启、打开/重载配置、退出 |
| 编辑 `config.toml` 保存 | 300 ms 内热重载；配置语法写坏时保留旧配置并弹托盘气泡提示 |

---

## 从源码构建与验证

要求：Windows 10/11 x64、Rust stable（推荐 ≥ 1.95，含 `rustfmt` / `clippy`）、MSVC 工具链与 Windows SDK（含 `rc.exe` 用于嵌入 `assets/icon.ico`）。

```powershell
# 1. 代码规范与单元测试
cargo fmt --check
cargo clippy -- -D warnings
cargo test

# 2. 编译 Release 单文件（产物：target\release\vigil.exe）
cargo build --release

# 3. 指标对拍验证（与原生 Get-Counter 同步采样 30 次）
powershell -ExecutionPolicy Bypass -File scripts\parity.ps1 -Samples 30

# 4. 性能基线与稳定性压测（默认 5 分钟；长测可传 -DurationMinutes 60 或 4320）
powershell -ExecutionPolicy Bypass -File scripts\bench_soak.ps1 -DurationMinutes 5
```

CI 工作流定义见 [`.github/workflows/ci.yml`](.github/workflows/ci.yml)（基于 `windows-latest` 自动执行 `fmt` → `clippy` → `test` → `release` → SHA256 与制品打包）。

---

## 文档索引

| 文档 | 内容 | 给谁看 |
|---|---|---|
| [`docs/PRODUCT_PLAN.md`](docs/PRODUCT_PLAN.md) | **主设计文档（v1.1 定稿）**：痛点实证、产品定义、指标契约、视觉规范、架构、测试与已拍板决策 | 产品 / 架构 / 验收 |
| [`docs/DEV_PLAN.md`](docs/DEV_PLAN.md) | **多 Agent 并发开发计划**：任务拆分（T01–T17）、依赖 DAG、并发波次与文件所有权隔离 | 开发执行 / 协作编排 |
| [`docs/research/01-oss-landscape.md`](docs/research/01-oss-landscape.md) | 16 个现成项目横评（Rainmeter / TrafficMonitor / btop / Zebar…）+ 设计决策依据 | 竞品参考 |
| [`docs/research/02-tech-apis.md`](docs/research/02-tech-apis.md) | Rust GUI 框架横评 + Windows 指标采集 API 与准确性机理 | 采集与渲染实现 |
| [`docs/research/03-visual-ux.md`](docs/research/03-visual-ux.md) | 扁条 HUD 视觉规范、WCAG 对比度实测与排版约束 | 视觉 / UI |
| [`design/mockup.html`](design/mockup.html) | 可交互视觉稿（A 全量 / B 极简 / C 数字流 + 状态语义） | 视觉对照 |
