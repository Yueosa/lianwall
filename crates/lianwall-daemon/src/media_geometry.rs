use lianwall_core::socket::{MediaGeometry, MediaOrientation};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Default)]
pub(crate) struct GeometryIndex {
    files: BTreeMap<PathBuf, (FileStamp, Option<MediaGeometry>)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    identity: (u64, u64),
    size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

async fn stamp(path: &Path) -> Option<FileStamp> {
    let m = tokio::fs::metadata(path).await.ok()?;
    m.is_file().then(|| FileStamp {
        identity: (m.dev(), m.ino()),
        size: m.len(),
        modified: (m.mtime(), m.mtime_nsec()),
        changed: (m.ctime(), m.ctime_nsec()),
    })
}

impl GeometryIndex {
    pub async fn refresh(&mut self, paths: impl IntoIterator<Item = PathBuf>) -> bool {
        let paths: std::collections::BTreeSet<_> = paths.into_iter().collect();
        let mut next = BTreeMap::new();
        let mut pending = tokio::task::JoinSet::new();
        for path in paths {
            let Some(current) = stamp(&path).await else {
                continue;
            };
            if let Some((old, Some(geometry))) = self.files.get(&path)
                && *old == current
            {
                next.insert(path, (current, Some(*geometry)));
                continue;
            }
            pending.spawn(async move {
                let geometry = probe(&path).await;
                (stamp(&path).await == Some(current)).then_some((path, (current, geometry)))
            });
            if pending.len() >= 4
                && let Some(Ok(Some((path, value)))) = pending.join_next().await
            {
                next.insert(path, value);
            }
        }
        while let Some(result) = pending.join_next().await {
            if let Ok(Some((path, value))) = result {
                next.insert(path, value);
            }
        }
        let changed = next != self.files;
        self.files = next;
        changed
    }

    pub fn geometries(&self) -> BTreeMap<PathBuf, MediaGeometry> {
        self.files
            .iter()
            .filter_map(|(path, (_, geometry))| Some((path.clone(), (*geometry)?)))
            .collect()
    }
}

#[derive(Deserialize)]
struct Probe {
    #[serde(default)]
    frames: Vec<Track>,
    #[serde(default)]
    streams: Vec<Track>,
}

#[derive(Deserialize)]
struct Track {
    width: Option<u32>,
    height: Option<u32>,
    sample_aspect_ratio: Option<String>,
    #[serde(default)]
    side_data_list: Vec<SideData>,
}

#[derive(Deserialize)]
struct SideData {
    rotation: Option<i32>,
}

fn probe_args(path: &Path) -> Vec<&'static str> {
    let mut args = vec![
        "-v",
        "error",
        "-protocol_whitelist",
        "file",
        "-max_pixels",
        "67108864",
        "-threads",
        "1",
        "-select_streams",
        "V:0",
    ];
    if lianwall_core::wallpaper::is_video_path(path) {
        // Never request `frame=...` for videos: ffprobe implicitly decodes every frame.
        args.extend([
            "-show_entries",
            "stream=width,height,sample_aspect_ratio:stream_side_data=rotation",
        ]);
    } else {
        // Image EXIF orientation can appear only on the first decoded frame.
        args.extend([
            "-read_intervals",
            "%+#1",
            "-show_frames",
            "-show_entries",
            "frame=width,height:frame_side_data=rotation:stream=width,height,sample_aspect_ratio:stream_side_data=rotation",
        ]);
    }
    args.extend(["-of", "json", "-i"]);
    args
}

async fn probe(path: &Path) -> Option<MediaGeometry> {
    let mut command = tokio::process::Command::new("ffprobe");
    command.kill_on_drop(true).args(probe_args(path)).arg(path);
    let output = tokio::time::timeout(
        Duration::from_secs(3),
        command.stderr(std::process::Stdio::null()).output(),
    )
    .await
    .ok()?
    .ok()?;
    if !output.status.success() {
        return None;
    }
    geometry(serde_json::from_slice(&output.stdout).ok()?)
}

fn geometry(probe: Probe) -> Option<MediaGeometry> {
    let stream = probe.streams.first()?;
    let frame = probe.frames.first();
    let width = frame.and_then(|f| f.width).or(stream.width)?;
    let height = frame.and_then(|f| f.height).or(stream.height)?;
    if width == 0 || height == 0 {
        return None;
    }

    let (mut width, mut height) = (width, height);
    if let Some((numerator, denominator)) = stream
        .sample_aspect_ratio
        .as_deref()
        .and_then(|sar| sar.split_once(':'))
        && let (Ok(n), Ok(d)) = (numerator.parse::<u32>(), denominator.parse::<u32>())
        && n > 0
        && d > 0
    {
        width = u32::try_from((u64::from(width) * u64::from(n)).div_ceil(u64::from(d))).ok()?;
    }
    let rotation = frame
        .into_iter()
        .chain([stream])
        .flat_map(|track| &track.side_data_list)
        .find_map(|side| side.rotation)
        .unwrap_or_default()
        .rem_euclid(360);
    match rotation {
        90 | 270 => std::mem::swap(&mut width, &mut height),
        0 | 180 => {}
        _ => return None,
    }
    let orientation = match width.cmp(&height) {
        std::cmp::Ordering::Less => MediaOrientation::Portrait,
        std::cmp::Ordering::Greater => MediaOrientation::Landscape,
        std::cmp::Ordering::Equal => MediaOrientation::Square,
    };
    Some(MediaGeometry {
        width,
        height,
        orientation,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_geometry_uses_frame_rotation_and_pixel_aspect() {
        let input = r#"{
            "streams":[{"width":720,"height":576,"sample_aspect_ratio":"16:15"}],
            "frames":[{"width":720,"height":576,"side_data_list":[{"rotation":-90}]}]
        }"#;
        assert_eq!(
            geometry(serde_json::from_str(input).unwrap()),
            Some(MediaGeometry {
                width: 576,
                height: 768,
                orientation: MediaOrientation::Portrait
            })
        );
    }

    #[test]
    fn video_probe_args_do_not_enable_frame_decoding() {
        let video_args = probe_args(Path::new("/walls/loop.mp4"));
        assert!(!video_args.contains(&"-show_frames"));
        assert!(video_args.iter().all(|arg| !arg.contains("frame=")));

        let image_args = probe_args(Path::new("/walls/photo.jpg"));
        assert!(image_args.contains(&"-show_frames"));
        assert!(
            image_args
                .iter()
                .any(|arg| arg.contains("frame=width,height"))
        );
    }
}
