//! The General tab: choose a file, hear it, save it as MP3.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use egui::Ui;

use super::widgets::{RowButton, button_row, dropdown, editable_text_area, heading, path_field, progress_bar};
use super::{App, Loadable, shortcuts};
use crate::document::{self, Document, FileKind};
use crate::i18n::{t, tf};
use crate::speech::{Provider, Voice};
use crate::text::{as_file_name, display_name, without_extension};
use crate::vision::LocalAi;
use crate::web;
use crate::worker::{self, Control, SpeechJob};

/// Everything the General tab keeps.
#[derive(Default)]
pub(super) struct GeneralState {
    /// Whether to read a file or text typed into the window.
    pub(super) source: Source,
    pub(super) free_text: String,
    path_input: String,
    /// The file that is open.
    pub(super) opened: Option<Opened>,
    pub(super) web_input: String,
    /// The web page that is open, and the address in the box when it, or the
    /// last page that couldn't be, was asked for.
    page: Option<Opened>,
    page_address: String,
    /// Which request to open a file or page is the latest. Answers to others are ignored.
    pub(super) load_id: u64,
    /// The name of the file, or the site of the page, being opened, if one is.
    pub(super) loading: Option<String>,
    /// Which of the two it is.
    loading_source: Source,
    /// Read Aloud or Save to MP3 was pressed while the file or page was still
    /// being opened, so it is done when it is ready.
    pub(super) after_loading: Option<JobKind>,
    /// Reading aloud or saving, and how to pause or stop it.
    pub(super) job: Option<(JobKind, Arc<Control>)>,
    paused: bool,
    pub(super) progress: f32,
    /// Each speech service's voices, once asked for.
    pub(super) voices: HashMap<Provider, Loadable<Vec<Voice>>>,
    /// Which request for each service's voices is the latest. Answers to others
    /// are ignored, as they may be for an API key that has been replaced.
    pub(super) voices_ids: HashMap<Provider, u64>,
}

impl GeneralState {
    /// The file or page to read, if that is what is chosen and one is open.
    pub(super) fn chosen(&self) -> Option<&Opened> {
        match self.source {
            Source::File => self.opened.as_ref(),
            Source::Web => self.page.as_ref(),
            Source::FreeText => None,
        }
    }

    /// The name of what is being opened, if it is what is chosen to be read.
    fn loading_chosen(&self) -> Option<&String> {
        self.loading.as_ref().filter(|_| self.source == self.loading_source)
    }

    /// Starts opening something, or gives up on it, so that answers about
    /// anything asked for earlier are ignored.
    fn start_loading(&mut self, source: Source, name: Option<String>) {
        self.load_id += 1;
        self.loading = name;
        self.loading_source = source;
        self.after_loading = None;
    }

    /// Stops as the app closes. Returns the control of a job to wait for:
    /// saving has unfinished files to delete.
    pub(super) fn stop_for_exit(&mut self) -> Option<Arc<Control>> {
        let (kind, control) = self.job.take()?;
        control.request_stop();
        (kind == JobKind::Saving).then_some(control)
    }

    /// Reading aloud or saving has finished, one way or another.
    pub(super) fn finish_job(&mut self) {
        self.job = None;
        self.paused = false;
        self.progress = 0.0;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum JobKind {
    Speaking,
    Saving,
}

/// A file or web page that has been opened.
pub(super) struct Opened {
    /// The whole text, or an image's description.
    pub(super) text: Arc<String>,
    /// A book's chapters, which are saved a file for each.
    chapters: Arc<Vec<crate::document::Chapter>>,
    /// The file's name, or the page's headline.
    name: String,
}

/// Where the text to read comes from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Source {
    /// A document or image, chosen with the file picker.
    #[default]
    File,
    /// Text typed or pasted into the window.
    FreeText,
    /// A news article or other web page, by its address.
    Web,
}

impl Source {
    const ALL: [Source; 3] = [Source::File, Source::FreeText, Source::Web];

    fn label(self) -> &'static str {
        match self {
            Source::File => t("Read a File"),
            Source::FreeText => t("Free Text"),
            Source::Web => t("Web Reader"),
        }
    }
}

/// The buttons on the line that controls reading.
#[derive(Clone, Copy)]
enum Action {
    Read,
    Pause,
    Stop,
    Save,
}

impl App {
    /// The System voices, and each cloud service with a saved key.
    pub(super) fn available_providers(&self) -> Vec<Provider> {
        Provider::ALL.into_iter().filter(|p| *p == Provider::System || self.settings_tab.has_key(*p)).collect()
    }

    /// Starts finding a service's voices, unless they are known or on the way.
    pub(super) fn ensure_voices(&mut self, provider: Provider) {
        if matches!(self.general.voices.get(&provider), Some(Loadable::Ready(_) | Loadable::Loading)) {
            return;
        }
        let key = match provider {
            Provider::System => String::new(),
            _ => self.store.api_key(provider).ok().flatten().unwrap_or_default(),
        };
        self.general.voices.insert(provider, Loadable::Loading);
        let id = self.general.voices_ids.entry(provider).or_default();
        *id += 1;
        worker::load_voices(&self.rep, *id, provider, key);
    }

    /// Whether the chosen service's voices are on their way.
    pub(super) fn finding_voices(&self) -> bool {
        matches!(self.general.voices.get(&self.settings.provider), Some(Loadable::Loading))
    }

    /// Forgets a service's voices, and any answer about them still to come,
    /// because its API key has changed.
    pub(super) fn forget_voices(&mut self, provider: Provider) {
        self.general.voices.remove(&provider);
        *self.general.voices_ids.entry(provider).or_default() += 1;
    }

    pub(super) fn voices_loaded(&mut self, id: u64, provider: Provider, result: Result<Vec<Voice>, String>) {
        if self.general.voices_ids.get(&provider) != Some(&id) {
            return;
        }
        match result {
            Ok(voices) => {
                self.general.voices.insert(provider, Loadable::Ready(voices));
            }
            Err(e) => {
                self.general.voices.insert(provider, Loadable::Failed);
                if self.settings.provider == provider {
                    self.set_error(e);
                }
            }
        }
    }

    /// The voice to use with the current service. System voices can use the
    /// computer's default; the cloud services need a particular one.
    fn current_voice(&self) -> Option<String> {
        let provider = self.settings.provider;
        let saved = self.settings.voices.get(provider.key());
        let Some(Loadable::Ready(voices)) = self.general.voices.get(&provider) else {
            return (provider == Provider::System).then(String::new);
        };
        let known = saved.filter(|id| voices.iter().any(|v| &v.id == *id)).cloned();
        match provider {
            Provider::System => Some(known.unwrap_or_default()),
            _ => known.or_else(|| voices.first().map(|v| v.id.clone())),
        }
    }

    pub(super) fn choose_file(&mut self) {
        let chosen = self.ask().pick_file(
            t("Choose a file to read or an image to describe"),
            t("Documents and images"),
            document::EXTENSIONS,
        );
        if let Some(path) = chosen {
            self.open_file(path);
        }
    }

    pub(super) fn open_file(&mut self, path: PathBuf) {
        // A typed name starting with "-" must not look like an option to the
        // programs that convert photos.
        let path = std::path::absolute(&path).unwrap_or(path);
        // This is wanted now, rather than anything still waiting.
        self.asked.files.clear();
        // Choosing or dropping a file means reading a file.
        self.general.source = Source::File;
        self.general.path_input = path.display().to_string();
        // Whatever was open is finished with, even if this can't be read, so that
        // what is read aloud is never a file other than the one in the box.
        self.general.opened = None;
        self.general.start_loading(Source::File, None);
        let Some(kind) = FileKind::of_file(&path) else {
            self.set_error(t("This kind of file can't be read. Choose a PDF, TXT, DOCX, ODT, PPTX, EPUB, CSV, XLSX, ODS, JPEG, JPEG XL, HEIF or HEIC file."));
            return;
        };
        let name = display_name(&path);
        self.set_info(if kind.is_image() {
            tf("Describing {name}.", &[("name", &name)])
        } else {
            tf("Opening {name}.", &[("name", &name)])
        });
        self.general.loading = Some(name);
        let ai = self.local_ai();
        worker::load_file(
            &self.rep,
            self.general.load_id,
            path,
            kind,
            ai,
            self.settings.resolve_gps,
            self.settings_tab.models_id,
        );
    }

    /// The local AI system chosen on the Settings tab.
    pub(super) fn local_ai(&self) -> LocalAi {
        LocalAi {
            kind: self.settings.ai_kind,
            address: self.settings.ai_address.clone(),
            model: self.settings.ai_model.clone(),
        }
    }

    /// Fetches the page at the address in the box. Returns whether the address
    /// is one that can be asked for.
    pub(super) fn open_page(&mut self) -> bool {
        self.asked.files.clear();
        self.general.source = Source::Web;
        self.general.page = None;
        self.general.start_loading(Source::Web, None);
        let url = match web::address(&self.general.web_input) {
            Ok(url) => url,
            Err(e) => {
                self.set_error(worker::sentence(&e));
                return false;
            }
        };
        self.general.web_input = url.to_string();
        self.general.page_address = self.general.web_input.clone();
        let site = web::site(&url);
        self.set_info(tf("Opening {name}.", &[("name", &site)]));
        self.general.loading = Some(site);
        worker::load_page(&self.rep, self.general.load_id, url);
        true
    }

    pub(super) fn page_loaded(&mut self, id: u64, result: Result<web::Article, String>) {
        if id != self.general.load_id {
            return;
        }
        let result = result.map(|article| {
            // From here on it is known by its headline.
            self.general.loading = Some(article.title);
            Document::plain(article.text)
        });
        self.file_loaded(id, result);
    }

    /// When Read Aloud or Save is pressed with a web address in the box whose
    /// page isn't open, opens it, so that pasting an address and pressing one
    /// button is enough. Returns whether there is nothing more to do for now.
    fn open_page_first(&mut self) -> bool {
        let general = &mut self.general;
        if general.source == Source::Web && general.web_input.trim().is_empty() {
            // The page that was open isn't the one in the box any more.
            general.page = None;
        }
        let typed = general.web_input.trim();
        let same = typed == general.page_address;
        if general.source != Source::Web
            || typed.is_empty()
            || general.job.is_some()
            || (same && (general.page.is_some() || general.loading_chosen().is_some()))
        {
            return false;
        }
        !self.open_page()
    }

    pub(super) fn file_loaded(&mut self, id: u64, result: Result<Document, String>) {
        if id != self.general.load_id {
            return;
        }
        let name = self.general.loading.take().unwrap_or_default();
        let after = self.general.after_loading.take().filter(|_| self.general.source == self.general.loading_source);
        match result {
            Ok(Document { text, chapters }) => {
                let words = text.split_whitespace().count();
                let chapter_count = chapters.len();
                let opened = Some(Opened { text: Arc::new(text), chapters: Arc::new(chapters), name: name.clone() });
                match self.general.loading_source {
                    Source::Web => self.general.page = opened,
                    _ => self.general.opened = opened,
                }
                match after {
                    Some(JobKind::Speaking) => self.start_reading(),
                    Some(JobKind::Saving) => self.start_saving(),
                    None if chapter_count > 1 => self.set_success(tf(
                        "{name} is ready to read aloud: {words} words in {chapters} chapters.",
                        &[("name", &name), ("words", &words), ("chapters", &chapter_count)],
                    )),
                    None => self.set_success(tf(
                        "{name} is ready to read aloud: {words} words.",
                        &[("name", &name), ("words", &words)],
                    )),
                }
            }
            Err(e) => self.set_error(format!("{name}: {e}")),
        }
    }

    /// What's needed to speak, or a message saying what's missing.
    pub(super) fn speech_job(&mut self) -> Result<SpeechJob, String> {
        let (text, chapters) = match self.general.source {
            Source::File | Source::Web => {
                if let Some(name) = self.general.loading_chosen() {
                    return Err(tf("{name} is still being opened.", &[("name", name)]));
                }
                let Some(opened) = self.general.chosen() else {
                    return Err(match self.general.source {
                        Source::Web if self.general.web_input.trim().is_empty() => {
                            t("Paste the web address of an article first.").to_owned()
                        }
                        Source::Web => t("The web page isn't open yet.").to_owned(),
                        _ => t("Choose a file first.").to_owned(),
                    });
                };
                (opened.text.clone(), opened.chapters.clone())
            }
            Source::FreeText => {
                if self.general.free_text.trim().is_empty() {
                    return Err(t("Type some text to read first.").to_owned());
                }
                (Arc::new(self.general.free_text.clone()), Arc::default())
            }
        };
        if self.general.job.is_some() {
            return Err(t("Something is already being read or saved. Stop it first.").to_owned());
        }
        self.speech_job_for(text, chapters)
    }

    /// What's needed to speak `text` in the chosen voice, or a message saying
    /// what's missing.
    pub(super) fn speech_job_for(
        &mut self,
        text: Arc<String>,
        chapters: Arc<Vec<document::Chapter>>,
    ) -> Result<SpeechJob, String> {
        let provider = self.settings.provider;
        let Some(voice) = self.current_voice() else {
            // If finding them failed earlier, this tries again.
            self.ensure_voices(provider);
            return Err(tf(
                "The {service} voices aren't available yet. Try again in a moment.",
                &[("service", &provider.label())],
            ));
        };
        let key = match provider {
            Provider::System => String::new(),
            _ => match self.store.api_key(provider) {
                Ok(Some(key)) => key,
                _ => {
                    return Err(tf(
                        "Save an API key for {service} on the Settings tab first.",
                        &[("service", &provider.label())],
                    ));
                }
            },
        };
        self.check_wordlists()?;
        let wordlists = self.wordlists.installed.iter().filter(|w| w.enabled).map(|w| w.list.clone()).collect();
        Ok(SpeechJob { text, provider, key, voice, wordlists, chapters })
    }

    /// While a file is being opened, notes that `kind` should be done once it
    /// is ready, and says so. Returns whether it did.
    fn wait_for_loading(&mut self, kind: JobKind) -> bool {
        let Some(name) = self.general.loading_chosen().cloned() else {
            return false;
        };
        // It couldn't go ahead once the file is ready, and Escape would stop
        // what is running, so say so now rather than promise.
        if self.general.job.is_some() {
            self.set_error(t("Something is already being read or saved. Stop it first."));
            return true;
        }
        self.general.after_loading = Some(kind);
        self.set_info(match kind {
            JobKind::Speaking => {
                tf("{name} will be read aloud when it is ready. Press Escape to stop.", &[("name", &name)])
            }
            JobKind::Saving => {
                tf("{name} will be saved as an MP3 file when it is ready. Press Escape to stop.", &[("name", &name)])
            }
        });
        true
    }

    pub(super) fn read_aloud(&mut self) {
        if !self.open_page_first() && !self.wait_for_loading(JobKind::Speaking) {
            self.start_reading();
        }
    }

    /// Reads what is open, whatever has been typed in the address box since it
    /// was asked for.
    fn start_reading(&mut self) {
        let job = match self.speech_job() {
            Ok(job) => job,
            Err(e) => return self.set_error(e),
        };
        let control = Arc::new(Control::default());
        self.general.job = Some((JobKind::Speaking, control.clone()));
        self.general.progress = 0.0;
        self.set_info(t("Reading aloud."));
        worker::speak(&self.rep, control, job);
    }

    pub(super) fn save_as_mp3(&mut self) {
        if !self.open_page_first() && !self.wait_for_loading(JobKind::Saving) {
            self.start_saving();
        }
    }

    /// Saves what is open, as `start_reading` reads it.
    fn start_saving(&mut self) {
        let job = match self.speech_job() {
            Ok(job) => job,
            Err(e) => return self.set_error(e),
        };
        let stem = match (self.general.source, self.general.chosen()) {
            (Source::File, Some(file)) => without_extension(&file.name).to_owned(),
            (_, Some(page)) => as_file_name(&page.name),
            (_, None) => String::new(),
        };
        let stem = if stem.is_empty() { t("speech") } else { &stem };
        let suggested = format!("{stem}.mp3");
        let Some(mut path) =
            self.ask().save_file(t("Save the speech as an MP3 file"), &suggested, t("MP3 audio"), &["mp3"])
        else {
            return;
        };
        // The save dialog asked about the name as typed, not with this added.
        let added_extension = !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("mp3"));
        if added_extension {
            path.as_mut_os_string().push(".mp3");
        }
        // Long text is saved as numbered parts, which the save dialog didn't
        // ask about either, so any already there are asked about here.
        let outputs = match job.output_paths(&path, self.settings.stitch_parts) {
            Ok(outputs) => outputs,
            Err(e) => return self.set_error(worker::sentence(&e)),
        };
        let existing: Vec<String> = outputs
            .iter()
            .filter(|p| (added_extension || **p != path) && p.exists())
            .map(|p| display_name(p))
            .collect();
        if !existing.is_empty() {
            let count = outputs.len();
            let parts = if job.by_chapter(self.settings.stitch_parts) {
                tf("The book will be saved in {count} files, one for each chapter.", &[("count", &count)]) + " "
            } else if count > 1 {
                tf("The text is long, so it will be saved in {count} parts.", &[("count", &count)]) + " "
            } else {
                String::new()
            };
            let files = existing.join(", ");
            let exists = if existing.len() == 1 {
                tf("This file already exists: {files}.\n\nReplace it?", &[("files", &files)])
            } else {
                tf("These files already exist: {files}.\n\nReplace them?", &[("files", &files)])
            };
            if !self.ask().confirm(t("Replace files?"), &format!("{parts}{exists}")) {
                return self.set_info(t("Nothing was saved, so the existing files are as they were."));
            }
        }
        let control = Arc::new(Control::default());
        self.general.job = Some((JobKind::Saving, control.clone()));
        self.general.progress = 0.0;
        self.set_info(tf("Saving {name}.", &[("name", &display_name(&path))]));
        worker::save_mp3(&self.rep, control, job, path, self.settings.stitch_parts);
    }

    pub(super) fn toggle_pause(&mut self) {
        match &self.general.job {
            Some((JobKind::Speaking, control)) => {
                let paused = !self.general.paused;
                control.set_paused(paused);
                self.general.paused = paused;
                self.set_info(if paused { t("Paused.") } else { t("Resumed.") });
            }
            Some((JobKind::Saving, _)) => self.set_error(t("Saving can't be paused, but it can be stopped.")),
            None => self.set_error(t("Nothing is being read aloud.")),
        }
    }

    /// Whether an MP3 is being saved.
    pub(super) fn saving(&self) -> bool {
        matches!(self.general.job, Some((JobKind::Saving, _)))
    }

    pub(super) fn stop(&mut self) {
        // Nothing waiting may start once Stop is pressed. A file waiting for an
        // MP3 to be saved is all that stops: pressing it again stops the saving.
        let waiting = self.asked.files.drain(..).next();
        if let Some(path) = waiting
            && (self.saving() || (self.general.job.is_none() && self.general.loading.is_none()))
        {
            self.set_info(tf("Stopped opening {name}.", &[("name", &display_name(&path))]));
        } else if let Some((_, control)) = &self.general.job {
            control.request_stop();
            self.general.paused = false;
            self.set_info(t("Stopping."));
        } else if let Some(name) = self.general.loading.take() {
            // The work can't be interrupted, but its answer will be ignored.
            self.general.load_id += 1;
            self.general.after_loading = None;
            self.set_info(tf("Stopped opening {name}.", &[("name", &name)]));
        } else {
            self.set_info(t("Nothing is being read aloud."));
        }
    }

    /// Stops reading aloud, but not saving, to make way for something else.
    /// Returns whether there is still something to wait for.
    pub(super) fn stop_speaking(&mut self) -> bool {
        let Some((JobKind::Speaking, control)) = &self.general.job else {
            return false;
        };
        control.request_stop();
        self.general.paused = false;
        true
    }

    /// A full-width progress bar. Screen readers get it as a progress indicator
    /// named "Progress", with a description of what is happening as its value.
    fn progress_bar(&self, ui: &mut Ui) {
        let percent = format!("{:.0}", self.general.progress * 100.0);
        let (fraction, text) = match (&self.general.job, &self.general.loading) {
            (Some((JobKind::Speaking, _)), _) if self.general.paused => {
                (Some(self.general.progress), t("Paused").to_owned())
            }
            (Some((JobKind::Speaking, _)), _) => {
                (Some(self.general.progress), tf("Reading aloud, {percent}%", &[("percent", &percent)]))
            }
            (Some((JobKind::Saving, _)), _) => {
                (Some(self.general.progress), tf("Saving, {percent}%", &[("percent", &percent)]))
            }
            (None, Some(name)) => (None, tf("Opening {name}", &[("name", name)])),
            (None, None) => (Some(0.0), t("Nothing is happening").to_owned()),
        };
        progress_bar(ui, "progress", t("Progress"), fraction, &text);
    }

    fn voice_dropdown(&mut self, ui: &mut Ui) {
        let provider = self.settings.provider;
        // Saving a new key forgets that service's voices.
        if !self.general.voices.contains_key(&provider) {
            self.ensure_voices(provider);
        }
        let voices: Option<Vec<Voice>> = match self.general.voices.get(&provider) {
            Some(Loadable::Ready(voices)) => Some(voices.clone()),
            _ => None,
        };
        let Some(voices) = voices else {
            let placeholder = match self.general.voices.get(&provider) {
                Some(Loadable::Failed) => t("No voices could be found"),
                _ => t("Finding voices"),
            };
            let mut none = 0;
            dropdown(ui, "voice", t("Voice"), &[placeholder.to_owned()], &mut none);
            return;
        };
        let system = provider == Provider::System;
        let mut names: Vec<String> = Vec::with_capacity(voices.len() + 1);
        if system {
            names.push(t("The computer's default voice").to_owned());
        }
        names.extend(voices.iter().map(|v| v.name.clone()));
        let offset = usize::from(system);
        let current = self.current_voice().unwrap_or_default();
        let mut index = voices.iter().position(|v| v.id == current).map_or(0, |i| i + offset);
        if dropdown(ui, "voice", t("Voice"), &names, &mut index) {
            let id = if system && index == 0 { String::new() } else { voices[index - offset].id.clone() };
            self.settings.voices.insert(provider.key().to_owned(), id);
            self.save_settings();
        }
    }

    /// The box for a file's path, with its Choose button.
    fn file_picker(&mut self, ui: &mut Ui) {
        let picker = path_field(
            ui,
            t(
                "File to read (PDF, TXT, DOCX, ODT, PPTX, EPUB, CSV, XLSX or ODS) or image to describe (JPEG, JPEG XL, HEIF or HEIC). Type its path and press Enter, or use the button to choose it.",
            ),
            "file_path",
            &mut self.general.path_input,
            t("Choose a file"),
            Some(&shortcuts::OPEN),
        );
        if picker.entered {
            let typed = self.general.path_input.trim().to_owned();
            if typed.is_empty() {
                self.set_error(t("Type the path of a file first."));
            } else {
                self.open_file(PathBuf::from(typed));
            }
        }
        if picker.choose {
            self.choose_file();
        }
    }

    /// The box for a web address, with the button that opens it.
    fn web_address(&mut self, ui: &mut Ui) {
        let field = path_field(
            ui,
            t(
                "Web address of the news article to read. Paste it here, then press Read Aloud, or press Enter to open it first.",
            ),
            "web_address",
            &mut self.general.web_input,
            t("Open the page"),
            None,
        );
        if field.entered || field.choose {
            if self.general.web_input.trim().is_empty() {
                self.set_error(t("Paste the web address of an article first."));
            } else {
                self.open_page();
            }
        }
    }

    pub(super) fn show_general(&mut self, ui: &mut Ui) {
        heading(ui, t("General"), 2);

        let mut index = Source::ALL.iter().position(|s| *s == self.general.source).unwrap_or(0);
        let names: Vec<String> = Source::ALL.iter().map(|s| s.label().to_owned()).collect();
        if dropdown(ui, "source", t("What to read"), &names, &mut index) {
            self.general.source = Source::ALL[index];
        }
        match self.general.source {
            Source::File => self.file_picker(ui),
            Source::FreeText => {
                editable_text_area(
                    ui,
                    t("Free Text: type or paste the text to read aloud"),
                    "free_text",
                    &mut self.general.free_text,
                );
            }
            Source::Web => self.web_address(ui),
        }

        let providers = self.available_providers();
        let names: Vec<String> = providers.iter().map(|p| p.label().to_owned()).collect();
        let mut index = providers.iter().position(|p| *p == self.settings.provider).unwrap_or(0);
        if dropdown(ui, "provider", t("Speech Service"), &names, &mut index) {
            let provider = providers[index];
            self.settings.provider = provider;
            self.ensure_voices(provider);
            self.save_settings();
            // Said here too, because the Tab key doesn't stop at the note below.
            if provider == Provider::System {
                self.set_info(t("System voices stay on this computer."));
            } else {
                self.set_info(tf(
                    "{service} is a cloud service: the text is sent to it over the internet.",
                    &[("service", &provider.label())],
                ));
            }
        }
        if self.settings.provider != Provider::System {
            ui.label(tf(
                "{service} is a cloud service: the text is sent to it over the internet. System voices stay on this computer.",
                &[("service", &self.settings.provider.label())],
            ));
        }
        self.voice_dropdown(ui);

        let pause_label = if self.general.paused { t("Resume") } else { t("Pause") };
        let pressed = button_row(
            ui,
            &[
                RowButton {
                    action: Action::Read,
                    salt: "read",
                    text: t("Read Aloud"),
                    shortcut: Some(&shortcuts::READ),
                },
                RowButton {
                    action: Action::Pause,
                    salt: "pause",
                    text: pause_label,
                    shortcut: Some(&shortcuts::PAUSE),
                },
                RowButton { action: Action::Stop, salt: "stop", text: t("Stop"), shortcut: Some(&shortcuts::STOP) },
                RowButton {
                    action: Action::Save,
                    salt: "save",
                    text: t("Save as MP3"),
                    shortcut: Some(&shortcuts::SAVE),
                },
            ],
        );
        match pressed {
            Some(Action::Read) => self.read_aloud(),
            Some(Action::Pause) => self.toggle_pause(),
            Some(Action::Stop) => self.stop(),
            Some(Action::Save) => self.save_as_mp3(),
            None => {}
        }
        self.progress_bar(ui);
    }
}
