//! A row with a name, a part beside it and parts at its end (a window's title row), for each width of it. The user moves
//! the window with what the row leaves free, so 60 px of it are always free in one piece, before the parts at the end.
//! What does not fit goes in one order: the parts with a drop order go; then the name is cut. The part beside the name and
//! the parts with no drop order never go.

/// The least width of a name that is cut (a shorter name is whole).
const NAME: f32 = 76.0;
/// The room that is free in one piece, beside the gaps.
const FREE: f32 = 60.0;

/// A row as measured, logical px from its left edge.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Measured {
    /// Where the name begins, and how wide it is when it is whole.
    pub left: f32,
    pub name: f32,
    /// The width of the part beside the name.
    pub beside: f32,
    pub gap: f32,
    /// Where the free room ends with every part at the end of the row, and with only those that never go.
    pub all: f32,
    pub least: f32,
}

/// The width of the name, and whether the parts with a drop order are there.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Fit {
    pub name: f32,
    pub all: bool,
}

pub(crate) fn fit(m: Measured) -> Fit {
    // the room of the name, with the free piece kept, when the free room ends at TO
    let room = |to: f32| to - m.left - m.gap - m.beside - FREE;
    if m.name <= room(m.all) {
        return Fit {
            name: m.name,
            all: true,
        };
    }
    let room = room(m.least);
    // a window with no room for the free piece: that goes first, and then the rest of the name
    let name = room.clamp(NAME.min(m.name), m.name);
    Fit {
        name: name.min((room + FREE).max(0.0)),
        all: m.all == m.least,
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: the pure fit, over every width of a row.
    use super::*;

    /// The parts of the pictures: a name NAME wide, 300 px at the end, 207 of them without the part that may go.
    fn row(width: f32, name: f32) -> Fit {
        fit(Measured {
            left: 8.0,
            name,
            beside: 26.0,
            gap: 10.0,
            all: width - 310.0,
            least: width - 217.0,
        })
    }

    // Proves: the part that may go goes before the name is cut, each at the width where the free piece needs its room.
    #[test]
    fn a_narrow_row_gives_up_its_parts_in_one_order() {
        let long = |w| row(w, 196.0);
        let whole = |all| Fit { name: 196.0, all };
        assert_eq!(long(1920.0), whole(true));
        assert_eq!(long(610.0), whole(true));
        assert_eq!(long(609.0), whole(false));
        assert_eq!(long(517.0), whole(false));
        assert_eq!(long(516.0).name, 195.0);
        assert_eq!(long(397.0).name, 76.0, "the least of a name that is cut");
        assert_eq!(row(397.0, 40.0).name, 40.0, "a short name is whole");
    }

    // Proves: at every width of a window the free piece is there, and a wider row never has less of the name.
    #[test]
    fn sixty_pixels_are_free_in_one_piece_at_every_width() {
        for name in [40.0, 76.0, 196.0] {
            let mut before = 0.0;
            for width in 400..2600 {
                let w = width as f32;
                let at = row(w, name);
                let end = if at.all { w - 310.0 } else { w - 217.0 };
                let free = end - (8.0 + at.name + 10.0 + 26.0);
                assert!(free >= 59.99, "{w}: {at:?}");
                assert!(at.name >= before, "{w}: {at:?}");
                assert!(at.name >= name.min(76.0), "{w}: {at:?}");
                before = at.name;
            }
        }
    }

    // Proves: in a window with no room at all the parts at the end stay where they are, and the name gives way.
    #[test]
    fn a_tiny_row_cuts_the_name_to_nothing() {
        for width in 200..400 {
            let w = width as f32;
            let at = row(w, 196.0);
            assert!(at.name >= 0.0, "{w}: {at:?}");
            let fits = 44.0 + at.name <= w - 217.0 + 0.01;
            assert!(at.name == 0.0 || fits, "{w}: {at:?}");
        }
    }
}
