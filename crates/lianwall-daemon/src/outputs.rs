//! A short, independent Wayland registry query, isolated from the renderer owner.
use lianwall_core::socket::{OutputInfo, OutputProtocols, OutputSnapshot};
use std::ffi::{CStr, c_char};
use std::sync::{Arc, OnceLock};
use tokio::sync::Semaphore;

static DISCOVERY_LIMIT: OnceLock<Arc<Semaphore>> = OnceLock::new();

fn discovery_semaphore() -> Arc<Semaphore> {
    DISCOVERY_LIMIT
        .get_or_init(|| Arc::new(Semaphore::new(1)))
        .clone()
}

#[repr(C)]
#[derive(Clone, Copy)]
struct RawOutput {
    registry_id: u32,
    version: u32,
    width: i32,
    height: i32,
    refresh_millihz: i32,
    scale: i32,
    transform: i32,
    x: i32,
    y: i32,
    logical_width: i32,
    logical_height: i32,
    has_position: i32,
    has_logical_size: i32,
    name: [c_char; 128],
    description: [c_char; 256],
}
#[repr(C)]
struct RawSnapshot {
    count: i32,
    truncated: i32,
    compositor: i32,
    layer_shell: i32,
    viewporter: i32,
    fractional_scale: i32,
    presentation: i32,
    outputs: [RawOutput; 32],
    error: [c_char; 256],
}
unsafe extern "C" {
    fn lw_query_outputs(snapshot: *mut RawSnapshot, timeout_ms: i32) -> i32;
}
fn text(bytes: &[c_char]) -> Option<String> {
    // All fields are zero-initialized and populated with bounded C strings.
    let value = unsafe { CStr::from_ptr(bytes.as_ptr()) }.to_string_lossy();
    (!value.is_empty()).then(|| value.into_owned())
}
pub fn discover() -> OutputSnapshot {
    // SAFETY: this C POD contains only integers and byte arrays. The C function
    // owns its separate display connection and never accesses renderer objects.
    let mut raw: RawSnapshot = unsafe { std::mem::zeroed() };
    let status = unsafe { lw_query_outputs(&mut raw, 1500) };
    let protocols = OutputProtocols {
        compositor: raw.compositor != 0,
        layer_shell: raw.layer_shell != 0,
        viewporter: raw.viewporter != 0,
        fractional_scale: raw.fractional_scale != 0,
        presentation_time: raw.presentation != 0,
    };
    let compatible = protocols.compositor
        && protocols.layer_shell
        && protocols.viewporter
        && protocols.fractional_scale
        && protocols.presentation_time;
    let outputs = raw.outputs[..raw.count.clamp(0, 32) as usize]
        .iter()
        .map(|entry| {
            let name = text(&entry.name);
            OutputInfo {
                registry_id: entry.registry_id,
                native_selectable: compatible
                    && entry.version >= 4
                    && name
                        .as_ref()
                        .is_some_and(|name| name != "*" && !name.contains(',')),
                name,
                description: text(&entry.description),
                width: (entry.width > 0).then_some(entry.width),
                height: (entry.height > 0).then_some(entry.height),
                refresh_millihz: (entry.refresh_millihz > 0).then_some(entry.refresh_millihz),
                integer_scale: entry.scale,
                transform: entry.transform,
                x: (entry.has_position != 0).then_some(entry.x),
                y: (entry.has_position != 0).then_some(entry.y),
                logical_width: (entry.has_logical_size != 0 && entry.logical_width > 0)
                    .then_some(entry.logical_width),
                logical_height: (entry.has_logical_size != 0 && entry.logical_height > 0)
                    .then_some(entry.logical_height),
                ..Default::default()
            }
        })
        .collect();
    OutputSnapshot {
        schema_version: 1,
        available: status == 0,
        truncated: raw.truncated != 0,
        protocols,
        outputs,
        error: text(&raw.error),
    }
}

/// Serialized async discovery shared by `GetOutputs`, playback, and the output watcher.
pub async fn discover_async() -> Result<OutputSnapshot, String> {
    let permit = discovery_semaphore()
        .acquire_owned()
        .await
        .map_err(|e| format!("Output discovery closed: {e}"))?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        discover()
    })
    .await
    .map_err(|e| format!("Output discovery failed: {e}"))
}

/// Non-blocking single-flight discovery used by external `GetOutputs` RPC queries.
pub async fn try_discover_async() -> Result<OutputSnapshot, String> {
    let permit = discovery_semaphore()
        .try_acquire_owned()
        .map_err(|_| "Output discovery already in progress; retry shortly".to_owned())?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        discover()
    })
    .await
    .map_err(|e| format!("Output discovery failed: {e}"))
}
