#[cfg(feature = "native-image")]
use lianwall_core::socket::OutputChange;
use lianwall_core::socket::{ErrorCode, Response};
use std::{path::PathBuf, sync::Arc};

#[cfg(feature = "native-image")]
use {crate::render_worker::RenderWorker, std::collections::HashMap, tokio::sync::Mutex};

#[cfg(feature = "native-image")]
type OutputSlot = Arc<Mutex<Playback>>;

#[cfg(feature = "native-image")]
#[derive(Default)]
struct Playback {
    engine: Option<RenderWorker>,
    last_path: Option<PathBuf>,
    description: Option<String>,
    reconnect_attempts: u8,
    startup_restore: bool,
    rotation: Rotation,
    history: crate::state::PlaybackHistory,
}

#[cfg(feature = "native-image")]
#[derive(Default)]
struct Rotation {
    interval: u32,
    deadline: Option<tokio::time::Instant>,
}

#[cfg(feature = "native-image")]
impl Rotation {
    fn reset(&mut self, now: tokio::time::Instant) {
        self.deadline = (self.interval != 0)
            .then(|| now + std::time::Duration::from_secs(self.interval.into()));
    }

    fn due(&self, now: tokio::time::Instant) -> bool {
        self.deadline.is_some_and(|deadline| deadline <= now)
    }
}

#[cfg(feature = "native-image")]
#[derive(Clone, serde::Deserialize, serde::Serialize)]
struct SavedOutput {
    path: PathBuf,
    description: Option<String>,
    #[serde(default)]
    interval_secs: u32,
}

#[cfg(feature = "native-image")]
type SavedOutputs = std::collections::BTreeMap<String, SavedOutput>;

#[cfg(feature = "native-image")]
struct OutputState {
    file: PathBuf,
    entries: SavedOutputs,
}

pub(crate) enum OutputAction {
    Set(PathBuf),
    Next,
    Prev,
    Mode(lianwall_core::config::WallMode),
}

pub(crate) struct OutputPlayback {
    pub enabled: bool,
    #[cfg(feature = "native-image")]
    slots: Mutex<HashMap<String, OutputSlot>>,
    #[cfg(feature = "native-image")]
    saved: Arc<Mutex<Option<OutputState>>>,
}

impl Default for OutputPlayback {
    fn default() -> Self {
        Self {
            enabled: false,
            #[cfg(feature = "native-image")]
            slots: Mutex::default(),
            #[cfg(feature = "native-image")]
            saved: Arc::default(),
        }
    }
}

impl OutputPlayback {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled: enabled && cfg!(feature = "native-image"),
            ..Self::default()
        }
    }

    pub async fn seed_default(&self, state: &crate::state::SharedState, path: Option<PathBuf>) {
        #[cfg(not(feature = "native-image"))]
        let _ = (state, path);
        #[cfg(feature = "native-image")]
        if self.enabled {
            let output = Self::default_output(state).await;
            let config = state.get_config().await;
            let mut slots = self.slots.lock().await;
            for name in std::iter::once(&output).chain(config.multi_output.outputs.keys()) {
                let settings = config.multi_output.outputs.get(name);
                let mode = settings
                    .and_then(|settings| settings.mode)
                    .unwrap_or(config.paths.mode);
                let legacy_interval = match mode {
                    lianwall_core::config::WallMode::Video => config.video_engine.interval,
                    lianwall_core::config::WallMode::Image => config.image_engine.interval,
                };
                let interval = settings
                    .and_then(|settings| settings.interval_secs)
                    .unwrap_or_else(|| u32::try_from(legacy_interval).unwrap_or(u32::MAX));
                slots.entry(name.clone()).or_insert_with(|| {
                    Arc::new(Mutex::new(Playback {
                        last_path: if name == &output { path.clone() } else { None },
                        startup_restore: true,
                        rotation: Rotation {
                            interval,
                            deadline: None,
                        },
                        ..Playback::default()
                    }))
                });
            }
        }
    }

    pub async fn load(&self, file: PathBuf) {
        if !self.enabled {
            return;
        }
        #[cfg(not(feature = "native-image"))]
        let _ = file;
        #[cfg(feature = "native-image")]
        {
            let entries = match tokio::fs::read(&file).await {
                Ok(bytes) => match serde_json::from_slice::<SavedOutputs>(&bytes) {
                    Ok(entries)
                        if entries.len() <= 16
                            && entries.values().all(|entry| entry.path.is_absolute()) =>
                    {
                        entries
                    }
                    _ => {
                        tracing::warn!(?file, "Invalid output state; original file preserved");
                        return;
                    }
                },
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => SavedOutputs::new(),
                Err(error) => {
                    tracing::warn!(?file, %error, "Could not read output state");
                    return;
                }
            };
            let mut slots = self.slots.lock().await;
            for (output, entry) in &entries {
                slots.insert(
                    output.clone(),
                    Arc::new(Mutex::new(Playback {
                        last_path: Some(entry.path.clone()),
                        history: {
                            let mut history = crate::state::PlaybackHistory::new();
                            history.push(entry.path.clone());
                            history
                        },
                        description: entry.description.clone(),
                        startup_restore: true,
                        rotation: Rotation {
                            interval: entry.interval_secs,
                            deadline: None,
                        },
                        ..Playback::default()
                    })),
                );
            }
            *self.saved.lock().await = Some(OutputState { file, entries });
        }
    }

    #[cfg(feature = "native-image")]
    async fn save(&self, output: String, entry: SavedOutput) -> anyhow::Result<()> {
        let mut saved = self.saved.clone().lock_owned().await;
        tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
            if let Some(saved) = saved.as_mut() {
                saved.entries.insert(output, entry);
                let bytes = serde_json::to_vec(&saved.entries)?;
                write_state(&saved.file, &bytes)?;
            }
            Ok(())
        })
        .await??;
        Ok(())
    }
    pub async fn set(
        &self,
        state: &Arc<crate::state::SharedState>,
        events: &crate::event::EventBus,
        output: String,
        action: OutputAction,
    ) -> Response {
        if !self.enabled || !cfg!(feature = "native-image") {
            return Response::error(
                ErrorCode::InvalidRequest,
                "Native multi-output playback is disabled",
            );
        }
        #[cfg(not(feature = "native-image"))]
        let _ = (state, events, output, action);
        #[cfg(feature = "native-image")]
        return match self.present(state, events, &output, action).await {
            Ok(()) => Response::ok(),
            Err(error) => {
                notify(events, &output, OutputChange::Failed);
                Response::error(ErrorCode::EngineError, format!("{output}: {error:#}"))
            }
        };
        #[cfg(not(feature = "native-image"))]
        unreachable!()
    }

    #[cfg(feature = "native-image")]
    async fn present(
        &self,
        state: &Arc<crate::state::SharedState>,
        events: &crate::event::EventBus,
        output: &str,
        action: OutputAction,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            !output.is_empty() && output.len() < 128 && !output.contains([',', '\0']),
            "Specify one valid output name"
        );
        let slot = {
            let mut slots = self.slots.lock().await;
            anyhow::ensure!(!state.is_shutting_down(), "Daemon is shutting down");
            anyhow::ensure!(
                slots.len() < 16 || slots.contains_key(output),
                "Output capacity reached"
            );
            slots.entry(output.to_owned()).or_default().clone()
        };
        let mut playback = slot.lock().await;
        if playback.last_path.is_none()
            && let Some(interval) = state
                .get_config()
                .await
                .multi_output
                .outputs
                .get(output)
                .and_then(|settings| settings.interval_secs)
        {
            playback.rotation.interval = interval;
        }
        anyhow::ensure!(!state.is_shutting_down(), "Daemon is shutting down");
        use lianwall_core::socket::WallpaperTrigger;
        let snapshot = tokio::task::spawn_blocking(crate::outputs::discover).await?;
        let monitor = snapshot
            .available
            .then_some(snapshot.outputs)
            .into_iter()
            .flatten()
            .find(|info| info.native_selectable && info.name.as_deref() == Some(output))
            .ok_or_else(|| anyhow::anyhow!("Wayland output is unavailable: {output}"))?;
        let (path, trigger, forward) = match action {
            OutputAction::Set(path) => (path, WallpaperTrigger::ManualSet, false),
            OutputAction::Mode(mode) => (
                next_path(state, &monitor, None, Some(mode)).await?,
                WallpaperTrigger::ModeSwitch,
                false,
            ),
            OutputAction::Prev => (
                playback
                    .history
                    .peek_backward()
                    .ok_or_else(|| anyhow::anyhow!("No previous wallpaper for {output}"))?,
                WallpaperTrigger::ManualPrev,
                false,
            ),
            OutputAction::Next => {
                if let Some(path) = playback.history.peek_forward() {
                    (path, WallpaperTrigger::ManualNext, true)
                } else {
                    (
                        next_path(state, &monitor, playback.last_path.as_ref(), None).await?,
                        WallpaperTrigger::ManualNext,
                        false,
                    )
                }
            }
        };
        anyhow::ensure!(
            path.is_absolute() && path.is_file(),
            "Wallpaper must be an absolute path to a regular file"
        );
        playback.present(output, path.clone()).await?;
        if forward {
            playback.history.forward();
        } else if trigger == WallpaperTrigger::ManualPrev {
            playback.history.backward();
        } else {
            playback.history.push(path.clone());
        }
        playback.description = monitor.description;
        playback.startup_restore = false;
        if let Err(error) = self
            .save(
                output.to_owned(),
                SavedOutput {
                    path: path.clone(),
                    description: playback.description.clone(),
                    interval_secs: playback.rotation.interval,
                },
            )
            .await
        {
            tracing::warn!(%output, %error, "Could not save output playback");
        }
        notify(events, output, OutputChange::Presented);
        if output == Self::default_output(state).await {
            use lianwall_core::config::WallMode;
            let mode = if lianwall_core::wallpaper::is_video_path(&path) {
                WallMode::Video
            } else {
                WallMode::Image
            };
            events.publish(crate::event::Event::WallpaperChanged {
                path,
                mode,
                trigger,
            });
        }
        Ok(())
    }

    pub async fn step_all(
        &self,
        state: &Arc<crate::state::SharedState>,
        events: &crate::event::EventBus,
        backwards: bool,
    ) -> Response {
        if !self.enabled || !cfg!(feature = "native-image") {
            return Response::error(
                ErrorCode::InvalidRequest,
                "Native multi-output playback is disabled",
            );
        }
        #[cfg(not(feature = "native-image"))]
        let _ = (state, events, backwards);
        #[cfg(feature = "native-image")]
        {
            let outputs = match tokio::task::spawn_blocking(crate::outputs::discover).await {
                Ok(snapshot) if snapshot.available && !snapshot.truncated => snapshot.outputs,
                _ => {
                    return Response::error(
                        ErrorCode::EngineError,
                        "Could not discover all Wayland outputs",
                    );
                }
            };
            let mut jobs = tokio::task::JoinSet::new();
            for output in outputs
                .into_iter()
                .filter(|output| output.native_selectable)
                .filter_map(|output| output.name)
            {
                let state = state.clone();
                let events = events.clone();
                jobs.spawn(async move {
                    let action = if backwards {
                        OutputAction::Prev
                    } else {
                        OutputAction::Next
                    };
                    let reply = state
                        .output_playback
                        .set(&state, &events, output.clone(), action)
                        .await;
                    lianwall_core::socket::OutputResult {
                        output,
                        success: matches!(reply, Response::Ok),
                        error: reply.error_message().map(str::to_owned),
                    }
                });
            }
            let mut results = Vec::new();
            while let Some(result) = jobs.join_next().await {
                match result {
                    Ok(result) => results.push(result),
                    Err(error) => {
                        return Response::error(ErrorCode::InternalError, error.to_string());
                    }
                }
            }
            results.sort_by(|a, b| a.output.cmp(&b.output));
            return Response::OutputBatch(results);
        }
        #[cfg(not(feature = "native-image"))]
        unreachable!()
    }

    pub async fn set_rotation(
        &self,
        events: &crate::event::EventBus,
        output: &str,
        interval_secs: u32,
    ) -> Response {
        #[cfg(not(feature = "native-image"))]
        let _ = (events, interval_secs);
        #[cfg(feature = "native-image")]
        {
            let slot = self.slots.lock().await.get(output).cloned();
            if let Some(slot) = slot {
                let mut playback = slot.lock().await;
                if let Some(path) = playback.last_path.clone() {
                    playback.rotation.interval = interval_secs;
                    playback.rotation.reset(tokio::time::Instant::now());
                    if let Err(error) = self
                        .save(
                            output.to_owned(),
                            SavedOutput {
                                path,
                                description: playback.description.clone(),
                                interval_secs,
                            },
                        )
                        .await
                    {
                        tracing::warn!(%output, %error, "Could not save output rotation");
                    }
                    notify(events, output, OutputChange::RotationChanged);
                    return Response::ok();
                }
            }
        }
        Response::error(ErrorCode::NotFound, format!("No playback for {output}"))
    }

    pub async fn default_output(state: &crate::state::SharedState) -> String {
        let config = state.get_config().await;
        if let Some(output) = config.multi_output.primary.filter(|name| !name.is_empty()) {
            return output;
        }
        match config.paths.mode {
            lianwall_core::config::WallMode::Video => config.video_engine.display,
            lianwall_core::config::WallMode::Image => config.image_engine.outputs,
        }
    }

    pub async fn watch(
        &self,
        state: &Arc<crate::state::SharedState>,
        events: &crate::event::EventBus,
    ) {
        if !self.enabled {
            return;
        }
        #[cfg(not(feature = "native-image"))]
        let _ = (state, events);
        #[cfg(feature = "native-image")]
        {
            let mut ticks = tokio::time::interval(std::time::Duration::from_secs(2));
            ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut shutdown = state.shutdown_receiver();
            let mut changes = tokio::task::JoinSet::new();
            let mut connected = std::collections::BTreeSet::new();
            while !state.is_shutting_down() {
                tokio::select! {
                    _ = shutdown.recv() => break,
                    _ = ticks.tick() => {}
                }
                let slots = self.slots.lock().await.clone();
                let Ok(snapshot) = tokio::task::spawn_blocking(crate::outputs::discover).await
                else {
                    continue;
                };
                if !snapshot.available || snapshot.truncated {
                    continue;
                }
                let current = snapshot
                    .outputs
                    .iter()
                    .filter_map(|output| output.name.clone())
                    .collect::<std::collections::BTreeSet<_>>();
                for name in current.difference(&connected) {
                    notify(events, name, OutputChange::Connected);
                }
                for name in connected.difference(&current) {
                    notify(events, name, OutputChange::Disconnected);
                }
                connected = current;
                let default_output = Self::default_output(state).await;
                while changes.try_join_next().is_some() {}
                for (name, slot) in slots {
                    let monitor = snapshot
                        .outputs
                        .iter()
                        .find(|info| info.native_selectable && info.name.as_deref() == Some(&name))
                        .cloned();
                    let is_default = name == default_output;
                    let events = events.clone();
                    let state = state.clone();
                    changes.spawn(async move {
                        let Ok(mut playback) = slot.try_lock() else { return };
                        let initial = playback.startup_restore && playback.description.is_none();
                        let matches = monitor.as_ref().is_some_and(|info| initial || info.description == playback.description);
                        let path = match playback.last_path.clone() {
                            Some(path) => path,
                            None if initial && matches => {
                                let monitor = monitor.as_ref().expect("matched monitor");
                                match next_path(&state, monitor, None, None).await {
                                    Ok(path) => path,
                                    Err(_) => return,
                                }
                            }
                            None => return,
                        };
                        if !matches {
                            playback.reconnect_attempts = 0;
                            if let Some(engine) = playback.engine.take() {
                                engine.shutdown().await;
                                notify(&events, &name, OutputChange::Detached);
                            }
                        } else if !playback.engine.as_mut().is_some_and(RenderWorker::usable) && playback.reconnect_attempts < 3 {
                            playback.reconnect_attempts += 1;
                            if let Err(error) = playback.present(&name, path.clone()).await {
                                tracing::warn!(output = %name, %error, "Could not restore reconnected output");
                                notify(&events, &name, OutputChange::Failed);
                                if let Some(engine) = playback.engine.take() {
                                    engine.shutdown().await;
                                }
                            } else {
                                if initial {
                                    playback.description = monitor.as_ref().and_then(|info| info.description.clone());
                                    if playback.history.is_at_end() && playback.history.peek_backward().is_none() {
                                        playback.history.push(path.clone());
                                    }
                                    if let Err(error) = state.output_playback.save(name.clone(), SavedOutput {
                                        path: path.clone(),
                                        description: playback.description.clone(),
                                        interval_secs: playback.rotation.interval,
                                    }).await {
                                        tracing::warn!(output = %name, %error, "Could not save initial output playback");
                                    }
                                }
                                notify(&events, &name, OutputChange::Restored);
                                if std::mem::take(&mut playback.startup_restore) && is_default {
                                    events.publish(crate::event::Event::WallpaperChanged {
                                        mode: if lianwall_core::wallpaper::is_video_path(&path) {
                                            lianwall_core::config::WallMode::Video
                                        } else {
                                            lianwall_core::config::WallMode::Image
                                        },
                                        path,
                                        trigger: lianwall_core::socket::WallpaperTrigger::DaemonStart,
                                    });
                                }
                            }
                        } else if playback.engine.as_mut().is_some_and(RenderWorker::usable)
                            && playback.rotation.due(tokio::time::Instant::now())
                        {
                            playback.rotation.reset(tokio::time::Instant::now());
                            let result = async {
                                let next = next_path(&state, monitor.as_ref().expect("matched output"), Some(&path), None).await?;
                                if next == path { return Ok::<_, anyhow::Error>(()); }
                                playback.present(&name, next.clone()).await?;
                                playback.history.push(next.clone());
                                if let Err(error) = state.output_playback.save(name.clone(), SavedOutput {
                                    path: next.clone(),
                                    description: playback.description.clone(),
                    interval_secs: playback.rotation.interval,
                                }).await {
                                    tracing::warn!(output = %name, %error, "Could not save output playback");
                                }
                                notify(&events, &name, OutputChange::Presented);
                                if is_default {
                                    events.publish(crate::event::Event::WallpaperChanged {
                                        mode: if lianwall_core::wallpaper::is_video_path(&next) {
                                            lianwall_core::config::WallMode::Video
                                        } else {
                                            lianwall_core::config::WallMode::Image
                                        },
                                        path: next,
                                        trigger: lianwall_core::socket::WallpaperTrigger::Scheduled,
                                    });
                                }
                                Ok(())
                            }.await;
                            if let Err(error) = result {
                                tracing::warn!(output = %name, %error, "Output rotation failed");
                                notify(&events, &name, OutputChange::Failed);
                            }
                        }
                    });
                }
            }
            changes.shutdown().await;
        }
    }

    pub async fn status(&self, output: &str) -> Response {
        #[cfg(feature = "native-image")]
        {
            let slot = self.slots.lock().await.get(output).cloned();
            if let Some(slot) = slot {
                let mut playback = slot.lock().await;
                if let Some(engine) = playback.engine.as_mut() {
                    return match engine.status().await {
                        Ok(runtime) => {
                            Response::OutputPlayback(lianwall_core::socket::OutputPlaybackStatus {
                                runtime,
                                rotation_interval_secs: playback.rotation.interval,
                                next_switch_secs: playback.rotation.deadline.map(|deadline| {
                                    let remaining = deadline
                                        .saturating_duration_since(tokio::time::Instant::now());
                                    remaining.as_secs() + u64::from(remaining.subsec_nanos() != 0)
                                }),
                                can_go_back: playback.history.peek_backward().is_some(),
                                can_go_forward: !playback.history.is_at_end(),
                            })
                        }
                        Err(error) => Response::error(ErrorCode::EngineError, error.to_string()),
                    };
                }
            }
        }
        Response::error(ErrorCode::NotFound, format!("No playback for {output}"))
    }

    pub async fn shutdown(&self) {
        #[cfg(feature = "native-image")]
        for slot in std::mem::take(&mut *self.slots.lock().await).into_values() {
            if let Some(engine) = slot.lock().await.engine.take() {
                engine.shutdown().await;
            }
        }
    }
}

#[cfg(feature = "native-image")]
fn notify(events: &crate::event::EventBus, output: &str, reason: OutputChange) {
    events.publish(crate::event::Event::OutputChanged {
        output: output.to_owned(),
        reason,
    });
}

#[cfg(feature = "native-image")]
fn write_state(file: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let directory = file.parent().expect("state directory");
    std::fs::create_dir_all(directory)?;
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    temporary.write_all(bytes)?;
    temporary.as_file().sync_all()?;
    temporary.persist(file)?;
    Ok(())
}

#[cfg(feature = "native-image")]
impl Playback {
    async fn present(&mut self, output: &str, path: PathBuf) -> anyhow::Result<()> {
        if !self.engine.as_mut().is_some_and(RenderWorker::usable) {
            if let Some(old) = self.engine.take() {
                old.shutdown().await;
            }
            self.engine = Some(RenderWorker::start(output)?);
        }
        self.engine.as_mut().unwrap().show(path.clone()).await?;
        self.rotation.reset(tokio::time::Instant::now());
        self.last_path = Some(path);
        self.reconnect_attempts = 0;
        Ok(())
    }
}

#[cfg(feature = "native-image")]
async fn next_path(
    state: &Arc<crate::state::SharedState>,
    found: &lianwall_core::socket::OutputInfo,
    current: Option<&PathBuf>,
    requested_mode: Option<lianwall_core::config::WallMode>,
) -> anyhow::Result<PathBuf> {
    use lianwall_core::{config::WallMode, socket::MediaOrientation};
    let orientation = match (found.width, found.height) {
        (Some(mut w), Some(mut h)) => {
            // wl_output mode dimensions are provided before the output transform.
            if matches!(found.transform, 1 | 3 | 5 | 7) {
                std::mem::swap(&mut w, &mut h);
            }
            Some(match w.cmp(&h) {
                std::cmp::Ordering::Less => MediaOrientation::Portrait,
                std::cmp::Ordering::Equal => MediaOrientation::Square,
                std::cmp::Ordering::Greater => MediaOrientation::Landscape,
            })
        }
        _ => None,
    };
    let mode = if let Some(mode) = requested_mode {
        mode
    } else {
        match current {
            Some(path) if lianwall_core::wallpaper::is_video_path(path) => WallMode::Video,
            Some(_) => WallMode::Image,
            None => {
                let config = state.get_config().await;
                found
                    .name
                    .as_ref()
                    .and_then(|name| config.multi_output.outputs.get(name))
                    .and_then(|settings| settings.mode)
                    .unwrap_or(config.paths.mode)
            }
        }
    };
    let space = match mode {
        WallMode::Video => state.get_video_space().await,
        WallMode::Image => state.get_image_space().await,
    };
    let geometry = state.library.geometry().await;
    let mut paths: Vec<_> = space
        .items
        .into_iter()
        .filter(|item| !item.locked)
        .map(|item| item.path)
        .collect();
    paths.sort();
    let matches_output = |path: &PathBuf| {
        orientation.is_some_and(|direction| {
            geometry
                .get(path)
                .is_some_and(|media| media.orientation == direction)
        })
    };
    if paths.iter().any(matches_output) {
        paths.retain(matches_output);
    }
    let index = current.map_or(0, |current| paths.partition_point(|path| path <= current));
    paths
        .get(index)
        .or_else(|| paths.first())
        .cloned()
        .ok_or_else(|| {
            anyhow::anyhow!(
                "No eligible wallpaper for {}",
                found.name.as_deref().unwrap_or("output")
            )
        })
}

#[cfg(all(test, feature = "native-image"))]
mod tests {
    use super::*;

    #[test]
    fn pausing_one_output_leaves_the_other_deadline_intact() {
        use std::time::Duration;
        let now = tokio::time::Instant::now();
        let mut main = Rotation {
            interval: 4,
            ..Rotation::default()
        };
        let mut secondary = Rotation {
            interval: 2,
            ..Rotation::default()
        };
        main.reset(now);
        secondary.reset(now);
        assert!(secondary.due(now + Duration::from_secs(2)));
        assert!(!main.due(now + Duration::from_secs(2)));
        secondary.interval = 0;
        secondary.reset(now);
        assert!(main.due(now + Duration::from_secs(4)));
        assert!(!secondary.due(now + Duration::from_secs(4)));
    }

    #[tokio::test]
    async fn successful_outputs_are_restored_as_independent_slots() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("lianwall/outputs.json");
        let playback = OutputPlayback {
            enabled: true,
            ..OutputPlayback::default()
        };
        playback.load(file.clone()).await;
        for (output, path) in [("DP-1", "/main.mp4"), ("HDMI-A-1", "/portrait.png")] {
            playback
                .save(
                    output.to_owned(),
                    SavedOutput {
                        path: path.into(),
                        description: Some(output.to_owned()),
                        interval_secs: 45,
                    },
                )
                .await
                .unwrap();
        }
        let restored = OutputPlayback {
            enabled: true,
            ..OutputPlayback::default()
        };
        restored.load(file).await;
        let slots = restored.slots.lock().await;
        for (output, path) in [("DP-1", "/main.mp4"), ("HDMI-A-1", "/portrait.png")] {
            let screen = slots[output].lock().await;
            assert_eq!(screen.last_path, Some(path.into()));
            assert_eq!(screen.rotation.interval, 45);
            assert!(screen.rotation.deadline.is_none());
            assert!(screen.startup_restore);
            assert!(screen.engine.is_none());
        }
    }
}
