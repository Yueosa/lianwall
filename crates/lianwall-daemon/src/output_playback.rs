//! Unified Output-First playback manager.
//!
//! Every Wayland output is managed as an independent [`SlotHandle`] with its own
//! playback history, rotation schedule, VRAM degradation state, and (when using
//! the built-in native backend) an isolated [`RenderWorker`] subprocess.
//!
//! Single-output usage is simply the `N = 1` case targeting the resolved primary
//! output. External backends (`mpvpaper` / `awww`) are supported only as a
//! single-output compatibility path routed through the same state machine.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

#[cfg(feature = "native-image")]
use lianwall_core::socket::EngineOperation;
use lianwall_core::{
    algorithm::{SelectionConfig, commit_selection, preview_next_matching},
    config::{Config, ImageBackend, VideoBackend, WallMode},
    socket::{
        ErrorCode, MediaOrientation, NativePhase, NativeRuntime, OutputChange, OutputInfo,
        OutputPlaybackStatus, Response, RotationStatusInfo, VramOverrideAction, WallpaperTrigger,
    },
};
use tokio::sync::{Mutex, Notify, RwLock};

use crate::{
    event::{Event, EventBus},
    state::{PlaybackHistory, SharedState},
};

#[cfg(feature = "native-image")]
use crate::render_worker::{RenderOptions, RenderWorker};

/// Logical slot key used for single-output compatibility when no concrete
/// Wayland output name is configured (e.g., wildcard external `mpvpaper`/`awww`).
pub(crate) const LEGACY_PRIMARY_KEY: &str = "__default__";

const MAX_OUTPUT_SLOTS: usize = 16;

const MULTI_OUTPUT_NATIVE_ONLY_ERR: &str = "Multi-output playback requires the native backend; external mpvpaper/awww only supports single-output mode";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum ActiveEngine {
    #[default]
    None,
    Native,
    External,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct OutputRotation {
    /// Current effective interval in seconds (`0` = paused).
    pub interval_secs: u32,
    /// True when overridden per output via config or `SetOutputRotation`.
    pub custom_override: bool,
    /// Saved interval while temporarily paused via `PauseRotation` (memory-only).
    pub saved_interval_secs: Option<u32>,
    /// Next scheduled switch deadline (`None` when paused).
    pub deadline: Option<Instant>,
}

impl OutputRotation {
    pub fn reset(&mut self, now: Instant) {
        self.deadline = (self.interval_secs != 0)
            .then(|| now + Duration::from_secs(u64::from(self.interval_secs)));
    }

    pub fn due(&self, now: Instant) -> bool {
        self.deadline.is_some_and(|deadline| deadline <= now)
    }

    pub fn remaining_secs(&self) -> Option<u64> {
        self.deadline
            .map(|deadline| deadline.saturating_duration_since(Instant::now()).as_secs())
    }
}

#[derive(Clone)]
pub(crate) struct PrimarySummary {
    pub mode: WallMode,
    pub current: Option<PathBuf>,
    pub active_engine: ActiveEngine,
    pub next_switch_secs: Option<u64>,
    pub runtime: Option<NativeRuntime>,
}

#[derive(Clone)]
struct SlotMeta {
    wayland_output: Option<String>,
    description: Option<String>,
    mode: WallMode,
    current: Option<PathBuf>,
    pending_restore: Option<PathBuf>,
    runtime: NativeRuntime,
    active_engine: ActiveEngine,
    rotation: OutputRotation,
    history: PlaybackHistory,
    vram_degraded_from_video: bool,
    reconnect_attempts: u8,
    startup_restore: bool,
}

impl SlotMeta {
    fn new(
        wayland_output: Option<String>,
        mode: WallMode,
        interval_secs: u32,
        custom_override: bool,
    ) -> Self {
        let mut rotation = OutputRotation {
            interval_secs,
            custom_override,
            saved_interval_secs: None,
            deadline: None,
        };
        rotation.reset(Instant::now());
        Self {
            wayland_output,
            description: None,
            mode,
            current: None,
            pending_restore: None,
            runtime: NativeRuntime::default(),
            active_engine: ActiveEngine::None,
            rotation,
            history: PlaybackHistory::new(),
            vram_degraded_from_video: false,
            reconnect_attempts: 0,
            startup_restore: false,
        }
    }
}

struct SlotHandle {
    /// Serializes rendering and state transitions on this single output.
    op_lock: Mutex<()>,
    /// Lightweight metadata readable without blocking on rendering I/O.
    meta: RwLock<SlotMeta>,
    #[cfg(feature = "native-image")]
    worker: Mutex<Option<RenderWorker>>,
}

impl SlotHandle {
    fn new(meta: SlotMeta) -> Arc<Self> {
        Arc::new(Self {
            op_lock: Mutex::new(()),
            meta: RwLock::new(meta),
            #[cfg(feature = "native-image")]
            worker: Mutex::new(None),
        })
    }

    #[cfg(feature = "native-image")]
    async fn shutdown_worker(&self) {
        if let Some(worker) = self.worker.lock().await.take() {
            worker.shutdown().await;
        }
    }
}

#[derive(Clone, serde::Deserialize, serde::Serialize)]
struct SavedOutput {
    path: PathBuf,
    description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    custom_interval_secs: Option<u32>,
    /// Legacy preview field accepted on load.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    interval_secs: Option<u32>,
}

type SavedOutputs = BTreeMap<String, SavedOutput>;

struct OutputState {
    file: PathBuf,
    entries: SavedOutputs,
}

#[derive(Debug, Clone)]
pub(crate) enum OutputAction {
    Set(PathBuf, WallpaperTrigger),
    Next(WallpaperTrigger),
    Prev(WallpaperTrigger),
    Mode(WallMode, WallpaperTrigger),
}

enum HistoryOp {
    Push,
    Forward,
    Backward,
}

/// Unified multi-output playback manager.
pub(crate) struct OutputManager {
    slots: Mutex<HashMap<String, Arc<SlotHandle>>>,
    runtime_primary: RwLock<String>,
    saved: Arc<Mutex<Option<OutputState>>>,
    schedule_notify: Arc<Notify>,
}

impl OutputManager {
    pub fn new(config: &Config) -> Self {
        let primary_key =
            configured_primary_output(config).unwrap_or_else(|| LEGACY_PRIMARY_KEY.to_owned());
        let mut initial_slots = HashMap::new();
        let primary_meta = Self::initial_meta_for(config, &primary_key);
        initial_slots.insert(primary_key.clone(), SlotHandle::new(primary_meta));

        for name in config.multi_output.outputs.keys() {
            if is_valid_single_output(name) && !initial_slots.contains_key(name) {
                let mut meta = Self::initial_meta_for(config, name);
                meta.startup_restore = true;
                initial_slots.insert(name.clone(), SlotHandle::new(meta));
            }
        }

        Self {
            slots: Mutex::new(initial_slots),
            runtime_primary: RwLock::new(primary_key),
            saved: Arc::default(),
            schedule_notify: Arc::new(Notify::new()),
        }
    }

    fn initial_meta_for(config: &Config, key: &str) -> SlotMeta {
        let settings = config.multi_output.outputs.get(key);
        let mode = settings.and_then(|s| s.mode).unwrap_or(config.paths.mode);
        let (interval_secs, custom_override) = match settings.and_then(|s| s.interval_secs) {
            Some(secs) => (secs, true),
            None => (config_interval_u32(config, mode), false),
        };
        let wayland_output = (key != LEGACY_PRIMARY_KEY).then(|| key.to_owned());
        SlotMeta::new(wayland_output, mode, interval_secs, custom_override)
    }

    pub fn schedule_notifier(&self) -> Arc<Notify> {
        self.schedule_notify.clone()
    }

    pub fn notify_schedule(&self) {
        self.schedule_notify.notify_one();
    }

    /// Return the current primary slot key (a Wayland output name or `LEGACY_PRIMARY_KEY`).
    pub async fn primary_key(&self, config: &Config) -> String {
        if let Some(configured) = configured_primary_output(config) {
            return configured;
        }
        self.runtime_primary.read().await.clone()
    }

    async fn is_primary_key(&self, config: &Config, key: &str) -> bool {
        self.primary_key(config).await == key
    }

    /// Adopt a concrete primary key, migrating the placeholder `LEGACY_PRIMARY_KEY`
    /// slot if it exists and has not been superseded.
    async fn adopt_primary_key(&self, config: &Config, target: &str) {
        let mut primary = self.runtime_primary.write().await;
        if *primary == target {
            return;
        }
        let mut slots = self.slots.lock().await;
        if *primary == LEGACY_PRIMARY_KEY
            && target != LEGACY_PRIMARY_KEY
            && let Some(legacy) = slots.remove(LEGACY_PRIMARY_KEY)
            && !slots.contains_key(target)
        {
            {
                let mut meta = legacy.meta.write().await;
                meta.wayland_output = Some(target.to_owned());
                if let Some(settings) = config.multi_output.outputs.get(target)
                    && let Some(secs) = settings.interval_secs
                {
                    meta.rotation.interval_secs = secs;
                    meta.rotation.custom_override = true;
                    meta.rotation.reset(Instant::now());
                }
            }
            slots.insert(target.to_owned(), legacy);
        }
        *primary = target.to_owned();
    }

    async fn get_or_create_slot(
        &self,
        config: &Config,
        key: &str,
    ) -> anyhow::Result<Arc<SlotHandle>> {
        let mut slots = self.slots.lock().await;
        if let Some(slot) = slots.get(key) {
            return Ok(slot.clone());
        }
        anyhow::ensure!(
            slots.len() < MAX_OUTPUT_SLOTS,
            "Output capacity reached ({MAX_OUTPUT_SLOTS})"
        );
        let slot = SlotHandle::new(Self::initial_meta_for(config, key));
        slots.insert(key.to_owned(), slot.clone());
        Ok(slot)
    }

    async fn has_other_active_outputs(&self, except_key: &str) -> bool {
        let slots: Vec<(String, Arc<SlotHandle>)> = {
            self.slots
                .lock()
                .await
                .iter()
                .filter(|(k, _)| k.as_str() != except_key)
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        };
        for (_, slot) in slots {
            let meta = slot.meta.read().await;
            if meta.active_engine != ActiveEngine::None {
                return true;
            }
        }
        false
    }

    #[cfg(feature = "native-image")]
    async fn has_any_native_slot(&self) -> bool {
        let slots: Vec<Arc<SlotHandle>> = self.slots.lock().await.values().cloned().collect();
        for slot in slots {
            let meta = slot.meta.read().await;
            if meta.active_engine == ActiveEngine::Native
                || (meta.wayland_output.is_some()
                    && (meta.current.is_some()
                        || meta.pending_restore.is_some()
                        || meta.startup_restore))
            {
                return true;
            }
        }
        false
    }

    async fn active_paths_on_other_outputs(&self, except_key: &str) -> HashSet<PathBuf> {
        let slots: Vec<(String, Arc<SlotHandle>)> = {
            self.slots
                .lock()
                .await
                .iter()
                .filter(|(k, _)| k.as_str() != except_key)
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        };
        let mut paths = HashSet::new();
        for (_, slot) in slots {
            let meta = slot.meta.read().await;
            if let Some(path) = meta
                .current
                .clone()
                .or_else(|| meta.pending_restore.clone())
            {
                paths.insert(path);
            }
        }
        paths
    }

    /// Load saved per-output playback state from `$XDG_DATA_HOME/lianwall/outputs.json`.
    pub async fn load(&self, config: &Config, file: PathBuf) {
        let entries = match tokio::fs::read(&file).await {
            Ok(bytes) => match serde_json::from_slice::<SavedOutputs>(&bytes) {
                Ok(entries)
                    if entries.len() <= MAX_OUTPUT_SLOTS
                        && entries.keys().all(|k| is_valid_single_output(k))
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
            let mode = detect_mode(&entry.path);
            let custom_interval = entry.custom_interval_secs.or(entry.interval_secs);
            let (interval_secs, custom_override) = match custom_interval {
                Some(secs) => (secs, true),
                None => (config_interval_u32(config, mode), false),
            };
            let mut meta =
                SlotMeta::new(Some(output.clone()), mode, interval_secs, custom_override);
            meta.pending_restore = Some(entry.path.clone());
            meta.description = entry.description.clone();
            meta.startup_restore = true;
            slots.insert(output.clone(), SlotHandle::new(meta));
        }
        *self.saved.lock().await = Some(OutputState { file, entries });
    }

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

    /// Seed primary and configured output slots before starting background tasks.
    pub async fn seed_startup(&self, state: &SharedState, legacy_restore: Option<PathBuf>) {
        let config = state.get_config().await;
        let primary_key = self.primary_key(&config).await;
        if let Ok(slot) = self.get_or_create_slot(&config, &primary_key).await {
            let mut meta = slot.meta.write().await;
            if meta.pending_restore.is_none() && meta.current.is_none() {
                meta.pending_restore = legacy_restore;
            }
            meta.startup_restore = true;
        }
        for name in config.multi_output.outputs.keys() {
            if is_valid_single_output(name)
                && let Ok(slot) = self.get_or_create_slot(&config, name).await
            {
                slot.meta.write().await.startup_restore = true;
            }
        }
    }

    /// Synchronize legacy read-only projection fields on `SharedState` from the primary slot.
    async fn sync_primary_projection(&self, state: &SharedState, meta: &SlotMeta) {
        *state.engine.mode.write().await = meta.mode;
        *state.engine.current.write().await = meta.current.clone();
        *state.next_switch.write().await = meta.rotation.deadline;
    }

    /// Update the primary slot's deadline directly (used by legacy callers/tests via `SharedState::set_next_switch`).
    pub async fn set_primary_deadline(&self, config: &Config, deadline: Option<Instant>) {
        let key = self.primary_key(config).await;
        if let Ok(slot) = self.get_or_create_slot(config, &key).await {
            slot.meta.write().await.rotation.deadline = deadline;
            self.notify_schedule();
        }
    }

    /// Snapshot primary output state without blocking on rendering I/O.
    pub async fn primary_summary(&self, state: &SharedState) -> PrimarySummary {
        let config = state.get_config().await;
        let key = self.primary_key(&config).await;
        let slot = self.slots.lock().await.get(&key).cloned();
        if let Some(slot) = slot {
            let meta = slot.meta.read().await;
            let runtime = (meta.active_engine == ActiveEngine::Native
                || meta.runtime.phase != NativePhase::Idle)
                .then(|| meta.runtime.clone());
            PrimarySummary {
                mode: meta.mode,
                current: meta.current.clone(),
                active_engine: meta.active_engine,
                next_switch_secs: meta.rotation.remaining_secs(),
                runtime,
            }
        } else {
            PrimarySummary {
                mode: *state.engine.mode.read().await,
                current: state.engine.current.read().await.clone(),
                active_engine: ActiveEngine::None,
                next_switch_secs: state.next_switch_remaining_secs().await,
                runtime: None,
            }
        }
    }

    /// Execute a legacy single-output command by targeting the resolved primary output.
    pub async fn execute_primary(
        &self,
        state: &Arc<SharedState>,
        events: &EventBus,
        action: OutputAction,
    ) -> Response {
        let config = state.get_config().await;
        let key = self.primary_key(&config).await;

        // Best-effort resolve the first native-selectable Wayland output when native is
        // configured without an explicit primary. Do not fail here before slot-level
        // validation (empty space, no history, missing file, empty-space mode switch).
        #[cfg(feature = "native-image")]
        let key = {
            let target_mode_hint = match &action {
                OutputAction::Set(path, _) => detect_mode(path),
                OutputAction::Mode(mode, _) => *mode,
                OutputAction::Next(_) | OutputAction::Prev(_) => {
                    self.primary_summary(state).await.mode
                }
            };
            if key == LEGACY_PRIMARY_KEY
                && is_native_backend(&config, target_mode_hint)
                && let Ok(snapshot) = crate::outputs::discover_async().await
                && snapshot.available
                && let Some(first) = snapshot
                    .outputs
                    .into_iter()
                    .find(|info| info.native_selectable && info.name.is_some())
                    .and_then(|info| info.name)
            {
                self.adopt_primary_key(&config, &first).await;
                first
            } else {
                key
            }
        };

        self.execute_slot(state, events, key, false, action).await
    }

    /// Execute an explicit per-output command (`SetOutputWallpaper`, `NextOutputWallpaper`, etc.).
    pub async fn execute_output(
        &self,
        state: &Arc<SharedState>,
        events: &EventBus,
        output: String,
        action: OutputAction,
    ) -> Response {
        if !is_valid_single_output(&output) {
            return Response::error(ErrorCode::InvalidRequest, "Specify one valid output name");
        }
        self.execute_slot(state, events, output, true, action).await
    }

    async fn execute_slot(
        &self,
        state: &Arc<SharedState>,
        events: &EventBus,
        slot_key: String,
        is_explicit_output: bool,
        action: OutputAction,
    ) -> Response {
        if state.is_shutting_down() {
            return Response::error(ErrorCode::InternalError, "Daemon is shutting down");
        }
        let config = state.get_config().await;
        let slot = match self.get_or_create_slot(&config, &slot_key).await {
            Ok(slot) => slot,
            Err(error) => return Response::error(ErrorCode::InvalidRequest, error.to_string()),
        };

        let _op_guard = slot.op_lock.lock().await;
        if state.is_shutting_down() {
            return Response::error(ErrorCode::InternalError, "Daemon is shutting down");
        }

        // Refresh config under op_lock in case it changed while waiting.
        let config = state.get_config().await;
        let is_primary = self.is_primary_key(&config, &slot_key).await;
        let snapshot_meta = slot.meta.read().await.clone();

        // Discover Wayland monitor metadata up front when we need orientation or native validation.
        #[cfg(feature = "native-image")]
        let mut discovered_monitor: Option<OutputInfo> = None;
        #[cfg(not(feature = "native-image"))]
        let discovered_monitor: Option<OutputInfo> = None;

        let needs_orientation = matches!(action, OutputAction::Next(_) | OutputAction::Mode(_, _));
        #[cfg(feature = "native-image")]
        if needs_orientation
            && slot_key != LEGACY_PRIMARY_KEY
            && (is_native_backend(&config, WallMode::Video)
                || is_native_backend(&config, WallMode::Image))
            && let Ok(snap) = crate::outputs::discover_async().await
            && snap.available
        {
            discovered_monitor = snap
                .outputs
                .into_iter()
                .find(|info| info.native_selectable && info.name.as_deref() == Some(&slot_key));
        }
        #[cfg(not(feature = "native-image"))]
        let _ = needs_orientation;

        // 1. Resolve target mode, wallpaper path, trigger, and history operation (read-only preview!).
        let (target_mode, path, trigger, history_op, from_space) = match action {
            OutputAction::Set(path, trigger) => {
                if !path.is_absolute() || !path.is_file() {
                    return Response::error(
                        ErrorCode::NotFound,
                        format!(
                            "Wallpaper must be an absolute path to a regular file: {}",
                            path.display()
                        ),
                    );
                }
                let mode = detect_mode(&path);
                (mode, path, trigger, HistoryOp::Push, false)
            }
            OutputAction::Prev(trigger) => {
                let Some(path) = snapshot_meta.history.peek_backward() else {
                    return Response::error(
                        ErrorCode::NoHistory,
                        format!("No previous wallpaper in history for {slot_key}"),
                    );
                };
                let mode = detect_mode(&path);
                (mode, path, trigger, HistoryOp::Backward, false)
            }
            OutputAction::Next(trigger) => {
                if let Some(path) = snapshot_meta.history.peek_forward() {
                    let mode = detect_mode(&path);
                    (mode, path, trigger, HistoryOp::Forward, false)
                } else {
                    let mode = snapshot_meta.mode;
                    let others = self.active_paths_on_other_outputs(&slot_key).await;
                    let selected = select_next_for_output(
                        state,
                        discovered_monitor.as_ref(),
                        mode,
                        snapshot_meta.current.as_deref(),
                        &others,
                    )
                    .await;
                    let Some(path) = selected else {
                        let label = match mode {
                            WallMode::Video => "No available video wallpapers",
                            WallMode::Image => "No available image wallpapers",
                        };
                        return Response::error(ErrorCode::EmptySpace, label);
                    };
                    (mode, path, trigger, HistoryOp::Push, true)
                }
            }
            OutputAction::Mode(new_mode, trigger) => {
                if !is_explicit_output && snapshot_meta.mode == new_mode {
                    return Response::ok();
                }
                if is_explicit_output
                    && snapshot_meta.mode == new_mode
                    && snapshot_meta.current.is_some()
                {
                    return Response::ok();
                }
                let others = self.active_paths_on_other_outputs(&slot_key).await;
                let has_others = !others.is_empty();
                let selected = select_for_mode_switch(
                    state,
                    discovered_monitor.as_ref(),
                    new_mode,
                    snapshot_meta.current.as_deref(),
                    &others,
                    !is_explicit_output && !has_others,
                )
                .await;
                match selected {
                    Some(path) => (new_mode, path, trigger, HistoryOp::Push, true),
                    None if !is_explicit_output => {
                        // Legacy single-output SetMode on an empty space still switches mode.
                        let old_mode = snapshot_meta.mode;
                        let mut meta = slot.meta.write().await;
                        meta.mode = new_mode;
                        if !meta.rotation.custom_override {
                            meta.rotation.interval_secs = config_interval_u32(&config, new_mode);
                            meta.rotation.saved_interval_secs = match new_mode {
                                WallMode::Video => {
                                    state.saved_video_interval.read().await.map(|v| v as u32)
                                }
                                WallMode::Image => {
                                    state.saved_image_interval.read().await.map(|v| v as u32)
                                }
                            };
                            meta.rotation.reset(Instant::now());
                        }
                        if is_primary {
                            self.sync_primary_projection(state, &meta).await;
                        }
                        let wayland_output = meta.wayland_output.clone();
                        drop(meta);
                        self.notify_schedule();
                        if old_mode != new_mode {
                            events.publish(Event::ModeChanged {
                                from: old_mode,
                                to: new_mode,
                                output: wayland_output,
                                is_primary,
                            });
                            if is_primary {
                                events.publish(Event::SchedulerTick);
                            }
                        }
                        return Response::ok();
                    }
                    None => {
                        let label = match new_mode {
                            WallMode::Video => "No available video wallpapers",
                            WallMode::Image => "No available image wallpapers",
                        };
                        return Response::error(ErrorCode::EmptySpace, label);
                    }
                }
            }
        };

        // 2. Enforce backend policy (A2: multi-output requires native; external is single-output compat).
        let use_native = is_native_backend(&config, target_mode);
        if !use_native && (is_explicit_output || self.has_other_active_outputs(&slot_key).await) {
            return Response::error(ErrorCode::InvalidRequest, MULTI_OUTPUT_NATIVE_ONLY_ERR);
        }

        // 3. Render / apply transactionally (NO state commit until backend confirms!).
        let presented_runtime: Option<NativeRuntime>;
        let new_description: Option<String>;

        if use_native {
            #[cfg(not(feature = "native-image"))]
            {
                let _ = (discovered_monitor, &path);
                return Response::error(
                    ErrorCode::EngineError,
                    "Native backend is not compiled in; build with --features native-image or select external mpvpaper/awww",
                );
            }
            #[cfg(feature = "native-image")]
            {
                if slot_key == LEGACY_PRIMARY_KEY {
                    return Response::error(
                        ErrorCode::EngineError,
                        "Native backend requires an explicit Wayland output name",
                    );
                }
                let monitor = match discovered_monitor {
                    Some(info) => info,
                    None => match crate::outputs::discover_async().await {
                        Ok(snap) if snap.available => {
                            match snap.outputs.into_iter().find(|info| {
                                info.native_selectable && info.name.as_deref() == Some(&slot_key)
                            }) {
                                Some(info) => info,
                                None => {
                                    notify(events, &slot_key, OutputChange::Failed);
                                    return Response::error(
                                        ErrorCode::EngineError,
                                        format!("Wayland output is unavailable: {slot_key}"),
                                    );
                                }
                            }
                        }
                        Ok(snap) => {
                            notify(events, &slot_key, OutputChange::Failed);
                            return Response::error(
                                ErrorCode::EngineError,
                                snap.error.unwrap_or_else(|| {
                                    format!("Wayland output is unavailable: {slot_key}")
                                }),
                            );
                        }
                        Err(error) => {
                            notify(events, &slot_key, OutputChange::Failed);
                            return Response::error(ErrorCode::EngineError, error);
                        }
                    },
                };
                let options = RenderOptions::from_config(&config, &slot_key, target_mode);
                {
                    let mut meta = slot.meta.write().await;
                    meta.runtime.phase = NativePhase::Preparing;
                    meta.runtime.pending = Some(EngineOperation {
                        output: slot_key.clone(),
                        path: path.clone(),
                        media: target_mode,
                        requested_decode: (target_mode == WallMode::Video)
                            .then_some(config.video_engine.decode),
                    });
                    meta.runtime.last_error = None;
                    meta.runtime.revision = meta.runtime.revision.saturating_add(1);
                    if is_primary {
                        let _ = state.engine.native_updates.send(meta.runtime.clone());
                    }
                }

                let render_result = async {
                    let mut worker_guard = slot.worker.lock().await;
                    if !worker_guard.as_mut().is_some_and(RenderWorker::usable) {
                        if let Some(old) = worker_guard.take() {
                            old.shutdown().await;
                        }
                        *worker_guard = Some(RenderWorker::start(&slot_key)?);
                    }
                    worker_guard
                        .as_mut()
                        .unwrap()
                        .show(path.clone(), options)
                        .await
                }
                .await;

                match render_result {
                    Ok(runtime) => {
                        crate::backend::stop_external(state).await;
                        presented_runtime = Some(runtime);
                        new_description = monitor.description;
                    }
                    Err(error) => {
                        let message =
                            format!("{slot_key}: failed to apply {}: {error:#}", path.display());
                        let mut meta = slot.meta.write().await;
                        meta.runtime.pending = None;
                        meta.runtime.last_error = Some(message.clone());
                        meta.runtime.phase = if meta.active_engine == ActiveEngine::Native {
                            NativePhase::Running
                        } else {
                            NativePhase::Idle
                        };
                        meta.runtime.revision = meta.runtime.revision.saturating_add(1);
                        if is_primary {
                            let _ = state.engine.native_updates.send(meta.runtime.clone());
                        }
                        drop(meta);
                        notify(events, &slot_key, OutputChange::Failed);
                        return Response::error(ErrorCode::EngineError, message);
                    }
                }
            }
        } else {
            if let Err(error) = crate::backend::apply_external(state, &path, target_mode).await {
                return Response::error(
                    ErrorCode::EngineError,
                    format!("Failed to apply wallpaper {:?}: {}", path, error),
                );
            }
            #[cfg(feature = "native-image")]
            slot.shutdown_worker().await;
            presented_runtime = None;
            new_description = None;
        }

        // 4. Commit all state mutations now that presentation succeeded.
        if from_space {
            commit_selected(state, target_mode, &path).await;
        } else if is_primary {
            sync_space_current_index(state, target_mode, &path).await;
        }

        let old_mode = snapshot_meta.mode;
        let wayland_output: Option<String>;
        let save_entry: Option<(String, SavedOutput)>;

        {
            let mut meta = slot.meta.write().await;
            match history_op {
                HistoryOp::Forward => {
                    meta.history.forward();
                }
                HistoryOp::Backward => {
                    meta.history.backward();
                }
                HistoryOp::Push => {
                    meta.history.push(path.clone());
                }
            }
            meta.mode = target_mode;
            meta.current = Some(path.clone());
            meta.pending_restore = None;
            meta.startup_restore = false;
            meta.reconnect_attempts = 0;

            if trigger == WallpaperTrigger::VramDowngrade {
                meta.vram_degraded_from_video = true;
            } else if matches!(
                trigger,
                WallpaperTrigger::VramUpgrade
                    | WallpaperTrigger::ManualSet
                    | WallpaperTrigger::ManualNext
                    | WallpaperTrigger::ManualPrev
                    | WallpaperTrigger::ModeSwitch
            ) {
                meta.vram_degraded_from_video = false;
            }

            if let Some(runtime) = presented_runtime {
                meta.active_engine = ActiveEngine::Native;
                meta.runtime = runtime;
                if new_description.is_some() {
                    meta.description = new_description;
                }
            } else {
                meta.active_engine = ActiveEngine::External;
                meta.runtime = NativeRuntime::default();
            }

            if old_mode != target_mode && !meta.rotation.custom_override {
                meta.rotation.interval_secs = config_interval_u32(&config, target_mode);
                meta.rotation.saved_interval_secs = if is_primary {
                    match target_mode {
                        WallMode::Video => {
                            state.saved_video_interval.read().await.map(|v| v as u32)
                        }
                        WallMode::Image => {
                            state.saved_image_interval.read().await.map(|v| v as u32)
                        }
                    }
                } else {
                    None
                };
            }
            meta.rotation.reset(Instant::now());

            if is_primary {
                self.sync_primary_projection(state, &meta).await;
                if meta.active_engine == ActiveEngine::Native {
                    let _ = state.engine.native_updates.send(meta.runtime.clone());
                }
            }
            wayland_output = meta.wayland_output.clone();
            save_entry = wayland_output.as_ref().map(|name| {
                (
                    name.clone(),
                    SavedOutput {
                        path: path.clone(),
                        description: meta.description.clone(),
                        custom_interval_secs: meta
                            .rotation
                            .custom_override
                            .then_some(meta.rotation.interval_secs),
                        interval_secs: None,
                    },
                )
            });
        }

        state
            .library
            .activate_for_output(&slot_key, &path, is_primary)
            .await;

        if let Some((output_name, entry)) = save_entry
            && let Err(error) = self.save(output_name.clone(), entry).await
        {
            tracing::warn!(output = %output_name, %error, "Could not save output playback");
        }

        self.notify_schedule();

        if let Some(ref output_name) = wayland_output {
            notify(events, output_name, OutputChange::Presented);
        }
        if old_mode != target_mode {
            events.publish(Event::ModeChanged {
                from: old_mode,
                to: target_mode,
                output: wayland_output.clone(),
                is_primary,
            });
        }
        events.publish(Event::WallpaperChanged {
            path,
            mode: target_mode,
            trigger,
            output: wayland_output,
            is_primary,
        });
        if is_primary {
            events.publish(Event::SchedulerTick);
        }

        Response::ok()
    }

    /// Step all discovered native-selectable Wayland outputs in parallel.
    pub async fn step_all(
        &self,
        state: &Arc<SharedState>,
        events: &EventBus,
        backwards: bool,
    ) -> Response {
        #[cfg(not(feature = "native-image"))]
        {
            let _ = (state, events, backwards);
            Response::error(
                ErrorCode::InvalidRequest,
                "Native multi-output playback is not compiled in",
            )
        }
        #[cfg(feature = "native-image")]
        {
            let config = state.get_config().await;
            if !is_any_native_configured(&config) {
                return Response::error(ErrorCode::InvalidRequest, MULTI_OUTPUT_NATIVE_ONLY_ERR);
            }
            let outputs = match crate::outputs::discover_async().await {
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
                        OutputAction::Prev(WallpaperTrigger::ManualPrev)
                    } else {
                        OutputAction::Next(WallpaperTrigger::ManualNext)
                    };
                    let reply = state
                        .outputs
                        .execute_output(&state, &events, output.clone(), action)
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
            Response::OutputBatch(results)
        }
    }

    /// Set a per-output rotation interval in seconds (`0` pauses that output).
    pub async fn set_output_rotation(
        &self,
        state: &SharedState,
        events: &EventBus,
        output: &str,
        interval_secs: u32,
    ) -> Response {
        let slot = self.slots.lock().await.get(output).cloned();
        let Some(slot) = slot else {
            return Response::error(ErrorCode::NotFound, format!("No playback for {output}"));
        };
        let _op_guard = slot.op_lock.lock().await;
        let config = state.get_config().await;
        let is_primary = self.is_primary_key(&config, output).await;

        let save_entry = {
            let mut meta = slot.meta.write().await;
            let Some(path) = meta.current.clone() else {
                return Response::error(ErrorCode::NotFound, format!("No playback for {output}"));
            };
            meta.rotation.interval_secs = interval_secs;
            meta.rotation.custom_override = true;
            meta.rotation.saved_interval_secs = None;
            meta.rotation.reset(Instant::now());
            if is_primary {
                self.sync_primary_projection(state, &meta).await;
            }
            SavedOutput {
                path,
                description: meta.description.clone(),
                custom_interval_secs: Some(interval_secs),
                interval_secs: None,
            }
        };

        if let Err(error) = self.save(output.to_owned(), save_entry).await {
            tracing::warn!(%output, %error, "Could not save output rotation");
        }
        self.notify_schedule();
        notify(events, output, OutputChange::RotationChanged);
        if is_primary {
            events.publish(Event::SchedulerTick);
        }
        Response::ok()
    }

    /// Temporarily pause automatic rotation on the primary output (memory-only).
    pub async fn pause_primary_rotation(&self, state: &SharedState, events: &EventBus) -> Response {
        let config = state.get_config().await;
        let key = self.primary_key(&config).await;
        let slot = match self.get_or_create_slot(&config, &key).await {
            Ok(slot) => slot,
            Err(error) => return Response::error(ErrorCode::InternalError, error.to_string()),
        };
        let _op_guard = slot.op_lock.lock().await;

        let (mode, saved_interval, wayland_output) = {
            let mut meta = slot.meta.write().await;
            if meta.rotation.interval_secs == 0 {
                return Response::error(ErrorCode::InvalidRequest, "Rotation is already paused");
            }
            let saved = meta.rotation.interval_secs;
            meta.rotation.saved_interval_secs = Some(saved);
            meta.rotation.interval_secs = 0;
            meta.rotation.deadline = None;
            self.sync_primary_projection(state, &meta).await;
            (meta.mode, saved, meta.wayland_output.clone())
        };

        let (config_key, saved_lock) = match mode {
            WallMode::Video => ("video_engine.interval", &state.saved_video_interval),
            WallMode::Image => ("image_engine.interval", &state.saved_image_interval),
        };
        {
            let mut cfg = state.config.write().await;
            let cfg_interval = match mode {
                WallMode::Video => cfg.video_engine.interval,
                WallMode::Image => cfg.image_engine.interval,
            };
            // Preserve the true on-disk interval so unrelated SetConfig writes never persist 0.
            *saved_lock.write().await = Some(if cfg_interval > 0 {
                cfg_interval
            } else {
                u64::from(saved_interval)
            });
            match mode {
                WallMode::Video => cfg.video_engine.interval = 0,
                WallMode::Image => cfg.image_engine.interval = 0,
            }
        }

        self.notify_schedule();
        if let Some(ref output_name) = wayland_output {
            notify(events, output_name, OutputChange::RotationChanged);
        }
        events.publish(Event::ConfigChanged {
            key: config_key.to_owned(),
            old_value: serde_json::Value::from(saved_interval),
            new_value: serde_json::Value::from(0),
        });
        events.publish(Event::SchedulerTick);
        tracing::info!(
            output = %key,
            ?mode,
            saved_interval,
            "Rotation paused on primary output"
        );
        Response::ok()
    }

    /// Resume a temporarily paused primary output rotation.
    pub async fn resume_primary_rotation(
        &self,
        state: &SharedState,
        events: &EventBus,
    ) -> Response {
        let config = state.get_config().await;
        let key = self.primary_key(&config).await;
        let slot = match self.get_or_create_slot(&config, &key).await {
            Ok(slot) => slot,
            Err(error) => return Response::error(ErrorCode::InternalError, error.to_string()),
        };
        let _op_guard = slot.op_lock.lock().await;

        let (mode, saved, wayland_output) = {
            let mut meta = slot.meta.write().await;
            let saved = meta.rotation.saved_interval_secs.take();
            let Some(saved) = saved else {
                let message = if meta.rotation.interval_secs == 0 {
                    "Rotation is paused by configuration; set a positive interval to resume"
                } else {
                    "Rotation is not paused"
                };
                return Response::error(ErrorCode::InvalidRequest, message);
            };
            meta.rotation.interval_secs = saved;
            meta.rotation.reset(Instant::now());
            self.sync_primary_projection(state, &meta).await;
            (meta.mode, saved, meta.wayland_output.clone())
        };

        let (config_key, saved_lock) = match mode {
            WallMode::Video => ("video_engine.interval", &state.saved_video_interval),
            WallMode::Image => ("image_engine.interval", &state.saved_image_interval),
        };
        let restored_cfg_interval = saved_lock
            .write()
            .await
            .take()
            .unwrap_or_else(|| u64::from(saved));
        {
            let mut cfg = state.config.write().await;
            match mode {
                WallMode::Video => cfg.video_engine.interval = restored_cfg_interval,
                WallMode::Image => cfg.image_engine.interval = restored_cfg_interval,
            }
        }

        self.notify_schedule();
        if let Some(ref output_name) = wayland_output {
            notify(events, output_name, OutputChange::RotationChanged);
        }
        events.publish(Event::ConfigChanged {
            key: config_key.to_owned(),
            old_value: serde_json::Value::from(0),
            new_value: serde_json::Value::from(saved),
        });
        events.publish(Event::SchedulerTick);
        tracing::info!(output = %key, ?mode, interval = saved, "Rotation resumed on primary output");
        Response::ok()
    }

    /// Return rotation pause status for the primary output.
    pub async fn rotation_status(&self, state: &SharedState) -> RotationStatusInfo {
        let config = state.get_config().await;
        let key = self.primary_key(&config).await;
        let slot = self.slots.lock().await.get(&key).cloned();
        if let Some(slot) = slot {
            let meta = slot.meta.read().await;
            RotationStatusInfo {
                paused: meta.rotation.interval_secs == 0,
                mode: meta.mode,
                saved_interval: meta.rotation.saved_interval_secs.map(u64::from),
            }
        } else {
            let mode = *state.engine.mode.read().await;
            let interval = config_interval_u32(&config, mode);
            RotationStatusInfo {
                paused: interval == 0,
                mode,
                saved_interval: None,
            }
        }
    }

    /// Synchronize output schedules after a single `SetConfig` update.
    pub async fn on_config_changed(&self, state: &SharedState, key: &str, changed: bool) {
        let config = state.get_config().await;

        if matches!(
            key,
            "multi_output.primary" | "video_engine.display" | "image_engine.outputs"
        ) && let Some(configured) = configured_primary_output(&config)
        {
            self.adopt_primary_key(&config, &configured).await;
        }

        let target_mode = match key {
            "video_engine.interval" => Some(WallMode::Video),
            "image_engine.interval" => Some(WallMode::Image),
            _ => None,
        };
        if let Some(mode) = target_mode {
            let new_interval = config_interval_u32(&config, mode);
            let primary_key = self.primary_key(&config).await;
            let slots: Vec<(String, Arc<SlotHandle>)> = self
                .slots
                .lock()
                .await
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            for (name, slot) in slots {
                let mut meta = slot.meta.write().await;
                if meta.mode == mode && !meta.rotation.custom_override {
                    meta.rotation.saved_interval_secs = None;
                    if changed || meta.rotation.interval_secs != new_interval {
                        meta.rotation.interval_secs = new_interval;
                        meta.rotation.reset(Instant::now());
                        if name == primary_key {
                            self.sync_primary_projection(state, &meta).await;
                        }
                    }
                }
            }
            if changed {
                self.notify_schedule();
            }
        }
    }

    /// Synchronize output schedules after `ReloadConfig`.
    pub async fn on_config_reloaded(&self, state: &SharedState) {
        let config = state.get_config().await;
        if let Some(configured) = configured_primary_output(&config) {
            self.adopt_primary_key(&config, &configured).await;
        }
        let primary_key = self.primary_key(&config).await;
        let slots: Vec<(String, Arc<SlotHandle>)> = self
            .slots
            .lock()
            .await
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        for (name, slot) in slots {
            let mut meta = slot.meta.write().await;
            meta.rotation.saved_interval_secs = None;
            if let Some(secs) = config
                .multi_output
                .outputs
                .get(&name)
                .and_then(|s| s.interval_secs)
            {
                meta.rotation.interval_secs = secs;
                meta.rotation.custom_override = true;
                meta.rotation.reset(Instant::now());
            } else if !meta.rotation.custom_override {
                meta.rotation.interval_secs = config_interval_u32(&config, meta.mode);
                meta.rotation.reset(Instant::now());
            }
            if name == primary_key {
                self.sync_primary_projection(state, &meta).await;
            }
        }
        self.notify_schedule();
    }

    /// Return the earliest rotation deadline across all active/scheduled slots.
    pub async fn next_rotation_deadline(&self) -> Option<Instant> {
        let slots: Vec<Arc<SlotHandle>> = self.slots.lock().await.values().cloned().collect();
        let mut earliest: Option<Instant> = None;
        for slot in slots {
            let meta = slot.meta.read().await;
            if let Some(deadline) = meta.rotation.deadline {
                earliest = Some(match earliest {
                    Some(current) => current.min(deadline),
                    None => deadline,
                });
            }
        }
        earliest
    }

    /// Trigger scheduled rotation for every slot whose deadline has arrived.
    pub async fn run_due_rotations(&self, state: &Arc<SharedState>, events: &EventBus) {
        let now = Instant::now();
        let config = state.get_config().await;
        let skip_video = should_skip_video_for_vram(state, &config).await;
        let primary_key = self.primary_key(&config).await;
        let slots: Vec<(String, Arc<SlotHandle>)> = self
            .slots
            .lock()
            .await
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();

        let mut jobs = tokio::task::JoinSet::new();
        for (name, slot) in slots {
            let (is_due, mode, active_engine, has_current, is_concrete) = {
                let meta = slot.meta.read().await;
                (
                    meta.rotation.due(now),
                    meta.mode,
                    meta.active_engine,
                    meta.current.is_some(),
                    meta.wayland_output.is_some(),
                )
            };
            if !is_due {
                continue;
            }
            // Do not rotate offline/uninitialized secondary slots or when VRAM blocks video.
            let space_empty = match mode {
                WallMode::Video => state.video_space.read().await.items.is_empty(),
                WallMode::Image => state.image_space.read().await.items.is_empty(),
            };
            let is_primary = name == primary_key;
            let offline_secondary = !is_primary && active_engine == ActiveEngine::None;
            if offline_secondary
                || space_empty
                || (mode == WallMode::Video && skip_video)
                || (!is_primary && !has_current)
            {
                let mut meta = slot.meta.write().await;
                meta.rotation.reset(now);
                if is_primary {
                    self.sync_primary_projection(state, &meta).await;
                    events.publish(Event::SchedulerTick);
                }
                continue;
            }

            // Reset deadline eagerly before spawning to avoid re-triggering while rendering.
            {
                let mut meta = slot.meta.write().await;
                meta.rotation.reset(now);
            }

            let state = state.clone();
            let events = events.clone();
            jobs.spawn(async move {
                let response = state
                    .outputs
                    .execute_slot(
                        &state,
                        &events,
                        name.clone(),
                        !is_primary && is_concrete,
                        OutputAction::Next(WallpaperTrigger::Scheduled),
                    )
                    .await;
                if let Some(error) = response.error_message() {
                    tracing::warn!(output = %name, %error, "Scheduled output rotation failed");
                }
            });
        }
        while jobs.join_next().await.is_some() {}
    }

    /// Downgrade all active Video outputs to Image mode under VRAM pressure.
    pub async fn apply_vram_downgrade(
        &self,
        state: &Arc<SharedState>,
        events: &EventBus,
    ) -> Result<usize, String> {
        let targets = self.slots_matching_mode(WallMode::Video, true).await;
        if targets.is_empty() {
            return Ok(0);
        }
        self.apply_mode_to_slots(
            state,
            events,
            targets,
            WallMode::Image,
            WallpaperTrigger::VramDowngrade,
        )
        .await
    }

    /// Restore outputs previously downgraded by VRAM pressure back to Video mode.
    pub async fn apply_vram_upgrade(
        &self,
        state: &Arc<SharedState>,
        events: &EventBus,
    ) -> Result<usize, String> {
        let targets = self.slots_vram_degraded().await;
        if targets.is_empty() {
            return Ok(0);
        }
        self.apply_mode_to_slots(
            state,
            events,
            targets,
            WallMode::Video,
            WallpaperTrigger::VramUpgrade,
        )
        .await
    }

    async fn slots_vram_degraded(&self) -> Vec<(String, bool)> {
        let slots: Vec<(String, Arc<SlotHandle>)> = self
            .slots
            .lock()
            .await
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let mut targets = Vec::new();
        for (name, slot) in slots {
            let meta = slot.meta.read().await;
            if meta.vram_degraded_from_video && meta.mode == WallMode::Image {
                targets.push((name, meta.wayland_output.is_some()));
            }
        }
        targets
    }

    /// Manual VRAM override across active outputs (or primary if none active).
    pub async fn apply_vram_override(
        &self,
        state: &Arc<SharedState>,
        events: &EventBus,
        action: VramOverrideAction,
    ) -> Response {
        match action {
            VramOverrideAction::Reset => {
                *state.vram_override.write().await = None;
                Response::ok()
            }
            VramOverrideAction::Downgrade => {
                let mut targets = self.slots_matching_mode(WallMode::Video, true).await;
                if targets.is_empty() {
                    let config = state.get_config().await;
                    let primary = self.primary_key(&config).await;
                    targets.push((primary.clone(), primary != LEGACY_PRIMARY_KEY));
                }
                match self
                    .apply_mode_to_slots(
                        state,
                        events,
                        targets,
                        WallMode::Image,
                        WallpaperTrigger::VramDowngrade,
                    )
                    .await
                {
                    Ok(_) => {
                        *state.vram_override.write().await = Some(true);
                        Response::ok()
                    }
                    Err(error) => Response::error(ErrorCode::EngineError, error),
                }
            }
            VramOverrideAction::Upgrade => {
                // Prefer outputs that were previously downgraded from Video so static-Image
                // secondary monitors are not unexpectedly converted to Video.
                let mut targets = self.slots_vram_degraded().await;
                if targets.is_empty() {
                    targets = self.slots_matching_mode(WallMode::Image, true).await;
                }
                if targets.is_empty() {
                    let config = state.get_config().await;
                    let primary = self.primary_key(&config).await;
                    targets.push((primary.clone(), primary != LEGACY_PRIMARY_KEY));
                }
                match self
                    .apply_mode_to_slots(
                        state,
                        events,
                        targets,
                        WallMode::Video,
                        WallpaperTrigger::VramUpgrade,
                    )
                    .await
                {
                    Ok(_) => {
                        *state.vram_override.write().await = Some(false);
                        Response::ok()
                    }
                    Err(error) => Response::error(ErrorCode::EngineError, error),
                }
            }
        }
    }

    async fn slots_matching_mode(&self, mode: WallMode, active_only: bool) -> Vec<(String, bool)> {
        let slots: Vec<(String, Arc<SlotHandle>)> = self
            .slots
            .lock()
            .await
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let mut result = Vec::new();
        for (name, slot) in slots {
            let meta = slot.meta.read().await;
            if meta.mode == mode && (!active_only || meta.active_engine != ActiveEngine::None) {
                result.push((name, meta.wayland_output.is_some()));
            }
        }
        result
    }

    async fn apply_mode_to_slots(
        &self,
        state: &Arc<SharedState>,
        events: &EventBus,
        targets: Vec<(String, bool)>,
        mode: WallMode,
        trigger: WallpaperTrigger,
    ) -> Result<usize, String> {
        let config = state.get_config().await;
        let primary_key = self.primary_key(&config).await;
        let mut jobs = tokio::task::JoinSet::new();
        for (name, is_concrete) in targets {
            let state = state.clone();
            let events = events.clone();
            let is_explicit = name != primary_key && is_concrete;
            jobs.spawn(async move {
                state
                    .outputs
                    .execute_slot(
                        &state,
                        &events,
                        name,
                        is_explicit,
                        OutputAction::Mode(mode, trigger),
                    )
                    .await
            });
        }
        let mut succeeded = 0usize;
        let mut first_error = None;
        while let Some(result) = jobs.join_next().await {
            match result {
                Ok(Response::Ok) => succeeded += 1,
                Ok(reply) => {
                    if first_error.is_none() {
                        first_error = reply.error_message().map(str::to_owned);
                    }
                }
                Err(error) => {
                    if first_error.is_none() {
                        first_error = Some(error.to_string());
                    }
                }
            }
        }
        if succeeded > 0 || first_error.is_none() {
            Ok(succeeded)
        } else {
            Err(first_error.unwrap_or_else(|| "VRAM mode switch failed".into()))
        }
    }

    /// Query playback status for one output.
    pub async fn status(&self, output: &str) -> Response {
        let slot = self.slots.lock().await.get(output).cloned();
        let Some(slot) = slot else {
            return Response::error(ErrorCode::NotFound, format!("No playback for {output}"));
        };

        // Refresh live worker stats only when the output is idle so queries never stall behind fades.
        #[cfg(feature = "native-image")]
        if let Ok(_guard) = slot.op_lock.try_lock() {
            let mut worker_guard = slot.worker.lock().await;
            if let Some(worker) = worker_guard.as_mut() {
                match worker.status().await {
                    Ok(runtime) => {
                        slot.meta.write().await.runtime = runtime;
                    }
                    Err(error) => {
                        return Response::error(ErrorCode::EngineError, error.to_string());
                    }
                }
            }
        }

        let meta = slot.meta.read().await;
        if meta.active_engine == ActiveEngine::None && meta.runtime.phase == NativePhase::Idle {
            return Response::error(ErrorCode::NotFound, format!("No playback for {output}"));
        }
        Response::OutputPlayback(OutputPlaybackStatus {
            runtime: meta.runtime.clone(),
            rotation_interval_secs: meta.rotation.interval_secs,
            paused: meta.rotation.interval_secs == 0,
            saved_interval_secs: meta.rotation.saved_interval_secs,
            next_switch_secs: meta.rotation.remaining_secs(),
            can_go_back: meta.history.peek_backward().is_some(),
            can_go_forward: !meta.history.is_at_end(),
            vram_degraded: meta.vram_degraded_from_video,
        })
    }

    /// Perform initial startup presentation for seeded outputs.
    pub async fn run_startup(&self, state: &Arc<SharedState>, events: &EventBus) {
        if state.is_shutting_down() {
            return;
        }
        let config = state.get_config().await;
        let startup_mode = config.paths.mode;

        if !is_native_backend(&config, startup_mode) {
            let primary_key = self.primary_key(&config).await;
            let Some(slot) = self.slots.lock().await.get(&primary_key).cloned() else {
                return;
            };
            let (pending, restore_path) = {
                let meta = slot.meta.read().await;
                (meta.startup_restore, meta.pending_restore.clone())
            };
            if !pending {
                return;
            }
            if let Some(path) = restore_path.filter(|p| p.is_file()) {
                let reply = self
                    .execute_primary(
                        state,
                        events,
                        OutputAction::Set(path, WallpaperTrigger::DaemonStart),
                    )
                    .await;
                if matches!(reply, Response::Ok) {
                    return;
                }
            }
            let reply = self
                .execute_primary(
                    state,
                    events,
                    OutputAction::Next(WallpaperTrigger::DaemonStart),
                )
                .await;
            if let Some(error) = reply.error_message() {
                tracing::debug!(%error, "Startup wallpaper could not be applied");
            }
            return;
        }

        // Native startup with bounded transient Wayland retry (1s, 2s, 4s).
        #[cfg(feature = "native-image")]
        {
            let mut shutdown = state.shutdown_receiver();
            for attempt in 0..4u32 {
                if state.is_shutting_down() {
                    return;
                }
                match crate::outputs::discover_async().await {
                    Ok(snapshot) if snapshot.available => {
                        let primary_key = self.primary_key(&config).await;
                        if primary_key == LEGACY_PRIMARY_KEY
                            && let Some(first) = snapshot
                                .outputs
                                .iter()
                                .find(|info| info.native_selectable && info.name.is_some())
                                .and_then(|info| info.name.clone())
                        {
                            self.adopt_primary_key(&config, &first).await;
                        }
                        self.restore_discovered_outputs(state, events, &snapshot.outputs)
                            .await;
                        return;
                    }
                    Ok(snapshot) => {
                        let error = snapshot
                            .error
                            .unwrap_or_else(|| "Wayland output discovery unavailable".into());
                        if !is_transient_wayland_error(&error) || attempt >= 3 {
                            tracing::warn!(%error, attempt, "Startup Wayland discovery failed");
                            return;
                        }
                        let delay = Duration::from_secs(1 << attempt);
                        tracing::warn!(%error, attempt, ?delay, "Retrying startup Wayland discovery");
                        tokio::select! {
                            _ = shutdown.recv() => return,
                            _ = tokio::time::sleep(delay) => {}
                        }
                    }
                    Err(error) => {
                        tracing::warn!(%error, "Startup output discovery failed");
                        return;
                    }
                }
            }
        }
    }

    #[cfg(feature = "native-image")]
    async fn restore_discovered_outputs(
        &self,
        state: &Arc<SharedState>,
        events: &EventBus,
        outputs: &[OutputInfo],
    ) {
        let config = state.get_config().await;
        let primary_key = self.primary_key(&config).await;
        let slots: Vec<(String, Arc<SlotHandle>)> = self
            .slots
            .lock()
            .await
            .iter()
            .filter(|(k, _)| k.as_str() != LEGACY_PRIMARY_KEY)
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let mut jobs = tokio::task::JoinSet::new();
        for (name, slot) in slots {
            let monitor = outputs
                .iter()
                .find(|info| info.native_selectable && info.name.as_deref() == Some(&name))
                .cloned();
            let Some(monitor) = monitor else {
                continue;
            };
            let is_primary = name == primary_key;
            let state = state.clone();
            let events = events.clone();
            jobs.spawn(async move {
                let (pending, saved_desc, saved_path) = {
                    let meta = slot.meta.read().await;
                    (
                        meta.startup_restore,
                        meta.description.clone(),
                        meta.pending_restore.clone(),
                    )
                };
                if !pending {
                    return;
                }
                if saved_desc.is_some() && monitor.description != saved_desc {
                    return;
                }
                if let Some(path) = saved_path.filter(|p| p.is_file()) {
                    let reply = state
                        .outputs
                        .execute_slot(
                            &state,
                            &events,
                            name.clone(),
                            !is_primary,
                            OutputAction::Set(path, WallpaperTrigger::DaemonStart),
                        )
                        .await;
                    if matches!(reply, Response::Ok) {
                        return;
                    }
                }
                let _ = state
                    .outputs
                    .execute_slot(
                        &state,
                        &events,
                        name,
                        !is_primary,
                        OutputAction::Next(WallpaperTrigger::DaemonStart),
                    )
                    .await;
            });
        }
        while jobs.join_next().await.is_some() {}
    }

    /// Background watcher for Wayland output hotplug connect/disconnect and crashed worker recovery.
    pub async fn watch(&self, state: &Arc<SharedState>, events: &EventBus) {
        #[cfg(not(feature = "native-image"))]
        {
            let _ = (state, events);
        }
        #[cfg(feature = "native-image")]
        {
            let mut ticks = tokio::time::interval(Duration::from_secs(2));
            ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut shutdown = state.shutdown_receiver();
            let mut changes = tokio::task::JoinSet::new();
            let mut connected = std::collections::BTreeSet::new();

            while !state.is_shutting_down() {
                tokio::select! {
                    _ = shutdown.recv() => break,
                    _ = ticks.tick() => {}
                }
                let config = state.get_config().await;
                if !is_any_native_configured(&config) && !self.has_any_native_slot().await {
                    continue;
                }
                let Ok(snapshot) = crate::outputs::discover_async().await else {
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

                let primary_key = self.primary_key(&config).await;
                let slots: Vec<(String, Arc<SlotHandle>)> = self
                    .slots
                    .lock()
                    .await
                    .iter()
                    .filter(|(k, _)| k.as_str() != LEGACY_PRIMARY_KEY)
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();

                while changes.try_join_next().is_some() {}

                for (name, slot) in slots {
                    let monitor = snapshot
                        .outputs
                        .iter()
                        .find(|info| info.native_selectable && info.name.as_deref() == Some(&name))
                        .cloned();
                    let is_primary = name == primary_key;
                    let events = events.clone();
                    let state = state.clone();
                    changes.spawn(async move {
                        let Ok(_op_guard) = slot.op_lock.try_lock() else {
                            return;
                        };
                        let config = state.get_config().await;
                        let (active_engine, startup_restore, saved_desc, last_path, reconnects) = {
                            let meta = slot.meta.read().await;
                            (
                                meta.active_engine,
                                meta.startup_restore,
                                meta.description.clone(),
                                meta.current.clone().or_else(|| meta.pending_restore.clone()),
                                meta.reconnect_attempts,
                            )
                        };
                        if active_engine == ActiveEngine::External {
                            return;
                        }
                        let initial = startup_restore && saved_desc.is_none();
                        let matches = monitor
                            .as_ref()
                            .is_some_and(|info| initial || info.description == saved_desc);

                        if !matches {
                            slot.meta.write().await.reconnect_attempts = 0;
                            let had_worker = slot.worker.lock().await.is_some();
                            if had_worker {
                                slot.shutdown_worker().await;
                                {
                                    let mut meta = slot.meta.write().await;
                                    meta.active_engine = ActiveEngine::None;
                                    meta.runtime.phase = NativePhase::Stopped;
                                }
                                state.library.deactivate_output(&name).await;
                                notify(&events, &name, OutputChange::Detached);
                            }
                            return;
                        }

                        let worker_usable = slot
                            .worker
                            .lock()
                            .await
                            .as_mut()
                            .is_some_and(RenderWorker::usable);
                        if worker_usable || reconnects >= 3 {
                            return;
                        }

                        let Some(monitor) = monitor else { return };
                        let path = match last_path {
                            Some(path) if path.is_file() => path,
                            None if initial => {
                                let mode = slot.meta.read().await.mode;
                                let others = state.outputs.active_paths_on_other_outputs(&name).await;
                                match select_next_for_output(&state, Some(&monitor), mode, None, &others).await {
                                    Some(path) => path,
                                    None => return,
                                }
                            }
                            _ => return,
                        };
                        let mode = detect_mode(&path);
                        if !is_native_backend(&config, mode) {
                            return;
                        }

                        slot.meta.write().await.reconnect_attempts = reconnects + 1;
                        let options = RenderOptions::from_config(&config, &name, mode);
                        let restored = async {
                            let mut worker_guard = slot.worker.lock().await;
                            if let Some(old) = worker_guard.take() {
                                old.shutdown().await;
                            }
                            let mut worker = RenderWorker::start(&name)?;
                            let runtime = worker.show(path.clone(), options).await?;
                            *worker_guard = Some(worker);
                            Ok::<NativeRuntime, anyhow::Error>(runtime)
                        }
                        .await;

                        match restored {
                            Ok(runtime) => {
                                let was_startup = {
                                    let mut meta = slot.meta.write().await;
                                    meta.active_engine = ActiveEngine::Native;
                                    meta.runtime = runtime;
                                    meta.mode = mode;
                                    meta.current = Some(path.clone());
                                    meta.pending_restore = None;
                                    meta.reconnect_attempts = 0;
                                    meta.rotation.reset(Instant::now());
                                    if initial {
                                        meta.description = monitor.description.clone();
                                        if meta.history.is_at_end()
                                            && meta.history.peek_backward().is_none()
                                        {
                                            meta.history.push(path.clone());
                                        }
                                    }
                                    if is_primary {
                                        state.outputs.sync_primary_projection(&state, &meta).await;
                                        let _ = state.engine.native_updates.send(meta.runtime.clone());
                                    }
                                    std::mem::take(&mut meta.startup_restore)
                                };
                                state.library.activate_for_output(&name, &path, is_primary).await;
                                if initial {
                                    let entry = {
                                        let meta = slot.meta.read().await;
                                        SavedOutput {
                                            path: path.clone(),
                                            description: meta.description.clone(),
                                            custom_interval_secs: meta
                                                .rotation
                                                .custom_override
                                                .then_some(meta.rotation.interval_secs),
                                            interval_secs: None,
                                        }
                                    };
                                    if let Err(error) = state.outputs.save(name.clone(), entry).await {
                                        tracing::warn!(output = %name, %error, "Could not save restored output");
                                    }
                                }
                                state.outputs.notify_schedule();
                                notify(&events, &name, OutputChange::Restored);
                                if was_startup {
                                    events.publish(Event::WallpaperChanged {
                                        path,
                                        mode,
                                        trigger: WallpaperTrigger::DaemonStart,
                                        output: Some(name),
                                        is_primary,
                                    });
                                }
                            }
                            Err(error) => {
                                tracing::warn!(output = %name, %error, "Could not restore reconnected output");
                                slot.shutdown_worker().await;
                                notify(&events, &name, OutputChange::Failed);
                            }
                        }
                    });
                }
            }
            changes.shutdown().await;
        }
    }

    pub async fn shutdown(&self) {
        let slots = std::mem::take(&mut *self.slots.lock().await);
        #[cfg(feature = "native-image")]
        for slot in slots.into_values() {
            slot.shutdown_worker().await;
        }
        #[cfg(not(feature = "native-image"))]
        let _ = slots;
    }
}

pub(crate) fn is_valid_single_output(name: &str) -> bool {
    !name.is_empty() && name != "*" && name.len() < 128 && !name.contains([',', '\0'])
}

pub(crate) fn configured_primary_output(config: &Config) -> Option<String> {
    if is_valid_single_output(&config.multi_output.primary) {
        return Some(config.multi_output.primary.clone());
    }
    let video = is_valid_single_output(&config.video_engine.display)
        .then(|| config.video_engine.display.clone());
    let image = is_valid_single_output(&config.image_engine.outputs)
        .then(|| config.image_engine.outputs.clone());
    if video.is_some() && video == image {
        return video;
    }
    match config.paths.mode {
        WallMode::Video => video.or(image),
        WallMode::Image => image.or(video),
    }
}

pub(crate) fn is_native_backend(config: &Config, mode: WallMode) -> bool {
    match mode {
        WallMode::Video => config.video_engine.backend == VideoBackend::Native,
        WallMode::Image => config.image_engine.backend == ImageBackend::Native,
    }
}

#[cfg(feature = "native-image")]
fn is_any_native_configured(config: &Config) -> bool {
    config.video_engine.backend == VideoBackend::Native
        || config.image_engine.backend == ImageBackend::Native
}

#[cfg(feature = "native-image")]
fn is_transient_wayland_error(error: &str) -> bool {
    [
        "Wayland registry timed out",
        "Wayland output enumeration timed out",
        "Cannot connect to Wayland",
        "Wayland connection lost",
    ]
    .iter()
    .any(|reason| error.ends_with(reason))
}

fn config_interval_u32(config: &Config, mode: WallMode) -> u32 {
    let raw = match mode {
        WallMode::Video => config.video_engine.interval,
        WallMode::Image => config.image_engine.interval,
    };
    u32::try_from(raw).unwrap_or(u32::MAX)
}

fn detect_mode(path: &Path) -> WallMode {
    if lianwall_core::wallpaper::is_video_path(path) {
        WallMode::Video
    } else {
        WallMode::Image
    }
}

fn notify(events: &EventBus, output: &str, reason: OutputChange) {
    events.publish(Event::OutputChanged {
        output: output.to_owned(),
        reason,
    });
}

fn write_state(file: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let directory = file.parent().expect("state directory");
    std::fs::create_dir_all(directory)?;
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    temporary.write_all(bytes)?;
    temporary.as_file().sync_all()?;
    temporary.persist(file)?;
    Ok(())
}

async fn selection_config(state: &SharedState) -> SelectionConfig {
    let config = state.config.read().await;
    SelectionConfig {
        bias_lambda: config.algorithm.bias_lambda,
        temperature: config.algorithm.temperature,
    }
}

async fn commit_selected(state: &SharedState, mode: WallMode, path: &Path) {
    let mut space = match mode {
        WallMode::Video => state.video_space.write().await,
        WallMode::Image => state.image_space.write().await,
    };
    if let Some(index) = space.items.iter().position(|item| item.path == path) {
        commit_selection(&mut space, index);
    }
}

async fn sync_space_current_index(state: &SharedState, mode: WallMode, path: &Path) {
    let mut space = match mode {
        WallMode::Video => state.video_space.write().await,
        WallMode::Image => state.image_space.write().await,
    };
    space.current_index = space.items.iter().position(|item| item.path == path);
}

fn output_orientation(info: &OutputInfo) -> Option<MediaOrientation> {
    let (mut w, mut h) = (info.width?, info.height?);
    // wl_output mode dimensions are provided before the output transform.
    if matches!(info.transform, 1 | 3 | 5 | 7) {
        std::mem::swap(&mut w, &mut h);
    }
    Some(match w.cmp(&h) {
        std::cmp::Ordering::Less => MediaOrientation::Portrait,
        std::cmp::Ordering::Equal => MediaOrientation::Square,
        std::cmp::Ordering::Greater => MediaOrientation::Landscape,
    })
}

/// Golden-angle + clockwise-biased softmax selection with orientation preference
/// and cross-output deduplication.
async fn select_next_for_output(
    state: &SharedState,
    monitor: Option<&OutputInfo>,
    mode: WallMode,
    current: Option<&Path>,
    other_outputs: &HashSet<PathBuf>,
) -> Option<PathBuf> {
    let selection = selection_config(state).await;
    let geometry = state.library.geometry().await;
    let orientation = monitor.and_then(output_orientation);

    let space = match mode {
        WallMode::Video => state.video_space.read().await,
        WallMode::Image => state.image_space.read().await,
    };

    let matches_orientation = |idx: usize| -> bool {
        orientation.is_some_and(|dir| {
            geometry
                .get(&space.items[idx].path)
                .is_some_and(|media| media.orientation == dir)
        })
    };
    let not_on_other = |idx: usize| -> bool { !other_outputs.contains(&space.items[idx].path) };
    let not_current =
        |idx: usize| -> bool { current.is_none_or(|cur| space.items[idx].path != cur) };

    let chosen = if orientation.is_some() {
        preview_next_matching(&space, selection, |i| {
            matches_orientation(i) && not_on_other(i) && not_current(i)
        })
        .or_else(|| {
            preview_next_matching(&space, selection, |i| {
                matches_orientation(i) && not_on_other(i)
            })
        })
        .or_else(|| {
            preview_next_matching(&space, selection, |i| {
                matches_orientation(i) && not_current(i)
            })
        })
        .or_else(|| preview_next_matching(&space, selection, matches_orientation))
    } else {
        None
    }
    .or_else(|| {
        if !other_outputs.is_empty() {
            preview_next_matching(&space, selection, |i| not_on_other(i) && not_current(i))
                .or_else(|| preview_next_matching(&space, selection, not_on_other))
        } else {
            None
        }
    })
    .or_else(|| {
        if current.is_some() {
            preview_next_matching(&space, selection, not_current)
        } else {
            None
        }
    })
    .or_else(|| preview_next_matching(&space, selection, |_| true));

    chosen.map(|idx| space.items[idx].path.clone())
}

async fn select_for_mode_switch(
    state: &SharedState,
    monitor: Option<&OutputInfo>,
    mode: WallMode,
    current: Option<&Path>,
    other_outputs: &HashSet<PathBuf>,
    prefer_space_current: bool,
) -> Option<PathBuf> {
    if prefer_space_current {
        let space = match mode {
            WallMode::Video => state.video_space.read().await,
            WallMode::Image => state.image_space.read().await,
        };
        if let Some(path) = space
            .current_index
            .and_then(|i| space.items.get(i))
            .filter(|item| !item.locked)
            .map(|item| item.path.clone())
        {
            return Some(path);
        }
    }
    select_next_for_output(state, monitor, mode, current, other_outputs).await
}

async fn should_skip_video_for_vram(state: &SharedState, config: &Config) -> bool {
    if !config.vram.enabled {
        return false;
    }
    let gpu_snapshot = state.get_gpu_snapshot().await;
    if gpu_snapshot.degraded {
        return true;
    }
    if let Some(ref info) = gpu_snapshot.vram_info
        && info.free_percent < config.vram.threshold_percent
    {
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use lianwall_core::{
        config::DEFAULT_CONFIG_TOML,
        socket::MediaGeometry,
        wallpaper::{ScannedWallpaper, build_space},
    };

    #[test]
    fn pausing_one_output_leaves_the_other_deadline_intact() {
        let now = Instant::now();
        let mut main = OutputRotation {
            interval_secs: 4,
            ..OutputRotation::default()
        };
        let mut secondary = OutputRotation {
            interval_secs: 2,
            ..OutputRotation::default()
        };
        main.reset(now);
        secondary.reset(now);
        assert!(secondary.due(now + Duration::from_secs(2)));
        assert!(!main.due(now + Duration::from_secs(2)));
        secondary.interval_secs = 0;
        secondary.reset(now);
        assert!(main.due(now + Duration::from_secs(4)));
        assert!(!secondary.due(now + Duration::from_secs(4)));
    }

    #[tokio::test]
    async fn successful_outputs_are_restored_as_independent_slots() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("lianwall/outputs.json");
        let config: Config = toml::from_str(DEFAULT_CONFIG_TOML).unwrap();
        let manager = OutputManager::new(&config);
        manager.load(&config, file.clone()).await;
        for (output, path) in [("DP-1", "/main.mp4"), ("HDMI-A-1", "/portrait.png")] {
            manager
                .save(
                    output.to_owned(),
                    SavedOutput {
                        path: path.into(),
                        description: Some(output.to_owned()),
                        custom_interval_secs: Some(45),
                        interval_secs: None,
                    },
                )
                .await
                .unwrap();
        }
        let reloaded = OutputManager::new(&config);
        reloaded.load(&config, file).await;
        let slots = reloaded.slots.lock().await;
        for (output, path) in [("DP-1", "/main.mp4"), ("HDMI-A-1", "/portrait.png")] {
            let meta = slots.get(output).unwrap().meta.read().await;
            assert_eq!(meta.pending_restore.as_deref(), Some(Path::new(path)));
            assert_eq!(meta.current, None);
            assert_eq!(meta.rotation.interval_secs, 45);
            assert!(meta.rotation.custom_override);
        }
    }

    #[tokio::test]
    async fn golden_angle_selector_prefers_monitor_orientation_and_dedups_other_outputs() {
        let config: Config = toml::from_str(DEFAULT_CONFIG_TOML).unwrap();
        let state = SharedState::init(config).await.unwrap();
        let walls = vec![
            ScannedWallpaper {
                path: PathBuf::from("/walls/land1.png"),
                time_constraints: vec![],
            },
            ScannedWallpaper {
                path: PathBuf::from("/walls/land2.png"),
                time_constraints: vec![],
            },
            ScannedWallpaper {
                path: PathBuf::from("/walls/port1.png"),
                time_constraints: vec![],
            },
        ];
        state.set_image_space(build_space(walls, 7)).await;
        state
            .library
            .set_geometry_for_test([
                (
                    PathBuf::from("/walls/land1.png"),
                    MediaGeometry {
                        width: 1920,
                        height: 1080,
                        orientation: MediaOrientation::Landscape,
                    },
                ),
                (
                    PathBuf::from("/walls/land2.png"),
                    MediaGeometry {
                        width: 2560,
                        height: 1440,
                        orientation: MediaOrientation::Landscape,
                    },
                ),
                (
                    PathBuf::from("/walls/port1.png"),
                    MediaGeometry {
                        width: 1080,
                        height: 1920,
                        orientation: MediaOrientation::Portrait,
                    },
                ),
            ])
            .await;

        // Rotated 90-degree 1920x1080 monitor becomes Portrait.
        let portrait_monitor = OutputInfo {
            registry_id: 1,
            name: Some("HDMI-A-1".into()),
            description: None,
            width: Some(1920),
            height: Some(1080),
            refresh_millihz: None,
            integer_scale: 1,
            transform: 1,
            native_selectable: true,
            ..Default::default()
        };
        let picked = select_next_for_output(
            &state,
            Some(&portrait_monitor),
            WallMode::Image,
            None,
            &HashSet::new(),
        )
        .await;
        assert_eq!(picked, Some(PathBuf::from("/walls/port1.png")));

        // Landscape monitor excludes what is already displayed on another output.
        let landscape_monitor = OutputInfo {
            transform: 0,
            ..portrait_monitor
        };
        let others = HashSet::from([PathBuf::from("/walls/land1.png")]);
        let picked = select_next_for_output(
            &state,
            Some(&landscape_monitor),
            WallMode::Image,
            None,
            &others,
        )
        .await;
        assert_eq!(picked, Some(PathBuf::from("/walls/land2.png")));
    }

    #[tokio::test]
    async fn explicit_multi_output_rejects_external_backends() {
        let mut config: Config = toml::from_str(DEFAULT_CONFIG_TOML).unwrap();
        config.image_engine.backend = ImageBackend::Awww;
        config.video_engine.backend = VideoBackend::Mpvpaper;
        let state = SharedState::init(config).await.unwrap();
        let events = EventBus::new(16);
        let dir = tempfile::tempdir().unwrap();
        let img = dir.path().join("wall.png");
        std::fs::write(&img, b"fake").unwrap();

        let reply = state
            .outputs
            .execute_output(
                &state,
                &events,
                "HDMI-A-1".into(),
                OutputAction::Set(img, WallpaperTrigger::ManualSet),
            )
            .await;
        assert!(matches!(
            reply,
            Response::Error {
                code: ErrorCode::InvalidRequest,
                ..
            }
        ));
    }

    #[test]
    fn configured_primary_prefers_multi_output_then_matching_legacy_outputs() {
        let mut config: Config = toml::from_str(DEFAULT_CONFIG_TOML).unwrap();
        config.video_engine.display = "DP-1".into();
        config.image_engine.outputs = "DP-1".into();
        assert_eq!(configured_primary_output(&config).as_deref(), Some("DP-1"));

        config.multi_output.primary = "HDMI-A-1".into();
        assert_eq!(
            configured_primary_output(&config).as_deref(),
            Some("HDMI-A-1")
        );

        config.multi_output.primary.clear();
        config.video_engine.display = "*".into();
        config.image_engine.outputs.clear();
        assert_eq!(configured_primary_output(&config), None);
    }

    #[tokio::test]
    async fn pause_and_resume_rotation_stay_consistent_between_status_and_output_playback() {
        let mut config: Config = toml::from_str(DEFAULT_CONFIG_TOML).unwrap();
        config.multi_output.primary = "DP-1".into();
        config.video_engine.interval = 60;
        let state = SharedState::init(config.clone()).await.unwrap();
        let events = EventBus::new(16);

        let primary = state
            .outputs
            .get_or_create_slot(&config, "DP-1")
            .await
            .unwrap();
        {
            let mut meta = primary.meta.write().await;
            meta.active_engine = ActiveEngine::Native;
            meta.current = Some(PathBuf::from("/walls/primary.mp4"));
            meta.runtime.phase = NativePhase::Running;
            meta.rotation.interval_secs = 60;
            meta.rotation.reset(Instant::now());
        }

        let secondary = state
            .outputs
            .get_or_create_slot(&config, "HDMI-A-1")
            .await
            .unwrap();
        {
            let mut meta = secondary.meta.write().await;
            meta.active_engine = ActiveEngine::Native;
            meta.current = Some(PathBuf::from("/walls/secondary.png"));
            meta.mode = WallMode::Image;
            meta.runtime.phase = NativePhase::Running;
            meta.rotation.interval_secs = 30;
            meta.rotation.custom_override = true;
            meta.rotation.reset(Instant::now());
        }

        let reply = crate::handler::handle_command(
            &state,
            &events,
            lianwall_core::socket::Request::PauseRotation,
        )
        .await;
        assert!(matches!(reply, Response::Ok));

        let Response::Status(status) =
            crate::handler::handle_query(&state, lianwall_core::socket::Request::GetStatus).await
        else {
            panic!("expected Status");
        };
        assert_eq!(status.next_switch_secs, None);

        let Response::RotationStatus(rot) =
            crate::handler::handle_query(&state, lianwall_core::socket::Request::GetRotationStatus)
                .await
        else {
            panic!("expected RotationStatus");
        };
        assert!(rot.paused);
        assert_eq!(rot.saved_interval, Some(60));

        let Response::OutputPlayback(dp1) = state.outputs.status("DP-1").await else {
            panic!("expected DP-1 playback");
        };
        assert!(dp1.paused);
        assert_eq!(dp1.rotation_interval_secs, 0);
        assert_eq!(dp1.saved_interval_secs, Some(60));
        assert_eq!(dp1.next_switch_secs, None);

        // Secondary output must keep running independently.
        let Response::OutputPlayback(hdmi) = state.outputs.status("HDMI-A-1").await else {
            panic!("expected HDMI-A-1 playback");
        };
        assert!(!hdmi.paused);
        assert_eq!(hdmi.rotation_interval_secs, 30);
        assert!(hdmi.next_switch_secs.is_some());

        let reply = crate::handler::handle_command(
            &state,
            &events,
            lianwall_core::socket::Request::ResumeRotation,
        )
        .await;
        assert!(matches!(reply, Response::Ok));

        let Response::OutputPlayback(dp1) = state.outputs.status("DP-1").await else {
            panic!("expected DP-1 playback after resume");
        };
        assert!(!dp1.paused);
        assert_eq!(dp1.rotation_interval_secs, 60);
        assert_eq!(dp1.saved_interval_secs, None);
        assert!(dp1.next_switch_secs.is_some());
    }

    #[tokio::test]
    async fn vram_tracking_distinguishes_degraded_video_slots_from_native_image_slots() {
        let mut config: Config = toml::from_str(DEFAULT_CONFIG_TOML).unwrap();
        config.multi_output.primary = "DP-1".into();
        let state = SharedState::init(config.clone()).await.unwrap();

        let dp1 = state
            .outputs
            .get_or_create_slot(&config, "DP-1")
            .await
            .unwrap();
        {
            let mut meta = dp1.meta.write().await;
            meta.active_engine = ActiveEngine::Native;
            meta.mode = WallMode::Video;
            meta.current = Some(PathBuf::from("/walls/a.mp4"));
            meta.runtime.phase = NativePhase::Running;
        }
        let hdmi = state
            .outputs
            .get_or_create_slot(&config, "HDMI-A-1")
            .await
            .unwrap();
        {
            let mut meta = hdmi.meta.write().await;
            meta.active_engine = ActiveEngine::Native;
            meta.mode = WallMode::Image;
            meta.current = Some(PathBuf::from("/walls/b.png"));
            meta.runtime.phase = NativePhase::Running;
        }

        // Only Video outputs are candidates for VRAM downgrade.
        let downgrade_targets = state
            .outputs
            .slots_matching_mode(WallMode::Video, true)
            .await;
        assert_eq!(downgrade_targets.len(), 1);
        assert_eq!(downgrade_targets[0].0, "DP-1");

        // Mark DP-1 as VRAM-degraded to Image; HDMI-A-1 was originally Image.
        {
            let mut meta = dp1.meta.write().await;
            meta.mode = WallMode::Image;
            meta.vram_degraded_from_video = true;
        }

        let Response::OutputPlayback(dp1_status) = state.outputs.status("DP-1").await else {
            panic!("expected DP-1 status");
        };
        let Response::OutputPlayback(hdmi_status) = state.outputs.status("HDMI-A-1").await else {
            panic!("expected HDMI-A-1 status");
        };
        assert!(dp1_status.vram_degraded);
        assert!(!hdmi_status.vram_degraded);
    }
}
