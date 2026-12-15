//! Query Handler - 只读请求处理
//!
//! 这些请求只读取状态，不修改，可以并发执行

use std::sync::Arc;

use lianwall_core::config::WallMode;
use lianwall_core::socket::{
    ConfigConstraints, ConfigKeyInfo, ConfigSnapshot, ErrorCode, ModeSchedule, PROTOCOL_VERSION,
    Request, Response, RotationStatusInfo, SpaceSnapshot, StatusInfo, TimeRangeInfo,
    TimeScheduleInfo, WallpaperPoint, WallpaperTimeSegment,
};
use lianwall_core::wallpaper::{TimePoint, WallpaperSpace};

use crate::state::SharedState;

/// 处理查询请求
pub async fn handle_query(state: &Arc<SharedState>, request: Request) -> Response {
    match request {
        Request::Ping => Response::Pong {
            uptime_secs: state.uptime_secs(),
            protocol_version: PROTOCOL_VERSION,
        },

        Request::GetStatus => get_status(state).await,
        Request::GetEngineInfo => super::engine::get_engine_info(state).await,
        Request::TestVram { backend, command } => {
            super::diagnostics::test_vram(state, backend, command).await
        }
        Request::GetLogs { level, limit } => {
            let level = level.as_deref().filter(|level| !level.is_empty());
            if level.is_some_and(|level| !crate::logging::valid_level(level)) {
                Response::error(
                    ErrorCode::InvalidRequest,
                    "Expected trace/debug/info/warn/error or no level",
                )
            } else {
                Response::Logs(state.logs.snapshot(level, limit))
            }
        }
        Request::GetLibrary { offset, limit } => {
            Response::Library(state.library.snapshot(offset, limit).await)
        }
        Request::GetOutputs => super::engine::get_outputs().await,

        Request::GetConfig { key } => get_config(state, key).await,

        Request::GetSpace { mode } => get_space(state, mode).await,

        Request::GetTimeInfo => get_time_info(state).await,

        Request::GetRotationStatus => get_rotation_status(state).await,

        // 其他请求不应该到这里
        _ => Response::error(ErrorCode::InvalidRequest, "Not a query request"),
    }
}

/// 获取状态
async fn get_status(state: &Arc<SharedState>) -> Response {
    let mut engine = state.get_engine_state().await;
    let mut preview_deadline = None;
    if state.output_playback.enabled {
        let output = crate::output_playback::OutputPlayback::default_output(state).await;
        if let Response::OutputPlayback(status) = state.output_playback.status(&output).await {
            preview_deadline = status.next_switch_secs;
            let runtime = status.runtime;
            engine.current = runtime.current;
            engine.mode = runtime.media.unwrap_or(engine.mode);
            engine.native_running = runtime.phase == lianwall_core::socket::NativePhase::Running;
        }
    }
    let gpu_snapshot = state.get_gpu_snapshot().await;
    let time_points = state.get_time_points().await;

    let mode = engine.mode;
    let summary = state.get_space_summary(mode).await;

    let current_filename = engine
        .current
        .as_ref()
        .and_then(|p| p.file_name().map(|s| s.to_string_lossy().to_string()));

    let engine_name = if engine.native_running {
        "native"
    } else if engine.mpvpaper_running {
        "mpvpaper"
    } else if engine.swww_daemon_running {
        engine.image_bin.as_deref().unwrap_or("awww")
    } else {
        "none"
    };

    let available_count = summary.available_count;

    // 获取原始扫描总数（过滤前）
    let (video_scanned, image_scanned) = *state.scanned_counts.read().await;

    // 获取 VRAM 信息
    let (vram_used_mb, vram_total_mb, vram_degraded) = match &gpu_snapshot.vram_info {
        Some(info) => (info.used_mb, info.total_mb, gpu_snapshot.degraded),
        None => (0, 0, false),
    };
    let vram_override = *state.vram_override.read().await;

    // 计算下一个时间点
    let now = lianwall_core::wallpaper::TimePoint::now();
    let next_tp = lianwall_core::wallpaper::next_key_point(&now, &time_points);
    let next_time_point = next_tp.map(|tp| format!("{:02}:{:02}", tp.hour, tp.minute));
    let time_points_count = time_points.len();

    // 获取下次切换的剩余秒数（真实倒计时）
    let next_switch_secs = if state.output_playback.enabled {
        preview_deadline
    } else {
        state.next_switch_remaining_secs().await
    };

    Response::Status(StatusInfo {
        mode,
        current: engine.current.clone(),
        current_filename,
        engine: engine_name.to_string(),
        total_wallpapers: summary.total,
        locked_count: summary.locked_count,
        available_count,
        scanned_count: video_scanned + image_scanned,
        vram_used_mb,
        vram_total_mb,
        vram_degraded,
        vram_override,
        uptime_secs: state.uptime_secs(),
        protocol_version: PROTOCOL_VERSION,
        next_time_point,
        time_points_count,
        next_switch_secs,
    })
}

/// 获取轮换暂停状态
async fn get_rotation_status(state: &Arc<SharedState>) -> Response {
    let mode = *state.engine.mode.read().await;
    let saved = match mode {
        WallMode::Video => *state.saved_video_interval.read().await,
        WallMode::Image => *state.saved_image_interval.read().await,
    };
    let config = state.get_config().await;
    let interval = match mode {
        WallMode::Video => config.video_engine.interval,
        WallMode::Image => config.image_engine.interval,
    };
    Response::RotationStatus(RotationStatusInfo {
        paused: interval == 0,
        mode,
        saved_interval: saved,
    })
}

/// 获取配置
async fn get_config(state: &Arc<SharedState>, key: Option<String>) -> Response {
    let config = state.get_config().await;

    if let Some(key) = key {
        // 获取特定配置项
        let value = lianwall_core::config::get_value(&config, &key);

        match value {
            Some(v) => Response::Config(ConfigSnapshot {
                key: Some(key),
                value: v,
                modifiable_keys: None,
            }),
            None => Response::error(
                ErrorCode::InvalidRequest,
                format!("Unknown config key: {}", key),
            ),
        }
    } else {
        // 获取所有配置
        match serde_json::to_value(&config) {
            Ok(v) => Response::Config(ConfigSnapshot {
                key: None,
                value: v,
                modifiable_keys: Some(get_modifiable_keys()),
            }),
            Err(e) => Response::error(ErrorCode::InternalError, format!("Serialize error: {}", e)),
        }
    }
}

/// 获取可修改的配置键列表
fn get_modifiable_keys() -> Vec<ConfigKeyInfo> {
    vec![
        // ==================== paths ====================
        ConfigKeyInfo {
            key: "paths.mode".to_string(),
            value_type: "string".to_string(),
            description: "启动默认模式: Video 或 Image；当前会话使用 SetMode 切换".to_string(),
            default: serde_json::json!("Video"),
            constraints: Some(ConfigConstraints {
                min: None,
                max: None,
                enum_values: Some(vec!["Video".to_string(), "Image".to_string()]),
                pattern: None,
            }),
        },
        ConfigKeyInfo {
            key: "paths.video_dir".to_string(),
            value_type: "string".to_string(),
            description: "动态壁纸目录（支持 ~ 展开）".to_string(),
            default: serde_json::json!("~/Videos/lianwall"),
            constraints: None,
        },
        ConfigKeyInfo {
            key: "paths.image_dir".to_string(),
            value_type: "string".to_string(),
            description: "静态壁纸目录（支持 ~ 展开）".to_string(),
            default: serde_json::json!("~/Pictures/lianwall"),
            constraints: None,
        },
        // ==================== video_engine ====================
        ConfigKeyInfo {
            key: "video_engine.decode".into(),
            value_type: "enum".into(),
            description:
                "原生解码策略：软件、必须Vulkan硬解、首帧失败时回退软件；实际选择写入daemon日志"
                    .into(),
            default: serde_json::json!("software"),
            constraints: Some(ConfigConstraints {
                min: None,
                max: None,
                enum_values: Some(vec!["software".into(), "vulkan".into(), "auto".into()]),
                pattern: None,
            }),
        },
        ConfigKeyInfo {
            key: "video_engine.backend".into(),
            value_type: "enum".into(),
            description: "视频后端；native 可选软件/Vulkan解码，需要明确的单个 display".into(),
            default: serde_json::json!("mpvpaper"),
            constraints: Some(ConfigConstraints {
                min: None,
                max: None,
                enum_values: Some(vec!["mpvpaper".into(), "native".into()]),
                pattern: None,
            }),
        },
        ConfigKeyInfo {
            key: "video_engine.fit".into(),
            value_type: "enum".into(),
            description: "原生视频缩放".into(),
            default: serde_json::json!("crop"),
            constraints: Some(ConfigConstraints {
                min: None,
                max: None,
                enum_values: Some(vec!["crop".into(), "fit".into()]),
                pattern: None,
            }),
        },
        ConfigKeyInfo {
            key: "video_engine.interval".to_string(),
            value_type: "integer".to_string(),
            description: "动态壁纸切换间隔（秒）".to_string(),
            default: serde_json::json!(600),
            constraints: Some(ConfigConstraints {
                min: Some(serde_json::json!(10)),
                max: Some(serde_json::json!(86400)),
                enum_values: None,
                pattern: None,
            }),
        },
        ConfigKeyInfo {
            key: "video_engine.display".to_string(),
            value_type: "string".to_string(),
            description: "目标显示器，\"*\" 表示所有显示器".to_string(),
            default: serde_json::json!("*"),
            constraints: None,
        },
        ConfigKeyInfo {
            key: "video_engine.mpvpaper_args".to_string(),
            value_type: "array".to_string(),
            description: "透传给 mpvpaper 的参数".to_string(),
            default: serde_json::json!([]),
            constraints: None,
        },
        ConfigKeyInfo {
            key: "video_engine.mpv_args".to_string(),
            value_type: "array".to_string(),
            description: "透传给 mpv 的参数（通过 mpvpaper -o 传递）".to_string(),
            default: serde_json::json!([
                "--no-audio",
                "--loop=inf",
                "--hwdec=auto",
                "--video-zoom=0",
                "--panscan=1.0"
            ]),
            constraints: None,
        },
        // ==================== image_engine ====================
        ConfigKeyInfo {
            key: "image_engine.interval".to_string(),
            value_type: "integer".to_string(),
            description: "静态壁纸切换间隔（秒）".to_string(),
            default: serde_json::json!(600),
            constraints: Some(ConfigConstraints {
                min: Some(serde_json::json!(10)),
                max: Some(serde_json::json!(86400)),
                enum_values: None,
                pattern: None,
            }),
        },
        ConfigKeyInfo {
            key: "image_engine.outputs".to_string(),
            value_type: "string".to_string(),
            description: "目标显示器，空字符串表示所有显示器，多个用逗号分隔".to_string(),
            default: serde_json::json!(""),
            constraints: None,
        },
        ConfigKeyInfo {
            key: "image_engine.awww_args".to_string(),
            value_type: "array".to_string(),
            description: "透传给 awww img 的参数".to_string(),
            default: serde_json::json!([
                "--transition-type=outer",
                "--transition-duration=2.0",
                "--transition-fps=60",
                "--transition-step=20",
                "--resize=crop"
            ]),
            constraints: None,
        },
        ConfigKeyInfo {
            key: "image_engine.backend".into(),
            value_type: "enum".into(),
            description: "图片后端；native 需要实验性编译功能及明确的单个输出".into(),
            default: serde_json::json!("awww"),
            constraints: Some(ConfigConstraints {
                min: None,
                max: None,
                enum_values: Some(vec!["awww".to_string(), "native".to_string()]),
                pattern: None,
            }),
        },
        ConfigKeyInfo {
            key: "image_engine.fit".into(),
            value_type: "enum".into(),
            description: "原生后端图片缩放".into(),
            default: serde_json::json!("crop"),
            constraints: Some(ConfigConstraints {
                min: None,
                max: None,
                enum_values: Some(vec!["crop".to_string(), "fit".to_string()]),
                pattern: None,
            }),
        },
        ConfigKeyInfo {
            key: "video_engine.transition".into(),
            value_type: "enum".into(),
            description: "视频切换动画；原生后端支持跨媒体 GPU 淡化".into(),
            default: serde_json::json!("none"),
            constraints: Some(ConfigConstraints {
                min: None,
                max: None,
                enum_values: Some(vec!["none".to_string(), "fade".to_string()]),
                pattern: None,
            }),
        },
        ConfigKeyInfo {
            key: "image_engine.transition".into(),
            value_type: "enum".into(),
            description: "原生后端切换动画".into(),
            default: serde_json::json!("fade"),
            constraints: Some(ConfigConstraints {
                min: None,
                max: None,
                enum_values: Some(vec!["none".to_string(), "fade".to_string()]),
                pattern: None,
            }),
        },
        ConfigKeyInfo {
            key: "image_engine.transition_ms".into(),
            value_type: "integer".into(),
            description: "原生切换动画时长（毫秒）".into(),
            default: serde_json::json!(400),
            constraints: Some(ConfigConstraints {
                min: Some(serde_json::json!(0)),
                max: Some(serde_json::json!(2000)),
                enum_values: None,
                pattern: None,
            }),
        },
        ConfigKeyInfo {
            key: "image_engine.transition_fps".into(),
            value_type: "integer".into(),
            description: "原生切换动画帧率上限".into(),
            default: serde_json::json!(60),
            constraints: Some(ConfigConstraints {
                min: Some(serde_json::json!(1)),
                max: Some(serde_json::json!(120)),
                enum_values: None,
                pattern: None,
            }),
        },
        ConfigKeyInfo {
            key: "video_engine.transition_ms".into(),
            value_type: "integer".into(),
            description: "原生切换动画时长（毫秒）".into(),
            default: serde_json::json!(400),
            constraints: Some(ConfigConstraints {
                min: Some(serde_json::json!(0)),
                max: Some(serde_json::json!(2000)),
                enum_values: None,
                pattern: None,
            }),
        },
        ConfigKeyInfo {
            key: "video_engine.transition_fps".into(),
            value_type: "integer".into(),
            description: "原生切换动画帧率上限".into(),
            default: serde_json::json!(60),
            constraints: Some(ConfigConstraints {
                min: Some(serde_json::json!(1)),
                max: Some(serde_json::json!(120)),
                enum_values: None,
                pattern: None,
            }),
        },
        // ==================== algorithm ====================
        ConfigKeyInfo {
            key: "algorithm.strategy".to_string(),
            value_type: "enum".to_string(),
            description: "壁纸选择策略，当前为顺时针偏置 softmax 概率选择".to_string(),
            default: serde_json::json!("clockwise_biased_softmax"),
            constraints: Some(ConfigConstraints {
                min: None,
                max: None,
                enum_values: Some(vec!["clockwise_biased_softmax".to_string()]),
                pattern: None,
            }),
        },
        ConfigKeyInfo {
            key: "algorithm.bias_lambda".to_string(),
            value_type: "number".to_string(),
            description: "左侧候选惩罚强度；越大越偏向顺时针方向".to_string(),
            default: serde_json::json!(0.35),
            constraints: Some(ConfigConstraints {
                min: Some(serde_json::json!(0.0)),
                max: Some(serde_json::json!(4.0)),
                enum_values: None,
                pattern: None,
            }),
        },
        ConfigKeyInfo {
            key: "algorithm.temperature".to_string(),
            value_type: "number".to_string(),
            description: "softmax 温度；越小越稳定，越大越随机".to_string(),
            default: serde_json::json!(0.28),
            constraints: Some(ConfigConstraints {
                min: Some(serde_json::json!(0.01)),
                max: Some(serde_json::json!(5.0)),
                enum_values: None,
                pattern: None,
            }),
        },
        // ==================== vram ====================
        ConfigKeyInfo {
            key: "vram.enabled".to_string(),
            value_type: "boolean".to_string(),
            description: "是否启用显存监控".to_string(),
            default: serde_json::json!(true),
            constraints: None,
        },
        ConfigKeyInfo {
            key: "vram.backend".to_string(),
            value_type: "enum".to_string(),
            description: "显存监控后端：auto（自动检测）或 custom（自定义命令）".to_string(),
            default: serde_json::json!("auto"),
            constraints: Some(ConfigConstraints {
                min: None,
                max: None,
                enum_values: Some(vec!["auto".to_string(), "custom".to_string()]),
                pattern: None,
            }),
        },
        ConfigKeyInfo {
            key: "vram.custom_command".to_string(),
            value_type: "string".to_string(),
            description:
                "自定义显存查询命令（backend=custom 时使用），stdout 需包含 used_mb=N 和 total_mb=N"
                    .to_string(),
            default: serde_json::json!(""),
            constraints: None,
        },
        ConfigKeyInfo {
            key: "vram.threshold_percent".to_string(),
            value_type: "number".to_string(),
            description: "降级阈值：显存剩余低于此百分比时切换到静态壁纸".to_string(),
            default: serde_json::json!(25.0),
            constraints: Some(ConfigConstraints {
                min: Some(serde_json::json!(5.0)),
                max: Some(serde_json::json!(50.0)),
                enum_values: None,
                pattern: None,
            }),
        },
        ConfigKeyInfo {
            key: "vram.recovery_percent".to_string(),
            value_type: "number".to_string(),
            description: "恢复阈值：显存剩余高于此百分比时恢复动态壁纸".to_string(),
            default: serde_json::json!(40.0),
            constraints: Some(ConfigConstraints {
                min: Some(serde_json::json!(20.0)),
                max: Some(serde_json::json!(80.0)),
                enum_values: None,
                pattern: None,
            }),
        },
        ConfigKeyInfo {
            key: "vram.check_interval".to_string(),
            value_type: "integer".to_string(),
            description: "显存检测间隔（秒）".to_string(),
            default: serde_json::json!(2),
            constraints: Some(ConfigConstraints {
                min: Some(serde_json::json!(1)),
                max: Some(serde_json::json!(60)),
                enum_values: None,
                pattern: None,
            }),
        },
        ConfigKeyInfo {
            key: "vram.cooldown_seconds".to_string(),
            value_type: "integer".to_string(),
            description: "降级冷却时间（秒），防止频繁切换".to_string(),
            default: serde_json::json!(30),
            constraints: Some(ConfigConstraints {
                min: Some(serde_json::json!(10)),
                max: Some(serde_json::json!(600)),
                enum_values: None,
                pattern: None,
            }),
        },
        // ==================== daemon ====================
        ConfigKeyInfo {
            key: "daemon.socket_path".to_string(),
            value_type: "string".to_string(),
            description: "Unix Socket 路径".to_string(),
            default: serde_json::json!("/tmp/lianwall.sock"),
            constraints: None,
        },
        ConfigKeyInfo {
            key: "daemon.pid_path".to_string(),
            value_type: "string".to_string(),
            description: "PID 文件路径".to_string(),
            default: serde_json::json!("/tmp/lianwall.pid"),
            constraints: None,
        },
        ConfigKeyInfo {
            key: "daemon.log_level".to_string(),
            value_type: "string".to_string(),
            description: "日志级别".to_string(),
            default: serde_json::json!("info"),
            constraints: Some(ConfigConstraints {
                min: None,
                max: None,
                enum_values: Some(vec![
                    "error".to_string(),
                    "warn".to_string(),
                    "info".to_string(),
                    "debug".to_string(),
                    "trace".to_string(),
                ]),
                pattern: None,
            }),
        },
    ]
}

/// 获取壁纸空间
async fn get_space(state: &Arc<SharedState>, mode: Option<WallMode>) -> Response {
    let engine = state.get_engine_state().await;
    let mode = mode.unwrap_or(engine.mode);

    let space = if mode == WallMode::Video {
        state.get_video_space().await
    } else {
        state.get_image_space().await
    };

    let items: Vec<WallpaperPoint> = space
        .items
        .iter()
        .enumerate()
        .map(|(i, w)| {
            let filename = w
                .path
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            let in_cooldown = space.cooldown_queue.contains(&i);
            let is_current = space.current_index == Some(i);

            WallpaperPoint {
                time_constraints: w.time_constraints.iter().map(ToString::to_string).collect(),
                index: i,
                filename,
                path: w.path.clone(),
                angle: w.angle,
                locked: w.locked,
                in_cooldown,
                is_current,
            }
        })
        .collect();

    Response::Space(SpaceSnapshot {
        mode,
        items,
        pointer_angle: space.pointer,
        cooldown_size: space.cooldown_queue.len(),
        current_index: space.current_index,
    })
}

/// 获取时间调度信息
async fn get_time_info(state: &Arc<SharedState>) -> Response {
    let video_space = state.get_video_space().await;
    let image_space = state.get_image_space().await;
    let time_points = state.get_time_points().await;
    let (video_scanned, image_scanned) = *state.scanned_counts.read().await;

    let current_time = chrono::Local::now().format("%H:%M").to_string();
    let now = TimePoint::now();

    // 构建时间点列表（排序后的字符串）
    let time_points_vec: Vec<String> = time_points
        .iter()
        .map(|tp| format!("{:02}:{:02}", tp.hour, tp.minute))
        .collect();

    // 计算下一个时间点（复用 core 库函数）
    let next_time_point = lianwall_core::wallpaper::next_key_point(&now, &time_points)
        .map(|tp| format!("{:02}:{:02}", tp.hour, tp.minute));

    let video_schedule = build_mode_schedule(
        &video_space,
        &time_points_vec,
        &next_time_point,
        video_scanned,
    );
    let image_schedule = build_mode_schedule(
        &image_space,
        &time_points_vec,
        &next_time_point,
        image_scanned,
    );

    Response::TimeInfo(TimeScheduleInfo {
        current_time,
        video_schedule,
        image_schedule,
    })
}

/// 为单个模式构建调度信息
fn build_mode_schedule(
    space: &WallpaperSpace,
    time_points: &[String],
    next_time_point: &Option<String>,
    scanned_count: usize,
) -> ModeSchedule {
    let wallpaper_segments: Vec<WallpaperTimeSegment> = space
        .items
        .iter()
        .map(|item| {
            let filename = item
                .path
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();

            let all_day = item.time_constraints.is_empty();

            let active_ranges: Vec<TimeRangeInfo> = if all_day {
                vec![] // 全天可用时不返回具体范围
            } else {
                item.time_constraints
                    .iter()
                    .map(|range| TimeRangeInfo {
                        start: format!("{:02}:{:02}", range.start.hour, range.start.minute),
                        end: format!("{:02}:{:02}", range.end.hour, range.end.minute),
                        crosses_midnight: range.crosses_midnight(),
                    })
                    .collect()
            };

            WallpaperTimeSegment {
                filename,
                path: item.path.clone(),
                active_ranges,
                all_day,
            }
        })
        .collect();

    ModeSchedule {
        scanned_count,
        active_count: space.items.iter().filter(|w| !w.locked).count(),
        time_points: time_points.to_vec(),
        next_time_point: next_time_point.clone(),
        wallpaper_segments,
    }
}
