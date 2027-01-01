//! Getting the text out of PDF, TXT, DOCX, ODT, PPTX, EPUB, CSV, XLSX and ODS files. Files are untrusted: sizes
//! are limited before anything is read or unpacked, so a small file can't
//! expand to fill the memory, and a crash in the PDF parser is contained.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::Path;

use anyhow::{Context, bail};
use quick_xml::events::Event;

use crate::i18n::t;

mod ods;
mod xlsx;

const MAX_FILE_BYTES: u64 = 200 * 1024 * 1024;
/// The most a DOCX's main part may unpack to, and so the size of the largest
/// zip bomb that can do any harm.
const MAX_DOCX_XML_BYTES: u64 = 256 * 1024 * 1024;
/// The most an EPUB's parts may unpack to, all together.
const MAX_EPUB_XML_BYTES: u64 = 256 * 1024 * 1024;
/// The most a PPTX's parts may unpack to, all together.
const MAX_PPTX_XML_BYTES: u64 = 256 * 1024 * 1024;
/// The most an ODT's or ODS's parts may unpack to, all together.
const MAX_ODF_XML_BYTES: u64 = 256 * 1024 * 1024;

/// What a chosen file holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Pdf,
    Txt,
    Docx,
    /// An OpenDocument text document, as LibreOffice Writer saves.
    Odt,
    /// A presentation: its slides' text, in the order they are shown.
    Pptx,
    /// An ebook: XHTML chapters in a zip, read in the book's order.
    Epub,
    /// A table, read a row at a time by `crate::table`.
    Csv,
    /// A workbook: each sheet read as a CSV file's table is.
    Xlsx,
    /// An OpenDocument spreadsheet, as LibreOffice Calc saves, read as a
    /// workbook is.
    Ods,
    Jpeg,
    Heif,
    JpegXl,
}

impl FileKind {
    /// The kind of file, from its extension. `None` if it isn't supported.
    pub fn of(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        match ext.as_str() {
            "pdf" => Some(FileKind::Pdf),
            "txt" => Some(FileKind::Txt),
            "docx" => Some(FileKind::Docx),
            "odt" => Some(FileKind::Odt),
            "pptx" => Some(FileKind::Pptx),
            "epub" => Some(FileKind::Epub),
            "csv" => Some(FileKind::Csv),
            "xlsx" => Some(FileKind::Xlsx),
            "ods" => Some(FileKind::Ods),
            "jpg" | "jpeg" => Some(FileKind::Jpeg),
            "heic" | "heif" => Some(FileKind::Heif),
            "jxl" => Some(FileKind::JpegXl),
            _ => None,
        }
    }

    /// As `of`, but files of other kinds that hold plain text count as TXT, such
    /// as Markdown and source code: file managers offer to open those too.
    pub fn of_file(path: &Path) -> Option<Self> {
        Self::of(path).or_else(|| holds_plain_text(path).then_some(FileKind::Txt))
    }

    pub fn is_image(self) -> bool {
        matches!(self, FileKind::Jpeg | FileKind::Heif | FileKind::JpegXl)
    }
}

/// Text, but with so much else in it that it makes no sense read aloud.
const MARKUP: &[&str] = &["htm", "html", "xhtml", "mht", "mhtml", "xml", "svg", "rtf", "ps", "eps"];

/// Whether the file starts with nothing but text, in any encoding that
/// `decode_text` knows.
fn holds_plain_text(path: &Path) -> bool {
    let extension = path.extension().unwrap_or_default();
    if MARKUP.iter().any(|m| extension.eq_ignore_ascii_case(m)) {
        return false;
    }
    // Opening something other than a file, such as a pipe, could wait forever.
    if !std::fs::metadata(path).is_ok_and(|m| m.is_file()) {
        return false;
    }
    let mut start = Vec::new();
    if std::fs::File::open(path).and_then(|f| f.take(8192).read_to_end(&mut start)).is_err() {
        return false;
    }
    encoding_rs::Encoding::for_bom(&start).is_some()
        || !start.iter().any(|b| b.is_ascii_control() && !b.is_ascii_whitespace())
}

/// The extensions offered in the file picker.
pub const EXTENSIONS: &[&str] =
    &["pdf", "txt", "docx", "odt", "pptx", "epub", "csv", "xlsx", "ods", "jpg", "jpeg", "heic", "heif", "jxl"];

/// A document's text, and its chapters if it is a book that has them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Document {
    pub text: String,
    /// The text again, a chapter at a time. Empty unless there are at least
    /// two.
    pub chapters: Vec<Chapter>,
}

impl Document {
    /// Text with no chapters.
    pub fn plain(text: String) -> Self {
        Document { text, chapters: Vec::new() }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Chapter {
    /// As the book's table of contents gives it.
    pub title: String,
    pub text: String,
}

/// Reads the text of a PDF, TXT, DOCX, ODT, PPTX or EPUB file, or a CSV file's or
/// workbook's tables as sentences to read aloud.
#[cfg(test)]
pub fn read_text(path: &Path, kind: FileKind) -> anyhow::Result<String> {
    Ok(read(path, kind)?.text)
}

/// Reads a document's text, and an EPUB book's chapters or a workbook's
/// sheets.
pub fn read(path: &Path, kind: FileKind) -> anyhow::Result<Document> {
    if std::fs::metadata(path).context(t("the file could not be opened"))?.len() > MAX_FILE_BYTES {
        bail!(t("the file is larger than 200 MB"));
    }
    let document = match kind {
        FileKind::Pdf => Document::plain(read_pdf(path)?),
        FileKind::Txt => Document::plain(decode_text(&std::fs::read(path).context(t("the file could not be read"))?)),
        FileKind::Docx => Document::plain(read_docx(path)?),
        FileKind::Odt => Document::plain(read_odt(path)?),
        FileKind::Pptx => Document::plain(read_pptx(path)?),
        FileKind::Epub => read_epub(path)?,
        FileKind::Csv => Document::plain(crate::table::speakable(&decode_text(
            &std::fs::read(path).context(t("the file could not be read"))?,
        ))?),
        FileKind::Xlsx => xlsx::read(path)?,
        FileKind::Ods => ods::read(path)?,
        FileKind::Jpeg | FileKind::Heif | FileKind::JpegXl => bail!(t("this is an image, not a document")),
    };
    let text = tidy(&document.text);
    if text.is_empty() {
        bail!(t("no text was found in this file. If it is a scanned document, it holds only pictures of text"));
    }
    let chapters = document.chapters.into_iter().map(|c| Chapter { text: tidy(&c.text), ..c }).collect();
    Ok(Document { text, chapters })
}

fn read_pdf(path: &Path) -> anyhow::Result<String> {
    let bytes = std::fs::read(path).context(t("the file could not be read"))?;
    // The PDF parser can panic on malformed files; contain that to this call.
    match std::panic::catch_unwind(|| pdf_extract::extract_text_from_mem(&bytes)) {
        Ok(Ok(text)) => Ok(text),
        Ok(Err(e)) => {
            log::warn!("PDF extraction failed: {e}");
            bail!(t("the PDF could not be read. It may be damaged or password protected"))
        }
        Err(_) => bail!(t("the PDF could not be read because it is malformed")),
    }
}

/// Text files come in many encodings: a byte order mark settles it, then
/// UTF-8 if it is valid, and otherwise the usual Windows encoding.
pub(crate) fn decode_text(bytes: &[u8]) -> String {
    if let Some((encoding, bom)) = encoding_rs::Encoding::for_bom(bytes) {
        return encoding.decode_without_bom_handling(&bytes[bom..]).0.into_owned();
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        Err(_) => encoding_rs::WINDOWS_1252.decode(bytes).0.into_owned(),
    }
}

fn read_docx(path: &Path) -> anyhow::Result<String> {
    let file = std::fs::File::open(path).context(t("the file could not be opened"))?;
    let mut archive = zip::ZipArchive::new(file).context(t("this DOCX file is damaged"))?;
    let part = archive.by_name("word/document.xml").context(t("this DOCX file has no document in it"))?;
    let mut xml = Vec::new();
    part.take(MAX_DOCX_XML_BYTES + 1).read_to_end(&mut xml).context(t("this DOCX file is damaged"))?;
    if xml.len() as u64 > MAX_DOCX_XML_BYTES {
        bail!(t("this DOCX file is too large to read"));
    }
    docx_text(&String::from_utf8_lossy(&xml))
}

/// The document's words, with a line for each paragraph. Words deleted with
/// tracked changes are in `delText` elements, so they aren't read. Nor are
/// `Fallback` elements, which repeat what is beside them, such as a text box,
/// for older programs.
fn docx_text(xml: &str) -> anyhow::Result<String> {
    let mut reader = quick_xml::Reader::from_str(xml);
    let mut out = String::new();
    let mut in_text = false;
    let mut fallbacks = 0usize;
    // Where a paragraph's tab stops are set, which aren't tabs in its text.
    let mut in_tab_stops = false;
    loop {
        match reader.read_event().context(t("this DOCX file is damaged"))? {
            Event::DocType(_) => bail!(t("this DOCX file is damaged")),
            Event::Start(e) if e.local_name().as_ref() == "tabs" => in_tab_stops = true,
            Event::End(e) if e.local_name().as_ref() == "tabs" => in_tab_stops = false,
            _ if in_tab_stops => {}
            Event::Start(e) if e.local_name().as_ref() == "Fallback" => fallbacks += 1,
            Event::End(e) if e.local_name().as_ref() == "Fallback" => fallbacks = fallbacks.saturating_sub(1),
            Event::Eof => break,
            _ if fallbacks > 0 => {}
            Event::Start(e) if e.local_name().as_ref() == "t" => in_text = true,
            Event::End(e) => match e.local_name().as_ref() {
                "t" => in_text = false,
                "p" => out.push('\n'),
                _ => {}
            },
            Event::Empty(e) => match e.local_name().as_ref() {
                "tab" | "ptab" => out.push(' '),
                "br" | "cr" | "p" => out.push('\n'),
                "noBreakHyphen" => out.push('-'),
                _ => {}
            },
            Event::Text(t) if in_text => out.push_str(&t.xml10_content()),
            Event::GeneralRef(r) if in_text => out.extend(xml_entity(&r)),
            _ => {}
        }
    }
    Ok(out)
}

/// What one of XML's own entities, such as `&amp;` or `&#8217;`, stands for.
/// Office files declare no others.
fn xml_entity(r: &quick_xml::events::BytesRef) -> Option<char> {
    let name: &str = r;
    match name {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "apos" => Some('\''),
        "quot" => Some('"'),
        _ => r.resolve_char_ref().ok().flatten(),
    }
}

fn read_odt(path: &Path) -> anyhow::Result<String> {
    let content = odf_content(
        path,
        OdfMessages {
            damaged: t("this ODT file is damaged"),
            too_large: t("this ODT file is too large to read"),
            protected: t("this ODT file is protected with a password, so its text can't be read"),
            empty: t("this ODT file has no document in it"),
        },
    )?;
    odt_text(&content).context(t("this ODT file is damaged"))
}

/// What to say when an OpenDocument file can't be read.
struct OdfMessages {
    damaged: &'static str,
    too_large: &'static str,
    protected: &'static str,
    /// It has no content.
    empty: &'static str,
}

/// An OpenDocument file's `content.xml`, which holds all its text.
fn odf_content(path: &Path, messages: OdfMessages) -> anyhow::Result<String> {
    let file = std::fs::File::open(path).context(t("the file could not be opened"))?;
    let archive = zip::ZipArchive::new(file).context(messages.damaged)?;
    let mut odf =
        Parts { archive, budget: MAX_ODF_XML_BYTES, damaged: messages.damaged, too_large: messages.too_large };
    // A document saved with a password has its parts encrypted, and says so
    // in its manifest.
    if let Some(manifest) = odf.part("META-INF/manifest.xml")?
        && manifest.contains("encryption-data")
    {
        bail!(messages.protected);
    }
    odf.part("content.xml")?.context(messages.empty)
}

/// The document's words, with a line for each paragraph, heading, list item
/// and table cell. Spaces are collapsed, as the OpenDocument standard says,
/// and `text:s` stands for those that aren't. Footnotes, comments, words
/// deleted with tracked changes, and text, paragraphs and sections the author
/// hid aren't read, nor are pictures' titles and descriptions, which DOCX and
/// PPTX files' aren't either.
fn odt_text(xml: &str) -> anyhow::Result<String> {
    const HIDDEN: &[&str] = &["tracked-changes", "note", "annotation", "ruby-text", "hidden-text"];
    // A picture's title and description, but not `text:title`, a field that
    // shows the document's title.
    const HIDDEN_SVG: &[&str] = &["svg:title", "svg:desc"];
    let is_hidden = |local_name: &str, name: &str| HIDDEN.contains(&local_name) || HIDDEN_SVG.contains(&name);
    let mut reader = quick_xml::Reader::from_str(xml);
    let mut out = String::new();
    let (mut paragraphs, mut hidden) = (0usize, 0usize);
    // Whether each section the reading is in is hidden.
    let mut sections: Vec<bool> = Vec::new();
    // Where the paragraph being read starts in `out`, and whether a field in
    // it hides it.
    let (mut paragraph_start, mut paragraph_hidden) = (0usize, false);
    let new_line = |out: &mut String| {
        let trimmed = out.trim_end_matches(' ').len();
        out.truncate(trimmed);
        out.push('\n');
    };
    loop {
        let event = reader.read_event()?;
        let shown = paragraphs > 0 && hidden == 0;
        match event {
            Event::DocType(_) => bail!("a DOCTYPE in an Office file"),
            Event::Start(e) if is_hidden(e.local_name().as_ref(), e.name().as_ref()) => hidden += 1,
            Event::End(e) if is_hidden(e.local_name().as_ref(), e.name().as_ref()) => hidden = hidden.saturating_sub(1),
            Event::Start(e) => match e.local_name().as_ref() {
                "p" | "h" => {
                    if paragraphs == 0 {
                        (paragraph_start, paragraph_hidden) = (out.len(), false);
                    }
                    paragraphs += 1;
                }
                "section" => {
                    let section_hidden = attribute(&e, "display").as_deref() == Some("none");
                    sections.push(section_hidden);
                    hidden += usize::from(section_hidden);
                }
                "hidden-paragraph" if shown => paragraph_hidden |= is_set(&e, "is-hidden"),
                _ => {}
            },
            Event::End(e) => match e.local_name().as_ref() {
                "p" | "h" => {
                    paragraphs = paragraphs.saturating_sub(1);
                    if hidden == 0 {
                        new_line(&mut out);
                    }
                    if paragraphs == 0 && paragraph_hidden {
                        out.truncate(paragraph_start);
                    }
                }
                "section" => hidden = hidden.saturating_sub(usize::from(sections.pop() == Some(true))),
                _ => {}
            },
            Event::Empty(e) if hidden == 0 => match e.local_name().as_ref() {
                "hidden-paragraph" if shown => paragraph_hidden |= is_set(&e, "is-hidden"),
                "p" | "h" => new_line(&mut out),
                "line-break" if shown => new_line(&mut out),
                "tab" if shown => out.push(' '),
                "s" if shown => {
                    let count = attribute(&e, "c").and_then(|c| c.parse::<usize>().ok()).unwrap_or(1);
                    // A space for each, but not so many that a bad count fills the memory.
                    out.extend(std::iter::repeat_n(' ', count.clamp(1, 100)));
                }
                _ => {}
            },
            Event::Text(text) if shown => {
                for c in text.xml10_content().chars() {
                    if c.is_whitespace() && c != '\u{a0}' {
                        if !out.is_empty() && !out.ends_with([' ', '\n']) {
                            out.push(' ');
                        }
                    } else {
                        out.push(c);
                    }
                }
            }
            Event::GeneralRef(r) if shown => out.extend(xml_entity(&r)),
            Event::Eof => return Ok(out),
            _ => {}
        }
    }
}

/// Whether an attribute is "true".
fn is_set(e: &quick_xml::events::BytesStart, name: &str) -> bool {
    attribute(e, name).as_deref() == Some("true")
}

/// A presentation's slides in the order they are shown, a blank line between
/// each. Hidden slides aren't read.
fn read_pptx(path: &Path) -> anyhow::Result<String> {
    let file = std::fs::File::open(path).context(t("the file could not be opened"))?;
    let archive = zip::ZipArchive::new(file).context(t("this PPTX file is damaged"))?;
    let mut pptx = Parts {
        archive,
        budget: MAX_PPTX_XML_BYTES,
        damaged: t("this PPTX file is damaged"),
        too_large: t("this PPTX file is too large to read"),
    };
    const PRESENTATION: &str = "ppt/presentation.xml";
    let presentation = pptx.part(PRESENTATION)?.context(t("this PPTX file has no slides in it"))?;
    let rels = pptx.part("ppt/_rels/presentation.xml.rels")?.context(t("this PPTX file has no slides in it"))?;
    let targets = relationships(&rels).context(pptx.damaged)?;
    let mut out = String::new();
    for id in slide_ids(&presentation).context(pptx.damaged)? {
        let Some((name, _)) = targets.get(&id).and_then(|target| epub_resolve(PRESENTATION, target)) else {
            log::warn!("PPTX slide {id} has no part");
            continue;
        };
        let Some(xml) = pptx.part(&name)? else {
            log::warn!("PPTX slide {name} is missing");
            continue;
        };
        if let Some(text) = slide_text(&xml).context(pptx.damaged)? {
            out.push_str(&text);
            out.push_str("\n\n");
        }
    }
    Ok(out)
}

/// The relationship ids of the slides, in the order they are shown, from
/// `ppt/presentation.xml`.
fn slide_ids(xml: &str) -> anyhow::Result<Vec<String>> {
    let mut reader = quick_xml::Reader::from_str(xml);
    let mut ids = Vec::new();
    loop {
        match reader.read_event()? {
            Event::DocType(_) => bail!("a DOCTYPE in an Office file"),
            // `r:id`, the relationship, not the slide's own number in `id`.
            Event::Start(e) | Event::Empty(e) if e.local_name().as_ref() == "sldId" => ids.extend(
                e.attributes()
                    .flatten()
                    .find(|a| a.key.prefix().is_some() && a.key.local_name().as_ref() == "id")
                    .and_then(|a| a.normalized_value(quick_xml::XmlVersion::Implicit1_0).ok())
                    .map(|v| v.into_owned()),
            ),
            Event::Eof => return Ok(ids),
            _ => {}
        }
    }
}

/// Each relationship's id and target, from a `.rels` part.
fn relationships(xml: &str) -> anyhow::Result<HashMap<String, String>> {
    let mut reader = quick_xml::Reader::from_str(xml);
    let mut targets = HashMap::new();
    loop {
        match reader.read_event()? {
            Event::DocType(_) => bail!("a DOCTYPE in an Office file"),
            Event::Start(e) | Event::Empty(e) if e.local_name().as_ref() == "Relationship" => {
                if let (Some(id), Some(target)) = (attribute(&e, "Id"), attribute(&e, "Target")) {
                    targets.insert(id, target);
                }
            }
            Event::Eof => return Ok(targets),
            _ => {}
        }
    }
}

/// A slide's words, a line for each paragraph, in the order its shapes are
/// drawn; a table is read a cell at a time. The slide number, date and footer
/// aren't read, as they would be the same on every slide, and nor are
/// `Fallback` elements, as in DOCX files. `None` if the slide is hidden.
fn slide_text(xml: &str) -> anyhow::Result<Option<String>> {
    const REPEATED: &[&str] = &["sldNum", "dt", "ftr"];
    let mut reader = quick_xml::Reader::from_str(xml);
    let mut out = String::new();
    let (mut in_text, mut skip) = (false, false);
    let mut fallbacks = 0usize;
    loop {
        match reader.read_event()? {
            Event::DocType(_) => bail!("a DOCTYPE in an Office file"),
            Event::Start(e) if e.local_name().as_ref() == "Fallback" => fallbacks += 1,
            Event::End(e) if e.local_name().as_ref() == "Fallback" => fallbacks = fallbacks.saturating_sub(1),
            Event::Eof => break,
            _ if fallbacks > 0 => {}
            Event::Start(e) => match e.local_name().as_ref() {
                "sld" if attribute(&e, "show").is_some_and(|s| s == "0" || s == "false") => return Ok(None),
                "sp" => skip = false,
                "ph" => skip = attribute(&e, "type").is_some_and(|t| REPEATED.contains(&t.as_str())),
                "t" => in_text = true,
                // A line break that says how its text would look isn't empty.
                "br" if !skip => out.push('\n'),
                _ => {}
            },
            Event::Empty(e) => match e.local_name().as_ref() {
                "ph" => skip = attribute(&e, "type").is_some_and(|t| REPEATED.contains(&t.as_str())),
                "br" if !skip => out.push('\n'),
                _ => {}
            },
            Event::End(e) => match e.local_name().as_ref() {
                "t" => in_text = false,
                "p" if !skip && !out.is_empty() && !out.ends_with('\n') => out.push('\n'),
                "sp" => skip = false,
                _ => {}
            },
            Event::Text(text) if in_text && !skip => out.push_str(&text.xml10_content()),
            Event::GeneralRef(r) if in_text && !skip => out.extend(xml_entity(&r)),
            _ => {}
        }
    }
    Ok(Some(out.trim_end().to_owned()))
}

/// An EPUB's or PPTX's open zip, how much more of it may be unpacked, and
/// what to say if it can't be.
struct Parts {
    archive: zip::ZipArchive<std::fs::File>,
    budget: u64,
    damaged: &'static str,
    too_large: &'static str,
}

impl Parts {
    /// One part of the file, as text. `None` if the file has no such part.
    fn part(&mut self, name: &str) -> anyhow::Result<Option<String>> {
        let part = match self.archive.by_name(name) {
            Ok(part) => part,
            Err(zip::result::ZipError::FileNotFound) => return Ok(None),
            Err(e) => {
                log::warn!("Zip part {name} could not be opened: {e}");
                bail!(self.damaged)
            }
        };
        let mut bytes = Vec::new();
        part.take(self.budget + 1).read_to_end(&mut bytes).context(self.damaged)?;
        if bytes.len() as u64 > self.budget {
            bail!(self.too_large);
        }
        self.budget -= bytes.len() as u64;
        Ok(Some(decode_text(&bytes)))
    }
}

/// The book's text in reading order, as its package document (OPF) lists its
/// files in its spine. Files marked as not in the reading order, such as
/// pop-up notes, are left out. The chapters are where its table of contents
/// says they start, which may be part way through a file.
fn read_epub(path: &Path) -> anyhow::Result<Document> {
    let file = std::fs::File::open(path).context(t("the file could not be opened"))?;
    let archive = zip::ZipArchive::new(file).context(t("this EPUB file is damaged"))?;
    let mut epub = Parts {
        archive,
        budget: MAX_EPUB_XML_BYTES,
        damaged: t("this EPUB file is damaged"),
        too_large: t("this EPUB file is too large to read"),
    };
    if let Some(xml) = epub.part("META-INF/encryption.xml")?
        && has_drm(&xml)?
    {
        bail!(t("this EPUB book is protected with DRM, so its text can't be read"));
    }
    let container = epub.part("META-INF/container.xml")?.context(t("this EPUB file has no book in it"))?;
    let opf_path = epub_rootfile(&container)?.context(t("this EPUB file has no book in it"))?;
    let opf = epub.part(&opf_path)?.context(t("this EPUB file has no book in it"))?;
    let package = epub_package(&opf)?;
    let toc = epub_toc(&mut epub, &opf_path, &package)?;
    let mut book = String::new();
    // Where each entry in the table of contents starts in `book`.
    let mut marks = Vec::new();
    for href in &package.spine {
        let Some((name, _)) = epub_resolve(&opf_path, href) else { continue };
        let Some(xhtml) = epub.part(&name)? else {
            log::warn!("EPUB chapter {name} is missing");
            continue;
        };
        let here: Vec<&TocEntry> = toc.iter().filter(|e| e.name == name).collect();
        let ids: HashSet<&str> = here.iter().filter_map(|e| e.fragment.as_deref()).collect();
        let (text, anchors) = xhtml_text(&xhtml, &ids);
        for entry in here {
            // A link to a place that isn't there marks no chapter, rather than
            // one at the start of the file.
            let at = match &entry.fragment {
                None => 0,
                Some(fragment) => match anchors.get(fragment) {
                    Some(&at) => at,
                    None => {
                        log::warn!("EPUB contents link to {name}#{fragment}, which isn't there");
                        continue;
                    }
                },
            };
            marks.push((book.len() + at, entry.label.clone()));
        }
        book.push_str(&text);
        book.push_str("\n\n");
    }
    let chapters = split_chapters(&book, marks);
    Ok(Document { text: book, chapters })
}

/// The fewest characters a chapter may have. A shorter one, such as "Chapter
/// One" with "The Storm" as its first section, goes with the one after it.
const MIN_CHAPTER_CHARS: usize = 200;

/// Cuts the book at each mark, a place a chapter starts and its title. Text
/// before the first mark is the opening pages.
fn split_chapters(book: &str, mut marks: Vec<(usize, String)>) -> Vec<Chapter> {
    marks.sort_by_key(|(at, _)| *at);
    let mut starts: Vec<(usize, Vec<String>)> = vec![(0, Vec::new())];
    for (at, title) in marks {
        let at = book.floor_char_boundary(at);
        match starts.last_mut() {
            Some((last, titles)) if *last == at => titles.push(title),
            _ => starts.push((at, vec![title])),
        }
    }
    let mut chapters: Vec<Chapter> = Vec::new();
    let mut titles = Vec::new();
    let mut text = String::new();
    for (i, (start, these)) in starts.iter().enumerate() {
        let end = starts.get(i + 1).map_or(book.len(), |(next, _)| *next);
        titles.extend(these.iter().cloned());
        text.push_str(&book[*start..end]);
        let tidied = tidy(&text);
        if tidied.chars().count() >= MIN_CHAPTER_CHARS {
            let title = if titles.is_empty() { t("Opening pages").to_owned() } else { join_titles(&titles) };
            chapters.push(Chapter { title, text: tidied });
            titles.clear();
            text.clear();
        }
    }
    // A short ending, such as "The End", goes with the chapter before it.
    let rest = tidy(&text);
    if !rest.is_empty() {
        match chapters.last_mut() {
            Some(last) => {
                last.text.push_str("\n\n");
                last.text.push_str(&rest);
            }
            None => chapters.push(Chapter { title: join_titles(&titles), text: rest }),
        }
    }
    if chapters.len() < 2 {
        chapters.clear();
    }
    chapters
}

/// "Chapter I." and "Death Trap." become "Chapter I. Death Trap.", and
/// "Part One" and "Chapter 1" become "Part One: Chapter 1".
fn join_titles(titles: &[String]) -> String {
    let mut joined = String::new();
    for title in titles.iter().filter(|t| !t.is_empty()) {
        if joined.ends_with(char::is_alphanumeric) {
            joined.push_str(": ");
        } else if !joined.is_empty() {
            joined.push(' ');
        }
        joined.push_str(title);
    }
    joined
}

/// An entry in a book's table of contents.
#[derive(Debug, PartialEq)]
struct TocEntry {
    label: String,
    /// The file in the zip it links to, and the `id` in that file, if any.
    name: String,
    fragment: Option<String>,
}

/// The table of contents: the EPUB 3 navigation document if there is one,
/// otherwise the older NCX file. A missing or broken one isn't an error, as
/// the book can still be read.
fn epub_toc(epub: &mut Parts, opf_path: &str, package: &Package) -> anyhow::Result<Vec<TocEntry>> {
    type Links = fn(&str) -> Vec<(String, String)>;
    let tocs: [(&Option<String>, Links); 2] = [(&package.nav, nav_links), (&package.ncx, ncx_links)];
    for (href, links) in tocs {
        let Some((toc_name, _)) = href.as_deref().and_then(|h| epub_resolve(opf_path, h)) else { continue };
        let Some(xml) = epub.part(&toc_name)? else { continue };
        let entries: Vec<TocEntry> = links(&xml)
            .into_iter()
            .filter_map(|(label, href)| {
                let (name, fragment) = epub_resolve(&toc_name, &href)?;
                Some(TocEntry { label, name, fragment })
            })
            .collect();
        if !entries.is_empty() {
            return Ok(entries);
        }
    }
    Ok(Vec::new())
}

/// The links in an EPUB 3 navigation document's table of contents, as
/// (label, href), at every level.
fn nav_links(xhtml: &str) -> Vec<(String, String)> {
    let mut reader = lenient_reader(xhtml);
    let mut links = Vec::new();
    let mut depth = 0usize;
    let mut toc_depth = None;
    let mut link: Option<(String, String)> = None;
    while let Ok(event) = reader.read_event() {
        match event {
            Event::Start(e) if e.local_name().as_ref() == "nav" => {
                depth += 1;
                let is_toc = attribute(&e, "type").is_some_and(|t| t.split_whitespace().any(|t| t == "toc"));
                if toc_depth.is_none() && is_toc {
                    toc_depth = Some(depth);
                }
            }
            Event::End(e) if e.local_name().as_ref() == "nav" => {
                if toc_depth == Some(depth) {
                    break;
                }
                depth = depth.saturating_sub(1);
            }
            Event::Start(e) if toc_depth.is_some() && e.local_name().as_ref() == "a" => {
                link = attribute(&e, "href").map(|href| (String::new(), href));
            }
            Event::End(e) if e.local_name().as_ref() == "a" => {
                if let Some((label, href)) = link.take() {
                    links.push((collapse(&label), href));
                }
            }
            Event::Text(t) => {
                if let Some((label, _)) = &mut link {
                    label.push_str(&t.xml10_content());
                }
            }
            Event::GeneralRef(r) => {
                if let Some((label, _)) = &mut link {
                    label.push_str(&entity(&r));
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    links
}

/// The entries in an NCX file's navigation map, as (label, href), at every
/// level.
fn ncx_links(xml: &str) -> Vec<(String, String)> {
    let mut reader = lenient_reader(xml);
    let mut links = Vec::new();
    let (mut in_map, mut in_label, mut in_text) = (false, false, false);
    let mut label = String::new();
    while let Ok(event) = reader.read_event() {
        match event {
            Event::Start(e) => match e.local_name().as_ref() {
                "navMap" => in_map = true,
                "navLabel" => {
                    in_label = true;
                    label.clear();
                }
                "text" => in_text = in_label,
                "content" if in_map => links.extend(attribute(&e, "src").map(|src| (collapse(&label), src))),
                _ => {}
            },
            Event::Empty(e) if in_map && e.local_name().as_ref() == "content" => {
                links.extend(attribute(&e, "src").map(|src| (collapse(&label), src)));
            }
            Event::End(e) => match e.local_name().as_ref() {
                "navMap" => in_map = false,
                "navLabel" => in_label = false,
                "text" => in_text = false,
                _ => {}
            },
            Event::Text(t) if in_text => label.push_str(&t.xml10_content()),
            Event::GeneralRef(r) if in_text => label.push_str(&entity(&r)),
            Event::Eof => break,
            _ => {}
        }
    }
    links
}

/// A reader for a book's XHTML, which is often not quite valid XML: an `&`
/// on its own, as in "AT&T", or a closing tag that doesn't match, is read
/// past rather than ending the chapter there.
fn lenient_reader(xml: &str) -> quick_xml::Reader<&[u8]> {
    let mut reader = quick_xml::Reader::from_str(xml);
    let config = reader.config_mut();
    config.check_end_names = false;
    config.allow_dangling_amp = true;
    config.allow_unmatched_ends = true;
    reader
}

/// Runs of spaces and line breaks become one space.
fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whether any part is encrypted other than with the font obfuscation many
/// books use, which leaves the text readable.
fn has_drm(encryption_xml: &str) -> anyhow::Result<bool> {
    const FONT_OBFUSCATION: &[&str] = &["http://www.idpf.org/2008/embedding", "http://ns.adobe.com/pdf/enc#RC"];
    let mut reader = quick_xml::Reader::from_str(encryption_xml);
    loop {
        match reader.read_event().context(t("this EPUB file is damaged"))? {
            Event::Start(e) | Event::Empty(e) if e.local_name().as_ref() == "EncryptionMethod" => {
                let algorithm = attribute(&e, "Algorithm").unwrap_or_default();
                if !FONT_OBFUSCATION.contains(&algorithm.as_str()) {
                    return Ok(true);
                }
            }
            Event::Eof => return Ok(false),
            _ => {}
        }
    }
}

/// An attribute's value, found by its name without any namespace prefix.
fn attribute(e: &quick_xml::events::BytesStart, name: &str) -> Option<String> {
    e.attributes()
        .flatten()
        .find(|a| a.key.local_name().as_ref() == name)
        .and_then(|a| a.normalized_value(quick_xml::XmlVersion::Implicit1_0).ok())
        .map(|v| v.into_owned())
}

/// Where the package document is, from `META-INF/container.xml`.
fn epub_rootfile(container_xml: &str) -> anyhow::Result<Option<String>> {
    let mut reader = quick_xml::Reader::from_str(container_xml);
    loop {
        match reader.read_event().context(t("this EPUB file is damaged"))? {
            Event::Start(e) | Event::Empty(e) if e.local_name().as_ref() == "rootfile" => {
                if let Some(path) = attribute(&e, "full-path") {
                    return Ok(Some(path));
                }
            }
            Event::Eof => return Ok(None),
            _ => {}
        }
    }
}

/// What the package document says: the addresses of the files in reading
/// order, and of the table of contents, all relative to the package document.
#[derive(Debug, Default, PartialEq)]
struct Package {
    spine: Vec<String>,
    /// The EPUB 3 navigation document.
    nav: Option<String>,
    /// The EPUB 2 table of contents.
    ncx: Option<String>,
}

fn epub_package(opf_xml: &str) -> anyhow::Result<Package> {
    let mut reader = quick_xml::Reader::from_str(opf_xml);
    let mut manifest = HashMap::new();
    let mut package = Package::default();
    let mut spine = Vec::new();
    let mut ncx_id = None;
    loop {
        match reader.read_event().context(t("this EPUB file is damaged"))? {
            Event::Start(e) | Event::Empty(e) => match e.local_name().as_ref() {
                "item" => {
                    let Some(href) = attribute(&e, "href") else { continue };
                    let properties = attribute(&e, "properties").unwrap_or_default();
                    if package.nav.is_none() && properties.split_whitespace().any(|p| p == "nav") {
                        package.nav = Some(href.clone());
                    }
                    if package.ncx.is_none()
                        && attribute(&e, "media-type").as_deref() == Some("application/x-dtbncx+xml")
                    {
                        package.ncx = Some(href.clone());
                    }
                    if let Some(id) = attribute(&e, "id") {
                        manifest.insert(id, href);
                    }
                }
                "spine" => ncx_id = attribute(&e, "toc"),
                "itemref" if attribute(&e, "linear").as_deref() != Some("no") => spine.extend(attribute(&e, "idref")),
                _ => {}
            },
            Event::Eof => break,
            _ => {}
        }
    }
    if let Some(href) = ncx_id.and_then(|id| manifest.get(&id)) {
        package.ncx = Some(href.clone());
    }
    package.spine = spine.into_iter().filter_map(|id| manifest.get(&id).cloned()).collect();
    Ok(package)
}

/// The name in the zip of a part that the part named `from` links to, and
/// the `#fragment` the link ends with, if any. `%20` and the like are decoded.
fn epub_resolve(from: &str, href: &str) -> Option<(String, Option<String>)> {
    let base = url::Url::parse("epub:/").ok()?.join(from).ok()?;
    let url = base.join(href).ok()?;
    if url.scheme() != "epub" {
        return None;
    }
    let decode = |s: &str| String::from_utf8_lossy(&percent_decode(s)).into_owned();
    let name = decode(url.path().trim_start_matches('/'));
    Some((name, url.fragment().filter(|f| !f.is_empty()).map(decode)))
}

fn percent_decode(s: &str) -> Vec<u8> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(byte) = s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

/// The words of an XHTML chapter, a line for each paragraph, heading or list
/// item. Spaces are collapsed as a browser would, and the head, scripts and
/// styles aren't read. A chapter that isn't well-formed is read as far as it
/// can be. Also where in the text each element with one of `ids` starts.
fn xhtml_text(xhtml: &str, ids: &HashSet<&str>) -> (String, HashMap<String, usize>) {
    const BLOCKS: &[&str] = &[
        "p", "div", "h1", "h2", "h3", "h4", "h5", "h6", "li", "blockquote", "section", "article", "aside", "header",
        "footer", "tr", "dt", "dd", "pre", "figcaption", "caption", "hr", "table", "ul", "ol", "dl", "body",
    ];
    const HIDDEN: &[&str] = &["head", "script", "style", "rt", "rp"];
    let mut reader = lenient_reader(xhtml);
    let mut out = String::new();
    let mut anchors = HashMap::new();
    let mut hidden = 0usize;
    let mut anchor = |e: &quick_xml::events::BytesStart, at: usize| {
        if ids.is_empty() {
            return;
        }
        // Older books mark places with `<a name>`.
        for key in ["id", "name"] {
            if let Some(id) = attribute(e, key).filter(|id| ids.contains(id.as_str())) {
                anchors.entry(id).or_insert(at);
            }
        }
    };
    let new_line = |out: &mut String| {
        let trimmed = out.trim_end_matches(' ').len();
        out.truncate(trimmed);
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
    };
    let push_text = |out: &mut String, text: &str| {
        for c in text.chars() {
            if c.is_whitespace() && c != '\u{a0}' {
                if !out.is_empty() && !out.ends_with([' ', '\n']) {
                    out.push(' ');
                }
            } else {
                out.push(c);
            }
        }
    };
    loop {
        let event = match reader.read_event() {
            Ok(event) => event,
            Err(e) => {
                log::warn!("EPUB chapter could not be read to its end: {e}");
                break;
            }
        };
        match event {
            Event::Start(e) => {
                let name = e.local_name();
                if HIDDEN.contains(&name.as_ref()) {
                    hidden += 1;
                } else if BLOCKS.contains(&name.as_ref()) || name.as_ref() == "br" {
                    new_line(&mut out);
                }
                anchor(&e, out.len());
            }
            Event::End(e) => {
                let name = e.local_name();
                if HIDDEN.contains(&name.as_ref()) {
                    hidden = hidden.saturating_sub(1);
                } else if BLOCKS.contains(&name.as_ref()) {
                    new_line(&mut out);
                } else if matches!(name.as_ref(), "td" | "th") {
                    push_text(&mut out, " ");
                }
            }
            Event::Empty(e) => {
                if matches!(e.local_name().as_ref(), "br" | "hr") {
                    new_line(&mut out);
                }
                anchor(&e, out.len());
            }
            _ if hidden > 0 => {}
            Event::Text(t) => push_text(&mut out, &t.xml10_content()),
            Event::CData(t) => push_text(&mut out, &t.xml10_content()),
            Event::GeneralRef(r) => push_text(&mut out, &entity(&r)),
            Event::Eof => break,
            _ => {}
        }
    }
    new_line(&mut out);
    let text = out.trim_end().to_owned();
    (text, anchors)
}

/// What an entity such as `&amp;`, `&iuml;` or `&#8217;` stands for in a
/// book. Older books' XHTML DOCTYPE declares all the HTML named characters.
/// One that isn't known is kept as it was written, rather than lost.
fn entity(r: &quick_xml::events::BytesRef) -> String {
    let name: &str = r;
    if name == "nbsp" {
        return " ".to_owned();
    }
    if let Some(text) = quick_xml::escape::resolve_html5_entity(name) {
        return text.to_owned();
    }
    match r.resolve_char_ref() {
        Ok(Some(c)) => c.to_string(),
        _ => format!("&{name};"),
    }
}

/// Normalises line endings, removes control characters and trims.
pub(crate) fn tidy(text: &str) -> String {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let cleaned: String = text.chars().filter(|c| !c.is_control() || matches!(c, '\n' | '\t')).collect();
    cleaned.trim().to_owned()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Write;

    /// A small DOCX file holding `document_xml`.
    pub(crate) fn docx(path: &Path, document_xml: &str) {
        let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        zip.start_file("word/document.xml", zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(document_xml.as_bytes()).unwrap();
        zip.finish().unwrap();
    }

    pub(crate) const DOCX_XML: &str = r#"<?xml version="1.0"?><w:document xmlns:w="w"><w:body>
        <w:p><w:r><w:t>Hello &amp; welcome</w:t></w:r><w:r><w:tab/><w:t xml:space="preserve">to Leicester.</w:t></w:r></w:p>
        <w:p><w:r><w:delText>Deleted words.</w:delText></w:r><w:r><w:t>Second&#8217;s line.</w:t></w:r></w:p>
        </w:body></w:document>"#;

    #[test]
    fn knows_file_kinds_whatever_their_case() {
        assert_eq!(FileKind::of_file(Path::new("a.PDF")), Some(FileKind::Pdf));
        assert_eq!(FileKind::of(Path::new("a.PDF")), Some(FileKind::Pdf));
        assert_eq!(FileKind::of(Path::new("a.JpG")), Some(FileKind::Jpeg));
        assert_eq!(FileKind::of(Path::new("a.heif")), Some(FileKind::Heif));
        assert_eq!(FileKind::of(Path::new("a.JXL")), Some(FileKind::JpegXl));
        assert_eq!(FileKind::of(Path::new("a.Csv")), Some(FileKind::Csv));
        assert_eq!(FileKind::of(Path::new("a.EPUB")), Some(FileKind::Epub));
        assert_eq!(FileKind::of(Path::new("a.Pptx")), Some(FileKind::Pptx));
        assert_eq!(FileKind::of(Path::new("a.ODT")), Some(FileKind::Odt));
        assert_eq!(FileKind::of(Path::new("a.XlSx")), Some(FileKind::Xlsx));
        assert_eq!(FileKind::of(Path::new("a.Ods")), Some(FileKind::Ods));
        assert_eq!(FileKind::of(Path::new("a.exe")), None);
        assert_eq!(FileKind::of(Path::new("noextension")), None);
        for ext in EXTENSIONS {
            assert!(FileKind::of(Path::new(&format!("a.{ext}"))).is_some());
        }
    }

    #[test]
    fn reads_docx() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.docx");
        docx(&path, DOCX_XML);
        assert_eq!(read_text(&path, FileKind::Docx).unwrap(), "Hello & welcome to Leicester.\nSecond\u{2019}s line.");
    }

    #[test]
    fn docx_breaks_and_tabs_keep_words_apart() {
        let xml = "<w:document xmlns:w=\"w\"><w:body><w:p><w:pPr><w:tabs><w:tab w:val=\"left\"/></w:tabs></w:pPr>\
                   <w:r><w:t>one</w:t><w:cr/><w:t>two</w:t><w:ptab/><w:t>three</w:t></w:r></w:p></w:body></w:document>";
        assert_eq!(docx_text(xml).unwrap(), "one\ntwo three\n");
    }

    /// A small ODT file holding `parts`, named as they are in the zip.
    pub(crate) fn odt(path: &Path, parts: &[(&str, &str)]) {
        let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        let stored = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        zip.start_file("mimetype", stored).unwrap();
        zip.write_all(b"application/vnd.oasis.opendocument.text").unwrap();
        for (name, content) in parts {
            zip.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(content.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
    }

    #[test]
    fn reads_odt() {
        let content = r#"<?xml version="1.0" encoding="UTF-8"?>
            <office:document-content xmlns:office="o" xmlns:text="t" xmlns:table="tb" xmlns:dc="dc">
            <office:automatic-styles><style:style xmlns:style="s" style:name="P1"/></office:automatic-styles>
            <office:body><office:text>
              <text:tracked-changes><text:changed-region><text:deletion><text:p>Deleted words.</text:p></text:deletion></text:changed-region></text:tracked-changes>
              <text:sequence-decls><text:sequence-decl text:name="Table"/></text:sequence-decls>
              <text:h text:outline-level="1">Fish &amp; Chips</text:h>
              <text:p>Cod   and
                 haddock<text:note text:note-class="footnote"><text:note-citation>1</text:note-citation>
                 <text:note-body><text:p>A footnote.</text:p></text:note-body></text:note>,<text:s text:c="2"/>salt<text:tab/>and<text:line-break/>vinegar&#8217;s next.</text:p>
              <text:p/>
              <text:list><text:list-item><text:p>Mushy peas<office:annotation><dc:creator>Jo</dc:creator><text:p>A comment.</text:p></office:annotation></text:p></text:list-item></text:list>
              <table:table><table:table-row><table:table-cell><text:p>Tea</text:p></table:table-cell>
                <table:table-cell><text:p>1.50</text:p></table:table-cell></table:table-row></table:table>
            </office:text></office:body></office:document-content>"#;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.odt");
        odt(&path, &[("content.xml", content)]);
        assert_eq!(
            read_text(&path, FileKind::Odt).unwrap(),
            "Fish & Chips\nCod and haddock,  salt and\nvinegar\u{2019}s next.\n\nMushy peas\nTea\n1.50"
        );
    }

    #[test]
    fn odt_hidden_text_and_pictures_titles_are_not_read() {
        let content = r#"<office:document-content xmlns:office="o" xmlns:text="t" xmlns:draw="d" xmlns:svg="s"><office:body><office:text>
            <text:p>Logo<draw:frame><svg:title>Company logo</svg:title><svg:desc>A fish.</svg:desc><draw:image/></draw:frame> here.</text:p>
            <text:p>Shown<text:hidden-text text:condition="ooow:1" text:string-value="secret">secret</text:hidden-text>.</text:p>
            <text:p>Not this<text:hidden-paragraph text:condition="ooow:1" text:is-hidden="true"/> paragraph.</text:p>
            <text:p>Nor <text:span>this</text:span><text:hidden-paragraph text:is-hidden="true">one</text:hidden-paragraph>.</text:p>
            <text:p>Title: <text:title>Fish Report</text:title></text:p>
            <text:section text:name="Hidden" text:display="none"><text:p>Hidden section.</text:p>
              <text:section text:name="Inner"><text:p>Inner section.</text:p></text:section></text:section>
            <text:section text:name="Shown"><text:p>Last.</text:p></text:section>
            </office:text></office:body></office:document-content>"#;
        assert_eq!(tidy(&odt_text(content).unwrap()), "Logo here.\nShown.\nTitle: Fish Report\nLast.");
    }

    #[test]
    fn odt_without_a_document_or_with_a_password_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.odt");
        odt(&path, &[("styles.xml", "<office:document-styles/>")]);
        assert!(read_text(&path, FileKind::Odt).unwrap_err().to_string().contains("no document"));
        let manifest = r#"<manifest:manifest xmlns:manifest="m"><manifest:file-entry manifest:full-path="content.xml">
            <manifest:encryption-data manifest:checksum-type="SHA1/1K"/></manifest:file-entry></manifest:manifest>"#;
        odt(&path, &[("META-INF/manifest.xml", manifest), ("content.xml", "\u{1}\u{2}not XML")]);
        assert!(read_text(&path, FileKind::Odt).unwrap_err().to_string().contains("password"));
    }

    /// A small PPTX file holding `slides`, named as they are in the zip, and
    /// showing them in the order given by `order`, a list of their names.
    fn pptx(path: &Path, slides: &[(&str, &str)], order: &[&str]) {
        let ids: String =
            order.iter().enumerate().map(|(i, _)| format!(r#"<p:sldId id="{}" r:id="rId{i}"/>"#, 256 + i)).collect();
        let rels: String = order
            .iter()
            .enumerate()
            .map(|(i, name)| format!(r#"<Relationship Id="rId{i}" Type="slide" Target="{name}"/>"#))
            .collect();
        let presentation = format!(
            r#"<?xml version="1.0"?><p:presentation xmlns:p="p" xmlns:r="r"><p:sldIdLst>{ids}</p:sldIdLst></p:presentation>"#
        );
        let rels = format!(r#"<?xml version="1.0"?><Relationships xmlns="rels">{rels}</Relationships>"#);
        let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        let parts = [("ppt/presentation.xml", presentation.as_str()), ("ppt/_rels/presentation.xml.rels", &rels)];
        for (name, content) in parts.iter().chain(slides) {
            zip.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(content.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
    }

    fn slide(shapes: &str) -> String {
        format!(
            r#"<?xml version="1.0"?><p:sld xmlns:p="p" xmlns:a="a"><p:cSld><p:spTree>{shapes}</p:spTree></p:cSld></p:sld>"#
        )
    }

    fn shape(placeholder: &str, paragraphs: &str) -> String {
        format!(r#"<p:sp><p:nvSpPr><p:nvPr>{placeholder}</p:nvPr></p:nvSpPr><p:txBody>{paragraphs}</p:txBody></p:sp>"#)
    }

    #[test]
    fn reads_pptx_slides_in_the_order_shown() {
        let one = slide(&format!(
            "{}{}{}",
            shape(r#"<p:ph type="title"/>"#, "<a:p><a:r><a:t>Fish &amp; Chips</a:t></a:r></a:p>"),
            shape(
                r#"<p:ph idx="1"/>"#,
                "<a:p><a:r><a:t>Cod</a:t></a:r><a:r><a:t xml:space=\"preserve\"> and haddock</a:t></a:r></a:p>\
                 <a:p/><a:p><a:r><a:t>Salt</a:t></a:r><a:br/><a:r><a:t>Vinegar&#8217;s next</a:t></a:r></a:p>"
            ),
            shape(r#"<p:ph type="sldNum" idx="12"/>"#, "<a:p><a:fld><a:t>1</a:t></a:fld></a:p>"),
        ));
        let table = slide(
            r#"<p:graphicFrame><a:graphic><a:graphicData><a:tbl><a:tr>
               <a:tc><a:txBody><a:p><a:r><a:t>Tea</a:t></a:r></a:p></a:txBody></a:tc>
               <a:tc><a:txBody><a:p><a:r><a:t>1.50</a:t></a:r></a:p></a:txBody></a:tc>
               </a:tr></a:tbl></a:graphicData></a:graphic></p:graphicFrame>"#,
        );
        let hidden =
            slide(&shape("", "<a:p><a:r><a:t>Not shown</a:t></a:r></a:p>")).replace("<p:sld ", r#"<p:sld show="0" "#);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.pptx");
        pptx(
            &path,
            &[("ppt/slides/slide1.xml", &table), ("ppt/slides/slide2.xml", &one), ("ppt/slides/slide3.xml", &hidden)],
            &["slides/slide2.xml", "slides/slide3.xml", "/ppt/slides/slide1.xml", "slides/gone.xml"],
        );
        assert_eq!(
            read_text(&path, FileKind::Pptx).unwrap(),
            "Fish & Chips\nCod and haddock\nSalt\nVinegar\u{2019}s next\n\nTea\n1.50"
        );
    }

    #[test]
    fn pptx_without_slides_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.pptx");
        pptx(&path, &[], &[]);
        assert!(read_text(&path, FileKind::Pptx).unwrap_err().to_string().contains("no text"));
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        zip.start_file("other.txt", zip::write::SimpleFileOptions::default()).unwrap();
        zip.finish().unwrap();
        assert!(read_text(&path, FileKind::Pptx).unwrap_err().to_string().contains("no slides"));
    }

    /// A small EPUB file holding `parts`, named as they are in the zip.
    fn epub(path: &Path, parts: &[(&str, &str)]) {
        let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        let stored = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        zip.start_file("mimetype", stored).unwrap();
        zip.write_all(b"application/epub+zip").unwrap();
        for (name, content) in parts {
            zip.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(content.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
    }

    const CONTAINER: &str = r#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
        <rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#;

    #[test]
    fn reads_epub_chapters_in_reading_order() {
        let opf = r#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0"><manifest>
            <item id="notes" href="text/notes.xhtml" media-type="application/xhtml+xml"/>
            <item id="two" href="text/chapter%202.xhtml" media-type="application/xhtml+xml"/>
            <item id="one" href="text/one.xhtml#start" media-type="application/xhtml+xml"/>
            <item id="css" href="../style.css" media-type="text/css"/>
            </manifest><spine><itemref idref="one"/><itemref idref="notes" linear="no"/><itemref idref="two"/></spine></package>"#;
        let one = r#"<?xml version="1.0" encoding="utf-8"?>
            <!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.1//EN" "http://www.w3.org/TR/xhtml11/DTD/xhtml11.dtd">
            <html xmlns="http://www.w3.org/1999/xhtml"><head><title>Not read</title><style>p { color: red }</style></head>
            <body><h1>Chapter&nbsp;One</h1>
              <p>It was a   <em>bright</em>
                 cold day&mdash;and the clocks<br/>were striking.</p>
              <script>alert("not read")</script>
              <p>Fish &amp; chips&#8217;s.</p></body></html>"#;
        let two = r#"<html xmlns="http://www.w3.org/1999/xhtml"><body><div><p>The end.</p></div></body></html>"#;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.epub");
        epub(
            &path,
            &[
                ("META-INF/container.xml", CONTAINER),
                ("OEBPS/content.opf", opf),
                ("OEBPS/text/one.xhtml", one),
                ("OEBPS/text/notes.xhtml", "<html><body><p>A note.</p></body></html>"),
                ("OEBPS/text/chapter 2.xhtml", two),
            ],
        );
        assert_eq!(
            read_text(&path, FileKind::Epub).unwrap(),
            "Chapter One\nIt was a bright cold day\u{2014}and the clocks\nwere striking.\nFish & chips\u{2019}s.\n\nThe end."
        );
    }

    /// A paragraph long enough to be a chapter on its own.
    fn paragraph(words: &str) -> String {
        format!("<p>{}</p>", format!("{words} ").repeat(60).trim_end())
    }

    #[test]
    fn epub_chapters_come_from_the_ncx_table_of_contents() {
        // All the chapters in one file, as Project Gutenberg books have them,
        // and the second chapter's heading on its own in the contents.
        let opf = r#"<package xmlns="http://www.idpf.org/2007/opf"><manifest>
            <item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/>
            <item id="front" href="front.xhtml" media-type="application/xhtml+xml"/>
            <item id="book" href="book.xhtml" media-type="application/xhtml+xml"/>
            </manifest><spine toc="ncx"><itemref idref="front"/><itemref idref="book"/></spine></package>"#;
        let ncx = r#"<ncx xmlns="http://www.daisy.org/z3986/2005/ncx/"><docTitle><text>Not a chapter</text></docTitle><navMap>
            <navPoint><navLabel><text>CHAPTER I.</text></navLabel><content src="book.xhtml#c1"/>
              <navPoint><navLabel><text>DEATH   TRAP.</text></navLabel><content src="book.xhtml#c1t"/></navPoint></navPoint>
            <navPoint><navLabel><text>CHAPTER II.</text></navLabel><content src="book.xhtml#c2"/></navPoint>
            <navPoint><navLabel><text>Missing</text></navLabel><content src="gone.xhtml"/></navPoint>
            </navMap></ncx>"#;
        let front = format!("<html><body>{}</body></html>", paragraph("Licence"));
        let book = format!(
            r#"<html><body><h2><a id="c1"></a>CHAPTER I.</h2><h3 id="c1t">DEATH TRAP.</h3>{}
               <p>More of <a name="c2"/>it.</p>{}<p>THE END</p></body></html>"#,
            paragraph("Rain"),
            paragraph("Dark")
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.epub");
        epub(
            &path,
            &[
                ("META-INF/container.xml", CONTAINER),
                ("OEBPS/content.opf", opf),
                ("OEBPS/toc.ncx", ncx),
                ("OEBPS/front.xhtml", &front),
                ("OEBPS/book.xhtml", &book),
            ],
        );
        let document = read(&path, FileKind::Epub).unwrap();
        let titles: Vec<&str> = document.chapters.iter().map(|c| c.title.as_str()).collect();
        assert_eq!(titles, ["Opening pages", "CHAPTER I. DEATH TRAP.", "CHAPTER II."]);
        let texts: Vec<&str> = document.chapters.iter().map(|c| c.text.as_str()).collect();
        assert!(texts[0].starts_with("Licence Licence") && !texts[0].contains("CHAPTER"), "{:?}", texts[0]);
        assert!(
            texts[1].starts_with("CHAPTER I.\nDEATH TRAP.\nRain Rain") && texts[1].ends_with("More of"),
            "{:?}",
            texts[1]
        );
        assert!(
            texts[2].starts_with("it.\nDark") && texts[2].ends_with("Dark\nTHE END"),
            "the short end goes with it: {:?}",
            texts[2]
        );
        assert!(document.text.starts_with("Licence") && document.text.ends_with("THE END"));
    }

    #[test]
    fn epub_chapters_come_from_the_epub3_navigation_document() {
        let opf = r#"<package xmlns="http://www.idpf.org/2007/opf"><manifest>
            <item id="nav" href="nav.xhtml" properties="nav" media-type="application/xhtml+xml"/>
            <item id="a" href="text/a.xhtml" media-type="application/xhtml+xml"/>
            <item id="b" href="text/b.xhtml" media-type="application/xhtml+xml"/>
            </manifest><spine><itemref idref="a"/><itemref idref="b"/></spine></package>"#;
        let nav = r#"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops"><body>
            <nav epub:type="landmarks"><ol><li><a href="text/b.xhtml">Not a chapter</a></li></ol></nav>
            <nav epub:type="toc"><ol><li><a href="text/a.xhtml">Fish &amp; Chips</a></li>
              <li><a href="text/b.xhtml"><span>The</span> Pier</a></li></ol></nav></body></html>"#;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.epub");
        let a = format!("<html><body>{}</body></html>", paragraph("Salt"));
        let b = format!("<html><body>{}</body></html>", paragraph("Waves"));
        let container = CONTAINER.replace("OEBPS/content.opf", "content.opf");
        epub(
            &path,
            &[
                ("META-INF/container.xml", &container),
                ("content.opf", opf),
                ("nav.xhtml", nav),
                ("text/a.xhtml", &a),
                ("text/b.xhtml", &b),
            ],
        );
        let chapters = read(&path, FileKind::Epub).unwrap().chapters;
        let titles: Vec<&str> = chapters.iter().map(|c| c.title.as_str()).collect();
        assert_eq!(titles, ["Fish & Chips", "The Pier"]);
        assert!(chapters[1].text.starts_with("Waves"));
    }

    #[test]
    fn chapters_survive_a_stray_ampersand_and_html_named_characters() {
        let ids = HashSet::new();
        let (text, _) = xhtml_text(
            "<html><body><p>AT&T &amp; na&iuml;ve Bront&euml; &frac12; &trade; &madeup;</p><p>Still read.</p></body></html>",
            &ids,
        );
        assert_eq!(text, "AT&T & na\u{ef}ve Bront\u{eb} \u{bd} \u{2122} &madeup;\nStill read.");
        assert_eq!(
            ncx_links(
                r#"<ncx><navMap><navPoint><navLabel><text>Caf&eacute; &amp; Co</text></navLabel><content src="a.xhtml"/></navPoint></navMap></ncx>"#
            ),
            [("Caf\u{e9} & Co".to_owned(), "a.xhtml".to_owned())]
        );
    }

    #[test]
    fn a_contents_link_to_a_missing_place_marks_no_chapter() {
        let opf = r#"<package><manifest><item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/>
            <item id="b" href="b.xhtml" media-type="application/xhtml+xml"/></manifest><spine toc="ncx"><itemref idref="b"/></spine></package>"#;
        let ncx = r#"<ncx><navMap>
            <navPoint><navLabel><text>One</text></navLabel><content src="b.xhtml#c1"/></navPoint>
            <navPoint><navLabel><text>Two</text></navLabel><content src="b.xhtml#C2"/></navPoint>
            <navPoint><navLabel><text>Three</text></navLabel><content src="b.xhtml#c3"/></navPoint></navMap></ncx>"#;
        let book = format!(
            r#"<html><body><h1 id="c1">One</h1>{}<h1 id="c2">Two</h1>{}<h1 id="c3">Three</h1>{}</body></html>"#,
            paragraph("Uno"),
            paragraph("Dos"),
            paragraph("Tres")
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.epub");
        let container = CONTAINER.replace("OEBPS/content.opf", "content.opf");
        epub(
            &path,
            &[("META-INF/container.xml", &container), ("content.opf", opf), ("toc.ncx", ncx), ("b.xhtml", &book)],
        );
        let chapters = read(&path, FileKind::Epub).unwrap().chapters;
        let titles: Vec<&str> = chapters.iter().map(|c| c.title.as_str()).collect();
        assert_eq!(titles, ["One", "Three"], "Two's link is misspelt, so it stays in One");
        assert!(chapters[0].text.contains("Dos"));
    }

    #[test]
    fn short_books_and_other_files_have_no_chapters() {
        let book = "One short chapter.\n\nAnother.";
        assert!(split_chapters(book, vec![(0, "One".into()), (20, "Two".into())]).is_empty());
        assert!(split_chapters(&"Word. ".repeat(100), Vec::new()).is_empty());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        std::fs::write(&path, "Plain text.").unwrap();
        assert_eq!(read(&path, FileKind::Txt).unwrap(), Document::plain("Plain text.".into()));
    }

    #[test]
    fn titles_are_joined_sensibly() {
        let join = |t: &[&str]| join_titles(&t.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>());
        assert_eq!(join(&["CHAPTER I.", "DEATH TRAP."]), "CHAPTER I. DEATH TRAP.");
        assert_eq!(join(&["Part One", "", "Chapter 1"]), "Part One: Chapter 1");
    }

    #[test]
    fn epub_with_drm_says_so() {
        let encryption = r#"<encryption xmlns="urn:oasis:names:tc:opendocument:xmlns:container" xmlns:enc="http://www.w3.org/2001/04/xmlenc#">
            <enc:EncryptedData><enc:EncryptionMethod Algorithm="http://www.w3.org/2001/04/xmlenc#aes128-cbc"/></enc:EncryptedData></encryption>"#;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.epub");
        epub(&path, &[("META-INF/container.xml", CONTAINER), ("META-INF/encryption.xml", encryption)]);
        assert!(read_text(&path, FileKind::Epub).unwrap_err().to_string().contains("DRM"));
        // Obfuscated fonts don't stop the text being read.
        assert!(
            !has_drm(
                &encryption
                    .replace("http://www.w3.org/2001/04/xmlenc#aes128-cbc", "http://www.idpf.org/2008/embedding")
            )
            .unwrap()
        );
    }

    #[test]
    fn resolves_epub_links() {
        let resolve =
            |from, href| epub_resolve(from, href).map(|(name, fragment)| (name, fragment.unwrap_or_default()));
        assert_eq!(
            resolve("OEBPS/content.opf", "text/a%20b.xhtml#x%201"),
            Some(("OEBPS/text/a b.xhtml".into(), "x 1".into()))
        );
        assert_eq!(resolve("content.opf", "a.xhtml"), Some(("a.xhtml".into(), String::new())));
        assert_eq!(resolve("OEBPS/content.opf", "../a.xhtml"), Some(("a.xhtml".into(), String::new())));
        assert_eq!(epub_resolve("OEBPS/content.opf", "https://example.com/a.xhtml"), None);
    }

    #[test]
    fn reads_csv_as_sentences() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.csv");
        // Saved by Excel on Windows: Windows-1252, with a pound sign.
        std::fs::write(&path, b"Item,Price\r\nTea,\xA31.50\r\nCake,\xA32.00\r\n").unwrap();
        let text = read_text(&path, FileKind::Csv).unwrap();
        assert_eq!(
            text,
            "This table has 2 rows, with the columns item and price.\nItem Tea: price 1 pound 50 pence.\nItem Cake: price 2 pounds."
        );
    }

    /// Prints the chapters and text of a real EPUB book:
    /// `E2E_EPUB=book.epub cargo test real_epub -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn real_epub() {
        let path = std::env::var("E2E_EPUB").expect("set E2E_EPUB to an EPUB file");
        let document = read(Path::new(&path), FileKind::Epub).unwrap();
        for chapter in &document.chapters {
            println!("== {} ({} words)", chapter.title, chapter.text.split_whitespace().count());
        }
        println!("{}", document.text);
    }

    /// Prints the text of a real ODT document:
    /// `E2E_ODT=letter.odt cargo test real_odt -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn real_odt() {
        let path = std::env::var("E2E_ODT").expect("set E2E_ODT to an ODT file");
        println!("{}", read_text(Path::new(&path), FileKind::Odt).unwrap());
    }

    /// Prints what a real CSV file sounds like:
    /// `E2E_CSV=table.csv cargo test real_csv -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn real_csv() {
        let path = std::env::var("E2E_CSV").expect("set E2E_CSV to a CSV file");
        println!("{}", read_text(Path::new(&path), FileKind::Csv).unwrap());
    }

    #[test]
    fn reads_pdf() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/windows-shortcuts.pdf");
        let text = read_text(&path, FileKind::Pdf).unwrap();
        // From the first page and the last, so every page is read.
        assert!(text.contains("Basic Windows Keyboard Shortcuts"), "{text:?}");
        assert!(text.contains("Turn Narrator on or off"), "{text:?}");
    }

    #[test]
    fn decodes_text_encodings() {
        assert_eq!(decode_text(b"\xEF\xBB\xBFcaf\xC3\xA9"), "café");
        assert_eq!(decode_text(b"caf\xC3\xA9"), "café");
        assert_eq!(decode_text(b"caf\xE9"), "café");
        assert_eq!(decode_text(b"\xFF\xFEh\0i\0"), "hi");
    }

    #[test]
    fn tidies_text() {
        assert_eq!(tidy("  a\r\nb\rc\u{7}\u{0}\n"), "a\nb\nc");
    }

    #[test]
    fn damaged_files_are_errors_not_crashes() {
        let dir = tempfile::tempdir().unwrap();
        for (name, kind) in [
            ("a.pdf", FileKind::Pdf),
            ("a.docx", FileKind::Docx),
            ("a.odt", FileKind::Odt),
            ("a.pptx", FileKind::Pptx),
            ("a.epub", FileKind::Epub),
            ("a.xlsx", FileKind::Xlsx),
            ("a.ods", FileKind::Ods),
        ] {
            let path = dir.path().join(name);
            std::fs::write(&path, b"this is not what it says it is").unwrap();
            assert!(read_text(&path, kind).is_err(), "{name}");
        }
        let empty = dir.path().join("empty.txt");
        std::fs::write(&empty, b"   \n").unwrap();
        assert!(read_text(&empty, FileKind::Txt).unwrap_err().to_string().contains("no text"));
        assert!(read_text(&dir.path().join("missing.txt"), FileKind::Txt).is_err());
    }

    #[test]
    fn docx_without_a_document_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.docx");
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        zip.start_file("other.txt", zip::write::SimpleFileOptions::default()).unwrap();
        zip.finish().unwrap();
        assert!(read_text(&path, FileKind::Docx).is_err());
    }

    #[test]
    fn pptx_line_breaks_with_formatting_keep_words_apart() {
        let xml = slide(&shape(
            "",
            r#"<a:p><a:r><a:t>Hello</a:t></a:r><a:br><a:rPr lang="en-GB"/></a:br><a:r><a:t>World</a:t></a:r></a:p>"#,
        ));
        assert_eq!(slide_text(&xml).unwrap().unwrap(), "Hello\nWorld");
    }

    #[test]
    fn text_kept_twice_for_older_programs_is_read_once() {
        let twice = |content: &str| {
            format!(
                "<mc:AlternateContent><mc:Choice>{content}</mc:Choice><mc:Fallback>{content}</mc:Fallback></mc:AlternateContent>"
            )
        };
        let text_box = twice("<w:txbxContent><w:p><w:r><w:t>In the box</w:t></w:r></w:p></w:txbxContent>");
        let docx = format!(
            r#"<w:document xmlns:w="w" xmlns:mc="mc"><w:p><w:r>{text_box}</w:r><w:r><w:t>After it</w:t></w:r></w:p></w:document>"#
        );
        assert_eq!(tidy(&docx_text(&docx).unwrap()), "In the box\nAfter it");
        let shapes = twice(&shape("", "<a:p><a:r><a:t>In the shape</a:t></a:r></a:p>"));
        assert_eq!(slide_text(&slide(&shapes)).unwrap().unwrap(), "In the shape");
    }

    #[test]
    fn docx_hyphens_that_do_not_break_are_read() {
        let xml = r#"<w:document xmlns:w="w"><w:p><w:r><w:t>1999</w:t><w:noBreakHyphen/><w:t>2000</w:t></w:r></w:p></w:document>"#;
        assert_eq!(docx_text(xml).unwrap(), "1999-2000\n");
    }

    #[test]
    fn epub_line_breaks_keep_words_apart_however_they_are_written() {
        for br in ["<br/>", "<br></br>", "<br>"] {
            let xhtml = format!("<html><body><p>one{br}two</p></body></html>");
            assert_eq!(xhtml_text(&xhtml, &HashSet::new()).0, "one\ntwo", "{br}");
        }
    }

    #[test]
    fn other_files_of_plain_text_are_read_as_txt() {
        let dir = tempfile::tempdir().unwrap();
        let kind = |name: &str, bytes: &[u8]| {
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            FileKind::of_file(&path)
        };
        assert_eq!(kind("notes.md", "# Caf\u{e9}\r\n\tHello".as_bytes()), Some(FileKind::Txt));
        assert_eq!(kind("script.py", b"print('caf\xe9')\n"), Some(FileKind::Txt));
        assert_eq!(kind("README", b"Hello"), Some(FileKind::Txt));
        assert_eq!(kind("utf16.log", b"\xff\xfeH\0i\0"), Some(FileKind::Txt));
        assert_eq!(kind("program.exe", b"MZ\x90\0\x03\0"), None);
        assert_eq!(kind("page.HTML", b"<p>Hello</p>"), None);
        assert_eq!(FileKind::of_file(dir.path()), None);
        assert_eq!(FileKind::of_file(&dir.path().join("missing.md")), None);
    }
}
