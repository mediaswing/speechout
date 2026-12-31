//! Reading a news article or other page from the web, for the Web Reader.
//!
//! Only the page at the address the user gives is fetched, as a browser would
//! fetch it: no scripts are run, and no pictures, adverts or trackers are
//! loaded. The article is then picked out from the menus and adverts around it
//! in the same way as Firefox's Reader View does.
//!
//! Pages are untrusted: their size, how many elements they have and how deeply
//! those are nested are limited, and only their words are used.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Duration;

use anyhow::{Context, bail};
use url::Url;

use crate::document::{decode_text, tidy};
use crate::i18n::{t, tf};
use crate::wordlist::clean_display_text;

/// Far more than any article's page, without its pictures.
const MAX_PAGE_BYTES: u64 = 10 * 1024 * 1024;
/// Working through more than this could take minutes.
const MAX_ELEMENTS: usize = 50_000;
/// The time a page takes grows with the square of how deeply its elements are
/// nested. Real pages have a few dozen levels, or hundreds if they forget to
/// close things.
const MAX_DEPTH: usize = 5_000;
/// How much of a page is searched for the encoding it says it is in. Browsers
/// look at the first 1024 bytes.
const ENCODING_BYTES: usize = 1024;

/// A page's article.
#[derive(Debug, Clone, PartialEq)]
pub struct Article {
    /// The headline, or the site's name if there isn't one.
    pub title: String,
    /// The headline and the article, a line for each paragraph.
    pub text: String,
}

/// The web address in what was typed or pasted. `https://` can be left off.
pub fn address(typed: &str) -> anyhow::Result<Url> {
    let wrong = t("that isn't a web address. It should look like https://www.example.com/news/story");
    let typed = typed.trim();
    if typed.is_empty() || typed.contains(char::is_whitespace) {
        bail!(wrong);
    }
    // An address can have another inside it, as in "example.com/?to=https://…".
    let has_scheme = typed.split_once("://").is_some_and(|(scheme, _)| !scheme.contains(['/', '?', '#']));
    let url = if has_scheme { Url::parse(typed) } else { Url::parse(&format!("https://{typed}")) };
    let url = url.context(wrong)?;
    // Without its scheme, "localhost" or a stray word would look like a site.
    let has_site = url.host_str().is_some_and(|h| has_scheme || h.contains('.'));
    if !matches!(url.scheme(), "http" | "https") || !has_site {
        bail!(wrong);
    }
    if !url.username().is_empty() || url.password().is_some() {
        bail!(t("web addresses with a user name or password in them can't be used"));
    }
    Ok(url)
}

/// The site an address is on, as messages name it.
pub fn site(url: &Url) -> String {
    url.host_str().unwrap_or_default().to_owned()
}

fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::Agent::config_builder()
            .max_redirects(10)
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_global(Some(Duration::from_secs(60)))
            .user_agent(concat!("commonspeech/", env!("CARGO_PKG_VERSION")))
            .build()
            .into()
    })
}

/// Fetches the page at `url` and finds its article. Blocks, so it runs on a
/// background thread.
pub fn read(url: &Url) -> anyhow::Result<Article> {
    let mut reply = agent()
        .get(url.as_str())
        .header("Accept", "text/html, application/xhtml+xml")
        .header("Accept-Encoding", "identity")
        .call()
        .context(t("the website could not be reached. Check the address and your internet connection"))?;
    let status = reply.status().as_u16();
    match status {
        200..=299 => {}
        404 | 410 => bail!(t("the website has no page at that address")),
        401 | 402 | 403 | 429 | 451 => bail!(tf(
            "the website wouldn't let this app read the page (HTTP error {status}). Copying its text into Free Text may work instead",
            &[("status", &status)]
        )),
        _ => bail!(tf("the website could not send the page (HTTP error {status})", &[("status", &status)])),
    }
    let kind = reply.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned();
    let kind = kind.to_ascii_lowercase();
    if !kind.is_empty() && !kind.contains("html") {
        bail!(t("that address is a file, not a web page. Download it, then use Read a File"));
    }
    if reply.body().content_length().is_some_and(|length| length > MAX_PAGE_BYTES) {
        bail!(t("the page is too large to read"));
    }
    let body = reply.body_mut().with_config().limit(MAX_PAGE_BYTES).read_to_vec().map_err(|e| {
        let why = match &e {
            ureq::Error::BodyExceedsLimit(_) => t("the page is too large to read"),
            _ => t("the page stopped arriving before it was complete"),
        };
        anyhow::Error::new(e).context(why)
    })?;
    article(&page_text(&body, &kind), &site(url))
}

/// The page as text, in the encoding that its first bytes, the server or the
/// page itself says it is in, in that order.
fn page_text(body: &[u8], content_type: &str) -> String {
    let named = |text: &str| {
        let (_, after) = text.split_once("charset")?;
        let name = after.trim_start().strip_prefix('=')?.trim_start().trim_start_matches(['"', '\'']);
        let name = name.split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ';' | '/' | '>')).next()?;
        encoding_rs::Encoding::for_label(name.as_bytes())
    };
    let start = String::from_utf8_lossy(&body[..body.len().min(ENCODING_BYTES)]).to_ascii_lowercase();
    if encoding_rs::Encoding::for_bom(body).is_none()
        && let Some(encoding) = named(content_type)
            // A page whose label could be read can't be in UTF-16, whatever it
            // says. Browsers take it to be UTF-8, as this does.
            .or_else(|| named(&start).map(encoding_rs::Encoding::output_encoding))
    {
        return encoding.decode_without_bom_handling(body).0.into_owned();
    }
    decode_text(body)
}

/// Whether a page has so many elements, or so deeply nested, that working
/// through it could take minutes. This is a rough count of its tags, made
/// before the page is parsed because parsing can be the slow part.
fn too_complex(html: &str) -> bool {
    /// Elements that hold nothing, or that end by themselves when the next
    /// one starts, so many can be open without being nested.
    const NOT_NESTED: &[&str] = &[
        "area", "base", "body", "br", "col", "colgroup", "dd", "dt", "embed", "head", "hr", "html", "img", "input",
        "li", "link", "meta", "optgroup", "option", "p", "param", "rp", "rt", "source", "tbody", "td", "tfoot", "th",
        "thead", "tr", "track", "wbr",
    ];
    let mut elements = 0;
    let mut depth = 0;
    let mut open: HashMap<String, usize> = HashMap::new();
    for tag in html.split('<').skip(1) {
        let (closing, tag) = tag.strip_prefix('/').map_or((false, tag), |tag| (true, tag));
        if !tag.starts_with(|c: char| c.is_ascii_alphabetic()) {
            continue;
        }
        let name = tag.split(|c: char| c.is_whitespace() || matches!(c, '/' | '>')).next().unwrap_or_default();
        let name = name.to_ascii_lowercase();
        if closing {
            if let Some(count) = open.get_mut(&name).filter(|count| **count > 0) {
                *count -= 1;
                depth -= 1;
            }
            continue;
        }
        elements += 1;
        // Only drawings can have elements that close themselves with "/>".
        let closes_itself = tag.split('>').next().is_some_and(|t| t.ends_with('/'))
            && ["svg", "math"].iter().any(|drawing| open.get(*drawing).is_some_and(|count| *count > 0));
        if !closes_itself && !NOT_NESTED.contains(&name.as_str()) {
            *open.entry(name).or_default() += 1;
            depth += 1;
        }
        if elements > MAX_ELEMENTS || depth > MAX_DEPTH {
            return true;
        }
    }
    false
}

/// Finds the article in a page's HTML.
fn article(html: &str, site: &str) -> anyhow::Result<Article> {
    use dom_smoothie::{Config, Readability, TextMode};
    if too_complex(html) {
        bail!(t("the page is too large to read"));
    }
    let config = Config { text_mode: TextMode::Formatted, max_elements_to_parse: MAX_ELEMENTS, ..Config::default() };
    let found = Readability::new(html, None, Some(config)).and_then(|mut page| page.parse()).map_err(|e| {
        log::warn!("No article was found: {e}");
        anyhow::anyhow!(t(
            "no article was found on that page. It may need you to sign in, or only work in a web browser"
        ))
    })?;
    let body = paragraphs(&found.text_content);
    if body.is_empty() {
        bail!(t("no article was found on that page. It may need you to sign in, or only work in a web browser"));
    }
    let title = clean_display_text(&without_invisible(&found.title)).split_whitespace().collect::<Vec<_>>().join(" ");
    // Some pages have the headline inside the article too. A first sentence
    // that only starts with the same words isn't it.
    let text =
        if title.is_empty() || body.lines().next() == Some(title.as_str()) { body } else { format!("{title}\n{body}") };
    Ok(Article { title: if title.is_empty() { site.to_owned() } else { title }, text })
}

/// Without the characters that only say where a word may or may not be split
/// at the end of a line. Voices and wordlists wouldn't know the word.
fn without_invisible(text: &str) -> String {
    text.replace(['\u{AD}', '\u{200B}', '\u{2060}', '\u{FEFF}'], "")
}

/// The lines with something to say in them. Pages have empty ones, some
/// holding only characters that can't be seen, where adverts would go.
fn paragraphs(text: &str) -> String {
    tidy(&without_invisible(text))
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|line| line.chars().any(char::is_alphanumeric))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Serves `reply`, a whole HTTP reply, to every request, returning its address.
#[cfg(test)]
pub(crate) fn mock_site(reply: Vec<u8>) -> String {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}/news/story", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let _ = stream.read(&mut [0u8; 8192]);
            let _ = stream.write_all(&reply);
        }
    });
    address
}

/// An HTTP reply holding a news story, among the things pages have around one.
#[cfg(test)]
pub(crate) fn mock_story() -> Vec<u8> {
    let paragraph = "The club has given a new contract to the young defender, who said he was delighted to sign it.";
    let html = format!(
        r#"<!DOCTYPE html><html><head><meta charset="utf-8"><title>Young defender signs new contract with the club he joined at eight | Example News</title>
        <style>p {{ color: red }}</style><script>if (1 < 2 && "<p>") {{ track("Not read") }}</script></head><body>
        <nav><ul><li><a href="/sport">Sport menu</a><li><a href="/weather">Weather menu</a></ul></nav>
        <main><h1>Young defender signs new contract with the club he joined at eight</h1><article><p>First. {paragraph}<p>Second &amp; “quoted”. {paragraph}</p>
        <div>&zwnj;</div><p>Third. {paragraph}</p><p>Last. {paragraph}</p></article></main>
        <footer><p>Cookie settings</p></footer></body></html>"#
    );
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{html}",
        html.len()
    )
    .into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fetch(reply: &str) -> anyhow::Result<Article> {
        read(&address(&mock_site(reply.replace('\n', "\r\n").into_bytes())).unwrap())
    }

    #[test]
    fn reads_web_addresses_as_people_type_them() {
        let of = |typed| address(typed).map(String::from);
        assert_eq!(of(" https://www.example.com/a?b=c \n").unwrap(), "https://www.example.com/a?b=c");
        assert_eq!(of("www.example.com/news").unwrap(), "https://www.example.com/news");
        assert_eq!(of("http://example.com").unwrap(), "http://example.com/");
        for wrong in ["", "hello", "two words.com", "file:///etc/passwd", "ftp://example.com/a", "https://"] {
            assert!(address(wrong).is_err(), "{wrong:?}");
        }
        assert!(address("https://me:secret@example.com/").is_err());
        let inside = "www.example.com/go?to=https://other.example/a";
        assert_eq!(of(inside).unwrap(), format!("https://{inside}"));
        assert_eq!(site(&address("https://www.example.com/a").unwrap()), "www.example.com");
    }

    #[test]
    fn finds_the_article_and_leaves_out_what_is_around_it() {
        let found = read(&address(&mock_site(mock_story())).unwrap()).unwrap();
        assert_eq!(found.title, "Young defender signs new contract with the club he joined at eight");
        let lines: Vec<&str> = found.text.lines().collect();
        assert_eq!(lines.len(), 5, "{lines:?}");
        assert_eq!(lines[0], "Young defender signs new contract with the club he joined at eight");
        for (line, start) in lines[1..].iter().zip(["First.", "Second & “quoted”.", "Third.", "Last."]) {
            assert!(line.starts_with(start), "{line}");
        }
        for around in ["menu", "Not read", "color", "Cookie"] {
            assert!(!found.text.contains(around), "{around}: {}", found.text);
        }
    }

    #[test]
    fn says_why_a_page_cannot_be_read() {
        let problem = |reply: &str| fetch(reply).unwrap_err().to_string();
        let empty = |status: &str, kind: &str| {
            format!("HTTP/1.1 {status}\nContent-Type: {kind}\nConnection: close\nContent-Length: 0\n\n")
        };
        assert!(problem(&empty("404 Not Found", "text/html")).contains("no page at that address"));
        assert!(problem(&empty("403 Forbidden", "text/html")).contains("HTTP error 403"));
        assert!(problem(&empty("500 Internal Server Error", "text/html")).contains("HTTP error 500"));
        assert!(problem(&empty("200 OK", "application/pdf")).contains("use Read a File"));
        assert!(problem(&empty("200 OK", "text/html")).contains("no article was found"));
        let cut_short = "HTTP/1.1 200 OK\nContent-Type: text/html\nConnection: close\nContent-Length: 999\n\n<p>Hello";
        assert!(problem(cut_short).contains("stopped arriving"));
        let huge = format!("HTTP/1.1 200 OK\nContent-Type: text/html\nContent-Length: {}\n\n<p>", MAX_PAGE_BYTES + 1);
        assert!(problem(&huge).contains("too large"));
        let undeclared = format!(
            "HTTP/1.1 200 OK\nContent-Type: text/html\nConnection: close\n\n{}",
            "x".repeat(MAX_PAGE_BYTES as usize + 1)
        );
        assert!(problem(&undeclared).contains("too large"));
    }

    #[test]
    fn follows_redirects() {
        let story = mock_site(mock_story());
        let moved = format!("HTTP/1.1 301 Moved\nLocation: {story}\nConnection: close\nContent-Length: 0\n\n");
        assert_eq!(fetch(&moved).unwrap().title, "Young defender signs new contract with the club he joined at eight");
    }

    #[test]
    fn pages_are_read_in_their_own_encoding() {
        let cafe = b"caf\xe9";
        assert_eq!(page_text(cafe, "text/html; charset=iso-8859-1"), "café");
        assert_eq!(page_text(cafe, "text/html"), "café", "the usual encoding of older pages");
        assert_eq!(page_text("café".as_bytes(), "text/html; charset=\"utf-8\""), "café");
        let (russian, ..) = encoding_rs::WINDOWS_1251.encode("<meta charset='windows-1251'><p>Привет");
        assert!(page_text(&russian, "text/html").ends_with("Привет"));
        assert_eq!(page_text(b"\xEF\xBB\xBFcaf\xC3\xA9", "text/html; charset=iso-8859-1"), "café");
    }

    #[test]
    fn a_page_that_wrongly_says_it_is_utf_16_is_still_read() {
        let page = "<meta charset=\"utf-16\"><p>café";
        assert_eq!(page_text(page.as_bytes(), "text/html"), page);
    }

    /// A page with this title, whose article starts with `first`.
    fn page(title: &str, first: &str) -> String {
        let more = "The club has given a new contract to the young defender, who was delighted to sign it. ".repeat(3);
        format!(
            "<html><head><title>{title}</title></head><body><article><p>{first} {more}</p><p>{more}</p></article></body></html>"
        )
    }

    #[test]
    fn a_headline_is_read_even_if_the_story_starts_with_the_same_words() {
        let found = article(&page("Coventry", "Coventry City won."), "example.com").unwrap();
        assert!(found.text.starts_with("Coventry\nCoventry City won."), "{}", found.text);
    }

    #[test]
    fn invisible_characters_inside_words_are_removed() {
        let found = article(&page("Head\u{AD}line", "Un\u{AD}believ\u{200B}able."), "example.com").unwrap();
        assert!(found.text.starts_with("Headline\nUnbelievable."), "{}", found.text);
    }

    #[test]
    fn pages_made_to_waste_time_are_refused_before_they_are_parsed() {
        for html in ["<div>".repeat(60_000), "<div></b>".repeat(6_000), "<b/>".repeat(6_000), "<p>".repeat(60_000)] {
            assert!(too_complex(&html), "{}", &html[..9]);
            assert!(article(&html, "example.com").unwrap_err().to_string().contains("too large"));
        }
        let drawing = format!("<svg>{}</svg>", "<path d='M0 0'/>".repeat(6_000));
        for html in ["<p>One<br>".repeat(6_000), "<div><b>One</b></div>".repeat(6_000), drawing] {
            assert!(!too_complex(&html), "{}", &html[..9]);
        }
    }

    /// `E2E_URL=https://… cargo test real_web_page -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn real_web_page() {
        let url = address(&std::env::var("E2E_URL").expect("set E2E_URL to a web address")).unwrap();
        let found = read(&url).unwrap();
        println!("{}\n\n{}", found.title, found.text);
    }
}
