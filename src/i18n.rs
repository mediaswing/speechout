//! The app's own words in the user's language: its buttons, labels, messages
//! and errors. The text of documents, and what the voices say, isn't changed.
//!
//! Text is written in English in the code, wrapped in [`t`], or [`tf`] when it
//! has values to fill in, such as `tf("Opening {name}.", &[("name", &name)])`.
//! A translation is an XML file pairing each English text with its translation:
//!
//! ```xml
//! <translation language="cy" name="Cymraeg">
//!   <message>
//!     <english>Opening {name}.</english>
//!     <translated>Yn agor {name}.</translated>
//!   </message>
//! </translation>
//! ```
//!
//! Welsh is built in. Anyone can add a language, or improve one, by putting a
//! file in the `translations` folder beside the settings: a file for a language
//! the app has replaces the built-in one. Text a translation leaves out, or
//! whose `{name}` placeholders don't match the English, stays in English. The
//! template, with every English text and nothing translated, is
//! `assets/translations/template.xml`; the Settings tab can save a copy.
//!
//! The language is the computer's, if there is a translation for it, unless
//! another is chosen on the Settings tab.

use std::collections::{BTreeSet, HashMap};
use std::fmt::Display;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use anyhow::{Context, bail};
use quick_xml::events::Event;

/// The built-in translations, as (language code, XML).
const BUILT_IN: &[(&str, &str)] = &[("cy", include_str!("../assets/translations/cy.xml"))];

/// Every English text, with nothing translated, for making a new translation.
pub const TEMPLATE: &str = include_str!("../assets/translations/template.xml");

/// The translation in use. `None` is English.
static CURRENT: RwLock<Option<Arc<Catalogue>>> = RwLock::new(None);

/// One language's translations.
#[derive(Debug)]
struct Catalogue {
    code: String,
    /// Each English text's translation. The texts are kept for as long as the
    /// app runs, so [`t`] can hand them out like the English ones. Changing
    /// language keeps the old ones too, which is a few kilobytes each time.
    entries: HashMap<String, &'static str>,
}

/// A language the app can be shown in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Language {
    /// A language code such as `cy` or `pt-BR`.
    pub code: String,
    /// The language's name in that language, such as "Cymraeg".
    pub name: String,
    from: From,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum From {
    English,
    BuiltIn(&'static str),
    File(PathBuf),
}

/// The translation of `english`, or `english` if there isn't one.
pub fn t(english: &'static str) -> &'static str {
    let current = CURRENT.read().unwrap_or_else(|e| e.into_inner());
    current.as_ref().and_then(|c| c.entries.get(english).copied()).unwrap_or(english)
}

/// [`t`], with each `{name}` in the text replaced by its value.
pub fn tf(english: &'static str, values: &[(&str, &dyn Display)]) -> String {
    fill(t(english), values)
}

/// Fills in the text in one pass, so a value that itself contains something
/// like `{name}`, as a file name can, is left as it is.
fn fill(text: &str, values: &[(&str, &dyn Display)]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let value = after.find('}').and_then(|end| {
            let name = &after[..end];
            values.iter().find(|(n, _)| *n == name).map(|(_, v)| (v.to_string(), end))
        });
        match value {
            Some((value, end)) => {
                out.push_str(&value);
                rest = &after[end + 1..];
            }
            None => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// The code of the language in use: `en` for English.
pub fn current() -> String {
    let current = CURRENT.read().unwrap_or_else(|e| e.into_inner());
    current.as_ref().map_or_else(|| "en".to_owned(), |c| c.code.clone())
}

/// Where people put translations of their own.
pub fn folder() -> PathBuf {
    crate::store::data_dir().join("translations")
}

/// English, the built-in translations and any in [`folder`], sorted by name
/// after English. A file replaces a built-in translation for its language.
pub fn available() -> Vec<Language> {
    languages(&folder())
}

fn languages(folder: &Path) -> Vec<Language> {
    let mut found: Vec<Language> = Vec::new();
    for (code, xml) in BUILT_IN {
        match header(xml) {
            Ok((_, name)) => found.push(Language { code: (*code).to_owned(), name, from: From::BuiltIn(xml) }),
            Err(e) => log::error!("The built-in {code} translation can't be read: {e:#}"),
        }
    }
    let mut files: Vec<PathBuf> =
        std::fs::read_dir(folder).map(|dir| dir.flatten().map(|e| e.path()).collect()).unwrap_or_default();
    files.retain(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("xml")));
    files.sort();
    for path in files {
        let header = std::fs::read_to_string(&path).map_err(anyhow::Error::from).and_then(|xml| header(&xml));
        match header {
            Ok((code, _)) if code.eq_ignore_ascii_case("en") => {
                log::warn!("Ignored {}: English is the app's own language", path.display());
            }
            Ok((code, name)) => {
                found.retain(|l| !l.code.eq_ignore_ascii_case(&code));
                found.push(Language { code, name, from: From::File(path) });
            }
            Err(e) => log::warn!("Ignored the translation {}: {e:#}", path.display()),
        }
    }
    found.sort_by_key(|l| l.name.to_lowercase());
    found.insert(0, Language { code: "en".to_owned(), name: "English".to_owned(), from: From::English });
    found
}

/// The computer's preferred languages that the app has, best first, such as
/// `cy` for a computer set to `cy-GB`.
pub fn system_language(available: &[Language]) -> Option<&Language> {
    sys_locale::get_locales().find_map(|locale| best_match(available, &locale))
}

/// The language for a locale such as `cy-GB` or `pt_BR.UTF-8`: an exact match,
/// or failing that one for the same language anywhere.
fn best_match<'a>(available: &'a [Language], locale: &str) -> Option<&'a Language> {
    let locale = locale.split(['.', '@']).next().unwrap_or_default().replace('_', "-");
    let base = locale.split('-').next().unwrap_or_default();
    available
        .iter()
        .find(|l| l.code.eq_ignore_ascii_case(&locale))
        .or_else(|| available.iter().find(|l| l.code.eq_ignore_ascii_case(base)))
        .or_else(|| available.iter().find(|l| l.code.split('-').next().is_some_and(|c| c.eq_ignore_ascii_case(base))))
}

/// Uses `language`, or the computer's language if `language` is empty. A
/// language without a translation, or one that can't be read, falls back to
/// English, and the error says why.
pub fn set_language(language: &str) -> anyhow::Result<()> {
    let available = available();
    let chosen = if language.is_empty() {
        system_language(&available)
    } else {
        available.iter().find(|l| l.code.eq_ignore_ascii_case(language))
    };
    let catalogue = match chosen {
        None if language.is_empty() => Ok(None),
        None => Err(anyhow::anyhow!(tf("there is no {language} translation", &[("language", &language)]))),
        Some(l) => load(l).map(|c| c.map(Arc::new)),
    };
    let mut current = CURRENT.write().unwrap_or_else(|e| e.into_inner());
    match catalogue {
        Ok(catalogue) => {
            log::info!("Language: {}", catalogue.as_ref().map_or("en", |c| c.code.as_str()));
            *current = catalogue;
            Ok(())
        }
        Err(e) => {
            *current = None;
            Err(e)
        }
    }
}

fn load(language: &Language) -> anyhow::Result<Option<Catalogue>> {
    let xml = match &language.from {
        From::English => return Ok(None),
        From::BuiltIn(xml) => (*xml).to_owned(),
        From::File(path) => {
            std::fs::read_to_string(path).with_context(|| tf("could not read {path}", &[("path", &path.display())]))?
        }
    };
    let parsed = parse(&xml)?;
    let mut entries = HashMap::new();
    for (english, translated) in parsed.messages {
        if translated.is_empty() {
            continue;
        }
        if placeholders(&english) != placeholders(&translated) {
            log::warn!(
                "The {} translation of {english:?} has different {{placeholders}}, so it isn't used",
                parsed.code
            );
            continue;
        }
        entries.insert(english, &*Box::leak(translated.into_boxed_str()));
    }
    Ok(Some(Catalogue { code: language.code.clone(), entries }))
}

/// The `{name}` placeholders in a text.
fn placeholders(text: &str) -> BTreeSet<&str> {
    let mut found = BTreeSet::new();
    let mut rest = text;
    while let Some(start) = rest.find('{') {
        rest = &rest[start + 1..];
        let Some(end) = rest.find('}') else { break };
        let name = &rest[..end];
        if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            found.insert(name);
        }
        rest = &rest[end + 1..];
    }
    found
}

/// A translation file, as read.
#[derive(Debug)]
struct Parsed {
    code: String,
    name: String,
    /// Each English text and its translation, which can be empty.
    messages: Vec<(String, String)>,
}

/// Just the language code and name, without the messages.
fn header(xml: &str) -> anyhow::Result<(String, String)> {
    let parsed = parse(xml)?;
    Ok((parsed.code, parsed.name))
}

fn parse(xml: &str) -> anyhow::Result<Parsed> {
    // A file saved on Windows, or a built-in one checked out there, can have
    // CRLF line endings, but the texts in the code have only line feeds.
    let xml = xml.replace("\r\n", "\n");

    #[derive(PartialEq)]
    enum In {
        Nothing,
        English,
        Translated,
    }
    let mut reader = quick_xml::Reader::from_str(&xml);
    let mut parsed: Option<Parsed> = None;
    let (mut english, mut translated) = (None::<String>, None::<String>);
    let mut inside = In::Nothing;
    loop {
        match reader.read_event().context(t("it isn't valid XML"))? {
            Event::DocType(_) => bail!(t("it has a DOCTYPE, which translations can't have")),
            Event::Start(e) | Event::Empty(e) if e.local_name().as_ref() == "translation" => {
                let code = attribute(&e, "language").unwrap_or_default();
                let valid =
                    !code.is_empty() && code.len() <= 20 && code.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
                if !valid {
                    bail!(t("its <translation> needs a language code, such as language=\"cy\""));
                }
                let name = attribute(&e, "name").filter(|n| !n.trim().is_empty()).unwrap_or_else(|| code.clone());
                parsed = Some(Parsed { code, name: name.trim().to_owned(), messages: Vec::new() });
            }
            Event::Start(e) => match e.local_name().as_ref() {
                "message" => (english, translated) = (None, None),
                "english" => (inside, english) = (In::English, Some(String::new())),
                "translated" => (inside, translated) = (In::Translated, Some(String::new())),
                _ => {}
            },
            Event::End(e) => match e.local_name().as_ref() {
                "english" | "translated" => inside = In::Nothing,
                "message" => {
                    let Some(parsed) = parsed.as_mut() else { bail!(t("a <message> is outside <translation>")) };
                    if let Some(english) = english.take() {
                        parsed.messages.push((english, translated.take().unwrap_or_default()));
                    }
                }
                _ => {}
            },
            Event::Text(text) => {
                let text = text.xml10_content();
                match inside {
                    In::English => english.get_or_insert_default().push_str(&text),
                    In::Translated => translated.get_or_insert_default().push_str(&text),
                    In::Nothing => {}
                }
            }
            Event::CData(text) => {
                let text = text.xml10_content();
                match inside {
                    In::English => english.get_or_insert_default().push_str(&text),
                    In::Translated => translated.get_or_insert_default().push_str(&text),
                    In::Nothing => {}
                }
            }
            Event::GeneralRef(r) => {
                let c = match &*r {
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "apos" => Some('\''),
                    "quot" => Some('"'),
                    _ => r.resolve_char_ref().ok().flatten(),
                };
                let Some(c) = c else { bail!(tf("it uses &{entity};, which XML doesn't know", &[("entity", &&*r)])) };
                match inside {
                    In::English => english.get_or_insert_default().push(c),
                    In::Translated => translated.get_or_insert_default().push(c),
                    In::Nothing => {}
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    parsed.context(t("it has no <translation> element"))
}

fn attribute(e: &quick_xml::events::BytesStart, name: &str) -> Option<String> {
    e.attributes()
        .flatten()
        .find(|a| a.key.local_name().as_ref() == name)
        .and_then(|a| a.normalized_value(quick_xml::XmlVersion::Implicit1_0).ok())
        .map(|v| v.into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<translation language="xx" name=" Testish ">
  <message><english>Ready.</english><translated>Barod.</translated></message>
  <message><english>Opening {name}.</english><translated>Yn agor {name}.</translated></message>
  <message><english>Found {count} models.</english><translated>Wedi dod o hyd i {nifer}.</translated></message>
  <message><english>Saved.</english><translated></translated></message>
  <message><english>Tom &amp; Jerry</english><translated><![CDATA[Twm & Siôn]]></translated></message>
</translation>"#;

    #[test]
    fn reads_a_translation() {
        let parsed = parse(SAMPLE).unwrap();
        assert_eq!((parsed.code.as_str(), parsed.name.as_str()), ("xx", "Testish"));
        assert_eq!(parsed.messages.len(), 5);
        assert_eq!(parsed.messages[4], ("Tom & Jerry".to_owned(), "Twm & Siôn".to_owned()));
    }

    #[test]
    fn leaves_out_empty_and_mismatched_translations() {
        let language = Language { code: "xx".to_owned(), name: "Testish".to_owned(), from: From::BuiltIn(SAMPLE) };
        let catalogue = load(&language).unwrap().unwrap();
        assert_eq!(catalogue.entries.get("Ready."), Some(&"Barod."));
        assert_eq!(catalogue.entries.get("Opening {name}."), Some(&"Yn agor {name}."));
        assert!(!catalogue.entries.contains_key("Found {count} models."), "placeholders differ");
        assert!(!catalogue.entries.contains_key("Saved."), "nothing translated");
    }

    #[test]
    fn welsh_is_built_in() {
        let languages = languages(Path::new("/nonexistent"));
        let welsh = languages.iter().find(|l| l.code == "cy").expect("Welsh is listed");
        assert_eq!(welsh.name, "Cymraeg");
        let catalogue = load(welsh).unwrap().unwrap();
        assert_eq!(catalogue.entries.get("Settings"), Some(&"Gosodiadau"));
        assert_eq!(catalogue.entries.get("Opening {name}."), Some(&"Yn agor {name}."));
    }

    #[test]
    fn crlf_line_endings_are_read_as_line_feeds() {
        let xml = "<translation language=\"xx\">\r\n<message><english>A\r\n\r\nB</english>\
                   <translated>C\r\n\r\nD</translated></message></translation>";
        assert_eq!(parse(xml).unwrap().messages, [("A\n\nB".to_owned(), "C\n\nD".to_owned())]);
    }

    #[test]
    fn fills_in_values() {
        assert_eq!(fill("Yn agor {name} ({name}).", &[("name", &"a.pdf")]), "Yn agor a.pdf (a.pdf).");
        assert_eq!(fill("{count} of {total}", &[("count", &3), ("total", &10)]), "3 of 10");
        // A value is never filled in itself, and unknown braces stay.
        let values: &[(&str, &dyn Display)] = &[("name", &"{words}.pdf"), ("words", &5)];
        assert_eq!(fill("{name}: {words} words {other}", values), "{words}.pdf: 5 words {other}");
        assert_eq!(fill("{name", &[("name", &"x")]), "{name");
    }

    #[test]
    fn rejects_files_that_arent_translations() {
        assert!(parse("<translation>").is_err(), "no language code");
        assert!(parse("<html/>").is_err());
        assert!(parse(r#"<!DOCTYPE x [<!ENTITY a "b">]><translation language="xx"/>"#).is_err());
    }

    #[test]
    fn files_add_languages_and_replace_built_in_ones() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("de.xml"), r#"<translation language="de" name="Deutsch"/>"#).unwrap();
        std::fs::write(dir.path().join("cy.xml"), r#"<translation language="cy" name="Cymraeg (mine)"/>"#).unwrap();
        std::fs::write(dir.path().join("en.xml"), r#"<translation language="en" name="Mine"/>"#).unwrap();
        std::fs::write(dir.path().join("broken.xml"), "<translation>").unwrap();
        std::fs::write(dir.path().join("notes.txt"), "not a translation").unwrap();
        let names: Vec<String> = languages(dir.path()).into_iter().map(|l| l.name).collect();
        assert_eq!(names, ["English", "Cymraeg (mine)", "Deutsch"]);
    }

    #[test]
    fn matches_locales_to_languages() {
        let langs = |codes: &[&str]| -> Vec<Language> {
            codes
                .iter()
                .map(|c| Language { code: (*c).to_owned(), name: (*c).to_owned(), from: From::English })
                .collect()
        };
        let available = langs(&["en", "cy", "pt-BR", "fr"]);
        let code = |locale| best_match(&available, locale).map(|l| l.code.as_str());
        assert_eq!(code("cy-GB"), Some("cy"));
        assert_eq!(code("cy_GB.UTF-8"), Some("cy"));
        assert_eq!(code("pt-BR"), Some("pt-BR"));
        assert_eq!(code("pt-PT"), Some("pt-BR"));
        assert_eq!(code("FR"), Some("fr"));
        assert_eq!(code("de-DE"), None);
    }

    /// Every text passed to `t` or `tf` in the source, in the order first used.
    fn texts_in_source() -> Vec<String> {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        let mut dirs = vec![src];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    files.push(path);
                }
            }
        }
        files.sort();
        let call = regex::Regex::new(r"(?:^|[^A-Za-z0-9_.:]|i18n::)tf?\(").unwrap();
        let mut texts = Vec::new();
        let mut problems = Vec::new();
        for path in files {
            // Windows checkouts can have CRLF line endings.
            let mut source = std::fs::read_to_string(&path).unwrap().replace("\r\n", "\n");
            // This module's documentation and tests show calls with example texts.
            if path.ends_with("i18n.rs") {
                source.truncate(source.find("#[cfg(test)]\nmod tests").unwrap());
                source = source.lines().filter(|l| !l.trim_start().starts_with("//")).collect::<Vec<_>>().join("\n");
            }

            for m in call.find_iter(&source) {
                let rest = source[m.end()..].trim_start();
                match rust_string(rest) {
                    Some(text) => {
                        if !texts.contains(&text) {
                            texts.push(text);
                        }
                    }
                    // Only here can t and tf be passed text that isn't a literal.
                    None if path.ends_with("i18n.rs") => {}
                    None => {
                        let line = source[..m.start()].lines().count();

                        problems.push(format!("{}:{line}: t and tf need a plain \"string literal\"", path.display()));
                    }
                }
            }
        }
        assert!(problems.is_empty(), "{}", problems.join("\n"));
        texts
    }

    /// The text of the Rust string literal `source` starts with.
    fn rust_string(source: &str) -> Option<String> {
        let mut chars = source.strip_prefix('"')?.chars().peekable();
        let mut out = String::new();
        while let Some(c) = chars.next() {
            match c {
                '"' => return Some(out),
                '\\' => match chars.next()? {
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    '\\' => out.push('\\'),
                    '"' => out.push('"'),
                    '\'' => out.push('\''),
                    '0' => out.push('\0'),
                    'u' => {
                        let hex: String = chars.by_ref().skip(1).take_while(|c| *c != '}').collect();
                        out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                    }
                    '\n' => {
                        while chars.peek().is_some_and(|c| c.is_whitespace()) {
                            chars.next();
                        }
                    }
                    _ => return None,
                },
                c => out.push(c),
            }
        }
        None
    }

    fn escape(text: &str) -> String {
        text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
    }

    fn template(texts: &[String]) -> String {
        let mut xml = String::from(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <!-- A template for translating Common Speech Output. Set the language code\n     \
             (such as de or pt-BR) and the language's own name below, put each\n     \
             translation in its <translated> element, keep every {placeholder} as it\n     \
             is, and save the file in the translations folder beside the app's\n     \
             settings. Messages left empty stay in English. -->\n\
             <translation language=\"xx\" name=\"Language name\">\n",
        );
        for text in texts {
            xml.push_str(&format!(
                "  <message>\n    <english>{}</english>\n    <translated></translated>\n  </message>\n",
                escape(text)
            ));
        }
        xml.push_str("</translation>\n");
        xml
    }

    /// The template must list exactly the texts in the code. Run the tests
    /// with UPDATE_TRANSLATIONS=1 to rewrite it after changing them.
    #[test]
    fn template_matches_the_code() {
        let expected = template(&texts_in_source());
        if std::env::var_os("UPDATE_TRANSLATIONS").is_some() {
            let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/translations/template.xml");
            std::fs::write(path, &expected).unwrap();
            return;
        }
        assert!(
            TEMPLATE.replace("\r\n", "\n") == expected,
            "assets/translations/template.xml is out of date: run `UPDATE_TRANSLATIONS=1 cargo test i18n` and \
             update the built-in translations"
        );
        // And it is a translation file the app can read.
        let parsed = parse(TEMPLATE).unwrap();
        assert_eq!(parsed.messages.len(), texts_in_source().len());
    }

    /// Every built-in translation translates every text, with the same
    /// placeholders, and nothing the code no longer has.
    #[test]
    fn built_in_translations_are_complete() {
        let texts: BTreeSet<String> = texts_in_source().into_iter().collect();
        for (code, xml) in BUILT_IN {
            let parsed = parse(xml).unwrap();
            assert_eq!(&parsed.code, code);
            let mut seen = BTreeSet::new();
            let mut problems = Vec::new();
            for (english, translated) in &parsed.messages {
                if !seen.insert(english.clone()) {
                    problems.push(format!("listed twice: {english:?}"));
                }
                if !texts.contains(english) {
                    problems.push(format!("no longer in the code: {english:?}"));
                } else if translated.trim().is_empty() {
                    problems.push(format!("not translated: {english:?}"));
                } else if placeholders(english) != placeholders(translated) {
                    problems.push(format!("placeholders differ: {english:?} -> {translated:?}"));
                }
            }
            for missing in texts.difference(&seen) {
                problems.push(format!("missing: {missing:?}"));
            }
            assert!(problems.is_empty(), "{code}.xml:\n{}", problems.join("\n"));
        }
    }
}
