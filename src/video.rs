//! Describing videos: ffmpeg takes a picture from the video every few seconds,
//! the local AI system describes each one, and the descriptions are spoken into
//! an MP3 as long as the video, each at the moment it describes, to be played
//! along with it.
//!
//! ffmpeg is run as other programs are: directly, by absolute path, never
//! through a shell. A video can come from anyone, so ffmpeg is held to reading
//! it as an MP4 or MOV and to opening files, never the network. The pictures
//! come back through a pipe, so none are left on the disk.

use std::ffi::OsStr;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};

use crate::audio::{self, Mp3Encoder, Pcm};
use crate::i18n::{t, tf};
use crate::vision::{Describer, LocalAi, ModelProblem};
use crate::worker::Control;

pub const EXTENSIONS: &[&str] = &["mp4", "mov"];

/// How often a picture can be taken, in seconds.
pub const INTERVALS: [u32; 5] = [5, 10, 20, 30, 60];
pub const DEFAULT_INTERVAL: u32 = 10;

/// Longer than any film. The audio description is as long as the video says it
/// is, so a file claiming to last for years mustn't be believed.
const MAX_SECONDS: f64 = 12.0 * 3600.0;
/// The most of ffmpeg's output that is read. A picture is far smaller.
const MAX_OUTPUT_BYTES: u64 = 32 * 1024 * 1024;
/// How long ffmpeg gets for one picture, in case a damaged file stalls it.
const MAX_FFMPEG_TIME: Duration = Duration::from_secs(120);
/// How long it gets to copy a whole video, which can be many gigabytes.
const MAX_COPY_TIME: Duration = Duration::from_secs(3600);
/// How far the audio description's length can be from the video's and still
/// count as the same, in seconds. Files give their length only roughly.
const SAME_LENGTH: f64 = 0.1;
/// After this many pictures in a row can't be taken, the rest won't be either.
const MAX_MISSING_IN_A_ROW: usize = 5;
/// The silence between two descriptions when the first runs up to the second.
const GAP_SECONDS: f64 = 0.3;
/// With less time than this left, there is no room to say anything more.
const MIN_SECONDS: f64 = 4.0;
/// How fast voices speak, a little on the slow side.
const WORDS_PER_SECOND: f64 = 2.3;

/// One description, and when in the video it belongs, in seconds.
#[derive(Debug, Clone, PartialEq)]
pub struct Cue {
    pub at: f64,
    pub text: String,
}

/// What was found in a video.
#[derive(Debug, Clone, PartialEq)]
pub struct Description {
    pub cues: Vec<Cue>,
    /// How long the video is.
    pub seconds: f64,
    /// Pictures the AI model couldn't describe.
    pub failed: usize,
    /// Stopped before the end by the user.
    pub stopped: bool,
    /// Why it ended early, if the local AI system or ffmpeg stopped working.
    pub problem: Option<String>,
}

impl Description {
    /// The descriptions as text, each after its time.
    pub fn text(&self) -> String {
        let line = |cue: &Cue| format!("{}: {}", crate::transcribe::clock((cue.at * 1000.0) as u64), cue.text);
        self.cues.iter().map(line).collect::<Vec<_>>().join("\n\n")
    }
}

/// What is happening, for the window.
pub enum Step {
    StartingOllama,
    /// How far through the video it is, from 0 to 1.
    Describing(f32),
}

/// What saving a copy of a video with its description is doing, and how far
/// through that it is, from 0 to 1.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SaveStep {
    Speaking(f32),
    Copying(f32),
}

pub fn is_video(path: &Path) -> bool {
    path.extension().is_some_and(|e| EXTENSIONS.iter().any(|v| e.eq_ignore_ascii_case(v)))
}

/// Where people can put ffmpeg themselves: an `ffmpeg` folder beside the settings.
pub fn own_folder() -> PathBuf {
    crate::store::data_dir().join("ffmpeg")
}

/// The ffmpeg program: the first found where it is usually installed, or in
/// [`own_folder`].
pub fn find_program() -> Option<PathBuf> {
    let own = own_folder().join(format!("ffmpeg{}", std::env::consts::EXE_SUFFIX));
    crate::platform::ffmpeg_programs().into_iter().chain([own]).find(|p| p.is_file())
}

struct Ran {
    status: ExitStatus,
    out: Vec<u8>,
    errors: String,
}

/// Runs ffmpeg on `video` until it ends, calling `waiting` often meanwhile.
/// Returns `None` if stopped.
fn run(
    program: &Path,
    before_input: &[&str],
    video: &Path,
    after_input: &[&OsStr],
    limit: Duration,
    control: &Control,
    waiting: &dyn Fn(),
) -> anyhow::Result<Option<Ran>> {
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        // Stops a console window flashing up.
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let mut child = command
        // Naming the format stops a playlist, or anything else that opens other
        // addresses, from being passed off as a video.
        .args(["-hide_banner", "-nostdin", "-protocol_whitelist", "file", "-f", "mov"])
        .args(before_input)
        .args([OsStr::new("-i"), video.as_os_str()])
        .args(after_input)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| tf("ffmpeg could not be started from {path}", &[("path", &program.display())]))?;
    // Both pipes are read as it runs, or it would wait for room in them.
    fn read_all(pipe: Option<impl Read + Send + 'static>) -> std::thread::JoinHandle<Vec<u8>> {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(pipe) = pipe {
                let _ = pipe.take(MAX_OUTPUT_BYTES).read_to_end(&mut bytes);
            }
            bytes
        })
    }
    let (out, errors) = (read_all(child.stdout.take()), read_all(child.stderr.take()));
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        let too_long = started.elapsed() > limit;
        if too_long || control.stopped() {
            let _ = child.kill();
            let _ = child.wait();
            if too_long {
                bail!(t("ffmpeg took too long to read the video"));
            }
            return Ok(None);
        }
        waiting();
        std::thread::sleep(Duration::from_millis(10));
    };
    let out = out.join().unwrap_or_default();
    let errors = String::from_utf8_lossy(&errors.join().unwrap_or_default()).into_owned();
    Ok(Some(Ran { status, out, errors }))
}

/// How long the video is, in seconds. Returns `None` if stopped.
fn length(program: &Path, video: &Path, control: &Control) -> anyhow::Result<Option<f64>> {
    // With nothing to make, ffmpeg says what is in the file and then complains.
    let Some(ran) = run(program, &[], video, &[], MAX_FFMPEG_TIME, control, &|| {})? else { return Ok(None) };
    let Some(seconds) = duration_in(&ran.errors) else {
        log::warn!("ffmpeg could not read the video: {}", last_line(&ran.errors));
        bail!(t("this isn't an MP4 or MOV video that can be read, or it is damaged"));
    };
    if !ran.errors.lines().any(|l| l.trim_start().starts_with("Stream #") && l.contains(" Video: ")) {
        bail!(t("there are no pictures in this file, only sound"));
    }
    if seconds > MAX_SECONDS {
        bail!(t("the video is longer than 12 hours"));
    }
    Ok(Some(seconds))
}

/// Reads a line such as `  Duration: 00:01:02.50, start: 0.000000, bitrate: 380 kb/s`.
fn duration_in(listing: &str) -> Option<f64> {
    let line = listing.lines().find_map(|l| l.trim_start().strip_prefix("Duration: "))?;
    let mut parts = line.split(',').next()?.split(':').map(|p| p.trim().parse::<f64>().ok());
    let (hours, minutes, seconds) = (parts.next()??, parts.next()??, parts.next()??);
    let total = hours * 3600.0 + minutes * 60.0 + seconds;
    (total > 0.0).then_some(total)
}

fn last_line(text: &str) -> &str {
    text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or_default()
}

/// The picture `at` seconds into the video, as a JPEG. `Ok(Some(None))` if
/// there isn't one, as can happen at the very end, and `None` if stopped.
fn picture(program: &Path, video: &Path, at: f64, control: &Control) -> anyhow::Result<Option<Option<Vec<u8>>>> {
    // No bigger than the AI model needs. JPEGs have the full range of colours,
    // which videos usually don't.
    const FILTER: &str = "scale=w='min(1024,iw)':h='min(1024,ih)':force_original_aspect_ratio=decrease:out_range=full,\
                          format=yuv420p";
    let at = format!("{at:.3}");
    #[rustfmt::skip]
    let make = [
        "-map", "0:v:0", "-frames:v", "1", "-vf", FILTER, "-c:v", "mjpeg", "-strict", "unofficial",
        "-q:v", "3", "-f", "image2pipe", "pipe:1",
    ];
    let make = make.map(OsStr::new);
    let Some(ran) = run(program, &["-v", "error", "-ss", &at], video, &make, MAX_FFMPEG_TIME, control, &|| {})? else {
        return Ok(None);
    };
    if !ran.status.success() || ran.out.is_empty() {
        log::warn!("No picture at {at} seconds ({}): {}", ran.status, last_line(&ran.errors));
        return Ok(Some(None));
    }
    Ok(Some(Some(ran.out)))
}

/// A tiny grey copy of a picture, for comparing it with others.
struct Thumbnail(Vec<u8>);

impl Thumbnail {
    const SIDE: u32 = 32;

    fn of(jpeg: &[u8]) -> anyhow::Result<Self> {
        let image = image::load_from_memory(jpeg).context(t("the image could not be decoded"))?;
        Ok(Self(image.thumbnail_exact(Self::SIDE, Self::SIDE).to_luma8().into_raw()))
    }

    /// All one shade, as when a video fades to black.
    fn is_blank(&self) -> bool {
        let (low, high) = self.0.iter().fold((u8::MAX, u8::MIN), |(low, high), p| (low.min(*p), high.max(*p)));
        high.saturating_sub(low) < 12
    }

    /// So like `other` that there is nothing new to say.
    fn is_like(&self, other: &Thumbnail) -> bool {
        let difference: u32 = self.0.iter().zip(&other.0).map(|(a, b)| u32::from(a.abs_diff(*b))).sum();
        difference < 3 * self.0.len() as u32
    }
}

/// How many words can be said in `seconds`, the time before the next picture
/// or the end of the video.
fn words_for(seconds: f64) -> usize {
    // More than this is a lecture, however long there is.
    ((seconds * WORDS_PER_SECOND) as usize).clamp(8, 60)
}

/// What to ask of each picture: in full, then, for models that return nothing
/// when given that, as moondream does, in brief. The last description isn't
/// given as context, because small models repeat it whatever is in the picture.
fn prompts(words: usize) -> [String; 2] {
    let full = format!(
        "Describe this scene for someone who is blind, in at most {words} words. Say only what you can clearly see: \
         the setting, what is happening, and any important text, quoted exactly. Mention people only if you can \
         clearly see them, and do not guess who they are. Do not start with \"The image shows\" or mention an image. \
         Write plain sentences without markdown, because your answer will be read aloud."
    );
    [full, "Describe this image in one short sentence.".to_owned()]
}

/// The description without "The image shows" at its start, which models say
/// even when asked not to, and which would be heard every few seconds.
fn without_opening(text: &str) -> String {
    static OPENING: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let opening = OPENING.get_or_init(|| {
        regex::Regex::new(r"^(?i:the|this) (?i:image|picture|photo|scene|video) (?i:shows|depicts|features) ")
            .expect("a valid pattern")
    });
    crate::text::capitalise(&opening.replace(text.trim(), ""))
}

/// Whole sentences of `text`, up to `words` words, and always at least one, so
/// that a model that says too much doesn't talk over what comes next.
fn shortened(text: &str, words: usize) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut kept = 0;
    let mut count = 0;
    let mut start = 0;
    for (i, _) in text.match_indices(' ').chain([(text.len(), "")]) {
        let ends = i == text.len() || text[..i].trim_end_matches(['"', '\'', '”', '’', ')']).ends_with(['.', '!', '?']);
        if ends {
            count += text[start..i].split_whitespace().count();
            if kept > 0 && count > words {
                break;
            }
            kept = i;
            start = i;
        }
    }
    text[..kept].to_owned()
}

/// Describes what is on screen every `interval` seconds, leaving out moments
/// that are blank or look the same as the last one described. If it is stopped
/// or something goes wrong partway, what was done is kept. `None` if it was
/// stopped before anything was.
pub fn describe(
    program: &Path,
    video: &Path,
    interval: u32,
    ai: &LocalAi,
    control: &Control,
    report: &dyn Fn(Step),
) -> anyhow::Result<Option<Description>> {
    let interval = interval.max(1);
    let Some(seconds) = length(program, video, control)? else { return Ok(None) };
    let mut describer = Describer::new(ai, &|| report(Step::StartingOllama))?;
    let mut found = Description { cues: Vec::new(), seconds, failed: 0, stopped: false, problem: None };
    let mut last: Option<Thumbnail> = None;
    let (mut pictures, mut missing) = (0, 0);
    let mut at = 0.0;
    while at < seconds {
        // The last description has to end when the video does.
        let time = (seconds - at).min(f64::from(interval));
        if at > 0.0 && time < MIN_SECONDS {
            break;
        }
        report(Step::Describing((at / seconds) as f32));
        let result =
            describe_moment(program, video, at, words_for(time), &mut describer, &mut last, &found.cues, control);
        match result {
            _ if control.stopped() => {
                found.stopped = true;
                break;
            }
            Ok(Moment::Missing) => {
                missing += 1;
                if missing == MAX_MISSING_IN_A_ROW {
                    found.problem = Some(t("The rest of the video could not be read.").to_owned());
                    break;
                }
            }
            Ok(Moment::NothingNew) => (pictures, missing) = (pictures + 1, 0),
            Ok(Moment::Described(text)) => {
                (pictures, missing) = (pictures + 1, 0);
                found.cues.push(Cue { at, text });
            }
            // Nothing works yet, so it is likely that nothing will.
            Err(e) if found.cues.is_empty() => return Err(e),
            Err(e) if e.is::<ModelProblem>() => {
                log::warn!("Left out the picture at {at} seconds: {e:#}");
                (pictures, missing) = (pictures + 1, 0);
                found.failed += 1;
            }
            Err(e) => {
                log::warn!("Describing a video ended early: {e:#}");
                found.problem = Some(crate::worker::sentence(&e));
                break;
            }
        }
        at += f64::from(interval);
    }
    if found.stopped && found.cues.is_empty() {
        return Ok(None);
    }
    if pictures == 0 {
        bail!(t("ffmpeg could not take any pictures from the video. The debug log has what it said"));
    }
    if found.cues.is_empty() {
        bail!(t("the video is blank, so there is nothing to describe"));
    }
    Ok(Some(found))
}

enum Moment {
    /// There is no picture there.
    Missing,
    /// It is blank, or looks or is described the same as the last one
    /// described. Also when stopped.
    NothingNew,
    Described(String),
}

#[allow(clippy::too_many_arguments)]
fn describe_moment(
    program: &Path,
    video: &Path,
    at: f64,
    words: usize,
    describer: &mut Describer,
    last: &mut Option<Thumbnail>,
    cues: &[Cue],
    control: &Control,
) -> anyhow::Result<Moment> {
    let Some(taken) = picture(program, video, at, control)? else { return Ok(Moment::NothingNew) };
    let Some(jpeg) = taken else { return Ok(Moment::Missing) };
    let small = Thumbnail::of(&jpeg)?;
    if small.is_blank() || last.as_ref().is_some_and(|last| small.is_like(last)) {
        return Ok(Moment::NothingNew);
    }
    let prompts = prompts(words);
    let said = describer.describe(&jpeg, &[&prompts[0], &prompts[1]])?;
    let text = shortened(&without_opening(&said), words);
    *last = Some(small);
    // Hearing the same words again says nothing new.
    if cues.last().is_some_and(|cue| cue.text == text) {
        return Ok(Moment::NothingNew);
    }
    Ok(Moment::Described(text))
}

/// Speaks each description with `sound_of` into an MP3 as long as the video,
/// silent in between. One that runs on delays the next, and one that would by
/// then be later than the description after it is left out, so the track never
/// falls far behind. `None` if stopped.
fn make_track(
    cues: &[Cue],
    seconds: f64,
    control: &Control,
    mut sound_of: impl FnMut(&str) -> anyhow::Result<Vec<Pcm>>,
    progress: &dyn Fn(f32),
) -> anyhow::Result<Option<Made>> {
    let mut track: Option<Track> = None;
    let mut left_out = 0;
    for (i, cue) in cues.iter().enumerate() {
        if control.stopped() {
            return Ok(None);
        }
        let end = track.as_ref().map_or(0.0, Track::seconds);
        let start = if end > 0.0 { cue.at.max(end + GAP_SECONDS) } else { cue.at };
        if cues.get(i + 1).is_some_and(|next| start >= next.at) {
            left_out += 1;
            continue;
        }
        for pcm in sound_of(&cue.text)? {
            let track = match &mut track {
                Some(track) => track,
                None => track.insert(Track::new(pcm.rate)?),
            };
            track.silence_until(start)?;
            track.push(&pcm)?;
        }
        progress((i + 1) as f32 / cues.len() as f32);
    }
    if control.stopped() {
        return Ok(None);
    }
    let mut track = track.context(t("there was nothing to save"))?;
    track.silence_until(seconds)?;
    let seconds = track.seconds();
    Ok(Some(Made { mp3: track.encoder.finish()?, seconds, left_out }))
}

/// A finished audio description.
struct Made {
    mp3: Vec<u8>,
    seconds: f64,
    /// Descriptions there was no time to say.
    left_out: usize,
}

/// Saves the audio description as an MP3. Returns how many descriptions were
/// left out, or `None` if stopped, in which case nothing is written.
pub fn save_track(
    description: &Description,
    path: &Path,
    control: &Control,
    sound_of: impl FnMut(&str) -> anyhow::Result<Vec<Pcm>>,
    progress: &dyn Fn(f32),
) -> anyhow::Result<Option<usize>> {
    let Some(made) = make_track(&description.cues, description.seconds, control, sound_of, progress)? else {
        return Ok(None);
    };
    let mut bytes = crate::id3::tag(&crate::id3::title_for(path));
    bytes.extend(made.mp3);
    audio::persist(audio::stage(&bytes, path)?, path)?;
    Ok(Some(made.left_out))
}

/// Mixes the video's first audio track with the description, as broadcasters
/// do: the video's sound is turned down while a description is spoken, and
/// comes back up after it. The limiter stops the two together from distorting.
const MIX: &str = "[0:a:0]aresample=48000:async=1:first_pts=0,aformat=channel_layouts=stereo[sound];\
                   [1:a:0]aresample=48000,aformat=channel_layouts=stereo,asplit=2[speech][cue];\
                   [sound][cue]sidechaincompress=threshold=0.01:ratio=10:attack=50:release=600[quieter];\
                   [quieter][speech]amix=inputs=2:duration=longest:normalize=0,alimiter=limit=0.95:level=0[mix]";

/// Saves a copy of `video` as `path`, of the same kind, with an extra audio
/// track after its own: its sound mixed with the audio description, or the
/// description alone if it has no sound. The pictures and sound already there
/// are copied as they are. Refused if the description isn't as
/// long as the video. Returns the same as [`save_track`].
pub fn save_with_video(
    program: &Path,
    video: &Path,
    description: &Description,
    path: &Path,
    control: &Control,
    sound_of: impl FnMut(&str) -> anyhow::Result<Vec<Pcm>>,
    report: &dyn Fn(SaveStep),
) -> anyhow::Result<Option<usize>> {
    // Looked at again, as the file could have changed since it was described.
    let Some(listing) = run(program, &[], video, &[], MAX_FFMPEG_TIME, control, &|| {})? else { return Ok(None) };
    let length = duration_in(&listing.errors).unwrap_or_default();
    if (length - description.seconds).abs() > SAME_LENGTH {
        bail!(t("the video has changed since it was described. Describe it again first"));
    }
    let speaking = |p| report(SaveStep::Speaking(p));
    let Some(made) = make_track(&description.cues, description.seconds, control, sound_of, &speaking)? else {
        return Ok(None);
    };
    if (made.seconds - length).abs() > SAME_LENGTH {
        bail!(tf(
            "the last description ends {seconds} seconds after the video does, so it wasn't added to it. Save Audio \
             Description can still save it as an MP3 file",
            &[("seconds", &format!("{:.1}", made.seconds - length))],
        ));
    }
    let track = tempfile::Builder::new()
        .prefix("commonspeech-")
        .suffix(".mp3")
        .tempfile()
        .context(t("could not create a temporary audio file"))?;
    std::fs::write(track.path(), &made.mp3).context(t("could not create a temporary audio file"))?;
    report(SaveStep::Copying(0.0));
    // Beside where it will go, so a failure can't spoil a file already there.
    let copy = audio::stage(&[], path)?;
    let own_tracks = audio_tracks_in(&listing.errors);
    let (codec, rate, purpose, title, handler) = (
        format!("-c:a:{own_tracks}"),
        format!("-b:a:{own_tracks}"),
        format!("-disposition:a:{own_tracks}"),
        format!("-metadata:s:a:{own_tracks}"),
        format!("-metadata:s:a:{own_tracks}"),
    );
    let kind = if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("mov")) { "mov" } else { "mp4" };
    // Phones add tracks of sensor readings, which can't all be copied, so only
    // pictures, sound and subtitles are.
    #[rustfmt::skip]
    let mut make = vec![
        OsStr::new("-f"), OsStr::new("mp3"), OsStr::new("-i"), track.path().as_os_str(),
        OsStr::new("-map"), OsStr::new("0:v"), OsStr::new("-map"), OsStr::new("0:a?"),
        OsStr::new("-map"), OsStr::new("0:s?"),
    ];
    if own_tracks > 0 {
        make.extend(["-filter_complex", MIX, "-map", "[mix]"].map(OsStr::new));
    } else {
        make.extend(["-map", "1:a:0"].map(OsStr::new));
    }
    #[rustfmt::skip]
    make.extend([
        OsStr::new("-c"), OsStr::new("copy"), OsStr::new(&codec), OsStr::new("aac"),
        OsStr::new(&rate), OsStr::new("192k"), OsStr::new(&purpose), OsStr::new("visual_impaired"),
        OsStr::new(&title), OsStr::new("title=Audio Description"),
        OsStr::new(&handler), OsStr::new("handler_name=Audio Description"),
        OsStr::new("-f"), OsStr::new(kind), OsStr::new("-y"), copy.path().as_os_str(),
    ]);
    // The copy ends up about as big as the video, as most of it is the same.
    let whole = std::fs::metadata(video).map_or(1, |m| m.len().max(1));
    let waiting = || {
        let written = std::fs::metadata(copy.path()).map_or(0, |m| m.len());
        report(SaveStep::Copying((written as f64 / whole as f64).min(1.0) as f32));
    };
    let Some(ran) = run(program, &["-v", "error"], video, &make, MAX_COPY_TIME, control, &waiting)? else {
        return Ok(None);
    };
    if !ran.status.success() {
        log::warn!("ffmpeg could not add the audio description ({}): {}", ran.status, last_line(&ran.errors));
        bail!(t("ffmpeg could not add the audio description to the video. The debug log has what it said"));
    }
    copy.persist(path).map_err(|e| e.error).context(t("could not save the video"))?;
    Ok(Some(made.left_out))
}

/// How many audio tracks ffmpeg says a file has.
fn audio_tracks_in(listing: &str) -> usize {
    listing.lines().filter(|l| l.trim_start().starts_with("Stream #") && l.contains(" Audio: ")).count()
}

/// An MP3 being made, and how much sound is in it.
struct Track {
    encoder: Mp3Encoder,
    rate: u32,
    samples: u64,
}

impl Track {
    fn new(rate: u32) -> anyhow::Result<Self> {
        Ok(Self { encoder: Mp3Encoder::new(rate)?, rate, samples: 0 })
    }

    fn seconds(&self) -> f64 {
        self.samples as f64 / f64::from(self.rate)
    }

    fn push(&mut self, pcm: &Pcm) -> anyhow::Result<()> {
        self.encoder.push(pcm)?;
        // As the encoder counts them, if it has to change the rate.
        self.samples += pcm.samples.len() as u64 * u64::from(self.rate) / u64::from(pcm.rate.max(1));
        Ok(())
    }

    /// Adds silence, a minute at most at a time, up to `seconds` from the start.
    fn silence_until(&mut self, seconds: f64) -> anyhow::Result<()> {
        let wanted = (seconds * f64::from(self.rate)) as u64;
        while self.samples < wanted {
            let count = (wanted - self.samples).min(u64::from(self.rate) * 60);
            self.push(&Pcm { samples: vec![0.0; count as usize], rate: self.rate })?;
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::store::AiKind;

    /// The real ffmpeg, or `None` to skip the test on a computer without it. CI
    /// sets REQUIRE_FFMPEG where it installs it, so there a skip is a failure.
    fn ffmpeg_or_skip() -> Option<PathBuf> {
        let found = find_program();
        assert!(found.is_some() || std::env::var_os("REQUIRE_FFMPEG").is_none(), "ffmpeg isn't installed");
        if found.is_none() {
            eprintln!("skipped: ffmpeg isn't installed");
        }
        found
    }

    fn cue(at: f64, text: &str) -> Cue {
        Cue { at, text: text.to_owned() }
    }

    #[test]
    fn knows_videos_by_name() {
        assert!(is_video(Path::new("a.MP4")) && is_video(Path::new("b c.mov")));
        assert!(!is_video(Path::new("a.mp3")) && !is_video(Path::new("mp4")));
    }

    #[test]
    fn reads_how_long_a_video_is() {
        assert_eq!(duration_in("Input #0\n  Duration: 01:02:03.50, start: 0.0, bitrate: 1 kb/s"), Some(3723.5));
        assert_eq!(duration_in("  Duration: N/A, start: 0.0"), None);
        assert_eq!(duration_in("  Duration: 00:00:00.00, start: 0.0"), None);
        assert_eq!(duration_in("Invalid data found"), None);
    }

    #[test]
    fn long_descriptions_end_at_a_sentence() {
        assert_eq!(shortened("One two. Three four. Five six.", 4), "One two. Three four.");
        assert_eq!(shortened("One two three four. Five.", 2), "One two three four.", "never less than a sentence");
        assert_eq!(shortened("A sign says \"Stop.\" A car waits.", 4), "A sign says \"Stop.\"");
        assert_eq!(shortened(" No full\n\nstop ", 9), "No full stop");
        assert_eq!(shortened("", 9), "");
        assert_eq!((words_for(5.0), words_for(10.0), words_for(60.0)), (11, 23, 60));
    }

    #[test]
    fn descriptions_start_with_what_is_there() {
        assert_eq!(without_opening("The image shows a red bus. The image is dark."), "A red bus. The image is dark.");
        assert_eq!(without_opening(" This scene depicts \"Hi\"."), "\"Hi\".");
        assert_eq!(without_opening("The imagery is bold."), "The imagery is bold.");
    }

    #[test]
    fn descriptions_are_shown_with_their_times() {
        let cues = vec![cue(0.0, "A dog."), cue(70.0, "A cat.")];
        let found = Description { cues, seconds: 90.0, failed: 0, stopped: false, problem: None };
        assert_eq!(found.text(), "0:00: A dog.\n\n1:10: A cat.");
    }

    fn jpeg(shade: impl Fn(u32, u32) -> u8) -> Vec<u8> {
        let image = image::RgbImage::from_fn(64, 64, |x, y| image::Rgb([shade(x, y); 3]));
        crate::vision::encode_jpeg(&image.into()).unwrap()
    }

    #[test]
    fn blank_and_unchanged_pictures_are_told_apart() {
        let half = Thumbnail::of(&jpeg(|x, _| if x < 32 { 0 } else { 200 })).unwrap();
        let brighter = Thumbnail::of(&jpeg(|x, _| if x < 32 { 1 } else { 202 })).unwrap();
        let other = Thumbnail::of(&jpeg(|_, y| if y < 32 { 0 } else { 200 })).unwrap();
        assert!(Thumbnail::of(&jpeg(|_, _| 0)).unwrap().is_blank());
        assert!(!half.is_blank());
        assert!(half.is_like(&brighter));
        assert!(!half.is_like(&other));
        assert!(Thumbnail::of(b"not a picture").is_err());
    }

    fn described(cues: &[Cue], seconds: f64) -> Description {
        Description { cues: cues.to_vec(), seconds, failed: 0, stopped: false, problem: None }
    }

    /// How loud a tone of `hertz` is in the half second from `at`.
    fn strength(pcm: &Pcm, hertz: f64, at: f64) -> f64 {
        let rate = f64::from(pcm.rate);
        let start = (at * rate) as usize;
        let part = &pcm.samples[start..start + pcm.rate as usize / 2];
        let (sin, cos) = part.iter().enumerate().fold((0.0, 0.0), |(sin, cos), (i, sample)| {
            let angle = std::f64::consts::TAU * hertz * i as f64 / rate;
            (sin + f64::from(*sample) * angle.sin(), cos + f64::from(*sample) * angle.cos())
        });
        2.0 * f64::hypot(sin, cos) / part.len() as f64
    }

    /// Each description's text is how many seconds of tone it makes.
    fn save_tones(cues: &[Cue], seconds: f64, path: &Path, control: &Control) -> anyhow::Result<Option<usize>> {
        let tone = |text: &str| {
            let seconds: f64 = text.parse()?;
            let samples = (0..(22050.0 * seconds) as usize).map(|i| (i as f32 * 0.05).sin() * 0.5).collect();
            Ok(vec![Pcm { samples, rate: 22050 }])
        };
        save_track(&described(cues, seconds), path, control, tone, &|_| {})
    }

    /// Whether there is sound in the tenth of a second around `at`.
    fn sounds_at(pcm: &Pcm, at: f64) -> bool {
        let middle = (at * f64::from(pcm.rate)) as usize;
        let around = pcm.rate as usize / 20;
        pcm.samples[middle.saturating_sub(around)..middle + around].iter().any(|s| s.abs() > 0.1)
    }

    #[test]
    fn descriptions_are_spoken_at_their_times_in_a_track_as_long_as_the_video() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("track.mp3");
        let cues = [cue(1.0, "1"), cue(5.0, "2")];
        assert_eq!(save_tones(&cues, 10.0, &path, &Control::default()).unwrap(), Some(0));
        assert!(crate::id3::made_here(&path));
        let pcm = audio::decode(std::fs::read(&path).unwrap()).unwrap();
        let length = pcm.samples.len() as f64 / f64::from(pcm.rate);
        assert!((length - 10.0).abs() < 0.2, "{length}");
        for (at, sound) in [(0.5, false), (1.5, true), (3.0, false), (4.7, false), (6.0, true), (8.0, false)] {
            assert_eq!(sounds_at(&pcm, at), sound, "{at}");
        }
    }

    #[test]
    fn a_long_description_delays_the_next_and_replaces_one_it_covers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("track.mp3");
        // The first lasts until 5, past both the second and the third's time.
        let cues = [cue(0.0, "5"), cue(2.0, "1"), cue(4.0, "1"), cue(8.0, "1")];
        assert_eq!(save_tones(&cues, 10.0, &path, &Control::default()).unwrap(), Some(1));
        let pcm = audio::decode(std::fs::read(&path).unwrap()).unwrap();
        for (at, sound) in [(4.5, true), (5.8, true), (7.0, false), (8.5, true)] {
            assert_eq!(sounds_at(&pcm, at), sound, "{at}");
        }
    }

    #[test]
    fn a_stopped_or_failed_track_leaves_the_old_file_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("track.mp3");
        std::fs::write(&path, b"old").unwrap();
        let stopped = Control::default();
        stopped.request_stop();
        assert_eq!(save_tones(&[cue(0.0, "1")], 2.0, &path, &stopped).unwrap(), None);
        assert!(save_tones(&[cue(0.0, "1"), cue(1.0, "broken")], 2.0, &path, &Control::default()).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1, "no temporary files are left");
    }

    /// A stand-in for ffmpeg, for a video of `seconds` seconds. The picture at
    /// each time is the file of that name, such as `5.000`, in `dir`.
    #[cfg(unix)]
    pub(crate) fn stand_in_ffmpeg(dir: &Path, seconds: u32) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let program = dir.join("ffmpeg");
        let script = format!(
            "#!/bin/sh\nat=''\nwhile [ $# -gt 0 ]; do [ \"$1\" = -ss ] && at=\"$2\"; last=\"$1\"; shift; done\n\
             if [ -n \"$at\" ]; then exec cat \"{}/$at\"; fi\n\
             case \"$last\" in *.tmp) echo copied > \"$last\"; exit 0;; esac\n\
             echo '  Duration: 00:00:{seconds:02}.00, start: 0.000000, bitrate: 380 kb/s' >&2\n\
             echo '  Stream #0:0[0x1]: Video: h264' >&2\nexit 1\n",
            dir.display()
        );
        std::fs::write(&program, script).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        for (at, left) in [(5, 0), (10, 0), (15, 200)] {
            let shade = move |x: u32, _| if x < 32 { left } else { 200 - left };
            std::fs::write(dir.join(format!("{at}.000")), jpeg(shade)).unwrap();
        }
        std::fs::write(dir.join("0.000"), jpeg(|_, _| 0)).unwrap();
        program
    }

    /// Black, then two pictures the same, then another: only two are worth
    /// asking about, and as the answers are the same, only one worth saying.
    #[cfg(unix)]
    #[test]
    fn only_what_is_new_is_described() {
        let dir = tempfile::tempdir().unwrap();
        let program = stand_in_ffmpeg(dir.path(), 20);
        let (address, requests) =
            crate::vision::mock_server(r#"{"models":[{"name":"moondream"}],"response":"**A wall.**"}"#);
        let ai = LocalAi { kind: AiKind::Ollama, address, model: String::new() };
        let steps = std::cell::RefCell::new(Vec::new());
        let report = |step| {
            if let Step::Describing(p) = step {
                steps.borrow_mut().push(p);
            }
        };
        let video = Path::new("/v.mp4");
        let found = describe(&program, video, 5, &ai, &Control::default(), &report).unwrap().unwrap();
        assert_eq!(found.cues, [cue(5.0, "A wall.")]);
        assert_eq!((found.seconds, found.failed, found.stopped), (20.0, 0, false));
        assert_eq!(*steps.borrow(), [0.0, 0.25, 0.5, 0.75]);
        assert_eq!(requests.try_iter().filter(|r| r.contains("/api/generate")).count(), 2);

        let stopped = Control::default();
        stopped.request_stop();
        assert_eq!(describe(&program, video, 5, &ai, &stopped, &|_| {}).unwrap(), None);
    }

    /// Pictures only at 5, 10 and 15 seconds of a 58-second video, and too
    /// little time left at 55 to say anything.
    #[cfg(unix)]
    #[test]
    fn a_video_that_cannot_be_read_to_the_end_is_not_called_finished() {
        let dir = tempfile::tempdir().unwrap();
        let program = stand_in_ffmpeg(dir.path(), 58);
        let (address, _requests) =
            crate::vision::mock_server(r#"{"models":[{"name":"moondream"}],"response":"A wall."}"#);
        let ai = LocalAi { kind: AiKind::Ollama, address, model: String::new() };
        let run = |program: &Path| {
            let steps = std::cell::Cell::new(0);
            let count = |_| steps.set(steps.get() + 1);
            let found = describe(program, Path::new("/v.mp4"), 5, &ai, &Control::default(), &count).unwrap().unwrap();
            (found, steps.get())
        };
        let (found, _) = run(&program);
        assert_eq!(found.problem.as_deref(), Some("The rest of the video could not be read."));
        assert_eq!(found.cues, [cue(5.0, "A wall.")]);
        // 18 seconds: 15 is the last multiple of 5, with only 3 seconds left.
        let (found, steps) = run(&stand_in_ffmpeg(dir.path(), 18));
        assert_eq!((found.problem, steps), (None, 3));
    }

    /// The real ffmpeg, if this computer has it: a wrong file is refused, and a
    /// playlist can't be passed off as a video.
    #[test]
    fn real_ffmpeg_reads_only_videos() {
        let Some(program) = ffmpeg_or_skip() else { return };
        let dir = tempfile::tempdir().unwrap();
        let control = Control::default();
        let (video, sound) = (dir.path().join("a b.mov"), dir.path().join("sound.mov"));
        for (source, path) in [("testsrc=duration=3:size=1500x300:rate=5", &video), ("sine=duration=1", &sound)] {
            let made = Command::new(&program)
                .args(["-v", "error", "-nostdin", "-f", "lavfi", "-i", source])
                .arg(path)
                .status()
                .unwrap();
            assert!(made.success());
        }
        assert_eq!(length(&program, &video, &control).unwrap(), Some(3.0));
        let taken = picture(&program, &video, 1.0, &control).unwrap().unwrap().unwrap();
        let image = image::load_from_memory(&taken).unwrap();
        assert_eq!((image.width(), image.height()), (1024, 205));
        assert_eq!(picture(&program, &video, 60.0, &control).unwrap(), Some(None), "past the end");

        assert!(length(&program, &sound, &control).unwrap_err().to_string().contains("only sound"));
        let playlist = dir.path().join("playlist.mp4");
        std::fs::write(&playlist, "#EXTM3U\n#EXTINF:1,\nhttp://127.0.0.1:9/a.ts\n").unwrap();
        assert!(length(&program, &playlist, &control).unwrap_err().to_string().contains("isn't an MP4 or MOV"));
    }

    /// The real ffmpeg, if this computer has it: the description is added after
    /// the video's own sound, but only if it ends when the video does.
    #[test]
    fn real_ffmpeg_adds_the_description_as_an_extra_track() {
        let Some(program) = ffmpeg_or_skip() else { return };
        let version = Command::new(&program).arg("-version").output().unwrap().stdout;
        let version = String::from_utf8_lossy(&version);
        let dir = tempfile::tempdir().unwrap();
        let control = Control::default();
        let tone = |text: &str| {
            let samples = (0..(22050.0 * text.parse::<f64>()?) as usize).map(|i| (i as f32 * 0.05).sin() * 0.5);
            Ok(vec![Pcm { samples: samples.collect(), rate: 22050 }])
        };
        // With sound of its own, and without.
        for (name, sound, tracks) in [("a.mov", true, 2), ("b.mp4", false, 1)] {
            let video = dir.path().join(name);
            let mut make = Command::new(&program);
            make.args(["-v", "error", "-nostdin", "-f", "lavfi", "-i", "testsrc=duration=4:size=64x64:rate=5"]);
            if sound {
                make.args(["-f", "lavfi", "-i", "sine=duration=4"]);
            }
            assert!(make.arg(&video).status().unwrap().success());
            let before = std::fs::read(&video).unwrap();
            let seconds = length(&program, &video, &control).unwrap().unwrap();

            let out = dir.path().join(format!("out {name}"));
            let fits = described(&[cue(1.0, "1")], seconds);
            let saved = save_with_video(&program, &video, &fits, &out, &control, tone, &|_| {}).unwrap();
            assert_eq!(saved, Some(0));
            let listing = run(&program, &[], &out, &[], MAX_FFMPEG_TIME, &control, &|| {}).unwrap().unwrap().errors;
            assert_eq!(audio_tracks_in(&listing), tracks, "{listing}");
            assert!(listing.contains("Audio Description"), "{listing}");
            // Only MP4 has somewhere to say what the track is for, and ffmpeg 4
            // (in Ubuntu 22.04) doesn't show it. The track's name is always there.
            let says_purpose = name.ends_with(".mp4") && !version.starts_with("ffmpeg version 4.");
            assert_eq!(listing.contains("(visual impaired)"), says_purpose, "{version}{listing}");
            assert!((duration_in(&listing).unwrap() - seconds).abs() <= 0.15, "{listing}");
            assert_eq!(std::fs::read(&video).unwrap(), before, "the original isn't touched");

            // What is in the new track: the video's 440 Hz, turned down while
            // the description's 175 Hz is there, from 1 to 2 seconds.
            let wav = dir.path().join("track.wav");
            let map = format!("0:a:{}", tracks - 1);
            let mut take = Command::new(&program);
            take.args(["-v", "error", "-nostdin", "-i"]).arg(&out).args(["-map", &map]).arg(&wav);
            assert!(take.status().unwrap().success());
            let pcm = audio::decode(std::fs::read(&wav).unwrap()).unwrap();
            std::fs::remove_file(&wav).unwrap();
            let speech = 0.05 * 22050.0 / std::f64::consts::TAU;
            assert!(strength(&pcm, speech, 1.4) > 0.3, "the description is heard");
            assert!(strength(&pcm, speech, 0.3) < 0.02 && strength(&pcm, speech, 3.4) < 0.02);
            let [first, during, after] = [0.3, 1.4, 3.4].map(|at| strength(&pcm, 440.0, at));
            if sound {
                assert!((0.08..0.2).contains(&first), "the video's sound is as loud as it was: {first}");
                assert!(during < first * 0.5 && during > first * 0.02, "turned down: {first} to {during}");
                assert!(after > first * 0.8, "and back up: {after}");
            } else {
                assert!(first < 0.02, "there is no other sound: {first}");
            }

            // A file already there is kept when the description is too long.
            std::fs::write(&out, b"old").unwrap();
            let too_long = described(&[cue(3.0, "3")], seconds);
            let error = save_with_video(&program, &video, &too_long, &out, &control, tone, &|_| {}).unwrap_err();
            assert!(error.to_string().contains("2.0 seconds after the video"), "{error}");
            let changed = described(&[cue(1.0, "1")], 9.0);
            assert!(save_with_video(&program, &video, &changed, &out, &control, tone, &|_| {}).is_err());
            assert_eq!(std::fs::read(&out).unwrap(), b"old");
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 4, "no temporary files are left");
    }

    /// A copy that is written in two halves is seen to be half done.
    #[cfg(unix)]
    #[test]
    fn copying_a_video_says_how_far_it_has_got() {
        let dir = tempfile::tempdir().unwrap();
        let program = stand_in_ffmpeg(dir.path(), 4);
        let script = std::fs::read_to_string(&program).unwrap();
        let halves = "printf 12345 > \"$last\"; sleep 0.5; printf 67890 >> \"$last\"";
        assert!(script.contains("echo copied > \"$last\""));
        std::fs::write(&program, script.replace("echo copied > \"$last\"", halves)).unwrap();
        let (video, out) = (dir.path().join("a.mp4"), dir.path().join("b.mp4"));
        std::fs::write(&video, b"1234567890").unwrap();
        let steps = std::cell::RefCell::new(Vec::new());
        let report = |step| steps.borrow_mut().push(step);
        let tone = |_: &str| Ok(vec![Pcm { samples: vec![0.1; 22050], rate: 22050 }]);
        let found = described(&[cue(1.0, "Hello.")], 4.0);
        save_with_video(&program, &video, &found, &out, &Control::default(), tone, &report).unwrap().unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), b"1234567890");
        let steps = steps.into_inner();
        assert_eq!(steps[..2], [SaveStep::Speaking(1.0), SaveStep::Copying(0.0)]);
        assert!(steps.contains(&SaveStep::Copying(0.5)), "{steps:?}");
    }

    /// Describes a real video with the real local AI system:
    /// `E2E_VIDEO=clip.mp4 cargo test real_video -- --ignored --nocapture`.
    /// `E2E_MODEL` chooses the model.
    #[test]
    #[ignore]
    fn real_video_description() {
        let video = PathBuf::from(std::env::var("E2E_VIDEO").expect("set E2E_VIDEO to a video"));
        let ai = LocalAi {
            kind: AiKind::Ollama,
            address: AiKind::Ollama.default_address().to_owned(),
            model: std::env::var("E2E_MODEL").unwrap_or_default(),
        };
        let program = find_program().expect("ffmpeg is installed");
        let found = describe(&program, &video, DEFAULT_INTERVAL, &ai, &Control::default(), &|_| {}).unwrap().unwrap();
        println!("{}\n{found:?}", found.text());
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("track.mp3");
        let speak = |text: &str| Ok(vec![audio::decode(crate::platform::synthesize(text, "")?)?]);
        save_track(&found, &out, &Control::default(), speak, &|_| {}).unwrap().unwrap();
        let pcm = audio::decode(std::fs::read(&out).unwrap()).unwrap();
        let length = pcm.samples.len() as f64 / f64::from(pcm.rate);
        println!("the track is {length:.1} seconds, and the video {:.1}", found.seconds);
        assert!(length >= found.seconds - 0.2);
        let copy = dir.path().join("copy.mov");
        let saved = save_with_video(&program, &video, &found, &copy, &Control::default(), speak, &|_| {});
        println!("adding it to the video: {saved:?}");
        assert!(saved.is_ok());
    }
}
