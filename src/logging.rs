//! The debug log: a file in a folder the user can choose on the Settings tab,
//! which can change while the app runs. Each start of the app begins a new log,
//! and only the three most recent are kept: `commonspeech.log` for this run,
//! then `commonspeech.log.1` and `commonspeech.log.2` for the runs before it. A
//! log that reaches 5 MB is moved aside in the same way, and the run goes on in
//! a new one, so the logs can never fill the disk.
//!
//! The log holds what the app did and what went wrong. It never holds API keys
//! or the text being read, and only this app's own messages are recorded at
//! debug level, because libraries may log requests. Other crates' warnings and
//! errors still appear.

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, bail};
use log::{Level, LevelFilter, Log, Metadata, Record};

use crate::i18n::{t, tf};

pub const LOG_FILE: &str = "commonspeech.log";
/// How many logs a folder keeps, this run's included.
const KEEP_LOGS: usize = 3;
/// How large a log gets before it is moved aside.
const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;

static LOGGER: FileLogger = FileLogger { file: Mutex::new(None), dirs: Mutex::new(Vec::new()) };

struct FileLogger {
    file: Mutex<Option<OpenLog>>,
    /// Every folder this run has logged to, so going back to one carries on
    /// with this run's log there rather than beginning another.
    dirs: Mutex<Vec<PathBuf>>,
}

/// The log being written, the folder it is in and how large it is.
struct OpenLog {
    file: File,
    dir: PathBuf,
    size: u64,
}

impl OpenLog {
    fn new(file: File, dir: &Path) -> Self {
        let size = file.metadata().map_or(0, |m| m.len());
        Self { file, dir: dir.to_owned(), size }
    }

    /// Writes `line`, first moving the log aside if it has reached `limit`.
    /// Nothing here can log, as the logger is in use.
    fn write(&mut self, line: &str, limit: u64) {
        if self.size >= limit {
            // If a new log can't be made, this one goes on until as much again
            // has been written, rather than trying at every line.
            self.size = 0;
            if let Ok((file, _)) = open_log(&self.dir, true) {
                self.file = file;
            }
        }
        if self.file.write_all(line.as_bytes()).is_ok() {
            self.size += line.len() as u64;
        }
    }
}

impl Log for FileLogger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        metadata.target().starts_with(crate::BIN_NAME) || metadata.level() <= Level::Warn
    }

    fn log(&self, record: &Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let Ok(mut file) = self.file.lock() else { return };
        if let Some(file) = file.as_mut() {
            let line = format!("{} {:<5} {}: {}\n", timestamp(), record.level(), record.target(), record.args());
            file.write(&line, MAX_LOG_BYTES);
        }
    }

    fn flush(&self) {
        if let Ok(mut file) = self.file.lock()
            && let Some(file) = file.as_mut()
        {
            let _ = file.file.flush();
        }
    }
}

/// The time now in UTC, as `2026-11-06 17:04:05`.
fn timestamp() -> String {
    let seconds = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    format_time(seconds)
}

fn format_time(seconds: u64) -> String {
    // Days since 1970 to a calendar date, by Howard Hinnant's algorithm.
    let days = (seconds / 86400) as i64 + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 { shifted_month + 3 } else { shifted_month - 9 };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    let s = seconds % 86400;
    format!("{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

/// The name of the log from `runs_ago` runs before this one.
fn log_name(runs_ago: usize) -> String {
    if runs_ago == 0 { LOG_FILE.to_owned() } else { format!("{LOG_FILE}.{runs_ago}") }
}

/// Moves each log in `dir` one run older, dropping the oldest, so a new log can
/// begin. Earlier versions moved a full log to `.old`; that goes too.
fn rotate(dir: &Path) {
    let _ = std::fs::remove_file(dir.join(format!("{LOG_FILE}.old")));
    let _ = std::fs::remove_file(dir.join(log_name(KEEP_LOGS - 1)));
    for runs_ago in (0..KEEP_LOGS - 1).rev() {
        let _ = std::fs::rename(dir.join(log_name(runs_ago)), dir.join(log_name(runs_ago + 1)));
    }
}

/// Opens the log in `dir`, creating the folder if needed. With `fresh`, the
/// logs already there are moved one run older and a new log begins. The folder is the
/// user's to choose, so its permissions are left alone, but the file is private
/// as document names can be sensitive. A symbolic link in place of the log is
/// refused, so writing can't be redirected onto another file.
fn open_log(dir: &Path, fresh: bool) -> anyhow::Result<(File, PathBuf)> {
    require_full_path(dir)?;
    std::fs::create_dir_all(dir)
        .with_context(|| tf("could not create the folder {path}", &[("path", &dir.display())]))?;
    let path = dir.join(LOG_FILE);
    if let Ok(meta) = std::fs::symlink_metadata(&path)
        && !meta.file_type().is_file()
    {
        bail!(tf("{path} is not an ordinary file", &[("path", &path.display())]));
    }
    if fresh {
        rotate(dir);
    }
    let cannot_write = || tf("could not write to {path}", &[("path", &path.display())]);
    crate::platform::create_private_file(&path).with_context(cannot_write)?;
    let file = std::fs::OpenOptions::new().append(true).open(&path).with_context(cannot_write)?;

    Ok((file, path))
}

/// A log folder given as a relative path would be wherever the app happened
/// to be started from, so it is refused.
fn require_full_path(dir: &Path) -> anyhow::Result<()> {
    if !dir.is_absolute() {
        bail!(tf(
            "the log folder must be a full path, such as {path}",
            &[("path", &crate::store::data_dir().join("logs").display())],
        ));
    }
    Ok(())
}

/// The folder with symbolic links and `..` resolved, so that different paths
/// to the same folder, such as `/var` and `/private/var` on a Mac, count as one.
fn folder_key(dir: &Path) -> PathBuf {
    let _ = std::fs::create_dir_all(dir);
    std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_owned())
}

/// Starts logging to `dir`, and logs panics too.
pub fn init(dir: &Path) -> anyhow::Result<PathBuf> {
    if log::set_logger(&LOGGER).is_ok() {
        log::set_max_level(LevelFilter::Debug);
        let default_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            log::error!("PANIC: {info}");
            default_hook(info);
        }));
    }
    set_dir(dir)
}

/// Moves the log to `dir`, where it begins a new log unless this run has
/// logged there before. If that fails, the log stays where it was.
pub fn set_dir(dir: &Path) -> anyhow::Result<PathBuf> {
    // Before `folder_key`, which creates the folder.
    require_full_path(dir)?;
    let Ok(mut dirs) = LOGGER.dirs.lock() else { bail!(t("the log is unavailable")) };
    let same = folder_key(dir);
    let fresh = !dirs.contains(&same);
    let (file, path) = open_log(dir, fresh)?;
    if let Ok(mut current) = LOGGER.file.lock() {
        *current = Some(OpenLog::new(file, dir));
    }
    if fresh {
        dirs.push(same);
    }
    drop(dirs);
    log::info!("{} {} logging to {}", crate::APP_TITLE, env!("CARGO_PKG_VERSION"), path.display());
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_times() {
        assert_eq!(format_time(0), "1970-01-01 00:00:00");
        assert_eq!(format_time(1_794_000_245), "2026-11-06 21:24:05");
        assert_eq!(format_time(951_782_400), "2000-02-29 00:00:00");
    }

    #[test]
    fn makes_the_folder_and_a_private_file() {
        let dir = tempfile::tempdir().unwrap();
        let logs = dir.path().join("a").join("b");
        let (_file, path) = open_log(&logs, true).unwrap();
        assert_eq!(path, logs.join(LOG_FILE));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn refuses_relative_folders() {
        assert!(open_log(Path::new("logs"), true).is_err());
    }

    #[test]
    fn each_start_begins_a_new_log_and_keeps_the_last_three() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(format!("{LOG_FILE}.old")), b"from an old version").unwrap();
        for run in 1..=5 {
            let (mut file, _) = open_log(dir.path(), true).unwrap();
            write!(file, "run {run}").unwrap();
        }
        let read = |runs_ago| std::fs::read_to_string(dir.path().join(log_name(runs_ago))).unwrap();
        assert_eq!(read(0), "run 5");
        assert_eq!(read(1), "run 4");
        assert_eq!(read(2), "run 3");
        let mut names: Vec<_> = std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
        names.sort();
        assert_eq!(names, ["commonspeech.log", "commonspeech.log.1", "commonspeech.log.2"]);
    }

    #[test]
    fn a_full_log_is_moved_aside() {
        let dir = tempfile::tempdir().unwrap();
        let (file, _) = open_log(dir.path(), true).unwrap();
        let mut log = OpenLog::new(file, dir.path());
        for line in ["one\n", "two\n", "three\n", "four\n"] {
            log.write(line, 8);
        }
        let read = |runs_ago| std::fs::read_to_string(dir.path().join(log_name(runs_ago))).unwrap();
        assert_eq!((read(0).as_str(), read(1).as_str()), ("three\nfour\n", "one\ntwo\n"));
    }

    #[test]
    fn reopening_without_a_fresh_start_keeps_writing_the_same_log() {
        let dir = tempfile::tempdir().unwrap();
        let (mut file, _) = open_log(dir.path(), true).unwrap();
        write!(file, "one ").unwrap();
        let (mut file, _) = open_log(dir.path(), false).unwrap();
        write!(file, "two").unwrap();
        assert_eq!(std::fs::read_to_string(dir.path().join(LOG_FILE)).unwrap(), "one two");
        assert!(!dir.path().join(log_name(1)).exists());
    }

    #[test]
    fn going_back_to_a_folder_carries_on_with_its_log() {
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        set_dir(a.path()).unwrap();
        set_dir(b.path()).unwrap();
        set_dir(&a.path().join("x").join("..")).unwrap();
        assert!(a.path().join(LOG_FILE).exists());
        assert!(!a.path().join(log_name(1)).exists(), "this run's log there wasn't moved aside");
    }

    #[cfg(unix)]
    #[test]
    fn refuses_a_symbolic_link_in_place_of_the_log() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("precious.txt");
        std::fs::write(&target, b"keep").unwrap();
        std::os::unix::fs::symlink(&target, dir.path().join(LOG_FILE)).unwrap();
        assert!(open_log(dir.path(), true).is_err());
    }

    #[test]
    fn only_our_debug_messages_are_kept() {
        let info = |target, level| log::Metadata::builder().target(target).level(level).build();
        assert!(LOGGER.enabled(&info(module_path!(), Level::Debug)));
        assert!(!LOGGER.enabled(&info("ureq::unversioned", Level::Debug)));
        assert!(!LOGGER.enabled(&info("rustls", Level::Info)));
        assert!(LOGGER.enabled(&info("rustls", Level::Warn)));
    }
}
