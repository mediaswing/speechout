//! The slow work, on background threads, so the window keeps answering the
//! keyboard and the screen reader: opening files, describing images, finding
//! voices, speaking and saving, playing audio files and transcribing them, and
//! describing videos. Each job reports back with a [`Msg`].

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Context;
use log::Level;

use crate::audio::{self, Playback};
use crate::document::{self, Chapter, Document, FileKind};
use crate::handover::Request;
use crate::i18n::{t, tf};
use crate::playlist::Track;
use crate::saving::{self, Output};
use crate::speech::{self, Provider, Voice};
use crate::store::AiKind;
use crate::text::capitalise;
use crate::transcribe::{self, Heard, Summary, Transcript, whisper};
use crate::update::{self, Version};
use crate::video;
use crate::vision::{self, LocalAi};
use crate::web;
use crate::wordlist::{Substitutions, Wordlist};

pub enum Msg {
    /// A file chosen outside the window, and when.
    Asked(Request, Instant),
    Voices(u64, Provider, Result<Vec<Voice>, String>),
    /// The models on the local AI server, and whether the user asked for them.
    /// The number says which request it answers.
    Models(u64, Result<Vec<String>, String>, bool),
    /// A file's text or description. The number says which request it answers.
    Loaded(u64, Result<Document, String>),
    /// A web page's article, numbered in the same way.
    PageLoaded(u64, Result<web::Article, String>),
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
    /// What describing a video, or saving its audio description, is doing now
    /// and how far through it is, numbered in the same way.
    VideoStage(u64, String),
    VideoProgress(u64, f32),
    /// A video's description, or `None` if stopped before there was any.
    VideoDescribed(u64, Result<Option<video::Description>, String>),
    /// An audio description was saved, and how many descriptions there was no
    /// time to say, or `None` if stopped.
    VideoSaved(u64, Result<Option<usize>, String>),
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

    /// Asks the window to open a file chosen outside it, and to come to the
    /// front, as it may be behind others and is where to stop any reading.
    pub fn open_file(&self, request: Request) {
        self.ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        self.ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        self.send(Msg::Asked(request, Instant::now()));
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
    let mut out = if text.is_empty() { t("Something went wrong").to_owned() } else { capitalise(&text) };
    if !out.ends_with(['.', '!', '?']) {
        out.push('.');
    }
    out
}

/// A failure written to the log as "`what` failed", then made a sentence for
/// the window. `Info` is for what often fails for no fault of the app's, such
/// as having no local AI system or being offline.
fn logged<T>(level: log::Level, what: &str, result: anyhow::Result<T>) -> Result<T, String> {
    result.map_err(|e| {
        log::log!(level, "{what} failed: {e:#}");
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
        if let Ok(mut slot) = self.player.lock() {
            // Looked at with the lock held, so that a pause at this moment is
            // either seen here or waits for the player and pauses it itself.
            if self.paused.load(Ordering::SeqCst) {
                player.pause();
            }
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
        Ok(saving::outputs(path, parts.len(), stitch, &chapters))
    }

    fn sound_of(&self, piece: &str) -> anyhow::Result<audio::Pcm> {
        let bytes = speech::synthesize(self.provider, &self.key, &self.voice, piece)?;
        audio::decode(bytes)
    }
}

pub fn load_voices(rep: &Reporter, id: u64, provider: Provider, key: String) {
    rep.spawn_or(
        move |rep| {
            let what = format!("Listing {} voices", provider.label());
            let voices = logged(Level::Warn, &what, speech::list_voices(provider, &key));
            rep.send(Msg::Voices(id, provider, voices));
        },
        move || Msg::Voices(id, provider, Err(panic_message())),
    );
}

pub fn list_models(rep: &Reporter, id: u64, kind: AiKind, address: String, requested: bool) {
    rep.spawn_or(
        move |rep| {
            let models = logged(Level::Info, "Listing local AI models", vision::list_models(kind, &address));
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
            let result = logged(Level::Info, "Checking for updates", update::latest().map(update::newer));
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
        rep.send(Msg::Loaded(id, logged(Level::Warn, "Opening the file", result)));
        // Ollama wasn't running when the Settings tab asked for its models.
        if started.load(Ordering::SeqCst) {
            let models = vision::list_models(ai.kind, &ai.address).map_err(|e| sentence(&e));
            rep.send(Msg::Models(models_id, models, false));
        }
    };
    // A file that crashes the reader must not end a reading in progress.
    rep.spawn_or(job, move || Msg::Loaded(id, Err(panic_message())));
}

/// Fetches a web page and finds its article. The address isn't logged, as what
/// someone reads is their own business.
pub fn load_page(rep: &Reporter, id: u64, url: url::Url) {
    rep.spawn_or(
        move |rep| {
            log::info!("Opening a web page");
            rep.send(Msg::PageLoaded(id, logged(Level::Warn, "Opening the web page", web::read(&url))));
        },
        move || Msg::PageLoaded(id, Err(panic_message())),
    );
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
                rep.send(Msg::Done(saving::saved_message(&saved, kept, by_chapter), true));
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
    let progress = |p| rep.send(Msg::Progress(p));
    saving::save(control, &parts, &outputs, |piece| job.sound_of(piece), &progress)
}

/// Decodes an audio file and judges whether it is speech.
pub fn hear(rep: &Reporter, id: u64, path: PathBuf) {
    rep.spawn_or(
        move |rep| {
            log::info!("Listening to an audio file");
            let heard = transcribe::listen(&Track::File(path)).map(Arc::new);
            rep.send(Msg::Heard(id, logged(Level::Warn, "Listening to an audio file", heard)));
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
                let heard = transcribe::listen(track).map(|heard| heard.summary());
                found.push(logged(Level::Warn, "Listening to a track of a playlist", heard));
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
            let result = logged(Level::Warn, "Playing an audio file", run_play(&control, &track));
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
    pub whisper: Program,
    pub model: PathBuf,
    /// The user agreed to download the model, which isn't there yet.
    pub download: bool,
}

/// A program the app needs, or how to install it.
pub enum Program {
    Installed(PathBuf),
    /// It isn't installed, and the user agreed to install it this way.
    ToInstall(whisper::Installer),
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

/// Tells the window how a transcription is going: each stage as it starts,
/// and how far through it is, in whole percentages only, so the window isn't
/// woken thousands of times.
struct TranscribeProgress<'a> {
    rep: &'a Reporter,
    id: u64,
    /// The last percentage sent.
    last: AtomicU32,
}

impl<'a> TranscribeProgress<'a> {
    fn new(rep: &'a Reporter, id: u64) -> Self {
        Self { rep, id, last: AtomicU32::new(u32::MAX) }
    }

    /// A new stage, for the status bar, starting from nothing.
    fn stage(&self, text: String) {
        self.rep.send(Msg::TranscribeStage(self.id, text));
        self.last.store(u32::MAX, Ordering::Relaxed);
        self.report(0.0);
    }

    /// How far through the stage, from 0 to 1.
    fn report(&self, p: f32) {
        let percent = (p.clamp(0.0, 1.0) * 100.0) as u32;
        if self.last.swap(percent, Ordering::Relaxed) != percent {
            self.rep.send(Msg::TranscribeProgress(self.id, p));
        }
    }
}

fn run_transcribe(
    rep: &Reporter,
    id: u64,
    control: &Control,
    job: TranscribeJob,
) -> anyhow::Result<Option<Transcript>> {
    let progress = TranscribeProgress::new(rep, id);
    let program = match job.whisper {
        Program::Installed(program) => program,
        Program::ToInstall(installer) => {
            progress.stage(t("Installing whisper.cpp. This can take a few minutes.").to_owned());
            if !whisper::install(&installer, control)? {
                return Ok(None);
            }
            whisper::find_program(None)
                .context(t("whisper.cpp was installed, yet its whisper-cli program is nowhere to be found"))?
        }
    };
    if job.download {
        progress.stage(t("Downloading the speech recognition model.").to_owned());
        if !whisper::download_model(&job.model, control, &|p| progress.report(p))? {
            return Ok(None);
        }
    }
    match job.audio {
        ToTranscribe::One(heard) => {
            progress.stage(t("Transcribing. This takes a while for a long recording.").to_owned());
            let text = transcribe::transcribe(&program, &job.model, &heard.samples, control, &|p| progress.report(p))?;
            Ok(text.map(Transcript::of_one))
        }
        ToTranscribe::Tracks(tracks) => transcribe_tracks(&program, &job.model, &tracks, control, &progress),
    }
}

/// A playlist's tracks, each under its name. One that fails is noted and the
/// rest go on, unless none can be done, which is reported as the first one's
/// failure. Stopping keeps the tracks already done.
fn transcribe_tracks(
    program: &Path,
    model: &Path,
    tracks: &[Track],
    control: &Control,
    progress: &TranscribeProgress,
) -> anyhow::Result<Option<Transcript>> {
    let count = tracks.len();
    let mut out = Transcript { text: String::new(), words: 0, tracks: 0, failed: 0, stopped: false };
    let mut first_error = None;
    for (i, track) in tracks.iter().enumerate() {
        let name = track.name();
        progress.stage(tf(
            "Transcribing track {number} of {count} ({name}). This takes a while for a long recording.",
            &[("number", &(i + 1)), ("count", &count), ("name", &name)],
        ));
        // The bar shows how far through the whole playlist it is.
        let overall = |p: f32| progress.report((i as f32 + p.clamp(0.0, 1.0)) / count as f32);
        overall(0.0);
        let result = transcribe::listen(track).and_then(|heard| {
            let text = transcribe::transcribe(program, model, &heard.samples, control, &overall)?;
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

/// What describing a video needs, decided on with the user beforehand.
pub struct VideoJob {
    pub path: PathBuf,
    pub ffmpeg: Program,
    /// How often to take a picture, in seconds.
    pub interval: u32,
    pub ai: LocalAi,
    /// As for [`load_file`].
    pub models_id: u64,
}

/// The video to add an audio description to a copy of, and the ffmpeg to do it.
pub struct DescribedVideo {
    pub ffmpeg: PathBuf,
    pub video: PathBuf,
}

pub fn describe_video(rep: &Reporter, id: u64, control: Arc<Control>, job: VideoJob) {
    rep.spawn_or(
        move |rep| {
            let result = logged(Level::Warn, "Describing a video", run_describe_video(rep, id, &control, job));
            rep.send(Msg::VideoDescribed(id, result));
        },
        move || Msg::VideoDescribed(id, Err(panic_message())),
    );
}

fn run_describe_video(
    rep: &Reporter,
    id: u64,
    control: &Control,
    job: VideoJob,
) -> anyhow::Result<Option<video::Description>> {
    let program = match job.ffmpeg {
        Program::Installed(program) => program,
        Program::ToInstall(installer) => {
            rep.send(Msg::VideoStage(id, t("Installing ffmpeg. This can take a few minutes.").to_owned()));
            if !whisper::install(&installer, control)? {
                return Ok(None);
            }
            video::find_program().context(t("ffmpeg was installed, but its program can't be found"))?
        }
    };
    let describing = || t("Describing the video. This takes a while for a long one.").to_owned();
    rep.send(Msg::VideoStage(id, describing()));
    let started = AtomicBool::new(false);
    let report = |step| match step {
        video::Step::StartingOllama => {
            started.store(true, Ordering::SeqCst);
            rep.send(Msg::VideoStage(id, t("Starting Ollama. This can take a moment.").to_owned()));
        }
        video::Step::Describing(p) => {
            // The first picture means Ollama has started.
            if p == 0.0 && started.load(Ordering::SeqCst) {
                rep.send(Msg::VideoStage(id, describing()));
            }
            rep.send(Msg::VideoProgress(id, p));
        }
    };
    let result = video::describe(&program, &job.path, job.interval, &job.ai, control, &report);
    // Ollama wasn't running when the Settings tab asked for its models.
    if started.load(Ordering::SeqCst) {
        let models = vision::list_models(job.ai.kind, &job.ai.address).map_err(|e| sentence(&e));
        rep.send(Msg::Models(job.models_id, models, false));
    }
    result
}

/// Saves a video's audio description, in the voice `job` has, as an MP3, or
/// `into` a copy of the video. The job's text isn't used: `description` has
/// the words.
pub fn save_description(
    rep: &Reporter,
    id: u64,
    control: Arc<Control>,
    job: SpeechJob,
    description: Arc<video::Description>,
    path: PathBuf,
    into: Option<DescribedVideo>,
) {
    rep.spawn_or(
        move |rep| {
            let run = || {
                let substitutions = Substitutions::new(&job.wordlists)?;
                let sound_of = |text: &str| {
                    let pieces = speech::split_text(&substitutions.apply(text), job.provider);
                    pieces.iter().map(|piece| job.sound_of(piece)).collect()
                };
                let progress = |p| rep.send(Msg::VideoProgress(id, p));
                // Speaking is the first half of the bar and copying the second,
                // sent in whole percentages, so the window isn't woken for nothing.
                let last = std::cell::Cell::new(None);
                let copying = std::cell::Cell::new(false);
                let report = |step| {
                    let p = match step {
                        video::SaveStep::Speaking(p) => p / 2.0,
                        video::SaveStep::Copying(p) => {
                            if !copying.replace(true) {
                                let stage = t("Adding the audio description to a copy of the video.");
                                rep.send(Msg::VideoStage(id, stage.to_owned()));
                            }
                            0.5 + p / 2.0
                        }
                    };
                    let percent = Some((p * 100.0) as u32);
                    if last.replace(percent) != percent {
                        progress(p);
                    }
                };
                match &into {
                    Some(DescribedVideo { ffmpeg, video }) => {
                        video::save_with_video(ffmpeg, video, &description, &path, &control, sound_of, &report)
                    }
                    None => video::save_track(&description, &path, &control, sound_of, &progress),
                }
            };
            rep.send(Msg::VideoSaved(id, logged(Level::Warn, "Saving an audio description", run())));
        },
        move || Msg::VideoSaved(id, Err(panic_message())),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Text to say in the system voice, with no wordlists, and not a book.
    fn job(text: &str) -> SpeechJob {
        SpeechJob {
            text: Arc::new(text.to_owned()),
            provider: Provider::System,
            key: String::new(),
            voice: String::new(),
            wordlists: Vec::new(),
            chapters: Arc::default(),
        }
    }

    /// A reporter, and where what it reports arrives.
    fn reporter() -> (Reporter, std::sync::mpsc::Receiver<Msg>) {
        let (tx, rx) = std::sync::mpsc::channel();
        (Reporter::new(tx, egui::Context::default()), rx)
    }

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
        let city = SpeechJob { wordlists: vec![list], ..job("Leicester city.") };
        assert_eq!(city.pieces().unwrap(), ["Lester city."]);
        assert_eq!(*city.text, "Leicester city.");
        let chapters = vec![
            Chapter { title: "One".into(), text: "Leicester.".into() },
            Chapter { title: "Two".into(), text: "Leicester again.".into() },
        ];
        let book = SpeechJob { chapters: Arc::new(chapters), ..city };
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
        let speech = job(&text);
        let (rep, messages) = reporter();
        let out = dir.path().join("out.mp3");
        assert_eq!(run_save(&rep, &Control::default(), &speech, &out, false).unwrap(), Some(vec![out.clone()]));
        let pcm = audio::decode(std::fs::read(&out).unwrap()).unwrap();
        assert!(pcm.samples.len() > pcm.rate as usize, "more than a second of speech");
        assert!(messages.try_iter().any(|m| matches!(m, Msg::Progress(p) if p == 1.0)));
    }

    /// Plays through the real speakers, so it only runs when asked for:
    /// `cargo test real_read_aloud -- --ignored`.
    #[test]
    #[ignore]
    fn real_read_aloud() {
        let (rep, _messages) = reporter();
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
        let long = SpeechJob { provider: Provider::Deepgram, ..job(&"A sentence of some length. ".repeat(400)) };
        let parts = long.parts().unwrap();
        assert_eq!(parts.len(), 3);
        assert!(parts.iter().all(|p| p.join(" ").chars().count() <= speech::PART_CHARS));
        assert!(parts.iter().flatten().all(|piece| piece.chars().count() <= 1900));
        let short = SpeechJob { text: Arc::new("Short.".to_owned()), ..long };
        assert_eq!(short.parts().unwrap(), [["Short."]]);
    }

    #[test]
    fn books_are_saved_a_file_for_each_chapter() {
        let path = Path::new("dir").join("Old Man.mp3");
        let chapters: Vec<Chapter> = ["Dedication", "Part One: The Sea?", "  ", "The End..."]
            .iter()
            .map(|t| Chapter { title: (*t).into(), text: "Words.".repeat(2000) })
            .collect();
        let book = SpeechJob { chapters: Arc::new(chapters), ..job("Whole book.") };
        assert!(book.by_chapter(false));
        let names: Vec<PathBuf> = book.output_paths(&path, false).unwrap();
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
        let outputs = book.outputs(&path, false).unwrap();
        assert_eq!(outputs[1].tag, crate::id3::chapter_tag("Part One: The Sea?", "Old Man", 2, 4));
        assert_eq!(book.output_paths(&path, true).unwrap(), std::slice::from_ref(&path), "stitched, it is one file");
        assert!(!book.by_chapter(true));
    }

    /// Uses the real system voice. CI installs eSpeak NG for this on Ubuntu.
    #[cfg(unix)]
    #[test]
    fn long_text_saves_several_files() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("long.mp3");
        let speech = job(&"Words. ".repeat(700));
        let (rep, _messages) = reporter();
        let saved = run_save(&rep, &Control::default(), &speech, &out, false).unwrap().unwrap();
        assert_eq!(saved.len(), 2);
        assert_eq!(saved, speech.output_paths(&out, false).unwrap());
        assert!(saved.iter().all(|p| p.exists()));
        assert!(!out.exists());
    }

    #[test]
    fn stopping_writes_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out.mp3");
        let speech = job("Words.");
        let control = Control::default();
        control.request_stop();
        let (rep, _messages) = reporter();
        assert!(run_save(&rep, &control, &speech, &out, true).unwrap().is_none());
        assert!(!out.exists());
    }
}
