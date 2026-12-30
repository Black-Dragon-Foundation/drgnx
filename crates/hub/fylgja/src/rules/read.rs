//! The one strict reader of a command (docs/develop/coordination.md, "How a command is read"). It fails closed: a
//! text that it cannot read fully gives nothing, and the caller then asks. It reads plain words of printable ASCII,
//! quoted words with nothing special in them, `&&`, `||`, `;`, `|`, a new line, `2>&1`, `>/dev/null` and
//! `2>/dev/null`, `cd FOLDER &&` in front, `timeout N`, `time` and `nice` in front of a part, and the variables of
//! [`PLAIN_VARIABLES`].

/// A word of a command: its text without the quotes, and whether it holds a `*` outside quotes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Word {
    pub text: String,
    pub glob: bool,
}

/// One command of a list: its program and arguments. What stands in front (a plain variable, `timeout`) is dropped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    pub words: Vec<Word>,
    /// Whether it reads the output of the part before it.
    pub after_pipe: bool,
}

impl Part {
    pub fn texts(&self) -> Vec<String> {
        self.words.iter().map(|w| w.text.clone()).collect()
    }

    pub fn program(&self) -> &str {
        self.words.first().map(|w| w.text.as_str()).unwrap_or("")
    }
}

/// A command that was read fully.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reading {
    /// The folder of the `cd` in front.
    pub cd: Option<String>,
    pub parts: Vec<Part>,
}

/// Variables that may stand in front of a command: they start no program.
pub const PLAIN_VARIABLES: [&str; 4] = ["RUST_LOG", "RUST_BACKTRACE", "CI", "NO_COLOR"];

/// Programs whose words are files, so that a `*` in one of them decides nothing.
const FILE_PROGRAMS: [&str; 8] = ["ls", "cat", "head", "tail", "wc", "grep", "rg", "git"];

/// Characters that a reader of this text cannot follow: a substitution, a subshell, a brace, an input redirect, a
/// history expansion, a comment, a home folder, a backslash, and the file patterns that are not `*`.
const OPAQUE: &[char] = &[
    '$', '`', '\\', '(', ')', '{', '}', '<', '!', '#', '~', '?', '[',
];

/// A character that does not show, or shows as another one: the Unicode classes Cc, Cf, Zl and Zp, each Zs but the
/// plain space, and the Default_Ignorable characters.
fn hidden(c: char) -> bool {
    c.is_control()
        || (c.is_whitespace() && c != ' ')
        || matches!(
            u32::from(c),
            0xad | 0x34f
                | 0x600..=0x605
                | 0x61c
                | 0x6dd
                | 0x70f
                | 0x890..=0x891
                | 0x8e2
                | 0x115f..=0x1160
                | 0x17b4..=0x17b5
                | 0x180b..=0x180f
                | 0x200b..=0x200f
                | 0x202a..=0x202e
                | 0x2060..=0x206f
                | 0x3164
                | 0xfe00..=0xfe0f
                | 0xfeff
                | 0xffa0
                | 0xfff0..=0xfffb
                | 0x110bd
                | 0x110cd
                | 0x13430..=0x1343f
                | 0x1bca0..=0x1bca3
                | 0x1d173..=0x1d17a
                | 0xe0000..=0xe0fff
        )
}

/// A word while it is read.
#[derive(Default)]
struct Token {
    word: Word,
    quoted: bool,
}

/// What ends a part.
#[derive(Clone, Copy, PartialEq)]
enum Sep {
    End,
    And,
    Or,
    Then,
    Pipe,
}

/// The words of each part, and what ends it.
fn split(command: &str) -> Option<Vec<(Vec<Word>, Sep)>> {
    let mut parts = Vec::new();
    let mut words: Vec<Word> = Vec::new();
    let mut token: Option<Token> = None;
    let mut chars = command.chars().peekable();
    let end = |token: &mut Option<Token>, words: &mut Vec<Word>| {
        words.extend(token.take().map(|t| t.word));
    };
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' => end(&mut token, &mut words),
            '\n' | ';' => {
                end(&mut token, &mut words);
                parts.push((std::mem::take(&mut words), Sep::Then));
            }
            '|' | '&' => {
                // `|` and `||` end a part, `&&` too; a lone `&` puts it in the background, which is not read
                let twice = chars.next_if_eq(&c).is_some();
                if (c == '&' && !twice) || chars.peek() == Some(&'&') {
                    return None;
                }
                end(&mut token, &mut words);
                let sep = match (c, twice) {
                    ('&', _) => Sep::And,
                    (_, true) => Sep::Or,
                    _ => Sep::Pipe,
                };
                parts.push((std::mem::take(&mut words), sep));
            }
            '>' => {
                let from = token.take().unwrap_or_default();
                if from.quoted || !matches!(from.word.text.as_str(), "" | "1" | "2") {
                    return None;
                }
                if from.word.text == "2" && chars.next_if_eq(&'&').is_some() {
                    chars.next_if_eq(&'1')?;
                } else {
                    while chars.next_if_eq(&' ').is_some() {}
                    for expected in "/dev/null".chars() {
                        chars.next_if_eq(&expected)?;
                    }
                }
                // nothing may follow but the end of the word
                if chars
                    .peek()
                    .is_some_and(|n| !matches!(n, ' ' | '\t' | '\n' | ';' | '|' | '&'))
                {
                    return None;
                }
            }
            '\'' | '"' => {
                let t = token.get_or_insert_default();
                t.quoted = true;
                loop {
                    let q = chars.next()?;
                    if q == c {
                        break;
                    }
                    if hidden(q) || (c == '"' && matches!(q, '$' | '`' | '\\' | '!')) {
                        return None;
                    }
                    t.word.text.push(q);
                }
            }
            _ if OPAQUE.contains(&c) || !c.is_ascii_graphic() => return None,
            // zsh makes a path of a word that begins with `=`
            '=' if token.is_none() => return None,
            _ => {
                let t = token.get_or_insert_default();
                // a `*` needs a name or a folder in front
                if c == '*' && t.word.text.is_empty() {
                    return None;
                }
                t.word.glob |= c == '*';
                t.word.text.push(c);
            }
        }
    }
    end(&mut token, &mut words);
    parts.push((words, Sep::End));
    Some(parts)
}

/// How many words in front of a part change nothing: the plain variables, `timeout N`, `time` and `nice`. None when a
/// word there is another variable or has an option.
fn front(words: &[Word]) -> Option<usize> {
    let mut at = 0;
    while let Some(word) = words.get(at) {
        if let Some((name, _)) = word.text.split_once('=')
            && !name.is_empty()
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            if !PLAIN_VARIABLES.contains(&name) || word.glob {
                return None;
            }
            at += 1;
        } else if word.text == "time" || word.text == "nice" {
            if words.get(at + 1)?.text.starts_with('-') {
                return None;
            }
            at += 1;
        } else if word.text == "timeout" {
            let limit = &words.get(at + 1)?.text;
            let digits = limit.strip_suffix(['s', 'm']).unwrap_or(limit);
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            at += 2;
        } else {
            break;
        }
    }
    Some(at)
}

/// Whether a `*` of WORDS stands where the word decides what runs: the program, git's subcommand, a flag, or any word
/// of a program whose words are not files. A file with the right name turns `s*do` into `sudo`.
fn glob_decides(words: &[Word]) -> bool {
    let program = words.first().map(|w| w.text.as_str()).unwrap_or_default();
    let files_from = if program == "git" { 2 } else { 1 };
    words.iter().enumerate().any(|(at, w)| {
        w.glob && (at < files_from || w.text.starts_with('-') || !FILE_PROGRAMS.contains(&program))
    })
}

/// COMMAND read fully, or nothing.
pub fn read(command: &str) -> Option<Reading> {
    let mut cd = None;
    let mut parts = Vec::new();
    let mut piped = false;
    for (words, sep) in split(command)? {
        let after_pipe = std::mem::replace(&mut piped, sep == Sep::Pipe);
        let skip = front(&words)?;
        let words = words.get(skip..).unwrap_or_default().to_vec();
        let Some(program) = words.first() else {
            continue;
        };
        if matches!(program.text.as_str(), "cd" | "pushd" | "popd") {
            // one `cd` to one plain folder, the first part, and only what follows it on success
            let [_, folder] = words.as_slice() else {
                return None;
            };
            if program.text != "cd"
                || cd.is_some()
                || !parts.is_empty()
                || skip != 0
                || sep != Sep::And
                || folder.glob
                || folder.text.starts_with('-')
            {
                return None;
            }
            cd = Some(folder.text.clone());
            continue;
        }
        if glob_decides(&words) {
            return None;
        }
        parts.push(Part { words, after_pipe });
    }
    Some(Reading { cd, parts })
}
