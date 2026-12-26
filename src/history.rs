use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Skip clipboard contents bigger than this (bytes).
pub const MAX_ENTRY_BYTES: usize = 100_000;
/// Skip images bigger than this (bytes).
pub const MAX_IMAGE_BYTES: usize = 4_000_000;

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    #[default]
    Text,
    Image,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    #[serde(default)]
    pub id: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tags: String,
    #[serde(skip)]
    pub index: std::sync::OnceLock<crate::search::Index>,
    /// Plain-HTML alternative, when the source app offered text/html.
    #[serde(default)]
    pub html: Option<String>,
    /// File name (inside the clipit data dir) of the image payload.
    #[serde(default)]
    pub image: Option<String>,
    #[serde(skip)]
    pub memory_image: Option<std::sync::Arc<[u8]>>,
    pub kind: Kind,
    pub pinned: bool,
    #[serde(default)]
    pub ts: u64,
}

/// Clipboard history, stored newest-first. Pinned entries are shown first.
#[derive(Default)]
pub struct History {
    entries: Vec<Entry>,
    storage: Option<Storage>,
}

struct Storage {
    dir: PathBuf,
    // Each panel instance has its own history and Undo state. Only one
    // instance can write the shared history and reclaim its image files.
    _lock: File,
}

impl Storage {
    fn open(dir: &Path) -> io::Result<Self> {
        ensure_private_dir(dir)?;
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(dir.join("history.lock"))?;
        lock.try_lock()?;
        Ok(Self {
            dir: dir.to_owned(),
            _lock: lock,
        })
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum StoredHistory {
    Array(Vec<Entry>),
    Object { entries: Vec<Entry> },
}

impl History {
    pub fn load(dir: &Path) -> Self {
        let storage = match Storage::open(dir) {
            Ok(storage) => {
                harden_existing(dir);
                Some(storage)
            }
            Err(why) => {
                eprintln!("clipit: cannot open history for writing: {why}");
                None
            }
        };
        let json = match fs::read(dir.join("history.json")) {
            Ok(json) => json,
            Err(why) if why.kind() == io::ErrorKind::NotFound => {
                return Self {
                    storage,
                    ..Self::default()
                };
            }
            Err(why) => {
                eprintln!("clipit: cannot read history: {why}");
                return Self::default();
            }
        };
        let mut entries = match serde_json::from_slice(&json) {
            Ok(StoredHistory::Array(entries) | StoredHistory::Object { entries }) => entries,
            Err(why) => {
                // Leave the unreadable snapshot and its payloads available for recovery.
                eprintln!("clipit: cannot decode history: {why}");
                return Self::default();
            }
        };
        // Backfill ids/timestamps from older versions and drop image entries
        // whose payload file vanished.
        let now = now_secs();
        entries.retain_mut(|e| {
            if e.id.is_empty() {
                e.id = hash_hex(e.text.as_bytes());
            }
            if e.ts == 0 {
                e.ts = now;
            }
            if e.kind == Kind::Image {
                return image_path(dir, e.image.as_deref()).is_some_and(|path| path.is_file());
            }
            true
        });
        let history = Self { entries, storage };
        if let Err(why) = history.remove_orphan_images(&[]) {
            eprintln!("clipit: cannot remove unused images: {why}");
        }
        history
    }

    fn write_snapshot(storage: &Storage, entries: &[Entry]) -> io::Result<()> {
        let path = storage.dir.join("history.json");
        let tmp = storage.dir.join("history.json.tmp");
        let result = serde_json::to_vec(entries)
            .map_err(io::Error::from)
            .and_then(|json| write_private(&tmp, &json))
            .and_then(|()| fs::rename(&tmp, &path));
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result
    }

    /// Returns false when a write or image cleanup needs to be retried.
    pub fn save(&self, undo: &[Entry]) -> bool {
        // A read-only secondary instance does not own the persistent snapshot.
        let Some(storage) = &self.storage else {
            return true;
        };
        match Self::write_snapshot(storage, &self.entries)
            .and_then(|()| self.remove_orphan_images(undo))
        {
            Ok(()) => true,
            Err(why) => {
                eprintln!("clipit: cannot save history or remove unused images: {why}");
                false
            }
        }
    }

    /// Purge the live snapshot and its image payloads, including pins/undo.
    pub fn purge(&mut self, undo: &mut Vec<Entry>) -> io::Result<()> {
        let storage = self.storage.as_ref().ok_or_else(|| {
            io::Error::new(io::ErrorKind::PermissionDenied, "history is not writable")
        })?;
        Self::write_snapshot(storage, &[])?;
        self.entries.clear();
        undo.clear();
        self.remove_orphan_images(&[])
    }

    fn remove_orphan_images(&self, undo: &[Entry]) -> io::Result<()> {
        let Some(storage) = &self.storage else {
            return Ok(());
        };
        let dir = storage.dir.join("images");
        match dir.symlink_metadata() {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid image directory",
                ));
            }
            Err(why) if why.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(why) => return Err(why),
        }
        let files = fs::read_dir(dir)?;
        let retained: HashSet<_> = self
            .entries
            .iter()
            .chain(undo)
            .filter_map(|entry| entry.image.as_deref())
            .collect();
        let mut result = Ok(());
        for file in files {
            let file = file?;
            let name = file.file_name();
            if let Some(name) = name.to_str()
                && is_clipit_image(name)
                && !retained.contains(name)
                && file.file_type()?.is_file()
                && let Err(why) = fs::remove_file(file.path())
                && why.kind() != io::ErrorKind::NotFound
            {
                result = Err(why);
            }
        }
        result
    }

    /// Add text as the newest entry, unless it matches an ignore pattern.
    /// `html` is the optional text/html alternative from the same copy.
    /// Returns whether the entry was recorded.
    pub fn add_text(&mut self, text: String, html: Option<String>, ignore: &[String]) -> bool {
        let lower = if ignore.is_empty() {
            String::new()
        } else {
            text.to_lowercase()
        };
        let lower_html = html
            .as_deref()
            .filter(|_| !ignore.is_empty())
            .map(str::to_lowercase);
        if ignore.iter().filter(|p| !p.trim().is_empty()).any(|p| {
            let pattern = p.trim().to_lowercase();
            lower.contains(&pattern)
                || lower_html
                    .as_ref()
                    .is_some_and(|html| html.contains(&pattern))
        }) {
            return false;
        }
        let id = hash_hex(text.as_bytes());
        self.insert(Entry {
            name: String::new(),
            tags: String::new(),
            index: std::sync::OnceLock::default(),
            id,
            text,
            html,
            image: None,
            memory_image: None,
            kind: Kind::Text,
            pinned: false,
            ts: now_secs(),
        });
        true
    }

    /// A temporary session cannot obtain a storage handle. Bound the
    /// aggregate image memory even when users pin every temporary item.
    pub fn add_volatile_image(&mut self, bytes: Vec<u8>) -> bool {
        if self.storage.is_some() || bytes.len() > MAX_IMAGE_BYTES {
            return false;
        }
        let id = hash_hex(&bytes);
        let used: usize = self
            .entries
            .iter()
            .filter(|e| e.id != id)
            .filter_map(|e| e.memory_image.as_ref())
            .map(|b| b.len())
            .sum();
        if used + bytes.len() > 32_000_000 {
            return false;
        }
        self.insert(Entry {
            id,
            name: String::new(),
            tags: String::new(),
            index: std::sync::OnceLock::default(),
            text: String::new(),
            html: None,
            image: None,
            memory_image: Some(bytes.into()),
            kind: Kind::Image,
            pinned: false,
            ts: now_secs(),
        });
        true
    }
    /// Add image bytes as the newest entry. `format` picks the payload file
    /// extension. Returns whether it was recorded.
    pub fn add_image(&mut self, bytes: &[u8], ext: &str) -> bool {
        let Some(storage) = &self.storage else {
            return false;
        };
        let id = hash_hex(bytes);
        let dir = storage.dir.join("images");
        if let Err(why) = ensure_private_dir(&dir) {
            eprintln!("clipit: cannot create image dir: {why}");
            return false;
        }
        let file = format!("{id}.{ext}");
        let target = dir.join(&file);
        if !target.is_file()
            && let Err(why) = write_private(&target, bytes)
        {
            eprintln!("clipit: cannot write image: {why}");
            return false;
        }
        self.insert(Entry {
            name: String::new(),
            tags: String::new(),
            index: std::sync::OnceLock::default(),
            id,
            text: String::new(),
            html: None,
            image: Some(file),
            memory_image: None,
            kind: Kind::Image,
            pinned: false,
            ts: now_secs(),
        });
        true
    }

    fn insert(&mut self, mut entry: Entry) {
        if let Some(existing) = self.entries.iter_mut().find(|e| e.id == entry.id) {
            entry.pinned = existing.pinned;
        }
        self.entries.retain(|e| e.id != entry.id);
        self.entries.insert(0, entry);
    }

    pub fn snippet(&mut self, old: Option<&str>, name: &str, tags: &str, text: String) -> bool {
        let name = name.trim();
        if name.is_empty()
            || text.is_empty()
            || text.len() > MAX_ENTRY_BYTES
            || name.len() > 128
            || tags.len() > 512
        {
            return false;
        }
        let id = format!("snippet-{}", hash_hex(name.as_bytes()));
        if self.get(&id).is_some() && Some(id.as_str()) != old {
            return false;
        }
        if let Some(key) = old
            && self.get(key).is_some_and(|e| !e.name.is_empty())
        {
            self.delete(key);
        }
        self.insert(Entry {
            id,
            text,
            kind: Kind::Text,
            pinned: true,
            name: name.into(),
            tags: tags.into(),
            index: std::sync::OnceLock::default(),
            ts: now_secs(),
            html: None,
            image: None,
            memory_image: None,
        });
        true
    }
    pub fn delete(&mut self, id: &str) -> Option<Entry> {
        let pos = self.entries.iter().position(|e| e.id == id)?;
        Some(self.entries.remove(pos))
    }

    /// Re-add a previously deleted entry at the front (undo).
    pub fn restore(&mut self, entry: Entry) {
        self.insert(entry);
    }

    pub fn toggle_pin(&mut self, id: &str) {
        for e in &mut self.entries {
            if e.id == id && e.name.is_empty() {
                e.pinned = !e.pinned;
            }
        }
    }

    /// Remove unpinned entries; pinned entries survive.
    pub fn clear(&mut self) {
        self.entries.retain(|e| e.pinned);
    }

    /// Keep at most `max` unpinned entries; pinned entries never trimmed.
    pub fn trim(&mut self, max: usize) {
        let mut unpinned = 0;
        self.entries.retain(|e| {
            if e.pinned {
                true
            } else {
                unpinned += 1;
                unpinned <= max
            }
        });
    }

    /// Drop unpinned entries older than `expire_days` (0 disables).
    pub fn prune(&mut self, expire_days: u64) {
        if expire_days == 0 {
            return;
        }
        let cutoff = now_secs().saturating_sub(expire_days.saturating_mul(86_400));
        self.entries.retain(|e| e.pinned || e.ts > cutoff);
    }

    /// Deleted entries cannot be restored past the same TTL as active entries.
    pub fn prune_undo(undo: &mut Vec<Entry>, expire_days: u64) -> bool {
        if expire_days == 0 {
            return false;
        }
        let cutoff = now_secs().saturating_sub(expire_days.saturating_mul(86_400));
        let before = undo.len();
        undo.retain(|entry| entry.ts > cutoff);
        undo.len() != before
    }

    /// Whether applying the limits changed the entries that need to be saved.
    pub fn apply_limits(&mut self, expire_days: u64, history_size: usize) -> bool {
        let previous_size = self.entries.len();
        self.prune(expire_days);
        self.trim(history_size);
        self.entries.len() != previous_size
    }

    pub fn prune_image_undo(undo: &mut Vec<Entry>, days: u64) -> bool {
        if days == 0 {
            return false;
        }
        let before = undo.len();
        let cutoff = now_secs().saturating_sub(days.saturating_mul(86400));
        undo.retain(|e| e.kind != Kind::Image || e.ts > cutoff);
        undo.len() != before
    }
    /// Text and image payload bytes, excluding saved exports.
    pub fn usage(&self) -> (u64, u64) {
        let mut text = 0;
        let mut images = 0;
        for e in &self.entries {
            text += (e.text.len() + e.html.as_ref().map_or(0, String::len)) as u64;
            images += e.memory_image.as_ref().map_or(0, |b| b.len() as u64);
            images += self
                .storage
                .as_ref()
                .and_then(|s| image_path(&s.dir, e.image.as_deref()))
                .and_then(|p| p.metadata().ok())
                .map_or(0, |m| m.len());
        }
        (text, images)
    }
    pub fn image_limits(&mut self, days: u64, max: usize) -> bool {
        let before = self.entries.len();
        let mut n = 0;
        let cutoff = now_secs().saturating_sub(days.saturating_mul(86400));
        self.entries.retain(|e| {
            if e.kind != Kind::Image || e.pinned {
                return true;
            }
            if days != 0 && e.ts <= cutoff {
                return false;
            }
            n += 1;
            max == 0 || n <= max
        });
        before != self.entries.len()
    }
    pub fn clean(&mut self, recent: bool) {
        let cutoff = now_secs().saturating_sub(900);
        let dir = self.storage.as_ref().map(|s| s.dir.clone());
        self.entries.retain(|e| {
            if e.pinned {
                return true;
            }
            if recent {
                return e.ts < cutoff;
            }
            let size = dir
                .as_ref()
                .and_then(|d| image_path(d, e.image.as_deref()))
                .and_then(|p| p.metadata().ok())
                .map_or(0, |m| m.len());
            size <= 1_000_000 && e.text.len() + e.html.as_ref().map_or(0, String::len) <= 80_000
        });
    }
    pub fn ranked(&self, q: &str) -> Vec<usize> {
        let mut pins = Vec::new();
        let mut rest = Vec::new();
        for (i, e) in self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| crate::search::matches(e, q))
        {
            if e.pinned {
                pins.push(i);
            } else {
                rest.push(i);
            }
        }
        pins.extend(rest);
        pins
    }
    pub fn at(&self, i: usize) -> Option<&Entry> {
        self.entries.get(i)
    }
    #[cfg(test)]
    pub fn ordered(&self) -> impl Iterator<Item = &Entry> {
        self.entries
            .iter()
            .filter(|e| e.pinned)
            .chain(self.entries.iter().filter(|e| !e.pinned))
    }
    pub fn display(&self) -> Vec<Entry> {
        let mut entries = self.entries.clone();
        entries.sort_by_key(|e| !e.pinned);
        entries
    }

    pub fn writable(&self) -> bool {
        self.storage.is_some()
    }
    pub fn total(&self) -> usize {
        self.entries.len()
    }

    pub fn get(&self, id: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.id == id)
    }

    pub fn pinned_count(&self) -> usize {
        self.entries.iter().filter(|e| e.pinned).count()
    }
}

pub fn data_dir() -> PathBuf {
    let base = match std::env::var_os("XDG_DATA_HOME") {
        Some(value) => PathBuf::from(value),
        None => PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/share"),
    };
    base.join("clipit")
}

fn is_clipit_image(name: &str) -> bool {
    let Some((stem, ext)) = name.rsplit_once('.') else {
        return false;
    };
    matches!(ext, "png" | "jpg" | "gif" | "webp" | "bmp")
        && stem.len() == 16
        && stem.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub fn image_path(dir: &std::path::Path, file: Option<&str>) -> Option<PathBuf> {
    let file = file?;
    if std::path::Path::new(file)
        .file_name()
        .and_then(|n| n.to_str())
        != Some(file)
    {
        return None;
    }
    Some(dir.join("images").join(file))
}

pub fn ensure_private_dir(path: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)?;
    let meta = std::fs::metadata(path)?;
    if meta.permissions().mode() & 0o077 != 0 {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

pub fn write_private(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)
}

fn tighten(path: &std::path::Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let Ok(meta) = path.symlink_metadata() else {
        return;
    };
    if !meta.is_symlink() && meta.permissions().mode() & 0o077 != 0 {
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
    }
}

fn harden_existing(dir: &Path) {
    tighten(dir, 0o700);
    tighten(&dir.join("history.json"), 0o600);
    let images = dir.join("images");
    if images.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
        tighten(&images, 0o700);
        if let Ok(read) = std::fs::read_dir(&images) {
            for entry in read.flatten() {
                tighten(&entry.path(), 0o600);
            }
        }
    }
}

pub fn hash_hex(bytes: &[u8]) -> String {
    format!("{:016x}", crc64(bytes))
}

/// FNV-1a 64-bit: dependency-free, stable across runs.
fn crc64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// Relative age label; empty for entries without a timestamp.
pub fn rel_time(ts: u64) -> String {
    if ts == 0 {
        return String::new();
    }
    let secs = now_secs().saturating_sub(ts);
    if secs < 60 {
        "now".into()
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86_400 {
        format!("{}h", secs / 3600)
    } else {
        format!("{}d", secs / 86_400)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "clipit-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            ensure_private_dir(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn dedupe_moves_to_front_without_duplicates() {
        let mut h = History::default();
        assert!(h.add_text("a".into(), None, &[]));
        assert!(h.add_text("b".into(), None, &[]));
        assert!(h.add_text("a".into(), None, &[]));
        let items = h.display();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].text, "a");
    }

    #[test]
    fn re_copied_entry_keeps_pin_state() {
        let mut h = History::default();
        h.add_text("a".into(), None, &[]);
        h.toggle_pin(&hash_hex(b"a"));
        h.add_text("b".into(), None, &[]);
        h.add_text("a".into(), None, &[]);
        let items = h.display();
        assert_eq!(items[0].text, "a");
        assert!(items[0].pinned);
    }

    #[test]
    fn clear_keeps_pinned_only() {
        let mut h = History::default();
        h.add_text("a".into(), None, &[]);
        h.add_text("b".into(), None, &[]);
        h.toggle_pin(&hash_hex(b"b"));
        h.clear();
        assert_eq!(h.total(), 1);
        assert_eq!(h.display()[0].text, "b");
    }

    #[test]
    fn trim_respects_pins_and_max() {
        let mut h = History::default();
        h.add_text("a".into(), None, &[]);
        h.add_text("b".into(), None, &[]);
        h.add_text("c".into(), None, &[]);
        h.add_text("p".into(), None, &[]);
        h.toggle_pin(&hash_hex(b"p"));
        h.trim(2);
        assert_eq!(h.total(), 3);
        let texts: Vec<String> = h.display().into_iter().map(|e| e.text).collect();
        assert!(texts.contains(&"p".to_string()));
        assert!(!texts.contains(&"a".to_string()));
    }

    #[test]
    fn ignore_patterns_block_capture() {
        let mut h = History::default();
        let patterns = vec!["secret".to_string(), "Token:".to_string()];
        assert!(!h.add_text("my secret data".into(), None, &patterns));
        assert!(!h.add_text("Token: abc123".into(), None, &patterns));
        assert!(h.add_text("harmless".into(), None, &patterns));
        assert_eq!(h.total(), 1);
    }

    #[test]
    fn ignore_patterns_apply_to_the_rich_alternative() {
        let mut history = History::default();
        let patterns = ["privacy label".to_owned()];
        assert!(!history.add_text(
            "visible text".into(),
            Some("<b>Privacy Label</b>".into()),
            &patterns,
        ));
        assert_eq!(history.total(), 0);
    }

    #[test]
    fn purge_removes_pins_undo_and_image_files_from_the_live_store() {
        let dir = TestDir::new();
        let mut history = History::load(&dir.0);
        assert!(history.add_image(b"pinned sample", "png"));
        assert!(history.add_image(b"undo sample", "png"));
        history.toggle_pin(&hash_hex(b"pinned sample"));
        let mut undo = vec![history.delete(&hash_hex(b"undo sample")).unwrap()];
        history.save(&undo);
        assert_eq!(fs::read_dir(dir.0.join("images")).unwrap().count(), 2);
        history.purge(&mut undo).unwrap();
        assert_eq!(history.total(), 0);
        assert!(undo.is_empty());
        assert_eq!(fs::read_dir(dir.0.join("images")).unwrap().count(), 0);
        drop(history);
        assert_eq!(History::load(&dir.0).total(), 0);
    }

    #[test]
    fn deleted_entries_expire_from_undo() {
        let mut history = History::default();
        assert!(history.add_text("old".into(), None, &[]));
        history.entries[0].ts = 1;
        let mut undo = vec![history.delete(&hash_hex(b"old")).unwrap()];
        assert!(!History::prune_undo(&mut undo, 0));
        assert!(History::prune_undo(&mut undo, 1));
        assert!(undo.is_empty());
    }

    #[test]
    fn delete_returns_entry_and_undo_restores() {
        let mut h = History::default();
        h.add_text("a".into(), None, &[]);
        h.add_text("b".into(), None, &[]);
        let removed = h.delete(&hash_hex(b"b")).unwrap();
        assert_eq!(h.total(), 1);
        h.restore(removed);
        assert_eq!(h.display()[0].text, "b");
    }

    #[test]
    fn prune_drops_old_unpinned_keeps_pinned() {
        let mut h = History::default();
        h.add_text("old".into(), None, &[]);
        h.entries[0].ts = 1;
        h.add_text("pinned-old".into(), None, &[]);
        h.entries[0].ts = 1;
        h.toggle_pin(&hash_hex(b"pinned-old"));
        h.add_text("fresh".into(), None, &[]);
        h.prune(1);
        let texts: Vec<String> = h.display().into_iter().map(|e| e.text).collect();
        assert!(texts.contains(&"fresh".to_string()));
        assert!(texts.contains(&"pinned-old".to_string()));
        assert!(!texts.contains(&"old".to_string()));
    }

    #[test]
    fn write_private_sets_owner_only_perms() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TestDir::new();
        let file = dir.0.join("probe.json");
        write_private(&file, b"{}").unwrap();
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(&dir.0).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }

    #[test]
    fn image_path_rejects_traversal() {
        let dir = std::path::Path::new("/tmp");
        assert!(image_path(dir, Some("abc.png")).is_some());
        assert!(image_path(dir, Some("../evil.png")).is_none());
        assert!(image_path(dir, Some("sub/abc.png")).is_none());
        assert!(image_path(dir, Some("..")).is_none());
        assert!(image_path(dir, Some("")).is_none());
    }

    #[test]
    fn add_text_stores_html_alternative() {
        let mut h = History::default();
        assert!(h.add_text("body".into(), Some("<b>body</b>".into()), &[]));
        assert_eq!(h.entries[0].html.as_deref(), Some("<b>body</b>"));
    }

    #[test]
    fn entries_without_html_roundtrip_from_old_schema() {
        let dir = TestDir::new();
        let entry = r#"{"text":"hi","kind":"text","pinned":true}"#;
        for json in [format!("[{entry}]"), format!(r#"{{"entries":[{entry}]}}"#)] {
            write_private(&dir.0.join("history.json"), json.as_bytes()).unwrap();
            let history = History::load(&dir.0);
            let entry = history.get(&hash_hex(b"hi")).unwrap();
            assert_eq!(entry.text, "hi");
            assert!(entry.pinned);
            assert!(entry.html.is_none());
            assert!(entry.ts > 0);
            history.save(&[]);
            drop(history);
            assert_eq!(History::load(&dir.0).pinned_count(), 1);
        }
    }

    #[test]
    fn saved_history_reloads_pins_html_and_images() {
        let dir = TestDir::new();
        let mut history = History::load(&dir.0);
        assert!(history.add_text("body".into(), Some("<b>body</b>".into()), &[]));
        history.toggle_pin(&hash_hex(b"body"));
        assert!(history.add_image(b"image bytes", "png"));
        history.save(&[]);
        drop(history);

        let history = History::load(&dir.0);
        assert_eq!(history.total(), 2);
        assert_eq!(history.pinned_count(), 1);
        assert_eq!(history.display()[0].html.as_deref(), Some("<b>body</b>"));
        let image = history.get(&hash_hex(b"image bytes")).unwrap();
        let payload = image_path(&dir.0, image.image.as_deref()).unwrap();
        assert_eq!(fs::read(payload).unwrap(), b"image bytes");
    }

    #[test]
    fn clear_trim_and_expiry_keep_only_referenced_images() {
        let dir = TestDir::new();
        let mut history = History::load(&dir.0);
        let images = dir.0.join("images");
        let path = |bytes| images.join(format!("{}.png", hash_hex(bytes)));
        for bytes in [b"pinned".as_slice(), b"old", b"trimmed", b"undo", b"clear"] {
            assert!(history.add_image(bytes, "png"));
        }
        history.toggle_pin(&hash_hex(b"pinned"));
        history
            .entries
            .iter_mut()
            .find(|e| e.id == hash_hex(b"old"))
            .unwrap()
            .ts = 1;
        let deleted = history.delete(&hash_hex(b"undo")).unwrap();
        history.save(std::slice::from_ref(&deleted));
        assert!(history.apply_limits(1, 1));
        history.save(std::slice::from_ref(&deleted));
        assert!(!path(b"old").exists());
        assert!(!path(b"trimmed").exists());
        assert!(path(b"clear").exists());

        history.clear();
        history.save(std::slice::from_ref(&deleted));
        assert!(!path(b"clear").exists());
        assert!(path(b"pinned").is_file());
        history.restore(deleted);
        history.save(&[]);
        assert!(path(b"undo").is_file());

        // A deleted entry outside the Undo window has no live reference.
        assert!(history.delete(&hash_hex(b"undo")).is_some());
        history.save(&[]);
        assert!(!path(b"undo").exists());
    }

    #[test]
    fn startup_cleans_orphans_only_after_loading_a_valid_snapshot() {
        let dir = TestDir::new();
        let images = dir.0.join("images");
        let orphan = images.join("0123456789abcdef.png");
        let unrelated = images.join("notes.png");
        ensure_private_dir(&images).unwrap();
        write_private(&orphan, b"orphan").unwrap();
        write_private(&unrelated, b"notes").unwrap();
        let snapshot = dir.0.join("history.json");
        write_private(&snapshot, b"invalid JSON").unwrap();

        let mut history = History::load(&dir.0);
        assert!(history.add_text("new".into(), None, &[]));
        history.save(&[]);
        assert_eq!(fs::read(&snapshot).unwrap(), b"invalid JSON");
        assert!(orphan.is_file());

        write_private(&snapshot, b"[]").unwrap();
        let _history = History::load(&dir.0);
        assert!(!orphan.exists());
        assert!(unrelated.is_file());
    }

    #[test]
    fn failed_save_and_competing_instance_do_not_remove_saved_images() {
        let dir = TestDir::new();
        let mut history = History::load(&dir.0);
        assert!(history.add_image(b"image bytes", "png"));
        history.save(&[]);
        let entry = history.get(&hash_hex(b"image bytes")).unwrap();
        let payload = image_path(&dir.0, entry.image.as_deref()).unwrap();
        let snapshot = fs::read(dir.0.join("history.json")).unwrap();

        let mut secondary = History::load(&dir.0);
        assert_eq!(secondary.total(), 1);
        secondary.clear();
        secondary.save(&[]);
        assert!(payload.is_file());

        let tmp = dir.0.join("history.json.tmp");
        ensure_private_dir(&tmp).unwrap();
        history.clear();
        history.save(&[]);
        assert_eq!(fs::read(dir.0.join("history.json")).unwrap(), snapshot);
        assert!(payload.is_file());

        fs::remove_dir(&tmp).unwrap();
        history.save(&[]);
        assert!(!payload.exists());
    }

    #[test]
    fn snippets_survive_cleanup_and_reload() {
        let d = TestDir::new();
        let mut h = History::load(&d.0);
        assert!(h.snippet(None, "example", "dummy", String::from("alpha")));
        assert!(!h.snippet(None, "example", "duplicate", "b".into()));
        h.clear();
        h.trim(0);
        assert!(h.save(&[]));
        drop(h);
        let h = History::load(&d.0);
        assert_eq!(h.display()[0].tags, "dummy");
    }
    #[test]
    fn extra_image_limits_protect_text_pins_and_expire_undo() {
        let dir = TestDir::new();
        let mut h = History::load(&dir.0);
        h.add_text("dummy".into(), None, &[]);
        for data in [b"a", b"b", b"c"] {
            assert!(h.add_image(data, "png"));
        }
        h.toggle_pin(&hash_hex(b"a"));
        assert!(h.image_limits(0, 1));
        assert_eq!(h.total(), 3);
        let mut undo = vec![h.delete(&hash_hex(b"c")).unwrap()];
        undo[0].ts = 1;
        assert!(History::prune_image_undo(&mut undo, 1));
        assert!(undo.is_empty());
        assert!(h.save(&undo));
        assert_eq!(h.usage(), (5, 1));
    }
    #[test]
    fn corrupt_snapshot_is_never_replaced() {
        let d = TestDir::new();
        let p = d.0.join("history.json");
        write_private(&p, b"[broken").unwrap();
        let h = History::load(&d.0);
        h.save(&[]);
        assert_eq!(std::fs::read(p).unwrap(), b"[broken");
    }
    #[test]
    #[ignore = "manual 10k measurement"]
    fn scale_10k() {
        let d = TestDir::new();
        let mut h = History::load(&d.0);
        h.add_text("dummy".into(), None, &[]);
        let sample = h.entries[0].clone();
        h.entries = (0..10000)
            .map(|n| Entry {
                id: n.to_string(),
                text: format!("dummy {n} {}", "x".repeat(120)),
                ..sample.clone()
            })
            .collect();
        let t = std::time::Instant::now();
        assert!(h.save(&[]));
        let save = t.elapsed();
        drop(h);
        let t = std::time::Instant::now();
        let h = History::load(&d.0);
        let load = t.elapsed();
        assert_eq!(h.total(), 10000);
        let t = std::time::Instant::now();
        let n = h
            .ordered()
            .filter(|e| crate::search::matches(e, "absent"))
            .count();
        assert_eq!(n, 0);
        let cold = t.elapsed();
        let t = std::time::Instant::now();
        for _ in 0..20 {
            std::hint::black_box(
                h.ordered()
                    .filter(|e| crate::search::matches(e, "absent"))
                    .count(),
            );
        }
        eprintln!(
            "save {save:?}, load {load:?}, cold {cold:?}, warm {:?}",
            t.elapsed() / 20
        );
    }
}
