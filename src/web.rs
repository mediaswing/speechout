//! Web pages, such as news articles: fetches a page and keeps only its
//! article, as a browser's reader view does, without the menus, adverts and
//! links to other stories around it.

use std::collections::HashSet;
use std::sync::OnceLock;
use std::time::Duration;

use anyhow::{Context, bail};
use dom_smoothie::{Config, Readability, TextMode};
use ureq::ResponseExt;
use url::Url;

use crate::document::{self, Document};
use crate::i18n::{t, tf};

/// The most of a page that is downloaded. News pages are rarely over 2 MB.
const MAX_PAGE_BYTES: u64 = 20 * 1024 * 1024;

/// Fewer words than this aren't an article: when a page has none, what is
/// found instead is a menu, or a message saying to subscribe or sign in.
const MIN_ARTICLE_WORDS: usize = 20;

/// Lines that only mark where an advert goes, as some sites leave in the text.
const AD_LABELS: &[&str] = &[
    "ad",
    "advert",
    "advertisement",
    "reg ad",
    "sponsored",
    "sponsored content",
    "article continues below",
    "story continues below",
    "story continues below advertisement",
];

/// The address of the page to read, from what was typed. An address without
/// `https://` or `http://` is given `https://`, as a browser does.
pub fn address(typed: &str) -> anyhow::Result<Url> {
    let typed = typed.trim();
    let not_an_address = || {
        anyhow::anyhow!(tf(
            "\"{address}\" isn't a web address. Type one such as https://www.example.com/news/story",
            &[("address", &typed)],
        ))
    };
    // A scheme is letters, digits, "+", "-" and ".", starting with a letter,
    // so "example.com/go?to=https://x" has none.
    let has_scheme = typed.split_once("://").is_some_and(|(scheme, _)| {
        scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    });
    let url = if has_scheme { Url::parse(typed) } else { Url::parse(&format!("https://{typed}")) }
        .map_err(|_| not_an_address())?;
    if !matches!(url.scheme(), "http" | "https") {
        bail!(t("only web pages, whose addresses start with https:// or http://, can be read"));
    }
    // A word on its own, such as "news", isn't taken for a website's name
    // unless https:// or http:// is typed before it, as for an intranet.
    match url.host_str() {
        Some(host) if has_scheme || host.contains('.') || host == "localhost" || url.host().is_some_and(is_ip) => {
            Ok(url)
        }
        _ => Err(not_an_address()),
    }
}

fn is_ip(host: url::Host<&str>) -> bool {
    matches!(host, url::Host::Ipv4(_) | url::Host::Ipv6(_))
}

fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::Agent::config_builder()
            // News sites often send a page on to its latest address.
            .max_redirects(10)
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_global(Some(Duration::from_secs(60)))
            .user_agent(concat!(
                "commonspeech/",
                env!("CARGO_PKG_VERSION"),
                " (+https://github.com/mediaswing/speechout)"
            ))
            .build()
            .into()
    })
}

/// Fetches the page at `url` and returns its article, titled. Blocks, so it
/// runs on a background thread.
pub fn read(url: &Url) -> anyhow::Result<Document> {
    let mut reply =
        agent().get(url.as_str()).header("Accept", "text/html,application/xhtml+xml;q=0.9,*/*;q=0.1").call().map_err(
            |e| {
                log::info!("Fetching a web page failed: {e}");
                anyhow::anyhow!(match e {
                    ureq::Error::HostNotFound => {
                        t("the website could not be found. Check the address, and that this computer is online")
                    }
                    ureq::Error::Timeout(_) => t("the website took too long to answer. Try again later"),
                    ureq::Error::TooManyRedirects | ureq::Error::RedirectFailed => {
                        t("the website kept sending the page on to other addresses")
                    }
                    _ => t("the website could not be reached. Check that this computer is online"),
                })
            },
        )?;
    let status = reply.status().as_u16();
    if !(200..300).contains(&status) {
        log::info!("Fetching a web page returned HTTP {status}");
        bail!(match status {
            401..=403 => t(
                "the website wouldn't show the page. It may be only for subscribers or people signed in, or not let apps read it"
            )
            .to_owned(),
            404 | 410 => t("there is no page at this address. Check that it was typed or pasted in full").to_owned(),
            429 => t("the website is too busy to answer. Try again later").to_owned(),
            500..=599 => t("the website had a problem showing the page. Try again later").to_owned(),
            _ => tf("the website answered with error {code}", &[("code", &status)]),
        });
    }
    let content_type =
        reply.headers().get("Content-Type").and_then(|v| v.to_str().ok()).unwrap_or_default().to_ascii_lowercase();
    let mime = content_type.split(';').next().unwrap_or_default().trim();
    if mime == "application/pdf" {
        bail!(t("this address is a PDF file, not a web page. Download it, then read it with Read a File"));
    }
    if !mime.is_empty() && !matches!(mime, "text/html" | "application/xhtml+xml") {
        bail!(t("this address isn't a web page"));
    }
    let final_url = reply.get_uri().to_string();
    let bytes = reply.body_mut().with_config().limit(MAX_PAGE_BYTES).read_to_vec().map_err(|e| {
        log::info!("Downloading a web page failed: {e}");
        anyhow::anyhow!(match e {
            ureq::Error::BodyExceedsLimit(_) => t("the page is larger than 20 MB"),
            _ => t("the page could not be downloaded in full. Check that this computer is online"),
        })
    })?;
    let html = decode(&bytes, &content_type);
    article(&html, Url::parse(&final_url).as_ref().unwrap_or(url))
}

/// The page's text, in the character set the server or the page names, or
/// UTF-8 if neither does.
fn decode(bytes: &[u8], content_type: &str) -> String {
    let from_header = content_type
        .split(';')
        .filter_map(|p| p.trim().strip_prefix("charset="))
        .next()
        .map(|c| c.trim_matches(['"', '\'']).to_owned());
    let from_page = || {
        // The character set must be named near the start of the page.
        let start = String::from_utf8_lossy(&bytes[..bytes.len().min(4096)]).into_owned();
        static META: OnceLock<regex::Regex> = OnceLock::new();
        let meta = META.get_or_init(|| regex::Regex::new(r#"(?i)<meta[^>]+charset\s*=\s*["']?([\w:.-]+)"#).unwrap());
        meta.captures(&start).map(|c| c[1].to_owned())
    };
    let encoding = match from_header.and_then(|label| encoding_rs::Encoding::for_label(label.as_bytes())) {
        Some(encoding) => encoding,
        // A page that could name its character set in readable text isn't
        // UTF-16, whatever it says, so browsers take that to mean UTF-8.
        None => from_page()
            .and_then(|label| encoding_rs::Encoding::for_label(label.as_bytes()))
            .map_or(encoding_rs::UTF_8, |e| e.output_encoding()),
    };
    // A byte order mark, if there is one, overrides both.
    encoding.decode(bytes).0.into_owned()
}

/// The article in a page's HTML, with its title first. `url` is where the
/// page came from.
pub(crate) fn article(html: &str, url: &Url) -> anyhow::Result<Document> {
    let no_article = || {
        anyhow::anyhow!(t(
            "no article could be found on this page. It may be only for subscribers or people signed in, or made by scripts this app can't run"
        ))
    };
    let page = dom_query::Document::from(html);
    let promotions = remove_promotions(&page);
    let config = Config { text_mode: TextMode::Formatted, ..Default::default() };
    let mut readability = Readability::with_document(page, Some(url.as_str()), Some(config))
        .context(t("this web page could not be read"))?;
    let found = readability.parse().map_err(|e| {
        log::info!("No article found in a web page: {e}");
        no_article()
    })?;
    let body = clean(&found.text_content, &promotions);
    if body.split_whitespace().count() < MIN_ARTICLE_WORDS {
        return Err(no_article());
    }
    let title = document::tidy(&words(&found.title));
    let title = if title.is_empty() { url.host_str().unwrap_or_default().to_owned() } else { title };
    let text = if body.starts_with(&title) { body } else { format!("{title}\n\n{body}") };
    Ok(Document { text, title: Some(title), ..Default::default() })
}

/// Takes out the site's own promotions that sit among an article's paragraphs
/// and look like part of it, so the reader view would keep them: a paragraph
/// that is only a link to sign up for a newsletter, and one asking you to make
/// the site a preferred source on Google, as Reach's local papers, such as
/// Coventry Live and the Manchester Evening News, have.
///
/// Their box asking you to make the site a favourite on Google News is left
/// in, as taking it out can change which part of the page the reader view
/// takes for the article. Instead, the text of each part of it is given, to
/// leave out of the article.
fn remove_promotions(page: &dom_query::Document) -> HashSet<String> {
    let links: Vec<_> =
        page.select(r#"a[href*="google.com/preferences/source"], a[href*="newsletter"]"#).nodes().to_vec();
    for link in links {
        let Some(paragraph) = link.ancestors_it(Some(4)).find(|n| n.is("p, li")) else { continue };
        let google = link.attr("href").is_some_and(|h| h.contains("google.com/preferences/source"));
        if google || words(&paragraph.text()) == words(&link.text()) {
            paragraph.remove_from_parent();
        }
    }
    page.select(r#"[class*="GooglePreferredSource_"]"#)
        .nodes()
        .iter()
        .map(|n| words(&n.text()))
        .filter(|text| !text.is_empty())
        .collect()
}

/// Runs of spaces and line breaks become one space.
fn words(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The article's text, a paragraph to a line with a blank line between each,
/// without lines that are only advert labels or `promotions`, or have no words
/// at all, such as the invisible characters some sites put where adverts go.
fn clean(text: &str, promotions: &HashSet<String>) -> String {
    let text = document::tidy(text);
    let paragraphs: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| line.chars().any(char::is_alphanumeric))
        .filter(|line| !AD_LABELS.iter().any(|label| line.eq_ignore_ascii_case(label)))
        .filter(|line| !promotions.contains(&words(line)))
        .collect();
    paragraphs.join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_addresses_become_web_addresses() {
        let url = |s: &str| address(s).map(|u| u.to_string());
        assert_eq!(url(" www.example.com/news ").unwrap(), "https://www.example.com/news");
        assert_eq!(url("http://example.com/a?b=c").unwrap(), "http://example.com/a?b=c");
        assert_eq!(url("HTTPS://Example.com").unwrap(), "https://example.com/");
        assert_eq!(url("localhost:8080/page").unwrap(), "https://localhost:8080/page");
        assert!(url("news").is_err());
        assert_eq!(url("example.com/go?to=https://x.com").unwrap(), "https://example.com/go?to=https://x.com");
        assert_eq!(url("http://intranet/page").unwrap(), "http://intranet/page");
        assert!(url("").is_err());
        assert!(url("not an address").is_err());
        assert!(url("file:///C:/secret.txt").unwrap_err().to_string().contains("https://"));
        assert!(url("ftp://example.com/a").is_err());
    }

    #[test]
    fn character_sets_come_from_the_server_or_the_page() {
        let latin1 = b"<html><head><meta charset=\"iso-8859-1\"></head><body>caf\xe9</body></html>";
        assert!(decode(latin1, "text/html").contains("café"));
        assert!(decode(b"caf\xe9", "text/html; charset=windows-1252").contains("café"));
        assert!(decode("café".as_bytes(), "text/html").contains("café"));
        // Read as UTF-8, as browsers do, or it would be nonsense.
        assert!(decode("<meta charset=\"utf-16\"><p>café</p>".as_bytes(), "text/html").contains("café"));
    }

    #[test]
    fn reads_the_article_without_the_rest_of_the_page() {
        let story = "<p>The council agreed on Tuesday to rebuild the harbour wall after the winter storms damaged it, \
            and work will start in the spring if the money arrives in time from the government.</p>";
        let html = format!(
            r#"<!DOCTYPE html><html><head><title>Harbour wall to be rebuilt | Town News</title>
            <script>if (a < b && c > d) {{ document.write("<p>Not read</p>"); }}</script>
            <meta property="og:title" content="Harbour wall to be rebuilt"></head>
            <body><nav><ul><li><a href="/">Home</a><li><a href="/sport">Sport</a></ul></nav>
            <div class="cookie-banner">We use cookies.</div>
            <article><h1>Harbour wall to be rebuilt</h1>
            {story}<div class="ad">Advertisement</div><p>&zwnj;</p>{story}<p>Fish &amp; chips<br>for all.</p>{story}
            </article>
            <aside class="related"><h2>More stories</h2><a href="/x">Another story</a></aside>
            <footer>Copyright Town News</footer></body></html>"#
        );
        let url = Url::parse("https://news.example.com/harbour").unwrap();
        let page = article(&html, &url).unwrap();
        assert_eq!(page.title.as_deref(), Some("Harbour wall to be rebuilt"));
        assert!(page.text.starts_with("Harbour wall to be rebuilt\n\nThe council agreed"), "{}", page.text);
        assert!(page.text.contains("Fish & chips"), "{}", page.text);
        for left_out in
            ["Not read", "Home", "Sport", "cookies", "Advertisement", "Another story", "Copyright", "\u{200c}"]
        {
            assert!(!page.text.contains(left_out), "{left_out:?} was read: {}", page.text);
        }
        assert!(!page.text.contains("\n\n\n"));
    }

    #[test]
    fn leaves_out_the_sites_own_promotions() {
        let story = "<p class=\"Paragraph\">The police force admitted on Tuesday that officers should have sent the \
            case to prosecutors months before, and said that it had changed how such cases are checked since.</p>";
        let html = format!(
            r#"<html><body><article><h1>Police admit failings</h1>{story}
            <p class="Paragraph"><a href="https://www.coventrytelegraph.net/newsletter-preference-centre/?view=Solus">
              <strong><u>Get daily headlines and breaking news emailed to you - it’s FREE</u></strong></a></p>
            <p class="Paragraph"><strong>Make sure our latest stories always feature at the top of your Google Search
              by setting us as a Preferred Source. Click</strong> <a href="https://www.google.com/preferences/source?q=coventrytelegraph.net">here</a>
              to enable it.</p>{story}
            <p class="Paragraph">The force's own <a href="/newsletter">newsletter</a> will report on the changes each month.</p>
            {story}<div class="GooglePreferredSource_wrapper__lSRA6"><h4 class="GooglePreferredSource_title__Bavnq">GET MORE FROM US</h4>
              <p class="GooglePreferredSource_body__JVnuK">Choose Coventry Live as a 'Favourite' on Google News.</p></div>
            </article></body></html>"#
        );
        let page = article(&html, &Url::parse("https://www.coventrytelegraph.net/news/a").unwrap()).unwrap();
        for left_out in ["emailed to you", "Preferred Source", "GET MORE FROM US", "Favourite"] {
            assert!(!page.text.contains(left_out), "{left_out:?} was read: {}", page.text);
        }
        assert!(page.text.contains("The force's own newsletter will report"), "{}", page.text);
        assert_eq!(page.text.matches("The police force admitted").count(), 3);
    }

    #[test]
    fn a_page_without_an_article_is_an_error() {
        let url = Url::parse("https://example.com/").unwrap();
        let error = article("<html><body><nav><a href='/'>Home</a></nav></body></html>", &url).unwrap_err();
        assert!(error.to_string().contains("no article could be found"), "{error}");
    }

    /// Prints the article read from a real web page:
    /// `E2E_URL=https://... cargo test real_web_page -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn real_web_page() {
        let typed = std::env::var("E2E_URL").expect("set E2E_URL to a web address");
        let page = read(&address(&typed).unwrap()).unwrap();
        println!("== {}\n{}", page.title.unwrap_or_default(), page.text);
    }
}
