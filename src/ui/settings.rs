//! The Settings tab. Everything here is stored in the SQLite database as soon as
//! it is changed, apart from API keys, which have a button, because typing one
//! a character at a time shouldn't save each partial key.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use egui::Ui;

use super::widgets::{
    dropdown, dropdown_with_button, entered, full_button, full_checkbox, heading, password_field, path_field,
    text_field,
};
use super::{App, Loadable, appearance, shortcuts};
use crate::i18n::{self, t, tf};
use crate::logging;
use crate::speech::{self, Provider};
use crate::store::{AiKind, Appearance, Settings, Store};
use crate::vision;
use crate::worker;

/// What the Settings tab keeps beyond the settings it saves: what is typed in
/// its boxes before it is saved, and what it has found out.
pub(super) struct SettingsState {
    /// The service the API key box is for.
    key_service: Provider,
    pub(super) key_input: String,
    /// Which services have an API key saved.
    pub(super) saved_keys: HashMap<Provider, bool>,
    pub(super) ai_address_input: String,
    /// The local AI server's models.
    models: Loadable<Vec<String>>,
    /// Which request for the models is the latest. Answers to others are ignored.
    pub(super) models_id: u64,
    pub(super) log_dir_input: String,
    whisper_input: String,
    /// The languages on offer, and the name of the computer's, read when the
    /// Settings tab is opened rather than on every frame.
    pub(super) languages: Option<(Vec<i18n::Language>, String)>,
}

impl SettingsState {
    /// The boxes filled in from what is saved.
    pub(super) fn new(store: &Store, settings: &Settings) -> Self {
        let log_dir = settings.log_dir.clone().unwrap_or_else(|| crate::store::data_dir().join("logs"));
        Self {
            key_service: Provider::CLOUD[0],
            key_input: String::new(),
            saved_keys: Provider::CLOUD.iter().map(|p| (*p, store.api_key(*p).is_ok_and(|k| k.is_some()))).collect(),
            ai_address_input: settings.ai_address.clone(),
            models: Loadable::Loading,
            models_id: 0,
            log_dir_input: log_dir.display().to_string(),
            whisper_input: settings.whisper_program.as_deref().map(|p| p.display().to_string()).unwrap_or_default(),
            languages: None,
        }
    }

    /// Whether `provider` has an API key saved.
    pub(super) fn has_key(&self, provider: Provider) -> bool {
        self.saved_keys.get(&provider).copied().unwrap_or(false)
    }
}

impl App {
    pub(super) fn save_api_key(&mut self) {
        let provider = self.settings_tab.key_service;
        let key = self.settings_tab.key_input.trim().to_owned();
        if key.is_empty() {
            return self.set_info(tf("Type the {service} API key first.", &[("service", &provider.label())]));
        }
        if key.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return self.set_error(tf(
                "The {service} API key has spaces or other characters a key can't have.",
                &[("service", &provider.label())],
            ));
        }
        if let Err(e) = self.store.set_api_key(provider, &key) {
            log::error!("Could not save an API key: {e:#}");
            return self.set_error(tf("The {service} API key could not be saved.", &[("service", &provider.label())]));
        }
        self.settings_tab.key_input.clear();
        self.settings_tab.saved_keys.insert(provider, true);
        // A new key can see different voices.
        self.general.voices.remove(&provider);
        self.set_success(tf(
            "Saved the API key for {service}, without encryption. Its voices are on the General tab.",
            &[("service", &provider.label())],
        ));
    }

    fn remove_api_key(&mut self, provider: Provider) {
        if let Err(e) = self.store.remove_api_key(provider) {
            log::error!("Could not remove an API key: {e:#}");
            return self
                .set_error(tf("The {service} API key could not be removed.", &[("service", &provider.label())]));
        }
        self.settings_tab.saved_keys.insert(provider, false);
        self.general.voices.remove(&provider);
        if self.settings.provider == provider {
            self.settings.provider = Provider::System;
            self.ensure_voices(Provider::System);
            self.save_settings();
        }
        // The button just pressed has gone, so the focus needs somewhere to go.
        self.focus_wanted = Some("save_key");
        self.set_success(tf("Removed the API key for {service}.", &[("service", &provider.label())]));
    }

    fn api_keys_section(&mut self, ui: &mut Ui) {
        heading(ui, t("Speech Services"), 3);
        let where_stored = match self.store.path() {
            Some(path) => tf(
                "API keys are stored without encryption in {path}. Anyone who can read that file can use them.",
                &[("path", &path.display())],
            ),
            None => {
                t("API keys won't be kept after the app closes, because the settings database could not be opened.")
                    .to_owned()
            }
        };
        ui.label(where_stored);
        // With one box on show, this is where to see which services have a key.
        let names: Vec<String> = Provider::CLOUD
            .iter()
            .map(|p| {
                if self.settings_tab.has_key(*p) {
                    tf("{service} (key saved)", &[("service", &p.label())])
                } else {
                    p.label().to_owned()
                }
            })
            .collect();
        let mut index = Provider::CLOUD.iter().position(|p| *p == self.settings_tab.key_service).unwrap_or(0);
        if dropdown(ui, "key_service", t("Speech Service"), &names, &mut index) {
            self.settings_tab.key_service = Provider::CLOUD[index];
            // What was typed was meant for the other service, so it must never
            // be saved for this one.
            if !self.settings_tab.key_input.is_empty() {
                self.settings_tab.key_input.clear();
                self.set_info(t("Changing the speech service cleared the API key you had typed, which wasn't saved."));
            }
        }
        let provider = self.settings_tab.key_service;
        let saved = self.settings_tab.has_key(provider);
        let label = if saved {
            tf("{service} API key (one is saved; type a new one to replace it)", &[("service", &provider.label())])
        } else {
            tf("{service} API key", &[("service", &provider.label())])
        };
        // A box per service, as far as egui can tell, so that undo can't bring
        // back a key typed for another service.
        password_field(ui, &label, provider.key(), &mut self.settings_tab.key_input);
        if let Some(url) = provider.signup_url() {
            // Opens in the web browser. Hovering shows where it goes.
            ui.vertical_centered(|ui| {
                ui.hyperlink_to(tf("Sign up for {service}", &[("service", &provider.label())]), url)
            });
        }
        let save = full_button(ui, "save_key", t("Save API key"), Some(&shortcuts::SAVE));
        if self.wants_focus("save_key") {
            save.request_focus();
        }
        if save.clicked() {
            self.save_api_key();
        }
        let remove = tf("Remove the {service} API key", &[("service", &provider.label())]);
        if saved && full_button(ui, "remove_key", &remove, None).clicked() {
            self.remove_api_key(provider);
        }
    }

    fn appearance_section(&mut self, ui: &mut Ui) {
        heading(ui, t("Appearance and Sounds"), 3);
        let names: Vec<String> =
            Appearance::ALL.iter().map(|a| format!("{}: {}", a.label(), a.description())).collect();
        let mut index = Appearance::ALL.iter().position(|a| *a == self.settings.appearance).unwrap_or(0);
        if dropdown(ui, "appearance", t("Colours and text"), &names, &mut index) {
            self.settings.appearance = Appearance::ALL[index];
            appearance::apply(ui.ctx(), self.settings.appearance);
            self.save_settings();
            self.set_info(tf(
                "Using the {appearance} appearance.",
                &[("appearance", &self.settings.appearance.label())],
            ));
        }
        let mut play = self.settings.play_sounds;
        if full_checkbox(ui, "play_sounds", &mut play, t("Play sounds when something works, fails or asks a question"))
            .changed()
        {
            self.settings.play_sounds = play;
            self.save_settings();
            self.set_info(if play { t("Sounds are on.") } else { t("Sounds are off.") });
        }
    }

    /// The languages the window can be in, after "the computer's language".
    fn language_section(&mut self, ui: &mut Ui) {
        heading(ui, t("Language"), 3);
        let (languages, system) = self
            .settings_tab
            .languages
            .get_or_insert_with(|| {
                let languages = i18n::available();
                let system = i18n::system_language(&languages).map_or_else(|| "English".to_owned(), |l| l.name.clone());
                (languages, system)
            })
            .clone();
        let mut names = vec![tf("Same as this computer ({language})", &[("language", &system)])];

        names.extend(languages.iter().map(|l| l.name.clone()));
        let mut index = languages
            .iter()
            .position(|l| !self.settings.language.is_empty() && l.code.eq_ignore_ascii_case(&self.settings.language))
            .map_or(0, |i| i + 1);
        if dropdown(ui, "language", t("Language of the app's buttons and messages"), &names, &mut index) {
            self.settings.language = if index == 0 { String::new() } else { languages[index - 1].code.clone() };
            self.save_settings();
            match i18n::set_language(&self.settings.language) {
                Ok(()) => self.set_info(tf("The app is now in {language}.", &[("language", &names[index])])),
                Err(e) => {
                    log::warn!("Could not change the language: {e:#}");
                    self.set_error(tf(
                        "That translation can't be used, so the app is in English: {error}",
                        &[("error", &worker::sentence(&e))],
                    ));
                }
            }
        }
        ui.label(tf(
            "To add a language, save the template, translate it, and put it in {folder}. Then choose it here.",
            &[("folder", &i18n::folder().display())],
        ));
        if full_button(ui, "save_template", t("Save a template for a new translation"), None).clicked() {
            self.save_translation_template();
        }
    }

    fn save_translation_template(&mut self) {
        let Some(path) =
            self.ask().save_file(t("Save the translation template"), "template.xml", t("XML files"), &["xml"])
        else {
            return;
        };
        match std::fs::write(&path, i18n::TEMPLATE) {
            Ok(()) => self.set_success(tf("Saved the translation template as {path}.", &[("path", &path.display())])),
            Err(e) => {
                log::warn!("Could not save the translation template: {e:#}");
                self.set_error(tf("The template could not be saved: {error}.", &[("error", &e)]));
            }
        }
    }

    /// Asks the local AI server for its models, as the settings now have it.
    pub(super) fn request_models(&mut self, requested: bool) {
        self.settings_tab.models_id += 1;
        self.settings_tab.models = Loadable::Loading;
        let (kind, address) = (self.settings.ai_kind, self.settings.ai_address.clone());
        worker::list_models(&self.rep, self.settings_tab.models_id, kind, address, requested);
    }

    pub(super) fn models_listed(&mut self, id: u64, result: Result<Vec<String>, String>, requested: bool) {
        // An answer about a server or address that has since been changed.
        if id != self.settings_tab.models_id {
            return;
        }
        match result {
            Ok(models) => {
                if requested {
                    self.set_success(tf("Found {count} models.", &[("count", &models.len())]));
                }
                self.settings_tab.models = Loadable::Ready(models);
            }
            Err(e) => {
                self.settings_tab.models = Loadable::Failed;
                // At startup, not having a local AI system isn't a problem.
                if requested {
                    self.set_error(e);
                }
            }
        }
    }

    /// Checks the address box and starts listing that server's models.
    fn refresh_models(&mut self) {
        match vision::check_local_address(&self.settings_tab.ai_address_input) {
            Ok(address) => {
                self.settings_tab.ai_address_input = address.clone();
                self.settings.ai_address = address.clone();
                self.save_settings();
                self.set_info(t("Looking for models."));
                self.request_models(true);
            }
            Err(e) => self.set_error(worker::sentence(&e)),
        }
    }

    fn saving_section(&mut self, ui: &mut Ui) {
        heading(ui, t("Saving MP3 Files"), 3);
        ui.label(tf("Text over {count} characters is turned into speech in parts.", &[("count", &speech::PART_CHARS)]));
        let options = [
            t("Save each part as its own file, numbered part 1, part 2 and so on").to_owned(),
            t("Stitch the parts together into one file").to_owned(),
        ];
        let mut index = usize::from(self.settings.stitch_parts);
        if dropdown(ui, "stitch_parts", t("When long text is saved as MP3"), &options, &mut index) {
            self.settings.stitch_parts = index == 1;
            self.save_settings();
        }
    }

    fn images_section(&mut self, ui: &mut Ui) {
        heading(ui, t("Describing Images"), 3);
        let names: Vec<String> = AiKind::ALL.iter().map(|k| k.label().to_owned()).collect();
        let mut index = AiKind::ALL.iter().position(|k| *k == self.settings.ai_kind).unwrap_or(0);
        if dropdown(ui, "ai_kind", t("Local AI system"), &names, &mut index) {
            let old = self.settings.ai_kind;
            self.settings.ai_kind = AiKind::ALL[index];
            if self.settings_tab.ai_address_input == old.default_address() {
                self.settings_tab.ai_address_input = self.settings.ai_kind.default_address().to_owned();
            }
            self.settings.ai_model.clear();
            // Kept even if the address below needs correcting first.
            self.save_settings();
            self.refresh_models();
        }
        let field = text_field(
            ui,
            t("Local AI address, which must be on this computer"),
            "ai_address",
            &mut self.settings_tab.ai_address_input,
        );
        if entered(ui, &field) {
            self.refresh_models();
        }

        let mut models = vec![t("Choose a model automatically").to_owned()];
        if let Loadable::Ready(found) = &self.settings_tab.models {
            models.extend(found.iter().cloned());
        }
        // A saved model that the server isn't offering now stays visible.
        if !self.settings.ai_model.is_empty() && !models.contains(&self.settings.ai_model) {
            models.push(self.settings.ai_model.clone());
        }
        let mut index = models.iter().position(|m| *m == self.settings.ai_model).unwrap_or(0);
        let model = dropdown_with_button(
            ui,
            "ai_model",
            t("Image description model"),
            &models,
            &mut index,
            "refresh_models",
            t("Refresh the list of models"),
        );
        if model.changed {
            self.settings.ai_model = if index == 0 { String::new() } else { models[index].clone() };
            self.save_settings();
        }
        if model.pressed {
            self.refresh_models();
        }

        let options = [
            t("No, don't look up where photos were taken").to_owned(),
            t("Yes, send a photo's rounded location to OpenStreetMap to find the place name").to_owned(),
        ];
        let mut index = usize::from(self.settings.resolve_gps);
        let label = t("Say where a geotagged photo was taken, at the end of its description");
        if dropdown(ui, "resolve_gps", label, &options, &mut index) {
            self.settings.resolve_gps = index == 1;
            self.save_settings();
        }
    }

    fn set_whisper_program(&mut self, typed: &str) {
        let typed = typed.trim();
        self.settings_tab.whisper_input = typed.to_owned();
        self.settings.whisper_program = (!typed.is_empty()).then(|| PathBuf::from(typed));
        self.save_settings();
        match &self.settings.whisper_program {
            None => self.set_info(t("whisper.cpp will be looked for in the usual places.")),
            Some(path) if path.is_file() => {
                self.set_success(tf("Using whisper.cpp at {path}.", &[("path", &path.display())]))
            }
            Some(path) => self.set_error(tf(
                "There's no program at {path}. Choose whisper-cli instead.",
                &[("path", &path.display())],
            )),
        }
    }

    fn transcription_section(&mut self, ui: &mut Ui) {
        heading(ui, t("Transcribing Audio"), 3);
        ui.label(super::audio_tab::whisper_status(self.settings.whisper_program.as_deref()));
        let picker = path_field(
            ui,
            t(
                "whisper.cpp program (whisper-cli). Leave it empty to look in the usual places. Type its path and press \
               Enter, or use the button to choose it.",
            ),
            "whisper_program",
            &mut self.settings_tab.whisper_input,
            t("Choose the whisper.cpp program"),
            None,
        );
        if picker.entered {
            let typed = self.settings_tab.whisper_input.clone();
            self.set_whisper_program(&typed);
        }
        let extensions: &[&str] = if cfg!(windows) { &["exe"] } else { &[] };
        if picker.choose
            && let Some(path) = self.ask().pick_file(t("Choose the whisper.cpp program"), t("Programs"), extensions)
        {
            self.set_whisper_program(&path.display().to_string());
        }
    }

    fn set_log_dir(&mut self, dir: &Path) {
        match logging::set_dir(dir) {
            Ok(path) => {
                self.settings.log_dir = Some(dir.to_owned());
                self.save_settings();
                self.set_success(tf("The debug log is now {path}.", &[("path", &path.display())]));
            }
            Err(e) => {
                log::warn!("Could not move the log: {e:#}");
                self.set_error(tf("The debug log was not moved: {error}", &[("error", &worker::sentence(&e))]));
            }
        }
    }

    fn log_section(&mut self, ui: &mut Ui) {
        let picker = path_field(
            ui,
            t("Folder for debug logs. Type its path and press Enter, or use the button to choose it."),
            "log_dir",
            &mut self.settings_tab.log_dir_input,
            t("Choose the folder for debug logs"),
            None,
        );
        if picker.entered {
            let typed = PathBuf::from(self.settings_tab.log_dir_input.trim());
            self.set_log_dir(&typed);
        }
        if picker.choose
            && let Some(dir) = self.ask().pick_folder(t("Choose the folder for debug logs"))
        {
            self.settings_tab.log_dir_input = dir.display().to_string();
            self.set_log_dir(&dir);
        }
    }

    pub(super) fn show_settings(&mut self, ui: &mut Ui) {
        heading(ui, t("Settings"), 2);
        self.api_keys_section(ui);
        ui.add_space(8.0);
        self.appearance_section(ui);
        ui.add_space(8.0);
        self.language_section(ui);

        ui.add_space(8.0);
        self.saving_section(ui);
        ui.add_space(8.0);
        self.images_section(ui);
        self.log_section(ui);
        ui.add_space(8.0);
        self.transcription_section(ui);
        ui.add_space(8.0);
        self.updates_section(ui);
    }
}
