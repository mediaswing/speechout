//! Drives the whole window the way a keyboard and screen reader user would:
//! pressing keys, then looking at the accessibility tree AccessKit gives to
//! screen readers. Nothing here uses the pointer.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use egui::accesskit::{Live, Role, Toggled};
use egui::{Event, Key, Modifiers};
use egui_kittest::Harness;
use egui_kittest::kittest::NodeT;

use super::*;
use crate::document::Document;
use crate::store::{AiKind, Appearance};

/// Stands in for the native dialogs: answers from a list, and remembers asks.
#[derive(Clone, Default)]
struct Script {
    files: Rc<RefCell<VecDeque<PathBuf>>>,
    confirm: Rc<RefCell<bool>>,
    asked: Rc<RefCell<Vec<String>>>,
    sounds: Rc<RefCell<Vec<Sound>>>,
}

impl Dialogs for Script {
    fn pick_file(&self, title: &str, _: &str, _: &[&str]) -> Option<PathBuf> {
        self.asked.borrow_mut().push(title.to_owned());
        self.files.borrow_mut().pop_front()
    }
    fn pick_folder(&self, title: &str) -> Option<PathBuf> {
        self.asked.borrow_mut().push(title.to_owned());
        self.files.borrow_mut().pop_front()
    }
    fn save_file(&self, title: &str, name: &str, _: &str, _: &[&str]) -> Option<PathBuf> {
        self.asked.borrow_mut().push(format!("{title}: {name}"));
        self.files.borrow_mut().pop_front()
    }
    fn confirm(&self, title: &str, _: &str) -> bool {
        self.asked.borrow_mut().push(title.to_owned());
        *self.confirm.borrow()
    }
    fn play(&self, sound: Sound) {
        self.sounds.borrow_mut().push(sound);
    }
}

/// The app is made during the first frame, so that it can use the harness's context.
type Window = Harness<'static, Option<App>>;

fn open(store: Store) -> (Window, Script) {
    let script = Script::default();
    let dialogs = script.clone();
    let mut parts = Some((store, dialogs));
    let mut harness = Harness::builder().with_size(egui::vec2(1000.0, 1900.0)).build_ui_state(
        move |ui, app: &mut Option<App>| {
            let app = app.get_or_insert_with(|| {
                let (store, dialogs) = parts.take().expect("made once");
                App::new(ui.ctx(), store, Box::new(dialogs), String::new())
            });
            app.show(ui);
        },
        None,
    );
    harness.run_steps(3);
    // Whether this computer has system voices is no concern of most tests, so
    // wait for the search to finish and clear any message about it.
    let end = Instant::now() + Duration::from_secs(30);
    while matches!(
        harness.state().as_ref().unwrap().general.voices.get(&crate::speech::Provider::System),
        Some(Loadable::Loading)
    ) {
        assert!(Instant::now() < end, "the search for system voices never finished");
        harness.step();
        std::thread::sleep(Duration::from_millis(10));
    }
    harness.step();
    harness.state_mut().as_mut().unwrap().status = Status { text: "Ready.".to_owned(), error: false };
    harness.run_steps(2);
    (harness, script)
}

fn window() -> (Window, Script) {
    open(Store::in_memory().unwrap())
}

fn app(h: &Window) -> &App {
    h.state().as_ref().unwrap()
}

fn app_mut(h: &mut Window) -> &mut App {
    h.state_mut().as_mut().unwrap()
}

fn press(h: &mut Window, key: Key) {
    h.key_press(key);
    h.run_steps(3);
}

/// Escape, as the real window's input hook handles it.
fn escape(h: &mut Window) {
    let mut input = egui::RawInput {
        events: vec![
            Event::Key {
                key: Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            },
            Event::Key {
                key: Key::Escape,
                physical_key: None,
                pressed: false,
                repeat: false,
                modifiers: Modifiers::NONE,
            },
        ],
        ..Default::default()
    };
    app_mut(h).take_escape(&mut input);
    assert!(input.events.is_empty(), "egui must not see Escape, or it would drop the focus");
    h.run_steps(3);
}

fn press_with(h: &mut Window, modifiers: Modifiers, key: Key) {
    h.key_press_modifiers(modifiers, key);
    h.run_steps(3);
}

fn command(h: &mut Window, key: Key) {
    press_with(h, Modifiers::COMMAND, key);
}

fn type_text(h: &mut Window, text: &str) {
    h.event(Event::Text(text.to_owned()));
    h.run_steps(2);
}

/// What a screen reader would say the focused control is called.
fn focused(h: &Window) -> Option<String> {
    let node = h.root().children_recursive().find(|n| n.accesskit_node().is_focused())?;
    Some(node.accesskit_node().label().unwrap_or_else(|| "(no name)".to_owned()))
}

fn focused_role(h: &Window) -> Option<Role> {
    h.root().children_recursive().find(|n| n.accesskit_node().is_focused()).map(|n| n.accesskit_node().role())
}

/// Presses Tab until the focus comes back round, giving each stop's name.
fn tab_stops(h: &mut Window, modifiers: Modifiers) -> Vec<String> {
    let mut stops = Vec::new();
    for _ in 0..60 {
        press_with(h, modifiers, Key::Tab);
        let Some(name) = focused(h) else { continue };
        if stops.first() == Some(&name) {
            return stops;
        }
        stops.push(name);
    }
    panic!("the focus never came back round: {stops:?}");
}

fn status(h: &Window) -> String {
    h.root()
        .children_recursive()
        .find(|n| n.accesskit_node().live() != Live::Off)
        .and_then(|n| n.accesskit_node().value().or(n.accesskit_node().label()))
        .expect("the status bar is a live region")
}

fn status_live(h: &Window) -> Live {
    h.root().children_recursive().find(|n| n.accesskit_node().live() != Live::Off).unwrap().accesskit_node().live()
}

/// Waits for background work to change the status bar to something with `text` in it.
fn wait_for_status(h: &mut Window, text: &str) {
    let end = Instant::now() + Duration::from_secs(60);
    while Instant::now() < end {
        h.step();
        if status(h).contains(text) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("the status never said {text:?}; it says {:?}", status(h));
}

fn node_by_label<'a>(h: &'a Window, label: &str) -> egui_kittest::Node<'a> {
    h.root()
        .children_recursive()
        .find(|n| n.accesskit_node().label().is_some_and(|l| l.contains(label)))
        .unwrap_or_else(|| panic!("nothing is labelled {label:?}"))
}

fn focus_on(h: &mut Window, label: &str) {
    for _ in 0..60 {
        if focused(h).is_some_and(|f| f.contains(label)) {
            return;
        }
        press(h, Key::Tab);
    }
    panic!("the keyboard can't reach {label:?}");
}

fn saved_settings(h: &Window) -> crate::store::Settings {
    app(h).store.settings().unwrap()
}

#[test]
fn the_keyboard_reaches_every_control_on_general_in_order() {
    let (mut h, _) = window();
    assert_eq!(focused(&h).as_deref(), Some("General"), "the focus starts somewhere");
    let stops = tab_stops(&mut h, Modifiers::NONE);
    let expected = [
        "Settings", "Wordlist", "Audio Player", "Describe Video", "What to read", "File to read", "Choose a file",
        "Speech Service", "Voice", "Read Aloud", "Pause", "Stop", "Save as MP3", "General",
    ];
    assert_eq!(stops.len(), expected.len(), "{stops:?}");
    for (stop, wanted) in stops.iter().zip(expected) {
        assert!(stop.contains(wanted), "{stop:?} should be {wanted:?}: {stops:?}");
    }
    h.check_accessibility();
}

#[test]
fn shift_tab_goes_backwards() {
    let (mut h, _) = window();
    press_with(&mut h, Modifiers::SHIFT, Key::Tab);
    assert_eq!(focused(&h).as_deref(), Some("Save as MP3"));
    press_with(&mut h, Modifiers::SHIFT, Key::Tab);
    assert_eq!(focused(&h).as_deref(), Some("Stop"));
}

fn choose_free_text(h: &mut Window) {
    focus_on(h, "What to read");
    press(h, Key::ArrowDown);
    assert_eq!(app(h).general.source, general::Source::FreeText);
    assert!(node_by_label(h, "What to read").accesskit_node().value().unwrap().contains("Free Text"));
}

#[test]
fn free_text_replaces_the_file_box_and_fills_the_pane() {
    let (mut h, _) = window();
    assert!(node_by_label(&h, "What to read").accesskit_node().value().unwrap().contains("Read a File"));
    choose_free_text(&mut h);
    let labels: Vec<String> = h.root().children_recursive().filter_map(|n| n.accesskit_node().label()).collect();
    assert!(!labels.iter().any(|l| l.contains("File to read") || l == "Choose a file"), "{labels:?}");
    let free = node_by_label(&h, "Free Text: type or paste").rect();
    let dropdown = node_by_label(&h, "What to read").rect();
    assert!(
        (free.left() - dropdown.left()).abs() < 2.0 && (free.right() - dropdown.right()).abs() < 2.0,
        "{free:?} {dropdown:?}"
    );
    assert!(free.height() > 150.0, "{free:?}");
    let stops = tab_stops(&mut h, Modifiers::NONE);
    let at = stops.iter().position(|s| s.contains("Free Text")).expect("the box can be reached");
    assert_eq!(stops[at + 1], "Speech Service", "Tab moves on from the box: {stops:?}");
    h.check_accessibility();
}

#[test]
fn free_text_is_what_gets_read_and_saved() {
    let (mut h, script) = window();
    choose_free_text(&mut h);
    command(&mut h, Key::R);
    assert_eq!(status(&h), "Type some text to read first.");
    focus_on(&mut h, "Free Text: type or paste");
    type_text(&mut h, "Hello from the keyboard.");
    assert_eq!(app(&h).general.free_text, "Hello from the keyboard.");
    // No file is given, so saving is cancelled after the dialog asks.
    command(&mut h, Key::S);
    assert_eq!(script.asked.borrow().last().unwrap(), "Save the speech as an MP3 file: speech.mp3");
    let job = app_mut(&mut h).speech_job();
    assert_eq!(job.map(|j| j.text.as_str().to_owned()).ok().as_deref(), Some("Hello from the keyboard."));
}

#[test]
fn choosing_a_file_goes_back_to_reading_a_file_and_keeps_the_typed_text() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("note.txt");
    std::fs::write(&path, "From the file.").unwrap();
    let (mut h, script) = window();
    choose_free_text(&mut h);
    focus_on(&mut h, "Free Text: type or paste");
    type_text(&mut h, "Typed.");
    script.files.borrow_mut().push_back(path);
    command(&mut h, Key::O);
    assert_eq!(app(&h).general.source, general::Source::File);
    wait_for_status(&mut h, "note.txt is ready");
    assert_eq!(app(&h).general.free_text, "Typed.");
}

#[test]
fn the_text_box_does_not_trap_the_keyboard() {
    let (mut h, _) = window();
    command(&mut h, Key::Num4);
    focus_on(&mut h, "Transcript");
    assert!(node_by_label(&h, "Transcript").accesskit_node().is_read_only());
    press(&mut h, Key::Tab);
    assert!(!focused(&h).unwrap().contains("Transcript"), "{:?}", focused(&h));
}

#[test]
fn every_tab_passes_the_accessible_name_check() {
    let (mut h, _) = window();
    for key in [Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5] {
        command(&mut h, key);
        h.check_accessibility();
        for stop in tab_stops(&mut h, Modifiers::NONE) {
            assert_ne!(stop, "(no name)");
            assert!(!stop.trim().is_empty());
        }
    }
}

/// The buttons that control reading, left to right, as a screen reader finds them.
fn reading_buttons(h: &Window) -> Vec<(String, egui::Rect)> {
    let names = ["Read Aloud", "Pause", "Resume", "Stop", "Save as MP3"];
    h.root()
        .children_recursive()
        .filter(|n| n.accesskit_node().role() == Role::Button)
        .filter_map(|n| n.accesskit_node().label().filter(|l| names.contains(&l.as_str())).map(|l| (l, n.rect())))
        .collect()
}

#[test]
fn the_reading_buttons_share_a_line_that_fills_the_pane() {
    let (h, _) = window();
    let buttons = reading_buttons(&h);
    let order: Vec<&str> = buttons.iter().map(|b| b.0.as_str()).collect();
    assert_eq!(order, ["Read Aloud", "Pause", "Stop", "Save as MP3"]);
    let choose = node_by_label(&h, "Progress").rect();
    let (first, last) = (buttons[0].1, buttons[3].1);
    assert!(
        (first.left() - choose.left()).abs() < 2.0 && (last.right() - choose.right()).abs() < 2.0,
        "{first:?} {last:?} {choose:?}"
    );
    for (name, rect) in &buttons {
        assert_eq!(rect.top(), first.top(), "{name} is on the same line");
        assert!((rect.width() - first.width()).abs() < 1.0, "{name} has an equal share");
    }
    for pair in buttons.windows(2) {
        assert!(pair[1].1.left() >= pair[0].1.right(), "{pair:?} overlap");
    }
}

#[test]
fn the_reading_buttons_stay_in_the_pane_when_the_window_is_narrow() {
    let (mut h, _) = window();
    // The smallest the window can be, then larger text as with Ctrl+Plus.
    for (width, zoom) in [(560.0, 1.0), (560.0, 2.0)] {
        h.set_size(egui::vec2(width, 1900.0));
        h.ctx.set_zoom_factor(zoom);
        h.run_steps(3);
        let buttons = reading_buttons(&h);
        let choose = node_by_label(&h, "Progress").rect();
        assert!(choose.width() > 100.0, "the pane keeps usable room: {choose:?}");
        for (name, rect) in &buttons {
            assert!(
                rect.left() >= choose.left() - 2.0 && rect.right() <= choose.right() + 2.0,
                "{name}: {rect:?} {choose:?}"
            );
            assert!(rect.width() > 30.0, "{name}: {rect:?}");
        }
        for (i, (name, rect)) in buttons.iter().enumerate() {
            for (other, other_rect) in &buttons[i + 1..] {
                assert!(!rect.shrink(1.0).intersects(*other_rect), "{name} and {other} overlap");
            }
        }
    }
}

#[test]
fn the_reading_buttons_work_and_keep_the_focus_when_pause_changes_to_resume() {
    let (mut h, _) = window();
    focus_on(&mut h, "Pause");
    let control = std::sync::Arc::new(crate::worker::Control::default());
    app_mut(&mut h).general.job = Some((general::JobKind::Speaking, control));
    press(&mut h, Key::Space);
    assert_eq!(status(&h), "Paused.");
    assert_eq!(focused(&h).as_deref(), Some("Resume"), "the same button, with its new name");
    press(&mut h, Key::Enter);
    assert_eq!(status(&h), "Resumed.");
    assert_eq!(focused(&h).as_deref(), Some("Pause"));
    press(&mut h, Key::Tab);
    assert_eq!(focused(&h).as_deref(), Some("Stop"));
    press(&mut h, Key::Space);
    assert_eq!(status(&h), "Stopping.");
}

/// One control on each line, taking up the whole width of the pane. The buttons
/// that control reading share a line, as checked above, a path box shares one
/// with its Choose button, and a dropdown with the button that acts on it.
#[test]
fn every_control_fills_its_own_line() {
    let (mut h, _) = window();
    app_mut(&mut h).settings_tab.saved_keys.insert(crate::speech::Provider::OpenAi, true);
    for key in [Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5] {
        command(&mut h, key);
        let mut rows: Vec<(Role, egui::Rect)> = h
            .root()
            .children_recursive()
            .filter(|n| {
                let row = [
                    "Read Aloud",
                    "Pause",
                    "Stop",
                    "Save as MP3",
                    "Play",
                    "Transcribe",
                    "Describe",
                    "Save Audio Description",
                    "Save Video with Description",
                ];
                !n.accesskit_node().label().is_some_and(|l| row.contains(&l.as_str()))
            })
            .filter(|n| {
                matches!(
                    n.accesskit_node().role(),
                    Role::Button
                        | Role::ComboBox
                        | Role::TextInput
                        | Role::PasswordInput
                        | Role::MultilineTextInput
                        | Role::CheckBox
                        | Role::ProgressIndicator
                )
            })
            .map(|n| (n.accesskit_node().role(), n.rect()))
            .collect();
        assert!(rows.len() >= 3, "{key:?}");
        rows.sort_by(|a, b| a.1.top().total_cmp(&b.1.top()));
        // The pane's edges, from the widest control.
        let left = rows.iter().map(|r| r.1.left()).fold(f32::INFINITY, f32::min);
        let right = rows.iter().map(|r| r.1.right()).fold(f32::NEG_INFINITY, f32::max);
        assert!(right - left > 700.0, "{key:?}: {left} to {right}");
        // The pane starts after the tabs and the window is 1000 wide.
        assert!(left < 220.0 && right > 960.0, "{key:?}: {left} to {right}");
        // Controls on the same line: alone, or a path box or dropdown with its button.
        let mut lines: Vec<Vec<(Role, egui::Rect)>> = Vec::new();
        for row in rows {
            match lines.last_mut() {
                Some(line) if (line[0].1.top() - row.1.top()).abs() < 2.0 => line.push(row),
                _ => lines.push(vec![row]),
            }
        }
        for line in &lines {
            let (first, last) = (line[0].1, line[line.len() - 1].1);
            assert!((first.left() - left).abs() < 2.0 && (last.right() - right).abs() < 2.0, "{key:?} {line:?}");
            match line.as_slice() {
                [_] => {}
                [(Role::TextInput | Role::ComboBox, field), (Role::Button, button)] => {
                    assert!(button.left() >= field.right(), "{key:?}: {line:?} overlap");
                    assert!((button.height() - field.height()).abs() < 1.0, "{key:?}: {line:?} the same height");
                }
                _ => panic!("{key:?}: {line:?} share a line"),
            }
        }
        for pair in lines.windows(2) {
            assert!(pair[1][0].1.top() >= pair[0][0].1.bottom() - 1.0, "{key:?}: {pair:?} overlap");
        }
    }
}

#[test]
fn tabs_are_tabs_with_plain_names_and_a_selected_state() {
    let (mut h, _) = window();
    let selected = |h: &Window| -> Vec<String> {
        h.root()
            .children_recursive()
            .filter(|n| n.accesskit_node().role() == Role::Tab && n.accesskit_node().is_selected() == Some(true))
            .map(|n| n.accesskit_node().label().unwrap())
            .collect()
    };
    let names: Vec<String> = h
        .root()
        .children_recursive()
        .filter(|n| n.accesskit_node().role() == Role::Tab)
        .map(|n| n.accesskit_node().label().unwrap())
        .collect();
    assert_eq!(names, ["General", "Settings", "Wordlist", "Audio Player", "Describe Video"]);
    assert_eq!(selected(&h), ["General"]);
    for (key, name) in [
        (Key::Num2, "Settings"),
        (Key::Num3, "Wordlist"),
        (Key::Num4, "Audio Player"),
        (Key::Num5, "Describe Video"),
        (Key::Num1, "General"),
    ] {
        command(&mut h, key);
        assert_eq!(selected(&h), [name]);
        assert_eq!(focused(&h).as_deref(), Some(name), "the focus goes with the tab");
    }
}

#[test]
fn every_tab_icon_can_be_drawn() {
    let (h, _) = window();
    let font = egui::FontId::proportional(15.0);
    for tab in Tab::ALL {
        assert!(h.ctx.fonts_mut(|f| f.has_glyphs(&font, &tab.label())), "{}", tab.label());
    }
}

#[test]
fn tabs_belong_to_a_tab_list() {
    let (h, _) = window();
    let lists: Vec<_> = h.root().children_recursive().filter(|n| n.accesskit_node().role() == Role::TabList).collect();
    assert_eq!(lists.len(), 1, "one tab list");
    let tabs = lists[0].children_recursive().filter(|n| n.accesskit_node().role() == Role::Tab).count();
    assert_eq!(tabs, 5);
}

#[test]
fn enter_and_space_activate_a_tab() {
    let (mut h, _) = window();
    press(&mut h, Key::Tab);
    assert_eq!(focused(&h).as_deref(), Some("Settings"));
    press(&mut h, Key::Space);
    assert_eq!(app(&h).tab, Tab::Settings);
    press_with(&mut h, Modifiers::SHIFT, Key::Tab);
    press(&mut h, Key::Enter);
    assert_eq!(app(&h).tab, Tab::General);
}

#[test]
fn headings_are_headings() {
    let (mut h, _) = window();
    let headings = |h: &Window| -> Vec<String> {
        h.root()
            .children_recursive()
            .filter(|n| n.accesskit_node().role() == Role::Heading)
            .map(|n| n.accesskit_node().label().unwrap())
            .collect()
    };
    assert_eq!(headings(&h), ["General"]);
    command(&mut h, Key::Num2);
    assert_eq!(
        headings(&h),
        [
            "Settings",
            "Speech Services",
            "Appearance and Sounds",
            "Language",
            "Saving MP3 Files",
            "Describing Images",
            "Transcribing Audio",
            "Updates"
        ]
    );

    command(&mut h, Key::Num3);
    assert_eq!(headings(&h), ["Wordlist", "Installed Wordlists"]);
    command(&mut h, Key::Num5);
    assert_eq!(headings(&h), ["Describe Video"]);
    command(&mut h, Key::Num4);
    assert_eq!(headings(&h), ["Audio Player"]);
    press(&mut h, Key::F1);
    assert_eq!(headings(&h), ["Keyboard Shortcuts"]);
}

#[test]
fn f1_shows_the_shortcuts_and_closing_them_puts_the_focus_back() {
    let (mut h, _) = window();
    focus_on(&mut h, "Stop");

    press(&mut h, Key::F1);
    assert!(focused(&h).unwrap().contains("Keyboard shortcuts"), "{:?}", focused(&h));
    assert_eq!(focused_role(&h), Some(Role::MultilineTextInput));
    let list = node_by_label(&h, "one on each line").accesskit_node().value().unwrap();
    assert!(list.contains("Choose a file"), "{list}");
    assert!(list.contains("F1: Show or hide the keyboard shortcuts"), "{list}");

    press(&mut h, Key::F1);
    assert_eq!(focused(&h).as_deref(), Some("Stop"));

    press(&mut h, Key::F1);
    escape(&mut h);
    assert_eq!(focused(&h).as_deref(), Some("Stop"));

    press(&mut h, Key::F1);
    press(&mut h, Key::Tab);
    assert_eq!(focused(&h).as_deref(), Some("Close keyboard shortcuts"), "Tab moves on from the list");
    press(&mut h, Key::Enter);
    h.run_steps(2);
    assert_eq!(focused(&h).as_deref(), Some("Stop"));
}

#[test]
fn going_to_a_tab_closes_the_shortcuts() {
    let (mut h, _) = window();
    press(&mut h, Key::F1);
    command(&mut h, Key::Num2);
    assert!(!app(&h).shortcuts_open);
    assert_eq!(app(&h).tab, Tab::Settings);
    assert_eq!(focused(&h).as_deref(), Some("Settings"));
}

#[test]
fn the_shortcuts_match_the_readme() {
    let (h, _) = window();
    let readme = include_str!("../../README.md");
    for (_, action) in shortcuts::describe(&h.ctx) {
        assert!(action.starts_with(char::is_uppercase), "{action}");
        assert!(readme.contains(&format!("| {action} |")), "the README's Keyboard section is missing {action:?}");
    }
}

#[test]
fn the_status_bar_is_a_live_region_and_errors_interrupt() {
    let (mut h, _) = window();
    assert_eq!(status(&h), "Ready.");
    assert_eq!(status_live(&h), Live::Polite);
    command(&mut h, Key::R);
    assert_eq!(status(&h), "Choose a file first.");
    assert_eq!(status_live(&h), Live::Assertive);
}

#[test]
fn a_repeated_message_is_still_announced() {
    let (mut h, _) = window();
    command(&mut h, Key::R);
    let first = status(&h);
    command(&mut h, Key::R);
    assert_ne!(status(&h), first, "screen readers ignore text that doesn't change");
    assert_eq!(status(&h).trim_end_matches('\u{a0}'), first);
    press(&mut h, Key::F2);
    assert_eq!(status(&h), first, "F2 says it again by changing it back");
}

#[test]
fn buttons_that_cannot_work_yet_say_why() {
    let (mut h, _) = window();
    for (key, wanted) in
        [(Key::R, "Choose a file first"), (Key::S, "Choose a file first"), (Key::P, "Nothing is being read")]
    {
        command(&mut h, key);
        assert!(status(&h).contains(wanted), "{key:?}: {}", status(&h));
    }
    focus_on(&mut h, "Stop");
    press(&mut h, Key::Space);
    assert!(status(&h).contains("Nothing is being read aloud."), "{}", status(&h));
    for name in ["Read Aloud", "Pause", "Stop", "Save as MP3"] {
        assert!(!node_by_label(&h, name).accesskit_node().is_disabled(), "{name}");
    }
}

#[test]
fn opening_a_text_file_by_typing_its_path_and_pressing_enter() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("note.txt");
    std::fs::write(&path, "Hello from a text file.").unwrap();
    let (mut h, _) = window();
    focus_on(&mut h, "File to read");
    type_text(&mut h, &path.display().to_string());
    press(&mut h, Key::Enter);
    assert!(focused(&h).unwrap().contains("File to read"), "the focus stays in the box");
    wait_for_status(&mut h, "note.txt is ready to read aloud: 5 words");
    assert_eq!(status_live(&h), Live::Polite);
    assert_eq!(app(&h).general.opened.as_ref().unwrap().text.trim(), "Hello from a text file.");
}

#[test]
fn unsupported_and_missing_files_are_explained() {
    let (mut h, script) = window();
    script.files.borrow_mut().push_back(PathBuf::from("/tmp/virus.exe"));
    command(&mut h, Key::O);
    assert!(status(&h).contains("can't be read"), "{}", status(&h));
    script.files.borrow_mut().push_back(PathBuf::from("/does/not/exist.pdf"));
    command(&mut h, Key::O);
    wait_for_status(&mut h, "exist.pdf: The file could not be opened");
    assert_eq!(status_live(&h), Live::Assertive);
}

#[test]
fn a_long_document_is_opened_whole() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("long.txt");
    std::fs::write(&path, "word ".repeat(10_000)).unwrap();
    let (mut h, script) = window();
    script.files.borrow_mut().push_back(path);
    command(&mut h, Key::O);
    wait_for_status(&mut h, "10000 words");
    let job = app_mut(&mut h).speech_job().ok().unwrap();
    assert_eq!(job.text.split_whitespace().count(), 10_000);
}

#[test]
fn describing_an_image_with_a_local_ai_system() {
    let (address, _requests) =
        crate::vision::mock_server(r#"{"models":[{"name":"moondream"}],"response":"A red square."}"#);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("photo.JPG");
    std::fs::write(&path, crate::vision::geotagged_jpeg(None, (16, 16))).unwrap();
    let store = Store::in_memory().unwrap();
    let mut settings = store.settings().unwrap();
    settings.ai_address = address;
    let mut store = store;
    store.save_settings(&settings).unwrap();
    let (mut h, script) = open(store);
    script.files.borrow_mut().push_back(path);
    command(&mut h, Key::O);
    wait_for_status(&mut h, "photo.JPG is ready to read aloud");
    assert_eq!(app(&h).general.opened.as_ref().unwrap().text.as_str(), "A red square.");
    assert!(script.asked.borrow()[0].contains("image to describe"));
}

#[test]
fn starting_ollama_is_announced_and_old_news_is_ignored() {
    let (mut h, _) = window();
    let a = app_mut(&mut h);
    a.general.loading = Some("photo.jpg".to_owned());
    a.general.load_id = 3;
    let (tx, rx) = channel();
    a.rx = rx;
    tx.send(Msg::LoadStatus(2, "From an earlier file.".to_owned())).unwrap();
    a.handle_messages();
    assert_eq!(a.status.text, "Ready.");
    tx.send(Msg::LoadStatus(3, "Starting Ollama. This can take a moment.".to_owned())).unwrap();
    a.handle_messages();
    assert_eq!(a.status.text, "Starting Ollama. This can take a moment.");
    assert!(!a.status.error);
}

#[test]
fn a_remote_ai_address_is_refused() {
    let (mut h, _) = window();
    command(&mut h, Key::Num2);
    focus_on(&mut h, "Local AI address");
    app_mut(&mut h).settings_tab.ai_address_input.clear();
    type_text(&mut h, "http://192.168.1.10:11434");
    press(&mut h, Key::Enter);
    assert!(status(&h).contains("must be on this computer"), "{}", status(&h));
    assert_eq!(status_live(&h), Live::Assertive);
    assert_eq!(saved_settings(&h).ai_address, AiKind::Ollama.default_address());
}

#[test]
fn saving_a_key_offers_its_service_and_the_key_stays_hidden() {
    const SECRET: &str = "sk-this-should-stay-hidden";
    let (mut h, _) = window();
    assert_eq!(app(&h).available_providers(), [crate::speech::Provider::System]);
    command(&mut h, Key::Num2);
    choose_key_service(&mut h, "OpenAI TTS");
    focus_on(&mut h, "OpenAI TTS API key");
    assert_eq!(focused_role(&h), Some(Role::PasswordInput));
    type_text(&mut h, SECRET);
    assert!(
        !h.root().children_recursive().any(|n| {
            let n = n.accesskit_node();
            n.value().is_some_and(|v| v.contains(SECRET)) || n.label().is_some_and(|l| l.contains(SECRET))
        }),
        "a screen reader must not be given the key"
    );
    command(&mut h, Key::S);
    assert!(status(&h).contains("Saved the API key for OpenAI TTS"), "{}", status(&h));
    assert!(!status(&h).contains(SECRET));
    assert_eq!(app(&h).store.api_key(crate::speech::Provider::OpenAi).unwrap().as_deref(), Some(SECRET));
    assert!(app(&h).available_providers().contains(&crate::speech::Provider::OpenAi));
    assert!(
        node_by_label(&h, "OpenAI TTS API key (one is saved")
            .accesskit_node()
            .value()
            .is_none_or(|v| !v.contains(SECRET))
    );

    // Choosing it on the General tab shows its voices and says the text will leave.
    command(&mut h, Key::Num1);
    focus_on(&mut h, "Speech Service");
    press(&mut h, Key::ArrowDown);
    assert_eq!(saved_settings(&h).provider, crate::speech::Provider::OpenAi);
    h.run_steps(2);
    wait_for_label(&mut h, "text is sent to it over the internet");
    wait_voice_is(&mut h, "Alloy");

    // Removing it goes back to system voices and leaves the focus somewhere.
    command(&mut h, Key::Num2);
    focus_on(&mut h, "Remove the OpenAI TTS API key");
    press(&mut h, Key::Space);
    h.run_steps(3);
    assert_eq!(focused(&h).as_deref(), Some("Save API key"));
    assert_eq!(app(&h).store.api_key(crate::speech::Provider::OpenAi).unwrap(), None);
    assert_eq!(saved_settings(&h).provider, crate::speech::Provider::System);
}

fn focused_value(h: &Window) -> Option<String> {
    h.root().children_recursive().find(|n| n.accesskit_node().is_focused())?.accesskit_node().value()
}

/// Picks a service in the dropdown above the API key box, from the Settings tab.
fn choose_key_service(h: &mut Window, service: &str) {
    focus_on(h, "Speech Service");
    press(h, Key::Home);
    for _ in crate::speech::Provider::CLOUD {
        if focused_value(h).is_some_and(|v| v.starts_with(service)) {
            return;
        }
        press(h, Key::ArrowDown);
    }
    panic!("the dropdown doesn't offer {service}");
}

#[test]
fn each_service_has_a_centred_sign_up_link_under_its_key_box() {
    let (mut h, _) = window();
    command(&mut h, Key::Num2);
    for provider in crate::speech::Provider::CLOUD {
        let service = provider.label();
        choose_key_service(&mut h, service);
        let name = format!("Sign up for {service}");
        let links: Vec<_> = h
            .root()
            .children_recursive()
            .filter(|n| n.accesskit_node().role() == Role::Link)
            .map(|n| (n.accesskit_node().label().unwrap_or_default(), n.rect()))
            .collect();
        assert_eq!(links.len(), 1, "one link, for the chosen service: {links:?}");
        let (label, link) = &links[0];
        assert_eq!(label, &name);
        let key_box = node_by_label(&h, &format!("{service} API key")).rect();
        assert!(link.top() >= key_box.bottom(), "{link:?} is under {key_box:?}");
        assert!((link.center().x - key_box.center().x).abs() < 2.0, "{link:?} is centred under {key_box:?}");
        focus_on(&mut h, &name);
        // Each key event gets a frame of its own, so look at the press's frame.
        let key = |pressed| Event::Key {
            key: Key::Enter,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        h.event(key(true));
        h.step();
        let opened = h.output().platform_output.commands.iter().find_map(|c| match c {
            egui::OutputCommand::OpenUrl(open) => Some(open.url.clone()),
            _ => None,
        });
        h.event(key(false));
        h.run_steps(2);
        assert_eq!(opened.as_deref(), provider.signup_url(), "Enter opens the {service} page");
    }
}

#[test]
fn there_is_one_api_key_box_and_a_dropdown_chooses_its_service() {
    let (mut h, _) = window();
    command(&mut h, Key::Num2);
    let boxes =
        |h: &Window| h.root().children_recursive().filter(|n| n.accesskit_node().role() == Role::PasswordInput).count();
    assert_eq!(boxes(&h), 1);
    for service in ["ElevenLabs", "OpenAI TTS", "Deepgram Aura", "Speechify"] {
        choose_key_service(&mut h, service);
        assert_eq!(boxes(&h), 1);
        focus_on(&mut h, &format!("{service} API key"));
    }
}

#[test]
fn a_key_typed_for_one_service_is_never_saved_for_another() {
    use crate::speech::Provider::{ElevenLabs, OpenAi};
    let (mut h, _) = window();
    command(&mut h, Key::Num2);
    focus_on(&mut h, "ElevenLabs API key");
    type_text(&mut h, "meant-for-elevenlabs");
    choose_key_service(&mut h, "OpenAI TTS");
    assert!(status(&h).contains("cleared the API key you had typed"), "{}", status(&h));
    assert!(app(&h).settings_tab.key_input.is_empty());
    command(&mut h, Key::S);
    assert!(status(&h).contains("Type the OpenAI TTS API key first"), "{}", status(&h));
    assert_eq!(app(&h).store.api_key(OpenAi).unwrap(), None);
    assert_eq!(app(&h).store.api_key(ElevenLabs).unwrap(), None);
}

#[test]
fn the_dropdown_says_which_services_have_a_key() {
    let (mut h, _) = window();
    command(&mut h, Key::Num2);
    focus_on(&mut h, "ElevenLabs API key");
    type_text(&mut h, "a-key");
    command(&mut h, Key::S);
    h.run_steps(2);
    focus_on(&mut h, "Speech Service");
    assert_eq!(focused_value(&h).as_deref(), Some("ElevenLabs (key saved)"));
    choose_key_service(&mut h, "OpenAI TTS");
    assert_eq!(focused_value(&h).as_deref(), Some("OpenAI TTS"));
    assert_eq!(app(&h).store.api_key(crate::speech::Provider::ElevenLabs).unwrap().as_deref(), Some("a-key"));
}

fn wait_for_label(h: &mut Window, text: &str) {
    assert!(
        h.root().children_recursive().any(|n| {
            let n = n.accesskit_node();
            n.value().is_some_and(|v| v.contains(text)) || n.label().is_some_and(|l| l.contains(text))
        }),
        "nothing says {text:?}"
    );
}

fn wait_voice_is(h: &mut Window, name: &str) {
    let end = Instant::now() + Duration::from_secs(10);
    while Instant::now() < end {
        h.step();
        if node_by_label(h, "Voice").accesskit_node().value().is_some_and(|v| v == name) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("the voice never became {name}");
}

#[test]
fn a_new_key_for_the_current_service_finds_its_voices_again() {
    let (mut h, _) = window();
    let openai = crate::speech::Provider::OpenAi;
    app(&h).store.set_api_key(openai, "old").unwrap();
    {
        let a = app_mut(&mut h);
        a.settings_tab.saved_keys.insert(openai, true);
        a.settings.provider = openai;
        a.ensure_voices(openai);
    }
    wait_voice_is(&mut h, "Alloy");
    command(&mut h, Key::Num2);
    choose_key_service(&mut h, "OpenAI TTS");
    focus_on(&mut h, "OpenAI TTS API key");
    type_text(&mut h, "new");
    command(&mut h, Key::S);
    assert!(status(&h).contains("without encryption"), "{}", status(&h));
    command(&mut h, Key::Num1);
    wait_voice_is(&mut h, "Alloy");
}

#[test]
fn choosing_a_cloud_service_says_the_text_will_leave() {
    let (mut h, _) = window();
    app_mut(&mut h).settings_tab.saved_keys.insert(crate::speech::Provider::Deepgram, true);
    focus_on(&mut h, "Speech Service");
    press(&mut h, Key::ArrowDown);
    assert!(status(&h).contains("Deepgram Aura is a cloud service"), "{}", status(&h));
    press(&mut h, Key::ArrowUp);
    assert_eq!(status(&h), "System voices stay on this computer.");
}

#[test]
fn a_failed_job_leaves_a_file_being_opened_alone() {
    let (mut h, _) = window();
    let a = app_mut(&mut h);
    a.general.loading = Some("big.pdf".to_owned());
    a.general.load_id = 7;
    a.general.job = Some((general::JobKind::Speaking, std::sync::Arc::new(crate::worker::Control::default())));
    a.handle_failure_for_test("The service failed.");
    a.file_loaded(7, Ok(Document::plain("Words here.".to_owned())));
    assert!(a.general.job.is_none());
    assert_eq!(a.status.text, "big.pdf is ready to read aloud: 2 words.");
}

#[test]
fn saving_while_a_file_is_being_opened_waits_for_it_without_an_error() {
    let (mut h, script) = window();
    let a = app_mut(&mut h);
    a.general.loading = Some("photo.HEIC".to_owned());
    a.general.load_id = 4;
    a.save_as_mp3();
    assert!(!a.status.error, "{}", a.status.text);
    assert_eq!(a.status.text, "photo.HEIC will be saved as an MP3 file when it is ready. Press Escape to stop.");
    assert!(script.asked.borrow().is_empty(), "no save dialog yet");
    a.file_loaded(4, Ok(Document::plain("A red square.".to_owned())));
    assert_eq!(script.asked.borrow().as_slice(), ["Save the speech as an MP3 file: photo.mp3"]);
}

#[test]
fn reading_while_a_file_opens_and_something_else_is_read_says_so_at_once() {
    let (mut h, _) = window();
    let a = app_mut(&mut h);
    a.general.job = Some((general::JobKind::Speaking, std::sync::Arc::new(crate::worker::Control::default())));
    a.general.loading = Some("b.txt".to_owned());
    a.general.load_id = 6;
    a.read_aloud();
    assert!(a.status.error);
    assert_eq!(a.status.text, "Something is already being read or saved. Stop it first.");
    assert!(a.general.after_loading.is_none(), "nothing is promised for later");
}

#[test]
fn reading_while_a_file_is_being_opened_can_be_stopped() {
    let (mut h, script) = window();
    let a = app_mut(&mut h);
    a.general.loading = Some("photo.HEIC".to_owned());
    a.general.load_id = 5;
    a.read_aloud();
    assert!(!a.status.error);
    a.stop();
    assert!(a.general.after_loading.is_none());
    a.file_loaded(5, Ok(Document::plain("A red square.".to_owned())));
    assert!(a.general.job.is_none());
    assert!(script.asked.borrow().is_empty());
}

#[test]
fn a_file_that_fails_to_open_drops_the_waiting_action() {
    let (mut h, _) = window();
    let a = app_mut(&mut h);
    a.general.loading = Some("photo.HEIC".to_owned());
    a.general.load_id = 6;
    a.read_aloud();
    a.file_loaded(6, Err("could not be described".to_owned()));
    assert!(a.general.after_loading.is_none());
    assert!(a.general.job.is_none());
    assert!(a.status.error);
}

#[test]
fn stop_goes_to_the_job_before_a_file_being_opened() {
    let (mut h, _) = window();
    let a = app_mut(&mut h);
    a.general.loading = Some("big.pdf".to_owned());
    a.general.job = Some((general::JobKind::Speaking, std::sync::Arc::new(crate::worker::Control::default())));
    a.stop();
    assert_eq!(a.status.text, "Stopping.");
    assert!(a.general.loading.is_some());
}

#[test]
fn choosing_a_file_keeps_the_focus_on_the_general_tab() {
    let (mut h, _) = window();
    focus_on(&mut h, "Save as MP3");
    command(&mut h, Key::O);
    assert_eq!(focused(&h).as_deref(), Some("Save as MP3"));
}

#[test]
fn a_dropdown_list_can_be_used_from_the_keyboard_alone() {
    let (mut h, _) = window();
    command(&mut h, Key::Num2);
    focus_on(&mut h, "Colours and text");
    press(&mut h, Key::Space);
    assert!(egui::Popup::is_any_open(&h.ctx));
    press(&mut h, Key::Tab);
    press(&mut h, Key::Tab);
    assert!(focused(&h).unwrap().starts_with("High Contrast"), "{:?}", focused(&h));
    press(&mut h, Key::Enter);
    h.run_steps(3);
    assert!(!egui::Popup::is_any_open(&h.ctx), "choosing closes the list");
    assert_eq!(saved_settings(&h).appearance, Appearance::HighContrast);
    assert!(focused(&h).unwrap().contains("Colours and text"), "the focus returns: {:?}", focused(&h));
}

#[test]
fn a_key_with_spaces_is_refused() {
    let (mut h, _) = window();
    command(&mut h, Key::Num2);
    choose_key_service(&mut h, "Deepgram Aura");
    focus_on(&mut h, "Deepgram Aura API key");
    type_text(&mut h, "two words");
    command(&mut h, Key::S);
    assert!(status(&h).contains("spaces"), "{}", status(&h));
    assert_eq!(app(&h).store.api_key(crate::speech::Provider::Deepgram).unwrap(), None);
}

#[test]
fn dropdowns_work_with_arrows_letters_and_home_and_end() {
    let (mut h, _) = window();
    command(&mut h, Key::Num2);
    focus_on(&mut h, "Say where a geotagged photo");
    assert_eq!(focused_role(&h), Some(Role::ComboBox));
    assert!(!saved_settings(&h).resolve_gps, "off unless asked for");
    press(&mut h, Key::ArrowDown);
    assert!(saved_settings(&h).resolve_gps);
    let value = node_by_label(&h, "Say where a geotagged photo").accesskit_node().value().unwrap();
    assert!(value.contains("OpenStreetMap"), "a screen reader hears the choice: {value}");
    assert!(focused(&h).unwrap().contains("Say where"), "arrows don't move the focus away");
    press(&mut h, Key::Home);
    assert!(!saved_settings(&h).resolve_gps);
    press(&mut h, Key::End);
    assert!(saved_settings(&h).resolve_gps);
    type_text(&mut h, "n");
    assert!(!saved_settings(&h).resolve_gps, "typing a letter jumps to the choice");
}

#[test]
fn dropdown_lists_open_and_close_from_the_keyboard() {
    let (mut h, _) = window();
    command(&mut h, Key::Num2);
    focus_on(&mut h, "Colours and text");
    press_with(&mut h, Modifiers::ALT, Key::ArrowDown);
    assert!(egui::Popup::is_any_open(&h.ctx), "Alt+Down opens the list");
    escape(&mut h);
    assert!(!egui::Popup::is_any_open(&h.ctx), "Escape closes it");
    assert!(focused(&h).unwrap().contains("Colours and text"), "and the focus stays: {:?}", focused(&h));
    assert_eq!(saved_settings(&h).appearance, Appearance::Standard);
    press(&mut h, Key::Space);
    assert!(egui::Popup::is_any_open(&h.ctx), "Space opens the list");
    press(&mut h, Key::Tab);
    assert!(focused(&h).is_some(), "the keyboard can go into the list");
}

#[test]
fn escape_never_loses_the_focus_and_stops_what_is_running() {
    let (mut h, _) = window();
    focus_on(&mut h, "Read Aloud");
    escape(&mut h);
    assert_eq!(focused(&h).as_deref(), Some("Read Aloud"));
    let control = std::sync::Arc::new(crate::worker::Control::default());
    app_mut(&mut h).general.job = Some((general::JobKind::Speaking, control));
    escape(&mut h);
    assert_eq!(status(&h), "Stopping.");
    assert_eq!(focused(&h).as_deref(), Some("Read Aloud"));
}

#[test]
fn the_focus_stays_put_when_controls_above_it_change() {
    let (mut h, _) = window();
    app_mut(&mut h).settings_tab.saved_keys.insert(crate::speech::Provider::OpenAi, true);
    focus_on(&mut h, "Read Aloud");
    // Choosing a cloud service adds a line above this button.
    app_mut(&mut h).settings.provider = crate::speech::Provider::OpenAi;
    h.run_steps(3);
    assert_eq!(focused(&h).as_deref(), Some("Read Aloud"));
}

#[test]
fn high_contrast_is_saved_and_applied() {
    let (mut h, _) = window();
    command(&mut h, Key::Num2);
    focus_on(&mut h, "Colours and text");
    press(&mut h, Key::ArrowDown);
    assert_eq!(saved_settings(&h).appearance, Appearance::HighContrast);
    h.run_steps(2);
    assert!(h.ctx.global_style().visuals.dark_mode);
    assert!(status(&h).contains("High Contrast"));
}

#[test]
fn the_log_folder_can_be_changed_from_the_keyboard_and_a_dialog() {
    let dir = tempfile::tempdir().unwrap();
    let chosen = dir.path().join("chosen");
    let (mut h, script) = window();
    command(&mut h, Key::Num2);
    focus_on(&mut h, "Choose the folder for debug logs");
    script.files.borrow_mut().push_back(chosen.clone());
    press(&mut h, Key::Space);
    assert_eq!(saved_settings(&h).log_dir, Some(chosen.clone()));
    assert!(chosen.join(crate::logging::LOG_FILE).exists());
    assert!(status(&h).contains("The debug log is now"), "{}", status(&h));

    // A folder that can't work keeps the old one and says why.
    focus_on(&mut h, "Folder for debug logs");
    app_mut(&mut h).settings_tab.log_dir_input.clear();
    type_text(&mut h, "relative/path");
    press(&mut h, Key::Enter);
    assert!(status(&h).contains("was not moved"), "{}", status(&h));
    assert!(!Path::new("relative/path").exists(), "a refused folder isn't made");
    assert_eq!(saved_settings(&h).log_dir, Some(chosen));
}

#[test]
fn the_log_box_comes_below_the_location_dropdown() {
    let (mut h, _) = window();
    command(&mut h, Key::Num2);
    let stops = tab_stops(&mut h, Modifiers::NONE);
    let at = |name: &str| stops.iter().position(|s| s.contains(name)).unwrap_or_else(|| panic!("{name}: {stops:?}"));
    assert_eq!(at("Say where a geotagged photo") + 1, at("Folder for debug logs"), "{stops:?}");
    at("Speech Service");
    at("ElevenLabs API key");
    at("Local AI system");
    at("Image description model");
}

#[test]
fn wordlists_can_be_turned_on_and_off_with_the_keyboard() {
    let (mut h, _) = window();
    command(&mut h, Key::Num3);
    focus_on(&mut h, "Classroom safe");
    assert_eq!(focused_role(&h), Some(Role::CheckBox));
    let toggled = |h: &Window| node_by_label(h, "Classroom safe:").accesskit_node().toggled();
    assert_eq!(toggled(&h), Some(Toggled::False), "the classroom list starts off");
    press(&mut h, Key::Space);
    assert_eq!(toggled(&h), Some(Toggled::True));
    assert!(status(&h).contains("Turned the wordlist Classroom safe on"), "{}", status(&h));
    let stored = app(&h).store.wordlists().unwrap();
    assert!(stored.iter().find(|w| w.list.name == "Classroom safe").unwrap().enabled);
    assert!(focused(&h).unwrap().contains("Classroom safe"), "the focus stays");
    press(&mut h, Key::Enter);
    assert_eq!(toggled(&h), Some(Toggled::False));
}

#[test]
fn a_damaged_wordlist_that_is_on_stops_reading_and_can_be_removed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.sqlite3");
    let store = Store::open(&path).unwrap();
    store.import_wordlist(r#"<wordlist name="Mine"><entry match="a" replace="b"/></wordlist>"#).unwrap();
    let other = rusqlite::Connection::open(&path).unwrap();
    other.execute("UPDATE wordlists SET xml = '<wordlist name=' WHERE name = 'Mine'", []).unwrap();
    let (mut h, script) = open(store);
    app_mut(&mut h).general.source = general::Source::FreeText;
    app_mut(&mut h).general.free_text = "A bad word.".to_owned();
    app_mut(&mut h).read_aloud();
    h.run_steps(2);
    assert!(status(&h).contains("Mine is turned on but is damaged"), "{}", status(&h));
    assert!(app(&h).general.job.is_none());

    command(&mut h, Key::Num3);
    wait_for_label(&mut h, "Mine (damaged");
    *script.confirm.borrow_mut() = true;
    let at = app(&h).wordlists.installed.iter().position(|w| w.list.name == "Mine").unwrap();
    app_mut(&mut h).wordlists.select_for_test(at);
    focus_on(&mut h, "Remove this wordlist");
    press(&mut h, Key::Space);
    assert!(app(&h).wordlists.installed.iter().all(|w| w.usable));
    assert!(app_mut(&mut h).check_wordlists().is_ok());
}

#[test]
fn a_wordlist_checkbox_goes_back_if_the_change_is_not_saved() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.sqlite3");
    let (mut h, _) = open(Store::open(&path).unwrap());
    let other = rusqlite::Connection::open(&path).unwrap();
    other.execute_batch("CREATE TRIGGER no BEFORE UPDATE ON wordlists BEGIN SELECT RAISE(ABORT, 'no'); END").unwrap();
    command(&mut h, Key::Num3);
    focus_on(&mut h, "Classroom safe");
    press(&mut h, Key::Space);
    assert!(status(&h).contains("could not be turned on"), "{}", status(&h));
    assert_eq!(node_by_label(&h, "Classroom safe:").accesskit_node().toggled(), Some(Toggled::False));
    assert!(!app(&h).wordlists.installed.iter().any(|w| w.enabled && w.list.name == "Classroom safe"));
}

#[test]
fn closing_stops_every_job_and_waits_for_those_with_files_to_delete() {
    let (mut h, _) = window();
    app_mut(&mut h).audio.begin_transcription_for_test();
    app_mut(&mut h).audio.begin_playing_for_test();
    let saving = std::sync::Arc::new(crate::worker::Control::default());
    app_mut(&mut h).general.job = Some((general::JobKind::Saving, saving.clone()));
    let tidied = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let done = tidied.clone();
    let job = std::thread::spawn(move || {
        while !saving.stopped() {
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(200));
        done.store(true, std::sync::atomic::Ordering::SeqCst);
        drop(saving);
    });
    app_mut(&mut h).stop_for_exit();
    assert!(tidied.load(std::sync::atomic::Ordering::SeqCst), "it waited");
    job.join().unwrap();
    assert!(!app(&h).audio.busy() && app(&h).general.job.is_none());
}

#[test]
fn importing_a_wordlist_and_bad_ones_are_explained() {
    let dir = tempfile::tempdir().unwrap();
    let good = dir.path().join("mine.xml");
    std::fs::write(&good, r#"<wordlist name="Mine" description="Mine"><entry match="a" replace="b"/></wordlist>"#)
        .unwrap();
    let bad = dir.path().join("bad.xml");
    std::fs::write(&bad, "<!DOCTYPE x [<!ENTITY a 'b'>]><wordlist name='&a;'/>").unwrap();
    let (mut h, script) = window();
    command(&mut h, Key::Num3);
    focus_on(&mut h, "Import a wordlist");
    script.files.borrow_mut().push_back(good.clone());
    press(&mut h, Key::Space);
    assert!(status(&h).contains("Imported the wordlist Mine"), "{}", status(&h));
    wait_for_label(&mut h, "Mine: Mine (1 entries)");
    script.files.borrow_mut().push_back(good);
    press(&mut h, Key::Space);
    assert!(status(&h).contains("already installed"), "{}", status(&h));
    script.files.borrow_mut().push_back(bad);
    press(&mut h, Key::Space);
    assert!(status(&h).contains("bad.xml could not be imported"), "{}", status(&h));
    assert_eq!(status_live(&h), Live::Assertive);
}

#[test]
fn a_dropdown_shares_its_line_with_its_button_unless_the_text_is_large() {
    let (mut h, _) = window();
    command(&mut h, Key::Num3);
    let rects =
        |h: &Window| (node_by_label(h, "Wordlist to remove").rect(), node_by_label(h, "Remove this wordlist").rect());
    let (dropdown, button) = rects(&h);
    assert!((dropdown.top() - button.top()).abs() < 1.0, "{dropdown:?} {button:?}");
    assert!(dropdown.width() > button.width(), "the dropdown gets the room the button doesn't need");
    focus_on(&mut h, "Wordlist to remove");
    press(&mut h, Key::Tab);
    assert_eq!(focused(&h).as_deref(), Some("Remove this wordlist"), "Tab goes from the dropdown to its button");

    h.set_size(egui::vec2(560.0, 1900.0));
    h.ctx.set_zoom_factor(2.0);
    h.run_steps(3);
    let (dropdown, button) = rects(&h);
    assert!(button.top() >= dropdown.bottom() - 1.0, "underneath: {dropdown:?} {button:?}");
    assert!((button.width() - dropdown.width()).abs() < 2.0, "both fill the line");
    assert_eq!(focused(&h).as_deref(), Some("Remove this wordlist"), "the focus stays put when the layout changes");
}

#[test]
fn removing_wordlists_asks_first_and_never_strands_the_focus() {
    let (mut h, script) = window();
    command(&mut h, Key::Num3);
    let before = app(&h).wordlists.installed.len();
    focus_on(&mut h, "Remove this wordlist");
    press(&mut h, Key::Space);
    assert_eq!(app(&h).wordlists.installed.len(), before, "answering no keeps it");
    assert_eq!(script.asked.borrow().last().unwrap(), "Remove the wordlist");
    *script.confirm.borrow_mut() = true;
    for left in (0..before).rev() {
        press(&mut h, Key::Space);
        assert_eq!(app(&h).wordlists.installed.len(), left);
        h.run_steps(2);
        assert!(focused(&h).is_some(), "the focus isn't lost with {left} left");
    }
    assert_eq!(focused(&h).as_deref(), Some("Import a wordlist"));
    wait_for_label(&mut h, "No wordlists are installed.");
    press(&mut h, Key::Space);
}

#[test]
fn all_controls_answer_screen_reader_clicks() {
    // Screen readers press controls through AccessKit, not the keyboard.
    let (mut h, _) = window();
    node_by_label(&h, "Wordlist").click_accesskit();
    h.run_steps(3);
    assert_eq!(app(&h).tab, Tab::Wordlist);
    node_by_label(&h, "General").click_accesskit();
    h.run_steps(3);
    node_by_label(&h, "Read Aloud").click_accesskit();
    h.run_steps(3);
    assert_eq!(status(&h), "Choose a file first.");
}

#[test]
fn window_saves_nothing_when_its_database_is_new() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.sqlite3");
    {
        let (mut h, _) = open(Store::open(&path).unwrap());
        command(&mut h, Key::Num2);
        focus_on(&mut h, "Say where a geotagged photo");
        press(&mut h, Key::ArrowDown);
    }
    let store = Store::open(&path).unwrap();
    assert!(store.settings().unwrap().resolve_gps, "a change survives closing the app");
    assert_eq!(store.wordlists().unwrap().len(), crate::wordlist::EXAMPLES.len());
}

#[test]
fn the_title_is_the_full_name() {
    assert_eq!(crate::APP_TITLE, "Common Speech Output");
}

#[test]
fn not_finding_voices_is_explained() {
    let (mut h, _) = window();
    let provider = crate::speech::Provider::System;
    let id = app(&h).general.voices_ids[&provider];
    app_mut(&mut h).voices_loaded(id, provider, Err("Install the voices.".to_owned()));
    h.run_steps(2);
    assert_eq!(status(&h), "Install the voices.");
    assert_eq!(status_live(&h), Live::Assertive);
    assert!(node_by_label(&h, "Voice").accesskit_node().value().unwrap().contains("No voices"));
}

/// Uses the real system voices. CI installs eSpeak NG for this on Ubuntu.
#[cfg(unix)]
#[test]
fn from_file_to_mp3_through_the_window() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("note.txt");
    std::fs::write(&source, "Leicester is a city.").unwrap();
    let out = dir.path().join("chosen name");
    let (mut h, script) = window();
    script.files.borrow_mut().push_back(source);
    command(&mut h, Key::O);
    wait_for_status(&mut h, "note.txt is ready");
    script.files.borrow_mut().push_back(out.clone());
    command(&mut h, Key::S);
    assert!(status(&h).starts_with("Saving"), "{}", status(&h));
    assert_eq!(script.asked.borrow().last().unwrap(), "Save the speech as an MP3 file: note.mp3");
    wait_for_status(&mut h, "Saved chosen name.mp3");
    let saved = dir.path().join("chosen name.mp3");
    let pcm = crate::audio::decode(std::fs::read(saved).unwrap()).unwrap();
    assert!(pcm.samples.len() > pcm.rate as usize / 2);
    assert!(app(&h).general.job.is_none());
}

/// A held chord, saved as an MP3: sound, but not speech.
fn chord_mp3(dir: &std::path::Path) -> PathBuf {
    let path = dir.join("chord.mp3");
    let pcm = crate::audio::Pcm { samples: crate::transcribe::detect::tests::chord(3.0), rate: 16000 };
    crate::audio::save_mp3(&pcm, &path).unwrap();
    path
}

#[test]
fn the_keyboard_reaches_every_control_on_the_audio_player_in_order() {
    let (mut h, _) = window();
    command(&mut h, Key::Num4);
    assert_eq!(focused(&h).as_deref(), Some("Audio Player"));
    let stops = tab_stops(&mut h, Modifiers::NONE);
    let expected = [
        "Describe Video",
        "Audio file to play",
        "Choose an audio file",
        "Play",
        "Pause",
        "Stop",
        "Transcribe",
        "Transcript",
        "Save the transcript",
        "General",
        "Settings",
        "Wordlist",
        "Audio Player",
    ];
    assert_eq!(stops.len(), expected.len(), "{stops:?}");
    for (stop, wanted) in stops.iter().zip(expected) {
        assert!(stop.contains(wanted), "{stop:?} should be {wanted:?}: {stops:?}");
    }
    h.check_accessibility();
}

#[test]
fn the_audio_player_says_what_it_needs_first() {
    let (mut h, _) = window();
    command(&mut h, Key::Num4);
    command(&mut h, Key::R);
    assert_eq!(status(&h), "Choose an audio file first.");
    command(&mut h, Key::P);
    assert_eq!(status(&h), "Nothing is playing.");
    command(&mut h, Key::S);
    assert_eq!(status(&h), "There's no transcript to save yet.");
    focus_on(&mut h, "Transcribe");
    press(&mut h, Key::Space);
    assert_eq!(status(&h), "Choose an audio file first.");
    focus_on(&mut h, "Audio file to play");
    type_text(&mut h, "notes.pdf");
    press(&mut h, Key::Enter);
    assert!(status(&h).contains("can't be played"), "{}", status(&h));
    assert_eq!(focused(&h).as_deref().map(|f| f.starts_with("Audio file to play")), Some(true));
}

#[test]
fn ctrl_o_on_the_audio_player_chooses_audio() {
    let (mut h, script) = window();
    command(&mut h, Key::Num4);
    command(&mut h, Key::O);
    assert_eq!(script.asked.borrow().last().unwrap(), "Choose an audio file to play");
    assert_eq!(app(&h).tab, Tab::AudioPlayer);
}

#[test]
fn music_is_not_transcribed_and_nothing_is_asked() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, script) = window();
    command(&mut h, Key::Num4);
    script.files.borrow_mut().push_back(chord_mp3(dir.path()));
    command(&mut h, Key::O);
    wait_for_status(&mut h, "won't be transcribed");
    assert!(status(&h).contains("chord.mp3 sounds mostly like music"), "{}", status(&h));
    assert_eq!(script.asked.borrow().len(), 1, "only the file was asked for: {:?}", script.asked.borrow());
    assert!(!app(&h).audio.is_transcribing());
}

#[test]
fn speech_saved_by_the_app_is_not_transcribed() {
    let dir = tempfile::tempdir().unwrap();
    let mine = dir.path().join("mine.mp3");
    let mut bytes = crate::id3::tag("Mine");
    bytes.extend(std::fs::read(chord_mp3(dir.path())).unwrap());
    std::fs::write(&mine, bytes).unwrap();
    let (mut h, script) = window();
    command(&mut h, Key::Num4);
    script.files.borrow_mut().push_back(mine);
    command(&mut h, Key::O);
    wait_for_status(&mut h, "won't be transcribed");
    assert!(status(&h).contains("mine.mp3 was saved by Common Speech Output"), "{}", status(&h));
    assert!(!app(&h).audio.is_transcribing());
}

/// Opens the chord, waits until it's heard, and presses Transcribe.
fn transcribe_the_chord(h: &mut Window, script: &Script, dir: &std::path::Path) {
    command(h, Key::Num4);
    script.files.borrow_mut().push_back(chord_mp3(dir));
    command(h, Key::O);
    wait_for_status(h, "won't be transcribed");
    focus_on(h, "Transcribe");
    press(h, Key::Space);
}

#[test]
fn a_missing_whisper_program_is_reported_with_feeling() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, script) = window();
    app_mut(&mut h).settings.whisper_program = Some(dir.path().join("gone").join("whisper-cli"));
    transcribe_the_chord(&mut h, &script, dir.path());
    let said = status(&h);
    assert!(said.contains("No transcript, because the whisper.cpp program chosen on the Settings tab"), "{said}");
    assert_eq!(status_live(&h), Live::Assertive);
    assert!(!app(&h).audio.is_transcribing());
}

#[test]
fn nothing_is_downloaded_without_asking() {
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("whisper-cli");
    std::fs::write(&program, b"").unwrap();
    let model = dir.path().join("model.bin");
    let (mut h, script) = window();
    app_mut(&mut h).settings.whisper_program = Some(program);
    app_mut(&mut h).audio.model = Some(model.clone());
    *script.confirm.borrow_mut() = false;
    transcribe_the_chord(&mut h, &script, dir.path());
    assert_eq!(script.asked.borrow().last().unwrap(), "Download the speech recognition model?");
    assert!(status(&h).contains("you said no to downloading"), "{}", status(&h));
    assert!(!app(&h).audio.is_transcribing());
    assert!(!model.exists());
}

/// A window using a stand-in for whisper.cpp that answers as it does, always
/// hearing "Hello there."
#[cfg(unix)]
fn window_with_stand_in_whisper(dir: &std::path::Path) -> (Window, Script) {
    use std::os::unix::fs::PermissionsExt;
    let program = dir.join("whisper-cli");
    std::fs::write(
        &program,
        "#!/bin/sh\nout=''\nwhile [ $# -gt 0 ]; do [ \"$1\" = --output-file ] && out=\"$2\"; shift; done\n\
         echo 'whisper_print_progress_callback: progress =  50%' >&2\n\
         printf '%s' '{\"transcription\":[{\"offsets\":{\"from\":0,\"to\":1500},\"text\":\" Hello there.\"},\
         {\"offsets\":{\"from\":1500,\"to\":2900},\"text\":\" [BLANK_AUDIO]\"}]}' > \"$out.json\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let model = dir.join("model.bin");
    std::fs::write(&model, b"stand-in").unwrap();
    let (mut h, script) = window();
    app_mut(&mut h).settings.whisper_program = Some(program);
    app_mut(&mut h).audio.model = Some(model);
    (h, script)
}

/// The whole way through, with the stand-in whisper.cpp.
#[cfg(unix)]
#[test]
fn transcribing_through_the_window() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, script) = window_with_stand_in_whisper(dir.path());
    transcribe_the_chord(&mut h, &script, dir.path());
    wait_for_status(&mut h, "Transcribed chord.mp3");
    assert_eq!(status(&h), "Transcribed chord.mp3: 5 words, 1 speaker.");
    assert_eq!(app(&h).audio.transcript(), "Speaker 1 (0:00): Hello there.");
    assert_eq!(script.asked.borrow().len(), 1, "nothing needed asking: {:?}", script.asked.borrow());

    let out = dir.path().join("words");
    script.files.borrow_mut().push_back(out.clone());
    command(&mut h, Key::S);
    assert_eq!(script.asked.borrow().last().unwrap(), "Save the transcript: chord transcript.txt");
    assert_eq!(std::fs::read_to_string(dir.path().join("words.txt")).unwrap(), "Speaker 1 (0:00): Hello there.");
}

/// Each track of a playlist is transcribed under its name, and one that can't
/// be read is said to be, while the rest go on.
#[cfg(unix)]
#[test]
fn transcribing_a_playlist() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("day.zip");
    let chord = std::fs::read(chord_mp3(dir.path())).unwrap();
    crate::playlist::tests::make_zip(
        &path,
        &[("b/two.mp3", &chord), ("a/one.mp3", &chord), ("broken.mp3", b"this is not audio at all")],
    );
    let (mut h, script) = window_with_stand_in_whisper(dir.path());
    command(&mut h, Key::Num4);
    script.files.borrow_mut().push_back(path);
    command(&mut h, Key::O);
    wait_for_status(&mut h, "won't be transcribed");
    assert!(status(&h).ends_with("1 track couldn't be read."), "{}", status(&h));
    focus_on(&mut h, "Transcribe");
    press(&mut h, Key::Space);
    wait_for_status(&mut h, "Transcribed");
    assert_eq!(status(&h), "Transcribed 2 tracks of day.zip: 10 words.");
    assert_eq!(
        app(&h).audio.transcript(),
        "a/one.mp3\n\nSpeaker 1 (0:00): Hello there.\n\nb/two.mp3\n\nSpeaker 1 (0:00): Hello there."
    );
    let out = dir.path().join("words.txt");
    script.files.borrow_mut().push_back(out);
    command(&mut h, Key::S);
    assert_eq!(script.asked.borrow().last().unwrap(), "Save the transcript: day transcript.txt");
}

/// A zip of two chords, and a file that isn't audio, as a playlist.
fn chords_zip(dir: &std::path::Path) -> PathBuf {
    let chord = std::fs::read(chord_mp3(dir)).unwrap();
    let path = dir.join("day.zip");
    crate::playlist::tests::make_zip(&path, &[("chord 10.mp3", &chord), ("notes.txt", b"hi"), ("chord 9.mp3", &chord)]);
    path
}

#[test]
fn a_zip_is_a_playlist_with_previous_and_next() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, script) = window();
    command(&mut h, Key::Num4);
    script.files.borrow_mut().push_back(chords_zip(dir.path()));
    command(&mut h, Key::O);
    assert!(status(&h).starts_with("Opened day.zip, a playlist of 2 tracks."), "{}", status(&h));
    wait_for_status(&mut h, "won't be transcribed");
    assert!(status(&h).starts_with("None of the tracks in day.zip sound like speech"), "{}", status(&h));
    assert!(!app(&h).audio.is_transcribing());

    command(&mut h, Key::F);
    assert_eq!(status(&h), "Track 2 of 2, chord 10.mp3. Press Play to play it.");
    command(&mut h, Key::F);
    assert_eq!(status(&h), "This is the last track.");
    command(&mut h, Key::B);
    assert_eq!(status(&h), "Track 1 of 2, chord 9.mp3. Press Play to play it.");
    command(&mut h, Key::B);
    assert_eq!(status(&h), "This is the first track.");

    // Previous and Next are in the order they are seen.
    focus_on(&mut h, "Audio file to play");
    let stops = tab_stops(&mut h, Modifiers::NONE);
    let buttons: Vec<_> = ["Previous", "Play", "Pause", "Stop", "Next", "Transcribe"]
        .iter()
        .map(|b| stops.iter().position(|s| s.contains(b)).unwrap_or_else(|| panic!("{b} in {stops:?}")))
        .collect();
    assert!(buttons.is_sorted(), "{stops:?}");
    h.check_accessibility();
}

/// Opens day.zip from [`chords_zip`] and waits until its tracks are heard.
fn open_chords_zip(h: &mut Window, script: &Script, dir: &std::path::Path) {
    command(h, Key::Num4);
    script.files.borrow_mut().push_back(chords_zip(dir));
    command(h, Key::O);
    wait_for_status(h, "won't be transcribed");
}

#[test]
fn a_playlist_goes_on_to_the_next_track() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, script) = window();
    open_chords_zip(&mut h, &script, dir.path());
    let a = app_mut(&mut h);
    let id = a.audio.begin_playing_for_test();
    a.audio_played(id, Ok(true));
    assert_eq!(a.audio.current_track(), 1);
    assert!(a.status.text.starts_with("Playing track 2 of 2, chord 10.mp3"), "{}", a.status.text);
    // The last track finishing ends the playlist, ready to start again.
    let id = a.audio.begin_playing_for_test();
    a.audio_played(id, Ok(true));
    assert_eq!(a.audio.current_track(), 0);
    assert_eq!(a.status.text, "Finished playing day.zip.");
}

/// Stop pressed just as a track ends: the end arrives with nothing playing,
/// and mustn't start the next track.
#[test]
fn stop_as_a_track_ends_stays_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, script) = window();
    open_chords_zip(&mut h, &script, dir.path());
    let a = app_mut(&mut h);
    let id = a.audio.begin_playing_for_test();
    a.stop_audio();
    a.audio_played(id, Ok(true));
    assert_eq!(a.audio.current_track(), 0);
    assert!(!a.audio.busy());
    assert_eq!(a.status.text, "Stopped playing.");
}

/// A track already found unreadable is skipped; any other failure stops,
/// as it may be one, such as no sound device, that every track would have.
#[test]
fn a_playlist_skips_only_tracks_known_to_be_unreadable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("day.zip");
    let chord = std::fs::read(chord_mp3(dir.path())).unwrap();
    crate::playlist::tests::make_zip(&path, &[("1.mp3", &chord), ("2.mp3", b"not audio"), ("3.mp3", &chord)]);
    let (mut h, script) = window();
    command(&mut h, Key::Num4);
    script.files.borrow_mut().push_back(path);
    command(&mut h, Key::O);
    wait_for_status(&mut h, "won't be transcribed");
    let a = app_mut(&mut h);
    a.audio.select_track_for_test(1);
    let id = a.audio.begin_playing_for_test();
    a.audio_played(id, Err("This isn't audio that can be played.".to_owned()));
    assert_eq!(a.audio.current_track(), 2, "the unreadable track was skipped");

    a.audio.select_track_for_test(0);
    let id = a.audio.begin_playing_for_test();
    a.audio_played(id, Err("No audio output device is available.".to_owned()));
    assert_eq!(a.audio.current_track(), 0);
    assert_eq!(
        a.status.text,
        "Track 1 of 3, 1.mp3: No audio output device is available. Press Next, then Play, to skip it."
    );
}

#[test]
fn a_zip_that_cant_be_opened_leaves_no_playlist() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fake.zip");
    std::fs::write(&path, b"not a zip").unwrap();
    let (mut h, script) = window();
    command(&mut h, Key::Num4);
    script.files.borrow_mut().push_back(path);
    command(&mut h, Key::O);
    assert!(status(&h).starts_with("fake.zip: This zip file is damaged"), "{}", status(&h));
    assert!(!app(&h).audio.is_playlist());
    command(&mut h, Key::F);
    assert!(status(&h).starts_with("Next and Previous are for playlists."), "{}", status(&h));
}

/// Stopping while the tracks are being listened to stops it, and what the
/// listening says afterwards is ignored.
#[test]
fn stop_ends_listening_to_a_playlist() {
    let dir = tempfile::tempdir().unwrap();
    let path = chords_zip(dir.path());
    let (mut h, _) = window();
    command(&mut h, Key::Num4);
    let a = app_mut(&mut h);
    a.open_audio(path);
    assert!(a.audio.busy());
    a.stop_audio();
    assert!(!a.audio.busy());
    let stopped = "Stopped listening to the tracks. Press Transcribe to transcribe them all anyway.";
    assert_eq!(a.status.text, stopped);
    for _ in 0..20 {
        h.step();
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(status(&h), stopped);
}

/// A playlist transcription stopped part way keeps the tracks already done.
#[test]
fn a_stopped_playlist_transcription_keeps_what_was_done() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, script) = window();
    open_chords_zip(&mut h, &script, dir.path());
    let a = app_mut(&mut h);
    let id = a.audio.begin_transcription_for_test();
    let text = "chord 9.mp3\n\nSpeaker 1 (0:00): Hello there.".to_owned();
    let done = crate::transcribe::Transcript { text: text.clone(), words: 5, tracks: 1, failed: 0, stopped: true };
    a.transcribed(id, Ok(Some(done)));
    assert_eq!(a.status.text, "Stopped after transcribing 1 track of day.zip: 5 words.");
    assert_eq!(a.audio.transcript(), text);
}

#[test]
fn a_zip_without_audio_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("docs.zip");
    crate::playlist::tests::make_zip(&path, &[("notes.txt", b"hi")]);
    let (mut h, script) = window();
    command(&mut h, Key::Num4);
    script.files.borrow_mut().push_back(path);
    command(&mut h, Key::O);
    assert_eq!(status(&h), "docs.zip has no MP3, WAV or WMA files in it, so there's nothing to play.");
    assert_eq!(status_live(&h), Live::Assertive);
}

#[test]
fn next_is_only_for_playlists() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, script) = window();
    command(&mut h, Key::Num4);
    script.files.borrow_mut().push_back(chord_mp3(dir.path()));
    command(&mut h, Key::O);
    wait_for_status(&mut h, "won't be transcribed");
    command(&mut h, Key::F);
    assert!(status(&h).starts_with("Next and Previous are for playlists."), "{}", status(&h));
}

/// Opening a new file stops the old file's transcription and may start one for
/// the new file, before the old one has said it stopped. What the old one says
/// then mustn't end, or show up as, the new one.
#[test]
fn a_stopped_transcription_cannot_end_the_next_one() {
    let (mut h, _) = window();
    let a = app_mut(&mut h);
    let old = a.audio.begin_transcription_for_test();
    let new = a.audio.begin_transcription_for_test();
    a.transcription_stage(old, "Downloading the speech recognition model.".to_owned());
    a.transcribed(old, Ok(None));
    assert!(a.audio.is_transcribing(), "the new transcription carries on");
    assert_ne!(a.status.text, "Stopped transcribing.");
    assert!(!a.status.text.starts_with("Downloading"));

    a.transcribed(new, Ok(Some(crate::transcribe::Transcript::of_one("Speaker 1 (0:00): Hello there.".to_owned()))));
    assert!(!a.audio.is_transcribing());
    assert!(a.status.text.starts_with("Transcribed"), "{}", a.status.text);
}

#[test]
fn audio_files_are_told_apart_from_documents() {
    assert!(audio_tab::is_audio(std::path::Path::new("a.MP3")));
    assert!(audio_tab::is_audio(std::path::Path::new("a.wav")));
    assert!(audio_tab::is_audio(std::path::Path::new("Recorder 0001.WMA")));
    assert!(!audio_tab::is_audio(std::path::Path::new("a.pdf")));
    assert!(!audio_tab::is_audio(std::path::Path::new("mp3")));
}

#[test]
fn sounds_say_how_things_went_but_not_after_reading_aloud() {
    let (mut h, script) = window();
    script.sounds.borrow_mut().clear();
    let a = h.state_mut().as_mut().unwrap();
    let mut done = |text: &str, saved: bool| {
        let (tx, rx) = channel();
        tx.send(Msg::Done(text.to_owned(), saved)).unwrap();
        a.rx = rx;
        a.handle_messages();
    };
    done("Finished reading aloud.", false);
    done("Stopped saving. No file was written.", false);
    assert!(script.sounds.borrow().is_empty(), "reading aloud is heard already");
    done("Saved speech.mp3.", true);
    assert_eq!(*script.sounds.borrow(), [Sound::Success]);
    a.audio_played(0, Ok(true));
    assert_eq!(*script.sounds.borrow(), [Sound::Success], "nor after playing audio");
    a.handle_failure_for_test("The voice could not be reached.");
    assert_eq!(*script.sounds.borrow(), [Sound::Success, Sound::Failure]);
}

#[test]
fn dialogs_alert_and_sounds_can_be_turned_off() {
    let (mut h, script) = window();
    script.sounds.borrow_mut().clear();
    command(&mut h, Key::O);
    assert_eq!(*script.sounds.borrow(), [Sound::Alert], "a dialog opening alerts");

    command(&mut h, Key::Num2);
    focus_on(&mut h, "Play sounds");
    press(&mut h, Key::Space);
    assert!(status(&h).starts_with("Sounds are off."), "{}", status(&h));
    assert!(!saved_settings(&h).play_sounds, "and it is remembered");
    script.sounds.borrow_mut().clear();
    app_mut(&mut h).handle_failure_for_test("Something went wrong.");
    app_mut(&mut h).set_success("It worked.");
    let _ = app(&h).ask();
    assert!(script.sounds.borrow().is_empty(), "{:?}", script.sounds.borrow());

    press(&mut h, Key::Space);
    assert!(status(&h).starts_with("Sounds are on."), "{}", status(&h));
    app_mut(&mut h).set_success("It worked.");
    assert_eq!(*script.sounds.borrow(), [Sound::Success]);
}

impl App {
    fn handle_failure_for_test(&mut self, text: &str) {
        let (tx, rx) = channel();
        tx.send(Msg::Failed(text.to_owned())).unwrap();
        self.rx = rx;
        self.handle_messages();
    }
}

#[test]
fn a_path_box_and_its_button_share_a_line_until_the_text_is_too_large() {
    let (mut h, _) = window();
    let field = node_by_label(&h, "File to read").rect();
    let button = node_by_label(&h, "Choose a file").rect();
    assert_eq!(field.top(), button.top(), "{field:?} {button:?}");
    assert!(field.width() > button.width() * 2.0, "the box gets most of the room");
    h.set_size(egui::vec2(560.0, 1900.0));
    h.ctx.set_zoom_factor(2.0);
    h.run_steps(3);
    let field = node_by_label(&h, "File to read").rect();
    let button = node_by_label(&h, "Choose a file").rect();
    assert!(button.top() >= field.bottom() - 1.0, "the button goes underneath: {field:?} {button:?}");
}

impl App {
    fn update_checked_for_test(&mut self, result: Result<Option<crate::update::Version>, String>, requested: bool) {
        let (tx, rx) = channel();
        tx.send(Msg::Update(result, requested)).unwrap();
        self.rx = rx;
        self.handle_messages();
    }
}

#[test]
fn a_new_version_is_announced_and_linked_to() {
    let (mut h, _) = window();
    command(&mut h, Key::Num2);
    let links = |h: &Window| h.root().children_recursive().filter(|n| n.accesskit_node().role() == Role::Link).count();
    let before = links(&h);
    let newer = crate::update::Version::parse("999.0.0").unwrap();
    app_mut(&mut h).update_checked_for_test(Ok(Some(newer)), true);
    h.run_steps(2);
    assert!(status(&h).contains("Version 999.0.0"), "{}", status(&h));
    assert_eq!(status_live(&h), Live::Polite, "news, not an error");
    assert_eq!(links(&h), before + 1);
    focus_on(&mut h, "Download version 999.0.0 from GitHub");
    let key = |pressed| Event::Key {
        key: Key::Enter,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers: Modifiers::NONE,
    };
    h.event(key(true));
    h.step();
    let opened = h.output().platform_output.commands.iter().find_map(|c| match c {
        egui::OutputCommand::OpenUrl(open) => Some(open.url.clone()),
        _ => None,
    });
    h.event(key(false));
    h.run_steps(2);
    assert_eq!(opened.as_deref(), Some(crate::update::RELEASES_URL));
}

#[test]
fn startup_checks_stay_quiet_unless_there_is_news() {
    let (mut h, _) = window();
    app_mut(&mut h).update_checked_for_test(Ok(None), false);
    app_mut(&mut h).update_checked_for_test(Err("GitHub could not be reached.".to_owned()), false);
    h.run_steps(2);
    assert_eq!(status(&h), "Ready.");
    // A problem already being shown isn't covered up by news.
    app_mut(&mut h).set_error("Your settings could not be read.");
    let newer = crate::update::Version::parse("999.0.0").unwrap();
    app_mut(&mut h).update_checked_for_test(Ok(Some(newer)), false);
    h.run_steps(2);
    assert_eq!(status(&h), "Your settings could not be read.");
}

/// Messages are handled during a frame, as they are when the app runs, so the
/// web browser can be asked to open a page.
fn update_found_at_startup(h: &mut Window) -> Option<String> {
    let (tx, rx) = channel();
    let newer = crate::update::Version::parse("999.0.0").unwrap();
    tx.send(Msg::Update(Ok(Some(newer)), false)).unwrap();
    app_mut(h).rx = rx;
    h.step();
    let opened = h.output().platform_output.commands.iter().find_map(|c| match c {
        egui::OutputCommand::OpenUrl(open) => Some(open.url.clone()),
        _ => None,
    });
    h.run_steps(2);
    opened
}

#[test]
fn a_new_version_found_at_startup_offers_the_download_page() {
    let (mut h, script) = window();
    *script.confirm.borrow_mut() = true;
    assert_eq!(update_found_at_startup(&mut h).as_deref(), Some(crate::update::RELEASES_URL));
    assert_eq!(script.asked.borrow().as_slice(), ["Update available"]);
    assert_eq!(status(&h), "Opening the download page for version 999.0.0 in your web browser.");

    let (mut h, script) = window();
    assert_eq!(update_found_at_startup(&mut h), None, "no opens nothing");
    assert_eq!(script.asked.borrow().as_slice(), ["Update available"]);
    assert!(status(&h).contains("Settings tab has a link"), "the news is still in the status bar: {}", status(&h));
}

#[test]
fn checking_by_hand_asks_nothing() {
    let (mut h, script) = window();
    let newer = crate::update::Version::parse("999.0.0").unwrap();
    app_mut(&mut h).update_checked_for_test(Ok(Some(newer)), true);
    h.run_steps(2);
    assert!(script.asked.borrow().is_empty(), "{:?}", script.asked.borrow());
    assert!(status(&h).contains("Version 999.0.0"), "{}", status(&h));
}

#[test]
fn checking_by_hand_always_answers() {
    let (mut h, _) = window();
    app_mut(&mut h).update_checked_for_test(Ok(None), true);
    h.run_steps(2);
    assert!(status(&h).starts_with("You have the latest version"), "{}", status(&h));
    app_mut(&mut h).update_checked_for_test(Err("GitHub could not be reached.".to_owned()), true);
    h.run_steps(2);
    assert_eq!(status(&h), "Could not check for updates. GitHub could not be reached.");
    assert_eq!(status_live(&h), Live::Assertive);
}

#[test]
fn update_checks_can_be_turned_off_from_the_keyboard() {
    let (mut h, _) = window();
    assert!(saved_settings(&h).check_updates, "on unless turned off");
    command(&mut h, Key::Num2);
    focus_on(&mut h, "Check for updates when the app starts");
    press(&mut h, Key::ArrowDown);
    assert!(!saved_settings(&h).check_updates);
    focus_on(&mut h, "Check for updates now");
}

#[test]
fn the_update_button_is_beside_its_dropdown_and_stays_in_the_pane() {
    let (mut h, _) = window();
    command(&mut h, Key::Num2);
    for (width, zoom) in [(1000.0, 1.0), (900.0, 1.0), (760.0, 1.0), (560.0, 1.0), (560.0, 2.0)] {
        h.set_size(egui::vec2(width, 1900.0));
        h.ctx.set_zoom_factor(zoom);
        h.run_steps(3);
        let pane = node_by_label(&h, "When long text is saved as MP3").rect();
        let choice = node_by_label(&h, "Check for updates when the app starts").rect();
        let button = node_by_label(&h, "Check for updates now").rect();
        let found = format!("{width} at {zoom}: pane {pane:?} choice {choice:?} button {button:?}");
        if width > 600.0 {
            assert!((choice.center().y - button.center().y).abs() < 1.0, "on one line: {found}");
            assert!(button.left() >= choice.right(), "side by side: {found}");
        } else {
            assert!(button.top() >= choice.bottom() - 1.0, "underneath: {found}");
        }
        for rect in [choice, button] {
            assert!(rect.left() >= pane.left() - 2.0 && rect.right() <= pane.right() + 2.0, "in the pane: {found}");
        }
    }
}

#[test]
fn long_mp3s_can_be_stitched_from_the_keyboard() {
    let (mut h, _) = window();
    assert!(!saved_settings(&h).stitch_parts, "separate parts unless asked");
    command(&mut h, Key::Num2);
    focus_on(&mut h, "When long text is saved as MP3");
    assert_eq!(focused_role(&h), Some(Role::ComboBox));
    press(&mut h, Key::ArrowDown);
    assert!(saved_settings(&h).stitch_parts);
    let value = node_by_label(&h, "When long text is saved as MP3").accesskit_node().value().unwrap();
    assert!(value.contains("one file"), "a screen reader hears the choice: {value}");
    press(&mut h, Key::Home);
    assert!(!saved_settings(&h).stitch_parts);
}

#[test]
fn saving_in_parts_asks_before_replacing_part_files() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("long.mp3");
    let part = dir.path().join("long (part 2 of 2).mp3");
    std::fs::write(&part, b"old").unwrap();
    let (mut h, script) = window();
    choose_free_text(&mut h);
    app_mut(&mut h).general.free_text = "A sentence of some length. ".repeat(200);
    let started = Instant::now();
    while app_mut(&mut h).speech_job().is_err() {
        assert!(started.elapsed() < Duration::from_secs(20), "the system voices never appeared");
        h.run_steps(2);
    }

    script.files.borrow_mut().push_back(out.clone());
    command(&mut h, Key::S);
    assert_eq!(script.asked.borrow().last().unwrap(), "Replace files?");
    assert_eq!(status(&h), "Nothing was saved, so the existing files are as they were.");
    assert!(app(&h).general.job.is_none());
    assert_eq!(std::fs::read(&part).unwrap(), b"old");

    // Stitched, only the chosen file is written, which the save dialog asked about.
    app_mut(&mut h).settings.stitch_parts = true;
    script.files.borrow_mut().push_back(out);
    command(&mut h, Key::S);
    assert_eq!(script.asked.borrow().last().unwrap(), "Save the speech as an MP3 file: speech.mp3");
    assert!(status(&h).starts_with("Saving"), "{}", status(&h));
    // Making the speech can take a minute on a slow computer, so this doesn't
    // wait; the worker's own tests check that stopping writes nothing.
    app(&h).general.job.as_ref().unwrap().1.request_stop();
}

/// The save dialog asks about the name as typed. When the app adds ".mp3" to
/// it, a file with the full name is asked about before it is replaced.
#[test]
fn saving_asks_before_replacing_a_file_whose_extension_was_added() {
    let dir = tempfile::tempdir().unwrap();
    let existing = dir.path().join("talk.mp3");
    std::fs::write(&existing, b"old").unwrap();
    let (mut h, script) = window();
    choose_free_text(&mut h);
    app_mut(&mut h).general.free_text = "Short.".to_owned();
    let started = Instant::now();
    while app_mut(&mut h).speech_job().is_err() {
        assert!(started.elapsed() < Duration::from_secs(20), "the system voices never appeared");
        h.run_steps(2);
    }
    script.files.borrow_mut().push_back(dir.path().join("talk"));
    command(&mut h, Key::S);
    assert_eq!(script.asked.borrow().last().unwrap(), "Replace files?");
    assert_eq!(status(&h), "Nothing was saved, so the existing files are as they were.");
    assert!(app(&h).general.job.is_none());
    assert_eq!(std::fs::read(&existing).unwrap(), b"old");
}

#[test]
fn an_unsupported_file_does_not_leave_the_last_one_to_be_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("first.txt");
    std::fs::write(&path, "the first file").unwrap();
    let (mut h, script) = window();
    script.files.borrow_mut().push_back(path);
    command(&mut h, Key::O);
    wait_for_status(&mut h, "3 words");
    script.files.borrow_mut().push_back(PathBuf::from("/tmp/second.doc"));
    command(&mut h, Key::O);
    assert!(status(&h).contains("can't be read"), "{}", status(&h));
    assert_eq!(app_mut(&mut h).speech_job().err().as_deref(), Some("Choose a file first."));
}

#[test]
fn an_unsupported_file_does_not_leave_the_last_audio_to_be_played() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("first.wav");
    std::fs::write(&path, b"not really audio").unwrap();
    let (mut h, _) = window();
    command(&mut h, Key::Num4);
    app_mut(&mut h).open_audio(path);
    app_mut(&mut h).open_audio(PathBuf::from("/tmp/second.pdf"));
    h.run_steps(2);
    assert!(status(&h).contains("can't be played"), "{}", status(&h));
    command(&mut h, Key::R);
    assert_eq!(status(&h), "Choose an audio file first.");
}

#[test]
fn voices_for_a_replaced_key_are_ignored() {
    let (mut h, _) = window();
    let openai = crate::speech::Provider::OpenAi;
    let voices = |name: &str| Ok(vec![crate::speech::Voice { id: name.to_owned(), name: name.to_owned() }]);
    let a = app_mut(&mut h);
    a.general.voices_ids.insert(openai, 1);
    a.forget_voices(openai);
    a.voices_loaded(1, openai, Err("The old key was refused.".to_owned()));
    assert!(!a.general.voices.contains_key(&openai), "nothing has been asked with the new key yet");
    a.voices_loaded(2, openai, voices("new"));
    a.voices_loaded(1, openai, voices("old"));
    assert!(matches!(&a.general.voices[&openai], Loadable::Ready(v) if v[0].id == "new"));
}

fn choose_web_reader(h: &mut Window) {
    focus_on(h, "What to read");
    press(h, Key::End);
    assert_eq!(app(h).general.source, general::Source::Web);
    assert!(node_by_label(h, "What to read").accesskit_node().value().unwrap().contains("Web Reader"));
}

#[test]
fn the_web_reader_opens_an_article_and_offers_its_headline_as_the_file_name() {
    let (mut h, script) = window();
    choose_web_reader(&mut h);
    let stops = tab_stops(&mut h, Modifiers::NONE);
    let at = stops.iter().position(|s| s.contains("Web address")).expect("the box can be reached");
    assert_eq!(stops[at + 1], "Open the page", "{stops:?}");
    h.check_accessibility();
    focus_on(&mut h, "Web address");
    type_text(&mut h, &crate::web::mock_site(crate::web::mock_story()));
    press(&mut h, Key::Enter);
    wait_for_status(
        &mut h,
        "Young defender signs new contract with the club he joined at eight is ready to read aloud",
    );
    let text = app_mut(&mut h).speech_job().map(|j| j.text.to_string()).unwrap();
    assert!(text.starts_with("Young defender signs new contract with the club he joined at eight\nFirst."), "{text}");
    assert!(text.contains("Second &"), "{text}");
    command(&mut h, Key::S);
    assert_eq!(
        script.asked.borrow().last().unwrap(),
        "Save the speech as an MP3 file: Young defender signs new contract with the club he joined at eight.mp3"
    );
}

#[test]
fn one_button_is_enough_after_pasting_a_web_address() {
    let (mut h, script) = window();
    choose_web_reader(&mut h);
    command(&mut h, Key::S);
    assert_eq!(status(&h), "Paste the web address of an article first.");
    app_mut(&mut h).general.web_input = crate::web::mock_site(crate::web::mock_story());
    app_mut(&mut h).save_as_mp3();
    assert!(app(&h).status.text.contains("will be saved as an MP3 file when it is ready"));
    let end = Instant::now() + Duration::from_secs(10);
    while script.asked.borrow().is_empty() {
        assert!(Instant::now() < end, "it never got as far as saving: {}", status(&h));
        h.step();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(script.asked.borrow()[0].contains("Young defender signs"));
    // A different address is opened, not the page that was open before.
    app_mut(&mut h).general.web_input = "not an address".to_owned();
    app_mut(&mut h).save_as_mp3();
    assert!(app(&h).status.text.contains("isn't a web address"), "{}", app(&h).status.text);
    assert_eq!(script.asked.borrow().len(), 1);
    assert_eq!(app_mut(&mut h).speech_job().err().as_deref(), Some("The web page isn't open yet."));
    app_mut(&mut h).general.web_input.clear();
    app_mut(&mut h).save_as_mp3();
    assert_eq!(app(&h).status.text, "Paste the web address of an article first.");
}

#[test]
fn a_file_and_a_web_page_are_kept_apart() {
    let (mut h, _) = window();
    let a = app_mut(&mut h);
    a.general.loading = Some("note.txt".to_owned());
    a.file_loaded(a.general.load_id, Ok(Document::plain("From the file.".to_owned())));
    a.general.source = general::Source::Web;
    assert_eq!(a.speech_job().err().as_deref(), Some("Paste the web address of an article first."));
    a.general.web_input = crate::web::mock_site(crate::web::mock_story());
    assert!(a.open_page());
    wait_for_status(&mut h, "is ready to read aloud");
    let a = app_mut(&mut h);
    a.general.source = general::Source::File;
    assert_eq!(a.speech_job().map(|j| j.text.to_string()).ok().as_deref(), Some("From the file."));
}

#[test]
fn a_web_page_that_was_stopped_is_ignored_when_it_arrives() {
    let (mut h, _) = window();
    let a = app_mut(&mut h);
    a.general.web_input = crate::web::mock_site(crate::web::mock_story());
    assert!(a.open_page());
    let id = a.general.load_id;
    a.stop();
    a.page_loaded(id, Ok(crate::web::Article { title: "Late".to_owned(), text: "Late news.".to_owned() }));
    assert!(a.general.chosen().is_none());
    assert!(a.status.text.starts_with("Stopped opening"), "{}", a.status.text);
}

#[test]
fn typing_another_address_while_a_page_opens_does_not_change_what_was_asked_for() {
    let (mut h, script) = window();
    choose_web_reader(&mut h);
    let a = app_mut(&mut h);
    a.general.web_input = crate::web::mock_site(crate::web::mock_story());
    a.save_as_mp3();
    let id = a.general.load_id;
    a.general.web_input = "https://half-typed.invalid/ne".to_owned();
    a.page_loaded(id, Ok(crate::web::Article { title: "Asked for".to_owned(), text: "Asked for.".to_owned() }));
    assert_eq!(a.general.loading, None, "the half-typed address isn't opened");
    assert_eq!(script.asked.borrow().as_slice(), ["Save the speech as an MP3 file: Asked for.mp3"]);
}

#[test]
fn the_keyboard_reaches_every_control_on_describe_video_in_order() {
    let (mut h, _) = window();
    command(&mut h, Key::Num5);
    assert_eq!(focused(&h).as_deref(), Some("Describe Video"));
    let stops = tab_stops(&mut h, Modifiers::NONE);
    let expected = [
        "Video to describe",
        "Choose a video",
        "How often to describe",
        "Describe",
        "Stop",
        "Save Audio Description",
        "Save Video with Description",
        "Descriptions, each with its time",
        "General",
        "Settings",
        "Wordlist",
        "Audio Player",
        "Describe Video",
    ];
    assert_eq!(stops.len(), expected.len(), "{stops:?}");
    for (stop, wanted) in stops.iter().zip(expected) {
        assert!(stop.contains(wanted), "{stop:?} should be {wanted:?}: {stops:?}");
    }
    h.check_accessibility();
}

#[test]
fn describe_video_says_what_it_needs_first() {
    let (mut h, script) = window();
    command(&mut h, Key::Num5);
    command(&mut h, Key::S);
    assert_eq!(status(&h), "Choose a video first.");
    focus_on(&mut h, "Stop");
    press(&mut h, Key::Space);
    assert_eq!(status(&h), "No video is being described.");
    script.files.borrow_mut().push_back(PathBuf::from("/tmp/talk.mp3"));
    command(&mut h, Key::O);
    assert_eq!(script.asked.borrow().last().unwrap(), "Choose a video to describe");
    assert!(status(&h).contains("Choose an MP4 or MOV video"), "{}", status(&h));
    script.files.borrow_mut().push_back(PathBuf::from("/does/not/exist.mov"));
    command(&mut h, Key::O);
    assert_eq!(status(&h), "exist.mov: The file could not be opened.");
    assert_eq!(app(&h).tab, Tab::DescribeVideo);
    assert!(!app(&h).video.busy());
}

#[test]
fn how_often_to_describe_is_remembered() {
    let (mut h, _) = window();
    command(&mut h, Key::Num5);
    focus_on(&mut h, "How often to describe");
    assert_eq!(node_by_label(&h, "How often").accesskit_node().value().unwrap(), "Every 10 seconds");
    press(&mut h, Key::End);
    assert_eq!(node_by_label(&h, "How often").accesskit_node().value().unwrap(), "Every minute");
    assert_eq!(saved_settings(&h).video_interval, 60);
}

/// A window with a stand-in ffmpeg, whose 20-second video has two scenes, and a
/// stand-in AI system that says the same of both, along with the video.
#[cfg(unix)]
fn window_with_video(dir: &std::path::Path) -> (Window, Script, PathBuf) {
    let (address, _requests) =
        crate::vision::mock_server(r#"{"models":[{"name":"moondream"}],"response":"A red square."}"#);
    let mut store = Store::in_memory().unwrap();
    let mut settings = store.settings().unwrap();
    settings.ai_address = address;
    settings.video_interval = 5;
    store.save_settings(&settings).unwrap();
    let (mut h, script) = open(store);
    app_mut(&mut h).video.ffmpeg = Some(crate::video::tests::stand_in_ffmpeg(dir, 20));
    let video = dir.join("trip.MOV");
    std::fs::write(&video, b"stand-in").unwrap();
    command(&mut h, Key::Num5);
    (h, script, video)
}

/// The whole way through, with the stand-ins and the real system voice. CI
/// installs eSpeak NG for this on Ubuntu.
#[cfg(unix)]
#[test]
fn from_video_to_audio_description_through_the_window() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, script, video) = window_with_video(dir.path());
    script.files.borrow_mut().push_back(video);
    command(&mut h, Key::O);
    wait_for_status(&mut h, "Described trip.MOV");
    assert_eq!(status(&h), "Described trip.MOV: 1 description, ready to save as an audio description.");
    assert_eq!(app(&h).video.text(), "0:05: A red square.");
    assert_eq!(script.asked.borrow().len(), 1, "nothing needed asking: {:?}", script.asked.borrow());

    script.files.borrow_mut().push_back(dir.path().join("track"));
    command(&mut h, Key::S);
    assert_eq!(script.asked.borrow().last().unwrap(), "Save the audio description: trip audio description.mp3");
    wait_for_status(&mut h, "Saved track.mp3.");
    let pcm = crate::audio::decode(std::fs::read(dir.path().join("track.mp3")).unwrap()).unwrap();
    let seconds = pcm.samples.len() as f64 / f64::from(pcm.rate);
    assert!((seconds - 20.0).abs() < 0.3, "as long as the video: {seconds}");

    // Never over the original, but as a copy of the same kind.
    let original = dir.path().join("trip.MOV");
    script.files.borrow_mut().push_back(original.clone());
    focus_on(&mut h, "Save Video with Description");
    press(&mut h, Key::Space);
    let asked = script.asked.borrow().last().unwrap().clone();
    assert!(asked.ends_with(": trip with audio description.mov"), "{asked}");
    assert!(status(&h).contains("is the original video"), "{}", status(&h));
    script.files.borrow_mut().push_back(dir.path().join("copy"));
    press(&mut h, Key::Space);
    wait_for_status(&mut h, "Saved copy.mov.");
    assert_eq!(std::fs::read_to_string(dir.path().join("copy.mov")).unwrap(), "copied\n");
    assert_eq!(std::fs::read(original).unwrap(), b"stand-in");
}

#[cfg(unix)]
#[test]
fn a_video_that_cannot_be_described_leaves_nothing_of_the_last_one() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, script, video) = window_with_video(dir.path());
    script.files.borrow_mut().push_back(video);
    command(&mut h, Key::O);
    wait_for_status(&mut h, "Described trip.MOV");
    script.files.borrow_mut().push_back(PathBuf::from("/tmp/film.avi"));
    command(&mut h, Key::O);
    assert_eq!(app(&h).video.text(), "");
    command(&mut h, Key::S);
    assert_eq!(status(&h), "Choose a video first.");
}

#[test]
fn stopping_a_video_and_late_answers() {
    let (mut h, _) = window();
    command(&mut h, Key::Num5);
    let old = app_mut(&mut h).video.begin_for_test();
    let id = app_mut(&mut h).video.begin_for_test();
    command(&mut h, Key::S);
    assert!(status(&h).contains("still being described"), "{}", status(&h));
    escape(&mut h);
    assert!(status(&h).starts_with("Stopping"), "{}", status(&h));
    let found = |problem: Option<&str>| crate::video::Description {
        cues: vec![crate::video::Cue { at: 5.0, text: "A dog.".to_owned() }],
        seconds: 20.0,
        failed: 1,
        stopped: problem.is_none(),
        problem: problem.map(str::to_owned),
    };
    app_mut(&mut h).video_described(old, Ok(None));
    assert!(app(&h).video.busy(), "an answer about an earlier video doesn't end this one");
    app_mut(&mut h).video_described(id, Ok(Some(found(None))));
    h.run_steps(2);
    assert!(status(&h).contains("has been kept"), "{}", status(&h));
    assert!(status(&h).contains("1 moment couldn't be described."), "{}", status(&h));
    assert_eq!(app(&h).video.text(), "0:05: A dog.");

    // Describing again keeps the earlier descriptions unless it gets further.
    let mut further = found(Some("It broke."));
    further.cues[0] = crate::video::Cue { at: 10.0, text: "A cat.".to_owned() };
    for (result, says, text) in [
        (Ok(None), "Stopped describing the video. The earlier", "0:05: A dog."),
        (Err("No answer.".to_owned()), "No answer. The earlier", "0:05: A dog."),
        (Ok(Some(found(None))), "Stopped describing the video. The earlier", "0:05: A dog."),
        (Ok(Some(found(Some("It broke.")))), "It broke. The earlier", "0:05: A dog."),
        (Ok(Some(further)), "what was done has been kept.", "0:10: A cat."),
    ] {
        let id = app_mut(&mut h).video.begin_for_test();
        app_mut(&mut h).video_described(id, result);
        h.run_steps(2);
        assert!(status(&h).contains(says), "{says}: {}", status(&h));
        assert_eq!(app(&h).video.text(), text);
    }
    assert!(status(&h).ends_with("It broke."), "{}", status(&h));
    assert_eq!(status_live(&h), Live::Assertive);
}

/// Closing the app while ffmpeg is copying a video leaves no half-made copy.
#[cfg(unix)]
#[test]
fn closing_while_saving_a_video_leaves_nothing_behind() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, script, video) = window_with_video(dir.path());
    script.files.borrow_mut().push_back(video);
    command(&mut h, Key::O);
    wait_for_status(&mut h, "Described trip.MOV");
    // From here on it never finishes copying.
    let program = dir.path().join("ffmpeg");
    let slow = std::fs::read_to_string(&program).unwrap().replace("echo copied", "exec sleep 60; echo copied");
    std::fs::write(&program, slow).unwrap();
    let hidden = || {
        let names = std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name());
        names.filter(|n| n.to_string_lossy().ends_with(".tmp")).count()
    };
    script.files.borrow_mut().push_back(dir.path().join("copy.mov"));
    focus_on(&mut h, "Save Video with Description");
    press(&mut h, Key::Space);
    let end = Instant::now() + Duration::from_secs(20);
    while hidden() == 0 {
        assert!(Instant::now() < end, "the copy never started");
        std::thread::sleep(Duration::from_millis(20));
    }
    app_mut(&mut h).stop_for_exit();
    assert_eq!(hidden(), 0);
    assert!(!dir.path().join("copy.mov").exists());
}

/// As choosing "Read aloud" on a file's right-click menu does.
fn ask_to_read(h: &mut Window, path: &Path) {
    app(h).reporter().open_file(Request { path: path.to_owned(), read: true });
    h.run_steps(3);
}

/// Lets time pass, so that the next file isn't taken as chosen with the last.
fn later(h: &mut Window) {
    app_mut(h).asked.last = None;
}

fn pretend_job(h: &mut Window, kind: general::JobKind) -> std::sync::Arc<crate::worker::Control> {
    let control = std::sync::Arc::new(crate::worker::Control::default());
    app_mut(h).general.job = Some((kind, control.clone()));
    control
}

#[test]
fn a_file_from_the_right_click_menu_is_opened_to_be_read_aloud() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("menu.txt");
    std::fs::write(&path, "Hello.").unwrap();
    let (mut h, _) = window();
    command(&mut h, Key::Num2);
    // The voices are still being found, as when the app has just started.
    let provider = app(&h).settings.provider;
    let voices = app_mut(&mut h).general.voices.insert(provider, Loadable::Loading).unwrap();
    ask_to_read(&mut h, &path);
    assert_eq!(app(&h).asked.files.len(), 1, "it waits for the chosen voice");
    assert!(status(&h).starts_with("menu.txt will be read aloud when it is ready"), "{}", status(&h));
    app_mut(&mut h).general.voices.insert(provider, voices);
    let ctx = h.ctx.clone();
    // What eframe calls while the window is hidden does the same.
    app_mut(&mut h).open_asked_file(&ctx);
    assert_eq!(app(&h).tab, Tab::General);
    assert_eq!(app(&h).general.loading.as_deref(), Some("menu.txt"));
    assert!(app(&h).general.after_loading == Some(general::JobKind::Speaking), "it is read once open");
    // Stopped here, so that the tests make no sound.
    app_mut(&mut h).stop();
}

#[test]
fn a_file_from_the_right_click_menu_takes_over_from_what_is_being_read() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _) = window();
    let control = pretend_job(&mut h, general::JobKind::Speaking);
    // Not a kind that can be read, so that the tests make no sound.
    ask_to_read(&mut h, &dir.path().join("menu.xyz"));
    assert!(control.stopped(), "what was being read is stopped");
    assert_eq!(app(&h).asked.files.len(), 1, "and waited for");
    // As when the worker says it has stopped.
    app_mut(&mut h).general.finish_job();
    h.run_steps(3);
    assert!(app(&h).asked.files.is_empty());
    assert!(status(&h).contains("can't be read"), "{}", status(&h));
    assert!(app(&h).general.after_loading.is_none() && app(&h).general.job.is_none());
}

#[test]
fn a_file_from_the_right_click_menu_waits_for_an_mp3_to_be_saved() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _) = window();
    let control = pretend_job(&mut h, general::JobKind::Saving);
    ask_to_read(&mut h, &dir.path().join("menu.xyz"));
    assert!(status(&h).starts_with("menu.xyz will be read aloud when the MP3 file is saved"), "{}", status(&h));
    escape(&mut h);
    assert!(status(&h).starts_with("Stopped opening menu.xyz"), "{}", status(&h));
    assert!(app(&h).asked.files.is_empty() && !control.stopped(), "only the file is cancelled");
    later(&mut h);
    ask_to_read(&mut h, &dir.path().join("menu.xyz"));
    assert_eq!(app(&h).asked.files.len(), 1);
    app_mut(&mut h).general.finish_job();
    h.run_steps(3);
    assert!(status(&h).contains("can't be read"), "it is opened after saving: {}", status(&h));
}

#[test]
fn escape_cancels_a_file_waiting_for_the_last_to_stop() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _) = window();
    pretend_job(&mut h, general::JobKind::Speaking);
    ask_to_read(&mut h, &dir.path().join("menu.xyz"));
    escape(&mut h);
    app_mut(&mut h).general.finish_job();
    h.run_steps(3);
    assert!(!status(&h).contains("can't be read"), "it was opened anyway");
}

#[test]
fn files_chosen_together_are_read_in_turn_and_later_ones_take_over() {
    let dir = tempfile::tempdir().unwrap();
    let [a, b, c] = ["a.xyz", "b.xyz", "c.xyz"].map(|name| dir.path().join(name));
    let (mut h, _) = window();
    pretend_job(&mut h, general::JobKind::Speaking);
    for path in [&a, &b, &b] {
        ask_to_read(&mut h, path);
    }
    assert_eq!(app(&h).asked.files, [a, b.clone()]);
    // The first has been opened and is being read.
    app_mut(&mut h).asked.files.pop_front();
    app_mut(&mut h).asked.take_over = false;
    let first = pretend_job(&mut h, general::JobKind::Speaking);
    h.run_steps(3);
    assert!(!first.stopped(), "the second waits for the first to finish");
    assert_eq!(app(&h).asked.files, [b]);
    later(&mut h);
    ask_to_read(&mut h, &c);
    assert!(first.stopped());
    assert_eq!(app(&h).asked.files, [c]);
}

#[test]
fn voices_that_failed_are_looked_for_again_when_a_file_is_to_be_read() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _) = window();
    let provider = app(&h).settings.provider;
    app_mut(&mut h).general.voices.insert(provider, Loadable::Failed);
    let request = Request { path: dir.path().join("menu.xyz"), read: true };
    app_mut(&mut h).file_asked_for(request, Instant::now());
    assert!(app(&h).finding_voices());
}

#[test]
fn a_file_opened_from_outside_is_not_read_aloud() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.md");
    std::fs::write(&path, "Some plain words.").unwrap();
    let (mut h, _) = window();
    app(&h).reporter().open_file(Request { path, read: false });
    wait_for_status(&mut h, "notes.md is ready to read aloud: 3 words");
    assert!(app(&h).general.job.is_none());
}
