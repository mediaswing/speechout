//! Short sounds that say how something went, for people who can't see the
//! status bar change. They are built into the app, so nothing needs installing.
//! All three are CC0: see assets/sounds/CREDITS.txt. Each is under 1.5
//! seconds, well within the 3 that WCAG allows before a sound must be
//! stoppable, and they can be turned off on the Settings tab.

use std::io::Cursor;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::OnceLock;
use crate::i18n::t;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sound {
    /// Something asked for was done, such as a file saved or a wordlist
    /// imported. Never after reading aloud or playing audio, which is already
    /// sound enough.
    Success,
    /// Something asked for couldn't be done.
    Failure,
    /// A dialog box is opening, to ask a question or have a file chosen.
    Alert,
}

impl Sound {
    fn bytes(self) -> &'static [u8] {
        match self {
            Sound::Success => include_bytes!("../assets/sounds/success.wav"),
            Sound::Failure => include_bytes!("../assets/sounds/failure.wav"),
            Sound::Alert => include_bytes!("../assets/sounds/alert.wav"),
        }
    }
}

/// Plays a sound through the default output device, without waiting for it.
///
/// Sounds play one at a time, on one thread. Any asked for while one is
/// playing wait, and only the latest of them is played, so a key held down on
/// something that keeps failing gives two sounds, not dozens on top of each
/// other and the screen reader. Having no device, or any other problem, only
/// goes in the log: the status bar still says what happened.
pub fn play(sound: Sound) {
    static PLAYER: OnceLock<Option<Sender<Sound>>> = OnceLock::new();
    let player = PLAYER.get_or_init(|| {
        let (tx, rx) = channel();
        let spawned = std::thread::Builder::new().name("sounds".to_owned()).spawn(move || play_in_turn(&rx));
        match spawned {
            Ok(_) => Some(tx),
            Err(e) => {
                log::info!("Could not start playing sounds: {e}");
                None
            }
        }
    });
    if let Some(tx) = player {
        let _ = tx.send(sound);
    }
}

fn play_in_turn(rx: &Receiver<Sound>) {
    while let Ok(first) = rx.recv() {
        let mut next = Some(first);
        while let Some(sound) = next {
            if let Err(e) = play_now(sound) {
                log::info!("Could not play the {sound:?} sound: {e:#}");
            }
            next = latest(rx);
        }
    }
}

/// The last sound asked for while another played, dropping those before it.
fn latest(rx: &Receiver<Sound>) -> Option<Sound> {
    rx.try_iter().last()
}

fn play_now(sound: Sound) -> anyhow::Result<()> {
    use anyhow::Context;
    let decoder = rodio::Decoder::new(Cursor::new(sound.bytes())).context(t("the sound could not be decoded"))?;
    let mut device =
        rodio::DeviceSinkBuilder::open_default_sink().context(t("no audio output device is available"))?;
    device.log_on_drop(false);
    let player = rodio::Player::connect_new(device.mixer());
    player.append(decoder);
    // Waits the way reading aloud does, so the device stays open until the end.
    while player.len() > 0 {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_sound_decodes_and_is_short() {
        for sound in [Sound::Success, Sound::Failure, Sound::Alert] {
            let pcm = crate::audio::decode(sound.bytes().to_vec()).unwrap();
            let seconds = pcm.samples.len() as f32 / pcm.rate as f32;
            assert!((0.1..1.5).contains(&seconds), "{sound:?} lasts {seconds} seconds");
            let start = &pcm.samples[..pcm.rate as usize / 20];
            assert!(start.iter().any(|s| s.abs() > 0.01), "{sound:?} starts with silence");
        }
    }

    #[test]
    fn only_the_latest_waiting_sound_is_played() {
        let (tx, rx) = channel();
        assert_eq!(latest(&rx), None);
        for sound in [Sound::Failure, Sound::Alert, Sound::Failure, Sound::Success] {
            tx.send(sound).unwrap();
        }
        assert_eq!(latest(&rx), Some(Sound::Success));
        assert_eq!(latest(&rx), None, "the others were dropped");
    }
}
