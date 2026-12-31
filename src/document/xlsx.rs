//! Excel workbooks (XLSX): each sheet's cells, read as `crate::table` reads a
//! CSV file. Numbers are written as Excel shows them, so dates are dates,
//! amounts keep their currency and decimal places, and percentages are
//! percentages. Hidden sheets, rows and columns aren't read.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use anyhow::{Context, bail};
use quick_xml::events::Event;

use super::{Chapter, Document, Parts, attribute, epub_resolve, relationships, xml_entity};
use crate::i18n::t;

/// The most a workbook's parts may unpack to, all together.
const MAX_XLSX_XML_BYTES: u64 = 256 * 1024 * 1024;
/// Excel's own limit, column XFD, and LibreOffice's.
pub(super) const MAX_COLUMNS: usize = 16_384;
/// The most cells a sheet may have once its gaps are filled in, so a sparse
/// sheet can't fill the memory. Far more than anyone would listen to.
pub(super) const MAX_CELLS: usize = 5_000_000;
/// The most text a workbook's cells may hold, all together, counting a
/// string again for each cell that shows it, so a long string shown in many
/// cells can't fill the memory.
pub(super) const MAX_TEXT_BYTES: usize = 256 * 1024 * 1024;

/// Why a sheet couldn't be read.
#[derive(Debug)]
pub(super) enum Problem {
    Damaged(anyhow::Error),
    /// More cells, or more text in them, than the limits allow.
    TooLarge,
}

impl<E: Into<anyhow::Error>> From<E> for Problem {
    fn from(e: E) -> Self {
        Problem::Damaged(e.into())
    }
}

/// Adds `bytes` more text to what the workbook's cells hold so far.
pub(super) fn count_text(total: &mut usize, bytes: usize) -> Result<(), Problem> {
    *total = total.saturating_add(bytes);
    if *total > MAX_TEXT_BYTES { Err(Problem::TooLarge) } else { Ok(()) }
}

/// Each visible sheet as a table read aloud, as [`workbook`] reads them.
pub(super) fn read(path: &Path) -> anyhow::Result<Document> {
    let file = std::fs::File::open(path).context(t("the file could not be opened"))?;
    let archive = zip::ZipArchive::new(file).context(t("this XLSX file is damaged"))?;
    let mut xlsx = Parts {
        archive,
        budget: MAX_XLSX_XML_BYTES,
        damaged: t("this XLSX file is damaged"),
        too_large: t("this XLSX file is too large to read"),
    };
    const WORKBOOK: &str = "xl/workbook.xml";
    let workbook_xml = xlsx.part(WORKBOOK)?.context(t("this XLSX file has no sheets in it"))?;
    let rels = xlsx.part("xl/_rels/workbook.xml.rels")?.context(t("this XLSX file has no sheets in it"))?;
    let targets = relationships(&rels).context(xlsx.damaged)?;
    let (sheets, date1904) = sheets(&workbook_xml).context(xlsx.damaged)?;
    let shared = match xlsx.part("xl/sharedStrings.xml")? {
        Some(xml) => shared_strings(&xml).context(xlsx.damaged)?,
        None => Vec::new(),
    };
    let formats = match xlsx.part("xl/styles.xml")? {
        Some(xml) => formats(&xml).context(xlsx.damaged)?,
        None => Vec::new(),
    };
    let book = Book { shared, formats, date1904 };
    let mut tables = Vec::new();
    let mut text_bytes = 0;
    for sheet in sheets.iter().filter(|s| !s.hidden) {
        let Some((name, _)) = targets.get(&sheet.rel_id).and_then(|target| epub_resolve(WORKBOOK, target)) else {
            log::warn!("XLSX sheet {} has no part", sheet.name);
            continue;
        };
        let Some(xml) = xlsx.part(&name)? else {
            log::warn!("XLSX sheet {name} is missing");
            continue;
        };
        let rows = match sheet_rows(&xml, &book, &mut text_bytes) {
            Ok(rows) => rows,
            Err(Problem::TooLarge) => bail!(xlsx.too_large),
            Err(Problem::Damaged(e)) => return Err(e.context(xlsx.damaged)),
        };
        let Some(rows) = fill_gaps(rows) else { bail!(xlsx.too_large) };
        tables.push((sheet.name.clone(), rows));
    }
    workbook(tables)
}

/// Each sheet, as its name and its rows, as a table read aloud. With more
/// than one sheet that has anything in it, each starts with its name and is a
/// chapter of its own. A sheet too large to read is an error, as nobody would
/// know that it had been left out.
pub(super) fn workbook(sheets: Vec<(String, Vec<Vec<String>>)>) -> anyhow::Result<Document> {
    let mut tables = Vec::new();
    for (title, rows) in sheets {
        // A sheet with nothing in it, or a chart, isn't read.
        if rows.iter().flatten().all(|cell| cell.trim().is_empty()) {
            continue;
        }
        let text = crate::table::speakable_rows(rows)?;
        tables.push(Chapter { title, text });
    }
    if tables.len() < 2 {
        return Ok(Document::plain(tables.pop().map(|t| t.text).unwrap_or_default()));
    }
    for table in &mut tables {
        // "Notes." is said as it is, but "Notes" is followed by a full stop.
        let stop = if table.title.ends_with(['.', '!', '?', ':']) { "" } else { "." };
        table.text = format!("{}{stop}\n{}", table.title, table.text);
    }
    let text = tables.iter().map(|t| t.text.as_str()).collect::<Vec<_>>().join("\n\n");
    Ok(Document { text, chapters: tables })
}

struct Sheet {
    name: String,
    /// The relationship that says which part holds it.
    rel_id: String,
    hidden: bool,
}

/// The workbook's sheets in the order of their tabs, and whether its dates
/// count from 1904, as older Mac workbooks' do.
fn sheets(xml: &str) -> anyhow::Result<(Vec<Sheet>, bool)> {
    let mut reader = quick_xml::Reader::from_str(xml);
    let mut sheets = Vec::new();
    let mut date1904 = false;
    loop {
        match reader.read_event()? {
            Event::DocType(_) => bail!("a DOCTYPE in an Office file"),
            Event::Start(e) | Event::Empty(e) => match e.local_name().as_ref() {
                "workbookPr" => date1904 = attribute(&e, "date1904").is_some_and(|v| is_true(&v)),
                "sheet" => {
                    if let (Some(name), Some(rel_id)) = (attribute(&e, "name"), attribute(&e, "id")) {
                        // "hidden", or "veryHidden", which only a macro can show.
                        let hidden = attribute(&e, "state").is_some_and(|s| s != "visible");
                        sheets.push(Sheet { name, rel_id, hidden });
                    }
                }
                _ => {}
            },
            Event::Eof => return Ok((sheets, date1904)),
            _ => {}
        }
    }
}

fn is_true(value: &str) -> bool {
    value == "1" || value == "true"
}

/// The workbook's strings, which cells refer to by number. Phonetic guides
/// to Japanese text aren't read.
fn shared_strings(xml: &str) -> anyhow::Result<Vec<String>> {
    let mut reader = quick_xml::Reader::from_str(xml);
    let mut strings = Vec::new();
    let mut text = RichText::default();
    loop {
        let event = reader.read_event()?;
        match &event {
            Event::DocType(_) => bail!("a DOCTYPE in an Office file"),
            Event::Start(e) if e.local_name().as_ref() == "si" => text = RichText::default(),
            Event::End(e) if e.local_name().as_ref() == "si" => strings.push(unescape(&text.text)),
            Event::Empty(e) if e.local_name().as_ref() == "si" => strings.push(String::new()),
            Event::Eof => return Ok(strings),
            _ => text.read(&event),
        }
    }
}

/// The text of a string that may be in runs of different styles: what is in
/// its `t` elements, other than those in a phonetic guide (`rPh`).
#[derive(Default)]
struct RichText {
    text: String,
    in_text: bool,
    in_phonetic: bool,
}

impl RichText {
    fn read(&mut self, event: &Event) {
        match event {
            Event::Start(e) => match e.local_name().as_ref() {
                "t" => self.in_text = !self.in_phonetic,
                "rPh" => self.in_phonetic = true,
                _ => {}
            },
            Event::End(e) => match e.local_name().as_ref() {
                "t" => self.in_text = false,
                "rPh" => self.in_phonetic = false,
                _ => {}
            },
            Event::Text(t) if self.in_text => self.text.push_str(&t.xml10_content()),
            Event::GeneralRef(r) if self.in_text => self.text.extend(xml_entity(r)),
            _ => {}
        }
    }
}

/// Office writes characters XML can't hold, such as a carriage return, as
/// `_x000D_`.
fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("_x") {
        out.push_str(&rest[..at]);
        let escaped = rest.get(at + 2..at + 7).filter(|s| s.ends_with('_')).and_then(|s| {
            let code = u32::from_str_radix(&s[..4], 16).ok()?;
            // `_x005F_` is an underscore, so `_x005F_x000D_` stays as it was written.
            Some(char::from_u32(code).unwrap_or('\u{fffd}'))
        });
        match escaped {
            Some(c) => {
                out.push(c);
                rest = &rest[at + 7..];
            }
            None => {
                out.push_str("_x");
                rest = &rest[at + 2..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// How a cell's number is shown.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Format {
    /// As short as it can be, as Excel's General format is.
    General,
    Date {
        time: bool,
    },
    Time,
    /// Minutes and seconds past the hour, as `mm:ss` shows them.
    Minutes,
    /// Hours, minutes or seconds that don't wrap at a day, as `[h]:mm` shows them.
    Duration,
    Number {
        decimals: usize,
        percent: bool,
        symbol: Option<char>,
    },
    /// A power of ten, such as 1.20E-06, with this many decimal places.
    Scientific {
        decimals: usize,
    },
}

/// The format of each cell style, numbered as cells' `s` attributes number
/// them.
fn formats(xml: &str) -> anyhow::Result<Vec<Format>> {
    let mut reader = quick_xml::Reader::from_str(xml);
    let mut codes: HashMap<u32, String> = HashMap::new();
    let mut styles = Vec::new();
    // Conditional formatting has formats of its own, in `dxfs`, whose
    // numbers can be the same as those of the cells' formats in `numFmts`.
    let (mut in_formats, mut in_cell_styles) = (false, false);
    loop {
        match reader.read_event()? {
            Event::DocType(_) => bail!("a DOCTYPE in an Office file"),
            Event::Start(e) if e.local_name().as_ref() == "numFmts" => in_formats = true,
            Event::Start(e) if e.local_name().as_ref() == "cellXfs" => in_cell_styles = true,
            Event::Start(e) | Event::Empty(e) => match e.local_name().as_ref() {
                "numFmt" if in_formats => {
                    if let (Some(id), Some(code)) = (attribute(&e, "numFmtId"), attribute(&e, "formatCode")) {
                        codes.extend(id.parse().ok().map(|id| (id, code)));
                    }
                }
                "xf" if in_cell_styles => {
                    styles.push(attribute(&e, "numFmtId").and_then(|id| id.parse::<u32>().ok()).unwrap_or(0));
                }
                _ => {}
            },
            Event::End(e) if e.local_name().as_ref() == "numFmts" => in_formats = false,
            Event::End(e) if e.local_name().as_ref() == "cellXfs" => in_cell_styles = false,
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(styles
        .into_iter()
        .map(|id| match codes.get(&id) {
            Some(code) => format_of(code),
            None => format_of(built_in_format(id)),
        })
        .collect())
}

/// The formats every workbook has without saying so.
fn built_in_format(id: u32) -> &'static str {
    match id {
        1 => "0",
        2 => "0.00",
        3 | 37 | 38 => "#,##0",
        4 | 39 | 40 => "#,##0.00",
        9 => "0%",
        10 => "0.00%",
        14 => "yyyy-mm-dd",
        15..=17 => "d-mmm-yy",
        18..=21 => "h:mm",
        45 | 47 => "mm:ss",
        46 => "[h]:mm:ss",
        22 => "yyyy-mm-dd h:mm",
        _ => "General",
    }
}

/// What a format code such as `"£"#,##0.00`, `dd/mm/yyyy` or `0.0%` shows.
/// Only the first section, for positive numbers, is looked at.
fn format_of(code: &str) -> Format {
    // The code with any text in quotes or square brackets left out, and the
    // currency symbol, wherever it is.
    let mut plain = String::new();
    let mut symbol = None;
    let mut elapsed = false;
    let mut chars = code.chars();
    while let Some(c) = chars.next() {
        match c {
            ';' => break,
            '"' => {
                for c in chars.by_ref().take_while(|&c| c != '"') {
                    symbol = symbol.or(currency(c));
                }
            }
            '[' => {
                // `[$£-809]` is a currency and the language it is shown in,
                // and `[h]` hours that go on past a day.
                let inside: String = chars.by_ref().take_while(|&c| c != ']').collect();
                symbol = symbol.or(inside.strip_prefix('$').and_then(|s| s.chars().next()).and_then(currency));
                let lower = inside.to_ascii_lowercase();
                elapsed |= !lower.is_empty() && lower.chars().all(|c| matches!(c, 'h' | 'm' | 's'));
            }
            '\\' => symbol = symbol.or(chars.next().and_then(currency)),
            c => {
                symbol = symbol.or(currency(c));
                plain.push(c.to_ascii_lowercase());
            }
        }
    }
    if plain.contains("general") || code.trim() == "@" {
        return Format::General;
    }
    if plain.contains(['y', 'd']) {
        return Format::Date { time: plain.contains(['h', 's']) };
    }
    if elapsed {
        return Format::Duration;
    }
    if plain.contains('h') {
        return Format::Time;
    }
    if plain.contains('s') {
        return if plain.contains('m') { Format::Minutes } else { Format::Time };
    }
    // `mmm` alone is a month: with no hours or seconds it can't be minutes.
    if plain.contains('m') && !plain.contains(['0', '#', '?']) {
        return Format::Date { time: false };
    }
    // Fractions and numbers that aren't shown at all.
    if plain.contains('/') || !plain.contains(['0', '#', '?']) {
        return Format::General;
    }
    let decimals =
        plain.split_once('.').map_or(0, |(_, after)| after.chars().take_while(|c| "0#?".contains(*c)).count());
    if plain.contains("e+") || plain.contains("e-") {
        return Format::Scientific { decimals };
    }
    Format::Number { decimals, percent: plain.contains('%'), symbol }
}

/// The currency symbols `crate::table` says the names of.
fn currency(c: char) -> Option<char> {
    ['£', '$', '€'].contains(&c).then_some(c)
}

/// What the cells need to be shown as Excel shows them.
struct Book {
    shared: Vec<String>,
    formats: Vec<Format>,
    date1904: bool,
}

/// The rows of a sheet that aren't hidden, each the cells that have something
/// in them, with the column each is in. Columns count from 0.
fn sheet_rows(xml: &str, book: &Book, text_bytes: &mut usize) -> Result<Vec<Vec<(usize, String)>>, Problem> {
    struct Cell {
        column: usize,
        kind: String,
        style: usize,
        value: String,
        in_value: bool,
        inline: Option<RichText>,
    }
    let mut reader = quick_xml::Reader::from_str(xml);
    let mut rows = Vec::new();
    let mut hidden_columns: Vec<(usize, usize)> = Vec::new();
    let mut row: Option<Vec<(usize, String)>> = None;
    let mut row_hidden = false;
    let mut next_column = 0;
    let mut cell: Option<Cell> = None;
    loop {
        let event = reader.read_event()?;
        match &event {
            Event::DocType(_) => return Err(anyhow::anyhow!("a DOCTYPE in an Office file").into()),
            Event::Start(e) | Event::Empty(e) if e.local_name().as_ref() == "col" => {
                if attribute(e, "hidden").is_some_and(|v| is_true(&v)) {
                    let number = |name| attribute(e, name).and_then(|n| n.parse::<usize>().ok());
                    if let (Some(min), Some(max)) = (number("min"), number("max")) {
                        hidden_columns.push((min.saturating_sub(1), max.saturating_sub(1)));
                    }
                }
            }
            Event::Start(e) if e.local_name().as_ref() == "row" => {
                row = Some(Vec::new());
                row_hidden = attribute(e, "hidden").is_some_and(|v| is_true(&v));
                next_column = 0;
            }
            Event::End(e) if e.local_name().as_ref() == "row" => {
                if let Some(row) = row.take().filter(|_| !row_hidden) {
                    rows.push(row);
                }
            }
            Event::Start(e) | Event::Empty(e) if e.local_name().as_ref() == "c" => {
                let column = match attribute(e, "r") {
                    Some(r) => column_of(&r).context("a cell outside the sheet")?,
                    None => next_column,
                };
                if column >= MAX_COLUMNS {
                    return Err(anyhow::anyhow!("a cell outside the sheet").into());
                }
                next_column = column + 1;
                if matches!(event, Event::Start(_)) {
                    cell = Some(Cell {
                        column,
                        kind: attribute(e, "t").unwrap_or_default(),
                        style: attribute(e, "s").and_then(|s| s.parse().ok()).unwrap_or(0),
                        value: String::new(),
                        in_value: false,
                        inline: None,
                    });
                }
            }
            Event::End(e) if e.local_name().as_ref() == "c" => {
                let Some(c) = cell.take() else { continue };
                let text = match c.inline {
                    Some(inline) => unescape(&inline.text),
                    None => cell_text(&c.kind, &c.value, c.style, book),
                };
                let hidden = hidden_columns.iter().any(|&(min, max)| (min..=max).contains(&c.column));
                if let Some(row) = row.as_mut().filter(|_| !text.trim().is_empty() && !hidden) {
                    count_text(text_bytes, text.len())?;
                    row.push((c.column, text));
                }
            }
            Event::Eof => return Ok(rows),
            _ => {
                let Some(c) = cell.as_mut() else { continue };
                match &event {
                    Event::Start(e) if e.local_name().as_ref() == "v" => c.in_value = true,
                    Event::End(e) if e.local_name().as_ref() == "v" => c.in_value = false,
                    Event::Start(e) if e.local_name().as_ref() == "is" => c.inline = Some(RichText::default()),
                    Event::Text(t) if c.in_value => c.value.push_str(&t.xml10_content()),
                    Event::GeneralRef(r) if c.in_value => c.value.extend(xml_entity(r)),
                    _ => {
                        if let Some(inline) = c.inline.as_mut() {
                            inline.read(&event);
                        }
                    }
                }
            }
        }
    }
}

/// The column a cell reference such as `B7` is in: 1 for B.
fn column_of(reference: &str) -> Option<usize> {
    let letters = reference.bytes().take_while(u8::is_ascii_alphabetic);
    let mut column = 0usize;
    let mut any = false;
    for letter in letters {
        column = column.checked_mul(26)?.checked_add(usize::from(letter.to_ascii_uppercase() - b'A' + 1))?;
        any = true;
    }
    any.then(|| column - 1)
}

/// What a cell shows, from its type, its value and its style.
fn cell_text(kind: &str, value: &str, style: usize, book: &Book) -> String {
    match kind {
        "s" => value.trim().parse::<usize>().ok().and_then(|i| book.shared.get(i)).cloned().unwrap_or_default(),
        "b" => if value.trim() == "1" { "TRUE" } else { "FALSE" }.to_owned(),
        // A formula's text, an error such as #DIV/0!, or an ISO 8601 date.
        "str" | "e" => value.to_owned(),
        // A date at midnight is just a date.
        "d" => value.strip_suffix("T00:00:00").or_else(|| value.strip_suffix("T00:00:00Z")).unwrap_or(value).to_owned(),
        _ => match value.trim().parse::<f64>() {
            Ok(number) if number.is_finite() => {
                show_number(number, book.formats.get(style).copied().unwrap_or(Format::General), book.date1904)
            }
            _ => value.to_owned(),
        },
    }
}

/// A number as its format shows it, in a way `crate::table` understands:
/// dates as 2026-01-31, and amounts as -£950.00.
pub(super) fn show_number(number: f64, format: Format, date1904: bool) -> String {
    match format {
        Format::General => general(number),
        Format::Date { time } => match date_time(number, date1904) {
            Some((date, clock)) if time && clock != "00:00" => format!("{date} {clock}"),
            Some((date, _)) => date,
            None => general(number),
        },
        Format::Time => match date_time(number.rem_euclid(1.0), false) {
            Some((_, clock)) => clock,
            None => general(number),
        },
        Format::Minutes => {
            let seconds = (number.rem_euclid(1.0) * 86_400.0).round() as u64;
            format!("{:02}:{:02}", seconds / 60 % 60, seconds % 60)
        }
        // Written out in full, as "E-06" makes no sense when heard, but with
        // only the digits Excel shows.
        Format::Scientific { decimals } => match format!("{number:.decimals$e}").parse::<f64>() {
            Ok(shown) if shown != 0.0 => format!("{shown}"),
            _ => general(number),
        },
        Format::Duration => duration(number * 86_400.0).unwrap_or_else(|| general(number)),
        Format::Number { decimals, percent, symbol } => {
            let shown = round_half_away(if percent { number * 100.0 } else { number }, decimals);
            let sign = if shown < 0.0 { "-" } else { "" };
            let symbol = symbol.map(String::from).unwrap_or_default();
            let percent = if percent { "%" } else { "" };
            format!("{sign}{symbol}{:.decimals$}{percent}", shown.abs())
        }
    }
}

/// A number with no more decimal places than it needs, rounded as Excel
/// rounds what it shows, so 0.1 + 0.2 is 0.3.
fn general(number: f64) -> String {
    // -0, from a formula such as =-A1, is shown as 0.
    if number == 0.0 {
        return "0".to_owned();
    }
    if number.abs() >= 1e15 {
        return format!("{number}");
    }
    let places = (14 - number.abs().log10().floor() as i32).clamp(0, 15) as usize;
    let text = format!("{number:.places$}");
    let text = if text.contains('.') { text.trim_end_matches('0').trim_end_matches('.') } else { &text };
    if text == "-0" { "0".to_owned() } else { text.to_owned() }
}

/// Rounds to `decimals` places as Excel does, with a half rounded away from
/// zero, so 0.125 is 0.13. The number is first taken to the 15 significant
/// digits Excel keeps, so 1.005, which is stored as 1.00499999…, is 1.01.
fn round_half_away(number: f64, decimals: usize) -> f64 {
    let kept: f64 = format!("{number:.14e}").parse().unwrap_or(number);
    let scale = 10f64.powi(decimals.min(15) as i32);
    // A nudge of a few units in the last place makes a half that was stored a
    // little under itself a half again.
    let rounded = (kept * scale * (1.0 + 4.0 * f64::EPSILON)).round() / scale;
    // A negative number that rounds to nothing is shown as 0, not -0.
    if rounded == 0.0 { 0.0 } else { rounded }
}

/// A length of time in seconds as hours and minutes that go on past a day,
/// such as 36:00. `None` if it is negative or too long to be one.
pub(super) fn duration(seconds: f64) -> Option<String> {
    if !(0.0..1e12).contains(&seconds) {
        return None;
    }
    // Seconds aren't said, as a clock that shows only minutes doesn't show them.
    let minutes = seconds.round() as u64 / 60;
    Some(format!("{}:{:02}", minutes / 60, minutes % 60))
}

/// A date serial number, the days since the end of 1899 with the time of day
/// as a fraction, as an ISO 8601 date and a 24-hour clock time.
fn date_time(serial: f64, date1904: bool) -> Option<(String, String)> {
    // Up to the end of 9999, as far as Excel goes.
    if !(0.0..2_958_466.0).contains(&serial) {
        return None;
    }
    let mut days = serial.floor() as i64;
    let mut seconds = ((serial - serial.floor()) * 86_400.0).round() as i64;
    if seconds == 86_400 {
        days += 1;
        seconds = 0;
    }
    // Excel counts 29 February 1900, which there wasn't, so days before it
    // are one out; 1904 workbooks count from 1 January 1904.
    let from_1970 = if date1904 {
        days - 24_107
    } else if days < 60 {
        days - 25_568
    } else {
        days - 25_569
    };
    let (year, month, day) = civil_from_days(from_1970);
    Some((format!("{year:04}-{month:02}-{day:02}"), format!("{:02}:{:02}", seconds / 3600, seconds % 3600 / 60)))
}

/// The year, month and day that is `days` days after 1 January 1970, by
/// Howard Hinnant's algorithm.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// The rows with an empty cell for each gap, and the columns with nothing in
/// them left out. `None` if that would be more than [`MAX_CELLS`].
pub(super) fn fill_gaps(rows: Vec<Vec<(usize, String)>>) -> Option<Vec<Vec<String>>> {
    let used: BTreeSet<usize> = rows.iter().flatten().map(|(column, _)| *column).collect();
    if rows.len().checked_mul(used.len())? > MAX_CELLS {
        return None;
    }
    let index: HashMap<usize, usize> = used.iter().enumerate().map(|(i, column)| (*column, i)).collect();
    Some(
        rows.into_iter()
            .map(|cells| {
                let mut row = vec![String::new(); used.len()];
                for (column, text) in cells {
                    row[index[&column]] = text;
                }
                row
            })
            .collect(),
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::document::{FileKind, read, read_text};
    use std::io::Write;

    #[test]
    fn a_sheet_too_large_to_read_is_an_error_but_an_empty_one_is_left_out() {
        let small = || vec![vec!["Name".to_owned(), "Age".to_owned()], vec!["Al".to_owned(), "3".to_owned()]];
        let blank = vec![vec![" ".to_owned()], Vec::new()];
        let read = workbook(vec![("Blank".to_owned(), blank), ("Small".to_owned(), small())]).unwrap();
        assert!(read.text.contains("name Al and age 3") && read.chapters.is_empty(), "{}", read.text);
        // Each row's sentence repeats the column's very long name.
        let mut big = vec![vec!["n".repeat(8_000_000), "b".to_owned()]];
        big.extend((0..40).map(|i| vec![format!("r{i}"), "x".to_owned()]));
        big.iter_mut().for_each(|row| row.reverse());
        let error = workbook(vec![("Big".to_owned(), big), ("Small".to_owned(), small())]).err().unwrap();
        assert!(error.to_string().contains("too large"), "{error}");
    }

    /// A small XLSX file holding `sheets`, as (name, state, sheet XML), with
    /// the shared strings and styles given.
    pub(crate) fn xlsx(path: &Path, sheets: &[(&str, &str, &str)], shared: &str, styles: &str) {
        let entries: String = sheets
            .iter()
            .enumerate()
            .map(|(i, (name, state, _))| {
                format!(r#"<sheet name="{name}" sheetId="{}" state="{state}" r:id="rId{i}"/>"#, i + 1)
            })
            .collect();
        let rels: String = (0..sheets.len())
            .map(|i| format!(r#"<Relationship Id="rId{i}" Type="worksheet" Target="worksheets/sheet{i}.xml"/>"#))
            .collect();
        let workbook = format!(
            r#"<?xml version="1.0"?><workbook xmlns="main" xmlns:r="r"><workbookPr/><sheets>{entries}</sheets></workbook>"#
        );
        let rels = format!(r#"<?xml version="1.0"?><Relationships xmlns="rels">{rels}</Relationships>"#);
        let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        let mut parts = vec![
            ("xl/workbook.xml".to_owned(), workbook),
            ("xl/_rels/workbook.xml.rels".to_owned(), rels),
            ("xl/sharedStrings.xml".to_owned(), format!(r#"<sst xmlns="main">{shared}</sst>"#)),
            ("xl/styles.xml".to_owned(), format!(r#"<styleSheet xmlns="main">{styles}</styleSheet>"#)),
        ];
        for (i, (_, _, data)) in sheets.iter().enumerate() {
            parts.push((
                format!("xl/worksheets/sheet{i}.xml"),
                format!(r#"<worksheet xmlns="main">{data}</worksheet>"#),
            ));
        }
        for (name, content) in parts {
            zip.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(content.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
    }

    /// Styles: 0 General, 1 a date, 2 pounds and pence, 3 a percentage.
    const STYLES: &str = r#"<numFmts count="1"><numFmt numFmtId="164" formatCode="&quot;£&quot;#,##0.00;[Red]\-&quot;£&quot;#,##0.00"/></numFmts>
        <cellStyleXfs count="1"><xf numFmtId="14"/></cellStyleXfs>
        <cellXfs count="4"><xf numFmtId="0"/><xf numFmtId="14"/><xf numFmtId="164"/><xf numFmtId="9"/></cellXfs>
        <dxfs count="1"><dxf><numFmt numFmtId="164" formatCode="0.0"/></dxf></dxfs>"#;

    #[test]
    fn reads_a_sheet_as_a_table() {
        let shared = r#"<si><t>Date</t></si><si><t>Item</t></si><si><t>Price</t></si><si><t>Discount</t></si>
            <si><r><t>Fish &amp;</t></r><r><t xml:space="preserve"> chips</t></r><rPh><t>not read</t></rPh></si>
            <si><t>Tea</t></si>"#;
        let data = r#"<cols><col min="5" max="5" hidden="1"/></cols><sheetData>
            <row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c><c r="D1" t="s"><v>2</v></c>
              <c r="E1" t="inlineStr"><is><t>Hidden</t></is></c><c r="F1" t="s"><v>3</v></c></row>
            <row r="2"><c r="A2" s="1"><v>46023</v></c><c r="B2" t="s"><v>4</v></c><c r="D2" s="2"><v>-12.5</v></c>
              <c r="F2" s="3"><v>0.1</v></c></row>
            <row r="3" hidden="1"><c r="B3" t="inlineStr"><is><t>Hidden row</t></is></c></row>
            <row r="5"><c r="A5" t="d"><v>2026-01-02T00:00:00</v></c><c r="B5" t="s"><v>5</v></c><c r="D5" s="2"><f>1+1</f><v>2</v></c></row>
            </sheetData>"#;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.xlsx");
        xlsx(&path, &[("Sales", "visible", data)], shared, STYLES);
        let document = read(&path, FileKind::Xlsx).unwrap();
        assert!(document.chapters.is_empty());
        assert_eq!(
            document.text,
            "This table has 2 rows, with the columns date, item, price and discount.\n\
             Row 1: date 1 January 2026, item Fish & chips, price minus 12 pounds 50 pence and discount 10%.\n\
             Row 2: date 2 January 2026, item Tea and price 2 pounds."
        );
    }

    #[test]
    fn each_sheet_is_a_chapter_and_hidden_sheets_are_not_read() {
        let sheet = |words: &str| {
            format!(r#"<sheetData><row><c t="inlineStr"><is><t>{words}</t></is></c><c><v>1</v></c></row></sheetData>"#)
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.xlsx");
        xlsx(
            &path,
            &[
                ("January.", "visible", &sheet("Rain_x0007_")),
                ("Secret", "hidden", &sheet("Hidden")),
                ("Empty", "visible", "<sheetData/>"),
                ("February", "visible", &sheet("Snow")),
            ],
            "",
            "",
        );
        let document = read(&path, FileKind::Xlsx).unwrap();
        let titles: Vec<&str> = document.chapters.iter().map(|c| c.title.as_str()).collect();
        assert_eq!(titles, ["January.", "February"]);
        assert!(document.chapters[0].text.starts_with("January.\nThis table has 1 row"), "{}", document.text);
        assert!(document.text.contains("Rain") && document.text.contains("\n\nFebruary.\n"), "{}", document.text);
        assert!(!document.text.contains("Hidden"));
        assert!(!document.chapters[0].text.contains('\u{7}'), "chapters are tidied too");
    }

    #[test]
    fn xlsx_without_sheets_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.xlsx");
        xlsx(&path, &[("Empty", "visible", "<sheetData/>")], "", "");
        assert!(read_text(&path, FileKind::Xlsx).unwrap_err().to_string().contains("no text"));
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        zip.start_file("other.txt", zip::write::SimpleFileOptions::default()).unwrap();
        zip.finish().unwrap();
        assert!(read_text(&path, FileKind::Xlsx).unwrap_err().to_string().contains("no sheets"));
    }

    #[test]
    fn a_cell_far_outside_the_sheet_is_damage() {
        let book = Book { shared: Vec::new(), formats: Vec::new(), date1904: false };
        assert!(
            sheet_rows(r#"<sheetData><row><c r="ZZZZZZZZZZZZZZZZ1"><v>1</v></c></row></sheetData>"#, &book, &mut 0)
                .is_err()
        );
        assert!(sheet_rows(r#"<sheetData><row><c r="XFE1"><v>1</v></c></row></sheetData>"#, &book, &mut 0).is_err());
        let rows = sheet_rows(r#"<sheetData><row><c r="XFD1"><v>1</v></c></row></sheetData>"#, &book, &mut 0).unwrap();
        assert_eq!(fill_gaps(rows).unwrap(), [["1"]]);
    }

    #[test]
    fn the_text_in_cells_is_counted_before_it_is_copied() {
        let book = Book { shared: vec!["twenty bytes of text".to_owned()], formats: Vec::new(), date1904: false };
        let row = r#"<sheetData><row><c t="s"><v>0</v></c></row></sheetData>"#;
        assert!(sheet_rows(row, &book, &mut (MAX_TEXT_BYTES - 20)).is_ok());
        assert!(matches!(sheet_rows(row, &book, &mut (MAX_TEXT_BYTES - 19)), Err(Problem::TooLarge)));
    }

    #[test]
    fn numbers_are_rounded_as_excel_rounds_them() {
        let money = Format::Number { decimals: 2, percent: false, symbol: Some('£') };
        let whole = Format::Number { decimals: 0, percent: false, symbol: None };
        assert_eq!(show_number(0.125, money, false), "£0.13");
        assert_eq!(show_number(1.005, money, false), "£1.01");
        assert_eq!(show_number(-0.125, money, false), "-£0.13");
        assert_eq!(show_number(0.124999, money, false), "£0.12");
        assert_eq!(show_number(2.5, whole, false), "3");
        assert_eq!(show_number(-2.5, whole, false), "-3");
        assert_eq!(show_number(-0.4, whole, false), "0");
        assert_eq!(show_number(0.125, Format::Number { decimals: 0, percent: true, symbol: None }, false), "13%");
        assert_eq!(show_number(-0.0, Format::General, false), "0");
    }

    #[test]
    fn elapsed_times_and_months() {
        assert_eq!(format_of("[h]:mm"), Format::Duration);
        assert_eq!(format_of("[mm]:ss"), Format::Duration);
        assert_eq!(format_of("[Red][h]:mm:ss"), Format::Duration);
        assert_eq!(format_of("mmmm"), Format::Date { time: false });
        assert_eq!(format_of("[Red]0.00"), Format::Number { decimals: 2, percent: false, symbol: None });
        assert_eq!(show_number(1.5, Format::Duration, false), "36:00");
        assert_eq!(show_number(0.0104, Format::Duration, false), "0:14");
        assert_eq!(show_number(-1.0, Format::Duration, false), "-1");
    }

    #[test]
    fn numbers_are_shown_as_their_formats_show_them() {
        assert_eq!(format_of("General"), Format::General);
        assert_eq!(format_of("@"), Format::General);
        assert_eq!(format_of("dd/mm/yyyy"), Format::Date { time: false });
        assert_eq!(format_of("[$-F800]dddd, mmmm dd, yyyy"), Format::Date { time: false });
        assert_eq!(format_of("d/m/yy h:mm"), Format::Date { time: true });
        assert_eq!(format_of("h:mm AM/PM"), Format::Time);
        assert_eq!(format_of("# ?/?"), Format::General);
        assert_eq!(format_of("[$€-1809]#,##0.00"), Format::Number { decimals: 2, percent: false, symbol: Some('€') });
        assert_eq!(format_of(r#"\$#,##0"#), Format::Number { decimals: 0, percent: false, symbol: Some('$') });
        assert_eq!(format_of("0.0%"), Format::Number { decimals: 1, percent: true, symbol: None });

        let money = Format::Number { decimals: 2, percent: false, symbol: Some('£') };
        assert_eq!(show_number(1234.5, money, false), "£1234.50");
        assert_eq!(show_number(-0.001, money, false), "£0.00");
        assert_eq!(show_number(0.1 + 0.2, Format::General, false), "0.3");
        assert_eq!(show_number(2850.0, Format::General, false), "2850");
        assert_eq!(show_number(-1.25e-7, Format::General, false), "-0.000000125");
        assert_eq!(show_number(46053.5, Format::Date { time: true }, false), "2026-01-31 12:00");
        assert_eq!(show_number(46053.0, Format::Date { time: true }, false), "2026-01-31");
        assert_eq!(show_number(1.0, Format::Date { time: false }, false), "1900-01-01");
        assert_eq!(show_number(61.0, Format::Date { time: false }, false), "1900-03-01");
        assert_eq!(show_number(0.0, Format::Date { time: false }, true), "1904-01-01");
        assert_eq!(show_number(0.75, Format::Time, false), "18:00");
        assert_eq!(show_number(-5.0, Format::Date { time: false }, false), "-5");
    }

    #[test]
    fn office_escapes_are_undone() {
        assert_eq!(unescape("One_x000D_\nTwo_x0009_three"), "One\r\nTwo\tthree");
        assert_eq!(unescape("snake_case_x_y"), "snake_case_x_y");
    }

    #[test]
    fn column_letters_are_numbers() {
        assert_eq!(column_of("A1"), Some(0));
        assert_eq!(column_of("z9"), Some(25));
        assert_eq!(column_of("AA10"), Some(26));
        assert_eq!(column_of("XFD1"), Some(16_383));
        assert_eq!(column_of("12"), None);
    }

    /// Prints what a real workbook sounds like:
    /// `E2E_XLSX=book.xlsx cargo test real_xlsx -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn real_xlsx() {
        let path = std::env::var("E2E_XLSX").expect("set E2E_XLSX to an XLSX file");
        println!("{}", read(Path::new(&path), FileKind::Xlsx).unwrap().text);
    }

    #[test]
    fn built_in_durations_do_not_wrap_at_a_day_or_lose_their_seconds() {
        let shown = |number, id| show_number(number, format_of(built_in_format(id)), false);
        assert_eq!(shown(1.5, 46), "36:00");
        let ninety_seconds = 90.0 / 86_400.0;
        assert_eq!(shown(ninety_seconds, 45), "01:30");
        assert_eq!(shown(ninety_seconds, 47), "01:30");
        assert_eq!(shown(0.75, 20), "18:00");
        assert_eq!(show_number(ninety_seconds, format_of("mm:ss"), false), "01:30");
    }

    #[test]
    fn scientific_numbers_are_not_rounded_to_nothing() {
        let shown = |number, code| show_number(number, format_of(code), false);
        assert_eq!(shown(0.0000012, "0.00E+00"), "0.0000012");
        assert_eq!(shown(-0.00000123456, "0.00E+00"), "-0.00000123");
        assert_eq!(shown(1_234_567.0, "0.00E+00"), "1230000");
        assert_eq!(shown(0.0, "0.00E+00"), "0");
    }
}
