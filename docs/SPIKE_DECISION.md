# Spike S2 渲染技术栈闸门验证报告（egui vs Direct2D）

> **最终判决：`SWITCH_DIRECT2D`**
>
> 执行任务：`T03` · 执行日期：2026-12-03 · 样条源码：[`examples/spike_render_egui.rs`](../examples/spike_render_egui.rs)
> 下游承接：[`docs/tasks/T05.md`](tasks/T05.md)（按**分支 B：`SWITCH_DIRECT2D`** 执行）

---

## 1. 闸门判决总览

| 闸门 | 验证指标 | 通过标准 | 实测结果（release `eframe 0.38 / glow`） | 判定 |
|---|---|---|---|---|
| **G1 清晰度** | 100% DPI 下 12 px 中文（`私有工作集`、`提交`、`周三`）与 1 px 细线 | 锐利清晰，无明显发虚或灰边 | 1 px 细线/刻度与 40 px 数字清晰；**12 px 复杂汉字（`私`/`集`/`提`/`聚`）因无 ClearType 与 TrueType 字节码 hinting 出现明显双像素灰边与横画粘连**，11 px 糊化更重 | **FAIL** |
| **G2 内存占用** | 启动后静置 5 分钟 `Working Set - Private` | **≤ 45 MB** | T=10s–300s 稳定在 **55.07–56.27 MB**（T=300s 为 **56.27 MB**，超出阈值 **+11.27 MB / +25.0%**）；总 `WorkingSet64` 达 **98.30 MB** | **FAIL** |
| **G3 双显卡隔离** | 静置 5 分钟内 `nvidia-smi` 不出现本进程，且空闲 GPU 利用率 ≈ 0% | **`nvidia-smi` 零检出**（绝不唤醒 RTX 4080） | `GL_RENDERER = NVIDIA GeForce RTX 4080 Laptop GPU`；**11/11 次采样均在 `nvidia-smi` 进程表中出现（`C+G`）**，且每秒重绘持续调用 RTX 4080 3D 引擎（`0.017%–0.075%`） | **FAIL** |

**综合结论**：三项硬性闸门全部触发失败（按协议任意 1 项 FAIL 即切换）。正式判决为 **`SWITCH_DIRECT2D`**，放弃 `eframe/egui (glow)`，立即切换至 **`windows-rs` + Direct2D / DirectWrite / DXGI（显式绑定核显）** 路线。

---

## 2. 测试环境与编译基线

| 项 | 实测值 |
|---|---|
| 操作系统 | Windows 11（Build 26300） |
| 显示器布局 | 主屏 `\\.\DISPLAY1` `2560×1440` @ `96 DPI (100%)`；竖屏 `\\.\DISPLAY2` `1440×2560` 原点 `(-1440, -572)` @ `96 DPI (100%)` |
| GPU 硬件与驱动 | 独显：`NVIDIA GeForce RTX 4080 Laptop GPU`（驱动 `596.49`，PDH LUID `0x00000000_0x00014c04`）<br/>核显：`AMD Radeon(TM) 610M`（驱动 `32.0.13031.3015`，PDH LUID `0x00000000_0x0001a8e1`）<br/>虚拟显示：`Todesk Virtual Display Adapter`（`16.44.2.509`） |
| 工具链 | `rustc 1.100.1 (20ddd0171 2026-11-25)` / `cargo 1.100.1` |
| 渲染栈版本 | `eframe 0.38.0`（`default-features = false`, `features = ["glow", "default_fonts"]`）+ `egui 0.38.0` + `epaint 0.38.0` + `glow 0.17.0` |
| 构建命令 | `cargo build --release --example spike_render_egui`（`lto = "fat"`, `codegen-units = 1`, `panic = "abort"`, `strip = true`, `opt-level = 3`） |
| 窗口与刷新配置 | `1440×200` 物理像素，不透明无边框（`transparent: false`，背景 `#07080A`），定位 `\\.\DISPLAY2` 顶部 `(-1440, -572)`，`pixels_per_point = 1.0`（`96 / 96`），严格 **1 Hz 硬切**（`request_repaint_after(1s)`，无补间） |
| 字体加载 | 等宽数字：`C:\Windows\Fonts\CascadiaMono.ttf`（371,352 B）<br/>中文字体：`C:\Windows\Fonts\msyh.ttc`（19,704,352 B，face index `1` = `Microsoft YaHei UI`） |

### 2.1 Release 产物体积与冷启动耗时（附加指标）

| 指标 | 实测值 | 预算基线 | 说明 |
|---|---|---|---|
| Release `.exe` 体积 | **4,774,912 B（4.554 MB）** | ≤ 10 MB | `target/release/examples/spike_render_egui.exe` |
| 冷启动到首帧耗时（4 次实测） | `313.78 ms`、`296.11 ms`、`289.93 ms`、`289.07 ms`<br/>（中位数 **293.02 ms**，均值 **297.22 ms**） | ≤ 600 ms | 从 `main()` 入口至首帧 `App::ui()` 完成的 `Instant` 耗时 |
| 310 秒实际重绘帧数 | `total_frames = 314`，`ticks = 309`（≈ **1.01 fps**） | 1 Hz 硬切 | 验证无后台 60 fps 空转 |
| 静置期平均 CPU 占用 | ΔCPU `0.485 s / 290 s` ≈ **0.167%**（单核折算） | ≤ 0.3% | T=10s 累计 0.609s → T=300s 累计 1.094s |

---

## 3. 三项硬闸门详细实测数据

### 3.1 Gate 1：100% DPI 12 px 中文清晰度与 1 px 细线（**FAIL**）

#### 实测方法
在 `\\.\DISPLAY2`（`96 DPI / 100%`、`enforced_ppp = 1.0`）上运行 release 样条，通过 `egui_glow::CallbackFn` 在 egui 全部图元光栅化完成后调用 `glReadPixels` 导出 1:1 原始帧缓冲（`1440×200` 无缩放 24-bit BMP），并对以下区域做 1× 原图与 4× 最近邻像素放大核验：
- `CLOCK`：`44 px` `14:32`、`12 px` `2026-12-03 周三`、`11 px` 参考行 `周三 · 提交`、左上角 1 px L 形刻度；
- `MEM`：`40 px` `58.0%`、4 px 两段提交条、60 点 1 px 火花线、1 px 开槽分隔线、`12 px` `私有工作集 · 提交 29.1GB`；
- `PROCESSES`：`12 px` `按名聚合 · 私有工作集`、Top 5 进程行、底部 `私有工作集 9.6GB · 已用 18.5GB · 提交 29.1GB`。

#### 像素级观察结果
1. **1 px 细线与几何图元（PASS）**：坐标做半像素对齐（`floor(x) + 0.5`）后，1 px 开槽分隔线（`#17191C`）、四角 L 形刻度（`#2A3036`）、4 px 两段提交条（亮青 + 38% 共享段 + 暗轨）与 40/44 px 大号等宽数字均边缘锐利，无双像素发虚。
2. **12 px 与 11 px 中文（FAIL）**：`epaint 0.38` 底层使用 `skrifa` + `vello_cpu` 纯灰度覆盖（grayscale coverage）光栅化字形图集，**无法启用 Windows 原生 DirectWrite ClearType 亚像素抗锯齿，且未应用 `msyh.ttc` 的 TrueType 字节码网格对齐（hinting）**。在 100% DPI（12 px = 12 物理像素）下：
   - 复杂汉字（`私`、`集`、`提`、`聚`、`宽`）的横竖主干普遍横跨相邻 2 像素并以约 40%–60% 灰度混合，产生肉眼可见的灰边与整体发虚；
   - 密集横画字形（如 `集` 下半部、`聚`）在 12 px 下出现灰带粘连，清晰度明显劣于 Windows 任务管理器 / DirectWrite ClearType 的原生微软雅黑 UI；
   - 11 px 参考字（`参考`、`提交`）在 100% DPI 下进一步糊化。

#### 本机肉眼复现与截屏指引
如需在竖屏 `\\.\DISPLAY2` 直接肉眼对比或重新抓图，可执行：
```powershell
# 1) 导出 1:1 精确帧缓冲图（运行 4 秒后自动退出）
.\target\release\examples\spike_render_egui.exe --duration 4 --dump-bmp .\spike_1440x200.bmp

# 2) 常驻运行供肉眼直接观察 DISPLAY2 顶部（按 Esc 退出）
.\target\release\examples\spike_render_egui.exe
```

---

### 3.2 Gate 2：静置 5 分钟内存占用实测（**FAIL**）

运行 `target\release\examples\spike_render_egui.exe --duration 310`（PID `45740`，`FINAL_EXIT_CODE = 0`，静置无鼠标/键盘交互），通过 PowerShell 在 `T = 10s` 至 `T = 300s` 期间每 30 秒采集 `Get-Process` 与 PDH 计数器：

| 时刻 | `WorkingSet64` | `\Process(...)\Working Set - Private` | `PrivateMemorySize64`（私有提交） | 累计 CPU 时间 | 判定（≤ 45 MB） |
|---:|---:|---:|---:|---:|:---:|
| T = 10s | 97.14 MB | **55.07 MB** | 71.93 MB | 0.609 s | ❌ FAIL |
| T = 30s | 98.24 MB | **56.14 MB** | 76.52 MB | 0.609 s | ❌ FAIL |
| T = 60s | 98.26 MB | **56.21 MB** | 76.41 MB | 0.656 s | ❌ FAIL |
| T = 90s | 98.26 MB | **56.21 MB** | 76.41 MB | 0.719 s | ❌ FAIL |
| T = 120s | 98.27 MB | **56.22 MB** | 76.41 MB | 0.781 s | ❌ FAIL |
| T = 150s | 98.19 MB | **56.12 MB** | 76.21 MB | 0.828 s | ❌ FAIL |
| T = 180s | 98.25 MB | **56.18 MB** | 76.28 MB | 0.875 s | ❌ FAIL |
| T = 210s | 98.27 MB | **56.19 MB** | 76.28 MB | 0.922 s | ❌ FAIL |
| T = 240s | 98.34 MB | **56.27 MB** | 76.28 MB | 1.000 s | ❌ FAIL |
| T = 270s | 98.30 MB | **56.23 MB** | 76.21 MB | 1.062 s | ❌ FAIL |
| **T = 300s** | **98.30 MB** | **56.27 MB** | **76.21 MB** | **1.094 s** | ❌ **FAIL** |

#### 内存结构根因分析
1. **中文字体整包常驻私有堆（≈ 18.8 MB）**：`egui` 的软件光栅化管线要求进程自行持有字体字节流（`msyh.ttc` 为 `19.7 MB`），直接计入 `Working Set - Private`（而 DirectWrite 直接复用系统 `FontCache` 共享内存映射，几乎不占进程私有内存）。
2. **OpenGL 驱动私有分配与共享映射（≈ 35–37 MB 私有 + ≈ 42 MB 共享）**：加载 `nvoglv64.dll`、创建 GL 3.3 上下文、编译着色器与驱动内部命令缓冲消耗约 35–37 MB 私有工作集，使纯样条在**尚未引入采样线程、PDH 计数器、独立浮层窗口**的情况下就已达 **56.27 MB**，远超 45 MB 红线。
3. 即使将 `msyh.ttc` 改用 Win32 `MapViewOfFile` 规避私有堆拷贝，剩余驱动与 egui 上下文仍约 37 MB，几乎没有功能演进余量，且无法解决 Gate 1 与 Gate 3。

---

### 3.3 Gate 3：双显卡功耗与 RTX 4080 零唤醒实测（**FAIL**）

#### 实测 OpenGL 上下文绑定日志
```text
[gl] VENDOR   = NVIDIA Corporation
[gl] RENDERER = NVIDIA GeForce RTX 4080 Laptop GPU/PCIe/SSE2
[gl] VERSION  = 3.3.0 NVIDIA 596.49
```

#### 静置 5 分钟期间 `nvidia-smi` 与 `\GPU Engine(*)\Utilization Percentage` 实测表

| 时刻 | `nvidia-smi` 是否出现本进程 | 本进程 GPU Engine 实例数 | 绑定 LUID | GPU Engine Max / Sum 利用率 | 判定 |
|---:|:---|---:|---|---:|:---:|
| T = 10s | **YES**（`GPU 0 / PID 45740 / C+G`） | 51 | `0x14c04` (RTX 4080), `0x1a886` | 0.051% / 0.051% | ❌ FAIL |
| T = 30s | **YES**（`GPU 0 / PID 45740 / C+G`） | 51 | `0x14c04` (RTX 4080), `0x1a886` | 0.018% / 0.018% | ❌ FAIL |
| T = 60s | **YES**（`GPU 0 / PID 45740 / C+G`） | 51 | `0x14c04` (RTX 4080), `0x1a886` | 0.031% / 0.031% | ❌ FAIL |
| T = 90s | **YES**（`GPU 0 / PID 45740 / C+G`） | 51 | `0x14c04` (RTX 4080), `0x1a886` | 0.071% / 0.071% | ❌ FAIL |
| T = 120s | **YES**（`GPU 0 / PID 45740 / C+G`） | 51 | `0x14c04` (RTX 4080), `0x1a886` | 0.071% / 0.071% | ❌ FAIL |
| T = 150s | **YES**（`GPU 0 / PID 45740 / C+G`） | 51 | `0x14c04` (RTX 4080), `0x1a886` | 0.055% / 0.055% | ❌ FAIL |
| T = 180s | **YES**（`GPU 0 / PID 45740 / C+G`） | 51 | `0x14c04` (RTX 4080), `0x1a886` | 0.064% / 0.064% | ❌ FAIL |
| T = 210s | **YES**（`GPU 0 / PID 45740 / C+G`） | 51 | `0x14c04` (RTX 4080), `0x1a886` | 0.017% / 0.017% | ❌ FAIL |
| T = 240s | **YES**（`GPU 0 / PID 45740 / C+G`） | 51 | `0x14c04` (RTX 4080), `0x1a886` | 0.017% / 0.017% | ❌ FAIL |
| T = 270s | **YES**（`GPU 0 / PID 45740 / C+G`） | 51 | `0x14c04` (RTX 4080), `0x1a886` | 0.055% / 0.055% | ❌ FAIL |
| **T = 300s** | **YES**（`GPU 0 / PID 45740 / C+G`） | **51** | `0x14c04` (RTX 4080), `0x1a886` | **0.075% / 0.075%** | ❌ **FAIL** |

#### 双显卡选卡根因分析
- 经 PDH `\GPU Adapter Memory(*)\Dedicated Usage` 核对，本机 `luid_0x00000000_0x00014c04` 对应 **RTX 4080 Laptop GPU**（2,475.9 MB 专用显存），`luid_0x00000000_0x0001a8e1` 对应 **AMD Radeon 610M**（0.3 MB 专用显存）。
- 活跃 GPU Engine 实例为 `pid_45740_luid_0x00000000_0x00014c04_phys_0_eng_0_engtype_3d`（RTX 4080 3D 引擎），**完全没有绑定 AMD 610M**。
- 在 Windows WGL/OpenGL 架构下，应用程序**无法通过代码 API 指定 OpenGL ICD 绑定的 DXGI 适配器**（选卡完全受限于 NVIDIA/Windows 图形首选项与外接显示器走线）；而切换至 **DXGI + Direct3D 11 + Direct2D** 后，应用可在进程内直接通过 `IDXGIFactory6::EnumAdapterByGpuPreference(DXGI_GPU_PREFERENCE_MINIMUM_POWER)` 显式枚举并绑定 **AMD Radeon 610M**（或回退软件光栅化 WARP），彻底切断对 RTX 4080 的上下文持有，从根源上保证不唤醒休眠态独显。

---

## 4. 供 Task T05（Gate 1 锁定）使用的迁移清单

请 `T05` 按 **分支 B（`SWITCH_DIRECT2D`）** 执行以下变更：

### 4.1 依赖收敛（`Cargo.toml`）
1. **移除** `eframe` 依赖（同步裁掉 `egui` / `epaint` / `egui_glow` / `glow` / `glutin` / `winit` / `vello_cpu` / `skrifa` / `harfrust` 等整条传递依赖链，预计 release exe 体积将从 ~4.6 MB 降至 **~1.5–2.5 MB**）。
2. 为 `windows`（`0.101.0`）新增以下 **Direct2D / DirectWrite / DXGI / D3D11 / COM** features：
   - `Win32_Graphics_Direct2D`
   - `Win32_Graphics_Direct2D_Common`
   - `Win32_Graphics_DirectWrite`
   - `Win32_Graphics_Dxgi`
   - `Win32_Graphics_Dxgi_Common`
   - `Win32_Graphics_Direct3D11`
   - `Win32_Graphics_Direct3D`
   - `Win32_System_Com`

### 4.2 渲染架构落地要点（供 `T05` / `T12` / `T14` / `T15` 参考）
1. **核显显式绑定（解决 G3）**：
   - 使用 `CreateDXGIFactory2` → `IDXGIFactory6::EnumAdapterByGpuPreference(0, DXGI_GPU_PREFERENCE_MINIMUM_POWER)` 优先选取低功耗核显（AMD 610M，跳过独显或按厂商/显存过滤）；若纯核显适配器不可用或系统策略限制，允许回退 `D3D_DRIVER_TYPE_WARP`（1440×200 @ 1 Hz 纯 2D HUD 在 WARP 上单帧耗时 < 1 ms 且 100% 零独显唤醒）。
   - 使用 `ID2D1DeviceContext` + `DXGI_SWAP_CHAIN_DESC1`（`DXGI_ALPHA_MODE_IGNORE` 不透明交换链、`DXGI_SWAP_EFFECT_FLIP_DISCARD`）。
2. **顶级 100% DPI 中文清晰度（解决 G1）**：
   - 使用 `IDWriteFactory` 加载系统 `Microsoft YaHei UI` 与等宽数字字体（`Cascadia Mono` / 内嵌 `JetBrains Mono` 子集通过 `IDWriteInMemoryFontFileLoader` 注册）；
   - 在不透明 `#07080A` 表面上启用 `D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE`，12 px / 11 px 中文与系统原生任务管理器清晰度完全一致；
   - 1 px 细线启用 `D2D1_ANTIALIAS_MODE_ALIASED` 或半像素对齐坐标（`x + 0.5`）。
3. **极低内存预算（解决 G2）**：
   - 无需将 19.7 MB `msyh.ttc` 读入进程堆，DirectWrite 走系统字体缓存共享映射；
   - 无 OpenGL ICD 驱动开销，预期静置 Private Working Set **12–20 MB**（远低于 45 MB 预算），冷启动 < 150 ms。
4. **渲染层接口锁定（`src/ui/mod.rs`）**：
   - 保持 `ui/` 严格与采样/平台层解耦，导出面向原生 HWND 的渲染接口：`init(hwnd, dpi)`、`resize(w, h, dpi)`、`render(&FrameData, &Config, &RenderState)`，主消息循环由 Win32 `WM_TIMER`（1000 ms）与事件按需驱动 `InvalidateRect` / `WM_PAINT`，继续严格坚持 **1 Hz 硬切零补间**。
