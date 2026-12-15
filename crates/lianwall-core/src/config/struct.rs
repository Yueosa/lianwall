//! 定义配置文件的结构    操作配置文件用的结构体

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// 主配置结构
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub paths: PathsConfig,
    pub video_engine: VideoEngineConfig,
    pub image_engine: ImageEngineConfig,
    #[serde(default)]
    pub algorithm: AlgorithmConfig,
    pub vram: VramConfig,
    #[serde(default)]
    pub daemon: DaemonConfig,
    #[serde(default)]
    pub multi_output: MultiOutputConfig,
}

/// Settings specific to the native multi-output manager.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MultiOutputConfig {
    /// Explicit primary output name (empty = derive from legacy display/outputs or first output).
    #[serde(default)]
    pub primary: String,
    /// Per-output overrides keyed by Wayland output name (e.g. "HDMI-A-1").
    #[serde(default)]
    pub outputs: std::collections::BTreeMap<String, OutputConfig>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OutputConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<WallMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_secs: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fit: Option<ImageFit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decode: Option<VideoDecode>,
}

/// 路径配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PathsConfig {
    /// 启动默认模式: "Video" 或 "Image"；当前会话模式由 daemon 持有。
    pub mode: WallMode,
    /// 动态壁纸目录
    pub video_dir: PathBuf,
    /// 静态壁纸目录
    pub image_dir: PathBuf,
}

/// 模式枚举
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WallMode {
    Video,
    Image,
}

/// 动态壁纸引擎配置（默认 mpvpaper，可选原生）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VideoEngineConfig {
    #[serde(default)]
    pub backend: VideoBackend,
    #[serde(default)]
    pub fit: ImageFit,
    #[serde(default)]
    pub decode: VideoDecode,
    /// 切换间隔（秒）
    pub interval: u64,
    /// 目标显示器（"*" = 所有显示器，或指定如 "eDP-1"）
    pub display: String,
    /// 透传给 mpvpaper 的参数（如 ["-p"] 启动时暂停）
    #[serde(default)]
    pub mpvpaper_args: Vec<String>,
    /// 透传给 mpv 的参数（通过 mpvpaper -o 传递）
    pub mpv_args: Vec<String>,
    /// mpv IPC socket 路径（用于常驻进程换片，空字符串表示禁用）
    ///
    /// 默认禁用：kill+spawn 冷启动是刻意设计，规避 mpvpaper 长时间运行的内存增长。
    /// 切换频繁且不在意的用户可配置路径启用热切换
    #[serde(default)]
    pub ipc_socket: String,
    /// 视频切换过渡
    #[serde(default)]
    pub transition: VideoTransition,
    /// Native GPU crossfade duration; external mpvpaper retains its own filter.
    #[serde(default = "image_transition_ms")]
    pub transition_ms: u32,
    #[serde(default = "image_transition_fps")]
    pub transition_fps: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum VideoBackend {
    #[default]
    Mpvpaper,
    Native,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum VideoDecode {
    #[default]
    Software,
    Vulkan,
    Auto,
}

/// 视频切换过渡类型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum VideoTransition {
    /// 硬切换
    #[default]
    None,
    /// mpvpaper 新视频淡入0.4秒；原生后端按 transition_ms 进行 GPU 交叉淡化
    Fade,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ImageBackend {
    #[default]
    Awww,
    Native,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ImageFit {
    #[default]
    Crop,
    Fit,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ImageTransition {
    None,
    #[default]
    Fade,
}
fn image_transition_ms() -> u32 {
    400
}
fn image_transition_fps() -> u32 {
    60
}

/// 静态壁纸引擎配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageEngineConfig {
    #[serde(default)]
    pub backend: ImageBackend,
    #[serde(default)]
    pub fit: ImageFit,
    #[serde(default)]
    pub transition: ImageTransition,
    #[serde(default = "image_transition_ms")]
    pub transition_ms: u32,
    #[serde(default = "image_transition_fps")]
    pub transition_fps: u32,
    /// 切换间隔（秒）
    pub interval: u64,
    /// 目标显示器（空字符串 = 所有显示器，或逗号分隔如 "eDP-1,HDMI-A-1"）
    #[serde(default)]
    pub outputs: String,
    /// 透传给 awww img 的参数
    pub awww_args: Vec<String>,
}

/// 壁纸选择算法类型
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AlgorithmStrategy {
    /// 顺时针偏置 softmax 概率选择
    #[default]
    ClockwiseBiasedSoftmax,
}

/// 壁纸选择算法配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlgorithmConfig {
    /// 选择策略
    #[serde(default)]
    pub strategy: AlgorithmStrategy,
    /// 左侧候选惩罚强度
    #[serde(default = "default_bias_lambda")]
    pub bias_lambda: f64,
    /// softmax 温度
    #[serde(default = "default_temperature")]
    pub temperature: f64,
}

impl Default for AlgorithmConfig {
    fn default() -> Self {
        Self {
            strategy: AlgorithmStrategy::ClockwiseBiasedSoftmax,
            bias_lambda: default_bias_lambda(),
            temperature: default_temperature(),
        }
    }
}

/// 显存监控后端选择
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum VramBackend {
    /// 自动检测（nvidia-smi / rocm-smi）
    #[default]
    Auto,
    /// 用户自定义命令
    Custom,
}

/// 显存监控配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VramConfig {
    /// 是否启用显存监控
    pub enabled: bool,
    /// 降级阈值（%），范围 5.0-50.0
    pub threshold_percent: f32,
    /// 恢复阈值（%），范围 20.0-80.0，必须大于 threshold_percent
    pub recovery_percent: f32,
    /// 检测间隔（秒），范围 1-60
    pub check_interval: u64,
    /// 降级冷却时间（秒），范围 10-600，降级后在此时间内不会恢复
    #[serde(default = "default_cooldown")]
    pub cooldown_seconds: u64,
    /// 后端选择：auto（自动检测）或 custom（自定义命令）
    #[serde(default)]
    pub backend: VramBackend,
    /// 自定义查询命令（backend = "custom" 时使用）
    /// stdout 必须包含 used_mb=N 和 total_mb=N 两行
    #[serde(default)]
    pub custom_command: String,
}

fn default_cooldown() -> u64 {
    30
}

fn default_bias_lambda() -> f64 {
    0.35
}

fn default_temperature() -> f64 {
    0.28
}

/// 守护进程配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonConfig {
    /// Socket 路径
    pub socket_path: PathBuf,
    /// PID 文件路径
    pub pid_path: PathBuf,
    /// 日志级别: "error", "warn", "info", "debug", "trace"
    pub log_level: String,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            socket_path: PathBuf::from("/tmp/lianwall.sock"),
            pid_path: PathBuf::from("/tmp/lianwall.pid"),
            log_level: "info".to_string(),
        }
    }
}

// === CRUD IO 结构 ===

/// Create IO
#[derive(Debug, Clone)]
pub struct ConfigCreateInput {
    pub path: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct ConfigCreateOutput {
    pub path: PathBuf,
    pub config: Config,
    pub created: bool,
}

/// Read IO
#[derive(Debug, Clone)]
pub struct ConfigReadInput {
    pub path: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct ConfigReadOutput {
    pub path: PathBuf,
    pub config: Config,
}

/// Update IO
#[derive(Debug, Clone)]
pub struct ConfigUpdateInput {
    pub path: Option<PathBuf>,
    pub config: Config,
}

#[derive(Debug, Clone)]
pub struct ConfigUpdateOutput {
    pub path: PathBuf,
    pub modified: bool,
}

/// Delete IO
#[derive(Debug, Clone)]
pub struct ConfigDeleteInput {
    pub path: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct ConfigDeleteOutput {
    pub path: PathBuf,
    pub deleted: bool,
}
