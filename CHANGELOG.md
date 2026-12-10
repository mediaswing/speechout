# Changelog

All notable changes to Common Speech Output are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [5.9.0] - 2026-12-10

### Added

- **Web Reader**, a new choice in **What to read**: type or paste the address of
  a web page, such as a news article, to read it aloud or save it as MP3. Only
  the article is read, headline first, as a browser's reader view finds it;
  menus, adverts, cookie notices, links to other stories and the newsletter and
  Google News promotions some papers put among the paragraphs are left out. Saved
  files are named after the headline. A page that can't be read, because the
  website can't be reached, refuses the app, needs a subscription or sign-in,
  or has no article, is explained in a message box as well as the status bar.

## [5.8.0] - 2026-12-08

### Added

- Reads PowerPoint presentations (PPTX) aloud: the text of each slide, in the
  order the slides are shown, including tables. Hidden slides, and the slide
  numbers, dates and footers repeated on every slide, aren't read.
- Reads OpenDocument text documents (ODT), as LibreOffice Writer saves them,
  including lists and tables. Footnotes, comments, text the author hid and
  words deleted with tracked changes aren't read.
- Reads Excel workbooks (XLSX) aloud as CSV files are read: a sentence for each
  row, with dates, amounts of money and percentages said as Excel shows them.
  Each sheet is read in the order of the tabs and, when there is more than
  one, saved as an MP3 file of its own. Hidden sheets, rows and columns aren't
  read.
- Reads OpenDocument spreadsheets (ODS), as LibreOffice Calc saves them, in the
  same way as Excel workbooks.

### Security

- Updated `serde_json` to 1.0.157, which fixes a stack overflow when reading
  JSON from an untrusted source, such as a cloud voice's reply
  (RUSTSEC-2026-0650), and a skipped check in `RawValue` (RUSTSEC-2026-0649).

## [5.6.0] - 2026-12-05

### Added

- A download for Ubuntu on Arm (`speechout-<version>-ubuntu-arm64.deb`), built
  and tested on Arm, beside the one for x64 PCs.
- The app's buttons, labels, messages and errors can be in other languages. It
  follows the computer's language when there is a translation for it, and the
  new **Language** setting on the Settings tab can choose another.
- A Welsh (Cymraeg) translation is built in. It is a first draft, still to be
  checked by a fluent Welsh speaker.
- Anyone can add a language: **Save a template for a new translation** on the
  Settings tab saves every English text in an XML file to translate, and a
  translation saved in the `translations` folder beside the settings appears in
  the **Language** list. A file for Welsh takes the place of the built-in one.

### Changed

- On Windows, HEIC photos are always decoded by the libheif built into the app.
  Windows' own codecs, and the Microsoft Store add-ons they needed, are no
  longer used. Building on Windows now needs libheif from vcpkg, and the
  `bundled-heif` feature has gone.

## [5.5.0] - 2026-12-05

### Added

- Reads EPUB ebooks aloud. The chapters are read in the book's order, leaving
  out the parts a book marks as outside it, such as pop-up notes. Books
  protected with DRM can't be read, and the app says so.
- Saving an EPUB book as MP3 writes one file for each chapter, found from the
  book's table of contents and named after it, such as
  `Old Man 02 - The Old Man and the Sea.mp3`. The files are tagged with the
  book as the album and the chapter number as the track number.

### Changed

- On the Wordlist and Settings tabs, a dropdown and the button that acts on it
  share a line: **Wordlist to remove** with **Remove this wordlist**, and
  **Image description model** with **Refresh the list of models**. With very
  large text the button goes underneath, and the focus stays where it was.
- Each start of the app begins a new debug log, and only the three most recent
  are kept: `commonspeech.log` for this run, then `commonspeech.log.1` and
  `commonspeech.log.2`. Moving the log to another folder begins a new log there;
  moving it back carries on with this run's log.

### Fixed

- Pressing Read Aloud or Save as MP3 while a file or image is still being
  opened or described no longer fails with the error sound. It now waits and
  goes ahead when the file is ready; Escape cancels it. If something else is
  already being read or saved, it says so straight away.
- Quitting the app stops the Ollama server it started to describe an image.
  The server used to keep running, so macOS still counted the app as open: its
  icon stayed in the Dock and Finder wouldn't move it to the Bin.

## [5.3.0] - 2026-12-03

### Added

- The Audio Player plays and transcribes WMA (Windows Media Audio) files, as
  saved by voice recorders such as Olympus ones. The decoder is built into the
  app, so nothing needs installing; it is under the LGPL 2.1.
- A zip of audio files opened in the Audio Player is a playlist: its tracks
  play in order, Previous and Next (Ctrl+B and Ctrl+F) move between them, and
  each that is speech is transcribed under its name.

## [5.2.0] - 2026-12-02

### Added

- Sounds for a successful action, a failed action, and a dialog box opening.
  They can be turned off on the Settings tab.
- JPEG XL (.jxl) photos can be described, and say where they were taken.

### Fixed

- An image claiming to be enormous is refused, rather than closing the app.
