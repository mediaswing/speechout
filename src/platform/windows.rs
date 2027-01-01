//! Windows: system voices use the WinRT speech synthesiser (the same voices
//! Narrator offers). HEIC photos are decoded by the libheif and libde265 built
//! into the app, so no Microsoft Store add-ons are needed.

use std::path::Path;

use anyhow::{Context, bail};
use windows::Media::SpeechSynthesis::{SpeechSynthesizer, VoiceInformation};
use windows::Storage::Streams::DataReader;
use windows::core::HSTRING;

use crate::speech::Voice;

/// Refuse to decode images larger than this many pixels (about 100 megapixels).
const MAX_PIXELS: u64 = 100_000_000;

fn all_voices() -> windows::core::Result<Vec<VoiceInformation>> {
    let list = SpeechSynthesizer::AllVoices()?;
    let mut voices = Vec::new();
    for i in 0..list.Size()? {
        voices.push(list.GetAt(i)?);
    }
    Ok(voices)
}

pub fn system_voices() -> anyhow::Result<Vec<Voice>> {
    let voices = all_voices().context(crate::i18n::t("could not list Windows voices"))?;
    Ok(voices
        .iter()
        .filter_map(|v| {
            let id = v.Id().ok()?.to_string();
            let name = v.DisplayName().ok()?.to_string();
            let language = v.Language().map(|l| l.to_string()).unwrap_or_default();
            Some(Voice { id, name: format!("{name} ({language})") })
        })
        .collect())
}

pub fn synthesize(text: &str, voice_id: &str) -> anyhow::Result<Vec<u8>> {
    let run = || -> windows::core::Result<Vec<u8>> {
        let synth = SpeechSynthesizer::new()?;
        if !voice_id.is_empty() {
            let wanted = HSTRING::from(voice_id);
            for voice in all_voices()? {
                if voice.Id()? == wanted {
                    synth.SetVoice(&voice)?;
                    break;
                }
            }
        }
        // This call takes plain text, not SSML, so a document can't control the voice.
        let stream = synth.SynthesizeTextToStreamAsync(&HSTRING::from(text))?.join()?;
        let size = u32::try_from(stream.Size()?).unwrap_or(u32::MAX);
        let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0)?)?;
        reader.LoadAsync(size)?.join()?;
        let mut bytes = vec![0u8; size as usize];
        reader.ReadBytes(&mut bytes)?;
        Ok(bytes)
    };
    run().context(crate::i18n::t("the Windows speech synthesiser failed"))
}

/// Converts a HEIC photo to JPEG with the libheif built into the app.
pub fn heic_to_jpeg(path: &Path) -> anyhow::Result<Vec<u8>> {
    use libheif_rs::{ColorSpace, HeifContext, LibHeif, RgbChroma};
    let bytes = std::fs::read(path).context(crate::i18n::t("the photo could not be read"))?;
    // libheif's own errors are technical, so the debug log gets those.
    let unreadable = |e: libheif_rs::HeifError| {
        log::warn!("libheif could not read the photo: {e}");
        anyhow::anyhow!(crate::i18n::t("libheif could not convert this HEIC image"))
    };
    let context = HeifContext::read_from_bytes(&bytes).map_err(unreadable)?;
    let handle = context.primary_image_handle().map_err(unreadable)?;
    if u64::from(handle.width()) * u64::from(handle.height()) > MAX_PIXELS {
        bail!(crate::i18n::t("this image is too large to describe"));
    }
    // Decoding applies the rotation and cropping stored in the file.
    let image = LibHeif::new().decode(&handle, ColorSpace::Rgb(RgbChroma::Rgb), None).map_err(unreadable)?;
    let plane = image.planes().interleaved.context(crate::i18n::t("libheif returned no pixels"))?;
    if plane.storage_bits_per_pixel != 24 {
        bail!("libheif returned {} bits per pixel, not 24", plane.storage_bits_per_pixel);
    }
    // Rows can be padded, so copy each one without its padding.
    let row = plane.width as usize * 3;
    let mut rgb = Vec::with_capacity(row * plane.height as usize);
    for line in plane.data.chunks(plane.stride).take(plane.height as usize) {
        rgb.extend_from_slice(line.get(..row).context(crate::i18n::t("libheif returned a short row"))?);
    }
    let image =
        image::RgbImage::from_raw(plane.width, plane.height, rgb).context(crate::i18n::t("invalid image data"))?;
    crate::vision::encode_jpeg(&image::DynamicImage::ImageRgb8(image))
}

/// Stops console programs flashing up a window.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Lets the window already open come to the front. Windows only allows that to
/// the program just used, which is this one, unless it passes the right on.
pub fn let_window_come_forward() {
    use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
    // SAFETY: takes only a process id. If it fails, the window's taskbar
    // button flashes instead.
    let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
}

/// Starts Ollama's tray app, which runs the server in the background, or the
/// server alone if the tray app is missing. Only the per-user folder Ollama's
/// installer uses is searched, so nothing unexpected on PATH can be started.
pub fn start_ollama() -> bool {
    use std::os::windows::process::CommandExt;
    let Some(dir) = dirs::data_local_dir().map(|d| d.join("Programs").join("Ollama")) else { return false };
    let tray = dir.join("ollama app.exe");
    let server = dir.join("ollama.exe");
    let is_server = !tray.is_file();
    let mut command = if tray.is_file() {
        std::process::Command::new(tray)
    } else if server.is_file() {
        let mut command = std::process::Command::new(server);
        command.arg("serve").creation_flags(CREATE_NO_WINDOW);
        command
    } else {
        return false;
    };
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|child| {
            // The tray app is Ollama's own, and stays when this app exits.
            if is_server {
                super::keep_started_ollama(child);
            }
        })
        .is_ok()
}

/// Folders under %APPDATA% are already private to the user.
pub fn restrict_dir_to_owner(_dir: &Path) {}

pub fn create_private_file(path: &Path) -> std::io::Result<()> {
    std::fs::OpenOptions::new().create(true).append(true).open(path).map(|_| ())
}

/// whisper.cpp has no installer for Windows, so it is only found where the user
/// chooses it, or in the app's own whisper folder.
pub fn whisper_programs() -> Vec<std::path::PathBuf> {
    Vec::new()
}

pub fn whisper_installer() -> Option<crate::transcribe::whisper::Installer> {
    None
}

pub fn whisper_help() -> &'static str {
    crate::i18n::t(
        "whisper.cpp isn't installed. Download it for Windows from \
         github.com/ggml-org/whisper.cpp/releases, then choose whisper-cli.exe on the Settings tab",
    )
}

/// Windows has no usual place for ffmpeg, so it is only found in the app's own
/// ffmpeg folder.
pub fn ffmpeg_programs() -> Vec<std::path::PathBuf> {
    Vec::new()
}

pub fn ffmpeg_installer() -> Option<crate::transcribe::whisper::Installer> {
    None
}

pub fn ffmpeg_help() -> String {
    crate::i18n::tf(
        "Describing videos needs ffmpeg, which isn't installed. Download it for Windows from ffmpeg.org, put \
         ffmpeg.exe in the folder {folder}, then try again.",
        &[("folder", &crate::video::own_folder().display())],
    )
}
