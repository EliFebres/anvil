//! The patterns of the policy's `[files] deny`: which files the file tools
//! never open, on top of the built-in list of secret files.
//!
//! A pattern is matched against a path relative to the project root, with
//! `/` between its parts, the way a `.gitignore` line is:
//!
//! - A pattern without a `/` matches that name at any depth: `*.kdbx`
//!   matches `vault.kdbx` and `a/b/vault.kdbx`.
//! - A pattern with a `/` starts at the project root: `private/**` matches
//!   everything below the folder `private` in the root. A leading `/` says
//!   the same thing for a single name: `/secrets.json`.
//! - `*` and `?` stay inside one name, `**` stands for any number of
//!   folders, and a file below a folder that matches is matched too.
//! - Letter case is ignored, and `\` is read as `/`.

/// One part of a pattern between two `/`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Part {
    /// `**`: any number of folders, none included.
    AnyDepth,
    /// A name with `*` and `?`, in lower case.
    Name(String),
}

/// The compiled `[files] deny` patterns.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DenyList {
    /// Each pattern as parts from the project root.
    patterns: Vec<Vec<Part>>,
}

impl DenyList {
    /// Compiles the patterns of a policy.
    ///
    /// # Arguments
    ///
    /// * `patterns` - The patterns as the policy writes them.
    ///
    /// # Returns
    ///
    /// The list.
    ///
    /// # Errors
    ///
    /// A message naming the first pattern that is empty, absolute, climbs
    /// with `..`, or uses a form this matcher does not have (`[...]`,
    /// `{...}`, a leading `!`, or `**` inside a name).
    pub fn parse(patterns: &[String]) -> Result<Self, String> {
        patterns
            .iter()
            .map(|pattern| compile(pattern).map_err(|why| format!("`{pattern}` {why}")))
            .collect::<Result<Vec<_>, _>>()
            .map(|patterns| Self { patterns })
    }

    /// Whether there is no pattern.
    ///
    /// # Returns
    ///
    /// `true` for an empty list.
    pub fn is_empty(&self) -> bool {
        self.patterns.is_empty()
    }

    /// The patterns as globs from the project root, with `/` between the
    /// parts and `**` for any number of folders: `**/*.kdbx` for the
    /// pattern `*.kdbx`. git reads the same form as a `glob` pathspec.
    ///
    /// # Returns
    ///
    /// One glob per pattern, in lower case. A file below a folder that a
    /// glob matches is denied too, which the glob itself does not say.
    pub fn globs(&self) -> Vec<String> {
        self.patterns
            .iter()
            .map(|pattern| {
                pattern
                    .iter()
                    .map(|part| match part {
                        Part::AnyDepth => "**",
                        Part::Name(name) => name.as_str(),
                    })
                    .collect::<Vec<_>>()
                    .join("/")
            })
            .collect()
    }

    /// Whether a path matches a pattern.
    ///
    /// # Arguments
    ///
    /// * `parts` - The names of the path from the project root, the file
    ///   name last.
    ///
    /// # Returns
    ///
    /// `true` when a pattern matches the path or a folder above it.
    pub fn matches<S: AsRef<str>>(&self, parts: &[S]) -> bool {
        let parts: Vec<String> = parts
            .iter()
            .map(|part| part.as_ref().to_lowercase())
            .collect();
        self.patterns
            .iter()
            .any(|pattern| (1..=parts.len()).any(|length| parts_match(pattern, &parts[..length])))
    }
}

/// Compiles one pattern, or says what is wrong with it.
fn compile(pattern: &str) -> Result<Vec<Part>, String> {
    let text = pattern.trim().replace('\\', "/").to_lowercase();
    if text.is_empty() {
        return Err("is empty".to_owned());
    }
    if let Some(found) = text.chars().find(|c| matches!(c, '[' | ']' | '{' | '}')) {
        return Err(format!(
            "uses `{found}`; a pattern has names, `*`, `?` and `**` only"
        ));
    }
    if text.starts_with('!') {
        return Err("starts with `!`; a pattern cannot take a file back out".to_owned());
    }
    if text.starts_with("//") || text.contains(':') {
        return Err("is an absolute path; a pattern is relative to the project root".to_owned());
    }
    let rooted = text.trim_end_matches('/').contains('/');
    let mut parts = Vec::new();
    if !rooted {
        parts.push(Part::AnyDepth);
    }
    for name in text.split('/').filter(|name| !name.is_empty()) {
        match name {
            "**" => parts.push(Part::AnyDepth),
            ".." | "." => {
                return Err("holds `.` or `..`; write the path from the project root".to_owned());
            }
            name if name.contains("**") => {
                return Err("uses `**` inside a name; `**` stands alone between `/`".to_owned());
            }
            name => parts.push(Part::Name(name.to_owned())),
        }
    }
    if parts.iter().all(|part| *part == Part::AnyDepth) {
        return Err("names no file".to_owned());
    }
    Ok(parts)
}

/// Whether the pattern's parts match exactly these path names.
fn parts_match(pattern: &[Part], path: &[String]) -> bool {
    match pattern.split_first() {
        None => path.is_empty(),
        // A final `**` stands for what is below the folder, not the folder.
        Some((Part::AnyDepth, [])) => !path.is_empty(),
        Some((Part::AnyDepth, rest)) => {
            (0..=path.len()).any(|skipped| parts_match(rest, &path[skipped..]))
        }
        Some((Part::Name(name), rest)) => path.split_first().is_some_and(|(first, tail)| {
            name_matches(name.as_bytes(), first.as_bytes()) && parts_match(rest, tail)
        }),
    }
}

/// Whether a name with `*` and `?` matches a file name, both in lower case.
fn name_matches(pattern: &[u8], name: &[u8]) -> bool {
    match pattern.split_first() {
        None => name.is_empty(),
        Some((b'*', rest)) => (0..=name.len()).any(|taken| name_matches(rest, &name[taken..])),
        Some((b'?', rest)) => !name.is_empty() && name_matches(rest, &name[1..]),
        Some((byte, rest)) => name.first() == Some(byte) && name_matches(rest, &name[1..]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(patterns: &[&str]) -> DenyList {
        let patterns: Vec<String> = patterns.iter().map(|p| (*p).to_owned()).collect();
        DenyList::parse(&patterns).expect("compiles")
    }

    fn denies(list: &DenyList, path: &str) -> bool {
        let parts: Vec<&str> = path.split('/').collect();
        list.matches(&parts)
    }

    #[test]
    fn the_patterns_the_review_wrote_match_what_they_look_like() {
        let deny = list(&["*.secret", "private/**", "/private/*"]);
        for path in [
            "db.secret",
            "a/b/DB.SECRET",
            "private/notes.txt",
            "private/deep/er/notes.txt",
            "Private/x",
        ] {
            assert!(denies(&deny, path), "{path}");
        }
        for path in ["db.secrets", "src/private/notes.txt", "private", "a.txt"] {
            assert!(!denies(&deny, path), "{path}");
        }
    }

    #[test]
    fn patterns_follow_the_gitignore_rules() {
        for (pattern, matching, other) in [
            (
                "*.kdbx",
                vec!["v.kdbx", "a/b/v.KDBX"],
                vec!["v.kdbx2", "kdbx"],
            ),
            ("**/*.kdbx", vec!["v.kdbx", "a/v.kdbx"], vec!["v.txt"]),
            (
                "secrets",
                vec!["secrets", "a/secrets", "a/secrets/x/y"],
                vec!["a/secrets.txt"],
            ),
            (
                "/secrets.json",
                vec!["secrets.json", "SECRETS.JSON"],
                vec!["a/secrets.json"],
            ),
            (
                "config/*.toml",
                vec!["config/a.toml"],
                vec!["config/sub/a.toml", "x/config/a.toml"],
            ),
            (
                "config/**/*.toml",
                vec!["config/a.toml", "config/s/t/a.toml"],
                vec!["a.toml"],
            ),
            (
                "build/",
                vec!["build/out.bin", "src/build/x"],
                vec!["build.rs"],
            ),
            ("a/**", vec!["a/b", "a/b/c"], vec!["a", "b/a/c"]),
            (
                "**/keys/**",
                vec!["keys/a", "x/keys/a/b"],
                vec!["keys", "x/keys"],
            ),
            ("id_?.txt", vec!["id_a.txt"], vec!["id_.txt", "id_ab.txt"]),
            (
                r"private\*.txt",
                vec!["private/a.txt"],
                vec!["private/a/b.txt"],
            ),
        ] {
            let deny = list(&[pattern]);
            for path in matching {
                assert!(denies(&deny, path), "`{pattern}` matches {path}");
            }
            for path in other {
                assert!(!denies(&deny, path), "`{pattern}` leaves {path}");
            }
        }
        assert!(list(&[]).is_empty());
        assert!(!denies(&list(&[]), "a"));
    }

    #[test]
    fn patterns_that_cannot_be_matched_are_refused_with_the_reason() {
        for pattern in [
            "",
            " ",
            "a[",
            "[ab].txt",
            "{a,b}",
            "!keep.txt",
            r"C:\secrets\*",
            "//server/share/*",
            "../outside",
            "a/../b",
            "a**b",
            "**",
            "/",
            "**/",
        ] {
            let error = DenyList::parse(&[pattern.to_owned()]).expect_err(pattern);
            assert!(error.starts_with(&format!("`{pattern}`")), "{error}");
        }
    }
}
