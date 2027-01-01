// Hide the console window on Windows release builds.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod audio;
mod document;
mod handover;
mod i18n;
mod id3;
mod logging;
mod package;
mod platform;
mod playlist;
mod saving;
mod sounds;
mod speech;
mod store;
mod table;
mod text;
mod transcribe;
mod ui;
mod unfinished;
mod update;
mod video;
mod vision;
mod web;
mod wordlist;
mod worker;

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

/// The app's name, as the window, the installers and the README give it.
pub const APP_TITLE: &str = "Common Speech Output";

/// The command on the right-click menu of files the app can read.
pub const READ_ALOUD_MENU: &str = "Read aloud with Common Speech Output";

/// The executable's name, as installed and typed: `speechout`, from the
/// `[[bin]]` in Cargo.toml. It is also this crate's name, so log targets start with it.
pub const BIN_NAME: &str = env!("CARGO_CRATE_NAME");

const USAGE: &str = "Common Speech Output

Usage:
  speechout                     Start the application
  speechout FILE                Start the application and open FILE
  speechout --read FILE         Open a document or image and read it aloud
  speechout --version           Print the version
  speechout --help              Print this help
  speechout --package-macos DIR Build an ad hoc signed installer package (.pkg) in DIR (macOS)
  speechout --package-deb DIR   Build a .deb package in DIR (Linux)
  speechout --package-msi DIR   Build an .msi installer in DIR (Windows; needs the WiX Toolset)";

/// Release builds on Windows are GUI programs with no console, so `--version`
/// and `--help` would print nothing. Attach to the console of the command prompt
/// that started us, if there is one, so their output shows up.
#[cfg(all(windows, not(debug_assertions)))]
fn attach_parent_console() {
    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn AttachConsole(process_id: u32) -> i32;
    }
    // SAFETY: AttachConsole takes a process id and has no other preconditions;
    // failure (no parent console, or one already attached) is harmless.
    unsafe {
        AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

fn main() -> ExitCode {
    // A file's name needn't be Unicode.
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    #[cfg(all(windows, not(debug_assertions)))]
    // Not when opening the window, which would then end with the command prompt.
    if args.first().is_some_and(|arg| arg.to_string_lossy().starts_with('-')) && (args[0] != "--read" || args.len() < 2)
    {
        attach_parent_console();
    }
    match args.first().map(|arg| arg.to_string_lossy()).as_deref() {
        None => run_gui(None),
        Some("--read") => match args.get(1) {
            Some(file) => run_gui(Some(request(file, true))),
            None => {
                eprintln!("--read needs a file\n\n{USAGE}");
                ExitCode::from(2)
            }
        },
        Some("--version" | "-V") => {
            println!("{BIN_NAME} {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Some("--help" | "-h") => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        #[cfg(target_os = "macos")]
        Some("--package-macos") => package(args.get(1)),
        #[cfg(all(unix, not(target_os = "macos")))]
        Some("--package-deb") => package(args.get(1)),
        #[cfg(windows)]
        Some("--package-msi") => package(args.get(1)),
        Some(other) if !other.starts_with('-') => run_gui(Some(request(&args[0], false))),
        Some(other) => {
            eprintln!("Unknown option: {other}\n\n{USAGE}");
            ExitCode::from(2)
        }
    }
}

/// A file given on the command line. The window it may be passed to has a
/// current folder of its own, so its path is made absolute.
fn request(file: &OsString, read: bool) -> handover::Request {
    handover::Request { path: std::path::absolute(file).unwrap_or_else(|_| file.into()), read }
}

fn package(dir: Option<&OsString>) -> ExitCode {
    let dir = dir.map_or_else(|| PathBuf::from("dist"), PathBuf::from);
    match package::build(&dir) {
        Ok(path) => {
            println!("{}", path.display());
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("Packaging failed: {e:#}");
            ExitCode::FAILURE
        }
    }
}

/// Opens the window, and `file` in it if there is one. If a window is already
/// open, it is given the file instead.
fn run_gui(file: Option<handover::Request>) -> ExitCode {
    // The settings say where the log goes, so they come first. If either can't
    // be opened, the app still runs and the status bar says what went wrong.
    let mut problems = Vec::new();
    // The computer's language, until the settings say otherwise, so that a
    // problem opening them is reported in it.
    let system_language = i18n::set_language("");
    let store = store::Store::open(&store::default_db_path()).or_else(|e| {
        problems.push(i18n::tf(
            "Your settings could not be opened, so changes won't be saved: {error}.",
            &[("error", &format!("{e:#}"))],
        ));
        store::Store::in_memory()
    });
    let store = match store {
        Ok(store) => store,
        Err(e) => {
            eprintln!("Could not start: {e:#}");
            return ExitCode::FAILURE;
        }
    };
    // Before the log, as starting one puts an older one aside.
    let mut window = handover::window(&store::data_dir());
    if let (Some(window), Some(file)) = (&mut window, &file)
        && !window.is_first()
    {
        #[cfg(windows)]
        platform::let_window_come_forward();
        if window.hand_over(file) {
            return ExitCode::SUCCESS;
        }
    }
    let settings = store.settings().unwrap_or_default();
    if !settings.language.is_empty() {
        if let Err(e) = i18n::set_language(&settings.language) {
            problems.push(i18n::tf(
                "The translation chosen on the Settings tab can't be used, so the app is in English: {error}",
                &[("error", &worker::sentence(&e))],
            ));
        }
    } else if let Err(e) = system_language {
        problems.push(i18n::tf(
            "The translation for this computer's language can't be used, so the app is in English: {error}",
            &[("error", &worker::sentence(&e))],
        ));
    }

    let default_logs = store::data_dir().join("logs");
    let log_dir = settings.log_dir.clone().unwrap_or_else(|| default_logs.clone());
    if let Err(e) = logging::init(&log_dir) {
        problems.push(i18n::tf(
            "The debug log can't go in {path}: {error}. Using the default folder.",
            &[("path", &log_dir.display()), ("error", &format!("{e:#}"))],
        ));
        if let Err(e) = logging::init(&default_logs) {
            eprintln!("Could not start the debug log: {e:#}");
        }
    }
    log::info!("Language: {}", i18n::current());

    for problem in &problems {
        log::warn!("{problem}");
    }

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(APP_TITLE)
            // Matches StartupWMClass in the .desktop file (src/package/linux.rs).
            .with_app_id(BIN_NAME)
            .with_inner_size([1000.0, 760.0])
            .with_min_inner_size([560.0, 420.0]),
        ..Default::default()
    };
    let result = eframe::run_native(
        APP_TITLE,
        options,
        Box::new(move |cc| {
            let dialogs = Box::new(ui::NativeDialogs);
            let mut app = ui::App::new(&cc.egui_ctx, store, dialogs, problems.join(" "));
            // Here rather than in App::new, so that tests never reach GitHub.
            app.check_for_updates_at_startup();
            let rep = app.reporter();
            if let Some(file) = file {
                rep.open_file(file);
            }
            #[cfg(target_os = "macos")]
            platform::offer_service(rep.clone());
            app.listening = window.map(|window| window.listen(move |file| rep.open_file(file)));
            Ok(Box::new(app))
        }),
    );
    match result {
        Ok(()) => {
            log::info!("Exited normally");
            ExitCode::SUCCESS
        }
        Err(e) => {
            log::error!("Exited with error: {e}");
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_program_is_called_speechout() {
        assert_eq!(BIN_NAME, "speechout");
        assert!(USAGE.lines().skip(3).all(|line| line.trim_start().starts_with(BIN_NAME)), "{USAGE}");
    }
}
