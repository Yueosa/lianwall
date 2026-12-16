<div align="center">

# 🎬 LianWall

智能动态壁纸管理器 - 基于黄金角算法的壁纸轮换系统

[![Version](https://img.shields.io/badge/version-7.0.0-blue.svg)](https://github.com/Yueosa/lianwall/releases)
[![License](https://img.shields.io/badge/license-LianWall-green.svg)](LICENSE)
[![Platform](https://img.shields.io/badge/platform-Wayland-blueviolet.svg)](https://wayland.freedesktop.org/)

**面向 Linux Wayland 的个人工具，主要维护作者使用的 Hyprland 环境。**

awww/mpvpaper 需要合成器提供相应协议；不再承诺“全 Wayland / Linux / BSD 可用”。
其他合成器、发行版和显卡组合属于未经验证环境，欢迎反馈，但不承诺逐个平台适配。
7.0.0 内置引擎升级为原生多屏架构（每台显示器独立控制壁纸、模式与轮换）；awww/mpvpaper 仍为可选外部后端。请配套 GUI 3.0.0，升级与兼容性见[发行说明](changelogs/CHANGELOG-7.0.0.md)。

| 文档 | 说明 |
|------|------|
| [CHANGELOG](./CHANGELOG.md) | 大版本更新日志 |
| [DAEMON-API](./DAEMON-API.md) | Unix Socket 协议参考（供 GUI / 第三方集成使用） |
| [CLI-JSON](./CLI-JSON.md) | CLI `--json` 输出格式参考（供脚本和自动化使用） |
| [HOOKS](./HOOKS.md) | Hook 系统详细说明（事件列表、环境变量、示例） |

</div>

> **有记忆的智能壁纸轮换器** 🎯
> - 使用 **黄金角算法** 均匀遍历所有壁纸，避免重复
> - 刚播放过的壁纸自动进入"冷却队列"，短期内不会重复
> - 支持 **prev / next** 浏览器式前进/后退导航（播放历史）
> - **时间段目录**：通过文件夹命名控制壁纸在特定时间出现
> - **守护进程架构**：CLI 与 Daemon 分离，Unix Socket 通信
> - 支持 **动态壁纸**（内置视频或mpvpaper）和 **静态壁纸**（内置图片或awww）
> - 模式切换时自动播放新壁纸，无需手动 next
  - 显存监控：游戏高占用时自动降级为静态壁纸，支持 NVIDIA / AMD / 自定义脚本（Intel 等）

---

## 📦 安装

### 说明

你会看到两个二进制文件 `lianwalld (lianwall-daemon)` 和 `lianwall`

* 其中 `lianwalld` 是引擎核心, 负责真正的壁纸播放, 轮换
* 而 `lianwall` 是一个简单的命令行程序, 你可以通过他来控制 `lianwalld` 的各种行为, 例如:
    * 快速启动/退出
    * 切换壁纸/模式
    * ...

如果你不喜欢在命令行敲指令, 我们也提供了图形化界面程序

你可以在 [这里](https://github.com/Yueosa/lianwall-gui) 下载他

### 依赖

| 依赖 | 用途 | 安装 (Arch Linux) | 必需 |
|------|------|------|------|
| [mpvpaper](https://github.com/GhostNaN/mpvpaper) | 可选外部视频后端 | `paru -S mpvpaper` | ✗ |
| [awww](https://codeberg.org/LGFae/awww) | 可选外部图片后端 | `paru -S awww` | ✗ |
| Vulkan/Wayland/libplacebo/FFmpeg/lcms2 | 内置引擎运行库；需要兼容Vulkan驱动 | 见AUR依赖 | ✓ |
| nvidia-smi | NVIDIA 显存检测 | 随驱动安装 | ✗ |
| rocm-smi | AMD 显存检测 | `pacman -S rocm-smi-lib` | ✗ |
| 自定义脚本 | Intel 等其他 GPU 显存检测 | 用户自行编写 | ✗ |

### 编译

```bash
git clone https://github.com/Yueosa/lianwall.git
cd lianwall
cargo build --release

# 或者使用构建脚本
./build.sh
```

### 安装

```bash
# 安装两个二进制文件
cp target/release/lianwall ~/.local/bin/
cp target/release/lianwalld ~/.local/bin/
chmod +x ~/.local/bin/lianwall ~/.local/bin/lianwalld
```

或者使用一键安装脚本：

```bash
curl -fsSL https://raw.githubusercontent.com/Yueosa/lianwall/main/install.sh | bash
```

#### Arch Linux (AUR)

```bash
paru -S lianwall-bin   # 自动安装 lianwalld-bin 依赖
```

AUR会安装内置引擎运行库；只有选择外部后端时才需要额外安装awww或mpvpaper。

---

## 🚀 快速开始

### 1. 准备壁纸目录

默认路径（可在配置文件中修改）：
- 动态壁纸：`~/Videos/lianwall/`
- 静态壁纸：`~/Pictures/lianwall/`

### 2. 启动

```bash
lianwall start      # 启动守护进程（自动播放第一张壁纸）
lianwall status     # 查看状态
lianwall next       # 切换下一张
lianwall prev       # 回到上一张
```

### 3. 模式切换

```bash
lianwall switch          # 切换模式（Video ↔ Image）
lianwall mode video      # 切换到动态壁纸模式
lianwall mode image      # 切换到静态壁纸模式
```

切换模式后会**自动播放**对应模式的壁纸，无需手动 next。

---

## 🕐 时间段目录（高级功能）

目录时段限制自动轮换。手动设置以及启动时恢复该模式最近成功播放的壁纸可跨时段；恢复失败时再选择当前候选。

通过文件夹命名来控制壁纸在特定时间段出现，**支持无限嵌套**：

```
~/Videos/lianwall/
├── 常规壁纸.mp4              # 全天候可用
├── 08-18/                    # 8:00 ~ 18:00 可用
│   ├── 工作日壁纸1.mp4
│   └── 1200-1330/            # 嵌套：12:00 ~ 13:30 可用
│       └── 午休壁纸.mp4
├── 2200-2400/                # 22:00 ~ 24:00（午夜）可用
│   └── 夜间壁纸.mp4
└── 2300-0600/                # 23:00 ~ 次日 06:00（跨天）可用
    └── 深夜壁纸.mp4
```

### 命名格式

| 格式 | 示例 | 说明 |
|------|------|------|
| `HH-HH` | `08-18` | 8:00 到 18:00 |
| `HHMM-HHMM` | `0830-1745` | 8:30 到 17:45（精确到分钟） |
| 混合 | `08-1730` | 8:00 到 17:30 |
| 跨天 | `2300-0600` | 23:00 到次日 6:00 |
| 午夜 | `2200-2400` | 22:00 到 24:00（24:00 = 00:00） |

### 嵌套规则

- 子目录继承父目录的时间约束
- **所有约束必须同时满足**
- 例如 `08-18/1200-1330/` 下的壁纸只在 12:00~13:30 活跃

### 刷新时机

- 守护进程检测到**关键时间点**（每个时间范围的开始/结束）时自动刷新
- 刷新会重建向量空间，重置指针和冷却队列
- 使用 `lianwall status` 查看下一个刷新时间点

### 空壁纸处理

当某个时间段没有可用壁纸时，会清空当前壁纸显示（`awww clear` / 停止 `mpvpaper`）。

### Hyprland 用户配置

```conf
# ~/.config/hypr/hyprland.conf

# 随 Hyprland 启动
exec-once = lianwall start

# 快捷键
bind = ALT, S, exec, lianwall switch    # 切换模式
```

---

## 📖 命令参考

### 全局参数

| 参数 | 说明 |
|------|------|
| `--json` | JSON 格式输出（用于脚本/GUI 集成） |
| `--no-color` | 禁用彩色输出 |

### 生命周期

| 命令 | 说明 |
|------|------|
| `start` | 启动守护进程（`-F` 前台运行） |
| `stop` | 停止守护进程 |
| `restart` | 重启守护进程 |

### 壁纸控制

| 命令 | 说明 |
|------|------|
| `next` | 切换下一张壁纸 |
| `prev` | 回退上一张壁纸（浏览器式后退） |
| `switch` | 切换模式（Video ↔ Image） |
| `mode <video\|image>` | 设置指定模式 |
| `set <PATH>` | 设置指定壁纸 |
| `lock <PATH>` | 锁定壁纸（不参与轮换） |
| `unlock <PATH>` | 解锁壁纸 |
| `toggle-lock <PATH>` | 切换壁纸锁定状态 |
| `reload` | 重新加载配置文件并重新扫描壁纸目录 |
| `rescan` | 仅重新扫描壁纸目录（不重载配置） |

### 状态查询

| 命令 | 说明 |
|------|------|
| `status` | 查看当前状态 |
| `space [--mode <video\|image>]` | 查看向量空间详情 |
| `time` | 查看时间段调度信息 |

### 配置管理

| 命令 | 说明 |
|------|------|
| `config show` | 显示完整配置 |
| `config get <KEY>` | 获取配置项（如 `paths.mode`） |
| `config set <KEY> <VALUE>` | 设置配置项 |
| `config reset` | 重置为默认配置 |

### Hook 管理

| 命令 | 说明 |
|------|------|
| `hook list` | 列出所有 hook 配置 |
| `hook reload` | 热更新重载 `~/.config/lianwall/hooks.toml`（无需重启 daemon） |

### 显存控制

| 命令 | 说明 |
|------|------|
| `vram downgrade` | 强制切换到 Image 模式（绕过自动检测） |
| `vram upgrade` | 强制切换回 Video 模式（绕过自动检测） |
| `vram reset` | 清除手动覆盖，恢复自动检测 |
| `vram status` | 查看显存用量及覆盖状态 |
| `rotation pause` | 暂停当前模式的自动轮换（仅内存，重启恢复） |
| `rotation resume` | 恢复当前模式的自动轮换 |
| `rotation status` | 查看轮换暂停状态 |

---

## 🏗️ 架构设计

LianWall 5.0 采用 **双文件 + 守护进程** 架构，CLI 和 Daemon 彻底分离：

| 二进制 | 用途 | 说明 |
|--------|------|------|
| `lianwall` | CLI 客户端 | 轻量级命令行工具，通过 Socket 与 Daemon 通信 |
| `lianwalld` | 守护进程 | 常驻后台，管理壁纸状态和定时任务 |

```
┌─────────────────────────────────────────────────────────────────────┐
│                           lianwall (CLI)                            │
│    lianwall start  →  自动查找并启动 lianwalld                       │
│    lianwall next   →  发送命令到 lianwalld                          │
│    lianwall status →  查询状态                                      │
└───────────────────────────────┬─────────────────────────────────────┘
                                │ Unix Socket (/tmp/lianwall.sock)
┌───────────────────────────────▼─────────────────────────────────────┐
│                          lianwalld (Daemon)                         │
│    • 内存维护壁纸状态（冷却队列、播放历史）                             │
│    • 定时切换壁纸                                                   │
│    • 监听时间点刷新                                                 │
│    • GPU 显存监控                                                   │
└───────────────────────────────┬─────────────────────────────────────┘
                                │
          ┌─────────────────────┼─────────────────────┐
          │                     │                     │
          ▼                     ▼                     ▼
     ┌─────────┐          ┌─────────┐        ┌────────────────┐
     │mpvpaper │          │  awww   │        │ GPU Monitoring │
     │ (Video) │          │ (Image) │        │     (VRAM)     │
     └─────────┘          └─────────┘        └────────────────┘
```

### 模块结构

```
lianwall/
├── crates/
│   ├── lianwall-core/      # 核心库（共享）
│   │   ├── algorithm/      # 黄金角选择算法
│   │   ├── config/         # 配置读写
│   │   ├── engine/         # mpvpaper / awww 引擎
│   │   ├── gpu/            # 显存监控
│   │   ├── socket/         # Unix Socket 通信协议 (V2)
│   │   └── wallpaper/      # 壁纸扫描、向量空间、时间段
│   │
│   ├── lianwall-cli/       # CLI 客户端 → lianwall
│   │   ├── client.rs       # Socket 客户端封装
│   │   ├── commands.rs     # 命令定义
│   │   └── handlers.rs     # 命令处理
│   │
│   └── lianwall-daemon/    # 守护进程 → lianwalld
│       ├── handler.rs      # 请求处理
│       ├── scheduler.rs    # 定时调度 (壁纸/GPU/时间点)
│       └── server.rs       # Socket 服务器
```

---

## 🧠 算法详解：黄金角遍历

LianWall 使用 **黄金角算法** 选择壁纸，这是自然界中向日葵种子排列所使用的角度，数学上证明是最均匀的遍历方式。

### 核心概念

**黄金角** = 2π × (1 - 1/φ) ≈ **137.508°** ≈ 2.4 弧度

其中 φ = (1 + √5) / 2 ≈ 1.618（黄金比例）

### 向量空间模型

每张壁纸在初始化时被分配一个固定角度：

```
wallpaper[0].angle = 0°
wallpaper[1].angle = 137.508°
wallpaper[2].angle = 275.016°
wallpaper[3].angle = 52.524°   (mod 360°)
...
```

系统维护一个**指针角度**，每次 `next` 时：
1. 找到距离指针最近的**未冷却、未锁定**壁纸
2. 将该壁纸加入冷却队列
3. 指针旋转一个黄金角

### 冷却队列

- 冷却值 = min(壁纸数/2, 7)
- 人的短期记忆约 5-7 个项目
- 冷却中的壁纸不会被选中

### 播放历史（浏览器式前进/后退）

类似浏览器的前进/后退导航模型：

```
[壁纸A] → [壁纸B] → [壁纸C] → [壁纸D]
                                  ↑ cursor
```

- `next`：光标在末尾时通过算法选出新壁纸；不在末尾时前进一步，重放历史记录
- `prev`：光标后退一步，重放历史记录，**支持跨模式播放**
- 从历史中间位置触发新壁纸时，光标之后的前进历史会被截断（与浏览器行为一致）
- 播放历史存储在 daemon 层，与向量空间解耦
- 最大保留 100 条记录

---

## ⚙️ 配置文件

配置文件路径：`~/.config/lianwall/config.toml`

首次运行时自动创建默认配置。

```toml
# === 路径与模式 ===
[paths]
mode = "Video"                           # 启动模式: "Video" 或 "Image"
video_dir = "~/Videos/lianwall"          # 动态壁纸目录
image_dir = "~/Pictures/lianwall"        # 静态壁纸目录

# === 动态壁纸引擎 (mpvpaper) ===
[video_engine]
interval = 600                           # 自动切换间隔（秒），0 = 禁用
display = "*"                            # 目标显示器（"*" = 所有）
mpvpaper_args = []                       # 透传给 mpvpaper 的参数
mpv_args = [                             # 透传给 mpv 的参数
    "--no-audio",
    "--loop=inf",
    "--hwdec=auto",
    "--video-zoom=0",
    "--panscan=1.0"
]

# === 静态壁纸引擎 (awww) ===
[image_engine]
interval = 600                           # 自动切换间隔（秒）
outputs = ""                             # 目标显示器（空 = 所有）
awww_args = [                            # 透传给 awww img 的参数
    "--transition-type=fade",
    "--transition-duration=2.0",
    "--transition-fps=60",
    "--transition-step=20",
    "--resize=crop"
]

# === 显存监控 ===
[vram]
enabled = true                           # 是否启用
backend = "auto"                         # "auto"（自动检测）或 "custom"（自定义命令）
# custom_command = ""                    # backend=custom 时执行，stdout 需含 used_mb=N 和 total_mb=N
threshold_percent = 25.0                 # 降级阈值（显存剩余 < 25%）
recovery_percent = 40.0                  # 恢复阈值（显存剩余 > 40%）
check_interval = 2                       # 检测间隔（秒）
cooldown_seconds = 30                    # 降级冷却时间

# === 守护进程 ===
[daemon]
socket_path = "/tmp/lianwall.sock"       # Socket 路径
pid_path = "/tmp/lianwall.pid"           # PID 文件路径
log_level = "info"                       # 日志级别
```

---

## 📁 数据文件

LianWall 在 `~/.cache/lianwall/` 存储运行时数据：

| 文件 | 用途 |
|------|------|
| `weights.json` | 壁纸状态（角度、锁定、冷却队列、播放历史） |

---

### 收藏与使用统计（6.0）

收藏及累计驻留统计由daemon保存在 `$XDG_DATA_HOME/lianwall/library.json`（默认 `~/.local/share/lianwall/library.json`），不放在缩略图文件名中。清理缩略图不会删除收藏。

```bash
lianwall favorite '/path/to/wallpaper.jpg'          # 收藏已扫描的壁纸
lianwall favorite '/path/to/wallpaper.jpg' --remove # 取消收藏
lianwall library --json                            # 分页查询收藏与统计
```

收藏不影响自动轮换；排除轮换仍使用lock。切换次数只计成功且不同路径的应用，不计视频循环；驻留时长并非用户观看时长。首次发现时间不等于文件创建时间。移动/重命名视作新条目，旧资料保留。每60秒及正常关闭保存当前计时；强制终止可能损失最近计时。索引损坏时保留原文件并报告错误，不覆盖已有资料。

### 显存测试与日志（6.0）

```bash
lianwall vram test --json              # 单次测试保存的读取配置，不切换壁纸
lianwall logs --level warn --limit 128 # 查看最近警告和错误
```

服务日志保存于`$XDG_STATE_HOME/lianwall/daemon.jsonl`（默认`~/.local/state/lianwall/daemon.jsonl`），每份最多2MiB并保留上一份轮转文件。GUI支持按级别查看、打开日志目录与导出当前记录。日志级别修改即时生效；显式`RUST_LOG`优先，界面会显示实际过滤器。当前接口提供daemon日志，尚不收集GUI自身Qt日志。

显存命令限制3秒，并限制捕获输出；GUI可在保存前测试命令。测试不改变监控/手动覆盖和轮换状态。后台监控不再重复查询或阻塞异步线程；监控启停、命令和间隔修改无需重启。

## 🔧 故障排除

### Daemon 无法启动

```bash
# 检查是否已在运行
pgrep -af "lianwalld"

# 查看详细日志（前台运行）
lianwall start -F
```

### 静态壁纸不显示

```bash
# 检查 awww-daemon 是否正常（awww 系统）
awww query

# 手动启动 awww-daemon
awww-daemon &

# 兼容旧版系统时也可使用 legacy swww
swww query
swww-daemon &
```

### 显存监控不工作

```bash
# NVIDIA 用户
nvidia-smi

# AMD 用户
rocm-smi

# Intel / 其他 GPU 用户
# 使用自定义脚本，配置 backend = "custom" 和 custom_command
# 脚本 stdout 需输出：
#   used_mb=<N>
#   total_mb=<N>

# 如果命令不存在或不支持，在配置中禁用
# [vram]
# enabled = false
```

---

## 📜 License

LianWall License — 详见 [LICENSE](LICENSE) 文件

自由使用、修改、分发，但未经作者同意不得用于商业盈利。

---

<div align="center">

**Made with 💜 by [Lian](https://github.com/Yueosa)**

</div>

### 静态引擎配置键迁移

当前配置、CLI 和 socket API 统一使用 `image_engine.awww_args`。
读取仅有旧 `swww_args` 的配置时，先验证完整配置，再将原文备份为同目录
`config.toml.pre-awww.bak`，随后原子替换旧键，保留注释；自定义配置文件同样追加 `.pre-awww.bak`。
迁移重复运行不会继续创建备份，已有备份不覆盖。两键同时存在时停止加载，请保留所需值到 `awww_args` 后删除旧键。

只读配置或备份创建失败时，daemon 可使用内存中的迁移结果并记录警告，原文件不改写；
修改配置前需解决写权限/备份冲突。已有备份内容不同或为符号链接时拒绝落盘迁移。
恢复时停止 daemon，将备份复制回原配置；下次读取会再次迁移。CLI/GUI/API 不再接受旧键，
调用脚本需同步更新；GUI 与 daemon 应配套升级。此项不改变外部引擎进程兼容策略。

### 外部引擎边界

请配套使用 GUI 3.0.0 与 daemon 7.0.0。awww 与 awww-daemon 必须成对存在于 PATH；检测不再依赖 `which`。
现代 awww 使用本 daemon 独占命名空间（需支持 `--namespace`），不再按进程名全局 pkill。
legacy swww 仍可检测回退，但共享端点已有外部 daemon 时明确拒绝接管；使用前请自行停止它。
其他壁纸程序可能遮挡本程序表面，调试时请先排除同屏竞争。

mpvpaper 以前台进程运行，请勿透传 `--fork/-f`。每个 `mpv_args` 数组元素表示一条
`--option=value` 或无值选项；含空格/引号的值由调用层编码。
每次冷启动通过独立 mpv IPC 查询视频参数确认解码就绪，最多等待 5 秒；进程存活或日志出现不再视为加载成功。这仍不代表合成器已呈现首帧。
默认冷启动切换确认新进程解码就绪后再停止旧进程，失败保留旧状态与历史。
启用 `ipc_socket` 后需收到 `file-loaded` 才确认热切换；IPC 失败回退冷启动时，
同一 IPC 路径要求先关闭旧进程，因而该可选路径不保证失败时保持旧画面。已有非本程序拥有的 IPC 路径不覆盖。
只清理本 daemon 的进程组及核对 inode 后的 IPC socket，不删除同名用户文件。

调试本程序的图片后端时，使用 `awww query --namespace lianwall-<daemon进程PID>`；不带 namespace 的 query 查询的是外部默认实例。运行状态优先使用 `lianwall --json status`。

### 7.0 原生多屏内置引擎

正式构建默认包含 `native-image`（图片与视频）与 Output-First 多屏管理器。旧配置保留原有 `awww`/`mpvpaper` 选择；新建配置默认使用 `native` 与 `decode = "auto"`。原生后端自动管理所有活跃 Wayland 显示器，每台显示器拥有独立的壁纸、模式、播放历史与轮换定时器：

```bash
lianwall outputs                           # 查看已发现显示器与逻辑拓扑坐标
lianwall next --output HDMI-A-1            # 仅切换指定副屏壁纸
lianwall next --all                        # 所有屏幕同时切换下一张
lianwall mode image --output HDMI-A-1      # 单独将副屏切为静态图片
lianwall config set multi_output.primary DP-1
```

也可通过 `[multi_output.outputs.<NAME>]` 或 GUI 3.0.0 的「桌面」页面为单屏配置 `fit`、`decode`、`mode` 与独立轮换间隔。旧版升级请先停止旧 `lianwalld` 再启动新版，不要仅替换 GUI。

支持静音循环、软件/Vulkan 硬件解码、图片与视频交叉淡化。`auto` 仅在首帧准备失败时回退软件；实际解码、统计、错误与各屏状态可通过 `lianwall engine --json`、`lianwall output <NAME>` 或 GUI 诊断页查看。外部参数只作用于对应外部后端。

已验证作者本机 Hyprland/NVIDIA 多输出（含横竖屏混排）SDR，不承诺所有 Wayland 合成器；HDR 与音频不在内置后端本版支持范围。其他环境可自行选择外部后端，但不代表已验证兼容。

源码构建需要 C 编译器、pkg-config、wayland-scanner、wayland-protocols 与 Wayland/Vulkan/libplacebo/FFmpeg/lcms2 开发文件。正式 `./build.sh` 输出 `build/7.0.0/`；非系统 Vulkan 头文件可用 `VULKAN_HEADERS=/path/to/include`。`LIANWALL_NATIVE_IMAGE=0 ./build.sh` 生成外部专用包，配置需选择 `awww`/`mpvpaper`。

当前 x86_64 发行二进制要求 GLIBC ≥ 2.39、`libplacebo.so.387`、FFmpeg 9（`avformat`/`avcodec` 63、`avutil` 61、`swscale` 10）以及 Vulkan loader、Wayland、lcms2。其他 ABI 请源码构建。详细升级规则与测试范围见 [7.0.0 日志](changelogs/CHANGELOG-7.0.0.md)。

内置图片引擎支持解码最高 64 Mi 像素的 JPEG 和 PNG，大图按比例缩小再上传。切换失败时，CLI 和 GUI 会收到失败目标的路径与原因；可用 `lianwall engine` 查看最近的原生引擎错误，或用 `lianwall logs` 查询服务记录。

桌面登录时 Wayland 初始化超时，服务会在 1、2、4 秒后重试。手动选择壁纸可接管待处理的启动重试；后续播放请求会重建已经退出的内置播放线程。
