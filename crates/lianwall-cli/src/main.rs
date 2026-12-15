//! LianWall CLI (lianwall)
//!
//! 命令行客户端，通过 Unix Socket 与 lianwalld 守护进程通信

mod client;
mod commands;
mod handlers;
mod output;
mod subscribe;

use clap::Parser;
use commands::{Cli, Command};
use handlers::HandlerError;
use output::{Formatter, TerminalCaps};

fn main() {
    let args: Vec<_> = std::env::args_os().collect();
    let json_requested = args
        .iter()
        .skip(1)
        .take_while(|arg| *arg != "--")
        .any(|arg| arg == "--json");
    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(error) if json_requested && error.use_stderr() => {
            println!(
                "{}",
                serde_json::json!({"success": false, "error": error.to_string()})
            );
            std::process::exit(error.exit_code());
        }
        Err(error) => error.exit(),
    };

    // 无参数时显示帮助
    if cli.command.is_none() {
        if cli.json {
            println!(
                "{}",
                serde_json::json!({"success": false, "error": "A command is required"})
            );
            std::process::exit(1);
        }
        use clap::CommandFactory;
        Cli::command().print_help().unwrap();
        println!();
        return;
    }

    // 初始化格式化器
    let caps = if cli.no_color {
        TerminalCaps::detect().without_color()
    } else {
        TerminalCaps::detect()
    };
    let fmt = Formatter::new(caps, cli.json);

    // 执行命令
    let result = match cli.command.unwrap() {
        // 生命周期
        Command::Start { foreground } => handlers::handle_start(&fmt, foreground),
        Command::Stop => handlers::handle_stop(&fmt),
        Command::Restart => handlers::handle_restart(&fmt),
        // 状态查询
        Command::OutputSet { output, path } => {
            handlers::handle_output_playback(&fmt, output, Some(path))
        }
        Command::OutputRotation {
            output,
            interval_secs,
        } => handlers::handle_output_rotation(&fmt, output, interval_secs),
        Command::OutputStatus { output } => handlers::handle_output_playback(&fmt, output, None),
        Command::Status => handlers::handle_status(&fmt),
        Command::Engine => handlers::handle_engine(&fmt),
        Command::Outputs => handlers::handle_outputs(&fmt),
        Command::Logs { level, limit } => handlers::handle_logs(&fmt, level, limit.into()),
        Command::Library { offset, limit } => handlers::handle_library(&fmt, offset, limit.into()),
        Command::Favorite { path, remove } => handlers::handle_favorite(&fmt, path, !remove),
        Command::Space { video, image } => handlers::handle_space(&fmt, video, image),
        Command::Time => handlers::handle_time(&fmt),
        // 壁纸控制
        Command::Next { all: true, .. } => handlers::handle_output_batch(&fmt, false),
        Command::Next {
            output: None,
            all: false,
        } => handlers::handle_next(&fmt),
        Command::Next {
            output: Some(output),
            all: false,
        } => handlers::handle_output_step(&fmt, output, false),
        Command::Prev { all: true, .. } => handlers::handle_output_batch(&fmt, true),
        Command::Prev {
            output: None,
            all: false,
        } => handlers::handle_prev(&fmt),
        Command::Prev {
            output: Some(output),
            all: false,
        } => handlers::handle_output_step(&fmt, output, true),
        Command::Switch { output: None } => handlers::handle_switch(&fmt),
        Command::Switch {
            output: Some(output),
        } => handlers::handle_output_switch(&fmt, output),
        Command::Set { path, output: None } => handlers::handle_set(&fmt, path),
        Command::Set {
            path,
            output: Some(output),
        } => handlers::handle_output_playback(&fmt, output, Some(path)),
        Command::Mode { mode, output: None } => handlers::handle_mode(&fmt, mode),
        Command::Mode {
            mode,
            output: Some(output),
        } => handlers::handle_output_mode(&fmt, output, mode),
        Command::Lock { path } => handlers::handle_lock(&fmt, path),
        Command::Unlock { path } => handlers::handle_unlock(&fmt, path),
        Command::ToggleLock { path } => handlers::handle_toggle_lock(&fmt, path),
        Command::Reload => handlers::handle_reload(&fmt),
        Command::Rescan => handlers::handle_rescan(&fmt),
        // 配置
        Command::Config { action } => handlers::handle_config(&fmt, action),
        // Hook
        Command::Hook { action } => handlers::handle_hook(&fmt, action),
        // VRAM
        Command::Vram { action } => handlers::handle_vram(&fmt, action),
        // Rotation
        Command::Rotation { action } => handlers::handle_rotation(&fmt, action),
        // 订阅（调试）
        Command::Subscribe { events } => handlers::get_socket_path().and_then(|socket_path| {
            subscribe::run_subscribe(&fmt, &socket_path, events).map_err(|e| e.into())
        }),
    };

    // 处理错误
    if let Err(e) = result {
        if cli.json {
            println!(
                "{}",
                serde_json::json!({
                    "success": false,
                    "error": e.to_string()
                })
            );
        } else {
            fmt.print_error(&e.to_string());
        }

        // 特殊退出码
        let exit_code = match e {
            HandlerError::DaemonNotRunning => 2,
            _ => 1,
        };
        std::process::exit(exit_code);
    }
}
