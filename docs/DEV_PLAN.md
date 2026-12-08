# VIGIL · 守望 —— 多 Agent 并发开发总计划（编排索引）

> 配套主设计文档：[`PRODUCT_PLAN.md`](PRODUCT_PLAN.md)（v1.1 定稿）｜ 视觉基准：[`../design/mockup.html`](../design/mockup.html)
>
> 版本 v1.1 · 2026-12-03 · **每个 Task 均已拆分为独立任务卡文件（`docs/tasks/T01.md` ~ `T19.md`）**。新开 Antigravity 会话时，只需让该会话阅读对应的单张任务卡即可独立完成并自验，避免加载无关任务浪费上下文。

---

## 1. 依赖有向图（DAG 与并发波次）

```mermaid
flowchart TD
    T01["Wave 0 · 顺序<br/>T01 工具链升级 + 脚手架 + 契约冻结"]

    subgraph W1["Wave 1 · 3 路并发（前置 Spike 闸门）"]
        T02["T02 Spike S1<br/>AppBar + Overlay 窗口"]
        T03["T03 Spike S2<br/>egui DPI/RSS/独显闸门"]
        T04["T04 Spike S3<br/>PDH 通配符与探针"]
    end

    G1{"Gate 1 · 顺序<br/>T05 锁定 egui 或 Direct2D"}

    subgraph W2["Wave 2 · 最多 5 路并发（核心模块）"]
        T06["T06 配置热重载<br/>日志/单实例/自启"]
        T07["T07 CPU + 内存采集<br/>实时频率与四档口径"]
        T08["T08 GPU 两级聚合<br/>NVML 防唤醒 + 磁盘"]
        T09["T09 网络主出口<br/>NtQuery 进程聚合"]
        T10["T10 纯逻辑布局引擎<br/>Token / 格式化 / Y轴"]
    end

    subgraph W3["Wave 3 · 3 路并发（调度 / 渲染 / 系统）"]
        T11["T11 采样调度线程<br/>挂起 + dump-json 对拍"]
        T12["T12 主条 7/8 块渲染<br/>方案 A + 1Hz 硬切"]
        T13["T13 按屏全屏隐藏<br/>锁屏休眠 / 热键 / 托盘"]
    end

    subgraph W4["Wave 4 · 2 路并发（交互增强）"]
        T14["T14 独立 HWND 浮层<br/>32核热力图 + 原生菜单"]
        T15["T15 方案 B/C 预设<br/>夜间 / OLED / 交互指示"]
    end

    T16["Wave 5-A · 顺序<br/>T16 全链路集成联调"]
    T17["Wave 5-B · 顺序<br/>T17 性能基准与 Release 交付"]

    T01 --> T02 & T03 & T04
    T02 & T03 & T04 --> G1
    G1 --> T06 & T07 & T08 & T09 & T10
    T06 & T07 & T08 & T09 --> T11
    G1 --> T12
    T10 --> T12
    T02 & T06 --> T13
    T12 & T13 --> T14
    T10 & T12 --> T15
    T11 & T13 & T14 & T15 --> T16
    T16 --> T17
```

---

## 2. 并发可行性总表（哪些可并发 / 哪些必须顺序）

| 波次 | 任务 | 能否并发 | 原因 |
|---|---|---|---|
| **Wave 0** | `T01` | ❌ **必须顺序** | 升级工具链、冻结 `Cargo.toml`、`Snapshot`/`Config`/`Renderer` 契约与全部空模块占位，是后续零冲突并发的前提。 |
| **Wave 1** | `T02` / `T03` / `T04` | ✅ **3 路并发** | 窗口层、渲染栈闸门、PDH 公共封装三线读写文件 100% 隔离。 |
| **Gate 1** | `T05` | ❌ **必须顺序** | 依据 `T03` 实测结果（`docs/SPIKE_DECISION.md`）拍板锁定 `egui` 或 `Direct2D`，统一收敛 `Cargo.toml`。 |
| **Wave 2** | `T06` / `T07` / `T08` / `T09` / `T10` | ✅ **最多 5 路并发** | 5 组源码与单测文件完全互斥；`T10` 零图形 API 依赖，可与采集层并行。 |
| **Wave 3** | `T11` / `T12` / `T13` | ✅ **3 路并发** | 采样调度、`mock` 解耦的主条渲染、平台周边三线文件完全分离。 |
| **Wave 4** | `T14` / `T15` | ✅ **2 路并发** | 独立弹窗/热力图与方案 B/C/夜间防烧屏文件完全隔离。 |
| **Wave 5** | `T16` → `T17` | ❌ **必须顺序** | `T16` 汇总 `main.rs`/`app.rs` 端到端联调；`T17` 基于成品跑性能基线、Soak 与打包。 |
| **Wave 6 (P1)** | `T18` / `T19` | ✅ **2 路并发** | v1.0 发布后可随时并行的可选扩展（外部温度桥 / CSV 导出与严重告警通知）。 |

---

## 3. 多 Agent 并发防冲突铁律

1. **严禁跨界改文件**：每个会话只允许修改其任务卡「独占可写文件」中列出的文件；除 `T01` 与 `T05` 外，**禁止私自修改 `Cargo.toml` 或各目录 `mod.rs`**。
2. **波次末统一合入验收**：同波次并发会话完成后，先合并代码并运行一次 `cargo test && cargo clippy -- -D warnings`，全绿后再启动下一波次。
3. **Mock 驱动渲染解耦**：UI 任务（`T12`、`T14`、`T15`）直接消费 `T01` 提供的 `mock_frame()`，无需等待采集层完工即可独立编译、运行与视觉验收。

---

## 4. 独立任务卡总索引（含推荐 Model & Effort）

| 波次 | 任务卡 | 并发关系 | 前置依赖 | 推荐 Model | 推荐 Effort | 独占核心产物 |
|---|---|---|---|---|---|---|
| Wave 0 | [T01 · 脚手架与契约冻结](tasks/T01.md) | ❌ 顺序 | 无 | 旗舰 / Pro 主力 | **`High`** | `Cargo.toml`, `util.rs`, 各 `mod.rs` 契约与空占位 |
| Wave 1 | [T02 · Spike S1 AppBar + Overlay](tasks/T02.md) | ✅ 3 路 | `T01` | 旗舰 / Pro 主力 | **`High`** | `platform/{monitor,appbar,window}.rs`, `examples/spike_window.rs` |
| Wave 1 | [T03 · Spike S2 渲染栈闸门](tasks/T03.md) | ✅ 3 路 | `T01` | 旗舰 / Pro 主力 | **`High`** | `examples/spike_render_egui.rs`, `docs/SPIKE_DECISION.md` |
| Wave 1 | [T04 · Spike S3 PDH 通配符封装](tasks/T04.md) | ✅ 3 路 | `T01` | Pro / Sonnet 主力 | **`Medium`** | `metrics/pdh.rs`, `examples/spike_metrics.rs` |
| Gate 1 | [T05 · 渲染栈锁定与依赖收敛](tasks/T05.md) | ❌ 顺序 | `T02`–`T04` | Flash 轻量高速 | **`Low`** | `Cargo.toml`（按需）, `ui/mod.rs` |
| Wave 2 | [T06 · 配置热重载/日志/单实例/自启](tasks/T06.md) | ✅ 5 路 | `T01` | Flash（或 Pro） | **`Medium`**（Pro `Low`） | `config.rs`, `platform/{instance,autostart}.rs`, `tests/config_test.rs` |
| Wave 2 | [T07 · CPU + 四档内存采集](tasks/T07.md) | ✅ 5 路 | `T01`, `T04` | Pro / Sonnet 主力 | **`Medium`** | `metrics/{cpu,mem}.rs`, `tests/contract_{cpu,mem}.rs` |
| Wave 2 | [T08 · GPU 两级聚合 + NVML + 磁盘](tasks/T08.md) | ✅ 5 路 | `T01`, `T04` | 旗舰 / Pro 主力 | **`High`** | `metrics/{gpu,nvml,disk}.rs`, `tests/contract_gpu_disk.rs` |
| Wave 2 | [T09 · 网络主出口 + NtQuery 进程聚合](tasks/T09.md) | ✅ 5 路 | `T01` | 旗舰 / Pro 主力 | **`High`** | `metrics/{net,proc}.rs`, `tests/contract_net_proc.rs` |
| Wave 2 | [T10 · 纯逻辑布局/Token/格式化/Y轴](tasks/T10.md) | ✅ 5 路 | `T01` | Pro / Sonnet 主力 | **`Medium`** | `ui/{theme,layout,format}.rs`, `tests/layout_test.rs` |
| Wave 3 | [T11 · 采样调度/挂起/对拍脚本](tasks/T11.md) | ✅ 3 路 | `T06`–`T09` | Pro / Sonnet 主力 | **`Medium`** | `metrics/sampler.rs`, `scripts/parity.ps1`, `examples/dump_json.rs` |
| Wave 3 | [T12 · 主条 7/8 块方案 A 核心渲染](tasks/T12.md) | ✅ 3 路 | `T05`, `T10` | 旗舰 / Pro 主力 | **`High`** | `ui/renderer.rs`, `ui/widgets/*.rs`, `examples/preview_strip.rs` |
| Wave 3 | [T13 · 按屏全屏/电源锁屏/热键/托盘](tasks/T13.md) | ✅ 3 路 | `T02`, `T06` | Pro / Sonnet 主力 | **`Medium`** | `platform/{fullscreen,power,hotkey,tray}.rs` |
| Wave 4 | [T14 · 独立 HWND 浮层 + 32 核热力图](tasks/T14.md) | ✅ 2 路 | `T12`, `T13` | 旗舰 / Pro 主力 | **`High`** | `ui/popup.rs`, `ui/widgets/heatmap.rs` |
| Wave 4 | [T15 · 方案 B/C + 夜间 + OLED 位移](tasks/T15.md) | ✅ 2 路 | `T10`, `T12` | Pro / Sonnet 主力 | **`Medium`** | `ui/{presets,night}.rs` |
| Wave 5-A | [T16 · 主程序全链路集成与联调](tasks/T16.md) | ❌ 顺序 | `T11`, `T13`–`T15` | 旗舰 / Pro 主力 | **`High`** | `main.rs`, `app.rs`, `build.rs` |
| Wave 5-B | [T17 · 性能基准/Soak/Release 交付](tasks/T17.md) | ❌ 顺序 | `T16` | Flash（或 Pro） | **`Medium`**（Pro `Low`） | `assets/icon.ico`, `scripts/bench_soak.ps1`, `.github/workflows/ci.yml` |
| Wave 6 (P1) | [T18 · 外部温度桥 LHM/HWiNFO](tasks/T18.md) | ✅ 2 路 | `T16` | Pro / Sonnet 主力 | **`Medium`** | `metrics/temp.rs`, `tests/temp_bridge_test.rs` |
| Wave 6 (P1) | [T19 · CSV 导出 + L3 严重告警通知](tasks/T19.md) | ✅ 2 路 | `T16` | Flash 轻量高速 | **`Medium`** | `metrics/export.rs`, `platform/notify.rs`, `tests/export_notify_test.rs` |

---

## 5. 新开独立会话的启动提示词模板

每次启动新 Antigravity 会话执行对应任务（例如 `T08`）时，只需选好上表推荐的 Model 与 Effort，然后发送：

```text
请阅读 docs/tasks/T08.md 并完成该任务。
严格遵守任务卡中的文件所有权边界与契约定义，不要修改未授权的共享文件。完成后运行 DoD 里的全部测试与 clippy 检查，并汇报结果。
```
