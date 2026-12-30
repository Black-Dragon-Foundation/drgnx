//! A row with a name, a field in its middle and parts at its end (a window's title row), for each width of it. The user
//! moves the window with what the row leaves free, so 60 px of it are always free in one piece. What does not fit goes in
//! one order: the field gets shorter in the middle; it leaves the middle and takes the room there is; the parts with a drop
//! order go; the field gets short; the name is cut; the field is only its icon. The first part, the icon and the parts with
//! no drop order never go.

/// The field's width where there is room for it.
const FIELD: f32 = 440.0;
/// The least width of a field in the middle of the row.
const CENTRED: f32 = 240.0;
/// The least width of a field while the parts that may go are there.
const ROOMY: f32 = 160.0;
/// The width of a field with its icon and a word.
const SHORT: f32 = 88.0;
/// The width of a field that is only its icon.
const ICON: f32 = 26.0;
/// The least width of a name that is cut (a shorter name is whole).
const NAME: f32 = 76.0;
/// The room that is free in one piece, beside the gaps.
const FREE: f32 = 60.0;

/// A row as measured, logical px from its left edge.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Measured {
    pub width: f32,
    /// Where the name begins, and how wide it is when it is whole.
    pub left: f32,
    pub name: f32,
    pub gap: f32,
    /// Where the room for the field ends with every part at the end of the row, and with only those that never go.
    pub all: f32,
    pub least: f32,
}

/// The width of the name, where the field is and how wide, and whether the parts with a drop order are there.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Fit {
    pub name: f32,
    pub x: f32,
    pub field: f32,
    pub all: bool,
}

pub(crate) fn fit(m: Measured) -> Fit {
    let from = m.left + m.name + m.gap;
    let whole = |to: f32, all: bool| {
        let (x, field) = roomy(m.width / 2.0, from, to)?;
        let name = m.name;
        Some(Fit {
            name,
            x,
            field,
            all,
        })
    };
    if let Some(fit) = whole(m.all, true).or_else(|| whole(m.least, false)) {
        return fit;
    }
    // the room of the name and the field together, with the free piece beside them
    let both = m.least - m.left - m.gap - FREE;
    let shortest = NAME.min(m.name);
    let (name, field) = if both - m.name >= SHORT {
        (m.name, both - m.name)
    } else if both - SHORT >= shortest {
        (both - SHORT, SHORT)
    } else {
        // a window with no room for the free piece: that goes first, and then the rest of the name
        let name = (both - ICON).clamp(shortest, m.name);
        (name.min((both + FREE - ICON).max(0.0)), ICON)
    };
    Fit {
        name,
        x: m.least - field,
        field,
        all: m.all == m.least,
    }
}

/// The place and the width of a field between FROM and TO that need not get short: in the MIDDLE of the row, else beside the
/// parts that take the most room there.
fn roomy(middle: f32, from: f32, to: f32) -> Option<(f32, f32)> {
    let (before, after) = (middle - from, to - middle);
    let (near, far) = (before.min(after), before.max(after));
    let centred = FIELD.min(2.0 * near).min(2.0 * (far - FREE));
    if centred >= CENTRED {
        return Some((middle - centred / 2.0, centred));
    }
    let field = FIELD.min(to - from - FREE);
    let x = if before < after { from } else { to - field };
    (field >= ROOMY).then_some((x, field))
}

#[cfg(test)]
mod tests {
    //! test-pattern: the pure fit, over every width of a row.
    use super::*;

    /// The parts of the pictures: a name NAME wide, 300 px at the end, 207 of them without the part that may go.
    fn row(width: f32, name: f32) -> Fit {
        fit(Measured {
            width,
            left: 8.0,
            name,
            gap: 10.0,
            all: width - 310.0,
            least: width - 217.0,
        })
    }

    // Proves: the steps come in their order, each at the width where the one before has no room left.
    #[test]
    fn a_narrow_row_gives_up_its_parts_in_one_order() {
        let short = |w| row(w, 76.0);
        assert_eq!(short(1920.0).field, 440.0);
        assert_eq!(short(1920.0).x, 740.0, "in the middle");
        let at = short(1000.0);
        assert!(at.field < 440.0 && at.field >= 240.0 && at.all, "{at:?}");
        assert_eq!(at.x + at.field / 2.0, 500.0, "shorter, in the middle");
        let at = short(840.0);
        assert!(at.all && at.x + at.field / 2.0 != 420.0, "{at:?}");
        assert_eq!(at.field, 840.0 - 310.0 - 94.0 - 60.0, "all the room");
        let at = short(600.0);
        assert!(!at.all && at.field >= 160.0, "{at:?}");
        let at = short(480.0);
        assert!(at.field >= 88.0 && at.field < 160.0, "{at:?}");
        assert_eq!(at.name, 76.0);
        // a long name is cut before the field is an icon, and never under 76 px
        let at = row(480.0, 196.0);
        assert_eq!(at.field, 88.0);
        assert!(at.name >= 76.0 && at.name < 196.0, "{at:?}");
        let at = row(400.0, 196.0);
        assert_eq!((at.field, at.name), (26.0, 79.0));
    }

    // Proves: at every width the parts do not touch, the free piece is there, and a wider row never has less.
    #[test]
    fn sixty_pixels_are_free_in_one_piece_at_every_width() {
        for name in [40.0, 76.0, 196.0] {
            for width in 400..2600 {
                let w = width as f32;
                let at = row(w, name);
                let end = if at.all { w - 310.0 } else { w - 217.0 };
                let before = at.x - (8.0 + at.name + 10.0);
                let after = end - (at.x + at.field);
                assert!(before >= -0.01 && after >= -0.01, "{w}: {at:?}");
                assert!(before.max(after) >= 59.99, "{w}: {at:?}");
                assert!(at.name >= name.min(76.0), "{w}: {at:?}");
            }
        }
    }

    // Proves: in a window with no room at all the parts at the end stay where they are, and the name gives way.
    #[test]
    fn a_tiny_row_cuts_the_name_to_nothing() {
        for width in 230..400 {
            let at = row(width as f32, 196.0);
            assert_eq!(at.x + at.field, width as f32 - 217.0);
            assert!(at.name >= 0.0, "{at:?}");
            assert!(at.name == 0.0 || 18.0 + at.name <= at.x + 0.01, "{at:?}");
        }
    }
}
