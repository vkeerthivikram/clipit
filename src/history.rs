use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Skip clipboard contents bigger than this (bytes).
pub const MAX_ENTRY_BYTES: usize = 100_000;
/// Skip images bigger than this (bytes).
pub const MAX_IMAGE_BYTES: usize = 4_000_000;
const MAX_TEMPORARY_IMAGE_BYTES: usize = 32_000_000;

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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UndoError {
    SnippetConflict,
    ImageLimit,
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

impl Entry {
    fn image_bytes(&self, dir: Option<&Path>) -> u64 {
        if let Some(bytes) = &self.memory_image {
            return bytes.len() as u64;
        }
        dir.and_then(|dir| image_path(dir, self.image.as_deref()))
            .and_then(|path| path.metadata().ok())
            .map_or(0, |meta| meta.len())
    }
}

/// Clipboard history, stored newest-first. Pinned entries are shown first.
#[derive(Default)]
pub struct History {
    entries: Vec<Entry>,
    storage: Option<Storage>,
}

struct Storage {
    dir: PathBuf,
    // Only noncanonical payloads explicitly referenced by a valid snapshot.
    legacy_images: HashMap<String, fs::Metadata>,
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
            legacy_images: HashMap::new(),
            _lock: lock,
        })
    }

    fn owns_image(&self, name: &str, file: &fs::DirEntry) -> io::Result<bool> {
        if clipit_image_id(name.strip_suffix(".tmp").unwrap_or(name)).is_some() {
            return Ok(true);
        }
        let Some(original) = self.legacy_images.get(name) else {
            return Ok(false);
        };
        // A different file may have reused a retired legacy name.
        let current = file.metadata()?;
        Ok(original.dev() == current.dev()
            && original.ino() == current.ino()
            && original.ctime() == current.ctime()
            && original.ctime_nsec() == current.ctime_nsec())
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
        let mut storage = match Storage::open(dir) {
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
        let empty_text_id = hash_hex(b"");
        entries.retain_mut(|e| {
            if e.ts == 0 {
                e.ts = now;
            }
            if e.kind == Kind::Image {
                let Some(name) = e.image.as_deref() else {
                    return false;
                };
                let Some(path) = image_path(dir, Some(name)).filter(|p| p.is_file()) else {
                    return false;
                };
                let canonical = clipit_image_id(name);
                if canonical.is_none()
                    && image_stem(name).is_some()
                    && let Some(storage) = &mut storage
                    && let Ok(meta) = path.symlink_metadata()
                    && meta.is_file()
                {
                    storage.legacy_images.insert(name.to_owned(), meta);
                }
                // Older migrations hashed every image's empty text. Recover the
                // original content ID from the filename or the legacy payload.
                if e.id.is_empty() || e.id == empty_text_id {
                    e.id = canonical
                        .map(str::to_ascii_lowercase)
                        .or_else(|| read_image(&path).map(|bytes| hash_hex(&bytes)))
                        .unwrap_or_else(|| format!("image-{name}"));
                }
            } else if e.id.is_empty() {
                e.id = hash_hex(e.text.as_bytes());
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
        let json = serde_json::to_vec(entries).map_err(io::Error::from)?;
        write_atomic(&storage.dir.join("history.json"), &json)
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
                && !retained.contains(name)
                && storage.owns_image(name, &file)?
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

    /// A duplicate replaces its existing payload. Pinned images still count.
    fn fits_temporary_images(&self, id: &str, len: usize) -> bool {
        let used: usize = self
            .entries
            .iter()
            .filter(|e| e.id != id)
            .filter_map(|e| e.memory_image.as_ref())
            .map(|b| b.len())
            .sum();
        used + len <= MAX_TEMPORARY_IMAGE_BYTES
    }

    /// A temporary session cannot obtain a storage handle.
    pub fn add_volatile_image(&mut self, bytes: Vec<u8>) -> bool {
        if self.storage.is_some() || bytes.len() > MAX_IMAGE_BYTES {
            return false;
        }
        let id = hash_hex(&bytes);
        if !self.fits_temporary_images(&id, bytes.len()) {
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
        if bytes.len() > MAX_IMAGE_BYTES {
            return false;
        }
        let id = hash_hex(bytes);
        let dir = storage.dir.join("images");
        if let Err(why) = ensure_private_dir(&dir) {
            eprintln!("clipit: cannot create image dir: {why}");
            return false;
        }
        let file = format!("{id}.{ext}");
        let target = dir.join(&file);
        if read_image(&target).as_deref() != Some(bytes)
            && let Err(why) = write_atomic(&target, bytes)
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

    /// Commit a snippet and keep the previous history intact if the write fails.
    pub fn save_snippet(
        &mut self,
        old: Option<&str>,
        name: &str,
        tags: &str,
        text: String,
    ) -> bool {
        let Some(storage) = &self.storage else {
            return false;
        };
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
        let previous = old.and_then(|key| {
            self.entries
                .iter()
                .position(|entry| entry.id == key && !entry.name.is_empty())
        });
        if self
            .entries
            .iter()
            .enumerate()
            .any(|(index, entry)| entry.id == id && Some(index) != previous)
        {
            return false;
        }
        let previous = previous.map(|index| (index, self.entries.remove(index)));
        let snippet = Entry {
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
        };
        self.entries.insert(0, snippet);
        // A snippet never changes image references. Only snapshot failure
        // should roll back the edit, never a later image cleanup failure.
        if let Err(why) = Self::write_snapshot(storage, &self.entries) {
            self.entries.remove(0);
            if let Some((index, entry)) = previous {
                self.entries.insert(index, entry);
            }
            eprintln!("clipit: cannot save snippet: {why}");
            return false;
        }
        true
    }

    pub fn delete(&mut self, id: &str) -> Option<Entry> {
        let pos = self.entries.iter().position(|e| e.id == id)?;
        Some(self.entries.remove(pos))
    }

    /// Check before consuming the deletion so a blocked Undo can be retried.
    pub fn undo_delete(&mut self, undo: &mut Vec<Entry>) -> Result<bool, UndoError> {
        let Some(entry) = undo.last() else {
            return Ok(false);
        };
        if !entry.name.is_empty() && self.get(&entry.id).is_some() {
            return Err(UndoError::SnippetConflict);
        }
        if let Some(bytes) = &entry.memory_image
            && !self.fits_temporary_images(&entry.id, bytes.len())
        {
            return Err(UndoError::ImageLimit);
        }
        if let Some(entry) = undo.pop() {
            self.restore(entry);
        }
        Ok(true)
    }

    /// Promote a live copy or restore a deleted one. If a clip was recaptured
    /// after deletion, keep its newer rich text, timestamp and pin state.
    pub fn restore(&mut self, entry: Entry) {
        let current = self.delete(&entry.id).unwrap_or(entry);
        self.entries.insert(0, current);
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

    /// Deleted entries have the same expiry and pin exemptions as active ones.
    pub fn prune_undo(undo: &mut Vec<Entry>, expire_days: u64) -> bool {
        if expire_days == 0 {
            return false;
        }
        let cutoff = now_secs().saturating_sub(expire_days.saturating_mul(86_400));
        let before = undo.len();
        undo.retain(|entry| entry.pinned || entry.ts > cutoff);
        undo.len() != before
    }

    /// Whether applying the limits changed the entries that need to be saved.
    pub fn apply_limits(
        &mut self,
        expire_days: u64,
        history_size: usize,
        image_days: u64,
        image_count: usize,
    ) -> bool {
        let previous_size = self.entries.len();
        self.prune(expire_days);
        self.image_limits(image_days, image_count);
        self.trim(history_size);
        self.entries.len() != previous_size
    }

    pub fn prune_image_undo(undo: &mut Vec<Entry>, days: u64) -> bool {
        if days == 0 {
            return false;
        }
        let before = undo.len();
        let cutoff = now_secs().saturating_sub(days.saturating_mul(86400));
        undo.retain(|e| e.kind != Kind::Image || e.pinned || e.ts > cutoff);
        undo.len() != before
    }
    /// Text and image payload bytes, excluding saved exports.
    pub fn usage(&self) -> (u64, u64) {
        let mut text = 0;
        let mut images = 0;
        let dir = self.storage.as_ref().map(|s| s.dir.as_path());
        for e in &self.entries {
            text += (e.text.len() + e.html.as_ref().map_or(0, String::len)) as u64;
            images += e.image_bytes(dir);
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
        let dir = self.storage.as_ref().map(|s| s.dir.as_path());
        self.entries.retain(|e| {
            if e.pinned {
                return true;
            }
            if recent {
                return e.ts < cutoff;
            }
            e.image_bytes(dir) <= 1_000_000
                && e.text.len() + e.html.as_ref().map_or(0, String::len) <= 80_000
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

    #[cfg(test)]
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

fn image_stem(name: &str) -> Option<&str> {
    let (stem, ext) = name.rsplit_once('.')?;
    matches!(ext, "png" | "jpg" | "gif" | "webp" | "bmp").then_some(stem)
}

pub(crate) fn clipit_image_id(name: &str) -> Option<&str> {
    image_stem(name).filter(|stem| stem.len() == 16 && stem.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn read_image(path: &Path) -> Option<Vec<u8>> {
    if !path.symlink_metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    File::open(path)
        .ok()?
        .take(MAX_IMAGE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (!bytes.is_empty() && bytes.len() <= MAX_IMAGE_BYTES).then_some(bytes)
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

/// Only the storage lock holder writes these sibling files. Discard any
/// interrupted write before creating a fresh owner-only temporary file.
fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = path.with_added_extension("tmp");
    if let Err(why) = fs::remove_file(&tmp)
        && why.kind() != io::ErrorKind::NotFound
    {
        return Err(why);
    }
    let result = write_private(&tmp, bytes).and_then(|()| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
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
pub(crate) mod test_support {
    use super::*;
    use std::os::unix::fs::DirBuilderExt;
    use std::sync::atomic::{AtomicUsize, Ordering};

    pub(crate) struct TestDir(pub(crate) PathBuf);

    impl TestDir {
        pub(crate) fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "clipit-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::TestDir;
    use super::*;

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
    fn undo_keeps_aged_pinned_snippets_and_images_under_both_expiry_rules() {
        let dir = TestDir::new();
        let mut h = History::load(&dir.0);
        assert!(h.save_snippet(None, "Saved", "", "body".into()));
        let snippet = h.entries[0].id.clone();
        assert!(h.add_image(b"pinned", "png"));
        let image = hash_hex(b"pinned");
        h.toggle_pin(&image);
        let mut undo = vec![h.delete(&snippet).unwrap(), h.delete(&image).unwrap()];
        for entry in &mut undo {
            entry.ts = 1;
        }
        assert!(!History::prune_image_undo(&mut undo, 1));
        assert!(!History::prune_undo(&mut undo, 1));
        assert!(h.save(&undo));
        assert_eq!(h.undo_delete(&mut undo), Ok(true));
        assert_eq!(h.undo_delete(&mut undo), Ok(true));
        assert_eq!(h.pinned_count(), 2);
        assert_eq!(h.get(&snippet).unwrap().name, "Saved");
        let path = image_path(&dir.0, h.get(&image).unwrap().image.as_deref()).unwrap();
        assert_eq!(fs::read(path).unwrap(), b"pinned");
    }

    #[test]
    fn delete_returns_entry_and_undo_restores() {
        let mut h = History::default();
        h.add_text("a".into(), None, &[]);
        h.add_text("b".into(), None, &[]);
        let mut undo = vec![h.delete(&hash_hex(b"b")).unwrap()];
        assert_eq!(h.total(), 1);
        assert_eq!(h.undo_delete(&mut undo), Ok(true));
        assert_eq!(h.display()[0].text, "b");
        assert_eq!(h.undo_delete(&mut undo), Ok(false));
    }

    #[test]
    fn undo_preserves_newer_html_for_recaptured_text() {
        let mut h = History::default();
        h.add_text("same".into(), Some("old".into()), &[]);
        let id = hash_hex(b"same");
        let mut undo = vec![h.delete(&id).unwrap()];
        h.add_text("same".into(), Some("new".into()), &[]);
        h.toggle_pin(&id);
        assert_eq!(h.undo_delete(&mut undo), Ok(true));
        assert_eq!(h.total(), 1);
        let entry = h.get(&id).unwrap();
        assert!(entry.pinned);
        assert_eq!(entry.html.as_deref(), Some("new"));
    }

    #[test]
    fn undo_preserves_replacement_snippet_and_retries_after_rename() {
        let dir = TestDir::new();
        let mut h = History::load(&dir.0);
        assert!(h.save_snippet(None, "A", "first", "old".into()));
        let id = h.entries[0].id.clone();
        let mut undo = vec![h.delete(&id).unwrap()];
        assert!(h.save_snippet(None, "A", "second", "new".into()));
        assert_eq!(h.undo_delete(&mut undo), Err(UndoError::SnippetConflict));
        assert_eq!(h.get(&id).unwrap().text, "new");
        assert_eq!(undo.len(), 1);
        assert!(h.save_snippet(Some(&id), "B", "second", "new".into()));
        assert_eq!(h.undo_delete(&mut undo), Ok(true));
        assert!(undo.is_empty());
        assert!(h.save(&undo));
        drop(h);
        let h = History::load(&dir.0);
        assert_eq!(h.get(&id).unwrap().text, "old");
        assert!(h.entries.iter().any(|e| e.name == "B" && e.text == "new"));
    }

    #[test]
    fn undo_and_capture_share_the_temporary_image_budget() {
        let mut h = History::default();
        for i in 0..8 {
            assert!(h.add_volatile_image(vec![i; MAX_IMAGE_BYTES]));
        }
        assert_eq!(h.usage().1, 32_000_000);
        assert!(h.add_volatile_image(vec![7; MAX_IMAGE_BYTES]));
        assert!(!h.add_volatile_image(vec![8]));
        let id = h.entries[0].id.clone();
        let mut undo = vec![h.delete(&id).unwrap()];
        assert!(h.add_volatile_image(vec![8]));
        assert_eq!(h.undo_delete(&mut undo), Err(UndoError::ImageLimit));
        assert_eq!(h.usage().1, 28_000_001);
        assert_eq!(undo.len(), 1);
        h.delete(&hash_hex(&[8])).unwrap();
        assert_eq!(h.undo_delete(&mut undo), Ok(true));
        assert_eq!(h.usage().1, 32_000_000);
        assert!(undo.is_empty());
    }

    #[test]
    fn large_cleanup_counts_memory_and_file_images_and_keeps_pins() {
        let dir = TestDir::new();
        for mut h in [History::default(), History::load(&dir.0)] {
            for size in [1_000_000, 1_000_001, 2_000_000] {
                let bytes = vec![0; size];
                if h.storage.is_some() {
                    assert!(h.add_image(&bytes, "png"));
                } else {
                    assert!(h.add_volatile_image(bytes));
                }
            }
            let pinned = h.entries[0].id.clone();
            h.toggle_pin(&pinned);
            h.clean(false);
            assert_eq!(h.total(), 2);
            assert!(h.get(&pinned).unwrap().pinned);
            assert_eq!(h.usage().1, 3_000_000);
        }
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
    fn legacy_image_ids_preserve_independent_pins_and_dedupe() {
        let dir = TestDir::new();
        let images = dir.0.join("images");
        ensure_private_dir(&images).unwrap();
        let first = hash_hex(b"one");
        let second = hash_hex(b"two");
        let file = format!("{first}.png");
        write_private(&images.join(&file), b"one").unwrap();
        write_private(&images.join("legacy.png"), b"two").unwrap();
        let json = serde_json::json!({"entries": [
            {"kind":"image", "image":file, "text":"", "pinned":false},
            {"kind":"image", "image":"legacy.png", "text":"", "pinned":false, "id":hash_hex(b"")}
        ]});
        write_private(&dir.0.join("history.json"), json.to_string().as_bytes()).unwrap();
        let mut h = History::load(&dir.0);
        assert_eq!(h.get(&first).unwrap().image.as_ref(), Some(&file));
        assert_eq!(h.get(&second).unwrap().image.as_deref(), Some("legacy.png"));
        h.toggle_pin(&second);
        assert!(h.add_image(b"two", "png"));
        assert_eq!(h.total(), 2);
        assert!(!h.get(&first).unwrap().pinned);
        assert!(h.get(&second).unwrap().pinned);
        assert!(h.save(&[]));
        assert!(!images.join("legacy.png").exists());
        assert_eq!(
            fs::read(images.join(format!("{second}.png"))).unwrap(),
            b"two"
        );
        // A new, unrelated file can reuse the retired legacy name.
        write_private(&images.join("legacy.png"), b"unrelated").unwrap();
        h.purge(&mut Vec::new()).unwrap();
        assert_eq!(fs::read(images.join("legacy.png")).unwrap(), b"unrelated");
    }

    #[test]
    fn legacy_cleanup_requires_a_committed_snapshot_and_respects_undo() {
        let dir = TestDir::new();
        let images = dir.0.join("images");
        ensure_private_dir(&images).unwrap();
        let legacy = images.join("legacy.png");
        let notes = images.join("notes.png");
        write_private(&legacy, b"payload").unwrap();
        write_private(&notes, b"unrelated").unwrap();
        let json = br#"[{"kind":"image","image":"legacy.png","text":"","pinned":false}]"#;
        write_private(&dir.0.join("history.json"), json).unwrap();
        let mut h = History::load(&dir.0);
        let mut secondary = History::load(&dir.0);
        assert!(secondary.purge(&mut Vec::new()).is_err());
        let mut undo = vec![h.delete(&hash_hex(b"payload")).unwrap()];
        assert!(h.save(&undo));
        assert!(legacy.is_file());
        let tmp = dir.0.join("history.json.tmp");
        ensure_private_dir(&tmp).unwrap();
        assert!(h.purge(&mut undo).is_err());
        assert_eq!(undo.len(), 1);
        assert!(legacy.is_file());
        fs::remove_dir(&tmp).unwrap();
        h.purge(&mut undo).unwrap();
        assert!(undo.is_empty());
        assert!(!legacy.exists());
        assert_eq!(fs::read(notes).unwrap(), b"unrelated");
    }

    #[test]
    fn image_retry_replaces_truncated_payload_only_after_successful_write() {
        let dir = TestDir::new();
        let mut h = History::load(&dir.0);
        let images = dir.0.join("images");
        ensure_private_dir(&images).unwrap();
        let bytes = b"complete";
        let target = images.join(format!("{}.png", hash_hex(bytes)));
        let tmp = target.with_added_extension("tmp");
        write_private(&target, b"com").unwrap();
        ensure_private_dir(&tmp).unwrap();
        assert!(!h.add_image(bytes, "png"));
        assert_eq!(h.total(), 0);
        assert_eq!(fs::read(&target).unwrap(), b"com");
        fs::remove_dir(&tmp).unwrap();
        assert!(h.add_image(bytes, "png"));
        assert_eq!(fs::read(&target).unwrap(), bytes);
        assert!(!tmp.exists());
        write_private(&target, b"corrupt!").unwrap();
        assert!(h.add_image(bytes, "png"));
        assert_eq!(fs::read(&target).unwrap(), bytes);
        assert_eq!(h.total(), 1);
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
        assert!(history.apply_limits(1, 1, 0, 0));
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
        let interrupted = orphan.with_added_extension("tmp");
        let unrelated = images.join("notes.png");
        ensure_private_dir(&images).unwrap();
        write_private(&orphan, b"orphan").unwrap();
        write_private(&interrupted, b"partial").unwrap();
        write_private(&unrelated, b"notes").unwrap();
        let snapshot = dir.0.join("history.json");
        write_private(&snapshot, b"invalid JSON").unwrap();

        let mut history = History::load(&dir.0);
        assert!(history.add_text("new".into(), None, &[]));
        history.save(&[]);
        assert_eq!(fs::read(&snapshot).unwrap(), b"invalid JSON");
        assert!(orphan.is_file());
        assert!(interrupted.is_file());

        write_private(&snapshot, b"[]").unwrap();
        let _history = History::load(&dir.0);
        assert!(!orphan.exists());
        assert!(!interrupted.exists());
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
        assert!(history.writable());
        assert!(!secondary.writable());
        assert!(!secondary.save_snippet(None, "other", "", "dummy".into()));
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
        assert!(h.save_snippet(None, "example", "dummy", String::from("alpha")));
        assert!(!h.save_snippet(None, "example", "duplicate", "b".into()));
        h.clear();
        h.trim(0);
        assert!(h.save(&[]));
        drop(h);
        let h = History::load(&d.0);
        assert_eq!(h.display()[0].tags, "dummy");
    }

    #[test]
    fn failed_snippet_creation_can_be_retried() {
        check_snippet_retry(None, "new");
    }

    #[test]
    fn failed_snippet_edit_can_be_retried() {
        check_snippet_retry(Some("original"), "original");
    }

    #[test]
    fn failed_snippet_rename_can_be_retried() {
        check_snippet_retry(Some("original"), "renamed");
    }

    fn check_snippet_retry(old_name: Option<&str>, new_name: &str) {
        let dir = TestDir::new();
        let mut h = History::load(&dir.0);
        let old_id = old_name.map(|name| {
            assert!(h.save_snippet(None, name, "first", "before".into()));
            h.entries[0].id.clone()
        });
        // Keep a newer clip in front so a rollback must preserve the original order.
        assert!(h.add_text("unrelated".into(), None, &[]));
        assert!(h.save(&[]));
        let path = dir.0.join("history.json");
        let before = fs::read(&path).unwrap();
        let tmp = dir.0.join("history.json.tmp");
        fs::create_dir(&tmp).unwrap();
        let save = |history: &mut History| {
            history.save_snippet(old_id.as_deref(), new_name, "second", "after".into())
        };
        assert!(!save(&mut h));
        assert_eq!(serde_json::to_vec(&h.entries).unwrap(), before);
        assert_eq!(fs::read(&path).unwrap(), before);
        fs::remove_dir(tmp).unwrap();
        assert!(save(&mut h));
        drop(h);
        let h = History::load(&dir.0);
        assert_eq!(h.total(), 2);
        assert_eq!(h.entries[0].name, new_name);
        assert_eq!(h.entries[0].text, "after");
        assert_eq!(h.entries[0].tags, "second");
        assert_eq!(h.entries[1].text, "unrelated");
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
