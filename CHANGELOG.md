# Changelog

All notable changes to Common Speech Output are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [6.1.0] - 2026-12-25

### Removed

- The box on the General tab that showed the text of a file or web page, or the
  description of a photo, before wordlists were applied. Wordlists that are turned
  on still apply to everything read aloud or saved.

## [6.0.0] - 2026-12-25

### Added

- A Describe Video tab, below Audio Player, describes MP4 and MOV videos with the
  local AI system and saves an audio description: an MP3 as long as the video, with
  each description spoken at its moment. It can also save a copy of the video with the
  description mixed with its sound as an extra audio track, if they are the same
  length. It needs ffmpeg.
- A download for Macs with Apple Silicon.

## [5.9.0] - 2026-12-23

### Added

- Web Reader, under **What to read** on the General tab, reads news articles
  aloud from their web address, or saves them as MP3. The article is picked
  out from the menus and adverts around it.

### Fixed

- The speech recognition model can be downloaded on slow connections. The
  download was given up after a minute, however well it was going.
- The last tenth of a second or so of the sound is no longer missing from
  saved MP3s.
- Tables with the same amount in every row but different currencies are read
  with each row's own currency, not the first row's.
- Excel's built-in formats for lengths of time are read properly: 36 hours is
  no longer read as 12:00, and minutes and seconds aren't read as hours and
  minutes.
- Very small numbers that Excel shows as powers of ten are no longer read as
  0.00.
- Choosing a kind of file that can't be read or played no longer leaves the
  previous file to be read aloud, saved or played instead.
- PowerPoint line breaks no longer run the words either side together.
- Text boxes in Word documents are read once, not twice, and hyphens that
  don't break across lines are read.
- Long Chinese and Japanese text is split between sentences, not within them.
- CSV files that start with a blank line, or whose first line has separators
  inside quotes, are split into columns properly.
- When the local AI system answers with an error, the app says so, instead of
  saying it has no models.
- Saved MP3s can be read by whoever other new files can on macOS and Linux,
  not only by the person who saved them.
- A wordlist file that was cut short can no longer be imported as if it were
  complete, and a wordlist can replace a word differently on its own and
  inside other words.
- Line breaks in some EPUB books no longer run the words either side together.
- The UK place names wordlist says Slough to rhyme with "plough", including in
  the copy already installed.
- Messages about audio that can't be played and about the local AI address, and
  the name given to a book's opening pages, can be translated.
- When a system voice can't speak, the reason is given, not "broken pipe".
- Voices found with an API key that has since been replaced are ignored.

## [5.8.0] - 2026-12-23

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
