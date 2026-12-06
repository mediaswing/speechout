//! What the Audio Player plays: one audio file, or a zip of them treated as a
//! playlist, in the order of their names.
//!
//! A zip can come from anyone, so it is never unpacked to disk, and a track is
//! only read into memory, up to a limit, when it is played or listened to.

use std::cmp::Ordering;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::Context;

use crate::i18n::{t, tf};

/// The kinds of audio the player takes, alone or in a zip.
pub const AUDIO_EXTENSIONS: &[&str] = &["mp3", "wav", "wma"];

/// The most a track in a zip may unpack to: about an hour and a half of
/// CD-quality WAV, and far more of anything a voice recorder makes.
const MAX_TRACK_BYTES: u64 = 1 << 30;

/// More entries than any real playlist, so a zip listing millions of tiny
/// files can't keep the app busy.
const MAX_ENTRIES: usize = 100_000;
const MAX_TRACKS: usize = 10_000;

/// One thing to play.
#[derive(Debug, Clone, PartialEq)]
pub enum Track {
    File(PathBuf),
    /// An entry in a zip, by its place in the zip and its name there.
    Zipped {
        zip: PathBuf,
        index: usize,
        name: String,
    },
}

impl Track {
    /// Its name to show: the file's, or its path inside the zip.
    pub fn name(&self) -> String {
        match self {
            Track::File(path) => crate::worker::display_name(path),
            Track::Zipped { name, .. } => name.clone(),
        }
    }

    /// Opens it to be decoded as it is read.
    pub fn open(&self) -> anyhow::Result<Box<dyn rodio::Source + Send>> {
        match self {
            Track::File(path) => crate::audio::open_file(path),
            Track::Zipped { zip, index, .. } => crate::audio::open_bytes(read_entry(zip, *index)?),
        }
    }

    /// Whether this app saved it, going by its ID3 tag.
    pub fn made_here(&self) -> bool {
        match self {
            Track::File(path) => crate::id3::made_here(path),
            Track::Zipped { zip, index, .. } => {
                let Ok(file) = std::fs::File::open(zip) else { return false };
                let Ok(mut archive) = zip::ZipArchive::new(file) else { return false };
                archive.by_index(*index).is_ok_and(crate::id3::made_here_in)
            }
        }
    }
}

fn has_extension(name: &str, extensions: &[&str]) -> bool {
    name.rsplit_once('.').is_some_and(|(_, e)| extensions.iter().any(|a| e.eq_ignore_ascii_case(a)))
}

/// Whether the player takes this file: audio, or a zip to play as a playlist.
pub fn is_playable(path: &Path) -> bool {
    path.file_name().and_then(|n| n.to_str()).is_some_and(|n| has_extension(n, AUDIO_EXTENSIONS) || is_zip_name(n))
}

pub fn is_zip(path: &Path) -> bool {
    path.file_name().and_then(|n| n.to_str()).is_some_and(is_zip_name)
}

fn is_zip_name(name: &str) -> bool {
    has_extension(name, &["zip"])
}

/// The audio files in a zip, in the order of their names, with numbers in
/// them compared as numbers, so "Track 2" comes before "Track 10".
pub fn tracks_in(zip: &Path) -> anyhow::Result<Vec<Track>> {
    let file = std::fs::File::open(zip).context(t("the file could not be opened"))?;
    let mut archive = zip::ZipArchive::new(file).context(t("this zip file is damaged, or isn't a zip file"))?;
    if archive.len() > MAX_ENTRIES {
        anyhow::bail!(tf(
            "this zip file holds more than {count} files, which is too many for a playlist",
            &[("count", &MAX_ENTRIES)],
        ));
    }
    let mut tracks = Vec::new();
    for index in 0..archive.len() {
        // The raw entry, so its name can be read without a password.
        let entry = archive.by_index_raw(index).context(t("this zip file is damaged"))?;
        let Ok(name) = entry.name() else { continue };
        let name = crate::wordlist::clean_display_text(&name);
        // macOS adds a "__MACOSX" folder and "._" files of its own, which
        // share the real files' names but aren't audio.
        let file_name = name.rsplit('/').next().unwrap_or(&name);
        let clutter = name.starts_with("__MACOSX/") || file_name.starts_with("._");
        if entry.is_file() && !clutter && has_extension(file_name, AUDIO_EXTENSIONS) {
            tracks.push(Track::Zipped { zip: zip.to_path_buf(), index, name });
        }
        if tracks.len() > MAX_TRACKS {
            anyhow::bail!(tf(
                "this zip file holds more than {count} audio files, which is too many for a playlist",
                &[("count", &MAX_TRACKS)],
            ));
        }
    }
    tracks.sort_by(|a, b| natural_order(&a.name(), &b.name()));
    Ok(tracks)
}

/// Reads one entry of a zip into memory, refusing anything too large.
fn read_entry(zip: &Path, index: usize) -> anyhow::Result<Vec<u8>> {
    let file = std::fs::File::open(zip).context(t("the zip file could not be opened"))?;
    let mut archive = zip::ZipArchive::new(file).context(t("the zip file is damaged"))?;
    let entry = archive.by_index(index).map_err(|e| match e {
        zip::result::ZipError::UnsupportedArchive(_) => {
            anyhow::anyhow!(t(
                "it is protected by a password or packed in a way that isn't supported, so unzip it first"
            ))
        }
        e => anyhow::Error::new(e).context(t("the zip file is damaged")),
    })?;
    let too_large = || anyhow::anyhow!(t("it is too large to play from inside a zip file, so unzip it first"));
    if entry.size() > MAX_TRACK_BYTES {
        return Err(too_large());
    }
    // The claim decides no more than a little of the memory set aside.
    let mut bytes = Vec::with_capacity(entry.size().min(16 << 20) as usize);
    // The size in the zip is only a claim, so the reading is limited too.
    entry.take(MAX_TRACK_BYTES + 1).read_to_end(&mut bytes).context(t("the zip file is damaged"))?;
    if bytes.len() as u64 > MAX_TRACK_BYTES {
        return Err(too_large());
    }
    Ok(bytes)
}

/// Compares names ignoring case, and runs of digits by their value.
fn natural_order(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (a.peek().copied(), b.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let digits = |c: &mut std::iter::Peekable<std::str::Chars>| {
                    let mut run = String::new();
                    while let Some(d) = c.next_if(char::is_ascii_digit) {
                        run.push(d);
                    }
                    run
                };
                let (x, y) = (digits(&mut a), digits(&mut b));
                let (tx, ty) = (x.trim_start_matches('0'), y.trim_start_matches('0'));
                let order = tx.len().cmp(&ty.len()).then_with(|| tx.cmp(ty)).then_with(|| x.len().cmp(&y.len()));
                if order != Ordering::Equal {
                    return order;
                }
            }
            (Some(x), Some(y)) => {
                let order = x.to_lowercase().cmp(y.to_lowercase());
                if order != Ordering::Equal {
                    return order;
                }
                a.next();
                b.next();
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Write;

    const WMA_TONE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/tone.wma");

    /// Writes a zip holding the files given, as (name, contents).
    pub(crate) fn make_zip(path: &Path, files: &[(&str, &[u8])]) {
        let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        for (name, bytes) in files {
            zip.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap();
    }

    #[test]
    fn names_are_put_in_natural_order() {
        let mut names = vec!["Track 10.mp3", "track 2.mp3", "Track 1.mp3", "Track 02b.mp3", "A/Track 3.mp3"];
        names.sort_by(|a, b| natural_order(a, b));
        assert_eq!(names, ["A/Track 3.mp3", "Track 1.mp3", "track 2.mp3", "Track 02b.mp3", "Track 10.mp3"]);
    }

    #[test]
    fn a_zip_lists_only_its_audio_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("day.zip");
        let wma = std::fs::read(WMA_TONE).unwrap();
        make_zip(
            &path,
            &[
                ("DS400010.WMA", &wma),
                ("notes.txt", b"hello"),
                ("DS400002.WMA", &wma),
                ("__MACOSX/._DS400002.WMA", b"resource fork"),
                ("Folder/._hidden.mp3", b"resource fork"),
                ("Folder/", b""),
            ],
        );
        let tracks = tracks_in(&path).unwrap();
        let names: Vec<_> = tracks.iter().map(Track::name).collect();
        assert_eq!(names, ["DS400002.WMA", "DS400010.WMA"]);
        assert!(tracks[0].open().unwrap().count() > 20_000);
        assert!(!tracks[0].made_here());
    }

    #[test]
    fn a_zip_without_audio_has_no_tracks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("docs.zip");
        make_zip(&path, &[("a.txt", b"hello")]);
        assert!(tracks_in(&path).unwrap().is_empty());
    }

    #[test]
    fn something_that_isnt_a_zip_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fake.zip");
        std::fs::write(&path, b"not a zip").unwrap();
        assert!(tracks_in(&path).unwrap_err().to_string().contains("damaged"));
    }

    #[test]
    fn names_are_cleaned_for_the_screen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("odd.zip");
        make_zip(&path, &[("evil\u{202e}3pm.wma", &std::fs::read(WMA_TONE).unwrap())]);
        assert_eq!(tracks_in(&path).unwrap()[0].name(), "evil3pm.wma");
    }

    #[test]
    fn playable_files_are_known_by_name() {
        assert!(is_playable(Path::new("a.MP3")));
        assert!(is_playable(Path::new("Recorder 0001.WMA")));
        assert!(is_playable(Path::new("day.ZIP")));
        assert!(!is_playable(Path::new("a.pdf")));
        assert!(!is_playable(Path::new("zip")));
        assert!(is_zip(Path::new("x.zip")) && !is_zip(Path::new("x.wma")));
    }
}
