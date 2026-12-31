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

/// A title as part of a file's name: without characters that names can't have,
/// and not too long. Empty if nothing is left.
pub fn as_file_name(title: &str) -> String {
    const MAX_CHARS: usize = 80;
    let cleaned: String =
        title.chars().map(|c| if c.is_control() || r#"/\:*?"<>|"#.contains(c) { ' ' } else { c }).collect();
    let name: String = cleaned.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(MAX_CHARS).collect();
    // Windows doesn't allow a name to end with a full stop or a space.
    name.trim_end_matches(['.', ' ']).to_owned()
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
    fn makes_file_names_from_titles() {
        assert_eq!(as_file_name("City 2/1 Town: \"what a game\"..."), "City 2 1 Town what a game");
        assert_eq!(as_file_name("???"), "");
        assert_eq!(as_file_name(&"é".repeat(200)).chars().count(), 80);
    }
}
