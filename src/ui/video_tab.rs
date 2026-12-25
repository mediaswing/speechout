//! The Describe Video tab: choose an MP4 or MOV file, have the local AI system
//! describe what is on screen every few seconds, and save the descriptions as
//! an audio description: an MP3 as long as the video, with each one spoken at
//! its moment, in the voice chosen on the General tab.
//!
//! As for transcribing, ffmpeg is only installed after asking.

use std::path::PathBuf;
use std::sync::Arc;

use egui::Ui;

use super::widgets::{RowButton, button_row, dropdown, heading, path_field, progress_bar, text_area};
use super::{App, shortcuts};
use crate::i18n::{t, tf};
use crate::speech::Provider;
use crate::text::{display_name, without_extension};
use crate::video::{self, Description};
use crate::worker::{self, Control, DescribedVideo, Program, SpeechJob, VideoJob};

/// Everything the Describe Video tab keeps.
#[derive(Default)]
pub(super) struct VideoState {
    path_input: String,
    /// The video opened, and its name.
    file: Option<PathBuf>,
    name: String,
    /// Describing or saving, and how to stop it.
    job: Option<(JobKind, Arc<Control>)>,
    /// Which job is the latest. Messages from others are ignored.
    job_id: u64,
    progress: f32,
    description: Option<Arc<Description>>,
    /// The description as the text box shows it.
    text: String,
    /// The name of the audio description being saved.
    saving_as: String,
    /// Where ffmpeg is, if not in the usual place. Only tests change it.
    pub(super) ffmpeg: Option<PathBuf>,
}

impl VideoState {
    pub(super) fn busy(&self) -> bool {
        self.job.is_some()
    }

    fn start(&mut self, kind: JobKind) -> (u64, Arc<Control>) {
        let control = Arc::new(Control::default());
        self.job = Some((kind, control.clone()));
        self.job_id += 1;
        self.progress = 0.0;
        (self.job_id, control)
    }

    /// Stops saving as the app closes, and gives ffmpeg a moment to end and its
    /// unfinished copy of the video to be deleted, which nothing would do later.
    pub(super) fn stop_for_exit(&mut self) {
        let Some((kind, control)) = self.job.take() else { return };
        control.request_stop();
        let end = std::time::Instant::now() + std::time::Duration::from_secs(3);
        // The job lets go of its control when it is done.
        while kind == JobKind::Saving && Arc::strong_count(&control) > 1 && std::time::Instant::now() < end {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    /// Whether a message is from the job still under way.
    fn is_current(&self, id: u64) -> bool {
        id == self.job_id && self.job.is_some()
    }

    #[cfg(test)]
    pub(super) fn text(&self) -> &str {
        &self.text
    }

    /// Starts describing as far as the window can tell, returning its number.
    #[cfg(test)]
    pub(super) fn begin_for_test(&mut self) -> u64 {
        self.start(JobKind::Describing).0
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum JobKind {
    Describing,
    Saving,
}

#[derive(Clone, Copy)]
enum Action {
    Describe,
    Stop,
    Save,
    SaveVideo,
}

fn interval_name(seconds: u32) -> String {
    if seconds == 60 { t("Every minute").to_owned() } else { tf("Every {count} seconds", &[("count", &seconds)]) }
}

impl App {
    pub(super) fn choose_video(&mut self) {
        let chosen = self.ask().pick_file(t("Choose a video to describe"), t("MP4 and MOV videos"), video::EXTENSIONS);
        if let Some(path) = chosen {
            self.open_video(path);
        }
    }

    pub(super) fn open_video(&mut self, path: PathBuf) {
        // A typed name starting with "-" must not look like an option to ffmpeg.
        let path = std::path::absolute(&path).unwrap_or(path);
        self.video.path_input = path.display().to_string();
        // The last video is finished with, even if this one can't be described,
        // so that what is saved is never for a video other than the one in the box.
        if let Some((_, control)) = self.video.job.take() {
            control.request_stop();
        }
        self.video.file = None;
        self.video.description = None;
        self.video.text.clear();
        self.video.name = display_name(&path);
        if !video::is_video(&path) {
            return self.set_error(t("This kind of file can't be described here. Choose an MP4 or MOV video."));
        }
        if !path.is_file() {
            let problem = t("The file could not be opened.");
            return self.set_error(tf("{name}: {error}", &[("name", &self.video.name), ("error", &problem)]));
        }
        self.video.file = Some(path);
        self.describe_video();
    }

    /// Asks before installing anything, then starts describing.
    fn describe_video(&mut self) {
        let Some(path) = self.video.file.clone() else {
            return self.set_error(t("Choose a video first."));
        };
        if self.say_if_busy() {
            return;
        }
        let Some(ffmpeg) = self.ffmpeg_or_agree_to_install() else { return };
        // Any earlier descriptions stay until there are better ones.
        let (id, control) = self.video.start(JobKind::Describing);
        self.set_info(tf("Describing {name}.", &[("name", &self.video.name)]));
        let job = VideoJob {
            path,
            ffmpeg,
            interval: self.settings.video_interval,
            ai: self.local_ai(),
            models_id: self.settings_tab.models_id,
        };
        worker::describe_video(&self.rep, id, control, job);
    }

    /// Says what is under way, if anything is, and returns whether it did.
    fn say_if_busy(&mut self) -> bool {
        let Some((kind, _)) = self.video.job else { return false };
        self.set_error(match kind {
            JobKind::Describing => t("The video is still being described. Wait for it to finish, or stop it first."),
            JobKind::Saving => {
                t("The audio description is still being saved. Wait for it to finish, or stop it first.")
            }
        });
        true
    }

    /// ffmpeg, or if it isn't installed, how to install it, once the user has
    /// agreed. `None`, having said why, if it can't be had.
    fn ffmpeg_or_agree_to_install(&mut self) -> Option<Program> {
        if let Some(program) = self.video.ffmpeg.clone().or_else(video::find_program) {
            return Some(Program::Installed(program));
        }
        let Some(installer) = crate::platform::ffmpeg_installer() else {
            self.set_error(crate::platform::ffmpeg_help());
            return None;
        };
        let question = tf(
            "Describing videos needs ffmpeg, which isn't installed. Install it now by running \"{command}\"? This \
             installs a program on your computer and can take a few minutes.",
            &[("command", &installer.command)],
        );
        if !self.ask().confirm(t("Install ffmpeg?"), &question) {
            self.set_info(t("ffmpeg wasn't installed, so the video can't be described."));
            return None;
        }
        Some(Program::ToInstall(installer))
    }

    pub(super) fn video_stage(&mut self, id: u64, stage: String) {
        if self.video.is_current(id) {
            self.set_info(stage);
        }
    }

    pub(super) fn video_progress(&mut self, id: u64, progress: f32) {
        if self.video.is_current(id) {
            self.video.progress = progress.clamp(0.0, 1.0);
        }
    }

    /// What to add to a message about describing again not working out.
    fn earlier_kept_note(&self) -> String {
        match self.video.description {
            Some(_) => format!(" {}", t("The earlier descriptions have been kept.")),
            None => String::new(),
        }
    }

    pub(super) fn video_described(&mut self, id: u64, result: Result<Option<Description>, String>) {
        if !self.video.is_current(id) {
            return;
        }
        self.video.job = None;
        self.video.progress = 0.0;
        let name = self.video.name.clone();
        let found = match result {
            Ok(Some(found)) => found,
            Ok(None) => {
                let kept = self.earlier_kept_note();
                return self.set_info(format!("{}{kept}", t("Stopped describing the video.")));
            }
            Err(e) => {
                let kept = self.earlier_kept_note();
                return self.set_error(format!("{}{kept}", tf("{name}: {error}", &[("name", &name), ("error", &e)])));
            }
        };
        // One that didn't finish doesn't replace an earlier one that got as far.
        let reached = |d: &Description| d.cues.last().map_or(0.0, |cue| cue.at);
        let unfinished = found.stopped || found.problem.is_some();
        if unfinished && self.video.description.as_ref().is_some_and(|earlier| reached(earlier) >= reached(&found)) {
            let kept = self.earlier_kept_note();
            return match found.problem {
                Some(problem) => {
                    let ended = tf("{name}: {error}", &[("name", &name), ("error", &problem)]);
                    self.set_error(format!("{ended}{kept}"))
                }
                None => self.set_info(format!("{}{kept}", t("Stopped describing the video."))),
            };
        }
        self.video.text = found.text();
        let count = found.cues.len();
        let (stopped, problem) = (found.stopped, found.problem.clone());
        let failed = match found.failed {
            0 => String::new(),
            1 => format!(" {}", t("1 moment couldn't be described.")),
            n => format!(" {}", tf("{count} moments couldn't be described.", &[("count", &n)])),
        };
        self.video.description = Some(Arc::new(found));
        let values: &[(&str, &dyn std::fmt::Display)] = &[("name", &name), ("count", &count)];
        if let Some(problem) = problem {
            let kept = tf("Describing {name} ended early, but what was done has been kept.", values);
            self.set_error(format!("{kept}{failed} {problem}"));
        } else if stopped {
            let kept = tf("Stopped describing {name}. What was done has been kept, and can be saved.", values);
            self.set_info(format!("{kept}{failed}"));
        } else {
            let done = if count == 1 {
                tf("Described {name}: 1 description, ready to save as an audio description.", values)
            } else {
                tf("Described {name}: {count} descriptions, ready to save as an audio description.", values)
            };
            self.set_success(format!("{done}{failed}"));
        }
    }

    /// The description to save and the voice to say it in. `None`, having said
    /// why, if there isn't one.
    fn description_to_save(&mut self) -> Option<(Arc<Description>, SpeechJob)> {
        if self.say_if_busy() {
            return None;
        }
        let Some(description) = self.video.description.clone() else {
            self.set_error(if self.video.file.is_some() {
                t("There's no description to save yet.")
            } else {
                t("Choose a video first.")
            });
            return None;
        };
        match self.speech_job_for(Arc::default(), Arc::default()) {
            Ok(job) => Some((description, job)),
            Err(e) => {
                self.set_error(e);
                None
            }
        }
    }

    /// Adds `extension` to a path chosen in a save dialog if it isn't there,
    /// asking before replacing a file the dialog couldn't have asked about.
    fn with_extension(&mut self, mut path: PathBuf, extension: &str) -> Option<PathBuf> {
        if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case(extension)) {
            path.as_mut_os_string().push(format!(".{extension}"));
            if path.exists() {
                let question = tf("{name} already exists.\n\nReplace it?", &[("name", &display_name(&path))]);
                if !self.ask().confirm(t("Replace the file?"), &question) {
                    self.set_info(t("Nothing was saved, so the existing files are as they were."));
                    return None;
                }
            }
        }
        Some(path)
    }

    pub(super) fn save_description(&mut self) {
        let Some((description, job)) = self.description_to_save() else { return };
        let suggested = tf("{name} audio description.mp3", &[("name", &without_extension(&self.video.name))]);
        let chosen = self.ask().save_file(t("Save the audio description"), &suggested, t("MP3 audio"), &["mp3"]);
        let Some(path) = chosen.and_then(|path| self.with_extension(path, "mp3")) else { return };
        self.start_saving_description(description, job, path, None);
    }

    /// Saves a copy of the video with the description as an extra audio track.
    fn save_described_video(&mut self) {
        let Some((description, job)) = self.description_to_save() else { return };
        let Some(video) = self.video.file.clone() else { return };
        let Some(ffmpeg) = self.video.ffmpeg.clone().or_else(video::find_program) else {
            return self.set_error(crate::platform::ffmpeg_help());
        };
        // The same kind as the original, which its pictures and sound suit.
        let extension = if video.extension().is_some_and(|e| e.eq_ignore_ascii_case("mov")) { "mov" } else { "mp4" };
        let name = without_extension(&self.video.name);
        let suggested = format!("{}.{extension}", tf("{name} with audio description", &[("name", &name)]));
        let title = t("Save a copy of the video with the audio description");
        let chosen = self.ask().save_file(title, &suggested, t("MP4 and MOV videos"), &[extension]);
        let Some(path) = chosen.and_then(|path| self.with_extension(path, extension)) else { return };
        let same = |a: &PathBuf, b: &PathBuf| a.canonicalize().is_ok_and(|a| b.canonicalize().is_ok_and(|b| a == b));
        if same(&path, &video) {
            return self.set_error(t("That is the original video, which is never changed. Choose another name."));
        }
        self.start_saving_description(description, job, path, Some(DescribedVideo { ffmpeg, video }));
    }

    fn start_saving_description(
        &mut self,
        description: Arc<Description>,
        job: SpeechJob,
        path: PathBuf,
        into: Option<DescribedVideo>,
    ) {
        let (id, control) = self.video.start(JobKind::Saving);
        self.video.saving_as = display_name(&path);
        self.set_info(tf("Saving {name}.", &[("name", &self.video.saving_as)]));
        worker::save_description(&self.rep, id, control, job, description, path, into);
    }

    pub(super) fn description_saved(&mut self, id: u64, result: Result<Option<usize>, String>) {
        if !self.video.is_current(id) {
            return;
        }
        self.video.job = None;
        self.video.progress = 0.0;
        match result {
            Ok(Some(left_out)) => {
                let saved = tf("Saved {name}.", &[("name", &self.video.saving_as)]);
                let note = match left_out {
                    0 => String::new(),
                    1 => format!(" {}", t("1 description was left out, as there wasn't time to say it.")),
                    n => format!(
                        " {}",
                        tf("{count} descriptions were left out, as there wasn't time to say them.", &[("count", &n)])
                    ),
                };
                self.set_success(format!("{saved}{note}"));
            }
            Ok(None) => self.set_info(t("Stopped saving. No file was written.")),
            Err(e) => self.set_error(e),
        }
    }

    pub(super) fn stop_video(&mut self) {
        match &self.video.job {
            Some((kind, control)) => {
                control.request_stop();
                // The local AI system can't be interrupted partway through an answer.
                self.set_info(match kind {
                    JobKind::Describing => t("Stopping, once the current moment has been described."),
                    JobKind::Saving => t("Stopping."),
                });
            }
            None => self.set_info(t("No video is being described.")),
        }
    }

    fn video_bar(&self, ui: &mut Ui) {
        let percent = format!("{:.0}", self.video.progress * 100.0);
        let text = match self.video.job {
            Some((JobKind::Describing, _)) => tf("Describing, {percent}%", &[("percent", &percent)]),
            Some((JobKind::Saving, _)) => tf("Saving, {percent}%", &[("percent", &percent)]),
            None => t("Nothing is happening").to_owned(),
        };
        progress_bar(ui, "video_progress", t("Progress"), Some(self.video.progress), &text);
    }

    pub(super) fn show_video(&mut self, ui: &mut Ui) {
        heading(ui, t("Describe Video"), 2);
        let picker = path_field(
            ui,
            t("Video to describe (MP4 or MOV). Type its path and press Enter, or use the button to choose it."),
            "video_path",
            &mut self.video.path_input,
            t("Choose a video"),
            Some(&shortcuts::OPEN),
        );
        if picker.entered {
            let typed = self.video.path_input.trim().to_owned();
            if typed.is_empty() {
                self.set_error(t("Type the path of a video first."));
            } else {
                self.open_video(PathBuf::from(typed));
            }
        }
        if picker.choose {
            self.choose_video();
        }
        ui.label(t(
            "Pictures are taken from the video with ffmpeg and described by the local AI system chosen on the Settings \
             tab, so the video never leaves this computer. The audio description is an MP3 file as long as the video, \
             to play along with it, in the voice chosen on the General tab. It can also be \
             added to a copy of the video as an extra audio track, mixed with the video's own \
             sound, if it is as long as the video. It doesn't avoid \
             speech in the video.",
        ));
        if self.settings.provider != Provider::System {
            ui.label(tf(
                "{service} is a cloud service: the descriptions are sent to it over the internet when you save them.",
                &[("service", &self.settings.provider.label())],
            ));
        }

        let names = video::INTERVALS.map(interval_name);
        let mut index = video::INTERVALS.iter().position(|i| *i == self.settings.video_interval).unwrap_or(0);
        if dropdown(ui, "video_interval", t("How often to describe what is on screen"), &names, &mut index) {
            self.settings.video_interval = video::INTERVALS[index];
            self.save_settings();
            if self.video.file.is_some() {
                self.set_info(t("Press Describe to use this for the video that is open."));
            }
        }

        let buttons = [
            RowButton { action: Action::Describe, salt: "describe", text: t("Describe"), shortcut: None },
            RowButton { action: Action::Stop, salt: "stop", text: t("Stop"), shortcut: Some(&shortcuts::STOP) },
            RowButton {
                action: Action::Save,
                salt: "save",
                text: t("Save Audio Description"),
                shortcut: Some(&shortcuts::SAVE),
            },
            RowButton {
                action: Action::SaveVideo,
                salt: "save_video",
                text: t("Save Video with Description"),
                shortcut: None,
            },
        ];
        match button_row(ui, &buttons) {
            Some(Action::Describe) => self.describe_video(),
            Some(Action::Stop) => self.stop_video(),
            Some(Action::Save) => self.save_description(),
            Some(Action::SaveVideo) => self.save_described_video(),
            None => {}
        }
        self.video_bar(ui);
        text_area(ui, t("Descriptions, each with its time in the video"), &self.video.text);
    }
}
