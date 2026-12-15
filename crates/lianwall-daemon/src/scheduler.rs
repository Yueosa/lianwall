//! Scheduler - 壁纸切换调度器
//!
//! 负责：
//! - 统一驱动所有输出槽位（单屏即 N=1）的独立定时轮换
//! - 时间点调度（到达新时间段时重建向量空间）
//! - GPU 监控与多输出 VRAM 自动降级/选择性升级

use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::{interval, sleep};

use lianwall_core::socket::Request;
use lianwall_core::wallpaper::TimePoint;

use crate::command::CommandMsg;
use crate::event::{Event, EventBus};
use crate::state::SharedState;

/// 运行调度器
pub async fn run(state: Arc<SharedState>, event_bus: EventBus, cmd_tx: mpsc::Sender<CommandMsg>) {
    tracing::info!("Scheduler started");

    let mut shutdown_rx = state.shutdown_receiver();
    let mut event_rx = event_bus.subscribe();
    let schedule_notify = state.outputs.schedule_notifier();

    // 发布初始调度状态供订阅者同步
    event_bus.publish(Event::SchedulerTick);

    // 计算下一个时间点的等待时间
    let mut time_point_sleep = create_time_point_sleep(&state).await;

    while !state.is_shutting_down() {
        let next_deadline = state.outputs.next_rotation_deadline().await;
        let rotation_sleep = async {
            match next_deadline {
                Some(deadline) => {
                    tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)).await;
                }
                None => std::future::pending::<()>().await,
            }
        };

        tokio::select! {
            // 到达最早的任意输出轮换截止时间
            _ = rotation_sleep => {
                state.outputs.run_due_rotations(&state, &event_bus).await;
            }

            // 任一输出槽位调度发生变化，重新计算最早截止时间
            _ = schedule_notify.notified() => {}

            // 时间点到达，重建向量空间
            _ = &mut time_point_sleep => {
                let now = TimePoint::now();
                let time_str = format!("{:02}:{:02}", now.hour, now.minute);

                tracing::info!("Time point {} reached, triggering rescan to rebuild space", time_str);

                let (response_tx, _) = tokio::sync::oneshot::channel();
                let _ = cmd_tx.send(CommandMsg {
                    request: Request::Rescan,
                    response_tx,
                }).await;

                let time_points = state.get_time_points().await;
                let next_tp = lianwall_core::wallpaper::next_key_point(&now, &time_points);
                let next_time_str = next_tp.map(|tp| format!("{:02}:{:02}", tp.hour, tp.minute));

                event_bus.publish(Event::TimePointReached {
                    time: time_str,
                    next_time: next_time_str,
                });

                time_point_sleep = create_time_point_sleep(&state).await;
            }

            // 监听事件
            result = event_rx.recv() => {
                match result {
                    Ok(Event::ConfigChanged { key, .. }) if key == "all" => {
                        tracing::info!("Full config reload detected, triggering rescan");
                        let (response_tx, _) = tokio::sync::oneshot::channel();
                        let _ = cmd_tx.send(CommandMsg {
                            request: Request::Rescan,
                            response_tx,
                        }).await;
                    }
                    Ok(Event::SpaceUpdated { .. }) => {
                        time_point_sleep = create_time_point_sleep(&state).await;
                    }
                    Ok(_) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                        tracing::warn!("Scheduler missed {} events; refreshing time point schedule", n);
                        time_point_sleep = create_time_point_sleep(&state).await;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        tracing::info!("Event bus closed, scheduler stopping");
                        break;
                    }
                }
            }

            // 收到关闭信号
            _ = shutdown_rx.recv() => {
                tracing::info!("Scheduler shutting down");
                break;
            }
        }
    }

    tracing::info!("Scheduler stopped");
}

/// 创建等待下一个时间点的 sleep future
async fn create_time_point_sleep(state: &SharedState) -> std::pin::Pin<Box<tokio::time::Sleep>> {
    let time_points = state.get_time_points().await;

    if time_points.is_empty() {
        tracing::debug!("No time points configured, time point scheduler disabled");
        return Box::pin(sleep(Duration::from_secs(86400 * 365)));
    }

    let now = TimePoint::now();
    if let Some(next_point) = lianwall_core::wallpaper::next_key_point(&now, &time_points) {
        let wait_secs = now.seconds_until(&next_point);
        tracing::info!(
            "Next time point: {:02}:{:02}, waiting {} seconds",
            next_point.hour,
            next_point.minute,
            wait_secs
        );
        Box::pin(sleep(Duration::from_secs(wait_secs)))
    } else {
        Box::pin(sleep(Duration::from_secs(86400 * 365)))
    }
}

/// GPU 监控 Task
///
/// 负责：
/// 1. 定期查询 VRAM 状态
/// 2. 调用 decide() 做降级/升级决策（包含冷却逻辑）
/// 3. 对所有受影响的输出执行多输出 VRAM 降级 / 选择性升级
/// 4. 更新状态快照供查询使用
pub async fn gpu_monitor(state: Arc<SharedState>, event_bus: EventBus) {
    use lianwall_core::gpu::{GpuBackend, VramAction, VramState};
    tracing::info!("GPU monitor started");
    let mut shutdown_rx = state.shutdown_receiver();
    let mut config_events = event_bus.subscribe();
    let mut timer = interval(Duration::from_secs(
        state.get_config().await.vram.check_interval.max(1),
    ));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    'monitor: while !state.is_shutting_down() {
        tokio::select! {
            _ = shutdown_rx.recv() => break,
            event = config_events.recv() => {
                if matches!(event, Ok(Event::ConfigChanged { ref key, .. }) if key == "all" || key.starts_with("vram.")) {
                    let config = state.get_config().await;
                    timer = interval(Duration::from_secs(config.vram.check_interval.max(1)));
                    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                    if !config.vram.enabled {
                        *state.gpu_state.write().await = None;
                        *state.gpu_snapshot.write().await = crate::state::GpuSnapshot::empty();
                    }
                }
            }
            _ = timer.tick() => {
                let config = state.get_config().await;
                if !config.vram.enabled || state.vram_override.read().await.is_some() { continue; }
                let backend = match config.vram.backend {
                    lianwall_core::config::VramBackend::Auto => lianwall_core::gpu::detect_backend().await,
                    lianwall_core::config::VramBackend::Custom => GpuBackend::Custom { command: config.vram.custom_command.clone() },
                };
                let sample = tokio::select! {
                    _ = shutdown_rx.recv() => break 'monitor,
                    result = lianwall_core::gpu::query_vram(backend.clone()) => result,
                };
                let info = match sample {
                    Ok(info) => info,
                    Err(error) => { tracing::debug!(%error, "GPU query failed; retaining previous state"); continue; }
                };
                let latest = state.get_config().await;
                if !latest.vram.enabled || latest.vram.backend != config.vram.backend
                    || latest.vram.custom_command != config.vram.custom_command
                    || state.vram_override.read().await.is_some() { continue; }
                let (action, degraded) = {
                    let mut guard = state.gpu_state.write().await;
                    let vram = guard.get_or_insert_with(|| VramState::new(backend.clone()));
                    vram.backend = backend.clone();
                    let action = lianwall_core::gpu::decide(vram, &latest.vram, &info);
                    (action, vram.degraded)
                };
                state.update_gpu_snapshot(info.clone(), degraded, backend).await;
                event_bus.publish(Event::GpuStateUpdated { action, vram_info: Some(info) });
                match action {
                    VramAction::Downgrade => {
                        if let Err(error) = state.outputs.apply_vram_downgrade(&state, &event_bus).await {
                            tracing::warn!(%error, "Automatic VRAM downgrade failed");
                        }
                    }
                    VramAction::Upgrade => {
                        if let Err(error) = state.outputs.apply_vram_upgrade(&state, &event_bus).await {
                            tracing::warn!(%error, "Automatic VRAM upgrade failed");
                        }
                    }
                    VramAction::Keep => {}
                }
            }
        }
    }
    tracing::info!("GPU monitor stopped");
}

#[cfg(test)]
mod gpu_regression_tests {
    use super::*;
    #[tokio::test]
    async fn monitoring_can_be_enabled_at_runtime_and_queries_only_once() {
        let directory = tempfile::tempdir().unwrap();
        let marker = directory.path().join("queries");
        let mut config: lianwall_core::config::Config =
            toml::from_str(lianwall_core::config::DEFAULT_CONFIG_TOML).unwrap();
        config.vram.enabled = false;
        config.vram.check_interval = 60;
        config.vram.backend = lianwall_core::config::VramBackend::Custom;
        config.vram.custom_command = format!(
            "printf x >> '{}'; printf 'used_mb=1\ntotal_mb=1024\n'",
            marker.display()
        );
        let state = SharedState::init(config).await.unwrap();
        let events = EventBus::new(32);
        let task = tokio::spawn(gpu_monitor(state.clone(), events.clone()));
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!marker.exists());
        state.config.write().await.vram.enabled = true;
        events.publish(Event::ConfigChanged {
            key: "vram.enabled".into(),
            old_value: serde_json::json!(false),
            new_value: serde_json::json!(true),
        });
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if state.gpu_snapshot.read().await.vram_info.is_some() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(std::fs::read(&marker).unwrap(), b"x");
        state.config.write().await.vram.enabled = false;
        events.publish(Event::ConfigChanged {
            key: "vram.enabled".into(),
            old_value: serde_json::json!(true),
            new_value: serde_json::json!(false),
        });
        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                if state.gpu_state.read().await.is_none() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert!(state.gpu_snapshot.read().await.vram_info.is_none());
        state.trigger_shutdown();
        task.await.unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handler;
    use lianwall_core::config::WallMode;
    use lianwall_core::socket::Response;

    async fn fixture() -> (Arc<SharedState>, EventBus) {
        let mut config: lianwall_core::config::Config =
            toml::from_str(lianwall_core::config::DEFAULT_CONFIG_TOML).unwrap();
        config.video_engine.interval = 60;
        config.image_engine.interval = 60;
        (SharedState::init(config).await.unwrap(), EventBus::new(32))
    }

    async fn next_schedule(receiver: &mut tokio::sync::broadcast::Receiver<Event>) {
        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                if matches!(receiver.recv().await.unwrap(), Event::SchedulerTick) {
                    return;
                }
            }
        })
        .await
        .expect("scheduler did not publish the updated deadline");
    }

    #[tokio::test]
    async fn test_paused_schedule_has_no_deadline() {
        let (state, events) = fixture().await;
        let mut receiver = events.subscribe();
        let reply = handler::handle_command(&state, &events, Request::PauseRotation).await;
        assert!(matches!(reply, Response::Ok));
        next_schedule(&mut receiver).await;
        assert_eq!(state.next_switch_remaining_secs().await, None);
        assert_eq!(state.outputs.next_rotation_deadline().await, None);
    }

    #[tokio::test]
    async fn test_mode_change_resets_equal_interval_schedule() {
        let (state, events) = fixture().await;
        let mut receiver = events.subscribe();
        let (sender, _commands) = mpsc::channel(4);
        let task = tokio::spawn(run(state.clone(), events.clone(), sender));
        next_schedule(&mut receiver).await;
        state
            .set_next_switch(Some(std::time::Instant::now() + Duration::from_secs(5)))
            .await;
        let reply = handler::handle_command(
            &state,
            &events,
            Request::SetMode {
                mode: WallMode::Image,
            },
        )
        .await;
        assert!(matches!(reply, Response::Ok));
        next_schedule(&mut receiver).await;
        assert!(state.next_switch_remaining_secs().await.unwrap() >= 58);
        state.trigger_shutdown();
        let _ = task.await;
    }

    #[tokio::test]
    async fn test_full_config_reload_triggers_rescan() {
        let (state, events) = fixture().await;
        let (sender, mut commands) = mpsc::channel(4);
        let task = tokio::spawn(run(state.clone(), events.clone(), sender));
        tokio::time::sleep(Duration::from_millis(20)).await;
        events.publish(Event::ConfigChanged {
            key: "all".into(),
            old_value: serde_json::Value::Null,
            new_value: serde_json::Value::Null,
        });
        let msg = tokio::time::timeout(Duration::from_secs(1), commands.recv())
            .await
            .expect("scheduler did not enqueue Rescan after reload")
            .unwrap();
        assert!(matches!(msg.request, Request::Rescan));
        state.trigger_shutdown();
        let _ = task.await;
    }
}
