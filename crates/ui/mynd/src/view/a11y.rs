//! A view's accessible node: a multi-line text field whose children are text runs for a window of lines around the
//! caret (500 by default), each line split at 255 chars (AccessKit's `u8` indices), with the caret and the selection as
//! its `TextSelection` and the document's length in chars as its value's size.
