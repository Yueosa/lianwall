//! CLI 命令定义
//!
//! 使用 clap 解析命令行参数

use clap::{Parser, Subcommand};
use std::path::PathBuf;

/// LianWall - 动态壁纸管理器
#[derive(Parser, Debug)]
#[command(name = "lianwall")]
#[command(version)]
#[command(
    about = "Selects wallpapers using the golden angle algorithm, sprinkled with Lian's magic"
)]
#[command(author = "Lian <https://github.com/Yueosa/lianwall>")]
#[command(propagate_version = true)]
pub struct Cli {
    /// Output in JSON format (for scripting)
    #[arg(long, global = true)]
    pub json: bool,

    /// Disable colored output
    #[arg(long, global = true)]
    pub no_color: bool,

    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    // === 生命周期 ===
    /// Start the daemon
    Start {
        /// Run in foreground (don't daemonize)
        #[arg(short = 'F', long)]
        foreground: bool,
    },

    /// Stop the daemon
    Stop,

    /// Restart the daemon
    Restart,

    // === 状态查询 ===
    /// Play media on a specific output
    OutputSet { output: String, path: PathBuf },
    /// Show playback state for a specific output
    OutputStatus { output: String },
    /// Set one output rotation interval in seconds; zero pauses it
    OutputRotation { output: String, interval_secs: u32 },

    /// Show daemon status
    Status,

    /// Show engine discovery and actual native decoder diagnostics
    Engine,

    /// Discover outputs in the daemon Wayland session
    Outputs,

    /// Read recent service logs (bounded snapshot, not a stream)
    Logs {
        #[arg(long, value_parser=["trace","debug","info","warn","error"])]
        level: Option<String>,
        #[arg(long, default_value_t=128, value_parser=clap::value_parser!(u16).range(1..=128))]
        limit: u16,
    },

    /// List persistent favorites and wallpaper usage metadata (one page)
    Library {
        #[arg(long, default_value_t = 0)]
        offset: usize,
        #[arg(long, default_value_t = 128, value_parser = clap::value_parser!(u16).range(1..=128))]
        limit: u16,
    },

    /// Favorite a known wallpaper; --remove clears the favorite
    Favorite {
        path: PathBuf,
        #[arg(long)]
        remove: bool,
    },

    /// Show vector space information
    Space {
        /// Show Video mode space
        #[arg(long, conflicts_with = "image")]
        video: bool,

        /// Show Image mode space
        #[arg(long, conflicts_with = "video")]
        image: bool,
    },

    /// Show time schedule information
    Time,

    // === 壁纸控制 ===
    /// Switch to next wallpaper
    Next {
        #[arg(long)]
        output: Option<String>,
        #[arg(long, conflicts_with = "output")]
        all: bool,
    },

    /// Switch to previous wallpaper
    Prev {
        #[arg(long)]
        output: Option<String>,
        #[arg(long, conflicts_with = "output")]
        all: bool,
    },

    /// Toggle between Video and Image mode
    Switch {
        #[arg(long)]
        output: Option<String>,
    },

    /// Set specific wallpaper
    Set {
        /// Path to wallpaper file
        path: PathBuf,
        #[arg(long)]
        output: Option<String>,
    },

    /// Set wallpaper mode
    Mode {
        /// Mode: video or image
        #[arg(value_parser = parse_mode)]
        mode: ModeArg,
        #[arg(long)]
        output: Option<String>,
    },

    /// Lock a wallpaper (exclude from rotation)
    Lock {
        /// Path to wallpaper file
        path: PathBuf,
    },

    /// Unlock a wallpaper
    Unlock {
        /// Path to wallpaper file
        path: PathBuf,
    },

    /// Toggle wallpaper lock state
    ToggleLock {
        /// Path to wallpaper file
        path: PathBuf,
    },

    /// Reload config file and rescan wallpaper directories
    ///
    /// Use this after editing config.toml manually.
    /// If you only added/removed wallpaper files, use 'rescan' instead.
    Reload,

    /// Rescan wallpaper directories (without reloading config)
    ///
    /// Use this after adding/removing wallpaper files.
    /// This does NOT re-read config.toml - use 'reload' for that.
    Rescan,

    /// Configuration management
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },

    /// Hook management
    Hook {
        #[command(subcommand)]
        action: HookAction,
    },

    /// VRAM monitoring control
    ///
    /// Manually control VRAM degradation state.
    /// Useful for custom scripts on non-NVIDIA/AMD GPUs.
    Vram {
        #[command(subcommand)]
        action: VramAction,
    },

    /// Pause or resume automatic wallpaper rotation
    ///
    /// Pause only affects the current mode and is not persisted
    /// (daemon restart restores rotation).
    Rotation {
        #[command(subcommand)]
        action: RotationAction,
    },

    /// Subscribe to daemon events (for debugging)
    ///
    /// Available event types: wallpaper, status, config, space, vram, time, scan, error, engine, library, output, all
    Subscribe {
        /// Event types (default: legacy all; use all engine library to add diagnostics and favorites)
        #[arg(default_value = "all")]
        events: Vec<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum ConfigAction {
    /// Show full configuration
    Show,

    /// Get a specific config value
    Get {
        /// Config key (e.g., "paths.mode", "vram.enabled")
        key: String,
    },

    /// Set a config value
    Set {
        /// Config key
        key: String,
        /// New value
        value: String,
    },

    /// Reset config to default
    Reset,
}

#[derive(Subcommand, Debug)]
pub enum VramAction {
    /// Query saved settings once without changing monitoring or wallpaper state
    Test,

    /// Force downgrade to image mode (simulate low VRAM)
    Downgrade,

    /// Force upgrade to video mode (simulate recovered VRAM)
    Upgrade,

    /// Clear manual override, resume automatic VRAM detection
    Reset,

    /// Show VRAM status
    Status,
}

#[derive(Subcommand, Debug)]
pub enum RotationAction {
    /// Pause automatic rotation for current mode
    Pause,

    /// Resume automatic rotation for current mode
    Resume,

    /// Show rotation pause status
    Status,
}

#[derive(Subcommand, Debug)]
pub enum HookAction {
    /// List configured hooks
    List,

    /// Reload hooks.toml (hot reload without restarting daemon)
    Reload,
}

/// 模式参数（用于 `lianwall mode` 命令）
#[derive(Debug, Clone, Copy)]
pub enum ModeArg {
    Video,
    Image,
}

fn parse_mode(s: &str) -> Result<ModeArg, String> {
    match s.to_lowercase().as_str() {
        "video" | "v" => Ok(ModeArg::Video),
        "image" | "img" | "i" => Ok(ModeArg::Image),
        _ => Err(format!("Invalid mode '{}'. Use 'video' or 'image'", s)),
    }
}

impl From<ModeArg> for lianwall_core::config::WallMode {
    fn from(arg: ModeArg) -> Self {
        match arg {
            ModeArg::Video => Self::Video,
            ModeArg::Image => Self::Image,
        }
    }
}
