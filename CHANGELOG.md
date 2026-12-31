# Changelog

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
