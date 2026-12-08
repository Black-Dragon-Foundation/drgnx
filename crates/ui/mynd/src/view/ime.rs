//! Text input in a view: the IME's preedit is an inlay at the caret (display-only, never in the document); a commit is
//! one edit at the caret through the one writer, and the caret goes after it; a surrounding delete is one edit too.
