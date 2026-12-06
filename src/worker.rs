//! The slow work, on background threads, so the window keeps answering the
//! keyboard and the screen reader: opening files, describing images, finding
//! voices, speaking and saving, playing audio files and transcribing them. Each
//! job reports back with a [`Msg`].

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Context;

use crate::audio::{self, Playback};
use crate::document::{self, Chapter, Document, FileKind};
use crate::i18n::{t, tf};
use crate::id3;
use crate::playlist::Track;
use crate::speech::{self, Provider, Voice};
use crate::store::AiKind;
use crate::transcribe::{self, Heard, Summary, Transcript, whisper};
use crate::update::{self, Version};
use crate::vision::{self, LocalAi};
use crate::wordlist::{Substitutions, Wordlist};

pub enum Msg {
    Voices(Provider, Result<Vec<Voice>, String>),
    /// The models on the local AI server, and whether the user asked for them.
    /// The number says which request it answers.
    Models(u64, Result<Vec<String>, String>, bool),
    /// A file's text or description. The number says which request it answers.
    Loaded(u64, Result<Document, String>),
    /// What is happening with a file being opened, numbered in the same way.
    LoadStatus(u64, String),
    Progress(f32),
    /// Reading aloud or saving finished. The text is for the status bar, and
    /// the flag says whether a file was saved.
    Done(String, bool),
    /// Reading aloud or saving failed. Other work reports its own failures,
    /// so that one can never be taken for another.
    Failed(String),
    /// An audio file, heard and judged, numbered like `Loaded`.
    Heard(u64, Result<Arc<Heard>, String>),
    /// How many of a playlist's tracks have been heard so far, then what was
    /// found for each, numbered like `Heard`.
    PlaylistHearing(u64, usize),
    PlaylistHeard(u64, Vec<Result<Summary, String>>),
    /// The audio player finished: whether it got to the end, rather than being
    /// stopped. The number says which time Play was pressed.
    Played(u64, Result<bool, String>),
    /// What the transcription is doing now, for the status bar. Each
    /// transcription's messages carry its number, so that one stopped when a
    /// new file was opened can't be taken for the new file's.
    TranscribeStage(u64, String),
    TranscribeProgress(u64, f32),
    /// A transcript, or `None` if stopped. An error is ready for the status bar.
    Transcribed(u64, Result<Option<Transcript>, String>),
    /// A newer version, if there is one, and whether the user asked.
    Update(Result<Option<Version>, String>, bool),
}

/// Sends messages to the window and wakes it up to read them.
#[derive(Clone)]
pub struct Reporter {
    tx: Sender<Msg>,
    ctx: egui::Context,
}

impl Reporter {
    pub fn new(tx: Sender<Msg>, ctx: egui::Context) -> Self {
        Self { tx, ctx }
    }

    fn send(&self, msg: Msg) {
        let _ = self.tx.send(msg);
        self.ctx.request_repaint();
    }

    /// Runs `job` on a new thread. If it panics, `on_panic` makes the answer
    /// the window is waiting for, so it isn't left waiting forever.
    fn spawn_or(&self, job: impl FnOnce(&Reporter) + Send + 'static, on_panic: impl FnOnce() -> Msg + Send + 'static) {
        let rep = self.clone();
        std::thread::spawn(move || {
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(&rep))).is_err() {
                rep.send(on_panic());
            }
        });
    }
}

/// What to say when a job panics.
fn panic_message() -> String {
    t("Something went wrong. The debug log has the details.").to_owned()
}

/// An error as a sentence for the status bar and screen readers.
pub fn sentence(error: &anyhow::Error) -> String {
    let text = format!("{error:#}");
    let mut chars = text.chars();
    let mut out: String = match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => t("Something went wrong").to_owned(),
    };
    if !out.ends_with(['.', '!', '?']) {
        out.push('.');
    }
    out
}

fn logged<T>(what: &str, result: anyhow::Result<T>) -> Result<T, String> {
    result.map_err(|e| {
        log::warn!("{what} failed: {e:#}");
        sentence(&e)
    })
}

/// Lets the window pause or stop a job while it runs. Pausing acts on the
/// player directly, so it works at once, even while the next piece of speech
/// is still being made.
#[derive(Default)]
pub struct Control {
    stop: AtomicBool,
    paused: AtomicBool,
    player: Mutex<Option<Arc<rodio::Player>>>,
}

impl Control {
    pub fn request_stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Ok(player) = self.player.lock()
            && let Some(player) = player.as_ref()
        {
            player.stop();
        }
    }

    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::SeqCst);
        if let Ok(player) = self.player.lock()
            && let Some(player) = player.as_ref()
        {
            if paused { player.pause() } else { player.play() }
        }
    }

    /// How far through the player is.
    pub fn position(&self) -> Option<Duration> {
        self.player.lock().ok()?.as_ref().map(|p| p.get_pos())
    }

    fn attach(&self, player: Arc<rodio::Player>) {
        if self.paused.load(Ordering::SeqCst) {
            player.pause();
        }
        if let Ok(mut slot) = self.player.lock() {
            *slot = Some(player);
        }
    }
}

/// What to say, and who says it.
#[derive(Clone)]
pub struct SpeechJob {
    pub text: Arc<String>,
    pub provider: Provider,
    pub key: String,
    pub voice: String,
    /// The wordlists that are turned on.
    pub wordlists: Vec<Wordlist>,
    /// A book's chapters, each saved as its own file. Empty for other text.
    pub chapters: Arc<Vec<Chapter>>,
}

impl SpeechJob {
    /// The text as it should be spoken, with the wordlists applied.
    fn spoken(&self) -> anyhow::Result<String> {
        Ok(Substitutions::new(&self.wordlists)?.apply(&self.text))
    }

    /// The text as it should be spoken, in pieces the service will accept.
    fn pieces(&self) -> anyhow::Result<Vec<String>> {
        Ok(speech::split_text(&self.spoken()?, self.provider))
    }

    /// The text as it should be spoken, in parts, one for each MP3 file, and
    /// each part in pieces the service will accept. A book's parts are its
    /// chapters; other text's are at most [`speech::PART_CHARS`] characters.
    fn parts(&self) -> anyhow::Result<Vec<Vec<String>>> {
        Ok(self.chapter_parts()?.into_iter().map(|(_, pieces)| pieces).collect())
    }

    /// The parts, each with the chapter it is, if the text is a book. A
    /// chapter the wordlists leave nothing of to say is left out, so every
    /// part has a file and every file has a part.
    fn chapter_parts(&self) -> anyhow::Result<Vec<(Option<&Chapter>, Vec<String>)>> {
        if self.chapters.is_empty() {
            let parts = speech::split_into_parts(&self.spoken()?);
            return Ok(parts.iter().map(|part| (None, speech::split_text(part, self.provider))).collect());
        }
        let substitutions = Substitutions::new(&self.wordlists)?;
        Ok(self
            .chapters
            .iter()
            .map(|c| (Some(c), speech::split_text(&substitutions.apply(&c.text), self.provider)))
            .filter(|(_, pieces)| !pieces.is_empty())
            .collect())
    }

    /// Whether saving will write a file for each chapter of a book.
    pub fn by_chapter(&self, stitch: bool) -> bool {
        !stitch && self.chapters.len() > 1
    }

    /// The files that saving as `path` will write: `path` itself, or a
    /// numbered file for each chapter, or for each part when the text is long,
    /// unless they are stitched together.
    pub fn output_paths(&self, path: &Path, stitch: bool) -> anyhow::Result<Vec<PathBuf>> {
        Ok(self.outputs(path, stitch)?.into_iter().map(|o| o.path).collect())
    }

    fn outputs(&self, path: &Path, stitch: bool) -> anyhow::Result<Vec<Output>> {
        let parts = self.chapter_parts()?;
        let chapters: Vec<Chapter> = if self.by_chapter(stitch) {
            parts.iter().filter_map(|(chapter, _)| chapter.map(|c| (*c).clone())).collect()
        } else {
            Vec::new()
        };
        Ok(outputs(path, parts.len(), stitch, &chapters))
    }

    fn sound_of(&self, piece: &str) -> anyhow::Result<audio::Pcm> {
        let bytes = speech::synthesize(self.provider, &self.key, &self.voice, piece)?;
        audio::decode(bytes)
    }
}

pub fn load_voices(rep: &Reporter, provider: Provider, key: String) {
    rep.spawn_or(
        move |rep| {
            let voices = speech::list_voices(provider, &key).map_err(|e| {
                log::warn!("Listing {} voices failed: {e:#}", provider.label());
                sentence(&e)
            });
            rep.send(Msg::Voices(provider, voices));
        },
        move || Msg::Voices(provider, Err(panic_message())),
    );
}

pub fn list_models(rep: &Reporter, id: u64, kind: AiKind, address: String, requested: bool) {
    rep.spawn_or(
        move |rep| {
            let models = vision::list_models(kind, &address).map_err(|e| {
                log::info!("Listing local AI models failed: {e:#}");
                sentence(&e)
            });
            rep.send(Msg::Models(id, models, requested));
        },
        move || Msg::Models(id, Err(panic_message()), requested),
    );
}

/// Asks GitHub whether there is a newer version. `requested` is false for the
/// check when the app starts.
pub fn check_for_update(rep: &Reporter, requested: bool) {
    rep.spawn_or(
        move |rep| {
            let result = update::latest().map(update::newer).map_err(|e| {
                log::info!("Checking for updates failed: {e:#}");
                sentence(&e)
            });
            rep.send(Msg::Update(result, requested));
        },
        move || Msg::Update(Err(panic_message()), requested),
    );
}

/// Reads a document's text, or describes an image. `models_id` is the latest
/// request for the local AI server's models, which this answers again if it
/// has to start Ollama.
pub fn load_file(
    rep: &Reporter,
    id: u64,
    path: PathBuf,
    kind: FileKind,
    ai: LocalAi,
    resolve_gps: bool,
    models_id: u64,
) {
    let job = move |rep: &Reporter| {
        log::info!("Opening a {kind:?} file");
        let started = AtomicBool::new(false);
        let on_starting = || {
            started.store(true, Ordering::SeqCst);
            rep.send(Msg::LoadStatus(id, t("Starting Ollama. This can take a moment.").to_owned()));
        };
        let result = if kind.is_image() {
            vision::describe(&path, kind, &ai, resolve_gps, &on_starting).map(Document::plain)
        } else {
            document::read(&path, kind)
        };
        rep.send(Msg::Loaded(id, logged("Opening the file", result)));
        // Ollama wasn't running when the Settings tab asked for its models.
        if started.load(Ordering::SeqCst) {
            let models = vision::list_models(ai.kind, &ai.address).map_err(|e| sentence(&e));
            rep.send(Msg::Models(models_id, models, false));
        }
    };
    // A file that crashes the reader must not end a reading in progress.
    rep.spawn_or(job, move || Msg::Loaded(id, Err(panic_message())));
}

/// How many pieces of speech may wait to be played. More would waste requests
/// to a paid service if the user stops early.
const QUEUE_AHEAD: usize = 2;

pub fn speak(rep: &Reporter, control: Arc<Control>, job: SpeechJob) {
    rep.spawn_or(
        move |rep| match run_speech(rep, &control, &job) {
            Ok(true) => rep.send(Msg::Done(t("Finished reading aloud.").to_owned(), false)),
            Ok(false) => rep.send(Msg::Done(t("Stopped reading aloud.").to_owned(), false)),
            Err(e) => {
                log::warn!("Reading aloud failed: {e:#}");
                rep.send(Msg::Failed(sentence(&e)));
            }
        },
        || Msg::Failed(panic_message()),
    );
}

/// Returns whether it got to the end, rather than being stopped.
fn run_speech(rep: &Reporter, control: &Control, job: &SpeechJob) -> anyhow::Result<bool> {
    let pieces = job.pieces()?;
    log::debug!("Reading aloud with {} in {} pieces", job.provider.label(), pieces.len());
    let playback = Playback::open()?;
    control.attach(playback.player());
    for (done, piece) in pieces.iter().enumerate() {
        while playback.queued() >= QUEUE_AHEAD && !control.stopped() {
            std::thread::sleep(Duration::from_millis(50));
        }
        if control.stopped() {
            return Ok(false);
        }
        let pcm = job.sound_of(piece)?;
        if control.stopped() {
            return Ok(false);
        }
        playback.append(pcm);
        rep.send(Msg::Progress(done as f32 / pieces.len() as f32));
    }
    while playback.queued() > 0 && !control.stopped() {
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(!control.stopped())
}

/// With `stitch`, text over [`speech::PART_CHARS`] characters is still saved
/// as one file; otherwise it is saved as a file for each part.
pub fn save_mp3(rep: &Reporter, control: Arc<Control>, job: SpeechJob, path: PathBuf, stitch: bool) {
    let by_chapter = job.by_chapter(stitch);
    rep.spawn_or(
        move |rep| match run_save(rep, &control, &job, &path, stitch) {
            Ok(Some(saved)) => {
                // Saved in parts, the chosen file isn't written, so one already
                // there still has whatever it had before.
                let kept = (saved != [path.clone()] && path.exists()).then_some(path.as_path());
                rep.send(Msg::Done(saved_message(&saved, kept, by_chapter), true));
            }
            Ok(None) => rep.send(Msg::Done(t("Stopped saving. No file was written.").to_owned(), false)),
            Err(e) => {
                log::warn!("Saving the MP3 failed: {e:#}");
                rep.send(Msg::Failed(sentence(&e)));
            }
        },
        || Msg::Failed(panic_message()),
    );
}

fn run_save(
    rep: &Reporter,
    control: &Control,
    job: &SpeechJob,
    path: &Path,
    stitch: bool,
) -> anyhow::Result<Option<Vec<PathBuf>>> {
    let parts = job.parts()?;
    log::debug!("Saving with {} in {} parts", job.provider.label(), parts.len());
    let outputs = job.outputs(path, stitch)?;
    save_parts(rep, control, &parts, &outputs, |piece| job.sound_of(piece))
}

/// Makes the sound of each piece with `sound_of` and saves it. Returns the
/// files written, or `None` if stopped. Each part is saved as its own file in
/// `outputs`, unless there is only one output, which then holds them all.
///
/// Each piece is encoded as soon as it is made, so only compressed sound is
/// kept, however long the text. The files go to temporary files first, and are
/// only moved into place once all of them are ready, so stopping or a failure
/// leaves nothing behind.
fn save_parts(
    rep: &Reporter,
    control: &Control,
    parts: &[Vec<String>],
    outputs: &[Output],
    mut sound_of: impl FnMut(&str) -> anyhow::Result<audio::Pcm>,
) -> anyhow::Result<Option<Vec<PathBuf>>> {
    let total: usize = parts.iter().map(Vec::len).sum();
    anyhow::ensure!(total > 0, "there was nothing to save");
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
            rep.send(Msg::Progress(done as f32 / total as f32));
        }
        let file_ends = !stitch || i + 1 == parts.len();
        if file_ends && let Some(finished) = encoder.take() {
            let Some(out) = outputs.get(staged.len()) else { anyhow::bail!(t("there was nothing to save")) };
            let mut bytes = out.tag.clone();
            bytes.extend(finished.finish()?);
            staged.push((audio::stage(&bytes, &out.path)?, out.path.clone()));
        }
    }
    anyhow::ensure!(staged.len() == outputs.len(), "there was nothing to save");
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

/// A file to save, and the ID3 tag to put at its start.
struct Output {
    path: PathBuf,
    tag: Vec<u8>,
}

/// The files to save `parts` parts as. With `chapters`, one for each, named
/// after it; otherwise `path` itself, or a numbered file for each part.
fn outputs(path: &Path, parts: usize, stitch: bool, chapters: &[Chapter]) -> Vec<Output> {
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

#[cfg(test)]
fn output_paths(path: &Path, parts: usize, stitch: bool) -> Vec<PathBuf> {
    outputs(path, parts, stitch, &[]).into_iter().map(|o| o.path).collect()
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

/// What to say once saved. `kept` is the file that was chosen, if it wasn't
/// written because the text was saved in parts and a file of that name exists.
fn saved_message(saved: &[PathBuf], kept: Option<&Path>, by_chapter: bool) -> String {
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

/// Decodes an audio file and judges whether it is speech.
pub fn hear(rep: &Reporter, id: u64, path: PathBuf) {
    rep.spawn_or(
        move |rep| {
            log::info!("Listening to an audio file");
            let heard = transcribe::listen(&Track::File(path)).map(Arc::new).map_err(|e| {
                log::warn!("Listening to an audio file failed: {e:#}");
                sentence(&e)
            });
            rep.send(Msg::Heard(id, heard));
        },
        move || Msg::Heard(id, Err(panic_message())),
    );
}

/// Listens to each track of a playlist in turn, keeping only what was found,
/// until done or stopped.
pub fn hear_playlist(rep: &Reporter, id: u64, control: Arc<Control>, tracks: Vec<Track>) {
    rep.spawn_or(
        move |rep| {
            log::info!("Listening to a playlist of {} tracks", tracks.len());
            let mut found = Vec::with_capacity(tracks.len());
            for (i, track) in tracks.iter().enumerate() {
                if control.stopped() {
                    return;
                }
                rep.send(Msg::PlaylistHearing(id, i));
                found.push(transcribe::listen(track).map(|heard| heard.summary()).map_err(|e| {
                    log::warn!("Listening to a track of a playlist failed: {e:#}");
                    sentence(&e)
                }));
            }
            rep.send(Msg::PlaylistHeard(id, found));
        },
        move || Msg::PlaylistHeard(id, Vec::new()),
    );
}

/// Plays a track, decoding it as it goes.
pub fn play(rep: &Reporter, id: u64, control: Arc<Control>, track: Track) {
    rep.spawn_or(
        move |rep| {
            let result = run_play(&control, &track).map_err(|e| {
                log::warn!("Playing an audio file failed: {e:#}");
                sentence(&e)
            });
            rep.send(Msg::Played(id, result));
        },
        move || Msg::Played(id, Err(panic_message())),
    );
}

fn run_play(control: &Control, track: &Track) -> anyhow::Result<bool> {
    let decoder = track.open()?;
    let playback = Playback::open()?;
    control.attach(playback.player());
    playback.append_source(decoder);
    while playback.queued() > 0 && !control.stopped() {
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(!control.stopped())
}

/// One file, already heard, or a playlist's tracks, each heard again as it
/// comes, so only one is ever in memory.
pub enum ToTranscribe {
    One(Arc<Heard>),
    Tracks(Vec<Track>),
}

/// What transcribing needs, decided on with the user beforehand.
pub struct TranscribeJob {
    pub audio: ToTranscribe,
    /// The whisper.cpp program, or `None` to install it first with `install`.
    pub program: Option<PathBuf>,
    pub install: Option<whisper::Installer>,
    pub model: PathBuf,
    /// The user agreed to download the model, which isn't there yet.
    pub download: bool,
}

pub fn transcribe(rep: &Reporter, id: u64, control: Arc<Control>, job: TranscribeJob) {
    rep.spawn_or(
        move |rep| {
            let result = run_transcribe(rep, id, &control, job).map_err(|e| {
                log::warn!("Transcribing failed: {e:#}");
                transcribe::sarcastic(&format!("{e:#}"))
            });
            rep.send(Msg::Transcribed(id, result));
        },
        move || {
            let reason = t("something inside me broke. The debug log has the details");
            Msg::Transcribed(id, Err(transcribe::sarcastic(reason)))
        },
    );
}

fn run_transcribe(
    rep: &Reporter,
    id: u64,
    control: &Control,
    job: TranscribeJob,
) -> anyhow::Result<Option<Transcript>> {
    // Whole percentages only, so the window isn't woken thousands of times.
    let last = AtomicU32::new(u32::MAX);
    let progress = |p: f32| {
        let percent = (p.clamp(0.0, 1.0) * 100.0) as u32;
        if last.swap(percent, Ordering::Relaxed) != percent {
            rep.send(Msg::TranscribeProgress(id, p));
        }
    };
    let program = match job.program {
        Some(program) => program,
        None => {
            let installer = job.install.context(t("whisper.cpp isn't installed"))?;
            let stage = t("Installing whisper.cpp. This can take a few minutes.");
            rep.send(Msg::TranscribeStage(id, stage.to_owned()));
            if !whisper::install(&installer, control)? {
                return Ok(None);
            }
            whisper::find_program(None)
                .context(t("whisper.cpp was installed, yet its whisper-cli program is nowhere to be found"))?
        }
    };
    if job.download {
        rep.send(Msg::TranscribeStage(id, t("Downloading the speech recognition model.").to_owned()));
        if !whisper::download_model(&job.model, control, &progress)? {
            return Ok(None);
        }
        last.store(u32::MAX, Ordering::Relaxed);
    }
    let tracks = match job.audio {
        ToTranscribe::One(heard) => {
            let stage = t("Transcribing. This takes a while for a long recording.");
            rep.send(Msg::TranscribeStage(id, stage.to_owned()));
            rep.send(Msg::TranscribeProgress(id, 0.0));
            let text = transcribe::transcribe(&program, &job.model, &heard.samples, control, &progress)?;
            return Ok(text.map(Transcript::of_one));
        }
        ToTranscribe::Tracks(tracks) => tracks,
    };
    // Each track under its name. One that fails is noted and the rest go on,
    // unless none can be done, which is reported as the first one's failure.
    // Stopping keeps the tracks already done.
    let count = tracks.len();
    let mut out = Transcript { text: String::new(), words: 0, tracks: 0, failed: 0, stopped: false };
    let mut first_error = None;
    for (i, track) in tracks.iter().enumerate() {
        let name = track.name();
        let stage = tf(
            "Transcribing track {number} of {count} ({name}). This takes a while for a long recording.",
            &[("number", &(i + 1)), ("count", &count), ("name", &name)],
        );

        rep.send(Msg::TranscribeStage(id, stage));
        last.store(u32::MAX, Ordering::Relaxed);
        let overall = |p: f32| progress((i as f32 + p.clamp(0.0, 1.0)) / count as f32);
        overall(0.0);
        let result = transcribe::listen(track).and_then(|heard| {
            let text = transcribe::transcribe(&program, &job.model, &heard.samples, control, &overall)?;
            Ok(text.map(|text| (text, heard.shortened)))
        });
        match result {
            Ok(None) => out.stopped = true,
            Ok(Some((mut text, shortened))) => {
                out.words += text.split_whitespace().count();
                if shortened {
                    text.push_str("\n\n");
                    text.push_str(t("(Only its first two hours were transcribed.)"));
                }
                transcribe::add_section(&mut out.text, &name, Ok(&text));
                out.tracks += 1;
            }
            Err(e) => {
                log::warn!("Transcribing a track of a playlist failed: {e:#}");
                transcribe::add_section(&mut out.text, &name, Err(&format!("{e:#}")));
                out.failed += 1;
                first_error.get_or_insert(e);
            }
        }
        if out.stopped || control.stopped() {
            out.stopped = true;
            break;
        }
    }
    match first_error {
        _ if out.stopped && out.tracks == 0 => Ok(None),
        Some(e) if out.tracks == 0 => Err(e),
        None if count == 0 => anyhow::bail!(t("there were no tracks to transcribe")),
        _ => Ok(Some(out)),
    }
}

pub fn display_name(path: &Path) -> String {
    path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_become_sentences() {
        assert_eq!(sentence(&anyhow::anyhow!("the file is big")), "The file is big.");
        assert_eq!(sentence(&anyhow::anyhow!("done already.")), "Done already.");
        assert_eq!(sentence(&anyhow::anyhow!("inner").context("outer")), "Outer: inner.");
    }

    #[test]
    fn wordlists_change_what_is_spoken_but_not_the_text() {
        let list =
            crate::wordlist::parse(r#"<wordlist name="t"><entry match="Leicester" replace="Lester"/></wordlist>"#)
                .unwrap();
        let job = SpeechJob {
            text: Arc::new("Leicester city.".to_owned()),
            provider: Provider::System,
            key: String::new(),
            voice: String::new(),
            wordlists: vec![list],
            chapters: Arc::default(),
        };
        assert_eq!(job.pieces().unwrap(), ["Lester city."]);
        assert_eq!(*job.text, "Leicester city.");
        let chapters = vec![
            Chapter { title: "One".into(), text: "Leicester.".into() },
            Chapter { title: "Two".into(), text: "Leicester again.".into() },
        ];
        let book = SpeechJob { chapters: Arc::new(chapters), ..job };
        assert_eq!(
            book.parts().unwrap(),
            [["Lester."], ["Lester again."]],
            "a part for each chapter, with the wordlists"
        );

        // A chapter the wordlists leave nothing of has no file, and the others
        // keep their own names.
        let blank =
            crate::wordlist::parse(r#"<wordlist name="b"><entry match="Gone." replace=" "/></wordlist>"#).unwrap();
        let chapters = ["One", "Two", "Three"]
            .map(|t| Chapter { title: t.into(), text: if t == "Two" { "Gone.".into() } else { format!("{t}.") } });
        let book = SpeechJob { chapters: Arc::new(chapters.to_vec()), wordlists: vec![blank], ..book };
        assert_eq!(book.parts().unwrap(), [["One."], ["Three."]]);
        let names = book.output_paths(Path::new("b.mp3"), false).unwrap();
        assert_eq!(names, [Path::new("b 01 - One.mp3"), Path::new("b 02 - Three.mp3")]);
    }

    /// From a document on disk to an MP3 on disk, with the real system voice.
    /// CI installs eSpeak NG for this on Ubuntu.
    #[cfg(unix)]
    #[test]
    fn document_to_mp3_end_to_end() {
        let dir = tempfile::tempdir().unwrap();
        let docx = dir.path().join("a.docx");
        crate::document::tests::docx(&docx, crate::document::tests::DOCX_XML);
        let text = document::read_text(&docx, FileKind::Docx).unwrap();
        let job = SpeechJob {
            text: Arc::new(text),
            provider: Provider::System,
            key: String::new(),
            voice: String::new(),
            wordlists: Vec::new(),
            chapters: Arc::default(),
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let rep = Reporter::new(tx, egui::Context::default());
        let out = dir.path().join("out.mp3");
        assert_eq!(run_save(&rep, &Control::default(), &job, &out, false).unwrap(), Some(vec![out.clone()]));
        let pcm = audio::decode(std::fs::read(&out).unwrap()).unwrap();
        assert!(pcm.samples.len() > pcm.rate as usize, "more than a second of speech");
        assert!(rx.try_iter().any(|m| matches!(m, Msg::Progress(p) if p == 1.0)));
    }

    /// Plays through the real speakers, so it only runs when asked for:
    /// `cargo test real_read_aloud -- --ignored`.
    #[test]
    #[ignore]
    fn real_read_aloud() {
        let job = |text: &str| SpeechJob {
            text: Arc::new(text.to_owned()),
            provider: Provider::System,
            key: String::new(),
            voice: String::new(),
            wordlists: Vec::new(),
            chapters: Arc::default(),
        };
        let (tx, _rx) = std::sync::mpsc::channel();
        let rep = Reporter::new(tx, egui::Context::default());
        let control = Control::default();
        assert!(run_speech(&rep, &control, &job("Testing.")).unwrap(), "it reads to the end");

        // Pausing holds it up, and stopping ends it at once, even while paused.
        let control = Arc::new(Control::default());
        let (rep2, control2) = (rep.clone(), control.clone());
        let long = job(&"This sentence goes on for quite a while. ".repeat(20));
        let thread = std::thread::spawn(move || run_speech(&rep2, &control2, &long).unwrap());
        std::thread::sleep(Duration::from_millis(1500));
        control.set_paused(true);
        std::thread::sleep(Duration::from_millis(300));
        assert!(!thread.is_finished());
        let stopped_at = std::time::Instant::now();
        control.request_stop();
        assert!(!thread.join().unwrap(), "it reports being stopped");
        assert!(stopped_at.elapsed() < Duration::from_secs(5), "{:?}", stopped_at.elapsed());
    }

    #[test]
    fn long_text_is_split_into_parts() {
        let job = SpeechJob {
            text: Arc::new("A sentence of some length. ".repeat(400)),
            provider: Provider::Deepgram,
            key: String::new(),
            voice: String::new(),
            wordlists: Vec::new(),
            chapters: Arc::default(),
        };
        let parts = job.parts().unwrap();
        assert_eq!(parts.len(), 3);
        assert!(parts.iter().all(|p| p.join(" ").chars().count() <= speech::PART_CHARS));
        assert!(parts.iter().flatten().all(|piece| piece.chars().count() <= 1900));
        let short = SpeechJob { text: Arc::new("Short.".to_owned()), ..job };
        assert_eq!(short.parts().unwrap(), [["Short."]]);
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
    fn books_are_saved_a_file_for_each_chapter() {
        let path = Path::new("dir").join("Old Man.mp3");
        let chapters: Vec<Chapter> = ["Dedication", "Part One: The Sea?", "  ", "The End..."]
            .iter()
            .map(|t| Chapter { title: (*t).into(), text: "Words.".repeat(2000) })
            .collect();
        let job = SpeechJob {
            text: Arc::new("Whole book.".into()),
            provider: Provider::System,
            key: String::new(),
            voice: String::new(),
            wordlists: Vec::new(),
            chapters: Arc::new(chapters),
        };
        assert!(job.by_chapter(false));
        let names: Vec<PathBuf> = job.output_paths(&path, false).unwrap();
        let dir = Path::new("dir");
        assert_eq!(
            names,
            [
                dir.join("Old Man 01 - Dedication.mp3"),
                dir.join("Old Man 02 - Part One The Sea.mp3"),
                dir.join("Old Man 03.mp3"),
                dir.join("Old Man 04 - The End.mp3"),
            ],
            "one per chapter however long, whatever is in the titles"
        );
        let outputs = job.outputs(&path, false).unwrap();
        assert_eq!(outputs[1].tag, id3::chapter_tag("Part One: The Sea?", "Old Man", 2, 4));
        assert_eq!(job.output_paths(&path, true).unwrap(), std::slice::from_ref(&path), "stitched, it is one file");
        assert!(!job.by_chapter(true));
        assert_eq!(
            saved_message(&names, None, true),
            "The book was saved in 4 files, one for each chapter, Old Man 01 - Dedication.mp3 to Old Man 04 - The End.mp3."
        );
        assert_eq!(chapter_path(&path, 7, 120, "x").file_name().unwrap(), "Old Man 007 - x.mp3");
        // Japanese takes three bytes a character, which file systems count.
        let long = chapter_path(&Path::new("dir").join(format!("{}.mp3", "猫".repeat(60))), 1, 2, &"章".repeat(80));
        let name = long.file_name().unwrap().to_str().unwrap();
        assert!(name.len() <= 240 && name.ends_with(".mp3") && name.contains(" 01 - 章"), "{name}");
        let longer = chapter_path(&Path::new("dir").join(format!("{}.mp3", "猫".repeat(84))), 1, 2, "章");
        assert!(longer.file_name().unwrap().len() <= 240, "the book's name is shortened too: {longer:?}");
    }

    /// Uses the real system voice. CI installs eSpeak NG for this on Ubuntu.
    #[cfg(unix)]
    #[test]
    fn long_text_saves_several_files() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("long.mp3");
        let job = SpeechJob {
            text: Arc::new("Words. ".repeat(700)),
            provider: Provider::System,
            key: String::new(),
            voice: String::new(),
            wordlists: Vec::new(),
            chapters: Arc::default(),
        };
        let (tx, _rx) = std::sync::mpsc::channel();
        let rep = Reporter::new(tx, egui::Context::default());
        let saved = run_save(&rep, &Control::default(), &job, &out, false).unwrap().unwrap();
        assert_eq!(saved, [part_path(&out, 1, 2), part_path(&out, 2, 2)]);
        assert!(saved.iter().all(|p| p.exists()));
        assert!(!out.exists());
    }

    /// Fixed tones rather than a voice, because a voice can take a different
    /// time to say the same words each time. Each piece's text is how many
    /// seconds of sound it makes.
    fn save_tones(parts: &[&[&str]], path: &Path, stitch: bool) -> anyhow::Result<Option<Vec<PathBuf>>> {
        let parts: Vec<Vec<String>> = parts.iter().map(|p| p.iter().map(|s| (*s).to_owned()).collect()).collect();
        let (tx, _rx) = std::sync::mpsc::channel();
        let rep = Reporter::new(tx, egui::Context::default());
        let outputs = outputs(path, parts.len(), stitch, &[]);
        save_parts(&rep, &Control::default(), &parts, &outputs, |piece| {
            let seconds: usize = piece.parse().map_err(|_| anyhow::anyhow!("the voice failed"))?;
            Ok(audio::Pcm {
                samples: (0..22050 * seconds).map(|i| (i as f32 * 0.05).sin() * 0.5).collect(),
                rate: 22050,
            })
        })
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

    #[test]
    fn stopping_writes_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out.mp3");
        let job = SpeechJob {
            text: Arc::new("Words.".to_owned()),
            provider: Provider::System,
            key: String::new(),
            voice: String::new(),
            wordlists: Vec::new(),
            chapters: Arc::default(),
        };
        let control = Control::default();
        control.request_stop();
        let (tx, _rx) = std::sync::mpsc::channel();
        let rep = Reporter::new(tx, egui::Context::default());
        assert!(run_save(&rep, &control, &job, &out, true).unwrap().is_none());
        assert!(!out.exists());
    }
}
