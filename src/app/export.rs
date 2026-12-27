use crate::history::{
    History, Kind, MAX_IMAGE_BYTES, clipit_image_id, data_dir, ensure_private_dir, hash_hex,
    image_path, write_private,
};
use rustix::fs::{CWD, RenameFlags, renameat_with};
use std::fs;
use std::io::{self, Read};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) fn export_history(history: &History) -> String {
    let base = std::env::var_os("XDG_DOCUMENTS_DIR").map_or_else(
        || {
            let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
            let docs = home.join("Documents");
            if docs.is_dir() { docs } else { home }
        },
        PathBuf::from,
    );
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    match export_to(history, &data_dir(), &base, ts) {
        Ok(dir) => crate::fl!("exported-to", path = dir.display().to_string()),
        Err(why) => crate::fl!("export-failed", error = why.to_string()),
    }
}

fn export_to(history: &History, source: &Path, base: &Path, ts: u64) -> io::Result<PathBuf> {
    publish(base, ts, |stage| write_export(history, source, stage))
}

fn publish(
    base: &Path,
    ts: u64,
    write: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<PathBuf> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(base)?;
    let pid = std::process::id();
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let stage = base.join(format!(".clipit-export-{ts}-{pid}-{n}.tmp"));
    fs::DirBuilder::new().mode(0o700).create(&stage)?;
    // Only publish complete exports. A concurrent export or an existing
    // folder (even an empty one) must never be replaced.
    let result = write(&stage).and_then(|()| {
        let mut dir = base.join(format!("clipit-export-{ts}"));
        let mut suffix = 0_u64;
        loop {
            match renameat_with(CWD, &stage, CWD, &dir, RenameFlags::NOREPLACE) {
                Ok(()) => return Ok(dir),
                Err(rustix::io::Errno::EXIST) => {
                    suffix += 1;
                    dir = base.join(format!("clipit-export-{ts}-{suffix}"));
                }
                Err(error) => return Err(error.into()),
            }
        }
    });
    if result.is_err() {
        fs::remove_dir_all(&stage)?;
    }
    result
}

fn write_export(history: &History, source: &Path, dir: &Path) -> io::Result<()> {
    let images = dir.join("images");
    ensure_private_dir(&images)?;
    let entries = history.display();
    for entry in &entries {
        if entry.kind == Kind::Text && entry.image.is_none() {
            continue;
        }
        let file = entry.image.as_deref().ok_or(io::ErrorKind::InvalidData)?;
        let src = image_path(source, Some(file)).ok_or(io::ErrorKind::InvalidData)?;
        if !source.join("images").symlink_metadata()?.is_dir() || !src.symlink_metadata()?.is_file()
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut bytes = Vec::new();
        fs::File::open(src)?
            .take(MAX_IMAGE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.is_empty()
            || bytes.len() > MAX_IMAGE_BYTES
            || clipit_image_id(file).is_some_and(|id| !id.eq_ignore_ascii_case(&hash_hex(&bytes)))
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        write_private(&images.join(file), &bytes)?;
    }
    // A manifest is only valid once all referenced images have been copied.
    let json = serde_json::to_vec_pretty(&entries).map_err(io::Error::from)?;
    write_private(&dir.join("history.json"), &json)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::test_support::TestDir;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn same_second_exports_are_independent_and_private() {
        let source = TestDir::new();
        let base = TestDir::new();
        let mut history = History::load(&source.0);
        assert!(history.add_image(b"dummy image", "png"));
        let first = export_to(&history, &source.0, &base.0, 42).unwrap();
        let image = image_path(&first, history.at(0).unwrap().image.as_deref()).unwrap();
        assert!(history.add_text("dummy text".into(), None, &[]));
        let second = export_to(&history, &source.0, &base.0, 42).unwrap();
        assert_ne!(first, second);
        assert_eq!(fs::read(&image).unwrap(), b"dummy image");
        for (path, mode) in [
            (&first, 0o700),
            (&first.join("images"), 0o700),
            (&first.join("history.json"), 0o600),
            (&image, 0o600),
        ] {
            assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, mode);
        }
        assert_eq!(History::load(&first).total(), 1);
        assert_eq!(History::load(&second).total(), 2);
    }

    #[test]
    fn missing_or_oversized_image_removes_only_the_partial_export() {
        let source = TestDir::new();
        let base = TestDir::new();
        let mut history = History::load(&source.0);
        assert!(history.add_image(b"first", "png"));
        let image = image_path(&source.0, history.at(0).unwrap().image.as_deref()).unwrap();
        assert!(history.add_image(b"second", "png"));
        let good = export_to(&history, &source.0, &base.0, 42).unwrap();
        fs::remove_file(&image).unwrap();
        assert_eq!(
            export_to(&history, &source.0, &base.0, 42)
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
        write_private(&image, &vec![0; MAX_IMAGE_BYTES + 1]).unwrap();
        assert_eq!(
            export_to(&history, &source.0, &base.0, 42)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(fs::read_dir(&base.0).unwrap().count(), 1);
        assert_eq!(History::load(&good).total(), 2);
    }

    #[test]
    fn failed_image_write_does_not_create_manifest() {
        let source = TestDir::new();
        let dest = TestDir::new();
        let mut history = History::load(&source.0);
        assert!(history.add_image(b"dummy", "png"));
        let target = image_path(&dest.0, history.at(0).unwrap().image.as_deref()).unwrap();
        ensure_private_dir(&target).unwrap();
        assert!(write_export(&history, &source.0, &dest.0).is_err());
        assert!(!dest.0.join("history.json").exists());
    }

    #[test]
    fn interrupted_export_never_publishes_a_partial_manifest() {
        let base = TestDir::new();
        let target = base.0.join("clipit-export-42");
        let result = publish(&base.0, 42, |stage| {
            write_private(&stage.join("history.json"), b"[")?;
            assert!(!target.exists());
            Err(io::ErrorKind::Interrupted.into())
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert_eq!(fs::read_dir(&base.0).unwrap().count(), 0);
        ensure_private_dir(&target).unwrap();
        let dir = publish(&base.0, 42, |stage| {
            write_private(&stage.join("history.json"), b"[]")
        })
        .unwrap();
        assert_ne!(dir, target);
        assert_eq!(fs::read_dir(&target).unwrap().count(), 0);
    }

    #[test]
    fn review_changed_image_cannot_be_exported_as_the_original() {
        let source = TestDir::new();
        let base = TestDir::new();
        let mut h = History::load(&source.0);
        assert!(h.add_image(b"dummy original", "png"));
        let path = image_path(&source.0, h.at(0).unwrap().image.as_deref()).unwrap();
        write_private(&path, b"d").unwrap();
        assert!(export_to(&h, &source.0, &base.0, 11).is_err());
        assert!(base.0.read_dir().unwrap().next().is_none());
    }
}
