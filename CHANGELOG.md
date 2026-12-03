# Changelog

All notable changes to Common Speech Output are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Changed

- Each start of the app begins a new debug log, and only the three most recent
  are kept: `commonspeech.log` for this run, then `commonspeech.log.1` and
  `commonspeech.log.2`. Moving the log to another folder begins a new log there.

### Fixed

- Pressing Read Aloud or Save as MP3 while a file or image is still being
  opened or described no longer fails with the error sound. It now waits and
  goes ahead when the file is ready; Escape cancels it.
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
