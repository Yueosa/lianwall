//! Daemon-owned metadata. Filesystem writes are serialized off the async workers.
use lianwall_core::socket::{LibraryEntry, LibrarySnapshot};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::{Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::Mutex;

#[derive(Default, Serialize, Deserialize)]
struct FileData {
    schema_version: u32,
    #[serde(default)]
    last_played: LastPlayed,
    entries: Vec<LibraryEntry>,
}
#[derive(Clone, Default, Serialize, Deserialize)]
struct LastPlayed {
    video: Option<PathBuf>,
    image: Option<PathBuf>,
}

struct Inner {
    geometry: BTreeMap<PathBuf, lianwall_core::socket::MediaGeometry>,
    last_played: LastPlayed,
    schedules: BTreeMap<PathBuf, Vec<String>>,
    entries: BTreeMap<PathBuf, LibraryEntry>,
    /// Active wallpaper and start timestamp per output name.
    active: BTreeMap<String, (PathBuf, Instant)>,
    revision: u64,
    file: Option<PathBuf>,
    /// An unreadable/unknown file is never overwritten automatically.
    load_error: Option<String>,
    write_error: Option<String>,
}
pub struct LibraryStore(Mutex<Inner>, Mutex<crate::media_geometry::GeometryIndex>);
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
impl Default for LibraryStore {
    fn default() -> Self {
        Self(
            Mutex::new(Inner {
                last_played: LastPlayed::default(),
                schedules: BTreeMap::new(),
                geometry: BTreeMap::new(),
                entries: BTreeMap::new(),
                active: BTreeMap::new(),
                revision: 0,
                file: None,
                load_error: None,
                write_error: None,
            }),
            Mutex::default(),
        )
    }
}
impl LibraryStore {
    /// Called only by the production entry point; unit/integration states stay in memory.
    pub async fn open(&self, path: PathBuf) {
        let file = path.clone();
        let loaded = tokio::task::spawn_blocking(move || -> Result<FileData, String> {
            let metadata = match std::fs::metadata(&file) {
                Ok(value) => value,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return Ok(FileData {
                        schema_version: 1,
                        ..Default::default()
                    });
                }
                Err(e) => return Err(e.to_string()),
            };
            if metadata.len() > 32 * 1024 * 1024 {
                return Err("Library index exceeds 32 MiB".into());
            }
            let data: FileData =
                serde_json::from_slice(&std::fs::read(file).map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?;
            if data.schema_version != 1 {
                return Err("Unsupported library schema; original file preserved".into());
            }
            if data.entries.iter().any(|entry| {
                !entry.path.is_absolute()
                    || entry.path.to_str().is_none_or(|path| path.len() > 4096)
            }) {
                return Err("Library contains an invalid path; original file preserved".into());
            }
            Ok(data)
        })
        .await
        .map_err(|e| e.to_string())
        .and_then(|value| value);
        let mut inner = self.0.lock().await;
        inner.file = Some(path);
        match loaded {
            Ok(data) => {
                inner.last_played = data.last_played;
                inner.entries = data
                    .entries
                    .into_iter()
                    .map(|entry| (entry.path.clone(), entry))
                    .collect()
            }
            Err(error) => {
                tracing::warn!(%error, "Library index unavailable; preserving original file");
                inner.load_error = Some(error);
            }
        }
    }
    pub async fn discover(&self, items: impl IntoIterator<Item = (PathBuf, Vec<String>)>) {
        let mut inner = self.0.lock().await;
        let timestamp = now();
        let mut changed = false;
        let mut schedules = BTreeMap::new();
        for (path, ranges) in items {
            if !ranges.is_empty() {
                schedules.insert(path.clone(), ranges);
            }
            if let std::collections::btree_map::Entry::Vacant(slot) =
                inner.entries.entry(path.clone())
            {
                slot.insert(LibraryEntry {
                    path,
                    added_at: timestamp,
                    ..Default::default()
                });
                changed = true;
            }
        }
        if inner.schedules != schedules {
            inner.schedules = schedules;
            inner.revision = inner.revision.saturating_add(1);
        }
        if changed {
            inner.revision = inner.revision.saturating_add(1);
            persist(&mut inner).await;
        }
    }
    pub async fn scan_geometry(&self, paths: impl IntoIterator<Item = PathBuf>) {
        let mut index = self.1.lock().await;
        if index.refresh(paths).await {
            let mut inner = self.0.lock().await;
            inner.geometry = index.geometries();
            inner.revision = inner.revision.saturating_add(1);
        }
    }

    pub(crate) async fn geometry(&self) -> BTreeMap<PathBuf, lianwall_core::socket::MediaGeometry> {
        self.0.lock().await.geometry.clone()
    }

    #[cfg(test)]
    pub(crate) async fn set_geometry_for_test(
        &self,
        entries: impl IntoIterator<Item = (PathBuf, lianwall_core::socket::MediaGeometry)>,
    ) {
        self.0.lock().await.geometry = entries.into_iter().collect();
    }

    pub async fn restore_path(&self, video: bool, legacy: Option<&Path>) -> Option<PathBuf> {
        let inner = self.0.lock().await;
        let saved = if video {
            &inner.last_played.video
        } else {
            &inner.last_played.image
        };
        saved.as_deref().or(legacy).map(Path::to_owned).or_else(|| {
            // Older libraries only recorded a timestamp when playback succeeded.
            inner
                .entries
                .values()
                .filter(|entry| lianwall_core::wallpaper::is_video_path(&entry.path) == video)
                .filter_map(|entry| Some((entry.last_used?, &entry.path)))
                .max()
                .map(|(_, path)| path.clone())
        })
    }
    pub async fn activate(&self, path: &Path) {
        self.activate_for_output("default", path, true).await;
    }

    pub async fn activate_for_output(&self, output: &str, path: &Path, is_primary: bool) {
        let mut inner = self.0.lock().await;
        if inner
            .active
            .get(output)
            .is_some_and(|(active, _)| active == path)
        {
            return;
        }
        settle_output(&mut inner, output);
        if is_primary {
            if lianwall_core::wallpaper::is_video_path(path) {
                inner.last_played.video = Some(path.to_owned());
            } else {
                inner.last_played.image = Some(path.to_owned());
            }
        }
        let entry = inner
            .entries
            .entry(path.to_owned())
            .or_insert_with(|| LibraryEntry {
                path: path.to_owned(),
                added_at: now(),
                ..Default::default()
            });
        entry.play_count = entry.play_count.saturating_add(1);
        entry.last_used = Some(now());
        inner
            .active
            .insert(output.to_owned(), (path.to_owned(), Instant::now()));
        inner.revision = inner.revision.saturating_add(1);
        persist(&mut inner).await;
    }

    pub async fn deactivate_output(&self, output: &str) {
        let mut inner = self.0.lock().await;
        if !inner.active.contains_key(output) {
            return;
        }
        settle_output(&mut inner, output);
        inner.active.remove(output);
        persist(&mut inner).await;
    }
    pub async fn favorite(&self, path: &Path, favorite: bool) -> Result<(), String> {
        let mut inner = self.0.lock().await;
        if let Some(error) = &inner.load_error {
            return Err(error.clone());
        }
        let old = inner
            .entries
            .get(path)
            .ok_or("Wallpaper is not in the library index")?
            .favorite;
        inner.entries.get_mut(path).unwrap().favorite = favorite;
        if let Some(error) = persist(&mut inner).await {
            inner.entries.get_mut(path).unwrap().favorite = old;
            return Err(error);
        }
        if old != favorite {
            inner.revision = inner.revision.saturating_add(1);
        }
        Ok(())
    }
    pub async fn snapshot(&self, offset: usize, limit: usize) -> LibrarySnapshot {
        let inner = self.0.lock().await;
        let entries = inner
            .entries
            .values()
            .skip(offset)
            .take(limit.clamp(1, 128))
            .cloned()
            .map(|mut entry| {
                entry.media_geometry = inner.geometry.get(&entry.path).copied();
                entry.scanned_time_constraints = inner
                    .schedules
                    .get(&entry.path)
                    .cloned()
                    .unwrap_or_default();
                for (path, started) in inner.active.values() {
                    if path == &entry.path {
                        entry.display_seconds = entry
                            .display_seconds
                            .saturating_add(started.elapsed().as_secs());
                    }
                }
                entry
            })
            .collect::<Vec<_>>();
        let end = offset.saturating_add(entries.len());
        LibrarySnapshot {
            schema_version: 1,
            revision: inner.revision,
            total: inner.entries.len(),
            next_offset: (end < inner.entries.len()).then_some(end),
            entries,
            persistence_error: inner
                .load_error
                .clone()
                .or_else(|| inner.write_error.clone()),
        }
    }
    pub async fn checkpoint(&self) {
        let mut inner = self.0.lock().await;
        if inner.active.is_empty() && inner.write_error.is_none() {
            return;
        }
        settle_all(&mut inner);
        persist(&mut inner).await;
    }
}
fn settle_output(inner: &mut Inner, output: &str) {
    if let Some((path, started)) = inner.active.get_mut(output) {
        let seconds = started.elapsed().as_secs();
        if let Some(entry) = inner.entries.get_mut(path) {
            entry.display_seconds = entry.display_seconds.saturating_add(seconds);
        }
        // Retain fractional seconds across checkpoints.
        *started += std::time::Duration::from_secs(seconds);
    }
}
fn settle_all(inner: &mut Inner) {
    for (path, started) in inner.active.values_mut() {
        let seconds = started.elapsed().as_secs();
        if let Some(entry) = inner.entries.get_mut(path) {
            entry.display_seconds = entry.display_seconds.saturating_add(seconds);
        }
        *started += std::time::Duration::from_secs(seconds);
    }
}
async fn persist(inner: &mut Inner) -> Option<String> {
    if let Some(error) = &inner.load_error {
        return Some(error.clone());
    }
    let path = inner.file.clone()?;
    let data = FileData {
        schema_version: 1,
        last_played: inner.last_played.clone(),
        entries: inner.entries.values().cloned().collect(),
    };
    let result = tokio::task::spawn_blocking(move || -> Result<(), String> {
        use std::io::Write;
        let parent = path.parent().ok_or("Library path has no parent")?;
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
        serde_json::to_writer(&mut temp, &data).map_err(|e| e.to_string())?;
        temp.write_all(b"\n").map_err(|e| e.to_string())?;
        if temp.as_file().metadata().map_err(|e| e.to_string())?.len() > 32 * 1024 * 1024 {
            return Err("Library index exceeds 32 MiB; previous file preserved".into());
        }
        temp.as_file().sync_all().map_err(|e| e.to_string())?;
        temp.persist(&path).map_err(|e| e.to_string())?;
        // A successful rename is the commit point; subsequent durability errors
        // must not report a failed favorite whose new value is already visible.
        if let Err(error) = std::fs::File::open(parent).and_then(|dir| dir.sync_all()) {
            tracing::warn!(%error, "Library directory sync failed");
        }
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())
    .and_then(|value| value);
    inner.write_error = result.err();
    if let Some(error) = &inner.write_error {
        tracing::warn!(%error, "Library metadata could not be saved");
    }
    inner.write_error.clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn rescan_drops_schedule_but_preserves_favorite() {
        let store = LibraryStore::default();
        let path = PathBuf::from("/library/08-18/wall.jpg");
        let ranges = vec!["08:00–18:00".to_owned()];
        store.discover([(path.clone(), ranges.clone())]).await;
        store.favorite(&path, true).await.unwrap();
        let before = store.snapshot(0, 128).await;
        assert_eq!(before.entries[0].scanned_time_constraints, ranges);
        store.discover([]).await;
        let after = store.snapshot(0, 128).await;
        assert!(after.entries[0].scanned_time_constraints.is_empty());
        assert!(after.entries[0].favorite);
        assert!(after.revision > before.revision);
    }

    #[tokio::test]
    async fn test_favorite_and_usage_survive_restart_without_offline_time() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.json");
        let store = LibraryStore::default();
        store.open(path.clone()).await;
        store.discover([(PathBuf::from("/wall.jpg"), vec![])]).await;
        store.favorite(Path::new("/wall.jpg"), true).await.unwrap();
        store.activate(Path::new("/wall.jpg")).await;
        store.activate(Path::new("/wall.jpg")).await;
        {
            let mut inner = store.0.lock().await;
            inner.active.get_mut("default").unwrap().1 -= std::time::Duration::from_secs(5);
        }
        store.checkpoint().await;
        let restored = LibraryStore::default();
        restored.open(path).await;
        let snapshot = restored.snapshot(0, 128).await;
        assert!(snapshot.entries[0].favorite);
        assert_eq!(snapshot.entries[0].play_count, 1);
        assert_eq!(snapshot.entries[0].display_seconds, 5);
        assert!(restored.0.lock().await.active.is_empty());
    }

    #[tokio::test]
    async fn multi_output_tracks_independent_residency_and_settles_on_detach() {
        let store = LibraryStore::default();
        let main_wall = PathBuf::from("/main.mp4");
        let side_wall = PathBuf::from("/side.png");
        store.activate_for_output("DP-1", &main_wall, true).await;
        store
            .activate_for_output("HDMI-A-1", &side_wall, false)
            .await;
        {
            let mut inner = store.0.lock().await;
            inner.active.get_mut("DP-1").unwrap().1 -= std::time::Duration::from_secs(10);
            inner.active.get_mut("HDMI-A-1").unwrap().1 -= std::time::Duration::from_secs(4);
        }
        // Detaching secondary settles its residency without touching primary.
        store.deactivate_output("HDMI-A-1").await;
        let snapshot = store.snapshot(0, 128).await;
        let main_entry = snapshot
            .entries
            .iter()
            .find(|e| e.path == main_wall)
            .unwrap();
        let side_entry = snapshot
            .entries
            .iter()
            .find(|e| e.path == side_wall)
            .unwrap();
        assert_eq!(main_entry.play_count, 1);
        assert!(main_entry.display_seconds >= 10);
        assert_eq!(side_entry.play_count, 1);
        assert_eq!(side_entry.display_seconds, 4);
        // Primary last_played was recorded, secondary did not overwrite image last_played.
        assert_eq!(store.restore_path(true, None).await, Some(main_wall));
        assert_eq!(store.restore_path(false, None).await, Some(side_wall));
    }
    #[tokio::test]
    async fn test_corrupt_or_future_index_is_never_overwritten() {
        for content in [
            "broken json",
            "{\"schema_version\":99,\"entries\":[]}",
            r#"{"schema_version":1,"entries":[{"path":"relative.jpg","favorite":false,"added_at":0,"last_used":null,"play_count":0,"display_seconds":0}]}"#,
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("library.json");
            std::fs::write(&path, content).unwrap();
            let store = LibraryStore::default();
            store.open(path.clone()).await;
            store.discover([(PathBuf::from("/wall.jpg"), vec![])]).await;
            assert!(store.favorite(Path::new("/wall.jpg"), true).await.is_err());
            store.activate(Path::new("/wall.jpg")).await;
            store.checkpoint().await;
            assert_eq!(std::fs::read_to_string(path).unwrap(), content);
            assert!(store.snapshot(0, 128).await.persistence_error.is_some());
        }
    }
    #[tokio::test]
    async fn test_failed_save_rolls_back_and_paging_is_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("index");
        std::fs::write(&path, "{\"schema_version\":1,\"entries\":[]}").unwrap();
        let store = LibraryStore::default();
        store.open(path.clone()).await;
        store
            .discover((0..260).map(|n| (PathBuf::from(format!("/wall-{n:03}.jpg")), vec![])))
            .await;
        let first = store.snapshot(0, 9999).await;
        assert_eq!(first.entries.len(), 128);
        assert_eq!(first.next_offset, Some(128));
        let last = store.snapshot(256, 128).await;
        assert_eq!(last.entries.len(), 4);
        assert_eq!(last.next_offset, None);
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(
            store
                .favorite(Path::new("/wall-000.jpg"), true)
                .await
                .is_err()
        );
        assert!(!store.snapshot(0, 1).await.entries[0].favorite);
    }
}
