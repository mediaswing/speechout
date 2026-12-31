//! Checking for a new version: when the app starts, unless that is turned off,
//! and whenever the button on the Settings tab is pressed. A new version is
//! announced in the status bar and linked to from the Settings tab. One found
//! when the app starts is also shown in a dialog, which offers to open the
//! download page. Nothing is downloaded or installed by the app itself.

use egui::Ui;

use super::App;
use super::widgets::{dropdown_with_button, heading};
use crate::i18n::{t, tf};
use crate::update::{self, Version};
use crate::worker;

/// Where checking for a new version has got to.
#[derive(Default)]
pub(super) struct UpdateState {
    /// A newer version that GitHub has, once a check has found one.
    newer_version: Option<Version>,
    checking_for_updates: bool,
    /// The download page should open in the web browser on this frame.
    pub(super) open_downloads: bool,
}

impl App {
    /// The check when the app starts, if it is turned on. Its answer is only
    /// announced if there is a new version.
    pub fn check_for_updates_at_startup(&mut self) {
        if self.settings.check_updates {
            self.updates.checking_for_updates = true;
            worker::check_for_update(&self.rep, false);
        }
    }

    pub(super) fn check_for_updates_now(&mut self) {
        if self.updates.checking_for_updates {
            return self.set_info(t("Already checking for updates."));
        }
        self.updates.checking_for_updates = true;
        self.set_info(t("Checking for updates."));
        worker::check_for_update(&self.rep, true);
    }

    pub(super) fn update_checked(&mut self, result: Result<Option<Version>, String>, requested: bool) {
        self.updates.checking_for_updates = false;
        let current = Version::current();
        match result {
            Ok(Some(newer)) => {
                self.updates.newer_version = Some(newer);
                // Checking by hand happens on the Settings tab, beside the link.
                if !requested
                    && self.ask().confirm(
                        t("Update available"),
                        &tf(
                            "Version {newer} of {app} is available. You have {current}.\n\nOpen the download page in \
                             your web browser?",
                            &[("newer", &newer), ("app", &crate::APP_TITLE), ("current", &current)],
                        ),
                    )
                {
                    self.updates.open_downloads = true;
                    return self.set_info(tf(
                        "Opening the download page for version {newer} in your web browser.",
                        &[("newer", &newer)],
                    ));
                }
                // At startup, a problem already in the status bar matters more.
                if requested || !self.status.error {
                    self.set_info(tf(
                        "Version {newer} of {app} is available. You have {current}. The Updates section of the \
                         Settings tab has a link to download it.",
                        &[("newer", &newer), ("app", &crate::APP_TITLE), ("current", &current)],
                    ));
                }
            }
            Ok(None) => {
                self.updates.newer_version = None;
                if requested {
                    self.set_success(tf("You have the latest version, {current}.", &[("current", &current)]));
                }
            }
            // At startup, a failed check isn't worth interrupting anyone for.
            Err(e) if requested => self.set_error(tf("Could not check for updates. {error}", &[("error", &e)])),
            Err(_) => {}
        }
    }

    pub(super) fn updates_section(&mut self, ui: &mut Ui) {
        heading(ui, t("Updates"), 3);
        let current = Version::current();
        let about = match self.updates.newer_version {
            Some(newer) => tf(
                "This is version {current}. Version {newer} is available.",
                &[("current", &current), ("newer", &newer)],
            ),
            None => tf("This is version {current}.", &[("current", &current)]),
        };
        ui.label(about);
        if let Some(newer) = self.updates.newer_version {
            // Opens in the web browser. Hovering shows where it goes.
            let link = tf("Download version {newer} from GitHub", &[("newer", &newer)]);
            ui.vertical_centered(|ui| ui.hyperlink_to(link, update::RELEASES_URL));
        }
        let options = [
            t("Yes, ask GitHub for the latest version number when the app starts").to_owned(),
            t("No, only check when I press the button").to_owned(),
        ];
        let mut index = usize::from(!self.settings.check_updates);
        let check = dropdown_with_button(
            ui,
            "check_updates",
            t("Check for updates when the app starts"),
            &options,
            &mut index,
            "check_now",
            t("Check for updates now"),
        );
        if check.changed {
            self.settings.check_updates = index == 0;
            self.save_settings();
        }
        if check.pressed {
            self.check_for_updates_now();
        }
    }
}
