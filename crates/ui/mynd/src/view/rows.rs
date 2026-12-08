//! A view's items: the visible rows (plus overscan) from the display map, each with its background decorations under
//! its text (inset and rounded, the look's highlight rule) in the content layer; the caret, the other writers' bars and
//! their name tags on the view's overlay layer, so a blink or a cursor move never re-rasters text.
