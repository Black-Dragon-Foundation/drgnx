//! spor (*spor*, a trail): the hub's streams of events.
//!
//! - `egwalker`: the merge engine for the text list. It is our own Eg-walker (Gentle and Kleppmann, "Collaborative Text
//!   Editing with Eg-walker", EuroSys 2025): a graph of the events (structure, op positions and lengths only; the text is
//!   in the `skra` log), and a merge that moves the ops of one version to the positions they have in another. Docs:
//!   `docs/develop/streams.md`.

pub mod egwalker;
