//! The Wordlist tab: importing wordlists, and turning them on, off or removing
//! them. They change how words are spoken, for pronunciation or to keep what is
//! read aloud suitable for a classroom.

use egui::Ui;

use super::App;
use super::widgets::{dropdown_with_button, full_button, full_checkbox, heading};
use crate::i18n::{t, tf};
use crate::store::Installed;
use crate::text::display_name;
use crate::wordlist;
use crate::worker::sentence;

/// The Wordlist tab's wordlists, which the General tab reads to know which are
/// turned on.
pub(super) struct WordlistState {
    pub(super) installed: Vec<Installed>,
    /// They couldn't be read, so which are turned on isn't known.
    unread: bool,
    /// The one chosen in the dropdown of wordlists to remove.
    to_remove: usize,
}

impl WordlistState {
    /// `Err` if they couldn't be read.
    pub(super) fn new(installed: Result<Vec<Installed>, ()>) -> Self {
        Self { unread: installed.is_err(), installed: installed.unwrap_or_default(), to_remove: 0 }
    }
}

impl App {
    /// Whether every wordlist that is turned on can be used, or a message
    /// saying why not. Someone relying on one to keep a reading suitable for a
    /// class must not get the original words.
    pub(super) fn check_wordlists(&mut self) -> Result<(), String> {
        if self.wordlists.unread {
            // It may only have been in use by another program.
            match self.store.wordlists() {
                Ok(lists) => self.wordlists = WordlistState::new(Ok(lists)),
                Err(e) => {
                    log::error!("Could not read the wordlists: {e:#}");
                    return Err(t("The wordlists could not be read.").to_owned());
                }
            }
        }
        match self.wordlists.installed.iter().find(|w| w.enabled && !w.usable) {
            None => Ok(()),
            Some(broken) => Err(tf(
                "The wordlist {name} is turned on but is damaged, so nothing was read or saved. Turn it off or remove \
                 it on the Wordlist tab.",
                &[("name", &broken.list.name)],
            )),
        }
    }

    fn reload_wordlists(&mut self) {
        match self.store.wordlists() {
            Ok(lists) => {
                self.wordlists.installed = lists;
                self.wordlists.unread = false;
                if self.wordlists.to_remove >= self.wordlists.installed.len() {
                    self.wordlists.to_remove = 0;
                }
            }
            Err(e) => {
                log::error!("Could not read the wordlists: {e:#}");
                self.set_error(t("The wordlists could not be read."));
            }
        }
    }

    fn import_wordlist(&mut self) {
        let Some(path) = self.ask().pick_file(t("Choose a wordlist to import"), t("XML wordlists"), &["xml"]) else {
            return;
        };
        let result = wordlist::read_file(&path).and_then(|xml| self.store.import_wordlist(&xml));
        match result {
            Ok(name) => {
                self.reload_wordlists();
                self.set_success(tf("Imported the wordlist {name}. It is turned on.", &[("name", &name)]));
            }
            Err(e) => {
                log::warn!("Importing a wordlist failed: {e:#}");
                self.set_error(tf(
                    "{name} could not be imported: {error}",
                    &[("name", &display_name(&path)), ("error", &sentence(&e))],
                ));
            }
        }
    }

    fn remove_wordlist(&mut self) {
        let Some(item) = self.wordlists.installed.get(self.wordlists.to_remove) else {
            return self.set_error(t("There are no wordlists to remove."));
        };
        let (id, name) = (item.id, item.list.name.clone());
        let question = tf("Remove the wordlist {name}? This can't be undone.", &[("name", &name)]);
        if !self.ask().confirm(t("Remove the wordlist"), &question) {
            return;
        }
        match self.store.remove_wordlist(id) {
            Ok(()) => {
                self.reload_wordlists();
                // With none left, the dropdown and this button go away.
                if self.wordlists.installed.is_empty() {
                    self.focus_wanted = Some("import");
                }
                self.set_success(tf("Removed the wordlist {name}.", &[("name", &name)]));
            }
            Err(e) => {
                log::error!("Could not remove a wordlist: {e:#}");
                self.set_error(tf("The wordlist {name} could not be removed.", &[("name", &name)]));
            }
        }
    }

    pub(super) fn show_wordlists(&mut self, ui: &mut Ui) {
        heading(ui, t("Wordlist"), 2);
        ui.label(t(
            "Wordlists change how words are spoken, to fix pronunciation or to keep what is read aloud suitable for a \
             classroom. The text you see isn't changed, only what is spoken and saved.",
        ));
        let import = full_button(ui, "import", t("Import a wordlist"), None);
        if self.wants_focus("import") {
            import.request_focus();
        }
        if import.clicked() {
            self.import_wordlist();
        }

        heading(ui, t("Installed Wordlists"), 3);
        if self.wordlists.installed.is_empty() {
            ui.label(t("No wordlists are installed."));
        }
        let mut toggled = None;
        for item in &mut self.wordlists.installed {
            let mut text = item.list.name.clone();
            if !item.list.description.is_empty() {
                text.push_str(": ");
                text.push_str(&item.list.description);
            }
            text.push(' ');
            text.push_str(&if item.usable {
                tf("({count} entries)", &[("count", &item.list.entries.len())])
            } else {
                t("(damaged, so it can't be used: remove it, then import it again)").to_owned()
            });
            if full_checkbox(ui, &format!("wordlist_{}", item.id), &mut item.enabled, &text).changed() {
                toggled = Some((item.id, item.enabled, item.list.name.clone()));
            }
        }
        if let Some((id, enabled, name)) = toggled {
            match (self.store.set_wordlist_enabled(id, enabled), enabled) {
                (Ok(()), true) => self.set_success(tf("Turned the wordlist {name} on.", &[("name", &name)])),
                (Ok(()), false) => self.set_success(tf("Turned the wordlist {name} off.", &[("name", &name)])),
                (Err(e), _) => {
                    log::error!("Could not change a wordlist: {e:#}");
                    // The checkbox goes back to what is saved, and still used.
                    if let Some(item) = self.wordlists.installed.iter_mut().find(|w| w.id == id) {
                        item.enabled = !enabled;
                    }
                    self.set_error(if enabled {
                        tf("The wordlist {name} could not be turned on.", &[("name", &name)])
                    } else {
                        tf("The wordlist {name} could not be turned off.", &[("name", &name)])
                    });
                }
            }
        }

        if !self.wordlists.installed.is_empty() {
            ui.add_space(8.0);
            let names: Vec<String> = self.wordlists.installed.iter().map(|w| w.list.name.clone()).collect();
            let remove = dropdown_with_button(
                ui,
                "remove_wordlist",
                t("Wordlist to remove"),
                &names,
                &mut self.wordlists.to_remove,
                "remove",
                t("Remove this wordlist"),
            );
            if remove.pressed {
                self.remove_wordlist();
            }
        }
    }
}

#[cfg(test)]
impl WordlistState {
    pub(super) fn select_for_test(&mut self, index: usize) {
        self.to_remove = index;
    }
}
