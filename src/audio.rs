//! Turning speech into sound: decoding what the voices produce, playing it,
//! and encoding it as MP3. Also opens audio files (MP3, WAV, WMA) to play.

use std::io::{Cursor, Write};
use std::num::NonZero;
use std::path::Path;
use std::sync::Arc;

use anyhow::Context;

use crate::i18n::{t, tf};

/// Decoded mono audio.
#[derive(Debug, Clone, PartialEq)]
pub struct Pcm {
    pub samples: Vec<f32>,
    pub rate: u32,
}

/// Decodes WAV or MP3 bytes into mono samples.
pub fn decode(bytes: Vec<u8>) -> anyhow::Result<Pcm> {
    use rodio::Source;
    let decoder = rodio::Decoder::new(Cursor::new(bytes)).context(t("the speech audio could not be decoded"))?;
    let channels = usize::from(decoder.channels().get());
    let rate = decoder.sample_rate().get();
    let interleaved: Vec<f32> = decoder.collect();
    let samples = if channels <= 1 {
        interleaved
    } else {
        interleaved.chunks(channels).map(|frame| frame.iter().sum::<f32>() / frame.len() as f32).collect()
    };
    Ok(Pcm { samples, rate })
}

/// Every ASF file, and so every WMA file, starts with this GUID.
const ASF_HEADER: [u8; 16] =
    [0x30, 0x26, 0xB2, 0x75, 0x8E, 0x66, 0xCF, 0x11, 0xA6, 0xD9, 0x00, 0xAA, 0x00, 0x62, 0xCE, 0x6C];

fn cant_decode() -> &'static str {
    t("this isn't audio that can be played, or it is damaged")
}

/// Opens an audio file to be decoded as it is read: WMA with karbon-audio,
/// anything else (MP3, WAV) with rodio. What it holds decides, not its name.
pub fn open_file(path: &Path) -> anyhow::Result<Box<dyn rodio::Source + Send>> {
    use std::io::{Read, Seek};
    let mut file = std::fs::File::open(path).context(t("the file could not be opened"))?;
    let mut start = [0; 16];
    let is_asf = file.read_exact(&mut start).is_ok() && start == ASF_HEADER;
    file.rewind().context(t("the file could not be read"))?;
    if is_asf {
        return Ok(Box::new(WmaSource::open(Box::new(file))?));
    }
    Ok(Box::new(rodio::Decoder::try_from(file).context(cant_decode())?))
}

/// The same as [`open_file`], for audio already in memory, such as from a zip.
pub fn open_bytes(bytes: Vec<u8>) -> anyhow::Result<Box<dyn rodio::Source + Send>> {
    if bytes.starts_with(&ASF_HEADER) {
        return Ok(Box::new(WmaSource::open(Box::new(Cursor::new(bytes)))?));
    }
    let len = bytes.len() as u64;
    let decoder = rodio::Decoder::builder().with_data(Cursor::new(bytes)).with_byte_len(len).build();
    Ok(Box::new(decoder.context(cant_decode())?))
}

/// WMA, decoded a block at a time into interleaved samples for rodio.
struct WmaSource {
    decoder: Box<dyn karbon_audio::decoder::AudioDecoder>,
    channels: rodio::ChannelCount,
    rate: rodio::SampleRate,
    total: Option<std::time::Duration>,
    block: Vec<f32>,
    at: usize,
    done: bool,
}

impl WmaSource {
    fn open(source: Box<dyn karbon_audio::decoder::ReadSeek>) -> anyhow::Result<Self> {
        use karbon_audio::decoder::{DecoderOptions, SampleFormat, open_audio_decoder_from};
        // Its own errors are in French, so they go to the log, not the user.
        let decoder = open_audio_decoder_from(source, DecoderOptions::default()).map_err(|e| {
            log::warn!("WMA decoder: {e}");
            anyhow::anyhow!(t(
                "this WMA file can't be played: it may use a kind of WMA that isn't supported, or be damaged"
            ))
        })?;
        let spec = decoder.spec();
        if matches!(spec.format, SampleFormat::Dsd) {
            anyhow::bail!(cant_decode());
        }
        let channels = NonZero::new(spec.channels).context(cant_decode())?;
        let rate = NonZero::new(spec.sample_rate).context(cant_decode())?;
        let total = decoder
            .total_frames()
            .map(|frames| std::time::Duration::from_secs_f64(frames as f64 / f64::from(spec.sample_rate)));
        Ok(Self { decoder, channels, rate, total, block: Vec::new(), at: 0, done: false })
    }

    /// Fills `block` with the next block's samples. False at the end, or at
    /// damage, after which what was decoded still plays.
    fn refill(&mut self) -> bool {
        use karbon_audio::decoder::AudioPlanes;
        self.block.clear();
        self.at = 0;
        while self.block.is_empty() {
            let block = match self.decoder.next_block() {
                Ok(Some(block)) => block,
                Ok(None) => return false,
                Err(e) => {
                    log::warn!("WMA decoding stopped early: {e}");
                    return false;
                }
            };
            let channels = usize::from(self.channels.get());
            match block.planes {
                AudioPlanes::Float(planes) if holds_block(planes, channels, block.frames) => {
                    for i in 0..block.frames {
                        self.block.extend(planes[..channels].iter().map(|plane| plane[i]));
                    }
                }
                AudioPlanes::Int(planes) if holds_block(planes, channels, block.frames) => {
                    let bits = match block.spec.format {
                        karbon_audio::decoder::SampleFormat::Int { bits } => bits.clamp(1, 32),
                        _ => 16,
                    };
                    let scale = 1.0 / (1u64 << (bits - 1)) as f32;
                    for i in 0..block.frames {
                        self.block.extend(planes[..channels].iter().map(|plane| plane[i] as f32 * scale));
                    }
                }
                _ => {
                    log::warn!("WMA decoding stopped early: a block didn't match the stream's {channels} channels");
                    return false;
                }
            }
        }
        true
    }
}

/// Whether there is a plane for every channel, each holding the whole block,
/// so that reading them can't go past the end.
fn holds_block<T>(planes: &[Vec<T>], channels: usize, frames: usize) -> bool {
    planes.len() >= channels && planes[..channels].iter().all(|plane| plane.len() >= frames)
}

impl Iterator for WmaSource {
    type Item = rodio::Sample;

    fn next(&mut self) -> Option<Self::Item> {
        if self.at == self.block.len() && (self.done || !self.refill()) {
            self.done = true;
            return None;
        }
        self.at += 1;
        Some(self.block[self.at - 1] as rodio::Sample)
    }
}

impl rodio::Source for WmaSource {
    fn current_span_len(&self) -> Option<usize> {
        // Blocks always hold whole frames, so the channel count never shifts.
        None
    }

    fn channels(&self) -> rodio::ChannelCount {
        self.channels
    }

    fn sample_rate(&self) -> rodio::SampleRate {
        self.rate
    }

    fn total_duration(&self) -> Option<std::time::Duration> {
        self.total
    }
}

/// Linear interpolation, which is plenty for speech.
fn resample(pcm: &Pcm, rate: u32) -> Vec<f32> {
    let count = (pcm.samples.len() as u64 * u64::from(rate) / u64::from(pcm.rate.max(1))) as usize;
    (0..count)
        .map(|i| {
            let at = i as f64 * f64::from(pcm.rate) / f64::from(rate);
            let index = at as usize;
            let next = pcm.samples.get(index + 1).or(pcm.samples.get(index)).copied().unwrap_or(0.0);
            let this = pcm.samples.get(index).copied().unwrap_or(0.0);
            this + (next - this) * at.fract() as f32
        })
        .collect()
}

fn lame_err(e: &dyn std::fmt::Display) -> anyhow::Error {
    anyhow::anyhow!(tf("MP3 encoder error: {error}", &[("error", &e)]))
}

/// Encodes speech as a 128 kbit/s mono MP3 a piece at a time, so only the
/// compressed sound is kept, not the whole recording. All the pieces come from
/// one voice, so they should share a sample rate, but services don't promise
/// that, so any that differs is resampled to the first one's rate.
pub struct Mp3Encoder {
    encoder: mp3lame_encoder::Encoder,
    rate: u32,
    out: Vec<u8>,
}

impl Mp3Encoder {
    pub fn new(rate: u32) -> anyhow::Result<Self> {
        use mp3lame_encoder::{Bitrate, Builder, Quality};
        let mut builder = Builder::new().context(t("could not start the MP3 encoder"))?;
        builder.set_num_channels(1).map_err(|e| lame_err(&e))?;
        builder.set_sample_rate(rate).map_err(|e| lame_err(&e))?;
        builder.set_brate(Bitrate::Kbps128).map_err(|e| lame_err(&e))?;
        builder.set_quality(Quality::Good).map_err(|e| lame_err(&e))?;
        let encoder = builder.build().map_err(|e| lame_err(&e))?;
        Ok(Self { encoder, rate, out: Vec::new() })
    }

    pub fn push(&mut self, pcm: &Pcm) -> anyhow::Result<()> {
        let resampled;
        let samples = if pcm.rate == self.rate {
            &pcm.samples
        } else {
            resampled = resample(pcm, self.rate);
            &resampled
        };
        let samples: Vec<i16> = samples.iter().map(|s| (s.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16).collect();
        for block in samples.chunks(1152 * 64) {
            self.out.reserve(mp3lame_encoder::max_required_buffer_size(block.len()));
            self.encoder.encode_to_vec(mp3lame_encoder::MonoPcm(block), &mut self.out).map_err(|e| lame_err(&e))?;
        }
        Ok(())
    }

    pub fn finish(mut self) -> anyhow::Result<Vec<u8>> {
        self.out.reserve(7200);
        // Not `FlushNoGap`, which leaves out the sound LAME is still holding:
        // the last tenth of a second or so.
        self.encoder.flush_to_vec::<mp3lame_encoder::FlushGap>(&mut self.out).map_err(|e| lame_err(&e))?;
        // LAME starts the audio with an empty frame, filled in here now the
        // length is known, so that players show the right duration.
        let mut info = Vec::with_capacity(self.encoder.lame_tag_size());
        if self.encoder.lame_tag_encode_to_vec(&mut info).is_some() && info.len() <= self.out.len() {
            self.out[..info.len()].copy_from_slice(&info);
        }
        Ok(self.out)
    }
}

/// Encodes speech as a 128 kbit/s mono MP3.
#[cfg(test)]
pub fn encode_mp3(pcm: &Pcm) -> anyhow::Result<Vec<u8>> {
    let mut encoder = Mp3Encoder::new(pcm.rate)?;
    encoder.push(pcm)?;
    encoder.finish()
}

/// Writes MP3 bytes to a temporary file beside `path`, ready to be moved into
/// place with [`persist`]. Dropped instead, the temporary file is deleted. Who
/// can read it is as for any new file, or as it was for a file it replaces;
/// temporary files are otherwise private to their owner.
pub fn stage(bytes: &[u8], path: &Path) -> anyhow::Result<tempfile::NamedTempFile> {
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let mut builder = tempfile::Builder::new();
    builder.prefix(".commonspeech-").suffix(".tmp");
    #[cfg(unix)]
    {
        // The system takes away what the user's umask says to.
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o666));
    }
    let mut file =
        builder.tempfile_in(dir).with_context(|| tf("could not write to {path}", &[("path", &dir.display())]))?;
    crate::unfinished::note(file.path());
    #[cfg(unix)]
    if let Ok(existing) = std::fs::metadata(path)
        && existing.is_file()
        && let Err(e) = file.as_file().set_permissions(existing.permissions())
    {
        log::warn!("Could not keep the permissions of {}: {e}", path.display());
    }
    file.write_all(bytes).context(t("could not write the MP3 file"))?;
    file.flush().context(t("could not write the MP3 file"))?;
    Ok(file)
}

/// Moves a file made by [`stage`] into place, replacing any file at `path`.
pub fn persist(file: tempfile::NamedTempFile, path: &Path) -> anyhow::Result<()> {
    file.persist(path).map_err(|e| e.error).context(t("could not save the MP3 file"))?;
    Ok(())
}

/// Moves any file at `path` aside, beside it, so it can be put back with
/// `TempPath::persist` if what replaces it can't all be saved. Dropped instead,
/// the old file is deleted. `None` if there was no file.
pub fn move_aside(path: &Path) -> anyhow::Result<Option<tempfile::TempPath>> {
    let Ok(metadata) = std::fs::symlink_metadata(path) else { return Ok(None) };
    let name = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
    // Windows would move a folder aside too, but couldn't delete it afterwards.
    if metadata.is_dir() {
        anyhow::bail!(tf("{name} is a folder, so it can't be replaced with an MP3 file", &[("name", &name)]));
    }
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let aside = tempfile::Builder::new()
        .prefix(".commonspeech-")
        .suffix(".old")
        .tempfile_in(dir)
        .with_context(|| tf("could not write to {path}", &[("path", &dir.display())]))?
        .into_temp_path();
    std::fs::rename(path, &aside)
        .with_context(|| tf("{name} could not be replaced. It may be open in another program", &[("name", &name)]))?;

    Ok(Some(aside))
}

/// Writes an MP3 file all at once: into a temporary file beside it, then moved
/// into place, so a failure can't leave half a file or spoil an existing one.
/// The app saves speech a piece at a time instead; tests make files with this.
#[cfg(test)]
pub fn save_mp3(pcm: &Pcm, path: &Path) -> anyhow::Result<()> {
    persist(stage(&encode_mp3(pcm)?, path)?, path)
}

/// Plays speech through the default output device.
pub struct Playback {
    _device: rodio::MixerDeviceSink,
    player: Arc<rodio::Player>,
}

impl Playback {
    pub fn open() -> anyhow::Result<Self> {
        let mut device =
            rodio::DeviceSinkBuilder::open_default_sink().context(t("no audio output device is available"))?;
        device.log_on_drop(false);
        let player = Arc::new(rodio::Player::connect_new(device.mixer()));
        Ok(Self { _device: device, player })
    }

    pub fn append(&self, pcm: Pcm) {
        let Some(rate) = NonZero::new(pcm.rate) else { return };
        self.player.append(rodio::buffer::SamplesBuffer::new(NonZero::<u16>::MIN, rate, pcm.samples));
    }

    /// Plays a whole sound, such as a file being decoded as it goes.
    pub fn append_source(&self, source: impl rodio::Source + Send + 'static) {
        self.player.append(source);
    }

    /// Pieces queued or playing.
    pub fn queued(&self) -> usize {
        self.player.len()
    }

    /// A handle another thread can use to pause or stop playback.
    pub fn player(&self) -> Arc<rodio::Player> {
        self.player.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(rate: u32, seconds: f32) -> Pcm {
        let samples = (0..(rate as f32 * seconds) as usize)
            .map(|i| (i as f32 / rate as f32 * 440.0 * std::f32::consts::TAU).sin() * 0.5)
            .collect();
        Pcm { samples, rate }
    }

    #[test]
    fn mp3_round_trip_keeps_length() {
        let pcm = tone(22050, 1.0);
        let decoded = decode(encode_mp3(&pcm).unwrap()).unwrap();
        assert_eq!(decoded.rate, 22050);
        let difference = decoded.samples.len().abs_diff(pcm.samples.len());
        assert!(difference < 22050 / 4, "{} samples became {}", pcm.samples.len(), decoded.samples.len());
        assert!(decoded.samples.iter().any(|s| s.abs() > 0.2), "the sound survived");
    }

    #[test]
    fn saving_replaces_the_whole_file_and_leaves_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.mp3");
        std::fs::write(&path, b"old").unwrap();
        save_mp3(&tone(22050, 0.2), &path).unwrap();
        assert!(decode(std::fs::read(&path).unwrap()).is_ok());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn saving_somewhere_impossible_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert!(save_mp3(&tone(22050, 0.1), &dir.path().join("missing").join("out.mp3")).is_err());
    }

    #[test]
    fn encoding_in_pieces_resamples_to_the_first_rate() {
        let mut encoder = Mp3Encoder::new(22050).unwrap();
        encoder.push(&tone(22050, 1.0)).unwrap();
        encoder.push(&tone(44100, 1.0)).unwrap();
        let decoded = decode(encoder.finish().unwrap()).unwrap();
        assert_eq!(decoded.rate, 22050);
        let difference = decoded.samples.len().abs_diff(44100);
        assert!(difference < 22050 / 4, "two seconds became {} samples", decoded.samples.len());
    }

    #[test]
    fn a_staged_file_is_only_saved_when_persisted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.mp3");
        drop(stage(b"abc", &path).unwrap());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "dropping leaves nothing");
        persist(stage(b"abc", &path).unwrap(), &path).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"abc");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn garbage_is_an_error() {
        assert!(decode(b"not audio".to_vec()).is_err());
    }

    /// tests/tone.wma: one second of a 440 Hz sine at 1/8 amplitude, 22050 Hz
    /// mono, made with `ffmpeg -f lavfi -i sine=frequency=440:sample_rate=22050:duration=1
    /// -c:a wmav2 -b:a 32k`.
    const WMA_TONE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/tone.wma");

    #[test]
    fn wma_decodes() {
        use rodio::Source;
        let source = open_file(Path::new(WMA_TONE)).unwrap();
        assert_eq!((source.channels().get(), source.sample_rate().get()), (1, 22050));
        let seconds = source.total_duration().unwrap().as_secs_f32();
        assert!((0.9..1.2).contains(&seconds), "{seconds}");
        let samples: Vec<f32> = source.collect();
        assert!((20_000..26_000).contains(&samples.len()), "{}", samples.len());
        // Skip the codec's start-up, then the tone should be loud enough and at 440 Hz.
        let steady = &samples[4096..20_000];
        let rms = (steady.iter().map(|s| s * s).sum::<f32>() / steady.len() as f32).sqrt();
        assert!((0.07..0.11).contains(&rms), "{rms}");
        let crossings = steady.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count() as f32;
        let hz = crossings * 22050.0 / steady.len() as f32;
        assert!((430.0..450.0).contains(&hz), "{hz}");
    }

    #[test]
    fn wma_is_known_by_its_contents_not_its_name() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("misnamed.mp3");
        std::fs::copy(WMA_TONE, &path).unwrap();
        assert!(open_file(&path).unwrap().count() > 20_000);
    }

    #[test]
    fn wma_and_mp3_decode_from_memory() {
        assert!(open_bytes(std::fs::read(WMA_TONE).unwrap()).unwrap().count() > 20_000);
        let mp3 = encode_mp3(&tone(22050, 0.5)).unwrap();
        // The encoder pads and trims a little, as in mp3_round_trip_keeps_length.
        assert!(open_bytes(mp3).unwrap().count() > 22050 / 4);
        assert!(open_bytes(b"not audio".to_vec()).is_err());
    }

    #[test]
    fn damaged_wma_is_an_error_in_english() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cut.wma");
        std::fs::write(&path, &std::fs::read(WMA_TONE).unwrap()[..40]).unwrap();
        let e = open_file(&path).err().unwrap().to_string();
        assert!(e.contains("WMA file can't be played"), "{e}");
    }

    #[test]
    fn the_end_of_the_sound_is_saved() {
        for rate in [22050, 24000, 44100] {
            // Silence, then a tone for only the last 40 ms.
            let mut pcm = tone(rate, 1.0);
            let quiet = pcm.samples.len() - rate as usize / 25;
            pcm.samples[..quiet].fill(0.0);
            let energy = |samples: &[f32]| samples.iter().map(|s| s * s).sum::<f32>();
            let decoded = decode(encode_mp3(&pcm).unwrap()).unwrap();
            let (before, after) = (energy(&pcm.samples), energy(&decoded.samples));
            assert!(after > before * 0.7, "at {rate} Hz, {before} became {after}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn saved_files_can_be_read_by_whoever_new_files_can() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let dir = tempfile::tempdir().unwrap();
        let (ordinary, path) = (dir.path().join("ordinary.txt"), dir.path().join("out.mp3"));
        std::fs::write(&ordinary, b"x").unwrap();
        save_mp3(&tone(22050, 0.1), &path).unwrap();
        assert_eq!(mode(&path), mode(&ordinary));
        // A file that was private stays private when it is replaced.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        save_mp3(&tone(22050, 0.1), &path).unwrap();
        assert_eq!(mode(&path), 0o600);
    }
}
