//! The clipboard's types, platform-neutral so their tests run on Linux: which pasteboard type a MIME type is written
//! as on macOS. The AppKit half is `macos::pasteboard`.

/// The pasteboard type a MIME type is written as (`NSPasteboardTypeString` for text, `NSPasteboardTypeFileURL` for a
/// file's URL); any other type keeps its name.
pub fn uti_for_target(target: &str) -> &str {
    match target {
        "STRING"
        | "TEXT"
        | "UTF8_STRING"
        | "COMPOUND_TEXT"
        | "NSStringPboardType"
        | "text/plain"
        | "text/plain;charset=utf-8" => "public.utf8-plain-text",
        "text/uri-list" | "FILE_NAME" | "NSFilenamesPboardType" => "public.file-url",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_map_to_pasteboard_types() {
        assert_eq!(uti_for_target("STRING"), "public.utf8-plain-text");
        assert_eq!(
            uti_for_target("text/plain;charset=utf-8"),
            "public.utf8-plain-text"
        );
        assert_eq!(uti_for_target("text/uri-list"), "public.file-url");
        assert_eq!(uti_for_target("image/png"), "image/png");
    }
}
