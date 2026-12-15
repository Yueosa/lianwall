//! Command Handler - 修改操作处理
//!
//! 这些请求会修改状态，通过 CommandQueue 串行执行或委托给统一 OutputManager。

use std::path::PathBuf;
use std::sync::Arc;

use lianwall_core::config::WallMode;
use lianwall_core::socket::{ErrorCode, Request, Response, WallpaperTrigger};
use lianwall_core::wallpaper::{WeightsFile, export_to_persisted, save_weights};

use crate::event::{Event, EventBus, SpaceUpdateReason};
use crate::output_playback::OutputAction;
use crate::state::SharedState;

/// 处理命令请求
pub async fn handle_command(
    state: &Arc<SharedState>,
    event_bus: &EventBus,
    request: Request,
) -> Response {
    match request {
        Request::Ping => Response::Pong {
            uptime_secs: state.uptime_secs(),
            protocol_version: lianwall_core::socket::PROTOCOL_VERSION,
        },

        Request::Next { trigger_hint } => {
            let trigger = trigger_hint.unwrap_or(WallpaperTrigger::ManualNext);
            let action = match trigger {
                WallpaperTrigger::VramDowngrade => OutputAction::Mode(WallMode::Image, trigger),
                WallpaperTrigger::VramUpgrade => OutputAction::Mode(WallMode::Video, trigger),
                _ => OutputAction::Next(trigger),
            };
            state
                .outputs
                .execute_primary(state, event_bus, action)
                .await
        }
        Request::Prev { trigger_hint } => {
            let trigger = trigger_hint.unwrap_or(WallpaperTrigger::ManualPrev);
            state
                .outputs
                .execute_primary(state, event_bus, OutputAction::Prev(trigger))
                .await
        }
        Request::SetWallpaper { path } => {
            state
                .outputs
                .execute_primary(
                    state,
                    event_bus,
                    OutputAction::Set(path, WallpaperTrigger::ManualSet),
                )
                .await
        }
        Request::SetMode { mode } => {
            state
                .outputs
                .execute_primary(
                    state,
                    event_bus,
                    OutputAction::Mode(mode, WallpaperTrigger::ModeSwitch),
                )
                .await
        }

        Request::SetOutputWallpaper { output, path } => {
            state
                .outputs
                .execute_output(
                    state,
                    event_bus,
                    output,
                    OutputAction::Set(path, WallpaperTrigger::ManualSet),
                )
                .await
        }
        Request::SetOutputMode { output, mode } => {
            state
                .outputs
                .execute_output(
                    state,
                    event_bus,
                    output,
                    OutputAction::Mode(mode, WallpaperTrigger::ModeSwitch),
                )
                .await
        }
        Request::NextOutputWallpaper { output } => {
            state
                .outputs
                .execute_output(
                    state,
                    event_bus,
                    output,
                    OutputAction::Next(WallpaperTrigger::ManualNext),
                )
                .await
        }
        Request::PrevOutputWallpaper { output } => {
            state
                .outputs
                .execute_output(
                    state,
                    event_bus,
                    output,
                    OutputAction::Prev(WallpaperTrigger::ManualPrev),
                )
                .await
        }
        Request::SetOutputRotation {
            output,
            interval_secs,
        } => {
            state
                .outputs
                .set_output_rotation(state, event_bus, &output, interval_secs)
                .await
        }
        Request::StepAllOutputs { backwards } => {
            state.outputs.step_all(state, event_bus, backwards).await
        }

        Request::SetFavorite { path, favorite } => {
            match state.library.favorite(&path, favorite).await {
                Ok(()) => {
                    event_bus.publish(Event::LibraryChanged { path, favorite });
                    Response::ok()
                }
                Err(error) => Response::error(ErrorCode::InternalError, error),
            }
        }

        Request::Lock { path } => handle_lock(state, event_bus, path).await,
        Request::Unlock { path } => handle_unlock(state, event_bus, path).await,
        Request::ToggleLock { path } => handle_toggle_lock(state, event_bus, path).await,

        Request::SetConfig { key, value } => handle_set_config(state, event_bus, key, value).await,
        Request::ReloadConfig => handle_reload_config(state, event_bus).await,

        Request::Rescan => handle_rescan(state, event_bus).await,

        Request::ReloadHooks => handle_reload_hooks(state).await,

        Request::Shutdown => handle_shutdown(state, event_bus).await,

        Request::VramOverride { action } => {
            state
                .outputs
                .apply_vram_override(state, event_bus, action)
                .await
        }

        Request::PauseRotation => state.outputs.pause_primary_rotation(state, event_bus).await,
        Request::ResumeRotation => {
            state
                .outputs
                .resume_primary_rotation(state, event_bus)
                .await
        }

        // Query 请求不应该到这里
        _ => Response::error(ErrorCode::InvalidRequest, "Not a command request"),
    }
}

/// 锁定操作类型
enum LockAction {
    Lock,
    Unlock,
    Toggle,
}

/// 修改壁纸锁定状态的统一处理函数
///
/// 同时搜索 video_space 和 image_space，允许跨模式锁定
/// 如果壁纸不在任何空间中，返回 NotFound 错误
async fn modify_lock_state(
    state: &Arc<SharedState>,
    event_bus: &EventBus,
    path: PathBuf,
    action: LockAction,
) -> Response {
    let current_mode = state.outputs.primary_summary(state).await.mode;

    // 同时在两个空间中搜索并修改锁定状态
    let mut found_in_video = false;
    let mut found_in_image = false;

    // 搜索 video_space
    {
        let mut space = state.video_space.write().await;
        if let Some(item) = space.items.iter_mut().find(|w| w.path == path) {
            match action {
                LockAction::Lock => item.locked = true,
                LockAction::Unlock => item.locked = false,
                LockAction::Toggle => item.locked = !item.locked,
            }
            found_in_video = true;
        }
    }

    // 搜索 image_space
    {
        let mut space = state.image_space.write().await;
        if let Some(item) = space.items.iter_mut().find(|w| w.path == path) {
            match action {
                LockAction::Lock => item.locked = true,
                LockAction::Unlock => item.locked = false,
                LockAction::Toggle => item.locked = !item.locked,
            }
            found_in_image = true;
        }
    }

    if !found_in_video && !found_in_image {
        return Response::error(
            ErrorCode::NotFound,
            format!("Wallpaper not found in any space: {:?}", path),
        );
    }

    // 立即保存锁定状态到持久化文件
    {
        let video_space = state.video_space.read().await;
        let image_space = state.image_space.read().await;

        let weights = WeightsFile {
            version: 1,
            video: export_to_persisted(&video_space),
            image: export_to_persisted(&image_space),
        };

        if let Err(e) = save_weights(&weights) {
            tracing::warn!("Failed to save lock state: {}", e);
        }
    }

    // 发布空间更新事件
    // 如果找到的空间与当前模式一致，发布当前模式的事件
    // 否则发布找到壁纸的空间的事件
    let event_mode = if found_in_video && current_mode == WallMode::Video {
        WallMode::Video
    } else if found_in_image && current_mode == WallMode::Image {
        WallMode::Image
    } else if found_in_video {
        WallMode::Video
    } else {
        WallMode::Image
    };

    publish_space_updated_event(state, event_bus, event_mode, SpaceUpdateReason::LockChange).await;

    Response::ok()
}

/// 发布空间更新事件的辅助函数
async fn publish_space_updated_event(
    state: &Arc<SharedState>,
    event_bus: &EventBus,
    mode: WallMode,
    reason: SpaceUpdateReason,
) {
    let (total, available, locked, in_cooldown) = {
        let space = if mode == WallMode::Video {
            state.video_space.read().await
        } else {
            state.image_space.read().await
        };
        let total = space.items.len();
        let locked = space.items.iter().filter(|w| w.locked).count();
        let in_cooldown = space.cooldown_queue.len();
        let available = space.ready_count();
        (total, available, locked, in_cooldown)
    };
    event_bus.publish(Event::SpaceUpdated {
        reason,
        mode,
        total,
        available,
        locked,
        in_cooldown,
    });
}

/// 锁定壁纸
async fn handle_lock(state: &Arc<SharedState>, event_bus: &EventBus, path: PathBuf) -> Response {
    modify_lock_state(state, event_bus, path, LockAction::Lock).await
}

/// 解锁壁纸
async fn handle_unlock(state: &Arc<SharedState>, event_bus: &EventBus, path: PathBuf) -> Response {
    modify_lock_state(state, event_bus, path, LockAction::Unlock).await
}

/// 切换锁定状态
async fn handle_toggle_lock(
    state: &Arc<SharedState>,
    event_bus: &EventBus,
    path: PathBuf,
) -> Response {
    modify_lock_state(state, event_bus, path, LockAction::Toggle).await
}

/// 设置配置
async fn handle_set_config(
    state: &Arc<SharedState>,
    event_bus: &EventBus,
    key: String,
    value: serde_json::Value,
) -> Response {
    let mut candidate = state.get_config().await;
    let old_value =
        lianwall_core::config::get_value(&candidate, &key).unwrap_or(serde_json::Value::Null);
    let value = match lianwall_core::config::set_value(&mut candidate, &key, value) {
        Ok(value) => value,
        Err(error) => return Response::error(ErrorCode::InvalidRequest, error),
    };
    // Temporary PauseRotation overrides must not leak into unrelated disk edits.
    let mut config_to_save = candidate.clone();
    if key != "video_engine.interval"
        && let Some(saved) = *state.saved_video_interval.read().await
    {
        config_to_save.video_engine.interval = saved;
    }
    if key != "image_engine.interval"
        && let Some(saved) = *state.saved_image_interval.read().await
    {
        config_to_save.image_engine.interval = saved;
    }
    if let Err(error) = lianwall_core::config::update(lianwall_core::config::ConfigUpdateInput {
        path: None,
        config: config_to_save,
    }) {
        return Response::error(
            ErrorCode::ConfigError,
            format!("Failed to save config: {error}"),
        );
    }
    // Commit only after persistence succeeds; errors leave memory and events unchanged.
    let log_level = candidate.daemon.log_level.clone();
    state.set_config(candidate).await;
    if key == "daemon.log_level"
        && let Err(error) = state.logs.set_level(&log_level)
    {
        tracing::error!(
            %error,
            "Saved log level could not be applied to the active subscriber"
        );
    }
    if key == "video_engine.interval" {
        *state.saved_video_interval.write().await = None;
    } else if key == "image_engine.interval" {
        *state.saved_image_interval.write().await = None;
    }

    let changed = old_value != value;
    state.outputs.on_config_changed(state, &key, changed).await;

    // 发布配置变更事件
    event_bus.publish(Event::ConfigChanged {
        key: key.clone(),
        old_value,
        new_value: value,
    });
    if changed
        && matches!(
            key.as_str(),
            "video_engine.interval" | "image_engine.interval"
        )
    {
        event_bus.publish(Event::SchedulerTick);
    }

    tracing::info!("Config key '{}' updated and saved", key);
    Response::ok()
}

/// 重载配置
async fn handle_reload_config(state: &Arc<SharedState>, event_bus: &EventBus) -> Response {
    match lianwall_core::config::read(lianwall_core::config::ConfigReadInput { path: None }) {
        Ok(result) => {
            if let Err(error) = state.logs.set_level(&result.config.daemon.log_level) {
                return Response::error(ErrorCode::ConfigError, error);
            }
            *state.config.write().await = result.config;
            // 磁盘配置为准,清除悬空的轮换暂停态
            *state.saved_video_interval.write().await = None;
            *state.saved_image_interval.write().await = None;
            state.outputs.on_config_reloaded(state).await;
            // 整体重载时 key 为 "all"，old/new 为 null
            event_bus.publish(Event::ConfigChanged {
                key: "all".to_string(),
                old_value: serde_json::Value::Null,
                new_value: serde_json::Value::Null,
            });
            event_bus.publish(Event::SchedulerTick);
            Response::ok()
        }
        Err(e) => Response::error(
            ErrorCode::ConfigError,
            format!("Failed to reload config: {}", e),
        ),
    }
}

/// 重新加载 hooks.toml
async fn handle_reload_hooks(state: &Arc<SharedState>) -> Response {
    let guard = state.hook_handle.read().await;
    match guard.as_ref() {
        Some(handle) => match handle.reload().await {
            Ok(enabled) => {
                tracing::info!("Hooks reloaded: {} enabled", enabled);
                Response::ok()
            }
            Err(e) => Response::error(
                ErrorCode::ConfigError,
                format!("Failed to reload hooks: {}", e),
            ),
        },
        None => Response::error(ErrorCode::InternalError, "Hook system not initialized"),
    }
}

/// 重新扫描壁纸目录
///
/// 设计决策：异步执行 + 进度事件通知
/// 会根据当前时间过滤活跃壁纸
async fn handle_rescan(state: &Arc<SharedState>, event_bus: &EventBus) -> Response {
    let config = state.get_config().await;
    let state = Arc::clone(state);
    let event_bus = event_bus.clone();

    // 在后台执行扫描
    tokio::spawn(async move {
        tracing::info!("Starting rescan...");

        // 扫描视频目录
        let video_result = lianwall_core::wallpaper::scan_directory_async(
            config.paths.video_dir.clone(),
            true, // is_video
        )
        .await;

        // 扫描图片目录
        let image_result = lianwall_core::wallpaper::scan_directory_async(
            config.paths.image_dir.clone(),
            false, // is_video
        )
        .await;

        // 收集所有壁纸（用于时间点）
        let mut all_wallpapers = Vec::new();
        let video_wallpapers = video_result
            .as_ref()
            .map(|r| r.wallpapers.clone())
            .unwrap_or_default();
        let image_wallpapers = image_result
            .as_ref()
            .map(|r| r.wallpapers.clone())
            .unwrap_or_default();
        all_wallpapers.extend(video_wallpapers.clone());
        all_wallpapers.extend(image_wallpapers.clone());
        state
            .library
            .discover(all_wallpapers.iter().map(|item| {
                (
                    item.path.clone(),
                    item.time_constraints
                        .iter()
                        .map(ToString::to_string)
                        .collect(),
                )
            }))
            .await;

        state
            .library
            .scan_geometry(all_wallpapers.iter().map(|item| item.path.clone()))
            .await;

        // 保存原始扫描总数（过滤前）到 state，供 status 查询
        *state.scanned_counts.write().await = (video_wallpapers.len(), image_wallpapers.len());

        // 更新时间点缓存（在过滤前收集）
        let time_points = lianwall_core::wallpaper::collect_time_points(&all_wallpapers);
        tracing::info!("Found {} time points after rescan", time_points.len());
        state.set_time_points(time_points).await;

        // 根据当前时间过滤活跃壁纸
        let active_videos = lianwall_core::wallpaper::filter_active(&video_wallpapers);
        let active_images = lianwall_core::wallpaper::filter_active(&image_wallpapers);

        tracing::info!(
            "Time filter: {}/{} videos active, {}/{} images active",
            active_videos.len(),
            video_wallpapers.len(),
            active_images.len(),
            image_wallpapers.len()
        );

        // 更新视频空间（保留历史状态）
        {
            let active_videos_owned: Vec<_> = active_videos.into_iter().cloned().collect();
            let mut video_space = state.video_space.write().await;
            *video_space = lianwall_core::wallpaper::rebuild_space(
                active_videos_owned,
                Some(&video_space),
                None,
                0,
            );
        }

        // 更新图片空间（保留历史状态）
        {
            let active_images_owned: Vec<_> = active_images.into_iter().cloned().collect();
            let mut image_space = state.image_space.write().await;
            *image_space = lianwall_core::wallpaper::rebuild_space(
                active_images_owned,
                Some(&image_space),
                None,
                0,
            );
        }

        // 发布完成事件（分别发布视频和图片空间的更新）
        {
            let video_space = state.video_space.read().await;
            let total = video_space.items.len();
            let locked = video_space.items.iter().filter(|w| w.locked).count();
            let in_cooldown = video_space.cooldown_queue.len();
            let available = video_space.ready_count();
            event_bus.publish(Event::SpaceUpdated {
                reason: SpaceUpdateReason::Rescan,
                mode: WallMode::Video,
                total,
                available,
                locked,
                in_cooldown,
            });
        }

        {
            let image_space = state.image_space.read().await;
            let total = image_space.items.len();
            let locked = image_space.items.iter().filter(|w| w.locked).count();
            let in_cooldown = image_space.cooldown_queue.len();
            let available = image_space.ready_count();
            event_bus.publish(Event::SpaceUpdated {
                reason: SpaceUpdateReason::Rescan,
                mode: WallMode::Image,
                total,
                available,
                locked,
                in_cooldown,
            });
        }

        let summary = state.outputs.primary_summary(&state).await;
        let current_valid = if let Some(ref path) = summary.current {
            let space = if summary.mode == WallMode::Video {
                state.video_space.read().await
            } else {
                state.image_space.read().await
            };
            space.items.iter().any(|w| &w.path == path)
        } else {
            false
        };

        if !current_valid && summary.current.is_some() {
            tracing::warn!(
                "Current wallpaper {:?} no longer in space after rescan, will switch on next interval",
                summary.current
            );
        }

        let video_count = state.video_space.read().await.len();
        let image_count = state.image_space.read().await.len();
        tracing::info!(
            "Rescan complete: {} videos, {} images",
            video_count,
            image_count
        );
    });

    // 立即返回
    Response::ok()
}

/// 关闭 daemon
async fn handle_shutdown(state: &Arc<SharedState>, _event_bus: &EventBus) -> Response {
    tracing::info!("Shutdown requested");

    // main owns the shared hook/persistence/engine cleanup path.
    // 触发关闭信号
    state.trigger_shutdown();

    Response::ok()
}
