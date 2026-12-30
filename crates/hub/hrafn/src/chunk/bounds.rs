//! What one file may cost the hub (task bl-rymk9).
//!
//! The chunk query of a pack takes cubic time on a long run of unnamed siblings under an error node (2,000 `(` in a C
//! file took 40 s), and a walk by `Node::parent` takes quadratic time on a very deep tree. No file that a person
//! writes has either: the longest run in this repository is 4 and the deepest tree 191 levels. A tree past these is
//! read as text. One deadline holds the parse and the walks of one file.
//!
//! The limit of time does not contain a fault in a grammar's own code (a crash, a loop that never asks).

use std::ops::ControlFlow;
use std::time::Duration;
use tree_sitter::{ParseOptions, ParseState, Parser, Tree};

/// The longest run of unnamed siblings a tree may have.
const RUN_MOST: usize = 100;
/// The most levels a tree may have.
const DEPTH_MOST: usize = 1000;
/// The time one file may take.
const FILE_MOST: Duration = Duration::from_secs(10);

/// Why a file is read as text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refused {
    /// The grammar gave no tree.
    NoTree,
    /// The tree is not shaped like code.
    Shape,
    /// The file's time ran out.
    Slow,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refused::NoTree => write!(f, "the file did not parse"),
            Refused::Shape => write!(
                f,
                "its tree is not shaped like code (more than {RUN_MOST} unnamed nodes in a row, or \
                 {DEPTH_MOST} levels)"
            ),
            Refused::Slow => write!(f, "it takes more than {} s", FILE_MOST.as_secs()),
        }
    }
}

/// The end of one file's time.
#[derive(Clone, Copy)]
pub(crate) struct Until(stund::Deadline);

impl Until {
    pub(crate) fn start() -> Until {
        Until(stund::Deadline::after(stund::Instant::now(), FILE_MOST))
    }

    pub(crate) fn passed(&self) -> bool {
        self.0.passed(stund::Instant::now())
    }

    /// For a progress callback: go on, or stop.
    pub(crate) fn go(&self) -> ControlFlow<()> {
        if self.passed() {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    }
}

/// The tree of TEXT, when its parse ends in time and the tree is shaped like code.
pub(crate) fn parse(parser: &mut Parser, text: &str, until: Until) -> Result<Tree, Refused> {
    bounded(parser, text, until, DEPTH_MOST)
}

/// [`parse`] with no bound of levels, for a reader that runs no query of a pack and walks a tree of any depth with a
/// loop (the resolver, the check of a change).
pub(crate) fn parse_deep(parser: &mut Parser, text: &str, until: Until) -> Result<Tree, Refused> {
    bounded(parser, text, until, usize::MAX)
}

fn bounded(
    parser: &mut Parser,
    text: &str,
    until: Until,
    depth_most: usize,
) -> Result<Tree, Refused> {
    let tree = timed(parser, text, until)?;
    if shaped(&tree, depth_most) {
        Ok(tree)
    } else {
        Err(Refused::Shape)
    }
}

/// The tree of TEXT, when its parse ends in time: for what may walk a tree of any shape.
pub(crate) fn timed(parser: &mut Parser, text: &str, until: Until) -> Result<Tree, Refused> {
    let bytes = text.as_bytes();
    let mut ask = |_: &ParseState| until.go();
    let tree = parser.parse_with_options(
        &mut |at, _| bytes.get(at..).unwrap_or_default(),
        None,
        Some(ParseOptions::new().progress_callback(&mut ask)),
    );
    match tree {
        _ if until.passed() => Err(Refused::Slow),
        Some(tree) => Ok(tree),
        None => Err(Refused::NoTree),
    }
}

/// Whether no run of unnamed siblings of TREE is past the bound, and no level past DEPTH_MOST. A loop: a tree can be
/// very deep.
fn shaped(tree: &Tree, depth_most: usize) -> bool {
    let mut cursor = tree.walk();
    // the run of unnamed nodes that ends at the cursor, one for each level above it too
    let mut runs = vec![0usize];
    loop {
        if cursor.goto_first_child() {
            if runs.len() > depth_most {
                return false;
            }
            runs.push(0);
        } else {
            while !cursor.goto_next_sibling() {
                runs.pop();
                if !cursor.goto_parent() {
                    return true;
                }
            }
        }
        if let Some(run) = runs.last_mut() {
            *run = if cursor.node().is_named() {
                0
            } else {
                *run + 1
            };
            if *run > RUN_MOST {
                return false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_past_its_time_is_refused() {
        saman::entry(|b| {
            let set = super::super::parsers::set_from_env(b);
            let mut parser = Parser::new();
            let rust = set
                .language(crate::files::Lang::RUST)
                .expect("the rust grammar");
            parser.set_language(rust).unwrap();
            let text = "fn f() {}\n".repeat(2000);
            let clock = stund::Manual::default();
            let _on = clock.on_this_thread();
            let until = Until::start();
            assert!(parse(&mut parser, &text, until).is_ok());
            clock.advance(FILE_MOST - Duration::from_millis(1));
            assert!(parse(&mut parser, &text, until).is_ok(), "inside its time");
            clock.advance(Duration::from_millis(1));
            assert_eq!(parse(&mut parser, &text, until).err(), Some(Refused::Slow));
        })
        .unwrap();
    }
}
