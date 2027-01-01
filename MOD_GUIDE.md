# Smooth 非官方修改版说明（HyperGlass 液态玻璃 + 中音多源歌词 + 逐字动效）

> [!IMPORTANT]
> **非官方修改版声明（GNU GPL v3 合规声明）**
>
> 本仓库是 [`fursonek/smooth`](https://github.com/fursonek/smooth)（`v0.7.1`）的**非官方社区修改分支**，并非 `fursonek` 官方发布版本。
> - 本修改版严格延续原项目的 **GNU GPL-3.0-only** 协议，完整公开全部修改源码并保留原始 `LICENSE` 与原作者版权声明。
> - HyperGlass 液态玻璃着色器与光学模型移植自 [`gelenmedya/rustyfiles`](https://github.com/gelenmedya/rustyfiles)（MIT License, Copyright © 2026 Özer Güzel）及 [`tomacco/amazing-glass`](https://github.com/tomacco/amazing-glass)（MIT License, © 2026 Ivan Tomac），完整许可原文见 [`THIRD_PARTY_LICENSES.md`](THIRD_PARTY_LICENSES.md)。
> - **音乐平台接口合规说明**：QQ 音乐、网易云音乐、酷狗公开搜索与歌词接口**仅用于实时匹配并在本地界面显示同步歌词**，不缓存、不二次分发歌词资源，不绕过任何付费音频或 DRM 保护；当上述接口不可用时会自动降级回落至 `LRCLIB`。

---

## 一、改了什么（完整功能与源码改动清单）

### 1. 1:1 复刻 RustyFiles「玻璃和透明度」全套材质与液态玻璃引擎
- **全新 D3D11 HyperGlass 渲染引擎**（`crates/compose/src/hyperglass.rs`、`crates/compose/src/glass.hlsl`、`crates/compose/src/glass.rs`）：
  - 完整移植 RustyFiles 光学模型：Snell 定律物理边缘折射、Catmull-Rom/各向异性边缘采样、9 级 Jimenez 模糊金字塔、饱和度/对比度/亮度色阶映射、`-135°` 方向性高光边缘与内暗线。
  - 基于 DXGI Desktop Duplication 捕获桌面后方画面（配合 `WDA_EXCLUDEFROMCAPTURE` 避免自捕获），桌面静止时零 GPU 消耗；支持单显示器共享模糊金字塔与 HDR 自动色调映射。
  - 完整支持 RustyFiles 奶油 **亚克力（Acrylic）** 着色路径（`uEffect.y = 1.0`：20px 4-tap 模糊 + 细腻单色微噪点）。
- **「设置 → 外观 → 玻璃和透明度」全功能面板**（`crates/core/src/config.rs`、`crates/shell/src/views/settings.rs`、`crates/shell/src/views/menu.rs`、`crates/shell/src/overlay.rs`、`crates/shell/src/app.rs`）：
  - **玻璃效果（4 档范围预设）**：`全部使用玻璃效果` / `仅程序坞使用玻璃效果` / `关闭玻璃效果` / `自定义`。
  - **窗口背景 & 菜单背景（独立下拉）**：`Mica`、`Mica Alt`、`亚克力`、`纯色`、`HyperGlass (仅限 GPU)`，菜单额外支持 `与窗口相同`。
  - **HyperGlass 设置（5 滑块 + 2 开关 + 恢复默认值）**：
    - `磨砂` (`hg_frost`, 0–100)、`色调` (`hg_tint`, 0–100)、`边缘折射` (`hg_refraction`, 0–100)、`色彩饱和度` (`hg_saturation`, 0–100)、`表面覆盖` (`hg_surface`, 0–100)。`表面覆盖` 只控制大面板/窗口表面的 RustyFiles 窗口层与内容层遮罩；程序坞岛直接显示原始 HyperGlass，菜单使用 RustyFiles 弹窗玻璃的固定遮罩，不再给所有玻璃统一叠色，也不再连带修改卡片透明度。
    - `在最大化窗口中关闭边缘折射` (`hg_flat_maximized`)、`窗口在后台时暂停更新玻璃效果` (`hg_freeze_behind`)。
    - `恢复默认值` 一键恢复 RustyFiles 官方默认基准（`52 / 50 / 67 / 62 / 50`）。
  - 解除原版浅色模式 `crates/shapes/src/color.rs` 强行加厚公式（`1 - (1 - tint) * 0.62`）与 `0.30` 透明度下限，放宽至 `0.00 ~ 0.95`。

### 2. 中文音乐平台多源歌词 + 4 种 GPU 合成唱到哪里动效
- **多源聚合与精准匹配**（`crates/core/src/lyrics.rs`、`crates/shell/src/jobs.rs`、`crates/platform/src/web.rs`）：
  - 接入 **QQ 音乐**（`music_search_new_platform` + `fcg_query_lyric_new.fcg`）、**网易云音乐**（`api/search/get/web` + `api/song/lyric?lv=1&yv=1`，原生解析 **YRC 逐字时间轴**）、**酷狗音乐**（`krcs.kugou.com` + `lyrics.kugou.com`）与 **LRCLIB**。
  - 根据当前播放软件自动调整检索优先级，结合歌名、歌手、专辑、Live/现场版标签、剔除伴奏/翻唱杂项及曲目时长综合打分，优先采用逐字 YRC 歌词。
- **SMTC 时间轴对齐优化**（`crates/platform/src/media.rs`）：
  - 读取 `AlbumTitle` 用于区分同一首歌的不同现场/专辑版本；扣除 SMTC `StartTime` 偏移；将进度同步容差从 `1.5s` 收紧至 `0.35s`。
- **4 种可选歌词高亮动效**（`crates/compose/src/parts.rs`、`crates/compose/src/painter.rs`、`crates/shell/src/views/bar.rs`、`crates/shell/src/views/home.rs`、`crates/shell/src/surface.rs`）：
  - 前往 **设置 → 药丸 → 歌词动效** 可随时切换，同时作用于任务栏底部胶囊与主面板歌词列表：
    1. `逐字扫色 (Karaoke)`（默认）：基于 DirectComposition `InsetClip` GPU 关键帧动画，按逐字 YRC 或行时长从左到右平滑扫色。
    2. `柔光渐变 (Glow)`：高亮扫色并叠加柔和光晕。
    3. `底部进度 (Underline)`：随演唱进度绘制底部进度指示条。
    4. `整行静态 (Plain)`：关闭动效，保留经典整行显示。

### 3. 网易云音乐专项适配（解决 SMTC 时间轴为 0 问题）
- 放行 `duration == 0` 曲目的查词与匹配（`crates/core/src/lyrics.rs`、`crates/shell/src/app.rs`）。
- 在 `crates/platform/src/media.rs` 内置两级时间轴补全：
  1. 自动兼容标准 SMTC 时间轴（推荐搭配下方 `InfLink-rs` 获得毫秒级同步与进度条拖拽）；
  2. 若检测到 `cloudmusic.exe` 未提供 SMTC 时间轴，优先读取 BetterNCM `InfLink` 写入的实时进度，无插件时自动启用暂停感知本地播放时钟兜底。

---

## 二、适配了哪些音乐播放器？怎么操作？

### 1. QQ 音乐（Windows 客户端）
- **开箱即用**：QQ 音乐原生支持完整 Windows SMTC（含歌名、歌手、专辑、总时长与实时进度）。
- 直接在 Smooth 中开启 **设置 → 药丸 → 歌词** 即可自动匹配并同步，支持拖动进度条实时对齐。

### 2. 网易云音乐（Windows 客户端 — 强烈建议按以下 4 步配置）

> [!WARNING]
> **为什么网易云勾选自带的「开启 SMTC」仍然不同步或进度为 0？**
> 网易云音乐官方桌面版（含新版 64 位 V3）内置的「开启 SMTC」存在缺陷：**只推送歌名、歌手和播放状态，不推送曲目总时长（`EndTime = 0`）和实时播放进度（`Position = 0`）**。因此如果不装桥接插件，第三方工具只能盲猜计时，无法感知缓冲延迟与手动拖进度条。

要实现**毫秒级同步 + 拖动进度条秒跟 + YRC 逐字扫色**，按下面步骤操作（适配网易云 **V3 `3.1.20 ~ 3.1.41` x64**）：

1. **安装 64 位 BetterNCM**：
   - 前往 [BetterNCM 1.3.4 Release](https://github.com/std-microblock/chromatic/releases/tag/1.3.4) 下载 **64 位** `BetterNCMII.dll`（注意：网易云 3.x 是 64 位，**不要**下载 32 位 `BetterNCMII86.dll`；若你此前从 2.10 升级到 3.x，旧的 32 位 `msimg32.dll` 会自动失效，必须替换成 64 位版）。
   - 关闭网易云音乐，将 `BetterNCMII.dll` 重命名为 `msimg32.dll` 并放入网易云安装目录（默认 `C:\Program Files (x86)\Netease\CloudMusic\msimg32.dll`）。
   - 也可直接使用官方 [BetterNCM-Installer](https://github.com/std-microblock/BetterNCM-Installer/releases/latest) 自动识别架构安装。
2. **安装 `InfLink-rs` 插件（SMTC 进度桥接核心）**：
   - 前往 [apoint123/inflink-rs Releases](https://github.com/apoint123/inflink-rs/releases/latest) 下载最新的 `InfLink-rs.plugin`。
   - 将 `InfLink-rs.plugin` 放入 `C:\betterncm\plugins\` 目录。
   - 若目录中此前装过旧版 `InfLink-1.1.1.plugin`，请先删除旧版以免冲突。
3. **关闭网易云自带的残血 SMTC（关键！）**：
   - 启动网易云音乐 → **设置 → 常规** → **取消勾选「开启 SMTC」**，让 `InfLink-rs` 独占输出标准完整 SMTC 时间轴（含 `Position`、`EndTime`、`Album`、封面与进度跳转）。
   - 点击右上角 BetterNCM 图标确认 `InfLink-rs` 的 SMTC 开关处于开启状态。
4. **享受实时同步**：
   - 重启网易云并播放任意歌曲，Smooth 会直接读取 `InfLink-rs` 推送的精确时间轴，切歌、暂停、拖动进度条全部毫秒级对齐。

*(补充：如果暂时不想装任何插件，Smooth 内置的本地时钟兜底也能直接搜词并播放歌词，但无法感知手动拖动进度条与起播缓冲误差。)*

### 3. 其他播放器（Spotify / Apple Music / 浏览器 / 酷狗等）
- 所有支持标准 Windows SMTC 时间轴的播放器均开箱即用；中文歌曲优先走网易云/QQ/酷狗，外文歌曲优先走 LRCLIB。

---

## 三、下载、校验与从源码编译

### 云端透明构建（GitHub Actions）
- 本仓库的 Release 二进制均由 GitHub Actions 在干净的官方 Windows 云端环境直接从公开源码执行 `cargo build --release` 自动生成，附带 `SHA256SUMS.txt` 与 GitHub Build Provenance 证明。
- **杀软误报说明**：自编译开源程序不含商业代码签名证书，Windows Defender / SmartScreen / 360 等杀毒软件可能出现常规误报；若从 Smooth 任务栏启动其他软件触发安全软件拦截，将 `smooth.exe` 加入杀毒软件信任区，或直接拉取源码本地自行编译验证即可。

### 本地从源码编译
```powershell
git clone https://github.com/murongjiyun/smooth.git
cd smooth
git checkout mod/hyperglass-lyrics
cargo build --release --locked -p smooth-shell
# 产物位于 target\release\smooth.exe
```

### 覆盖安装与回退建议
1. 建议先备份原版 `%LOCALAPPDATA%\Programs\Smooth\smooth.exe` 为 `smooth.exe.orig`。
2. 执行 `smooth.exe --quit` 优雅退出 Smooth 后替换新编译的 `smooth.exe` 并重新启动（或先运行 `smooth.exe --try` 试用，不影响系统任务栏）。
