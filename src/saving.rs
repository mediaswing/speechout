//! Saving speech as MP3 files: which files a text is saved as, and what they
//! are called and tagged; writing them so that either all are saved or none
//! is; and what to say once they are.

use std::path::{Path, PathBuf};

use crate::audio;
use crate::document::Chapter;
use crate::i18n::{t, tf};
use crate::id3;
use crate::speech;
use crate::text::display_name;
use crate::worker::Control;

/// A file to save, and the ID3 tag to put at its start.
pub struct Output {
    pub path: PathBuf,
    pub tag: Vec<u8>,
}

/// The files to save `parts` parts as. With `chapters`, one for each, named
/// after it; otherwise `path` itself, or a numbered file for each part.
pub fn outputs(path: &Path, parts: usize, stitch: bool, chapters: &[Chapter]) -> Vec<Output> {
    let plain = |path: PathBuf| Output { tag: id3::tag(&id3::title_for(&path)), path };
    if !chapters.is_empty() && chapters.len() == parts {
        let book = id3::title_for(path);
        chapters
            .iter()
            .enumerate()
            .map(|(i, c)| Output {
                path: chapter_path(path, i + 1, parts, &c.title),
                tag: id3::chapter_tag(&c.title, &book, i + 1, parts),
            })
            .collect()
    } else if stitch || parts <= 1 {
        vec![plain(path.to_path_buf())]
    } else {
        (1..=parts).map(|number| plain(part_path(path, number, parts))).collect()
    }
}

/// `book.mp3` becomes `book 03 - Chapter Three.mp3`. The number has enough
/// digits for every chapter, so the files sort in order. Characters that
/// can't be in a file name are left out of the title, which is kept short,
/// and the title and then the book's name are shortened further if the
/// whole name would be too long for the file system.
fn chapter_path(path: &Path, number: usize, count: usize, title: &str) -> PathBuf {
    const MAX_TITLE_CHARS: usize = 80;
    // Most file systems allow 255 bytes, or 255 UTF-16 units, which is never
    // more bytes than UTF-8 takes; this leaves room for a temporary suffix.
    const MAX_NAME_BYTES: usize = 240;
    let mut stem = path.file_stem().map_or_else(|| "book".into(), |s| s.to_string_lossy().into_owned());
    let extension = path.extension().map_or_else(|| "mp3".into(), |e| e.to_string_lossy().into_owned());
    let width = count.to_string().len().max(2);
    let cleaned: String =
        title.chars().map(|c| if c.is_control() || r#"/\:*?"<>|"#.contains(c) { ' ' } else { c }).collect();
    let mut title: String =
        cleaned.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(MAX_TITLE_CHARS).collect();
    let name = |stem: &str, title: &mut String| {
        // Windows doesn't allow a name to end with a full stop or a space.
        title.truncate(title.trim_end_matches(['.', ' ']).len());
        if title.is_empty() {
            format!("{stem} {number:0width$}.{extension}")
        } else {
            format!("{stem} {number:0width$} - {title}.{extension}")
        }
    };
    while name(&stem, &mut title).len() > MAX_NAME_BYTES && title.pop().is_some() {}
    while name(&stem, &mut title).len() > MAX_NAME_BYTES && stem.pop().is_some() {}
    path.with_file_name(name(&stem, &mut title))
}

/// `speech.mp3` becomes `speech (part 2 of 3).mp3`, keeping the extension as
/// it was typed.
fn part_path(path: &Path, number: usize, count: usize) -> PathBuf {
    let stem = path.file_stem().map_or_else(|| t("speech").into(), |s| s.to_string_lossy().into_owned());
    let extension = path.extension().map_or_else(|| "mp3".into(), |e| e.to_string_lossy().into_owned());
    let part = tf("(part {number} of {count})", &[("number", &number), ("count", &count)]);
    path.with_file_name(format!("{stem} {part}.{extension}"))
}

/// Makes the sound of each piece with `sound_of` and saves it, telling
/// `progress` how far it has got. Returns the files written, or `None` if
/// stopped. Each part is saved as its own file in `outputs`, unless there is
/// only one output, which then holds them all.
///
/// Each piece is encoded as soon as it is made, so only compressed sound is
/// kept, however long the text. The files go to temporary files first, and are
/// only moved into place once all of them are ready, so stopping or a failure
/// leaves nothing behind.
pub fn save(
    control: &Control,
    parts: &[Vec<String>],
    outputs: &[Output],
    mut sound_of: impl FnMut(&str) -> anyhow::Result<audio::Pcm>,
    progress: &dyn Fn(f32),
) -> anyhow::Result<Option<Vec<PathBuf>>> {
    let total: usize = parts.iter().map(Vec::len).sum();
    anyhow::ensure!(total > 0, t("there was nothing to save"));
    let stitch = outputs.len() == 1;
    let mut staged = Vec::with_capacity(outputs.len());
    let mut encoder: Option<audio::Mp3Encoder> = None;
    let mut done = 0;
    for (i, part) in parts.iter().enumerate() {
        for piece in part {
            if control.stopped() {
                return Ok(None);
            }
            let pcm = sound_of(piece)?;
            let encoder = match &mut encoder {
                Some(encoder) => encoder,
                None => encoder.insert(audio::Mp3Encoder::new(pcm.rate)?),
            };
            encoder.push(&pcm)?;
            done += 1;
            progress(done as f32 / total as f32);
        }
        let file_ends = !stitch || i + 1 == parts.len();
        if file_ends && let Some(finished) = encoder.take() {
            let Some(out) = outputs.get(staged.len()) else { anyhow::bail!(t("there was nothing to save")) };
            let mut bytes = out.tag.clone();
            bytes.extend(finished.finish()?);
            staged.push((audio::stage(&bytes, &out.path)?, out.path.clone()));
        }
    }
    anyhow::ensure!(staged.len() == outputs.len(), t("there was nothing to save"));
    let mut saved = Vec::with_capacity(staged.len());
    // Files being replaced are moved aside first, so that if one part can't be
    // saved, the files that were there before can all be put back.
    let mut replaced = Vec::new();
    for (file, out) in staged {
        let result = audio::move_aside(&out).and_then(|old| {
            replaced.extend(old.map(|old| (old, out.clone())));
            audio::persist(file, &out)
        });
        if let Err(e) = result {
            // Not a set with a part missing. Any files not yet moved into place
            // are deleted as they are dropped.
            for written in &saved {
                let _ = std::fs::remove_file(written);
            }
            for (old, out) in replaced {
                if let Err(e) = old.persist(&out) {
                    log::warn!("Could not put back a file that was being replaced: {}", e.error);
                }
            }
            return Err(e);
        }
        saved.push(out);
    }
    // Saved, so the files they replaced are deleted as they are dropped.
    drop(replaced);
    Ok(Some(saved))
}

/// What to say once saved. `kept` is the file that was chosen, if it wasn't
/// written because the text was saved in parts and a file of that name exists.
pub fn saved_message(saved: &[PathBuf], kept: Option<&Path>, by_chapter: bool) -> String {
    let message = match saved {
        [one] => tf("Saved {name}.", &[("name", &display_name(one))]),
        [first, .., last] if by_chapter => tf(
            "The book was saved in {count} files, one for each chapter, {first} to {last}.",
            &[("count", &saved.len()), ("first", &display_name(first)), ("last", &display_name(last))],
        ),
        [first, .., last] => tf(
            "The text was over {limit} characters, so it was saved in {count} parts, {first} to {last}.",
            &[
                ("limit", &speech::PART_CHARS),
                ("count", &saved.len()),
                ("first", &display_name(first)),
                ("last", &display_name(last)),
            ],
        ),
        [] => t("Nothing was saved.").to_owned(),
    };
    match kept {
        Some(kept) => {
            let note = tf("The existing {name} was left as it was.", &[("name", &display_name(kept))]);
            format!("{message} {note}")
        }
        None => message,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output_paths(path: &Path, parts: usize, stitch: bool) -> Vec<PathBuf> {
        outputs(path, parts, stitch, &[]).into_iter().map(|o| o.path).collect()
    }

    #[test]
    fn parts_are_numbered() {
        let path = Path::new("dir").join("my speech.mp3");
        assert_eq!(part_path(&path, 2, 3), Path::new("dir").join("my speech (part 2 of 3).mp3"));
        let saved = [part_path(&path, 1, 2), part_path(&path, 2, 2)];
        assert_eq!(
            saved_message(&saved, None, false),
            "The text was over 4500 characters, so it was saved in 2 parts, my speech (part 1 of 2).mp3 to my speech (part 2 of 2).mp3."
        );
        assert!(saved_message(&saved, Some(&path), false).ends_with(" The existing my speech.mp3 was left as it was."));
        assert_eq!(saved_message(std::slice::from_ref(&path), None, false), "Saved my speech.mp3.");
        assert_eq!(part_path(Path::new("Talk.MP3"), 1, 2), Path::new("Talk (part 1 of 2).MP3"), "as it was typed");
        assert_eq!(output_paths(&path, 1, false), std::slice::from_ref(&path));
        assert_eq!(output_paths(&path, 3, true), std::slice::from_ref(&path));
        assert_eq!(output_paths(&path, 2, false), saved);
    }

    #[test]
    fn chapters_are_named_after_their_titles_and_announced() {
        let path = Path::new("dir").join("Old Man.mp3");
        let names =
            [path.with_file_name("Old Man 01 - Dedication.mp3"), path.with_file_name("Old Man 04 - The End.mp3")];
        assert_eq!(
            saved_message(&names, None, true),
            "The book was saved in 2 files, one for each chapter, Old Man 01 - Dedication.mp3 to Old Man 04 - The End.mp3."
        );
        assert_eq!(chapter_path(&path, 7, 120, "x").file_name().unwrap(), "Old Man 007 - x.mp3");
        // Japanese takes three bytes a character, which file systems count.
        let long = chapter_path(&Path::new("dir").join(format!("{}.mp3", "猫".repeat(60))), 1, 2, &"章".repeat(80));
        let name = long.file_name().unwrap().to_str().unwrap();
        assert!(name.len() <= 240 && name.ends_with(".mp3") && name.contains(" 01 - 章"), "{name}");
        let longer = chapter_path(&Path::new("dir").join(format!("{}.mp3", "猫".repeat(84))), 1, 2, "章");
        assert!(longer.file_name().unwrap().len() <= 240, "the book's name is shortened too: {longer:?}");
    }

    /// Fixed tones rather than a voice, because a voice can take a different
    /// time to say the same words each time. Each piece's text is how many
    /// seconds of sound it makes.
    fn save_tones(parts: &[&[&str]], path: &Path, stitch: bool) -> anyhow::Result<Option<Vec<PathBuf>>> {
        let parts: Vec<Vec<String>> = parts.iter().map(|p| p.iter().map(|s| (*s).to_owned()).collect()).collect();
        let outputs = outputs(path, parts.len(), stitch, &[]);
        let tone = |piece: &str| {
            let seconds: usize = piece.parse().map_err(|_| anyhow::anyhow!("the voice failed"))?;
            Ok(audio::Pcm {
                samples: (0..22050 * seconds).map(|i| (i as f32 * 0.05).sin() * 0.5).collect(),
                rate: 22050,
            })
        };
        save(&Control::default(), &parts, &outputs, tone, &|_| {})
    }

    fn seconds(path: &Path) -> f64 {
        let pcm = audio::decode(std::fs::read(path).unwrap()).unwrap();
        pcm.samples.len() as f64 / f64::from(pcm.rate)
    }

    fn files_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> =
            std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    #[test]
    fn parts_are_saved_separately_or_stitched() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("apart.mp3");
        let saved = save_tones(&[&["1", "1"], &["3"]], &out, false).unwrap().unwrap();
        assert_eq!(saved, [part_path(&out, 1, 2), part_path(&out, 2, 2)]);
        assert!(!out.exists());
        assert!((seconds(&saved[0]) - 2.0).abs() < 0.1, "{}", seconds(&saved[0]));
        assert!((seconds(&saved[1]) - 3.0).abs() < 0.1, "{}", seconds(&saved[1]));

        let joined = dir.path().join("joined.mp3");
        let saved = save_tones(&[&["1", "1"], &["3"]], &joined, true).unwrap().unwrap();
        assert_eq!(saved, std::slice::from_ref(&joined), "stitched into the one file chosen");
        assert!((seconds(&joined) - 5.0).abs() < 0.1, "all the parts are in it: {}", seconds(&joined));

        let single = dir.path().join("single.mp3");
        assert_eq!(save_tones(&[&["1"]], &single, false).unwrap().unwrap(), std::slice::from_ref(&single));
        assert!(save_tones(&[], &single, true).is_err());
        assert_eq!(files_in(dir.path()).len(), 4, "no temporary files are left: {:?}", files_in(dir.path()));
    }

    #[test]
    fn saved_files_are_tagged_with_the_app_and_their_title() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("weekly_news-round-up.mp3");
        for saved in save_tones(&[&["1"], &["1"]], &out, false).unwrap().unwrap() {
            assert!(id3::made_here(&saved), "{}", saved.display());
            let tag = id3::tag(&id3::title_for(&saved));
            assert!(std::fs::read(&saved).unwrap().starts_with(&tag), "{}", saved.display());
            assert!((seconds(&saved) - 1.0).abs() < 0.1, "the tag doesn't get in the way of the sound");
        }
        assert_eq!(id3::title_for(&part_path(&out, 2, 2)), "Weekly News Round Up (Part 2 Of 2)");
    }

    #[test]
    fn a_failure_leaves_no_parts_behind() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out.mp3");
        std::fs::write(part_path(&out, 1, 2), b"old").unwrap();
        assert!(save_tones(&[&["1"], &["broken"]], &out, false).is_err());
        assert_eq!(files_in(dir.path()), ["out (part 1 of 2).mp3"], "nothing new, not even temporary files");
        assert_eq!(std::fs::read(part_path(&out, 1, 2)).unwrap(), b"old", "the earlier file wasn't touched");
    }

    /// A part that can't be saved, here because a folder is in its way, must
    /// leave every file as it was, including ones already replaced by earlier parts.
    #[test]
    fn a_part_that_cannot_be_saved_puts_the_old_files_back() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out.mp3");
        std::fs::write(part_path(&out, 1, 3), b"old one").unwrap();
        std::fs::create_dir(part_path(&out, 2, 3)).unwrap();
        std::fs::write(part_path(&out, 3, 3), b"old three").unwrap();
        assert!(save_tones(&[&["1"], &["1"], &["1"]], &out, false).is_err());
        assert_eq!(std::fs::read(part_path(&out, 1, 3)).unwrap(), b"old one");
        assert!(part_path(&out, 2, 3).is_dir());
        assert_eq!(std::fs::read(part_path(&out, 3, 3)).unwrap(), b"old three");
        assert_eq!(files_in(dir.path()).len(), 3, "nothing left over: {:?}", files_in(dir.path()));

        // Replacing works, and leaves only the new files.
        std::fs::remove_dir(part_path(&out, 2, 3)).unwrap();
        save_tones(&[&["1"], &["1"], &["1"]], &out, false).unwrap().unwrap();
        assert_ne!(std::fs::read(part_path(&out, 1, 3)).unwrap(), b"old one");
        assert_eq!(files_in(dir.path()).len(), 3, "{:?}", files_in(dir.path()));
    }
}
