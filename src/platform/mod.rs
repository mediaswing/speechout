//! Code that differs between operating systems lives here, one file per
//! system, so that each can be maintained without touching the rest of the app.
//!
//! Every platform file provides the same functions:
//!
//! * `system_voices()`: list the built-in voices.
//! * `synthesize(text, voice_id)`: speak text with a built-in voice, as WAV bytes.
//! * `heic_to_jpeg(path)`: convert a HEIF/HEIC photo into JPEG bytes.
//! * `start_ollama()`: start an installed Ollama, returning whether it tried.
//!   A server it starts itself is handed to `keep_started_ollama`, so that
//!   `stop_started_ollama` can stop it when the app exits.
//! * `whisper_programs()`, `whisper_installer()` and `whisper_help()`: where
//!   whisper.cpp is usually installed, how to install it if the system has a
//!   way (only ever used once the user agrees), and what to tell them if not.
//! * `ffmpeg_programs()`, `ffmpeg_installer()` and `ffmpeg_help()`: the same
//!   for ffmpeg, which takes the pictures from videos.
//! * `restrict_dir_to_owner(dir)` and `create_private_file(path)`: keep the
//!   database, which holds API keys, away from other users of the computer.
//!
//! macOS also has `offer_service(rep)`, in `finder.rs`, which answers the
//! right-click menu. The other systems run `speechout --read <file>` instead,
//! and Windows has `let_window_come_forward()` for when a window is already open.
//!
//! Programs are always started directly, by absolute path where the system
//! allows, and never through a shell, so file names and voice names can't be
//! interpreted as commands. Text goes through standard input, so it never
//! appears in the process list.
//!
//! The release packaging for each system is in `crate::package`.

#[cfg(target_os = "windows")]
#[path = "windows.rs"]
mod imp;

#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod imp;

#[cfg(all(unix, not(target_os = "macos")))]
#[path = "linux.rs"]
mod imp;

#[cfg(windows)]
pub use imp::let_window_come_forward;

#[cfg(unix)]
mod unix;

#[cfg(target_os = "macos")]
mod finder;
#[cfg(target_os = "macos")]
pub use finder::offer_service;

pub use imp::{
    create_private_file, ffmpeg_help, ffmpeg_installer, ffmpeg_programs, heic_to_jpeg, restrict_dir_to_owner,
    start_ollama, synthesize, system_voices, whisper_help, whisper_installer, whisper_programs,
};

/// The Ollama servers this app started itself, rather than opening Ollama's
/// own app. Usually one, but starting it again, as when a second photo is
/// opened while the first server is still starting, adds another.
static STARTED_OLLAMA: std::sync::Mutex<Vec<std::process::Child>> = std::sync::Mutex::new(Vec::new());

/// How long the server gets to shut down tidily before it is ended. Windows
/// has no polite way to ask, so there it is ended straight away.
#[cfg(unix)]
const OLLAMA_STOP_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// Remembers the server just started, so it can be stopped on exit, along
/// with any started before it that are still running.
fn keep_started_ollama(child: std::process::Child) {
    if let Ok(mut started) = STARTED_OLLAMA.lock() {
        started.retain_mut(|c| matches!(c.try_wait(), Ok(None)));
        started.push(child);
    }
}

/// Stops the Ollama servers this app started, if any. They would otherwise
/// outlive the app, and macOS counts them as part of the app: the Dock keeps
/// showing the app as open and Finder won't let it be moved to the Bin.
pub fn stop_started_ollama() {
    let started = STARTED_OLLAMA.lock().map(|mut started| std::mem::take(&mut *started)).unwrap_or_default();
    for child in started {
        stop(child);
    }
}

fn stop(mut child: std::process::Child) {
    if let Ok(Some(_)) = child.try_wait() {
        return;
    }
    log::info!("Stopping the Ollama server this app started");
    // Asked politely first on macOS and Linux, so it stops the model runners it
    // started too.
    #[cfg(unix)]
    {
        let asked = std::process::Command::new("/bin/kill")
            .arg("-TERM")
            .arg(child.id().to_string())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if asked {
            let end = std::time::Instant::now() + OLLAMA_STOP_WAIT;
            while std::time::Instant::now() < end {
                if let Ok(Some(_)) = child.try_wait() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn every_started_server_is_stopped() {
        // Started twice, as when a second photo is opened while the first
        // server is still starting.
        let pids: Vec<u32> = (0..2)
            .map(|_| {
                let child = std::process::Command::new("/bin/sleep").arg("60").spawn().unwrap();
                let pid = child.id();
                keep_started_ollama(child);
                pid
            })
            .collect();
        let started = std::time::Instant::now();
        stop_started_ollama();
        assert!(started.elapsed() < OLLAMA_STOP_WAIT, "sleep stops on SIGTERM");
        for pid in pids {
            // Reaped by `stop`, so a pid still there would be a running server.
            let alive =
                std::process::Command::new("/bin/kill").args(["-0", &pid.to_string()]).status().unwrap().success();
            assert!(!alive, "{pid}");
        }
        // Nothing is left to stop.
        stop_started_ollama();
    }
}
