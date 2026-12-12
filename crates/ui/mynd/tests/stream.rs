//! A streamed agent message (spec §5.3, §17): a token touches only the last line, and an assistive technology reads the
//! message's heading, prose, code block and its Copy and Apply actions, and hears a block when it completes, never a
//! token.
//! test-pattern: open the reply sample, change the model as a stream does, run frames and read the content layer's
//! damage; build the meaning into a detached `greidi::Tree` and read its nodes.

#[path = "samples/message.rs"]
mod message;

mod common;

use std::sync::Arc;

use common::{at, content_damage, engine, frame, scale, win};
use glitnir::geom::Rect;
use greidi::accesskit::{NodeId, Role as AkRole, TreeId};
use mynd::Documents;
use tafl::Origin;

/// The smallest rectangle holding RS.
fn extent(rs: &[Rect]) -> Rect {
    rs.iter().fold(Rect::default(), |a, r| a.bounds(r))
}

#[test]
fn a_streamed_token_damages_only_the_last_line() {
    saman::entry(|b| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let m = message::open(&mut e, &mut docs, 40, at(600.0, 1800.0));
        let first = frame(b, &mut docs, &mut e, &mut w, 1.0, &[m.instance]);
        assert!(
            !content_damage(&first).is_empty(),
            "the first frame drew nothing"
        );
        let root = docs.root(m.instance).expect("the root");
        // the paragraphs are the first 40 text blocks, in order
        let texts = docs.find(root, "text");
        let last = texts[39];
        let line = docs
            .placed(last)
            .expect("the last paragraph is placed")
            .rect
            .to_px(&scale(1.0));
        for token in [" and", " then", " more"] {
            e.write(Origin::Model, |wr| {
                m.paras[39].update(wr, |p| p.text = Arc::from(format!("{}{token}", p.text)));
            });
            let next = frame(b, &mut docs, &mut e, &mut w, 1.0, &[m.instance]);
            let damage = content_damage(&next);
            assert!(!damage.is_empty(), "the token drew nothing");
            let hit = extent(&damage);
            assert!(
                hit.y >= line.y && hit.y + hit.h <= line.y + line.h,
                "the token damaged {hit:?}, outside the last line {line:?}"
            );
        }
    })
    .unwrap();
}

/// Every node of the tree below the window, in document order: its role and its name.
fn nodes(t: &greidi::Tree) -> Vec<(AkRole, String)> {
    let mut out = Vec::new();
    let mut stack: Vec<NodeId> = t.root(TreeId::ROOT).into_iter().collect();
    while let Some(id) = stack.pop() {
        let Some(n) = t.node(TreeId::ROOT, id) else {
            continue;
        };
        out.push((n.role(), n.label().unwrap_or_default().to_owned()));
        stack.extend(n.children().iter().rev().copied());
    }
    out
}

#[test]
fn orca_reads_the_agent_message() {
    saman::entry(|b| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let m = message::open(&mut e, &mut docs, 3, at(600.0, 400.0));
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[m.instance]);
        let mut t = greidi::Tree::detached(1, true);
        docs.meaning(&mut e, &mut t);
        let heard = nodes(&t);
        // the heading, each paragraph, the code block, and its two actions by name
        assert!(
            has(&heard, AkRole::Heading, "agent"),
            "no heading: {heard:?}"
        );
        for i in 0..3 {
            assert!(
                has(&heard, AkRole::Label, &format!("line {i}")),
                "no prose line {i}: {heard:?}"
            );
        }
        assert!(
            has(&heard, AkRole::Label, "fn main() {}"),
            "no code block: {heard:?}"
        );
        assert!(
            has(&heard, AkRole::Button, "Copy"),
            "no Copy action: {heard:?}"
        );
        assert!(
            has(&heard, AkRole::Button, "Apply"),
            "no Apply action: {heard:?}"
        );
        // a token changes a paragraph's text and nothing the status line says: the line is a polite live region that the
        // producer sets when a block completes
        let status = |t: &greidi::Tree| {
            let id = t.root(TreeId::ROOT).and_then(|r| {
                let mut stack = vec![r];
                while let Some(id) = stack.pop() {
                    let n = t.node(TreeId::ROOT, id)?;
                    if n.live() == Some(greidi::accesskit::Live::Polite) {
                        return Some(id);
                    }
                    stack.extend(n.children().iter().copied());
                }
                None
            });
            id.and_then(|id| {
                t.node(TreeId::ROOT, id)
                    .map(|n| n.label().map(str::to_owned))
            })
        };
        // an empty line has no label
        assert_eq!(status(&t), Some(None));
        e.write(Origin::Model, |wr| {
            m.paras[2].update(wr, |p| p.text = Arc::from("line 2 and a token"));
        });
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[m.instance]);
        docs.meaning(&mut e, &mut t);
        assert!(
            has(&nodes(&t), AkRole::Label, "line 2 and a token"),
            "the token is not in the tree"
        );
        let after_token = status(&t);
        e.write(Origin::Model, |wr| {
            m.reply
                .update(wr, |r| r.announce = Arc::from("line 2 and a token."));
        });
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[m.instance]);
        docs.meaning(&mut e, &mut t);
        let after_block = status(&t);
        assert_ne!(
            after_token, after_block,
            "a completed block did not reach the live region"
        );
        assert_eq!(
            after_block,
            Some(Some("line 2 and a token.".to_owned())),
            "the live region says the completed block"
        );
    })
    .unwrap();
}

fn has(heard: &[(AkRole, String)], role: AkRole, name: &str) -> bool {
    heard.iter().any(|(r, n)| *r == role && n == name)
}
