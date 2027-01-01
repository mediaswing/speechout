# Changelog

## [6.3.2] - 2027-01-01

### Added

- Right-click a document or photo and choose "Read aloud with Common Speech Output" to
  have it read. On Windows 11 it is under "Show more options". On a Mac it is under
  Services or Quick Actions, and on Ubuntu it is on the menu in Files. If the app is
  already open, the file is read in that window, in place of anything being read aloud or
  played.
- `speechout --read FILE` does the same from a terminal, and `speechout FILE` opens a file
  without reading it. On Ubuntu, the app is also listed under "Open With".
- Other files of plain text, such as Markdown and source code, can be read.

### Security

- On Linux, the zbus library, which connects the app to screen readers, is updated for
  [RUSTSEC-2026-0752](https://rustsec.org/advisories/RUSTSEC-2026-0752), a fault that
  could stop a program answering others on the same computer.

## [6.2.5] - 2026-12-31

### Changed

- The "Classroom safe" wordlist covers many more words, including plurals, other forms
  of the words it had, and slurs. An installed copy is updated, and stays on or off,
  unless it was changed.

### Fixed

- A wordlist that is turned on but damaged now stops reading and saving with a message,
  rather than being ignored. It is listed on the Wordlist tab, so it can be removed.
- Closing the app while it saves speech, transcribes or downloads the speech recognition
  model no longer leaves unfinished files behind.
- Stopping while the last piece of speech is being made no longer saves the file anyway.
- A wordlist's checkbox goes back if turning it on or off can't be saved.
- Pausing just as reading or playing starts is no longer missed.
- A spreadsheet with a sheet too large to read says so, rather than leaving the sheet out.
- A CSV file is read correctly when its first line has quotation marks inside a cell.
- Whole amounts, such as a total of 3, are said with their currency when the table has a
  currency column.
- Words either side of some line breaks and tabs in DOCX files are no longer joined.
- A debug log is moved aside when it reaches 5 MB, as SECURITY.md says.

### Security

- On Linux, a malformed message from another program on the same computer can no longer
  cut the app off from D-Bus, which could stop screen readers working with it, or use up
  its memory. The zbus and zvariant libraries are updated for
  [RUSTSEC-2026-0724](https://rustsec.org/advisories/RUSTSEC-2026-0724),
  [RUSTSEC-2026-0740](https://rustsec.org/advisories/RUSTSEC-2026-0740) and
  [RUSTSEC-2026-0741](https://rustsec.org/advisories/RUSTSEC-2026-0741).
