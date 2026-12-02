//! Helpers the repository-wide checks in this folder share: walking the
//! source tree and blanking comments and literals.

use std::path::{Path, PathBuf};

/// Every `.rs` file under `dir`, recursively.
pub fn rust_files(dir: &Path, into: &mut Vec<PathBuf>) {
    let entries = std::fs::read_dir(dir).unwrap_or_else(|err| panic!("{}: {err}", dir.display()));
    for entry in entries {
        let path = entry.expect("directory entry").path();
        if path.is_dir() {
            rust_files(&path, into);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            into.push(path);
        }
    }
}

/// `code` with comments replaced by spaces of the same byte length, line
/// breaks kept, so a name inside one is never read as code and offsets
/// still match the original. String and character literals are blanked the
/// same way unless `keep_strings` is set; either way a `//` inside a string
/// is not taken for a comment.
pub fn strip(code: &str, keep_strings: bool) -> String {
    let is_ident = |c: char| c.is_alphanumeric() || c == '_';
    let chars: Vec<(usize, char)> = code.char_indices().collect();
    let byte = |index: usize| chars.get(index).map_or(code.len(), |(at, _)| *at);
    let ch = |index: usize| chars.get(index).map(|(_, c)| *c);
    let mut blanked: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i].1;
        let end = if c == '/' && ch(i + 1) == Some('/') {
            (i..chars.len())
                .find(|&k| chars[k].1 == '\n')
                .unwrap_or(chars.len())
        } else if c == '/' && ch(i + 1) == Some('*') {
            let mut depth = 0usize;
            let mut k = i;
            while k < chars.len() {
                if ch(k) == Some('/') && ch(k + 1) == Some('*') {
                    depth += 1;
                    k += 2;
                } else if ch(k) == Some('*') && ch(k + 1) == Some('/') {
                    depth -= 1;
                    k += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    k += 1;
                }
            }
            k.min(chars.len())
        } else if c == 'r'
            && matches!(ch(i + 1), Some('"' | '#'))
            && (i == 0 || !is_ident(chars[i - 1].1) || chars[i - 1].1 == 'b')
        {
            let hashes = (i + 1..chars.len())
                .take_while(|&k| chars[k].1 == '#')
                .count();
            if ch(i + 1 + hashes) == Some('"') {
                let mut k = i + 2 + hashes;
                while k < chars.len()
                    && !(chars[k].1 == '"' && (0..hashes).all(|h| ch(k + 1 + h) == Some('#')))
                {
                    k += 1;
                }
                (k + 1 + hashes).min(chars.len())
            } else {
                i + 1
            }
        } else if c == '"' {
            let mut k = i + 1;
            while k < chars.len() && chars[k].1 != '"' {
                k += if chars[k].1 == '\\' { 2 } else { 1 };
            }
            (k + 1).min(chars.len())
        } else if c == '\'' && ch(i + 1) == Some('\\') {
            (i + 3..chars.len())
                .find(|&k| chars[k].1 == '\'')
                .map_or(i + 1, |k| k + 1)
        } else if c == '\'' && ch(i + 2) == Some('\'') {
            i + 3
        } else {
            i += 1;
            continue;
        };
        let is_comment = c == '/';
        if is_comment || !keep_strings {
            blanked.push((byte(i), byte(end)));
        }
        i = end.max(i + 1);
    }
    let mut out = String::with_capacity(code.len());
    let mut copied = 0;
    for (from, to) in blanked {
        out.push_str(&code[copied..from]);
        out.extend(
            code[from..to].chars().flat_map(|c| {
                std::iter::repeat_n(if c == '\n' { '\n' } else { ' ' }, c.len_utf8())
            }),
        );
        copied = to;
    }
    out.push_str(&code[copied..]);
    out
}
