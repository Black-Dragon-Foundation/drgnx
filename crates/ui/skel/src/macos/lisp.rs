//! The printed-list texts the macOS backend's platform calls (`app_call`, `app_query`) still take and answer: the
//! argument arrives as a printed list, strings without quotes ("(CLIPBOARD some text)"), and answers are printed
//! strings. Moved here from the platform-neutral `pasteboard` module: only this backend reads or writes them, and they
//! go when its platform calls are ported to typed ones.

/// The unit separator put between the fields of a dialog request.
pub const US: char = '\u{1f}';

/// The first word of `arg` and the text after the one space that follows it, without the list's closing parenthesis
/// (exactly one is the list's own; a text may end in more).  `None` for an argument without the word.
pub fn word_and_text(arg: &str) -> Option<(&str, &str)> {
    let inner = arg.strip_prefix('(').unwrap_or(arg);
    let inner = inner.strip_suffix(')').unwrap_or(inner);
    let (word, rest) = match inner.split_once(' ') {
        Some((w, r)) => (w, r),
        None => (inner, ""),
    };
    (!word.is_empty()).then_some((word, rest))
}

/// `text` as a printed string literal (backslash and double quote escaped; line breaks kept as they are).
pub fn lisp_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        if c == '\\' || c == '"' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// The fields of a dialog request: prompt, directory, default file name, must-match and directory-only flags.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DialogReq {
    pub prompt: String,
    pub dir: String,
    pub default: String,
    /// An open panel (the file must exist); otherwise a save panel.
    pub must_match: bool,
    pub only_dir: bool,
}

/// Read a dialog request: five fields joined by [`US`], the flags `1` or `0`.
pub fn dialog_req(arg: &str) -> Option<DialogReq> {
    let inner = arg.strip_prefix('(').unwrap_or(arg);
    let inner = inner.strip_suffix(')').unwrap_or(inner);
    let f: Vec<&str> = inner.split(US).collect();
    let [prompt, dir, default, must, only] = f[..] else {
        return None;
    };
    Some(DialogReq {
        prompt: prompt.to_string(),
        dir: dir.to_string(),
        default: default.to_string(),
        must_match: must == "1",
        only_dir: only == "1",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_and_text_keeps_the_texts_own_parentheses() {
        assert_eq!(
            word_and_text("(CLIPBOARD f(x))"),
            Some(("CLIPBOARD", "f(x)"))
        );
        assert_eq!(word_and_text("(CLIPBOARD )"), Some(("CLIPBOARD", "")));
        assert_eq!(word_and_text("()"), None);
    }

    #[test]
    fn printed_strings_are_quoted() {
        assert_eq!(lisp_string("a\"b\\c\nd é"), "\"a\\\"b\\\\c\nd é\"");
    }

    #[test]
    fn a_dialog_request() {
        let r = dialog_req("(Pick\u{1f}/tmp/\u{1f}x.txt\u{1f}1\u{1f}0)").unwrap();
        assert!(r.must_match && !r.only_dir);
        assert!(dialog_req("(Pick\u{1f}/tmp/)").is_none());
    }
}
