//! The Audio Player tab: choose an MP3, WAV or WMA file, play it, and if it is mostly speech,
//! read what was said, with each voice named "Speaker 1", "Speaker 2" and so on.
//! A zip of audio files is a playlist: its tracks play one after another, and
//! each that is speech is transcribed under its name.
//!
//! Nothing is installed or downloaded without asking first: whisper.cpp, if the
//! system has a way to install it, and its model, the first time either is
//! needed. Saying no is respected, if not without comment.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use egui::Ui;

use super::widgets::{RowButton, button_row, full_button, heading, path_field, progress_bar, text_area};
use super::{App, shortcuts};
use crate::i18n::{t, tf};
use crate::playlist::{self, Track};
use crate::text::{capitalise, display_name, without_extension};
use crate::transcribe::{Heard, Summary, Transcript, clock, sarcastic, speaker_label, whisper};
use crate::worker::{self, Control, Program, ToTranscribe, TranscribeJob};

/// What the file dialog offers: audio, and zips of it.
const PICK_EXTENSIONS: &[&str] = &["mp3", "wav", "wma", "zip"];

/// Everything the Audio Player tab keeps.
#[derive(Default)]
pub(super) struct AudioState {
    path_input: String,
    /// The file opened, audio or zip, and its name.
    file: Option<PathBuf>,
    name: String,
    /// What plays: the file itself, or the audio in a zip, in order.
    tracks: Vec<Track>,
    /// The file is a zip of tracks.
    playlist: bool,
    /// The track that is playing, or plays next.
    current: usize,
    /// For a playlist: how many tracks have been heard, what was found for
    /// each once all have, and how to stop listening early.
    tracks_heard: usize,
    summaries: Vec<Result<Summary, String>>,
    hear_control: Option<Arc<Control>>,
    heard: Option<Arc<Heard>>,
    /// Which file being heard is the latest. Answers about others are ignored.
    hear_id: u64,
    hearing: bool,
    playing: Option<Arc<Control>>,
    /// Which press of Play is the latest.
    play_id: u64,
    pub(super) paused: bool,
    transcribing: Option<Arc<Control>>,
    /// Which transcription is the latest. Messages from others are ignored.
    transcribe_id: u64,
    stage: String,
    progress: f32,
    transcript: String,
    /// Where the model is, if not in the usual place. Only tests change it.
    pub(super) model: Option<PathBuf>,
}

impl AudioState {
    pub(super) fn busy(&self) -> bool {
        self.playing.is_some() || self.transcribing.is_some() || self.hear_control.is_some()
    }

    /// Stops everything as the app closes. Returns the control of a job to
    /// wait for: transcribing has whisper.cpp to end, and a copy of the audio
    /// or part of the model to delete.
    pub(super) fn stop_for_exit(&mut self) -> Option<Arc<Control>> {
        for control in [self.playing.take(), self.hear_control.take()].into_iter().flatten() {
            control.request_stop();
        }
        self.transcribing.take().inspect(|control| control.request_stop())
    }
}

#[derive(Clone, Copy)]
enum Action {
    Previous,
    Play,
    Pause,
    Stop,
    Next,
    Transcribe,
}

/// Whether the Audio Player, rather than the General tab, takes this file.
pub(super) fn is_audio(path: &std::path::Path) -> bool {
    playlist::is_playable(path)
}

impl App {
    pub(super) fn choose_audio(&mut self) {
        let kinds = t("MP3, WAV or WMA audio, or a zip of it");
        if let Some(path) = self.ask().pick_file(t("Choose an audio file to play"), kinds, PICK_EXTENSIONS) {
            self.open_audio(path);
        }
    }

    pub(super) fn open_audio(&mut self, path: PathBuf) {
        let path = std::path::absolute(&path).unwrap_or(path);
        self.audio.path_input = path.display().to_string();
        // A new file means the old one's playing and transcript are finished
        // with, even if the new one can't be played, so that what plays is
        // never a file other than the one in the box.
        let old = [self.audio.playing.take(), self.audio.transcribing.take(), self.audio.hear_control.take()];
        for control in old.into_iter().flatten() {
            control.request_stop();
        }
        let name = display_name(&path);
        self.audio.hear_id += 1;
        self.audio.paused = false;
        self.audio.heard = None;
        self.audio.summaries.clear();
        self.audio.tracks_heard = 0;
        self.audio.current = 0;
        self.audio.transcript.clear();
        self.audio.progress = 0.0;
        self.audio.stage.clear();
        self.audio.name = name.clone();
        // Only a playlist once its tracks are known, so a zip that can't be
        // opened leaves no Previous and Next behind.
        self.audio.playlist = false;
        self.audio.file = None;
        self.audio.tracks.clear();
        self.audio.hearing = false;
        if !is_audio(&path) {
            return self
                .set_error(t("This kind of file can't be played. Choose an MP3, WAV or WMA file, or a zip of them."));
        }
        if !playlist::is_zip(&path) {
            self.audio.file = Some(path.clone());
            self.audio.tracks = vec![Track::File(path.clone())];
            self.audio.hearing = true;
            self.set_info(tf("Opened {name}. Listening to it, to tell whether it is speech.", &[("name", &name)]));
            return worker::hear(&self.rep, self.audio.hear_id, path);
        }
        let tracks = match playlist::tracks_in(&path) {
            Ok(tracks) if tracks.is_empty() => {
                return self.set_error(tf(
                    "{name} has no MP3, WAV or WMA files in it, so there's nothing to play.",
                    &[("name", &name)],
                ));
            }
            Ok(tracks) => tracks,
            Err(e) => {
                log::warn!("Opening a playlist failed: {e:#}");
                return self.set_error(tf("{name}: {error}", &[("name", &name), ("error", &worker::sentence(&e))]));
            }
        };
        let count = tracks.len();
        self.audio.playlist = true;
        self.audio.file = Some(path);
        self.audio.tracks = tracks.clone();
        self.audio.hearing = true;
        let control = Arc::new(Control::default());
        self.audio.hear_control = Some(control.clone());
        self.set_info(if count == 1 {
            tf(
                "Opened {name}, a playlist of 1 track. Listening to it, to tell whether it is speech. Press Play to start.",
                &[("name", &name)],
            )
        } else {
            tf(
                "Opened {name}, a playlist of {count} tracks. Listening to them, to tell which are speech. Press Play \
                 to start.",
                &[("name", &name), ("count", &count)],
            )
        });
        worker::hear_playlist(&self.rep, self.audio.hear_id, control, tracks);
    }

    pub(super) fn playlist_hearing(&mut self, id: u64, heard: usize) {
        if id == self.audio.hear_id {
            self.audio.tracks_heard = heard;
        }
    }

    pub(super) fn playlist_heard(&mut self, id: u64, found: Vec<Result<Summary, String>>) {
        if id != self.audio.hear_id {
            return;
        }
        self.audio.hearing = false;
        self.audio.hear_control = None;
        let name = self.audio.name.clone();
        let count = self.audio.tracks.len();
        if found.len() != count {
            return self
                .set_error(tf("{name}: something went wrong while listening to its tracks.", &[("name", &name)]));
        }
        let wanted = found.iter().filter(|f| f.as_ref().is_ok_and(Summary::wanted)).count();
        let unreadable = found.iter().filter(|f| f.is_err()).count();
        self.audio.summaries = found;
        let unread_note = match unreadable {
            0 => String::new(),
            1 => format!(" {}", t("1 track couldn't be read.")),
            n => format!(" {}", tf("{count} tracks couldn't be read.", &[("count", &n)])),
        };
        if unreadable == count {
            self.set_error(tf(
                "None of the tracks in {name} could be read, so it can't be played.",
                &[("name", &name)],
            ));
        } else if wanted > 0 {
            let found = if wanted == count {
                tf(
                    "All {count} tracks in {name} sound like speech, so they will be transcribed.",
                    &[("count", &count), ("name", &name)],
                )
            } else if wanted == 1 {
                tf(
                    "1 of {count} tracks in {name} sounds like speech, so it will be transcribed.",
                    &[("count", &count), ("name", &name)],
                )
            } else {
                tf(
                    "{wanted} of {count} tracks in {name} sound like speech, so they will be transcribed.",
                    &[("wanted", &wanted), ("count", &count), ("name", &name)],
                )
            };
            self.set_info(format!("{found}{unread_note}"));
            self.start_transcription();
        } else {
            let none = tf(
                "None of the tracks in {name} sound like speech, or all were saved by Common Speech Output, so \
                 they won't be transcribed. Press Transcribe to try anyway.",
                &[("name", &name)],
            );
            self.set_info(format!("{none}{unread_note}"));
        }
    }

    pub(super) fn audio_heard(&mut self, id: u64, result: Result<Arc<Heard>, String>) {
        if id != self.audio.hear_id {
            return;
        }
        self.audio.hearing = false;
        let name = self.audio.name.clone();
        let heard = match result {
            Ok(heard) => heard,
            Err(e) => return self.set_error(tf("{name}: {error}", &[("name", &name), ("error", &e)])),
        };
        let verdict = heard.verdict;
        let shortened = heard.shortened;
        let heard_made_here = heard.made_here;
        self.audio.heard = Some(heard);
        if heard_made_here {
            self.set_info(tf(
                "{name} was saved by Common Speech Output, so it is speech made from text you already have and won't \
                 be transcribed. Press Transcribe to transcribe it anyway.",
                &[("name", &name)],
            ));
        } else if verdict.is_speech() {
            let mut message = tf("{name} sounds like speech, so it will be transcribed.", &[("name", &name)]);
            if shortened {
                message.push(' ');
                message.push_str(t("Only its first two hours will be transcribed."));
            }
            self.set_info(message);
            self.start_transcription();
        } else if verdict.sound_seconds == 0 {
            self.set_info(tf("{name} is silent, so there's nothing to transcribe.", &[("name", &name)]));
        } else {
            let percent = (verdict.speech_share * 100.0).round();
            self.set_info(tf(
                "{name} sounds mostly like music or other sounds, with only about {percent}% speech, so it won't be \
                 transcribed. Press Transcribe to try anyway.",
                &[("name", &name), ("percent", &percent)],
            ));
        }
    }

    /// Asks before installing or downloading anything, then starts transcribing.
    fn start_transcription(&mut self) {
        if self.audio.transcribing.is_some() {
            return self.set_info(t("It is already being transcribed."));
        }
        let Some(audio) = self.audio_to_transcribe() else { return };
        let Some(whisper) = self.whisper_or_agree_to_install() else { return };
        let Some((model, download)) = self.model_or_agree_to_download() else { return };
        let control = Arc::new(Control::default());
        self.audio.transcribe_id += 1;
        self.audio.transcribing = Some(control.clone());
        self.audio.progress = 0.0;
        self.audio.transcript.clear();
        let job = TranscribeJob { audio, whisper, model, download };
        worker::transcribe(&self.rep, self.audio.transcribe_id, control, job);
    }

    /// What there is to transcribe: the file heard, or a playlist's tracks.
    /// `None`, having said why, if there's nothing yet.
    fn audio_to_transcribe(&mut self) -> Option<ToTranscribe> {
        let problem = match (&self.audio.file, self.audio.hearing) {
            (None, _) => t("Choose an audio file first.").to_owned(),
            (Some(_), true) => {
                self.set_info(tf("Still listening to {name}. Try again in a moment.", &[("name", &self.audio.name)]));
                return None;
            }
            (Some(_), false) if self.audio.playlist => match self.tracks_to_transcribe() {
                Some(tracks) => return Some(ToTranscribe::Tracks(tracks)),
                None => sarcastic(t("none of the tracks could be read, so there's nothing to transcribe")),
            },
            (Some(_), false) => match self.audio.heard.clone() {
                Some(heard) => return Some(ToTranscribe::One(heard)),
                None => sarcastic(t("the audio couldn't be read, so there's nothing to transcribe")),
            },
        };
        self.set_error(problem);
        None
    }

    /// whisper.cpp, or if it isn't installed, how to install it, once the user
    /// has agreed. `None`, having said why, if it can't be had.
    fn whisper_or_agree_to_install(&mut self) -> Option<Program> {
        if let Some(program) = whisper::find_program(self.settings.whisper_program.as_deref()) {
            return Some(Program::Installed(program));
        }
        if let Some(chosen) = &self.settings.whisper_program {
            let missing = tf(
                "the whisper.cpp program chosen on the Settings tab, {path}, isn't there any more",
                &[("path", &chosen.display())],
            );
            self.set_error(sarcastic(&missing));
            return None;
        }
        let Some(installer) = crate::platform::whisper_installer() else {
            self.set_error(sarcastic(crate::platform::whisper_help()));
            return None;
        };
        let question = tf(
            "Transcribing needs whisper.cpp, which isn't installed. Install it now by running \"{command}\"? This \
             installs a program on your computer and can take a few minutes.",
            &[("command", &installer.command)],
        );
        if !self.ask().confirm(t("Install whisper.cpp?"), &question) {
            let no = t("you said no to installing whisper.cpp. Fair enough, but I can't transcribe by guessing");
            self.set_error(sarcastic(no));
            return None;
        }
        Some(Program::ToInstall(installer))
    }

    /// The speech recognition model, and whether it has to be downloaded
    /// first, which the user has agreed to. `None`, having said why, if not.
    fn model_or_agree_to_download(&mut self) -> Option<(PathBuf, bool)> {
        let model = self.audio.model.clone().unwrap_or_else(whisper::model_path);
        if model.is_file() {
            return Some((model, false));
        }
        let question = tf(
            "Transcribing needs a speech recognition model, which is downloaded once from Hugging Face: about \
             {size} MB, saved in {folder}. Your audio is never sent anywhere. Download it now?",
            &[
                ("size", &(whisper::MODEL_BYTES / 1_000_000)),
                ("folder", &model.parent().map_or_else(String::new, |d| d.display().to_string())),
            ],
        );
        if !self.ask().confirm(t("Download the speech recognition model?"), &question) {
            let no = t("you said no to downloading the speech recognition model, and without it I'm just guessing");
            self.set_error(sarcastic(no));
            return None;
        }
        Some((model, true))
    }

    /// A playlist's tracks that sound like speech, or if none do, every one
    /// that could be read. Every track if listening didn't finish. `None` if
    /// none could be read.
    fn tracks_to_transcribe(&self) -> Option<Vec<Track>> {
        if self.audio.summaries.len() != self.audio.tracks.len() {
            return (!self.audio.tracks.is_empty()).then(|| self.audio.tracks.clone());
        }
        let pick = |want: &dyn Fn(&Summary) -> bool| -> Vec<Track> {
            self.audio
                .tracks
                .iter()
                .zip(&self.audio.summaries)
                .filter(|(_, found)| found.as_ref().is_ok_and(want))
                .map(|(track, _)| track.clone())
                .collect()
        };
        let speech = pick(&Summary::wanted);
        let tracks = if speech.is_empty() { pick(&|_| true) } else { speech };
        (!tracks.is_empty()).then_some(tracks)
    }

    /// Whether a message is from the transcription still under way.
    fn is_current_transcription(&self, id: u64) -> bool {
        id == self.audio.transcribe_id && self.audio.transcribing.is_some()
    }

    pub(super) fn transcription_stage(&mut self, id: u64, stage: String) {
        if self.is_current_transcription(id) {
            self.audio.stage = stage.clone();
            self.audio.progress = 0.0;
            self.set_info(stage);
        }
    }

    pub(super) fn transcription_progress(&mut self, id: u64, progress: f32) {
        if self.is_current_transcription(id) {
            self.audio.progress = progress.clamp(0.0, 1.0);
        }
    }

    pub(super) fn transcribed(&mut self, id: u64, result: Result<Option<Transcript>, String>) {
        // An answer for a file that has since been replaced is no longer wanted,
        // and mustn't end the new file's transcription.
        if !self.is_current_transcription(id) {
            return;
        }
        self.audio.transcribing = None;
        self.audio.stage.clear();
        self.audio.progress = 0.0;
        match result {
            Ok(Some(done)) if self.audio.playlist => {
                let Transcript { text, words, tracks, failed, stopped } = done;
                let note = match failed {
                    0 => String::new(),
                    1 => format!(" {}", t("1 track couldn't be transcribed: the transcript says why.")),
                    n => format!(
                        " {}",
                        tf("{count} tracks couldn't be transcribed: the transcript says why.", &[("count", &n)])
                    ),
                };
                self.audio.transcript = text;
                let values: &[(&str, &dyn std::fmt::Display)] =
                    &[("count", &tracks), ("name", &self.audio.name), ("words", &words)];
                let message = match (stopped, tracks) {
                    (true, 1) => tf("Stopped after transcribing 1 track of {name}: {words} words.", values),
                    (true, _) => tf("Stopped after transcribing {count} tracks of {name}: {words} words.", values),
                    (false, 1) => tf("Transcribed 1 track of {name}: {words} words.", values),
                    (false, _) => tf("Transcribed {count} tracks of {name}: {words} words.", values),
                };
                if stopped {
                    self.set_info(format!("{message}{note}"));
                } else {
                    self.set_success(format!("{message}{note}"));
                }
            }
            Ok(Some(done)) => {
                let speakers =
                    (1..).take_while(|n| done.text.contains(&format!("{} (", speaker_label(*n)))).last().unwrap_or(1);
                self.audio.transcript = done.text;
                let values: &[(&str, &dyn std::fmt::Display)] =
                    &[("name", &self.audio.name), ("words", &done.words), ("speakers", &speakers)];
                self.set_success(if speakers == 1 {
                    tf("Transcribed {name}: {words} words, 1 speaker.", values)
                } else {
                    tf("Transcribed {name}: {words} words, {speakers} speakers.", values)
                });
            }
            Ok(None) => self.set_info(t("Stopped transcribing.")),
            Err(e) => self.set_error(e),
        }
    }

    pub(super) fn play_audio(&mut self) {
        if self.audio.playing.is_some() {
            if self.audio.paused {
                return self.toggle_audio_pause();
            }
            return self.set_info(tf("{name} is already playing.", &[("name", &self.track_label())]));
        }
        if self.audio.file.is_none() {
            return self.set_error(t("Choose an audio file first."));
        }
        self.play_current();
    }

    /// Starts the current track, stopping whatever was playing.
    fn play_current(&mut self) {
        let Some(track) = self.audio.tracks.get(self.audio.current).cloned() else {
            return self.set_error(t("Choose an audio file first."));
        };
        if let Some(old) = self.audio.playing.take() {
            old.request_stop();
        }
        let control = Arc::new(Control::default());
        self.audio.play_id += 1;
        self.audio.playing = Some(control.clone());
        self.audio.paused = false;
        self.set_info(tf("Playing {name}.", &[("name", &self.track_label())]));
        worker::play(&self.rep, self.audio.play_id, control, track);
    }

    /// The current track, as the status bar names it: "track 2 of 5,
    /// DS400002.WMA" in a playlist, otherwise the file's name.
    fn track_label(&self) -> String {
        match self.audio.tracks.get(self.audio.current) {
            Some(track) if self.audio.playlist => {
                let (number, count) = (self.audio.current + 1, self.audio.tracks.len());
                tf(
                    "track {number} of {count}, {name}",
                    &[("number", &number), ("count", &count), ("name", &track.name())],
                )
            }
            _ => self.audio.name.clone(),
        }
    }

    pub(super) fn audio_played(&mut self, id: u64, result: Result<bool, String>) {
        if id != self.audio.play_id {
            return;
        }
        let was_playing = self.audio.playing.take().is_some();
        self.audio.paused = false;
        // A playlist goes on to the next track, unless Stop was pressed as the
        // track ended. So it does past a track already known to be unreadable,
        // but not past others, which may fail for a reason, such as no sound
        // device, that would make every track fail.
        let more = was_playing && self.audio.playlist && self.audio.current + 1 < self.audio.tracks.len();
        let unreadable = matches!(self.audio.summaries.get(self.audio.current), Some(Err(_)));
        match result {
            // Stop was pressed as it ended, and has already said so.
            Ok(_) if !was_playing => {}
            Ok(true) if more => {
                self.audio.current += 1;
                self.play_current();
            }
            Err(e) if more && unreadable => {
                log::warn!("Skipping a track that can't be read: {e}");
                self.audio.current += 1;
                self.play_current();
            }
            Err(e) if more => {
                self.set_error(tf(
                    "{name}: {error} Press Next, then Play, to skip it.",
                    &[("name", &capitalise(&self.track_label())), ("error", &e)],
                ));
            }
            Ok(true) if self.audio.playlist => {
                self.audio.current = 0;
                self.set_info(tf("Finished playing {name}.", &[("name", &self.audio.name)]));
            }
            Ok(true) => self.set_info(tf("Finished playing {name}.", &[("name", &self.audio.name)])),
            Ok(false) => self.set_info(t("Stopped playing.")),
            Err(e) => {
                self.set_error(tf("{name}: {error}", &[("name", &capitalise(&self.track_label())), ("error", &e)]))
            }
        }
    }

    /// Moves to the next track (`forward`) or the previous one, playing it if
    /// a track was playing.
    pub(super) fn change_track(&mut self, forward: bool) {
        if !self.audio.playlist {
            return self.set_error(t("Next and Previous are for playlists. Open a zip of audio files to use them."));
        }
        let current = self.audio.current;
        let wanted = if forward { current + 1 } else { current.wrapping_sub(1) };
        if wanted >= self.audio.tracks.len() {
            return self.set_info(if forward { t("This is the last track.") } else { t("This is the first track.") });
        }
        self.audio.current = wanted;
        if self.audio.playing.is_some() {
            self.play_current();
        } else {
            self.set_info(tf("{name}. Press Play to play it.", &[("name", &capitalise(&self.track_label()))]));
        }
    }

    pub(super) fn toggle_audio_pause(&mut self) {
        let Some(control) = &self.audio.playing else {
            return self.set_error(t("Nothing is playing."));
        };
        let paused = !self.audio.paused;
        control.set_paused(paused);
        self.audio.paused = paused;
        self.set_info(if paused { t("Paused.") } else { t("Resumed.") });
    }

    /// Stops playing, or if nothing is playing, stops transcribing.
    pub(super) fn stop_audio(&mut self) {
        if let Some(control) = self.audio.playing.take() {
            control.request_stop();
            self.audio.paused = false;
            self.set_info(t("Stopped playing."));
        } else if self.audio.transcribing.is_some() {
            self.stop_transcribing();
        } else if let Some(control) = self.audio.hear_control.take() {
            // Its answer, if any, is for a listening no longer wanted.
            control.request_stop();
            self.audio.hear_id += 1;
            self.audio.hearing = false;
            self.set_info(t("Stopped listening to the tracks. Press Transcribe to transcribe them all anyway."));
        } else {
            self.set_info(t("Nothing is playing."));
        }
    }

    pub(super) fn playing(&self) -> bool {
        self.audio.playing.is_some()
    }

    /// Stops playing, if anything is, and leaves any transcription to finish.
    pub(super) fn stop_playing(&mut self) {
        if self.audio.playing.is_some() {
            self.stop_audio();
        }
    }

    fn stop_transcribing(&mut self) {
        if let Some(control) = &self.audio.transcribing {
            control.request_stop();
            self.set_info(t("Stopping the transcription."));
        }
    }

    pub(super) fn save_transcript(&mut self) {
        if self.audio.transcript.is_empty() {
            return self.set_error(t("There's no transcript to save yet."));
        }
        let suggested = tf("{name} transcript.txt", &[("name", &without_extension(&self.audio.name))]);
        let Some(mut path) = self.ask().save_file(t("Save the transcript"), &suggested, t("Text"), &["txt"]) else {
            return;
        };
        if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("txt")) {
            path.as_mut_os_string().push(".txt");
            // The save dialog asked about the name without this added.
            if path.exists() {
                let question = tf("{name} already exists.\n\nReplace it?", &[("name", &display_name(&path))]);
                if !self.ask().confirm(t("Replace the file?"), &question) {
                    return self.set_info(t("The transcript wasn't saved, so the existing file is as it was."));
                }
            }
        }
        match std::fs::write(&path, &self.audio.transcript) {
            Ok(()) => self.set_success(tf("Saved {name}.", &[("name", &display_name(&path))])),
            Err(e) => {
                log::warn!("Saving a transcript failed: {e}");
                self.set_error(tf("{name} could not be saved.", &[("name", &display_name(&path))]));
            }
        }
    }

    fn playback_bar(&self, ui: &mut Ui) {
        // How long the track is, if known in full.
        let length = if self.audio.playlist {
            match self.audio.summaries.get(self.audio.current) {
                Some(Ok(found)) if !found.shortened => Some(found.seconds),
                _ => None,
            }
        } else {
            self.audio.heard.as_ref().filter(|h| !h.shortened).map(|h| h.seconds())
        };
        let (fraction, text) = match &self.audio.playing {
            Some(control) => {
                // The position only moves while playing, so the window has to look again.
                ui.ctx().request_repaint_after(Duration::from_millis(250));
                let at = control.position().unwrap_or_default();
                let at_text = clock(at.as_millis() as u64);
                let (number, count) = (self.audio.current + 1, self.audio.tracks.len());
                let length = length.filter(|l| *l > 0.0);
                let total = length.map(|l| clock((l * 1000.0) as u64)).unwrap_or_default();
                let values: &[(&str, &dyn std::fmt::Display)] =
                    &[("number", &number), ("count", &count), ("at", &at_text), ("length", &total)];
                let text = match (self.audio.paused, self.audio.playlist, length.is_some()) {
                    (true, false, true) => tf("Paused at {at} of {length}", values),
                    (true, false, false) => tf("Paused at {at}", values),
                    (false, false, true) => tf("Playing, {at} of {length}", values),
                    (false, false, false) => tf("Playing, {at}", values),
                    (true, true, true) => tf("Track {number} of {count}, paused at {at} of {length}", values),
                    (true, true, false) => tf("Track {number} of {count}, paused at {at}", values),
                    (false, true, true) => tf("Track {number} of {count}, playing, {at} of {length}", values),
                    (false, true, false) => tf("Track {number} of {count}, playing, {at}", values),
                };
                let fraction = length.map_or(0.0, |l| (at.as_secs_f32() / l).clamp(0.0, 1.0));
                (Some(fraction), text)
            }
            None => (Some(0.0), t("Not playing").to_owned()),
        };
        progress_bar(ui, "playback", t("Playback"), fraction, &text);
    }

    fn transcription_bar(&self, ui: &mut Ui) {
        let (fraction, text) = if self.audio.transcribing.is_some() {
            let stage = first_sentence(&self.audio.stage);
            let stage = if stage.is_empty() { t("Starting") } else { stage };
            let percent = format!("{:.0}", self.audio.progress * 100.0);
            (Some(self.audio.progress), tf("{stage}, {percent}%", &[("stage", &stage), ("percent", &percent)]))
        } else if self.audio.hearing && self.audio.playlist {
            let count = self.audio.tracks.len().max(1);
            let at = self.audio.tracks_heard.min(count - 1);
            let text = tf("Listening to track {number} of {count}", &[("number", &(at + 1)), ("count", &count)]);
            (Some(at as f32 / count as f32), text)
        } else if self.audio.hearing {
            (None, tf("Listening to {name}", &[("name", &self.audio.name)]))
        } else {
            (Some(0.0), t("Not transcribing").to_owned())
        };
        progress_bar(ui, "transcription", t("Transcription"), fraction, &text);
    }

    pub(super) fn show_audio(&mut self, ui: &mut Ui) {
        heading(ui, t("Audio Player"), 2);
        let picker = path_field(
            ui,
            t("Audio file to play (MP3, WAV or WMA), or a zip of them to play as a playlist. Type its path and press \
               Enter, or use the button to choose it."),
            "audio_path",
            &mut self.audio.path_input,
            t("Choose an audio file"),
            Some(&shortcuts::OPEN),
        );
        if picker.entered {
            let typed = self.audio.path_input.trim().to_owned();
            if typed.is_empty() {
                self.set_error(t("Type the path of an audio file first."));
            } else {
                self.open_audio(PathBuf::from(typed));
            }
        }
        if picker.choose {
            self.choose_audio();
        }
        ui.label(t(
            "If it is mostly speech, it is transcribed on this computer with whisper.cpp, and each voice is named \
             Speaker 1, Speaker 2 and so on. In a playlist, each track that is speech is transcribed under its \
             name. Nothing is installed or downloaded without asking you first.",
        ));

        let pause_label = if self.audio.paused { t("Resume") } else { t("Pause") };
        let transcribe_label = if self.audio.transcribing.is_some() { t("Stop Transcribing") } else { t("Transcribe") };
        let previous = RowButton {
            action: Action::Previous,
            salt: "previous",
            text: t("Previous"),
            shortcut: Some(&shortcuts::PREVIOUS),
        };
        let next = RowButton { action: Action::Next, salt: "next", text: t("Next"), shortcut: Some(&shortcuts::NEXT) };
        let mut buttons = vec![
            RowButton { action: Action::Play, salt: "play", text: t("Play"), shortcut: Some(&shortcuts::READ) },
            RowButton { action: Action::Pause, salt: "pause", text: pause_label, shortcut: Some(&shortcuts::PAUSE) },
            RowButton { action: Action::Stop, salt: "stop", text: t("Stop"), shortcut: Some(&shortcuts::STOP) },
        ];
        // Only a playlist has tracks to move between.
        if self.audio.playlist {
            buttons.insert(0, previous);
            buttons.push(next);
        }
        buttons.push(RowButton {
            action: Action::Transcribe,
            salt: "transcribe",
            text: transcribe_label,
            shortcut: None,
        });
        match button_row(ui, &buttons) {
            Some(Action::Previous) => self.change_track(false),
            Some(Action::Next) => self.change_track(true),
            Some(Action::Play) => self.play_audio(),
            Some(Action::Pause) => self.toggle_audio_pause(),
            Some(Action::Stop) => self.stop_audio(),
            Some(Action::Transcribe) if self.audio.transcribing.is_some() => self.stop_transcribing(),
            Some(Action::Transcribe) => self.start_transcription(),
            None => {}
        }
        self.playback_bar(ui);
        self.transcription_bar(ui);

        text_area(ui, t("Transcript"), &self.audio.transcript);
        if full_button(ui, "save_transcript", t("Save the transcript"), Some(&shortcuts::SAVE)).clicked() {
            self.save_transcript();
        }
    }
}

/// A stage's first sentence, without its full stop, for the progress bar. A
/// track's name, in brackets, may have dots in it.
fn first_sentence(stage: &str) -> &str {
    let after_name = stage.rfind(')').map_or(0, |i| i + 1);
    let end = stage[after_name..].find(". ").map_or(stage.len(), |i| after_name + i);
    stage[..end].trim_end_matches('.')
}

/// Used by the Settings tab, so it can say what is installed.
pub(super) fn whisper_status(chosen: Option<&std::path::Path>) -> String {
    let program = match whisper::find_program(chosen) {
        Some(path) => tf("whisper.cpp is at {path}.", &[("path", &path.display())]),
        None if chosen.is_some() => t("The whisper.cpp program chosen isn't there.").to_owned(),
        None => t("whisper.cpp wasn't found.").to_owned(),
    };
    let model = if whisper::model_path().is_file() {
        t("The speech recognition model is downloaded.").to_owned()
    } else {
        tf(
            "The speech recognition model, about {size} MB, will be downloaded the first time it's needed, if you agree.",
            &[("size", &(whisper::MODEL_BYTES / 1_000_000))],
        )
    };

    format!("{program} {model}")
}

#[cfg(test)]
impl AudioState {
    pub(super) fn transcript(&self) -> &str {
        &self.transcript
    }

    pub(super) fn is_playlist(&self) -> bool {
        self.playlist
    }

    pub(super) fn current_track(&self) -> usize {
        self.current
    }

    /// Starts playing as far as the window can tell, returning its number.
    pub(super) fn begin_playing_for_test(&mut self) -> u64 {
        self.play_id += 1;
        self.playing = Some(Arc::new(Control::default()));
        self.play_id
    }

    pub(super) fn select_track_for_test(&mut self, track: usize) {
        self.current = track;
    }

    pub(super) fn is_transcribing(&self) -> bool {
        self.transcribing.is_some()
    }

    /// Starts a transcription as far as the window can tell, returning its number.
    pub(super) fn begin_transcription_for_test(&mut self) -> u64 {
        self.transcribe_id += 1;
        self.transcribing = Some(Arc::new(Control::default()));
        self.transcribe_id
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_progress_bar_shows_the_first_sentence() {
        let first = super::first_sentence;
        assert_eq!(first("Installing whisper.cpp. This can take a few minutes."), "Installing whisper.cpp");
        assert_eq!(first("Downloading the speech recognition model."), "Downloading the speech recognition model");
        assert_eq!(
            first("Transcribing track 1 of 3 (Mr. Smith (2).wma). This takes a while."),
            "Transcribing track 1 of 3 (Mr. Smith (2).wma)"
        );
        assert_eq!(first(""), "");
    }
}
