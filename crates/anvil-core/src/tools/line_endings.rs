//! Line endings for the file tools that write.
//!
//! `read_file` shows lines without their endings, so a model sends text
//! with LF breaks even for a CRLF file. `replace_lines` compares the lines
//! it names without their line breaks and writes the new lines with the
//! ending of the lines they replace, so nothing outside the range changes.
//! `write_file` keeps a CRLF file CRLF.

/// The UTF-8 byte order mark, as it appears at the start of a decoded file.
pub(crate) const BOM: char = '\u{feff}';

/// A line ending a text file uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ending {
    /// `\n`.
    Lf,
    /// `\r\n`.
    CrLf,
}

/// Turns every `\r\n` in `text` into `\n`.
pub(crate) fn to_lf(text: &str) -> String {
    text.replace("\r\n", "\n")
}

/// Writes `text` with every line break as `ending`.
pub(crate) fn with_ending(text: &str, ending: Ending) -> String {
    let lf = to_lf(text);
    match ending {
        Ending::Lf => lf,
        Ending::CrLf => lf.replace('\n', "\r\n"),
    }
}

/// The ending of the line break at byte `at` of `text`, if one is there.
fn ending_at(text: &str, at: usize) -> Ending {
    if at > 0 && text.as_bytes()[at - 1] == b'\r' {
        Ending::CrLf
    } else {
        Ending::Lf
    }
}

/// The ending new text takes when it replaces `text[start..end]`.
///
/// That is the ending of the first line the span touches: the first line
/// break at or after `start`. When the span is on a last line with no break,
/// the break before it decides, and a file with no break at all is LF.
pub(crate) fn ending_for_span(text: &str, start: usize) -> Ending {
    debug_assert!(start <= text.len(), "span start past the end of the text");
    if let Some(found) = text[start..].find('\n') {
        return ending_at(text, start + found);
    }
    match text[..start].rfind('\n') {
        Some(found) => ending_at(text, found),
        None => Ending::Lf,
    }
}

/// Whether every line break in `text` is CRLF, and there is at least one.
pub(crate) fn is_all_crlf(text: &str) -> bool {
    let breaks = text.matches('\n').count();
    breaks > 0 && text.matches("\r\n").count() == breaks
}

/// Whether `text` has a line break and none of them is CRLF.
pub(crate) fn is_lf_only(text: &str) -> bool {
    text.contains('\n') && !text.contains("\r\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_line_the_span_touches_decides_the_ending() {
        let text = "a\nb\r\nc";
        assert_eq!(ending_for_span(text, 0), Ending::Lf);
        assert_eq!(ending_for_span(text, 2), Ending::CrLf);
        assert_eq!(
            ending_for_span(text, 5),
            Ending::CrLf,
            "last line, no break"
        );
        assert_eq!(ending_for_span("abc", 1), Ending::Lf);
        assert_eq!(with_ending("x\ny\r\n", Ending::CrLf), "x\r\ny\r\n");
        assert_eq!(with_ending("x\r\ny\n", Ending::Lf), "x\ny\n");
    }

    #[test]
    fn all_crlf_and_lf_only_are_told_apart() {
        assert!(is_all_crlf("a\r\nb\r\n"));
        assert!(!is_all_crlf("a\r\nb\n"));
        assert!(!is_all_crlf("no break"));
        assert!(is_lf_only("a\nb"));
        assert!(!is_lf_only("a\r\nb\n"));
        assert!(!is_lf_only("no break"));
    }
}
