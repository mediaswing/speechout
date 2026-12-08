//! OpenDocument spreadsheets (ODS), as LibreOffice Calc saves them: each
//! sheet's cells, read as an Excel workbook's are. A cell's value is taken
//! from its type rather than from the text it shows, which is written in the
//! language of whoever saved it, so dates are dates and amounts keep their
//! currency. Hidden sheets, rows and columns aren't read.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use anyhow::bail;
use quick_xml::events::Event;

use super::xlsx::{Format, MAX_CELLS, MAX_COLUMNS, Problem, count_text, duration, fill_gaps, show_number, workbook};
use super::{Document, OdfMessages, attribute, odf_content, xml_entity};
use crate::i18n::t;

pub(super) fn read(path: &Path) -> anyhow::Result<Document> {
    let content = odf_content(
        path,
        OdfMessages {
            damaged: t("this ODS file is damaged"),
            too_large: t("this ODS file is too large to read"),
            protected: t("this ODS file is protected with a password, so its text can't be read"),
            empty: t("this ODS file has no sheets in it"),
        },
    )?;
    let sheets = match sheets(&content) {
        Ok(sheets) => sheets,
        Err(Problem::TooLarge) => bail!(t("this ODS file is too large to read")),
        Err(Problem::Damaged(e)) => {
            log::warn!("ODS content could not be read: {e}");
            bail!(t("this ODS file is damaged"))
        }
    };
    let mut tables = Vec::new();
    for (name, rows) in sheets {
        let Some(rows) = fill_gaps(rows) else { bail!(t("this ODS file is too large to read")) };
        tables.push((name, rows));
    }
    Ok(workbook(tables))
}

/// A cell being read.
struct Cell {
    column: usize,
    /// How many columns it fills: a run of identical cells is written once.
    repeat: usize,
    /// Its value from its type, if it has one other than text.
    value: Option<String>,
    text: String,
    paragraphs: usize,
}

/// A row's cells that have something in them, with the column each is in.
type Cells = Vec<(usize, String)>;

/// The visible sheets, each its name and its visible rows.
type Sheets = Vec<(String, Vec<Cells>)>;

/// A row being read: its cells, how many times it is repeated, whether it is
/// hidden, and the style of its cells that have none of their own.
type Row = Option<(Cells, usize, bool, Option<String>)>;

/// What the automatic styles, which come before the sheets, say.
#[derive(Default)]
struct Styles {
    /// The styles that hide a sheet.
    hidden_tables: HashSet<String>,
    /// The data style, which says how a number is shown, of each cell style.
    data_styles: HashMap<String, String>,
    /// How many decimal places each data style shows.
    decimals: HashMap<String, usize>,
}

impl Styles {
    fn decimals(&self, cell_style: Option<&str>) -> Option<usize> {
        self.decimals.get(self.data_styles.get(cell_style?)?).copied()
    }
}

fn sheets(xml: &str) -> Result<Sheets, Problem> {
    let mut reader = quick_xml::Reader::from_str(xml);
    let mut sheets: Sheets = Vec::new();
    let mut styles = Styles::default();
    let mut style: Option<String> = None;
    let mut data_style: Option<String> = None;
    // The sheet being read, whether it is hidden, and how deep in tables
    // within its cells the reading is.
    let mut sheet: Option<(String, bool, Vec<Cells>)> = None;
    let mut nested = 0usize;
    let mut hidden_columns: Vec<(usize, usize)> = Vec::new();
    // The style of the cells in each run of columns that have none of their own.
    let mut column_styles: Vec<(usize, usize, String)> = Vec::new();
    let mut column = 0usize;
    let mut row: Row = None;
    let mut cell: Option<Cell> = None;
    let mut annotation = 0usize;
    // The cells in the sheet, and the text in all the sheets' cells.
    let (mut cells, mut text_bytes) = (0usize, 0usize);
    loop {
        let event = reader.read_event()?;
        match &event {
            Event::DocType(_) => return Err(Problem::Damaged(anyhow::anyhow!("a DOCTYPE in an Office file"))),
            Event::Start(e) | Event::Empty(e) => match e.local_name().as_ref() {
                "style" => {
                    style = attribute(e, "name");
                    if let (Some(name), Some(data)) = (style.clone(), attribute(e, "data-style-name")) {
                        styles.data_styles.insert(name, data);
                    }
                }
                "table-properties" if attribute(e, "display").as_deref() == Some("false") => {
                    styles.hidden_tables.extend(style.clone());
                }
                "number-style" | "currency-style" | "percentage-style" => data_style = attribute(e, "name"),
                "number" if data_style.is_some() => {
                    if let (Some(name), Some(places)) = (data_style.clone(), attribute(e, "decimal-places")) {
                        styles.decimals.extend(places.parse().ok().map(|places| (name, places)));
                    }
                }
                "table" if sheet.is_some() => nested += usize::from(matches!(event, Event::Start(_))),
                "table" if matches!(event, Event::Start(_)) => {
                    let name = attribute(e, "name").unwrap_or_default();
                    let hidden = attribute(e, "style-name").is_some_and(|s| styles.hidden_tables.contains(&s));
                    sheet = Some((name, hidden, Vec::new()));
                    hidden_columns.clear();
                    column_styles.clear();
                    column = 0;
                    cells = 0;
                }
                _ if nested > 0 => {}
                "table-column" => {
                    let repeat = repeats(e, "number-columns-repeated");
                    let last = column.saturating_add(repeat - 1);
                    if is_hidden(e) {
                        hidden_columns.push((column, last));
                    }
                    if let Some(style) = attribute(e, "default-cell-style-name") {
                        column_styles.push((column, last, style));
                    }
                    column = column.saturating_add(repeat);
                }
                "table-row" if matches!(event, Event::Start(_)) => {
                    // A hidden sheet's rows aren't kept, or counted.
                    row = sheet.as_ref().filter(|(_, hidden, _)| !hidden).map(|_| {
                        (
                            Vec::new(),
                            repeats(e, "number-rows-repeated"),
                            is_hidden(e),
                            attribute(e, "default-cell-style-name"),
                        )
                    });
                    column = 0;
                }
                "table-cell" | "covered-table-cell" => {
                    let repeat = repeats(e, "number-columns-repeated");
                    let cell_style = attribute(e, "style-name")
                        .or_else(|| row.as_ref().and_then(|(_, _, _, style)| style.clone()))
                        .or_else(|| {
                            column_styles
                                .iter()
                                .find(|(min, max, _)| (*min..=*max).contains(&column))
                                .map(|s| s.2.clone())
                        });
                    let value = typed_value(e, styles.decimals(cell_style.as_deref()));
                    if matches!(event, Event::Start(_)) {
                        cell = Some(Cell { column, repeat, value, text: String::new(), paragraphs: 0 });
                    } else if let Some(value) = value {
                        // A value with no text to show is still a value.
                        push_cell(&mut row, &hidden_columns, column, repeat, value, &mut text_bytes)?;
                    }
                    column = column.saturating_add(repeat);
                }
                "annotation" => annotation += usize::from(matches!(event, Event::Start(_))),
                _ => {
                    let Some(c) = cell.as_mut().filter(|_| annotation == 0) else { continue };
                    match e.local_name().as_ref() {
                        "p" | "h" => {
                            c.text.push('\n');
                            c.paragraphs += usize::from(matches!(event, Event::Start(_)));
                        }
                        "s" | "tab" | "line-break" if c.paragraphs > 0 => c.text.push(' '),
                        _ => {}
                    }
                }
            },
            Event::End(e) => match e.local_name().as_ref() {
                "number-style" | "currency-style" | "percentage-style" => data_style = None,
                "table" if nested > 0 => nested -= 1,
                "table" => {
                    if let Some((name, hidden, rows)) = sheet.take()
                        && !hidden
                    {
                        sheets.push((name, rows));
                    }
                }
                _ if nested > 0 => {}
                "table-row" => {
                    let Some((cells_here, repeat, hidden, _)) = row.take() else { continue };
                    let Some((_, _, rows)) = sheet.as_mut() else { continue };
                    if hidden || cells_here.is_empty() {
                        continue;
                    }
                    // The text of the first row was counted as it was read.
                    let bytes: usize = cells_here.iter().map(|(_, text)| text.len()).sum();
                    count_text(&mut text_bytes, bytes.saturating_mul(repeat - 1))?;
                    cells = cells.saturating_add(cells_here.len().saturating_mul(repeat));
                    if cells > MAX_CELLS {
                        return Err(Problem::TooLarge);
                    }
                    rows.extend(std::iter::repeat_n(cells_here, repeat));
                }
                "table-cell" | "covered-table-cell" => {
                    let Some(c) = cell.take() else { continue };
                    let value = c.value.unwrap_or(c.text);
                    push_cell(&mut row, &hidden_columns, c.column, c.repeat, value, &mut text_bytes)?;
                }
                "annotation" => annotation = annotation.saturating_sub(1),
                "p" | "h" => {
                    if let Some(c) = cell.as_mut().filter(|_| annotation == 0) {
                        c.paragraphs = c.paragraphs.saturating_sub(1);
                    }
                }
                _ => {}
            },
            Event::Text(text) => {
                if let Some(c) = cell.as_mut().filter(|c| c.paragraphs > 0 && annotation == 0 && nested == 0) {
                    c.text.push_str(&text.xml10_content());
                }
            }
            Event::GeneralRef(r) => {
                if let Some(c) = cell.as_mut().filter(|c| c.paragraphs > 0 && annotation == 0 && nested == 0) {
                    c.text.extend(xml_entity(r));
                }
            }
            Event::Eof => return Ok(sheets),
            _ => {}
        }
    }
}

/// Puts a cell's value in the row, in each column it fills that isn't hidden.
/// The text is counted before it is copied.
fn push_cell(
    row: &mut Row,
    hidden_columns: &[(usize, usize)],
    column: usize,
    repeat: usize,
    value: String,
    text_bytes: &mut usize,
) -> Result<(), Problem> {
    let Some((cells, _, _, _)) = row.as_mut() else { return Ok(()) };
    if value.trim().is_empty() {
        return Ok(());
    }
    if column.saturating_add(repeat) > MAX_COLUMNS {
        return Err(Problem::Damaged(anyhow::anyhow!("a cell outside the sheet")));
    }
    let shown: Vec<usize> = (column..column + repeat)
        .filter(|column| !hidden_columns.iter().any(|&(min, max)| (min..=max).contains(column)))
        .collect();
    count_text(text_bytes, value.len().saturating_mul(shown.len()))?;
    cells.extend(shown.into_iter().map(|column| (column, value.clone())));
    Ok(())
}

/// How many times a row, column or cell is repeated: at least once.
fn repeats(e: &quick_xml::events::BytesStart, name: &str) -> usize {
    attribute(e, name).and_then(|n| n.parse().ok()).unwrap_or(1).max(1)
}

/// Whether a row or column is hidden, or filtered out.
fn is_hidden(e: &quick_xml::events::BytesStart) -> bool {
    attribute(e, "visibility").is_some_and(|v| v != "visible")
}

/// A cell's value from its type and the decimal places its style shows, in a
/// way `crate::table` understands: dates as 2026-01-31, and amounts as
/// -£950.00. `None` for text, which is read as the cell shows it.
fn typed_value(e: &quick_xml::events::BytesStart, decimals: Option<usize>) -> Option<String> {
    let number = || attribute(e, "value").and_then(|v| v.trim().parse::<f64>().ok()).filter(|n| n.is_finite());
    let fixed = |percent, symbol| decimals.map(|decimals| Format::Number { decimals, percent, symbol });
    match attribute(e, "value-type")?.as_str() {
        "float" => Some(show_number(number()?, fixed(false, None).unwrap_or(Format::General), false)),
        "percentage" => Some(match fixed(true, None) {
            Some(format) => show_number(number()?, format, false),
            None => format!("{}%", show_number(number()? * 100.0, Format::General, false)),
        }),
        "currency" => {
            let code = attribute(e, "currency").unwrap_or_default();
            let symbol = match code.as_str() {
                "GBP" => Some('£'),
                "USD" => Some('$'),
                "EUR" => Some('€'),
                _ => None,
            };
            let format = Format::Number { decimals: decimals.unwrap_or(2), percent: false, symbol };
            let amount = show_number(number()?, format, false);
            Some(if symbol.is_some() || code.is_empty() { amount } else { format!("{amount} {code}") })
        }
        "date" => {
            let date = attribute(e, "date-value")?;
            Some(date.strip_suffix("T00:00:00").unwrap_or(&date).to_owned())
        }
        // Calc uses times for lengths of time, which can be more than a day.
        "time" => duration(seconds(&attribute(e, "time-value")?)?),
        "boolean" => Some(if attribute(e, "boolean-value")? == "true" { "TRUE" } else { "FALSE" }.to_owned()),
        _ => None,
    }
}

/// The seconds in an ISO 8601 duration such as `PT36H30M00S` or `P1DT2H`.
fn seconds(duration: &str) -> Option<f64> {
    let rest = duration.strip_prefix('P')?;
    let (days, time) = rest.split_once('T').unwrap_or((rest, ""));
    let mut total = match days {
        "" => 0.0,
        days => days.strip_suffix('D')?.parse::<f64>().ok()? * 86_400.0,
    };
    let mut number = String::new();
    for c in time.chars() {
        let unit = match c {
            'H' => 3600.0,
            'M' => 60.0,
            'S' => 1.0,
            _ => {
                number.push(c);
                continue;
            }
        };
        total += number.parse::<f64>().ok()? * unit;
        number.clear();
    }
    number.is_empty().then_some(total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::tests::odt;
    use crate::document::xlsx::MAX_TEXT_BYTES;
    use crate::document::{FileKind, read, read_text};

    fn content(styles: &str, sheets: &str) -> String {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
            <office:document-content xmlns:office="o" xmlns:style="s" xmlns:table="tb" xmlns:text="t" xmlns:calcext="c">
            <office:automatic-styles>{styles}</office:automatic-styles>
            <office:body><office:spreadsheet>{sheets}</office:spreadsheet></office:body></office:document-content>"#
        )
    }

    #[test]
    fn reads_a_sheet_as_a_table() {
        let sheet = r#"<table:table table:name="Sales">
            <table:table-column table:number-columns-repeated="2"/><table:table-column table:visibility="collapse"/>
            <table:table-column table:number-columns-repeated="1021"/>
            <table:table-row><table:table-cell office:value-type="string" calcext:value-type="string"><text:p>Date</text:p></table:table-cell>
              <table:table-cell office:value-type="string"><text:p>Item</text:p></table:table-cell>
              <table:table-cell office:value-type="string"><text:p>Hidden</text:p></table:table-cell>
              <table:table-cell><text:p>Price</text:p></table:table-cell>
              <table:table-cell><text:p>Discount</text:p></table:table-cell>
              <table:table-cell table:number-columns-repeated="1019"/></table:table-row>
            <table:table-row><table:table-cell office:value-type="date" office:date-value="2026-01-01T00:00:00"><text:p>01/01/26</text:p></table:table-cell>
              <table:table-cell office:value-type="string"><text:p>Fish &amp;<text:s/>chips</text:p><office:annotation><text:p>A comment.</text:p></office:annotation></table:table-cell>
              <table:table-cell office:value-type="string"><text:p>Gone</text:p></table:table-cell>
              <table:table-cell office:value-type="currency" office:currency="GBP" office:value="-12.5"><text:p>-£12.50</text:p></table:table-cell>
              <table:table-cell office:value-type="percentage" office:value="0.1"><text:p>10.00%</text:p></table:table-cell></table:table-row>
            <table:table-row table:visibility="filter"><table:table-cell><text:p>Filtered out</text:p></table:table-cell></table:table-row>
            <table:table-row><table:table-cell office:value-type="date" office:date-value="2026-01-02"/>
              <table:table-cell><text:p>Tea</text:p><text:p>with milk</text:p></table:table-cell>
              <table:table-cell/><table:table-cell office:value-type="currency" office:currency="GBP" office:value="2"><text:p>£2.00</text:p></table:table-cell></table:table-row>
            <table:table-row table:number-rows-repeated="1048573"><table:table-cell table:number-columns-repeated="1024"/></table:table-row>
            </table:table>"#;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.ods");
        odt(&path, &[("content.xml", &content("", sheet))]);
        let document = read(&path, FileKind::Ods).unwrap();
        assert!(document.chapters.is_empty());
        assert_eq!(
            document.text,
            "This table has 2 rows, with the columns date, item, price and discount.\n\
             Row 1: date 1 January 2026, item Fish & chips, price minus 12 pounds 50 pence and discount 10%.\n\
             Row 2: date 2 January 2026, item Tea with milk and price 2 pounds."
        );
    }

    #[test]
    fn each_sheet_is_a_chapter_and_hidden_sheets_are_not_read() {
        let styles = r#"<style:style style:name="ta1" style:family="table"><style:table-properties table:display="true"/></style:style>
            <style:style style:name="ta2" style:family="table"><style:table-properties table:display="false"/></style:style>"#;
        let sheet = |name: &str, style: &str, words: &str| {
            format!(
                r#"<table:table table:name="{name}" table:style-name="{style}"><table:table-row>
                   <table:table-cell><text:p>{words}</text:p></table:table-cell>
                   <table:table-cell office:value-type="float" office:value="1"><text:p>1</text:p></table:table-cell>
                   </table:table-row></table:table>"#
            )
        };
        let sheets = [
            sheet("January", "ta1", "Rain"),
            sheet("Secret", "ta2", "Hidden"),
            r#"<table:table table:name="Empty"><table:table-row table:number-rows-repeated="1048576"><table:table-cell table:number-columns-repeated="16384"/></table:table-row></table:table>"#.to_owned(),
            sheet("February", "ta1", "Snow"),
        ]
        .concat();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.ods");
        odt(&path, &[("content.xml", &content(styles, &sheets))]);
        let document = read(&path, FileKind::Ods).unwrap();
        let titles: Vec<&str> = document.chapters.iter().map(|c| c.title.as_str()).collect();
        assert_eq!(titles, ["January", "February"]);
        assert!(document.text.contains("Rain") && document.text.contains("\n\nFebruary.\n"), "{}", document.text);
        assert!(!document.text.contains("Hidden"));
    }

    #[test]
    fn a_repeated_row_with_something_in_it_can_be_too_large() {
        let sheet = r#"<table:table table:name="A"><table:table-row table:number-rows-repeated="1048576">
            <table:table-cell table:number-columns-repeated="16384"><text:p>x</text:p></table:table-cell>
            </table:table-row></table:table>"#;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.ods");
        odt(&path, &[("content.xml", &content("", sheet))]);
        assert!(read_text(&path, FileKind::Ods).unwrap_err().to_string().contains("too large"));
    }

    #[test]
    fn ods_without_sheets_or_with_a_password_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.ods");
        odt(&path, &[("styles.xml", "<office:document-styles/>")]);
        assert!(read_text(&path, FileKind::Ods).unwrap_err().to_string().contains("no sheets"));
        odt(&path, &[("content.xml", &content("", ""))]);
        assert!(read_text(&path, FileKind::Ods).unwrap_err().to_string().contains("no text"));
        let manifest = r#"<manifest:manifest xmlns:manifest="m"><manifest:file-entry manifest:full-path="content.xml">
            <manifest:encryption-data/></manifest:file-entry></manifest:manifest>"#;
        odt(&path, &[("META-INF/manifest.xml", manifest), ("content.xml", "not XML")]);
        assert!(read_text(&path, FileKind::Ods).unwrap_err().to_string().contains("password"));
    }

    /// Prints what a real spreadsheet sounds like:
    /// `E2E_ODS=book.ods cargo test real_ods -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn real_ods() {
        let path = std::env::var("E2E_ODS").expect("set E2E_ODS to an ODS file");
        println!("{}", read(Path::new(&path), FileKind::Ods).unwrap().text);
    }

    #[test]
    fn numbers_have_the_decimal_places_their_style_shows() {
        let styles = r#"<number:number-style style:name="N2"><number:number number:decimal-places="2" number:min-integer-digits="1"/></number:number-style>
            <number:currency-style style:name="N0"><number:number number:decimal-places="0"/></number:currency-style>
            <style:style style:name="ce1" style:family="table-cell" style:data-style-name="N2"/>
            <style:style style:name="ce2" style:family="table-cell" style:data-style-name="N0"/>"#;
        let sheet = r#"<table:table table:name="Prices"><table:table-column table:default-cell-style-name="ce1"/>
            <table:table-column table:number-columns-repeated="2"/>
            <table:table-row><table:table-cell office:value-type="float" office:value="2.5"/>
              <table:table-cell office:value-type="currency" office:currency="JPY" office:value="1500" table:style-name="ce2"/>
              <table:table-cell office:value-type="float" office:value="2.5"/></table:table-row>
            <table:table-row table:default-cell-style-name="ce2"><table:table-cell table:number-columns-repeated="2"/>
              <table:table-cell office:value-type="percentage" office:value="0.125"/></table:table-row>
            </table:table>"#;
        let xml = content(styles, sheet).replace("xmlns:style", r#"xmlns:number="n" xmlns:style"#);
        let rows = sheets(&xml).unwrap().remove(0).1;
        let text = |row: &Cells| row.iter().map(|(_, t)| t.clone()).collect::<Vec<_>>();
        assert_eq!(text(&rows[0]), ["2.50", "1500 JPY", "2.5"]);
        assert_eq!(text(&rows[1]), ["13%"]);
    }

    #[test]
    fn the_text_in_cells_is_counted_before_it_is_copied() {
        let mut row: Row = Some((Vec::new(), 1, false, None));
        let mut used = MAX_TEXT_BYTES - 16_383;
        let pushed = push_cell(&mut row, &[], 0, 16_384, "x".to_owned(), &mut used);
        assert!(matches!(pushed, Err(Problem::TooLarge)));
        assert!(row.unwrap().0.is_empty());
    }

    #[test]
    fn hidden_sheets_are_not_counted() {
        let styles = r#"<style:style style:name="ta2" style:family="table"><style:table-properties table:display="false"/></style:style>"#;
        let hidden = r#"<table:table table:name="Data" table:style-name="ta2"><table:table-row table:number-rows-repeated="1048576">
            <table:table-cell table:number-columns-repeated="16384"><text:p>x</text:p></table:table-cell>
            </table:table-row></table:table>
            <table:table table:name="Shown"><table:table-row><table:table-cell><text:p>Read</text:p></table:table-cell></table:table-row></table:table>"#;
        let sheets = sheets(&content(styles, hidden)).unwrap();
        assert_eq!(sheets.len(), 1);
        assert_eq!(sheets[0].0, "Shown");
    }

    #[test]
    fn times_are_lengths_of_time() {
        let say = |d: &str| seconds(d).and_then(duration);
        assert_eq!(say("PT14H30M00S").as_deref(), Some("14:30"));
        assert_eq!(say("PT36H00M00S").as_deref(), Some("36:00"));
        assert_eq!(say("PT09H05M30.5S").as_deref(), Some("9:05"));
        assert_eq!(say("P1DT2H").as_deref(), Some("26:00"));
        assert_eq!(say("PT5X"), None);
        assert_eq!(say("1H"), None);
    }
}
