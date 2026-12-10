//! Small helpers for the words the app shows: file names as the status bar
//! gives them, and capital letters at the start of a sentence.

use std::path::Path;

/// The text with its first letter a capital, to start a sentence.
pub fn capitalise(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

/// A file's name without its folder, as messages name it.
pub fn display_name(path: &Path) -> String {
    path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned())
}

/// A file's name without its extension, for suggesting the name of a file
/// made from it: `talk.wma` becomes `talk`.
pub fn without_extension(name: &str) -> &str {
    name.rsplit_once('.').map_or(name, |(stem, _)| stem)
}

/// A title, such as a web page's, made fit to name a file after on any
/// computer: without the characters file names can't have, and not too long.
pub fn file_name_from_title(title: &str) -> String {
    const MAX_CHARS: usize = 100;
    let cleaned: String =
        title.chars().map(|c| if c.is_control() || r#"\/:*?"<>|"#.contains(c) { ' ' } else { c }).collect();
    let words = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let short: String = words.chars().take(MAX_CHARS).collect();
    // Windows drops dots and spaces at the end of a name.
    let name = short.trim_end_matches(['.', ' ']);
    if name.is_empty() { "web page".to_owned() } else { name.to_owned() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capitalises_the_first_letter_only() {
        assert_eq!(capitalise("track 2 of 5, a.wma"), "Track 2 of 5, a.wma");
        assert_eq!(capitalise("ébène"), "Ébène");
        assert_eq!(capitalise(""), "");
    }

    #[test]
    fn names_files() {
        assert_eq!(display_name(&Path::new("dir").join("a b.mp3")), "a b.mp3");
        assert_eq!(without_extension("my.talk.wma"), "my.talk");
        assert_eq!(without_extension("README"), "README");
    }

    #[test]
    fn titles_become_file_names() {
        assert_eq!(file_name_from_title("Q&A: Is AI safe? Yes/No..."), "Q&A Is AI safe Yes No");
        assert_eq!(file_name_from_title("Version 5.8 released"), "Version 5.8 released");
        assert_eq!(file_name_from_title(" ?? "), "web page");
        assert_eq!(file_name_from_title(&"word ".repeat(50)).chars().count(), 99);
    }
}
