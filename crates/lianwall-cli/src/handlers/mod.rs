//! 命令处理器
//!
//! 每个 CLI 命令对应一个 handle_* 函数。
//!
//! 模块结构:
//! - `lifecycle` - 生命周期命令 (start, stop, restart)
//! - `wallpaper` - 壁纸控制命令 (next, prev, switch, set, mode)
//! - `lock` - 锁定命令 (lock, unlock, toggle_lock)
//! - `directory` - 目录操作命令 (reload, rescan)
//! - `config` - 配置命令 (config show/get/set/reset)
//! - `query` - 状态查询命令 (status, space, time)

mod config;
mod directory;
mod hook;
mod lifecycle;
mod lock;
mod query;
mod rotation;
mod vram;
mod wallpaper;

// Re-export all public handlers
pub use config::handle_config;
pub use directory::{handle_reload, handle_rescan};
pub use hook::handle_hook;
pub use lifecycle::{handle_restart, handle_start, handle_stop};
pub use lock::{handle_lock, handle_toggle_lock, handle_unlock};
pub use query::{
    handle_engine, handle_favorite, handle_library, handle_logs, handle_outputs, handle_space,
    handle_status, handle_time,
};
pub use rotation::handle_rotation;
pub use vram::handle_vram;
pub use wallpaper::{handle_mode, handle_next, handle_prev, handle_set, handle_switch};

use std::path::PathBuf;

use crate::client::{self, Client, ClientError};

/// 命令执行结果
pub type Result<T> = std::result::Result<T, HandlerError>;

/// 处理器错误
#[derive(Debug)]
pub enum HandlerError {
    /// Daemon 未运行
    DaemonNotRunning,
    /// 客户端错误
    Client(ClientError),
    /// 配置错误
    Config(lianwall_core::config::ConfigError),
    /// 其他错误
    Other(String),
}

impl std::fmt::Display for HandlerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DaemonNotRunning => {
                write!(f, "{}", crate::output::messages::DAEMON_NOT_RUNNING)
            }
            Self::Client(e) => {
                // Use friendly error message for DaemonError
                if let ClientError::DaemonError { code, message } = e {
                    write!(f, "{}", crate::output::format_error_code(code, message))
                } else {
                    write!(f, "{}", e)
                }
            }
            Self::Config(e) => write!(f, "{}: {}", crate::output::messages::ERR_CONFIG_ERROR, e),
            Self::Other(s) => write!(f, "{}", s),
        }
    }
}

impl From<ClientError> for HandlerError {
    fn from(e: ClientError) -> Self {
        match e {
            ClientError::DaemonNotRunning => Self::DaemonNotRunning,
            _ => Self::Client(e),
        }
    }
}

impl From<lianwall_core::config::ConfigError> for HandlerError {
    fn from(e: lianwall_core::config::ConfigError) -> Self {
        Self::Config(e)
    }
}

/// 获取 socket 路径
pub(crate) fn get_socket_path() -> Result<PathBuf> {
    match lianwall_core::config::read(lianwall_core::config::ConfigReadInput { path: None }) {
        Ok(output) => Ok(output.config.daemon.socket_path),
        Err(lianwall_core::config::ConfigError::Io { source, .. })
            if source.kind() == std::io::ErrorKind::NotFound =>
        {
            Ok(PathBuf::from("/tmp/lianwall.sock"))
        }
        Err(error) => Err(error.into()),
    }
}

/// 检查 daemon 是否在运行；无效配置不得静默连接另一个默认 socket。
pub(crate) fn is_daemon_running() -> Result<bool> {
    Ok(client::is_running(&get_socket_path()?))
}

/// 连接到 daemon
pub(crate) fn connect() -> Result<Client> {
    Ok(Client::connect(&get_socket_path()?)?)
}

/// 规范化路径（相对路径转绝对路径）
pub(crate) fn normalize_path(path: PathBuf) -> PathBuf {
    if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(&path))
            .unwrap_or(path)
    }
}

pub fn handle_output_playback(
    fmt: &crate::output::Formatter,
    output: String,
    path: Option<std::path::PathBuf>,
) -> Result<()> {
    use lianwall_core::socket::{Request, Response};
    let request = match path {
        Some(path) => Request::SetOutputWallpaper {
            output,
            path: path
                .canonicalize()
                .map_err(|error| HandlerError::Other(error.to_string()))?,
        },
        None => Request::GetOutputPlayback { output },
    };
    match connect()?.request(request)? {
        Response::OutputPlayback(runtime) => {
            println!("{}", serde_json::to_string_pretty(&runtime).unwrap())
        }
        Response::Ok if fmt.is_json() => println!(r#"{{"success":true}}"#),
        Response::Ok => fmt.print_success("Wallpaper presented"),
        _ => {
            return Err(HandlerError::Other(
                "Unexpected output playback response".into(),
            ));
        }
    }
    Ok(())
}

pub fn handle_output_step(
    fmt: &crate::output::Formatter,
    output: String,
    backwards: bool,
) -> Result<()> {
    use lianwall_core::socket::{Request, Response};
    let request = if backwards {
        Request::PrevOutputWallpaper { output }
    } else {
        Request::NextOutputWallpaper { output }
    };
    match connect()?.request(request)? {
        Response::Ok if fmt.is_json() => println!(r#"{{"success":true}}"#),
        Response::Ok => fmt.print_success("Wallpaper presented"),
        _ => {
            return Err(HandlerError::Other(
                "Unexpected output playback response".into(),
            ));
        }
    }
    Ok(())
}

pub fn handle_output_rotation(
    fmt: &crate::output::Formatter,
    output: String,
    interval_secs: u32,
) -> Result<()> {
    use lianwall_core::socket::{Request, Response};
    match connect()?.request(Request::SetOutputRotation {
        output,
        interval_secs,
    })? {
        Response::Ok if fmt.is_json() => println!(r#"{{"success":true}}"#),
        Response::Ok => fmt.print_success("Output rotation updated"),
        _ => {
            return Err(HandlerError::Other(
                "Unexpected output rotation response".into(),
            ));
        }
    }
    Ok(())
}

pub fn handle_output_batch(fmt: &crate::output::Formatter, backwards: bool) -> Result<()> {
    use lianwall_core::socket::{Request, Response};
    let Response::OutputBatch(results) =
        connect()?.request(Request::StepAllOutputs { backwards })?
    else {
        return Err(HandlerError::Other(
            "Unexpected output batch response".into(),
        ));
    };
    if fmt.is_json() {
        println!("{}", serde_json::to_string(&results).unwrap());
    } else {
        for result in results {
            if let Some(error) = result.error {
                fmt.print_error(&format!("{}: {error}", result.output));
            } else {
                fmt.print_success(&format!("{}: wallpaper presented", result.output));
            }
        }
    }
    Ok(())
}

pub fn handle_output_mode(
    fmt: &crate::output::Formatter,
    output: String,
    mode: crate::commands::ModeArg,
) -> Result<()> {
    use lianwall_core::config::WallMode;
    use lianwall_core::socket::{Request, Response};

    let wall_mode: WallMode = mode.into();
    let mut client = connect()?;
    match client.request(Request::SetOutputMode {
        output: output.clone(),
        mode: wall_mode,
    })? {
        Response::Ok => {}
        _ => {
            return Err(HandlerError::Other(
                "Unexpected output mode response".into(),
            ));
        }
    }

    let current = match client.request(Request::GetOutputPlayback {
        output: output.clone(),
    }) {
        Ok(Response::OutputPlayback(status)) => status.runtime.current,
        _ => None,
    };

    if fmt.is_json() {
        let current_str = current.as_ref().map(|p| p.to_string_lossy().into_owned());
        let filename_str = current
            .as_ref()
            .and_then(|p| p.file_name().map(|s| s.to_string_lossy().into_owned()));
        println!(
            "{}",
            serde_json::json!({
                "success": true,
                "output": output,
                "mode": format!("{:?}", wall_mode),
                "current": current_str,
                "current_filename": filename_str,
            })
        );
        return Ok(());
    }

    let icon = match wall_mode {
        WallMode::Video => fmt.icon_video(),
        WallMode::Image => fmt.icon_image(),
    };
    if let Some(ref path) = current {
        let filename = path
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| path.to_string_lossy().to_string());
        fmt.print_success(&format!(
            "{output}: set mode to {} {:?}, now playing: {}",
            icon, wall_mode, filename
        ));
    } else {
        fmt.print_success(&format!("{output}: set mode to {} {:?}", icon, wall_mode));
    }
    Ok(())
}

pub fn handle_output_switch(fmt: &crate::output::Formatter, output: String) -> Result<()> {
    use lianwall_core::config::WallMode;
    use lianwall_core::socket::{ErrorCode, Request, Response};

    let mut client = connect()?;
    let current_mode = match client.request(Request::GetOutputPlayback {
        output: output.clone(),
    }) {
        Ok(Response::OutputPlayback(status)) => match status.runtime.media {
            Some(mode) => mode,
            None => client.status()?.mode,
        },
        Err(ClientError::DaemonError {
            code: ErrorCode::NotFound,
            ..
        }) => client.status()?.mode,
        Err(error) => return Err(error.into()),
        _ => {
            return Err(HandlerError::Other(
                "Unexpected output playback response".into(),
            ));
        }
    };
    let next_mode = match current_mode {
        WallMode::Video => crate::commands::ModeArg::Image,
        WallMode::Image => crate::commands::ModeArg::Video,
    };
    handle_output_mode(fmt, output, next_mode)
}
