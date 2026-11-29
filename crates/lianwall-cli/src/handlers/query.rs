//! 状态查询命令处理器
//!
//! - `status` - 显示 daemon 状态
//! - `space` - 显示向量空间信息

use lianwall_core::config::WallMode;
use lianwall_core::socket::SpaceSnapshot;

use crate::output::{Formatter, format_uptime};

use super::{Result, connect};

/// 处理 status 命令
pub fn handle_status(fmt: &Formatter) -> Result<()> {
    if fmt.is_json() {
        return handle_status_json();
    }

    let mut client = connect()?;
    let status = client.status()?;

    print_status(fmt, &status);
    Ok(())
}

fn handle_status_json() -> Result<()> {
    let mut client = connect()?;
    let status = client.status()?;
    println!("{}", serde_json::to_string_pretty(&status).unwrap());
    Ok(())
}

fn print_status(fmt: &Formatter, status: &lianwall_core::socket::StatusInfo) {
    // Header
    let mode_icon = match status.mode {
        WallMode::Video => fmt.icon_video(),
        WallMode::Image => fmt.icon_image(),
    };

    println!(
        "{} lianwall daemon {} (uptime: {})",
        fmt.success(fmt.icon_running()),
        fmt.success("running"),
        format_uptime(status.uptime_secs)
    );
    println!();

    // Mode & Current
    fmt.print_kv("Mode", &format!("{} {:?}", mode_icon, status.mode));

    if let Some(ref path) = status.current {
        let filename = path
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| path.to_string_lossy().to_string());
        fmt.print_kv("Current", &filename);
    } else {
        fmt.print_kv("Current", "(none)");
    }

    fmt.print_kv("Engine", &status.engine);

    // Next switch countdown
    if let Some(secs) = status.next_switch_secs {
        fmt.print_kv("Next Switch", &format_uptime(secs));
    }

    // Wallpapers section
    fmt.print_separator("Wallpapers");
    fmt.print_kv("Scanned", &status.scanned_count.to_string());
    fmt.print_kv("Active", &status.total_wallpapers.to_string());
    fmt.print_kv("Locked", &status.locked_count.to_string());
    fmt.print_kv("Available", &status.available_count.to_string());

    // VRAM section
    if status.vram_total_mb > 0 {
        fmt.print_separator("VRAM");
        let vram_percent =
            100.0 - (status.vram_used_mb as f64 / status.vram_total_mb as f64 * 100.0);
        fmt.print_kv(
            "Usage",
            &format!(
                "{}/{} MB ({:.0}% free)",
                status.vram_used_mb, status.vram_total_mb, vram_percent
            ),
        );
        if status.vram_degraded {
            fmt.print_kv("Status", &format!("{}", fmt.warning("⚠️ Degraded")));
        } else {
            fmt.print_kv("Status", "Normal");
        }
    }

    // Time schedule section (if any time constraints exist)
    if status.time_points_count > 0 {
        fmt.print_separator("Time Schedule");
        fmt.print_kv("Time Points", &status.time_points_count.to_string());
        if let Some(ref next_tp) = status.next_time_point {
            fmt.print_kv("Next Refresh", next_tp);
        }
    }
}

/// 处理 space 命令
pub fn handle_space(fmt: &Formatter, video: bool, image: bool) -> Result<()> {
    let mut client = connect()?;

    // 确定要查询的模式
    let mode = if video {
        Some(WallMode::Video)
    } else if image {
        Some(WallMode::Image)
    } else {
        None // 当前模式
    };

    let snapshot = client.space(mode)?;

    if fmt.is_json() {
        println!("{}", serde_json::to_string_pretty(&snapshot).unwrap());
    } else {
        print_space(fmt, &snapshot);
    }

    Ok(())
}

fn print_space(fmt: &Formatter, space: &SpaceSnapshot) {
    // Header
    let mode_icon = match space.mode {
        WallMode::Video => fmt.icon_video(),
        WallMode::Image => fmt.icon_image(),
    };

    println!("Vector Space: {} {:?}", mode_icon, space.mode);
    println!();

    // Summary
    let total = space.items.len();
    let locked = space.items.iter().filter(|p| p.locked).count();
    let in_cooldown = space.items.iter().filter(|p| p.in_cooldown).count();
    let available = total - locked - in_cooldown;

    fmt.print_separator("Summary");
    fmt.print_kv("Total", &total.to_string());
    fmt.print_kv("Available", &available.to_string());
    fmt.print_kv("Locked", &locked.to_string());
    fmt.print_kv("In Cooldown", &in_cooldown.to_string());
    fmt.print_kv(
        "Pointer",
        &format!("{:.1}°", space.pointer_angle.to_degrees()),
    );

    // Wallpaper list
    if !space.items.is_empty() {
        fmt.print_separator("Wallpapers");
        for item in &space.items {
            let status = if item.is_current {
                fmt.highlight("current")
            } else if item.locked {
                fmt.warning("locked")
            } else if item.in_cooldown {
                fmt.dim("cooldown")
            } else {
                fmt.success("available")
            };

            println!(
                "  [{:3}] {:<30} ({:>6.1}°)  {}",
                item.index,
                truncate_filename(&item.filename, 30),
                item.angle.to_degrees(),
                status
            );
        }
    }
}

/// 截断文件名以适应显示宽度（按字符边界安全截断）
fn truncate_filename(name: &str, max_len: usize) -> String {
    if name.chars().count() <= max_len {
        name.to_string()
    } else {
        let truncated: String = name.chars().take(max_len - 3).collect();
        format!("{}...", truncated)
    }
}

/// 处理 time 命令
pub fn handle_time(fmt: &Formatter) -> Result<()> {
    let mut client = connect()?;
    let time_info = client.time_info()?;

    if fmt.is_json() {
        println!("{}", serde_json::to_string_pretty(&time_info).unwrap());
    } else {
        print_time_info(fmt, &time_info);
    }

    Ok(())
}

fn print_time_info(fmt: &Formatter, info: &lianwall_core::socket::TimeScheduleInfo) {
    println!("Time Schedule");
    println!();

    // Current time
    fmt.print_separator("Current");
    fmt.print_kv("Time", &info.current_time);

    // Video mode
    fmt.print_separator("Video Mode");
    print_mode_schedule(fmt, &info.video_schedule);

    // Image mode
    fmt.print_separator("Image Mode");
    print_mode_schedule(fmt, &info.image_schedule);

    // Time points (combined from both modes)
    let mut all_points: Vec<&String> = info
        .video_schedule
        .time_points
        .iter()
        .chain(info.image_schedule.time_points.iter())
        .collect();
    all_points.sort();
    all_points.dedup();

    if !all_points.is_empty() {
        fmt.print_separator("Time Points");
        for tp in all_points {
            println!("  {}", tp);
        }
    }
}

fn print_mode_schedule(fmt: &Formatter, schedule: &lianwall_core::socket::ModeSchedule) {
    fmt.print_kv("Scanned", &schedule.scanned_count.to_string());
    fmt.print_kv("Active", &schedule.active_count.to_string());

    if let Some(ref next_tp) = schedule.next_time_point {
        fmt.print_kv("Next Time Point", next_tp);
    }

    // Show wallpapers with time constraints
    let constrained: Vec<_> = schedule
        .wallpaper_segments
        .iter()
        .filter(|s| !s.all_day)
        .collect();

    if !constrained.is_empty() {
        println!("  Time-constrained wallpapers: {}", constrained.len());
    }
}

/// Structured engine introspection is separate from the stable status JSON.
pub fn handle_engine(fmt: &Formatter) -> Result<()> {
    let info = connect()?.engine_info()?;
    if fmt.is_json() {
        println!("{}", serde_json::to_string_pretty(&info).unwrap());
        return Ok(());
    }
    fmt.print_kv("Active backend", &info.active_backend);
    fmt.print_kv("Configured image", &format!("{:?}", info.configured_image));
    fmt.print_kv("Configured video", &format!("{:?}", info.configured_video));
    fmt.print_kv("Decode policy", &format!("{:?}", info.configured_decode));
    for backend in &info.backends {
        fmt.print_kv(
            &backend.id,
            &format!(
                "{} ({})",
                if backend.available {
                    "discovered"
                } else {
                    "unavailable"
                },
                backend.availability_basis
            ),
        );
    }
    if let Some(native) = &info.native {
        fmt.print_separator("Native runtime");
        fmt.print_kv("Phase", &format!("{:?}", native.phase));
        if let Some(path) = &native.current {
            fmt.print_kv("Current", &path.display().to_string());
        }
        if let Some(output) = &native.output {
            fmt.print_kv("Output", output);
        }
        if let Some(pending) = &native.pending {
            fmt.print_kv("Preparing", &pending.path.display().to_string());
        }
        if let Some(decoder) = native.decoder {
            fmt.print_kv("Actual decoder", &format!("{decoder:?}"));
        }
        if let Some(reason) = &native.fallback_reason {
            fmt.print_kv("Fallback", reason);
        }
        if let Some(error) = &native.last_error {
            fmt.print_kv("Last wallpaper error", &fmt.error(error));
        }
        fmt.print_kv("Video frames", &native.statistics.video_frames.to_string());
        fmt.print_kv("Dropped", &native.statistics.video_dropped.to_string());
    }
    println!("Discovery does not guarantee compositor, codec or hardware support.");
    Ok(())
}

/// Discovery failures remain explicit data in JSON (available=false and error).
pub fn handle_outputs(fmt: &Formatter) -> Result<()> {
    let info = connect()?.outputs()?;
    if fmt.is_json() {
        println!("{}", serde_json::to_string_pretty(&info).unwrap());
    } else {
        for output in &info.outputs {
            fmt.print_kv(
                output.name.as_deref().unwrap_or("(unnamed)"),
                &format!(
                    "{}×{} mode pixels, scale {}, native selectable: {}",
                    output.width.unwrap_or(0),
                    output.height.unwrap_or(0),
                    output.integer_scale,
                    output.native_selectable
                ),
            );
            if let Some(description) = &output.description {
                println!("    {description}");
            }
        }
        if let Some(error) = &info.error {
            fmt.print_info(error);
        }
        if info.truncated {
            fmt.print_info("Output list exceeds the 32-output discovery limit");
        }
    }
    Ok(())
}

/// Each page is one JSON document, with next_offset for bounded clients.
pub fn handle_library(fmt: &Formatter, offset: usize, limit: usize) -> Result<()> {
    let data = connect()?.library(offset, limit)?;
    if fmt.is_json() {
        println!("{}", serde_json::to_string_pretty(&data).unwrap());
    } else {
        for entry in &data.entries {
            println!(
                "{} {}  plays={}  residency={}s",
                if entry.favorite { "★" } else { "·" },
                entry.path.display(),
                entry.play_count,
                entry.display_seconds
            );
        }
        if let Some(next) = data.next_offset {
            println!("Next page: lianwall library --offset {next}");
        }
        if let Some(error) = data.persistence_error {
            eprintln!("Library persistence: {error}");
        }
    }
    Ok(())
}

pub fn handle_favorite(fmt: &Formatter, path: std::path::PathBuf, favorite: bool) -> Result<()> {
    // Match the scanner's canonical absolute identities while permitting retained missing paths.
    let absolute = if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .map_err(|e| super::HandlerError::Other(e.to_string()))?
            .join(path)
    };
    let path = std::fs::canonicalize(&absolute).unwrap_or(absolute);
    connect()?.favorite(path, favorite)?;
    if fmt.is_json() {
        println!("{}", serde_json::json!({"success":true}));
    } else {
        fmt.print_success(if favorite {
            "Wallpaper favorited"
        } else {
            "Favorite removed"
        });
    }
    Ok(())
}

pub fn handle_logs(fmt: &Formatter, level: Option<String>, limit: usize) -> Result<()> {
    let data = connect()?.logs(level, limit)?;
    if fmt.is_json() {
        println!("{}", serde_json::to_string_pretty(&data).unwrap());
    } else {
        for entry in data.entries {
            println!("{} {}", entry.timestamp, entry.line);
        }
        if let Some(error) = data.persistence_error {
            eprintln!("Log persistence: {error}");
        }
    }
    Ok(())
}
