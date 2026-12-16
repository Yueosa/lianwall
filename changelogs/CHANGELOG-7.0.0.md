# LianWall 7.0.0

发布日期：2026-12-16

## 原生多屏架构（Output-First）

- 内置 Vulkan/libplacebo/FFmpeg 渲染引擎全面重构为 **Output-First 多输出架构**：单实例 `lianwalld` 并发驱动所有活跃 Wayland 显示器，支持横屏/竖屏混合排布与不同刷新率/分辨率的独立播放管线。
- 每台显示器持有独立的播放模式（`Video`/`Image`）、当前壁纸、浏览器式历史栈（`prev`/`next`）、自动轮换定时器、暂停状态及 VRAM 降级恢复状态；自动扫描并将各屏状态持久化至 `$XDG_DATA_HOME/lianwall/outputs.json`，重启后按屏恢复。
- 新增 `[multi_output]` 配置节：支持 `multi_output.primary` 指定默认主屏，以及 `multi_output.outputs.<NAME>` 为单屏覆盖 `mode`、`interval_secs`、`fit`、`decode`。
- 输出发现接入 `zxdg_output_v1`（附 `wl_output::geometry` 回退），`GetOutputs` 新增逻辑坐标与尺寸字段（`x`、`y`、`logical_width`、`logical_height`），零额外 Wayland roundtrip 即可为 GUI 提供真实物理拓扑坐标。

## Hooks、VRAM 保护与协议扩展

- Hook 系统新增多屏作用域支持：`output` 字段省略时默认仅响应主屏（确保既有 `matugen` / 主题脚本零修改平滑迁移），支持显式输出列表或 `["*"]` 匹配全部屏幕；同时新增 `LIANWALL_OUTPUT` 与 `LIANWALL_IS_PRIMARY` 环境变量。
- 显存保护与手动覆盖（`downgrade` / `upgrade` / `reset`）扩展至全部活跃输出，降级时统一切为静态壁纸，显存恢复后各自还原原视频播放状态。
- Socket 协议新增单屏与批量接口：`GetOutputPlayback`、`SetOutputWallpaper`、`SetOutputMode`、`NextOutputWallpaper`、`PrevOutputWallpaper`、`SetOutputRotation`、`StepAllOutputs` 及显式订阅事件 `output_changed`；所有既有单屏命令、订阅事件与默认状态摘要继续保持兼容并路由至主屏。
- CLI 全面支持 `--output <NAME>` 与 `--all` 标志，新增 `lianwall output <NAME>` 单屏状态查询及对应 `--json` 契约输出。
- 优化视频媒体几何探测，跳过全帧 `ffprobe` 解码以显著降低大库加载与切换延迟。

## 升级与运行

- 请配套升级 `lianwall` / `lianwalld` **7.0.0** 与 `lianwall-gui` **3.0.0**，先正常停止旧 `lianwalld` 再启动新版。
- 既有 `hooks.toml` 无需修改：未配置 `output` 过滤的规则默认只在主屏切换壁纸时触发。
- 外部后端（`awww` / `mpvpaper`）继续保留为可选单屏统一模式，不接受显式单屏多输出指令；若需多屏独立控制，请在配置或 GUI 设置页将视频/图片后端切至 `native`。
- 当前 x86_64 发行二进制要求 GLIBC ≥ 2.39、`libplacebo.so.387`、FFmpeg 9（`avformat`/`avcodec` 63、`avutil` 61、`swscale` 10）以及 Vulkan loader、Wayland、lcms2；其他 ABI 请从源码构建。Arch Linux 用户可通过 `lianwalld-bin` 和 `lianwall-bin` 更新。

## 验证

已完成全工作区单元测试与集成测试（core 83+1 / cli 17 / daemon 67+13）、`--no-default-features` 构建检查、Hyprland 双屏（`DP-1` 2560×1440 横屏 + `HDMI-A-1` 1080×1920 竖屏）真实多输出与既有 `hooks.toml` / `matugen` 主题联动验收，以及与 `lianwall-gui 3.0.0` 的联合冒烟验证。
