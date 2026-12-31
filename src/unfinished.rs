//! Files still being made beside where they will be saved: speech, and the
//! speech recognition model. A job deletes its own when it is stopped or fails,
//! but the app doesn't wait for one held up by a slow server when it closes, so
//! what is left is deleted from here instead.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Every file noted that may still be there.
struct Unfinished(Mutex<Vec<PathBuf>>);

static UNFINISHED: Unfinished = Unfinished(Mutex::new(Vec::new()));

impl Unfinished {
    fn note(&self, path: &Path) {
        let mut paths = self.0.lock().unwrap_or_else(|e| e.into_inner());
        // Finished files have been renamed, and others deleted.
        paths.retain(|p| p.exists());
        paths.push(path.to_owned());
    }

    fn delete(&self) {
        for path in std::mem::take(&mut *self.0.lock().unwrap_or_else(|e| e.into_inner())) {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Remembers a temporary file, which must have a name nothing else will use.
pub fn note(path: &Path) {
    UNFINISHED.note(path);
}

/// Deletes the files noted that weren't finished. Only for when the app closes.
pub fn delete() {
    UNFINISHED.delete();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_unfinished_files_are_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b, saved) = (dir.path().join("a.tmp"), dir.path().join("b.tmp"), dir.path().join("saved.mp3"));
        let unfinished = Unfinished(Mutex::new(Vec::new()));
        for path in [&a, &b] {
            std::fs::write(path, b"x").unwrap();
            unfinished.note(path);
        }
        std::fs::rename(&a, &saved).unwrap();
        unfinished.delete();
        assert!(saved.exists() && !b.exists());
    }
}
