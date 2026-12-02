//! Truncating tool output and measuring the full text.

/// Size and shape of a tool's full output, for log records that must never
/// see the content itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct OutputStats {
    /// Byte length of the full output, before truncation.
    pub bytes: usize,
    /// Whether the model saw a truncated copy.
    pub truncated: bool,
    /// SHA-256 of the full output, as redacted.
    pub sha256: [u8; 32],
    /// The exit code of the program the tool ran, for `shell`.
    pub exit_code: Option<i32>,
}

impl OutputStats {
    /// Measures an output.
    ///
    /// # Arguments
    ///
    /// * `content` - The full output.
    /// * `truncated` - Whether the model saw a truncated copy.
    ///
    /// # Returns
    ///
    /// The stats.
    pub fn of(content: &str, truncated: bool) -> Self {
        use sha2::Digest as _;
        Self {
            bytes: content.len(),
            truncated,
            sha256: sha2::Sha256::digest(content.as_bytes()).into(),
            exit_code: None,
        }
    }

    /// The stats with the exit code of the program the tool ran.
    ///
    /// # Arguments
    ///
    /// * `exit_code` - The code, if the tool ran a program.
    ///
    /// # Returns
    ///
    /// The stats.
    pub fn exited(mut self, exit_code: Option<i32>) -> Self {
        self.exit_code = exit_code;
        self
    }
}

/// The SHA-256 of `bytes` as lowercase hex.
///
/// # Arguments
///
/// * `bytes` - What to digest.
///
/// # Returns
///
/// 64 hex digits.
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest as _;
    sha2::Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Cuts `content` to at most `cap` bytes on a character boundary.
///
/// # Arguments
///
/// * `content` - The full output.
/// * `cap` - Byte cap.
///
/// # Returns
///
/// The truncated prefix, or `None` when the content already fits.
pub(crate) fn truncate(content: &str, cap: usize) -> Option<String> {
    if content.len() <= cap {
        return None;
    }
    let mut cut = cap;
    while !content.is_char_boundary(cut) {
        cut -= 1;
    }
    Some(content[..cut].to_owned())
}

/// Appends the truncation note.
///
/// # Arguments
///
/// * `truncated` - The truncated prefix.
/// * `total` - Byte length of the full output.
///
/// # Returns
///
/// The text for the model. The rest of the output is not kept anywhere.
pub(crate) fn with_note(mut truncated: String, total: usize) -> String {
    let shown = truncated.len();
    truncated.push_str(&format!(
        "\n\n[output truncated: {shown} of {total} bytes shown; the rest was not kept]"
    ));
    truncated
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stats_measure_bytes_and_the_digest() {
        let stats = OutputStats::of("héllo", false);
        assert_eq!(stats.bytes, 6);
        assert!(!stats.truncated);
        assert_eq!(sha256_hex(b"hello").len(), 64);
        assert_eq!(stats.exited(Some(3)).exit_code, Some(3));
    }

    #[test]
    fn truncate_respects_char_boundaries() {
        assert_eq!(truncate("abc", 3), None);
        assert_eq!(truncate("abcd", 3), Some("abc".to_owned()));
        assert_eq!(truncate("éé", 3), Some("é".to_owned()));
    }

    #[test]
    fn the_note_says_how_much_was_shown() {
        let text = with_note("ab".to_owned(), 10);
        assert_eq!(
            text,
            "ab\n\n[output truncated: 2 of 10 bytes shown; the rest was not kept]"
        );
    }
}
