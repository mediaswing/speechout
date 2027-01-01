//! Passing a file to the window that is already open. Choosing "Read aloud" on
//! a file's right-click menu starts `speechout --read <file>`, and a second
//! window would talk over the first.
//!
//! One window holds a lock on a file in the data folder, and looks in a folder
//! there for requests. A program started with a file that can't get the lock
//! leaves a request, then waits for it to be taken. If the window closes
//! instead, which lets go of the lock, the program opens the file itself, so a
//! file is never lost. Other windows keep trying for the lock, to take over
//! when the first closes. Only the user can write in the data folder, and all a
//! request can do is have a file opened or read aloud.

use std::fs::{File, TryLockError};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const LOCK: &str = "window.lock";
const REQUESTS: &str = "files-to-open";
/// Starts the name of a whole request. One still being written has another.
const PREFIX: &str = "request-";
/// How often the window looks for requests.
const LOOK_EVERY: Duration = Duration::from_millis(200);
/// How long a program waits for the window to take its request. The window may
/// still be starting.
const WAIT: Duration = Duration::from_secs(5);
/// An older request was left by a program that was ended while it waited.
const STALE: Duration = Duration::from_secs(10);

/// A file chosen outside the window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// An absolute path.
    pub path: PathBuf,
    /// Whether to read it aloud, rather than only open it.
    pub read: bool,
}

impl Request {
    /// `None` if the name isn't Unicode, which can't be written down the same
    /// way everywhere.
    fn to_text(&self) -> Option<String> {
        Some(format!("{}\n{}", if self.read { "read" } else { "open" }, self.path.to_str()?))
    }

    fn from_text(text: &str) -> Option<Self> {
        let (what, path) = text.split_once('\n')?;
        let read = match what {
            "read" => true,
            "open" => false,
            _ => return None,
        };
        Some(Request { path: PathBuf::from(path), read }).filter(|r| r.path.is_absolute())
    }
}

/// This program's place among the windows that are open.
pub struct Window {
    lock: File,
    requests: PathBuf,
    first: bool,
}

/// `None` if the folder can't be used for this, so each window is on its own.
pub fn window(dir: &Path) -> Option<Window> {
    let open = || -> std::io::Result<Window> {
        let requests = dir.join(REQUESTS);
        std::fs::create_dir_all(&requests)?;
        // Windows can't lock a file that is only open for appending.
        let lock = File::options().read(true).write(true).create(true).truncate(false).open(dir.join(LOCK))?;
        let first = match lock.try_lock() {
            Ok(()) => true,
            Err(TryLockError::WouldBlock) => false,
            Err(TryLockError::Error(e)) => return Err(e),
        };
        Ok(Window { lock, requests, first })
    };
    open().inspect_err(|e| log::warn!("Files can't be passed between windows: {e}")).ok()
}

impl Window {
    /// Whether this is the window that takes requests, which it becomes if no
    /// other is.
    pub fn is_first(&mut self) -> bool {
        self.first = self.first || self.lock.try_lock().is_ok();
        self.first
    }

    /// Passes a file to the window that is open. Returns whether it was taken:
    /// if not, this program should open the file itself.
    pub fn hand_over(&mut self, request: &Request) -> bool {
        self.hand_over_within(request, WAIT)
    }

    fn hand_over_within(&mut self, request: &Request, wait: Duration) -> bool {
        let Some(text) = request.to_text() else { return false };
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        // In order of time, and never the same for two programs.
        let path = self.requests.join(format!("{PREFIX}{now:030}-{}", std::process::id()));
        // Renamed into place, so the window never sees half a request.
        let written = tempfile::NamedTempFile::new_in(&self.requests)
            .and_then(|mut file| file.write_all(text.as_bytes()).map(|()| file))
            .and_then(|file| file.persist(&path).map_err(|e| e.error));
        if let Err(e) = written {
            log::warn!("A file couldn't be passed to the open window: {e}");
            return false;
        }
        let end = Instant::now() + wait;
        while Instant::now() < end {
            if !path.exists() {
                return true;
            }
            // The other window has closed.
            if self.is_first() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        // Taken back, unless the window took it just now.
        std::fs::remove_file(&path).is_err_and(|e| e.kind() == ErrorKind::NotFound)
    }

    /// Calls `open` with each file passed to this window, while it is the first.
    pub fn listen(self, open: impl Fn(Request) + Send + 'static) -> Listening {
        let window = Arc::new(Mutex::new(Some(self)));
        let listening = Listening(window.clone());
        std::thread::spawn(move || {
            loop {
                {
                    // Held until the files are passed on, so that none is
                    // taken once `stop` has returned.
                    let mut window = window.lock().unwrap_or_else(|e| e.into_inner());
                    let Some(window) = window.as_mut() else { return };
                    if window.is_first() {
                        window.take().into_iter().for_each(&open);
                    }
                }
                std::thread::sleep(LOOK_EVERY);
            }
        });
        listening
    }

    /// The requests waiting, oldest first.
    fn take(&self) -> Vec<Request> {
        let Ok(entries) = std::fs::read_dir(&self.requests) else { return Vec::new() };
        let mut paths: Vec<PathBuf> = entries
            .filter_map(|e| Some(e.ok()?.path()))
            .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(PREFIX)))
            .collect();
        paths.sort();
        paths
            .iter()
            .filter_map(|path| {
                let age = std::fs::metadata(path).and_then(|m| m.modified()).ok().and_then(|m| m.elapsed().ok());
                let text = std::fs::read_to_string(path);
                // If it can't be deleted, its program has just taken it back.
                std::fs::remove_file(path).ok()?;
                if age.is_some_and(|age| age > STALE) {
                    return None;
                }
                Request::from_text(&text.ok()?)
            })
            .collect()
    }
}

/// A window listening for files.
pub struct Listening(Arc<Mutex<Option<Window>>>);

impl Listening {
    /// Stops, and lets another window take over, as when this one is closing.
    pub fn stop(&self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open(dir: &Path) -> Window {
        window(dir).expect("files can be locked here")
    }

    fn read(path: PathBuf) -> Request {
        Request { path, read: true }
    }

    #[test]
    fn a_file_goes_to_the_window_already_open() {
        let dir = tempfile::tempdir().unwrap();
        let mut first = open(dir.path());
        assert!(first.is_first());
        let mut second = open(dir.path());
        assert!(!second.is_first());
        let (tx, rx) = std::sync::mpsc::channel();
        let _listening = first.listen(move |request| tx.send(request).unwrap());
        for read in [true, false] {
            let request = Request { path: dir.path().join("--odd name \u{e9}.txt"), read };
            assert!(second.hand_over(&request));
            assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), request);
        }
    }

    #[test]
    fn files_passed_together_all_arrive() {
        let dir = tempfile::tempdir().unwrap();
        let first = open(dir.path());
        let (tx, rx) = std::sync::mpsc::channel();
        let programs: Vec<_> = (0..5)
            .map(|n| {
                let (dir, mut window) = (dir.path().to_owned(), open(dir.path()));
                std::thread::spawn(move || window.hand_over(&read(dir.join(format!("{n}.txt")))))
            })
            .collect();
        let _listening = first.listen(move |request| tx.send(request).unwrap());
        assert!(programs.into_iter().all(|p| p.join().unwrap()));
        let mut names: Vec<_> = rx.try_iter().map(|r| r.path.file_name().unwrap().to_owned()).collect();
        names.sort();
        assert_eq!(names, ["0.txt", "1.txt", "2.txt", "3.txt", "4.txt"]);
    }

    #[test]
    fn a_file_nobody_takes_is_taken_back() {
        let dir = tempfile::tempdir().unwrap();
        let first = open(dir.path());
        assert!(!open(dir.path()).hand_over_within(&read(dir.path().join("a.txt")), Duration::from_millis(100)));
        assert!(first.take().is_empty(), "it would be read twice");
    }

    #[test]
    fn the_next_window_takes_over_when_the_first_closes() {
        let dir = tempfile::tempdir().unwrap();
        let listening = open(dir.path()).listen(|_| panic!("it has closed"));
        let mut second = open(dir.path());
        assert!(!second.is_first());
        listening.stop();
        let started = Instant::now();
        assert!(!second.hand_over(&read(dir.path().join("a.txt"))), "it opens the file itself");
        assert!(started.elapsed() < WAIT, "without waiting for nothing");
        assert!(second.is_first());
        assert!(second.take().is_empty());
    }

    #[test]
    fn old_and_malformed_requests_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let window = open(dir.path());
        let request = window.requests.join("request-1");
        for text in ["read\nrelative.txt", "/a.txt", "run\n/a.txt", ""] {
            std::fs::write(&request, text).unwrap();
            assert!(window.take().is_empty(), "{text:?}");
        }
        std::fs::write(&request, read(dir.path().join("a.txt")).to_text().unwrap()).unwrap();
        let old = SystemTime::now() - Duration::from_secs(60);
        File::options().write(true).open(&request).unwrap().set_modified(old).unwrap();
        assert!(window.take().is_empty());
        assert!(!request.exists());
    }
}
