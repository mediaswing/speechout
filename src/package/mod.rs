//! Release packaging: a .deb on Linux and an .msi on Windows, which the release
//! workflow makes, and an installer package (.pkg) on macOS, which
//! src/scripts/package-macos.sh makes. It is kept apart from the code that runs when
//! the app is used.

#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod imp;

#[cfg(all(unix, not(target_os = "macos")))]
#[path = "linux.rs"]
mod imp;

#[cfg(windows)]
#[path = "windows.rs"]
mod imp;

pub use imp::build;
