# Changelog

All notable changes to Common Speech Output are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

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
