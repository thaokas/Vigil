# 调研线 A：现有开源/免费系统监控项目横评

> 目标项目：Windows 11 上的「竖屏显示器顶部横向窄条」常驻系统状态仪表盘（约 1440×200 px，科技硬朗风，技术倾向 Rust）。
>
> - 调研日期：2026-12-03
> - 调研人：oss-scout（teammate）
> - 方法：仅使用联网检索 + 抓取项目公开文档/仓库元数据，**不凭记忆填数字**；所有结论区分「事实」与「推断」。
> - 标注约定：
>   - **【事实】** = 本次调研中从可访问的一手来源（项目 README / 官网 / GitHub API / crates.io API）直接读到。
>   - **【推断】** = 本人基于事实做的判断，未经一手来源验证。
>   - **【未查到】** = 本次未能取得可靠来源，明确留空，**不编造**。

## 0. 结论先行（TL;DR）

1. **没有任何一个现成项目能直接满足「1440×200 横向窄条 + 数值可信 + 极轻量」**：桌面挂件派（Rainmeter / TrafficMonitor / Sidebar Diagnostics / YASB）都面向"方块或全高侧栏"，没有为扁长区域做信息密度设计。
2. **真正值得抄的是三样东西**：TrafficMonitor 的"轻量 + 可选硬件监控降级"、btop 的"数值排版与趋势图"、sysinfo/Zebar 的"Rust 侧采集与置顶窗口工程化"。
3. **数据源必须分层**：CPU/内存/网络/磁盘用 Win32 原生 API 即可；**温度/风扇/功耗是唯一必须依赖第三方传感器库的部分**（LibreHardwareMonitor 或 HWiNFO 共享内存），而这两者都有"要管理员权限 / 稳定性风险 / 免费版限制"的坑。
4. **内存占用数字在本轮调研中基本查不到官方口径**（见 §6），后续需要我们自己按统一协议实测，不要引用网上零散数字。

---

## 1. 桌面挂件 / 悬浮层

### 1.1 Rainmeter（及其系统监控皮肤）

- **定位**：Windows 桌面美化 / 自定义挂件的"引擎级"工具，本身不是监控软件，监控能力来自皮肤（skin）。
- **形态**：桌面挂件（可置顶、可点击穿透、可多皮肤并存）。
- **技术栈**：**【事实】** C++ / Win32，GPL v2，GitHub 6,197 stars（`api.github.com/repos/rainmeter/rainmeter`）；皮肤使用自家 INI 风格的皮肤语言（.ini/.inc + 变量 + bang 命令），官网称"create and edit skins with a simple language"。
- **体积与内存占用**：**【未查到】** 官方未公布内存基线；官网仅定性称 "Rainmeter uses minimal system resources"（[rainmeter.net](https://www.rainmeter.net/)）。**【事实】** 官网当前版本 4.5.28（2026-10-12 发布），另有 5.0 RC2（2026-11-16）。
- **可借鉴点**
  - **"引擎 + 皮肤"二层结构**：引擎只提供度量（measure）与渲染原语，布局/字体/颜色/字段全部外置。这是它 20 多年生态不倒的根本原因（【事实】官网称 free software since 2001）。
  - **度量与显示解耦**：同一 measure 可被多个 meter 复用，换布局不用重采数据。
  - **皮肤即文件夹**（`skins/<name>/skin.ini` + 背景图 + 字体配置），便携、可版本管理 —— 对我们的"配置驱动"很有参考价值。
- **系统监控皮肤的常见套路**（**【推断】**，基于其 measure/meter 机制与社区生态观察，具体皮肤原文本次未取得）：
  1. **纯官方 measure 型**：CPU/内存/磁盘/网络直接用 Rainmeter 内建 measure，零外部依赖，但**拿不到温度与显存**。
  2. **HWiNFO 共享内存型**：皮肤通过 HWiNFO 插件读取任意传感器（温度/风扇/功耗/显存），这是"硬核监控皮肤"的主流做法 —— 代价是必须常驻 HWiNFO 并开启 Shared Memory（见 §2.3）。
  3. **脚本/插件型**：用 Lua 或第三方 DLL 插件补数据（如 GPU、天气、音乐）。
  - 对 1440×200 的直接启示：**皮肤那层的价值在"字段布局与视觉"**，数据那层不该由皮肤负责。
- **体积与内存占用（补）**：皮肤数量是主要变量 —— 每个激活皮肤都会增加 measure 与定时器；官方无基线数字，**【未查到】**。
- **不适合点**
  - 学习曲线与运行时开销都来自"通用脚本引擎 + 大量皮肤"；我们只需要**一个固定布局**，引入引擎是纯负担（【推断】）。
  - 系统监控皮肤普遍要配合第三方插件（如 HWiNFO 皮肤需 HWiNFO 开启共享内存），链路长、易断。
  - 没有"扁长区域的信息密度"设计范式，社区皮肤以方块/圆形表盘为主（【推断】）。
- **链接**：<https://www.rainmeter.net/> ｜ <https://github.com/rainmeter/rainmeter>

### 1.2 TrafficMonitor

- **定位**：国产轻量网速/CPU/内存悬浮窗，可嵌入任务栏。
- **形态**：桌面悬浮窗（小方块）+ 任务栏内嵌条。
- **技术栈**：**【事实】** Visual C++ / MFC，对话框式应用（仓库语言统计：C++ 1,400,360 B、C 42,986 B、Batchfile 156 B）；皮肤为 `skin.ini` / `skin.xml` + `background.bmp|png`；插件为 DLL（v1.82+）。**【事实】** GitHub 47,184 stars、3,889 forks、开放 issue 1,371 个、最后 push 2026-09-27；GitHub 许可证字段为 `NOASSERTION`（README 挂的是 Anti-996 徽章）。
- **体积与内存占用**：**【未查到】** 官方未给数字。**【事实】** README 自己警告：开启硬件监控（温度/显卡/硬盘）"可能会占用更多的 CPU 和内存"，且有用户反馈崩溃/死机；因此提供 **Lite 版**（不装温度监控、不需要管理员权限）。
- **可借鉴点**
  - **双版本策略**：标准版（管理员权限 + 全功能）与 Lite 版（普通权限 + 轻量）。这是"要不要碰温度传感器"的现实答案 —— 把它做成可选，而不是默认。
  - **任务栏嵌入**：把信息塞进系统既有的扁长区域，说明"窄条形态"在 Windows 上是可行的交互方向。
  - **皮肤字段级配置**：`skin.ini` 可逐项指定文本颜色、字体、每项大小与位置 —— 正是我们需要的粒度。
  - **监控间隔可调**（v1.85 上限 30s），默认不狂刷。
- **不适合点**
  - MFC + 早年 Win32 代码风格，2026 年做新项目没有复用价值（【推断】）。
  - 温度功能自 1.86 起被移出主程序、改为插件，且官方明言"不再维护"，说明"自己做温度采集"这条路已被验证很痛（【事实】+【推断】）。
  - 只能显示"数值"，没有多指标趋势曲线组合（【事实】按其功能列表）。
- **链接**：<https://github.com/zhongyang219/TrafficMonitor> ｜ 插件：<https://github.com/zhongyang219/TrafficMonitorPlugins>

### 1.3 Sidebar Diagnostics

- **定位**：Windows 桌面侧边栏硬件诊断面板。
- **形态**：贴屏幕边缘的**全高竖条侧栏**（不是横条）。
- **技术栈**：**【事实】** C# / .NET WPF，编译于 .NET Framework 4.7.2；GPL；**必须管理员权限运行**；数据来自 LibreHardwareMonitor 库。
- **体积与内存占用**：**【未查到】** README 未给。**【推断】** WPF + .NET Framework 运行时，常驻内存大概率显著高于原生 C++/Rust 方案（未实测，不做数字承诺）。
- **可借鉴点**
  - **指标清单完整**：CPU / RAM / GPU / 网络 / 逻辑驱动器，每项都能出图 —— 可直接当我们的"字段清单"。
  - **告警阈值**（alerts）与**全局热键**：小面板也需要"越界变色/提示"。
  - **多 DPI 支持**：README 专门有 DPI 设置 wiki 入口，说明多显示器混合 DPI 是这类工具的经典坑。
  - 顶部固定显示时钟 —— 窄条上"左时钟 / 右指标"是合理布局（【推断】）。
- **不适合点**
  - 竖条侧栏的布局逻辑与 1440×200 横条**几乎不可复用**。
  - README 声明支持到 Windows 10 / 8.1 / 8 / 7，**未声明 Windows 11**（【事实】）。
  - 强依赖管理员权限 + 第三方库，与"极轻量常驻"目标冲突。
- **链接**：<https://github.com/ArcadeRenegade/SidebarDiagnostics>

### 1.4 补充：YASB（Yet Another Status Bar）

- **定位**：Windows 高度可配置**状态栏**（顶栏/底栏）。
- **形态**：条状栏（最接近我们要做的形态）。
- **技术栈**：**【事实】** Python + QML，支持大量 widget、主题与深度自定义；YASB 3 为重写版（进行中），提供 x64 / ARM64 的 .msi。
- **体积与内存占用**：**【未查到】**。
- **可借鉴点**：**"栏（bar）"的信息分区模型** —— 左/中/右三段 + widget 插件；主题化（颜色/字体/圆角集中定义）；这正是窄条仪表盘该有的信息架构（【推断】）。
- **不适合点**：Python + QML 运行时对"极轻量"不友好（【推断】）；它更偏"窗口管理器的状态栏"，不是"硬件监控面板"。
- **链接**：<https://github.com/amnweb/yasb> ｜ 文档：<https://docs.yasb.dev>

### 1.5 补充：Zebar（Rust + WebView 的桌面 widget 引擎）

- **定位**：跨平台可定制桌面 widget（含 Windows 顶栏/任务栏替代）。
- **形态**：桌面 widget / 状态栏。
- **技术栈**：**【事实】** Rust 为主 + TypeScript/HTML/CSS 前端（仓库语言统计：Rust 336,925 B、TypeScript 186,887 B、HTML 26,573 B、CSS 4,850 B）；widget 跑在系统原生 WebView2 里，官方措辞 "similar to Electron, but more lightweight"；通过 `zebar` NPM 包暴露 **providers**：audio / battery / cpu / date / disk / host / ip / keyboard / media / memory / network / systray / weather（各自有 `refreshInterval`，默认 1000–5000 ms）。
- **体积与内存占用**：**【未查到】** 官方未公布。
- **可借鉴点**
  - **Provider 抽象**：每个数据域一个 provider，带独立刷新间隔 —— 我们照抄这个模型即可（内存 5s、CPU 1s、网络 1s、磁盘 5s）。
  - **前端声明式布局**：HTML/CSS 做 1440×200 的排版极其省力（如果愿意付 WebView 的代价）。
  - **系统托盘 / 媒体会话 / 系统托管的 provider 设计**，说明"窄条 + 托盘图标"是成熟组合。
- **不适合点**
  - WebView2 常驻内存不可控（【推断】），与"极轻量"直接冲突；这也是我们**不选 WebView 路线的核心反例**。
  - 前端工具链（Node/pnpm）与 Rust 后端双栈，维护成本翻倍。
- **链接**：<https://github.com/glzr-io/zebar>

---

## 2. 硬件传感器库 / 工具

### 2.1 LibreHardwareMonitor（LHM）

- **定位**：目前 Windows 上事实标准的开源硬件传感器库。
- **形态**：库（NuGet） + 桌面 GUI（WinForms；Avalonia 版开发中）。
- **技术栈**：**【事实】** C# / .NET；MPL 2.0；库可读主板、Intel/AMD CPU、NVIDIA/AMD/Intel 显卡、HDD/SSD/NVMe、网卡；**部分传感器需要管理员权限**；目标框架含 .NET Framework 4.7.2/4.8.1、.NET Standard 2.0、.NET 10/11。
- **体积与内存占用**：**【未查到】**。
- **可借鉴点**
  - **它就是"温度/风扇/电压/功耗"的唯一可信开源来源**，TrafficMonitor 与 Sidebar Diagnostics 都用了它（两个 README 均有明示）。
  - **按硬件大类可独立开关**（`IsCpuEnabled` / `IsGpuEnabled` / `IsStorageEnabled` …）+ `UpdateVisitor` 遍历模型，天然支持"我们只采需要的几项"。
  - 命名空间式的层级（Hardware → SubHardware → Sensor），便于映射成配置里的传感器 ID。
  - **许可友好**：MPL 2.0，允许商业/闭源工程链接使用（【推断】基于 MPL 的 file-level copyleft 性质）。
- **不适合点**
  - **.NET 运行时**：Rust 项目接入等于背一个 .NET 运行时或走进程外桥接（【推断】）。
  - 需要管理员权限，且 TrafficMonitor README 明确记录过"开温度后崩溃/死机"的用户反馈 —— 稳定性风险真实存在（【事实】）。
- **链接**：<https://github.com/LibreHardwareMonitor/LibreHardwareMonitor> ｜ NuGet：<https://www.nuget.org/packages/LibreHardwareMonitorLib/>

### 2.2 OpenHardwareMonitor（OHM）

- **定位**：LHM 的上游/前身，同作者谱系的 Windows 硬件监控。
- **形态**：桌面 GUI + 库。
- **技术栈**：**【事实】** C#；GitHub 6,453 stars、1,315 forks；**最后 push 2024-07-13，未归档（archived=false），开放 issue 1,093 个，仓库无 license 字段**。
- **体积与内存占用**：**【未查到】**。
- **可借鉴点**：早期设计被 LHM 完整继承（传感器树、WMI/驱动读取策略），读 LHM 文档即可覆盖。
- **不适合点**：**【推断】** 事实上已停滞（两年多无提交 + 千余未处理 issue + 许可不明确），**新项目不应依赖**。选 LHM 不选 OHM。
- **链接**：<https://github.com/openhardwaremonitor/openhardwaremonitor>

### 2.3 HWiNFO（免费版）

- **定位**：Windows 上最全的闭源免费硬件信息/监控工具，也是第三方面板的"传感器后端"。
- **形态**：桌面 GUI（表格树）+ **共享内存（Shared Memory, SHM）** 对外供数据 + 可选 RTSS OSD。
- **技术栈**：**【未查到一手来源】** —— 官网 `hwinfo.com` 与软体站均返回 HTTP 403（Cloudflare 人机校验），本次无法读取官方页面。
  - **【事实（二手）】** 第三方项目明确记录它通过 **Shared Memory** 对外供数：`habibrehmansg/infopanel`（"designed to work with HWiNFO sensors via Shared Memory (SHM)"）。
  - **【事实（二手）】** 免费版的 Shared Memory Support 有**时长限制**，社区有专门脚本在到期前重启 HWiNFO 以续期：`SoFMeRight/HWiNFO_Refresh`（"terminating and relaunching HWiNFO before the 12 hour timer is exhausted for free users… versions past 6.42"）。
  - 以上两条均为二手来源，**版本号与"12 小时"细节标记为待核实**。
- **体积与内存占用**：**【未查到】**。
- **可借鉴点**
  - **共享内存作为传感器总线**：主程序只负责采，展示端只管读 —— 解耦彻底。若我们未来想支持"专业用户用 HWiNFO 采温度"，对接 SHM 是最低成本方案（【推断】）。
  - **它的存在本身说明"温度采集值得外包"**：不要自己写驱动级传感器访问。
- **不适合点**：闭源、免费版 SHM 限时、安装体积大、需要常驻第二个程序；对"极轻量单 exe"是反向目标。
- **链接**：<https://www.hwinfo.com/>（本次访问 403，未取得原文）｜ InfoPanel：<https://github.com/habibrehmansg/infopanel> ｜ HWiNFO_Refresh：<https://github.com/SoFMeRight/HWiNFO_Refresh>

### 2.4 MSI Afterburner + RivaTuner Statistics Server（RTSS）

- **定位**：显卡超频 + 游戏内 OSD 性能覆盖层的事实标准组合。
- **形态**：**游戏内叠加层（OSD）**，不是桌面常驻面板。
- **技术栈（架构）**：**【事实（二手）】** 二者是**客户端-服务端**关系：Afterburner 作为传感器聚合器，通过**共享内存**把文本交给 RTSS，RTSS 用图形 hook 在 DX/Vulkan 帧内绘制 OSD；RTSS 也可独立使用（帧率限制器 + FPS/帧时间曲线）。
  - 来源：[rivatuner.org 对比文章](https://www.rivatuner.org/blog/rivatuner-vs-msi-afterburner-difference-explained)（第三方站点，非 MSI 官方；MSI 官方页 `msi.com/Landing/afterburner` 本次返回 403）。
  - **【事实】** GitHub 上未见官方源码仓库（本次检索未命中）。
- **体积与内存占用**：**【未查到】**。
- **可借鉴点**
  - **"采集进程"与"渲染进程"分离 + 共享内存传值**：这正是我们做"可选温度模块"时最干净的边界（【推断】）。
  - **OSD 的可读性设计**：等宽数字、半透明描边、固定列宽 —— 小尺寸下最有效的三种排版手段。
  - 只在**有游戏/前台全屏**时激活的 "hook 才加载" 策略，值得借鉴为"无变化不刷新"。
- **不适合点**
  - 为**游戏内 3D 叠加**设计，需要注入/挂接图形管线；桌面 2D 面板完全不需要这么重。
  - hook 有触发反作弊/兼容性问题的风险（社区常见，本次未取得一手证据，标记【待核实】）。
  - 闭源、只能通过 GUI 配置，无法脚本化。
- **链接**：<https://www.msi.com/Landing/afterburner>（403）｜ <https://www.rivatuner.org/blog/rivatuner-vs-msi-afterburner-difference-explained>

---

## 3. 终端 / Web / 跨平台监控

### 3.1 btop（btop++）

- **定位**：终端里的"游戏化"资源监视器，bashtop/bpytop 的 C++ 续作。
- **形态**：终端 TUI。
- **技术栈**：**【事实】** C++23；Apache-2.0；支持 Linux/macOS/FreeBSD/NetBSD/OpenBSD；**README 明确写 "Windows support is not in the plans as of now"**（Windows 另有独立分支 `btop4win`）；GPU 监控通过 NVML（NVIDIA）/ ROCm SMI（AMD）动态加载；配置为 TOML，`update_ms` 默认 2000 ms。
- **体积与内存占用**：**【未查到】** 官方未公布；README 说明发行版提供 musl 静态二进制。
- **可借鉴点（本项目排版的主要参考）**
  - **图元用 Unicode 盲文（braille）/方块字符**做高分辨率折线图，在极小高度里塞进趋势 —— 对 200px 窄条同样适用（可以换成 GPU 几何图元）。
  - **每个 box 独立可配置**（`shown_boxes = "cpu mem net proc"`、`presets`、`graph_symbol_*`），布局与图形风格全部数据驱动。
  - **阈值配色**：`--gpu-util-thresh th1 th2`（nvitop）与 btop 的渐变配色，说明"按阈值分段上色"是行业默认做法。
  - **采样间隔默认 2s**，并建议"2000 ms 或以上以获得更好的图采样"—— 直接反驳"1s 以下刷新型"仪表盘。
- **不适合点**：终端交互范式（键盘/鼠标菜单、进程操作）与桌面常驻面板无关；Windows 非官方支持。
- **链接**：<https://github.com/aristocratos/btop> ｜ Windows 分支：<https://github.com/aristocratos/btop4win>

### 3.2 bottom（btm）

- **定位**：跨平台可定制的终端进程/系统监视器。
- **形态**：终端 TUI（含 htop 风格的 basic mode）。
- **技术栈**：**【事实】** Rust；**官方支持 Windows (x86_64 / i686)**，另有 Linux/macOS；组件化 widget（CPU、内存/交换/缓存/VRAM、网络、温度、磁盘 IO、GPU、电池、进程）；配置支持 CLI 参数 + 配置文件 + 布局/列/主题定制。
- **体积与内存占用**：**【未查到】**。**【事实】** 以 crates.io 的 `bottom` crate 分发，也可 `cargo install`。
- **可借鉴点**
  - **Rust 在 Windows 上做系统监控已被验证可行**（这是我们技术选型最直接的证据）。
  - **widget 独立刷新 + 布局可编排**的配置模型（`layout`）值得照抄成我们的 `[cpu] [mem] [net] [disk]` 段。
  - 提供 `--basic` 这种"低配模式" —— 说明"功能降级开关"是刚需。
- **不适合点**：仍是终端 UI，无法常驻桌面；进程管理功能我们不需要。
- **链接**：<https://github.com/ClementTsang/bottom> ｜ 文档：<https://bottom.pages.dev>

### 3.3 htop

- **定位**：经典终端进程查看器（交互式）。
- **形态**：终端 TUI（ncurses）。
- **技术栈**：**【事实】** 文本模式应用，依赖 ncurses；当前版本支持 Linux、FreeBSD、NetBSD、OpenBSD、DragonFly BSD、macOS、Solaris —— **不含 Windows**（[htop.dev](https://htop.dev/)）。
- **体积与内存占用**：**【未查到】**（以发行版包为准）。
- **可借鉴点**：**进程列表的信息密度范式**（固定列宽、颜色编码、树状层级）—— 若未来窄条要显示"Top N 进程"，照它排。
- **不适合点**：无 Windows 支持、无图形层、无桌面常驻能力；对我们的形态几乎零复用。
- **链接**：<https://htop.dev/> ｜ <https://github.com/htop-dev/htop>

### 3.4 Glances

- **定位**：跨平台"一眼看全"的系统监控，带 TUI / WebUI / REST API / MCP。
- **形态**：终端 TUI + Web 仪表盘（`http://localhost:61208`）+ 客户端/服务端模式。
- **技术栈**：**【事实】** Python（要求 3.11+），LGPL v3；核心依赖 `psutil`；支持 Windows/macOS/Linux/BSD；插件化（cpu、mem、diskio、fs、gpu、network、sensors、containers…）；**阈值告警 + 多路导出**（CSV/JSON/InfluxDB/Prometheus/MQTT/Kafka…）；Glances 5 新增 **MCP server**，并可从 Python 直接 `from glances import api` 读取。当前稳定版 4.5.9，5.0 处于 beta。
- **体积与内存占用**：**【未查到】**。**【推断】** Python + psutil 常驻，基线内存不会是"个位数 MB"级别（未实测）。
- **可借鉴点**
  - **"数据层 / 展示层 / 导出层"三分离**：同一份采集结果既能 TUI 又能 Web 还能推 InfluxDB —— 我们的采集层也应可被 `--json`/HTTP 复用（未来做手机看板/Linux 端口时省事）。
  - **阈值即配置**：`limits` / `alerts` 内建在插件里，而不是写死在 UI。
  - **`--stdout-json`/`--stdout-csv`** 这种"机器可读输出"是评测与自测的利器。
- **不适合点**：Python 运行时 + 依赖多，与"极轻量单 exe"冲突；Web 化不是我们的形态。
- **链接**：<https://github.com/nicolargo/glances> ｜ 文档：<https://glances.readthedocs.io>

### 3.5 nvitop

- **定位**：NVIDIA GPU 进程查看器（"nvidia-smi 的增强交互版"）。
- **形态**：终端 TUI（monitor mode）+ 可复用 Python API + exporter。
- **技术栈**：**【事实】** Python 3.8+，**直接调 NVML Python bindings**（不解析 `nvidia-smi` 文本），psutil 取主机进程，curses 绘制，异步多线程采集，`TTLCache` 缓存；**支持 Linux 与 Windows**；API 部分 Apache-2.0、CLI 部分 GPL-3.0；默认 `--interval 2` 秒。
- **体积与内存占用**：**【未查到】**。
- **可借鉴点**
  - **GPU 指标准确性清单**：`gpu_utilization`（SM 占用）与 `memory_utilization`（显存带宽占用）是**两个不同指标**，很多面板混为一谈 —— 我们要区分开。
  - **"直接调库，不解析命令行输出"**：这是数值准确性的关键原则。
  - **只读模式 `--readonly`**：常驻面板应默认无副作用。
  - 稀疏查询 + TTL 缓存：GPU 指标不必每次全量拉。
- **不适合点**：终端形态 + Python 运行时；仅 NVIDIA（AMD/Intel 需另找方案）。
- **链接**：<https://github.com/XuehaiPan/nvitop> ｜ 文档：<https://nvitop.readthedocs.io>

### 3.6 ActivityWatch

- **定位**：本地优先的时间/行为追踪（"记录你做了什么"），不是硬件监控。
- **形态**：后台 watcher + 本地服务端（REST API）+ Web 前端仪表盘。
- **技术栈**：**【事实】** 以 Python 为主（`aw-server` 默认 Python 实现），另有 Rust 版 `aw-server-rust`（定位为未来默认）；模块化 watcher（`aw-watcher-window` 记录前台窗口标题、`aw-watcher-afk` 检测键鼠离开）；数据模型是 **bucket + event + heartbeat**，配 REST API 与查询语言；跨平台含 Windows/Android。
- **体积与内存占用**：**【未查到】**。**【推断】** 多进程（server + 多个 watcher）+ Web UI，常驻开销偏大。
- **可借鉴点**
  - **本地时间序列存储 + 查询接口**：如果我们的窄条要做"今日峰值/近 7 天趋势"，可以直接照它的 bucket/heartbeat 模型做轻量本地存储。
  - **heartbeat 合并策略**：高频采样 → 去重合并为"活动段"，是省磁盘与省 CPU 的经典手法。
  - **watcher 插件化 + 独立进程**：某个采集器崩了不影响主进程 —— 我们的"可选温度模块"可以照此做进程隔离。
- **不适合点**：目标完全不同（行为追踪 vs 实时资源）；Web UI + 多进程架构太重。
- **链接**：<https://github.com/ActivityWatch/activitywatch> ｜ 文档：<https://docs.activitywatch.net>

---

## 4. `sysinfo` 系（Rust 侧基础件）

- **定位**：Rust 生态最主流的系统信息库，是很多 Rust 监控工具的数据底座。
- **形态**：库（library），不是应用。
- **技术栈**：**【事实】** Rust，MIT 许可；支持 Windows / Linux / macOS / FreeBSD / NetBSD / Android / iOS / Raspberry Pi；Windows 后端依赖 `windows` crate（feature 里可看到 `Win32_System_Performance`、`Win32_System_ProcessStatus`、`Win32_Storage_FileSystem` 等）；默认 feature 分组为 `component`（温度等）、`disk`、`gpu`、`network`、`system`、`user`；最新 0.40.5（2026-11-30），累计 274 个版本。
- **体积与内存占用**：**【事实】** crates.io 上 0.40.5 源码包 `crate_size = 312,704` 字节（≈305 KB，**这是源码包体积，不是运行内存**），总下载量 262,742,004 次。**【未查到】** 运行期内存基线（取决于你是否 `System::new_all()` 并保留全部进程对象）。
- **可借鉴点**
  - **`refresh_specifics(...)` 只刷需要的部分**，官方 README 明确说这样性能好得多 —— 我们应只开 `system` + `network` + `disk` +（可选）`component`/`gpu`。
  - **复用同一个 `System` 实例**（很多指标依赖前后两次采样的差值），正好匹配"常驻进程 + 定时采样"。
  - **`MINIMUM_CPU_UPDATE_INTERVAL`** 约束了 CPU 采样下限 —— 这决定了我们的最小刷新周期，不要妄想 100 ms。
  - **窗口/托盘/置顶** 这类 Win32 工作交给 `windows` crate（Zebar 也是 Rust 主进程 + 前端），不必自己 bindgen。
- **不适合点**
  - GPU 指标覆盖面有限（`gpu` feature 主要走 DXGI/性能计数器），**显存占用/温度/功耗仍需 NVML 或 LHM 补齐**（【推断】，需实测确认）。
  - 温度不能保证有值：官方 README 提到虚拟机/容器环境（Docker、WSL）拿不到 `hwmon`/`thermal` 数据 —— Windows 上同理，**温度必须是"可能缺失"的一等公民**。
- **风险备注**：`sysinfo` 0.40.x 要求 `rustc >= 1.95`（**【事实】** README 与 crates.io `rust_version` 字段），版本更新较快（一年内 0.36→0.40），**API 破坏性变更是常态**，需要锁版本。
- **链接**：<https://github.com/GuillaumeGomez/sysinfo> ｜ 文档：<https://docs.rs/sysinfo> ｜ crate：<https://crates.io/crates/sysinfo>

---

## 5. 横向对比表

| 项目 | 形态 | 技术栈 | 许可 | 体积 / 内存（公开数据） | 对本项目最大价值 | 主要不适合点 |
|---|---|---|---|---|---|---|
| Rainmeter | 桌面挂件引擎 | C++ / Win32 | GPL-2.0 | 【未查到】官方仅称 "minimal system resources" | 引擎/皮肤分离、度量复用、字段级布局配置 | 通用脚本引擎过重；监控链路依赖第三方插件 |
| TrafficMonitor | 悬浮窗 + 任务栏内嵌 | C++ / MFC | NOASSERTION（README 挂 Anti-996 徽章） | 【未查到】；官方承认开硬件监控后 CPU/内存上升 | 双版本降级策略、任务栏窄条实践、skin.ini 粒度 | 技术栈老旧；温度功能已外移且停止维护 |
| Sidebar Diagnostics | 全高侧栏 | C# / WPF (.NET 4.7.2) | GPL | 【未查到】 | 指标清单、告警阈值、多 DPI 坑位 | 竖栏布局不可复用；强依赖管理员权限 |
| YASB | 顶部状态栏 | Python + QML | 【未查到】 | 【未查到】 | 栏的分区模型、主题化、widget 插件 | Python+QML 运行时重 |
| Zebar | 桌面 widget / 栏 | Rust + TS (WebView2) | 【未查到】 | 【未查到】 | **provider 抽象 + 独立刷新间隔** | WebView2 常驻开销；双栈维护 |
| LibreHardwareMonitor | 传感器库 + GUI | C# / .NET | MPL-2.0 | 【未查到】 | **温度/风扇/功耗的唯一可信开源来源** | 需 .NET；部分传感器需管理员权限 |
| OpenHardwareMonitor | 传感器库 + GUI | C# | 仓库无 license 字段【事实】 | 【未查到】 | 历史设计参考 | 两年无提交、1,093 个开放 issue |
| HWiNFO | GUI + 共享内存 | 闭源 | 专有（免费版） | 【未查到】 | 共享内存作为传感器总线 | 免费版 SHM 限时；需第二个常驻进程 |
| MSI AB + RTSS | 游戏内 OSD | 闭源 | 专有（免费） | 【未查到】 | 采集/渲染分离、共享内存传值、OSD 排版 | 图形 hook 太重且有兼容风险 |
| btop | 终端 TUI | C++23 | Apache-2.0 | 【未查到】 | **趋势图图元、box 独立配置、阈值配色、2s 采样** | 不支持 Windows 官方；终端范式 |
| bottom | 终端 TUI | Rust | 【未查到】 | 【未查到】 | Rust+Windows 可行性证据、widget 布局配置 | 终端形态 |
| htop | 终端 TUI | C / ncurses | 【未查到】 | 【未查到】 | 进程列表高密度排版 | 无 Windows 支持 |
| Glances | TUI + Web + API | Python (psutil) | LGPL-3.0 | 【未查到】 | 采集/展示/导出三分离、阈值即配置、JSON 输出 | Python 运行时与依赖 |
| nvitop | 终端 TUI + API | Python (NVML) | API Apache-2.0 / CLI GPL-3.0 | 【未查到】 | GPU 双口径（SM vs 显存带宽）、直调库 | 仅 NVIDIA；终端形态 |
| ActivityWatch | watcher + 服务 + Web | Python（Rust 服务端另版） | 【未查到】 | 【未查到】 | bucket/heartbeat 时间序列模型、Watcher 进程隔离 | 目标不同、架构偏重 |
| sysinfo | Rust 库 | Rust（windows crate 后端） | MIT | 源码包 ≈305 KB；运行内存【未查到】 | **refresh_specifics 按需采集、实例复用、采样下限** | GPU/温度覆盖不足；API 变动快 |

> 说明：表中「许可」列的空白/`【未查到】` 表示本次未从一手来源确认（GitHub API 的 `license` 字段为空，或未读取到 LICENSE 文件），**不是**"无许可"的结论，后续落地前需逐个复核。

---

## 6. 关于"内存占用"的诚实结论

- 本轮调研中，**没有一个项目在 README / 官网给出可引用的常驻内存基线**（Rainmeter 只有 "minimal" 的定性说法，TrafficMonitor 只有"会更高"的定性警告）。
- 网上零散的"XX 占 20MB / 100MB"多为单机截图，**无可复现条件**（皮肤数量、显示器数量、是否开温度、是否开 GPU 轮询都会显著改变结果），因此本文**不引用任何此类数字**。
- 建议后续自测协议（本项目落地时执行，并写进 README）：
  1. 平台：Windows 11 24H2+，单屏 1440×200 窄条 + 1 台主屏，开启 HDR 与否分别测。
  2. 指标：`Working Set`、`Private Bytes`、`CPU Time 增量/分钟`、GDI/USER 句柄数、GPU 进程内存。
  3. 工况：空载 10 分钟、连续播放视频 10 分钟、开温度采集 10 分钟，三组对照。
  4. 采样工具：`Get-Counter`（`\Process(...)\Working Set - Private`）或自带 `/debug` 面板。
  5. 目标（**【推断】**，待实测校准）：Private Bytes < 30 MB、空载 CPU < 0.3%、句柄数稳定无泄漏。

---

## 7. 本项目应借鉴的 5 个设计决策

### 决策 1：技术栈走「原生 Rust + Win32/Direct2D」，明确不做 WebView 壳

- **依据**：Zebar（Rust + WebView2）是最接近我们形态的开源项目，但官方自称只是 "similar to Electron, but more lightweight"，等于承认 WebView 有成本；YASB（Python+QML）、Glances（Python）、Glances/ActivityWatch 的多进程架构都与"极轻量常驻"相悖。
- **落地**：`windows` crate + `windows-rs` 的 Win32 分层窗口（`WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE`）；渲染用 Direct2D/DirectWrite（可退化为 GDI+/Skia）；采集用 `sysinfo`（锁版本）+ 必要的 Win32/PDH 直调。
- **明确不做**：Electron、Tauri 的 WebView 方案、Python 运行时。

### 决策 2：数据采集分层，温度/风扇/功耗做成「可选外部桥」

- **依据**：TrafficMonitor 把温度功能从主程序剥离并宣布不再维护；Sidebar Diagnostics 强依赖 LHM + 管理员权限；HWiNFO 免费版 SHM 还限时；OpenHardwareMonitor 已停滞。
- **落地**（三层）：
  1. **零依赖层（默认全开）**：CPU 占用/频率（`GetSystemTimes`/PDH）、内存与提交（`GlobalMemoryStatusEx`）、网络吞吐（`GetIfTable2`/PDH）、磁盘 IO（PDH）、进程 TopN（`Toolhelp`/PDH）、GPU 利用率与显存（NVML，若存在 nvml.dll）。
  2. **可选桥（用户显式开启）**：优先读 HWiNFO 共享内存（无需我们提权，用户自己维护 HWiNFO）；其次可选 LibreHardwareMonitor 的 Web 服务/子进程。
  3. **绝不内置**：驱动级传感器访问、需要管理员权限的内核查询。
- **验收**：无 HWiNFO / 无管理员权限时，面板**功能可用、只是温度字段显示 `--`**，不能崩、不能弹 UAC。

### 决策 3：刷新策略「对齐时钟 + 按需重绘 + 分级间隔」

- **依据**：btop 默认 `update_ms = 2000` 并建议"2000ms 或以上以获得更好采样"；nvitop 默认 `--interval 2`；Zebar 各 provider 独立 `refreshInterval`（1000–5000 ms）；`sysinfo` 有 `MINIMUM_CPU_UPDATE_INTERVAL` 下限。
- **落地**：
  - **分级**：CPU / 网络 1 s；内存 / GPU 1–2 s；磁盘 2 s；温度 3–5 s；日期时间 1 s（文本变化时才重绘）。
  - **对齐**：用 `SetTimer`/等待到整秒边界采样，避免与系统其它轮询叠加成尖峰。
  - **脏矩形**：只有数值字符串变化才重绘该槽位；整条仅在主题/DPI 变化时全量重绘。
  - **不可见即暂停**：显示器休眠/锁屏/被全屏独占时降低频率或挂起（参考 RTSS "有游戏才 hook"的思路）。

### 决策 4：布局与主题「声明式配置 + 固定槽位 + 等宽数字」

- **依据**：Rainmeter `skin.ini`（每项颜色/字体/位置可单独指定）、TrafficMonitor `skin.ini/xml`（v1.72+ 支持逐项颜色）、btop 的 `shown_boxes`/`presets`/`theme`、YASB 的主题化，都证明"布局外置"是这类工具的生命线。
- **落地**：
  - 配置文件（TOML）描述：`[[slot]] id="cpu" x=0 w=180 align=left`、`format="CPU {v:>5.1}%"`、`theme.warn=…`、`theme.crit=…`。
  - **渲染层强制 tabular figures**（等宽数字槽位），并在数值跨越位数（9.9% → 10.0%）时**不改变宽度**，杜绝抖动。
  - 提供 2–3 个内置预设（`minimal` / `tech` / `dense`），对应不同的"信息密度/留白"取舍。
  - 1440×200 的分区建议（**【推断】**）：左侧「时钟 + 日期 + 主机名」约 260 px；中部「CPU / 内存 / GPU / 网络」四块主指标（各带 24–40 px 高迷你趋势线）；右侧「温度 / 磁盘 / 顶部进程」次级信息。

### 决策 5：分发与权限「便携单 exe + 免管理员优先 + 可观测自检」

- **依据**：TrafficMonitor 的 Lite（免管理员）成为主推版本；Sidebar Diagnostics 必须管理员；LibreHardwareMonitor 部分传感器需管理员；ActivityWatch 用进程隔离避免单点崩溃。
- **落地**：
  - 单文件 `dashboard.exe`（`#![windows_subsystem = "windows"]`），配置与日志放 `%APPDATA%\Dashboard\`，**不需要安装器、不写注册表**（可选提供 MSI）。
  - **默认免提权**；需要温度时引导用户启用外部桥，而不是自己申请 UAC。
  - 内置 `/debug` 面板与 `/dump-json`（照抄 Glances `--stdout-json` 的思路）：显示每路采集耗时、失败原因、句柄/内存自监控 —— 既是自测工具，也是"数值可信"的对外证明。
  - 单实例守卫 + 崩溃自动重启（看门狗），避免窄条"悄悄消失"。

---

## 8. 未查到 / 需后续核实项（诚实清单）

| # | 待核实项 | 现状 |
|---|---|---|
| 1 | 各项目的实际常驻内存 / 体积 | 全部【未查到】官方口径；需自测（见 §6 协议） |
| 2 | HWiNFO 官方功能页与免费版限制原文 | 官网与软体站均 403（Cloudflare） |
| 3 | MSI 官方 Afterburner 页面原文 | `msi.com` 返回 403 |
| 4 | Rainmeter 文档站（docs.rainmeter.net）具体 measure/插件细节 | 本网络下持续超时/无法访问 |
| 5 | bottom / YASB / Zebar / ActivityWatch / htop 的许可证 | GitHub `license` 字段为空或未读取到 LICENSE |
| 6 | RTSS 图形 hook 的反作弊/稳定性争议的一手证据 | 仅有社区常识，未取得可引用来源 |
| 7 | `sysinfo` 在 Windows 上 GPU/温度的实际覆盖度 | 需在本机跑一次 feature 全开的采样验证 |
| 8 | Rainmeter 具体监控皮肤（如 HWiNFO 系皮肤）的维护状况与内存表现 | 未取得可引用原文 |

---

## 9. 引用清单

- Rainmeter 官网：<https://www.rainmeter.net/>
- Rainmeter 仓库（C++ / GPL-2.0 / 6,197 stars）：<https://github.com/rainmeter/rainmeter>
- TrafficMonitor（README、版本对比、硬件监控风险）：<https://github.com/zhongyang219/TrafficMonitor>
- TrafficMonitor 插件仓库：<https://github.com/zhongyang219/TrafficMonitorPlugins>
- Sidebar Diagnostics（C# WPF、.NET 4.7.2、LHM 数据源）：<https://github.com/ArcadeRenegade/SidebarDiagnostics>
- LibreHardwareMonitor（MPL-2.0、.NET 目标框架、管理员权限说明）：<https://github.com/LibreHardwareMonitor/LibreHardwareMonitor>
- LibreHardwareMonitorLib（NuGet）：<https://www.nuget.org/packages/LibreHardwareMonitorLib/>
- OpenHardwareMonitor（仓库元数据：最后 push 2024-07-13、1,093 open issues）：<https://github.com/openhardwaremonitor/openhardwaremonitor>
- HWiNFO 官网（本次 403）：<https://www.hwinfo.com/>
- InfoPanel（HWiNFO Shared Memory 用法）：<https://github.com/habibrehmansg/infopanel>
- HWiNFO_Refresh（免费版 SHM 限时的二手记录）：<https://github.com/SoFMeRight/HWiNFO_Refresh>
- MSI Afterburner（官方页，本次 403）：<https://www.msi.com/Landing/afterburner>
- RivaTuner/RTSS × Afterburner 架构说明（第三方）：<https://www.rivatuner.org/blog/rivatuner-vs-msi-afterburner-difference-explained>
- btop（C++23、Apache-2.0、Windows 不在计划内）：<https://github.com/aristocratos/btop>
- btop4win：<https://github.com/aristocratos/btop4win>
- bottom（Rust、官方支持 Windows）：<https://github.com/ClementTsang/bottom>
- bottom 文档：<https://bottom.pages.dev>
- htop（ncurses、支持平台列表）：<https://htop.dev/>
- Glances（Python、LGPL-3、WebUI/REST/MCP）：<https://github.com/nicolargo/glances>
- Glances 文档：<https://glances.readthedocs.io>
- nvitop（NVML 直调、Windows 支持、双许可）：<https://github.com/XuehaiPan/nvitop>
- nvitop 文档：<https://nvitop.readthedocs.io>
- ActivityWatch（bucket/heartbeat、watcher、Rust 服务端）：<https://github.com/ActivityWatch/activitywatch>
- ActivityWatch 文档：<https://docs.activitywatch.net>
- sysinfo（MIT、0.40.5、274 版本、262.7M 下载）：<https://github.com/GuillaumeGomez/sysinfo>
- sysinfo crate 元数据：<https://crates.io/crates/sysinfo> ｜ 文档：<https://docs.rs/sysinfo>
- Zebar（Rust + TS、providers、WebView2）：<https://github.com/glzr-io/zebar>
- YASB（Python + QML、Windows 状态栏）：<https://github.com/amnweb/yasb> ｜ 文档：<https://docs.yasb.dev>
