//! The window: tabs down the left, the selected pane on the right, and a status
//! bar along the bottom.
//!
//! Accessibility comes first here:
//! * egui publishes the interface to screen readers through AccessKit (UI
//!   Automation on Windows, NSAccessibility on macOS, AT-SPI on Linux).
//! * Every field and dropdown is linked to its visible label, tabs have the tab
//!   role and selected state, and the status bar is a live region, so progress
//!   and errors are announced without moving the focus.
//! * Everything works from the keyboard: Tab and Shift+Tab move between
//!   controls, Space or Enter activates them, and the shortcuts in
//!   `shortcuts.rs` work from anywhere. Tests in `tests.rs` hold this in place.
//! * When a control the focus is on goes away, the focus moves somewhere
//!   sensible, so nobody is left stranded.

mod appearance;
mod audio_tab;
mod general;
mod settings;
mod shortcuts;
#[cfg(test)]
mod tests;
mod updates;
mod video_tab;
mod widgets;
mod wordlist_tab;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use egui::accesskit::{Live, Role};
use egui::{RichText, Ui};

use crate::handover::{Listening, Request};
use crate::i18n::{t, tf};
use crate::sounds::Sound;
use crate::speech::Provider;
use crate::store::{Settings, Store};
use crate::worker::{Msg, Reporter};

/// The longest closing the app waits for its jobs to tidy up.
const EXIT_WAIT: Duration = Duration::from_secs(3);

/// Files chosen outside the window within this long of each other were chosen
/// together: file managers can start the app once for each.
const TOGETHER: Duration = Duration::from_secs(1);

/// Files chosen outside the window, waiting to be opened.
#[derive(Default)]
struct Asked {
    /// Those chosen together are read one after another.
    files: VecDeque<PathBuf>,
    /// Whether to read them aloud, rather than only open them.
    read: bool,
    /// The first of them takes the place of whatever can be heard.
    take_over: bool,
    /// The status bar has said that the next one is waiting.
    said: bool,
    /// The last one chosen, and when.
    last: Option<(PathBuf, Instant)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tab {
    General,
    Settings,
    Wordlist,
    AudioPlayer,
    DescribeVideo,
}

impl Tab {
    const ALL: [Tab; 5] = [Tab::General, Tab::Settings, Tab::Wordlist, Tab::AudioPlayer, Tab::DescribeVideo];

    /// Names the tab's button for the focus, whatever the language.
    fn id(self) -> &'static str {
        match self {
            Tab::General => "General",
            Tab::Settings => "Settings",
            Tab::Wordlist => "Wordlist",
            Tab::DescribeVideo => "Describe Video",
            Tab::AudioPlayer => "Audio Player",
        }
    }

    /// The name, in the language in use.
    fn name(self) -> &'static str {
        match self {
            Tab::General => t("General"),
            Tab::Settings => t("Settings"),
            Tab::Wordlist => t("Wordlist"),
            Tab::DescribeVideo => t("Describe Video"),
            Tab::AudioPlayer => t("Audio Player"),
        }
    }

    /// With an icon, as on the window. Screen readers get `name` instead.
    fn label(self) -> String {
        let icon = match self {
            Tab::General => "🏠",
            Tab::Settings => "⚙",
            Tab::Wordlist => "🏷",
            Tab::DescribeVideo => "🎬",
            Tab::AudioPlayer => "🎵",
        };
        format!("{icon}  {}", self.name())
    }
}

/// The native dialogs, and the sounds that say how things went, behind a trait
/// so the tests can stand in for them.
pub trait Dialogs {
    fn pick_file(&self, title: &str, kinds: &str, extensions: &[&str]) -> Option<PathBuf>;
    fn pick_folder(&self, title: &str) -> Option<PathBuf>;
    fn save_file(&self, title: &str, name: &str, kinds: &str, extensions: &[&str]) -> Option<PathBuf>;
    fn confirm(&self, title: &str, question: &str) -> bool;
    fn play(&self, sound: Sound);
}

/// The operating system's own dialogs, which screen readers already know.
pub struct NativeDialogs;

impl Dialogs for NativeDialogs {
    fn pick_file(&self, title: &str, kinds: &str, extensions: &[&str]) -> Option<PathBuf> {
        let dialog = rfd::FileDialog::new().set_title(title);
        // Programs on macOS and Linux have no extension to filter by.
        if extensions.is_empty() { dialog } else { dialog.add_filter(kinds, extensions) }.pick_file()
    }

    fn pick_folder(&self, title: &str) -> Option<PathBuf> {
        rfd::FileDialog::new().set_title(title).pick_folder()
    }

    fn save_file(&self, title: &str, name: &str, kinds: &str, extensions: &[&str]) -> Option<PathBuf> {
        rfd::FileDialog::new().set_title(title).set_file_name(name).add_filter(kinds, extensions).save_file()
    }

    fn play(&self, sound: Sound) {
        crate::sounds::play(sound);
    }

    fn confirm(&self, title: &str, question: &str) -> bool {
        rfd::MessageDialog::new()
            .set_title(title)
            .set_description(question)
            .set_buttons(rfd::MessageButtons::YesNo)
            .show()
            == rfd::MessageDialogResult::Yes
    }
}

enum Loadable<T> {
    Loading,
    Ready(T),
    Failed,
}

struct Status {
    text: String,
    error: bool,
}

pub struct App {
    store: Store,
    settings: Settings,
    rep: Reporter,
    rx: Receiver<Msg>,
    dialogs: Box<dyn Dialogs>,
    asked: Asked,
    /// Takes files from programs started while this window is open.
    pub listening: Option<Listening>,
    tab: Tab,
    status: Status,
    /// A control waiting to be given the keyboard focus, by name.
    focus_wanted: Option<&'static str>,
    /// Escape was pressed, and hasn't been acted on yet.
    escape_pressed: bool,
    /// F1 has replaced the selected tab's controls with the keyboard shortcuts.
    shortcuts_open: bool,
    focus_before_shortcuts: Option<egui::Id>,

    // What each tab keeps, apart from the settings it saves. A tab may look
    // at another's: the General tab reads the Wordlist tab's wordlists, for one.
    general: general::GeneralState,
    /// The Settings tab's boxes and lists. `settings` is what it has saved.
    settings_tab: settings::SettingsState,
    /// Checking for a new version, at startup or from the Settings tab.
    updates: updates::UpdateState,
    wordlists: wordlist_tab::WordlistState,
    video: video_tab::VideoState,
    audio: audio_tab::AudioState,
}

impl App {
    pub fn new(ctx: &egui::Context, store: Store, dialogs: Box<dyn Dialogs>, problem: String) -> Self {
        let (tx, rx) = channel();
        let rep = Reporter::new(tx, ctx.clone());
        let mut problems = vec![problem];
        let settings = store.settings().unwrap_or_else(|e| {
            problems.push(tf("Your settings could not be read: {error}.", &[("error", &format!("{e:#}"))]));
            Settings::default()
        });
        appearance::apply(ctx, settings.appearance);
        ctx.all_styles_mut(|style| {
            style.spacing.interact_size.y = widgets::CONTROL_HEIGHT;
            style.spacing.button_padding = egui::vec2(10.0, 6.0);
            style.text_styles.insert(egui::TextStyle::Body, egui::FontId::proportional(16.0));
            style.text_styles.insert(egui::TextStyle::Button, egui::FontId::proportional(16.0));
            style.text_styles.insert(egui::TextStyle::Heading, egui::FontId::proportional(24.0));
        });
        if let Err(e) = store.install_examples() {
            log::warn!("Could not install the example wordlists: {e:#}");
        }
        let wordlists = store.wordlists().map_err(|e| {
            problems.push(tf("The wordlists could not be read: {error}.", &[("error", &format!("{e:#}"))]));
        });
        let problem = problems.into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ");
        let mut app = Self {
            general: general::GeneralState::default(),
            settings_tab: settings::SettingsState::new(&store, &settings),
            updates: updates::UpdateState::default(),
            wordlists: wordlist_tab::WordlistState::new(wordlists),
            video: video_tab::VideoState::default(),
            audio: audio_tab::AudioState::default(),
            settings,
            store,
            rep,
            rx,
            dialogs,
            asked: Asked::default(),
            listening: None,
            tab: Tab::General,
            status: Status { text: t("Ready.").to_owned(), error: false },
            focus_wanted: Some(Tab::General.id()),
            escape_pressed: false,
            shortcuts_open: false,
            focus_before_shortcuts: None,
        };
        if !problem.is_empty() {
            app.set_error(problem);
        }
        // A saved key can have been removed by hand.
        if !app.available_providers().contains(&app.settings.provider) {
            app.settings.provider = Provider::System;
        }
        app.ensure_voices(app.settings.provider);
        app.request_models(false);
        app
    }

    /// For telling the window things from outside it.
    pub fn reporter(&self) -> Reporter {
        self.rep.clone()
    }

    /// Puts a message in the status bar, which screen readers announce. They
    /// ignore a live region whose text hasn't changed, so a repeated message
    /// gets a no-break space added to make it differ.
    fn announce(&mut self, text: String, error: bool) {
        log::debug!("Status: {text}");
        let mut text = text;
        if text == self.status.text.trim_end_matches('\u{a0}') && !self.status.text.ends_with('\u{a0}') {
            text.push('\u{a0}');
        }
        self.status = Status { text, error };
    }

    fn set_info(&mut self, text: impl Into<String>) {
        self.announce(text.into(), false);
    }

    /// Like `set_info`, for something asked for that has been done, with the
    /// success sound. Not for reading aloud or playing audio, which is heard.
    fn set_success(&mut self, text: impl Into<String>) {
        self.announce(text.into(), false);
        self.sound(Sound::Success);
    }

    /// Reports something that couldn't be done, with the failure sound.
    fn set_error(&mut self, text: impl Into<String>) {
        self.announce(text.into(), true);
        self.sound(Sound::Failure);
    }

    /// Plays a sound, unless sounds are turned off on the Settings tab.
    fn sound(&self, sound: Sound) {
        if self.settings.play_sounds {
            self.dialogs.play(sound);
        }
    }

    /// The dialogs, for asking something now: plays the alert sound first.
    fn ask(&self) -> &dyn Dialogs {
        self.sound(Sound::Alert);
        &*self.dialogs
    }

    /// Saves the settings, reporting any failure.
    fn save_settings(&mut self) {
        if let Err(e) = self.store.save_settings(&self.settings) {
            log::error!("Could not save the settings: {e:#}");
            self.set_error(tf("Your settings could not be saved: {error}.", &[("error", &format!("{e:#}"))]));
        }
    }

    fn handle_messages(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Asked(request, when) => self.file_asked_for(request, when),
                Msg::Voices(id, provider, result) => self.voices_loaded(id, provider, result),
                Msg::Models(id, result, requested) => self.models_listed(id, result, requested),
                Msg::Loaded(id, result) => self.file_loaded(id, result),
                Msg::PageLoaded(id, result) => self.page_loaded(id, result),
                Msg::LoadStatus(id, text) => {
                    if id == self.general.load_id {
                        self.set_info(text);
                    }
                }
                Msg::Progress(p) => self.general.progress = p.clamp(0.0, 1.0),
                Msg::Done(text, saved) => {
                    self.general.finish_job();
                    if saved { self.set_success(text) } else { self.set_info(text) }
                }
                Msg::Heard(id, result) => self.audio_heard(id, result),
                Msg::PlaylistHearing(id, heard) => self.playlist_hearing(id, heard),
                Msg::PlaylistHeard(id, found) => self.playlist_heard(id, found),
                Msg::Played(id, result) => self.audio_played(id, result),
                Msg::TranscribeStage(id, text) => self.transcription_stage(id, text),
                Msg::TranscribeProgress(id, p) => self.transcription_progress(id, p),
                Msg::Transcribed(id, result) => self.transcribed(id, result),
                Msg::VideoStage(id, text) => self.video_stage(id, text),
                Msg::VideoProgress(id, p) => self.video_progress(id, p),
                Msg::VideoDescribed(id, result) => self.video_described(id, result),
                Msg::VideoSaved(id, result) => self.description_saved(id, result),
                Msg::Update(result, requested) => self.update_checked(result, requested),
                Msg::Failed(text) => {
                    // Only reading aloud or saving fails this way. A file being
                    // opened, if any, carries on.
                    self.general.finish_job();
                    self.set_error(text);
                }
            }
        }
    }

    /// Whether `name` is waiting for the focus. Asking takes the request away.
    fn wants_focus(&mut self, name: &str) -> bool {
        if self.focus_wanted == Some(name) {
            self.focus_wanted = None;
            true
        } else {
            false
        }
    }

    pub(crate) fn switch_tab(&mut self, tab: Tab) {
        if self.tab != tab {
            log::debug!("Switched to tab {tab:?}");
            self.tab = tab;
        }
        // Translations added since are found on opening the tab.
        if tab == Tab::Settings {
            self.settings_tab.languages = None;
        }
        self.shortcuts_open = false;
        self.focus_before_shortcuts = None;
        self.focus_wanted = Some(tab.id());
    }

    fn tab_bar(&mut self, ui: &mut Ui) {
        // So screen readers can say "tab 1 of 5".
        ui.ctx().accesskit_node_builder(ui.unique_id(), |node| {
            node.set_role(Role::TabList);
            node.set_label(t("Tabs"));
        });
        ui.add_space(8.0);
        for tab in Tab::ALL {
            let selected = self.tab == tab;
            let button = egui::Button::selectable(selected, RichText::new(tab.label()).size(15.0))
                .min_size(egui::vec2(ui.available_width(), 34.0));
            let resp = widgets::stable_scope(ui, tab.id(), |ui| ui.add(button));
            let shortcut = ui.ctx().format_shortcut(&shortcuts::tab(tab));
            ui.ctx().accesskit_node_builder(resp.id, |node| {
                node.set_role(Role::Tab);
                node.set_label(tab.name());
                node.set_selected(selected);
                node.set_keyboard_shortcut(shortcut.clone());
            });
            if self.wants_focus(tab.id()) {
                resp.request_focus();
            }
            if resp.on_hover_text(shortcut).clicked() {
                self.switch_tab(tab);
            }
        }
    }

    fn status_bar(&mut self, ui: &mut Ui) {
        ui.add_space(2.0);
        let colour = if self.status.error { ui.visuals().error_fg_color } else { ui.visuals().text_color() };
        let resp = ui.add(egui::Label::new(RichText::new(&self.status.text).color(colour)).wrap());
        // An error interrupts whatever the screen reader is saying.
        let live = if self.status.error { Live::Assertive } else { Live::Polite };
        ui.ctx().accesskit_node_builder(resp.id, |node| {
            node.set_live(live);
        });
        ui.add_space(2.0);
    }

    fn open_dropped_file(&mut self, ctx: &egui::Context) {
        let dropped = ctx.input(|i| i.raw.dropped_files.first().map(|f| f.path().to_path_buf()));
        if let Some(path) = dropped {
            self.open_in_its_tab(ctx, path);
        }
    }

    /// Opens a file in the tab for its kind.
    fn open_in_its_tab(&mut self, ctx: &egui::Context, path: PathBuf) {
        self.asked.files.clear();
        let tab = if audio_tab::is_audio(&path) {
            Tab::AudioPlayer
        } else if crate::video::is_video(&path) {
            Tab::DescribeVideo
        } else {
            Tab::General
        };
        if self.tab != tab {
            self.switch_tab(tab);
        }
        self.close_shortcuts(ctx);
        match tab {
            Tab::AudioPlayer => self.open_audio(path),
            Tab::DescribeVideo => self.open_video(path),
            _ => self.open_file(path),
        }
    }

    /// Notes a file chosen outside the window, such as on the computer's
    /// right-click menu.
    fn file_asked_for(&mut self, request: Request, when: Instant) {
        let Request { path, read } = request;
        let together = self.asked.last.take().filter(|(_, last)| when.duration_since(*last) < TOGETHER);
        // Some file managers start the app twice for one double-click.
        let repeated = together.as_ref().is_some_and(|(last, _)| *last == path);
        self.asked.last = Some((path.clone(), when));
        if repeated {
            return;
        }
        self.asked.said = false;
        if read && self.asked.read && together.is_some() {
            return self.asked.files.push_back(path);
        }
        self.asked.files = VecDeque::from([path]);
        self.asked.read = read;
        self.asked.take_over = true;
        if read {
            // If finding them failed earlier, this tries again.
            self.ensure_voices(self.settings.provider);
        }
    }

    /// Opens the next file chosen outside the window, once it can be.
    fn open_asked_file(&mut self, ctx: &egui::Context) {
        let Some(path) = self.asked.files.front().cloned() else { return };
        if !self.asked.read {
            return self.open_in_its_tab(ctx, path);
        }
        if self.saving() {
            return self.say_waiting(&path, |name| {
                tf("{name} will be read aloud when the MP3 file is saved. Press Escape to cancel.", &[("name", name)])
            });
        }
        if self.asked.take_over {
            self.stop_playing();
            self.stop_speaking();
        }
        // When something stops or finishes, its last message comes back here.
        let busy = self.general.loading.is_some() || self.playing();
        if self.general.job.is_some() || (busy && !self.asked.take_over) {
            return;
        }
        if self.finding_voices() {
            return self.say_waiting(&path, |name| {
                tf("{name} will be read aloud when it is ready. Press Escape to stop.", &[("name", name)])
            });
        }
        let mut rest = std::mem::take(&mut self.asked.files);
        rest.pop_front();
        if self.tab != Tab::General {
            self.switch_tab(Tab::General);
        }
        self.close_shortcuts(ctx);
        self.open_file(path);
        // Not if it can't be read, which the status bar now says.
        if self.general.loading.is_some() {
            self.read_aloud();
        }
        self.asked.files = rest;
        self.asked.take_over = false;
        self.asked.said = false;
    }

    /// Says once that a file is waiting, and how to cancel it.
    fn say_waiting(&mut self, path: &Path, message: impl FnOnce(&String) -> String) {
        if !std::mem::replace(&mut self.asked.said, true) {
            self.set_info(message(&crate::text::display_name(path)));
        }
    }

    /// Stops everything as the app closes, and gives the jobs that have
    /// programs running or unfinished files a moment to end them and tidy up.
    fn stop_for_exit(&mut self) {
        let jobs = [self.audio.stop_for_exit(), self.general.stop_for_exit(), self.video.stop_for_exit()];
        let tidying: Vec<_> = jobs.into_iter().flatten().collect();
        let end = Instant::now() + EXIT_WAIT;
        // A job lets go of its control when it is done.
        while tidying.iter().any(|control| Arc::strong_count(control) > 1) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Everything inside the window, once a frame.
    pub fn show(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        self.handle_messages();
        if std::mem::take(&mut self.updates.open_downloads) {
            ctx.open_url(egui::OpenUrl::new_tab(crate::update::RELEASES_URL));
        }
        self.handle_shortcuts(&ctx);
        self.open_dropped_file(&ctx);
        self.open_asked_file(&ctx);
        egui::Panel::bottom("status_bar").show(ui, |ui| self.status_bar(ui));
        // The tabs give up some room when space is short, as when text is made
        // much larger, so the controls beside them stay usable.
        let tabs_width = (ui.available_width() * 0.34).clamp(110.0, 190.0);
        egui::Panel::left("tabs").resizable(false).exact_size(tabs_width).show(ui, |ui| self.tab_bar(ui));
        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                // Keep clear of the scroll bar, so it doesn't cover the controls.
                ui.set_max_width(ui.available_width() - 14.0);
                ui.spacing_mut().item_spacing.y = 8.0;
                match self.tab {
                    _ if self.shortcuts_open => self.shortcuts_view(ui),
                    Tab::General => self.show_general(ui),
                    Tab::Settings => self.show_settings(ui),
                    Tab::Wordlist => self.show_wordlists(ui),
                    Tab::DescribeVideo => self.show_video(ui),
                    Tab::AudioPlayer => self.show_audio(ui),
                }
            });
        });
        widgets::draw_focus_ring(&ctx);
    }
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, _ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        self.take_escape(raw_input);
    }

    /// Called even while the window is hidden, when `ui` isn't, so that files
    /// chosen outside it are read all the same.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.handle_messages();
        self.open_asked_file(ctx);
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.show(ui);
    }

    /// Called on closing the window and on Cmd+Q, after which macOS ends the
    /// app without returning to `main`.
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // First, so that a file chosen from now on gets a window of its own.
        if let Some(listening) = &self.listening {
            listening.stop();
        }
        self.stop_for_exit();
        crate::unfinished::delete();
        crate::platform::stop_started_ollama();
        log::info!("Exiting");
    }
}
