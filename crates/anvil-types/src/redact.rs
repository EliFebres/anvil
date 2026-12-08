//! Redaction: the one place secret-shaped text is replaced before it enters
//! a conversation or the session log.
//!
//! [`KEY_SHAPES`] are the built-in patterns. A [`Redactor`] adds the exact values of secret-looking
//! environment variables and a policy's extra patterns, and replaces every
//! match with `[REDACTED:<kind>]`. It reports how many of each kind it
//! replaced, never the value.

use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock, RwLock};

use regex::Regex;
use thiserror::Error;

/// One built-in secret shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyShape {
    /// The kind written into `[REDACTED:<kind>]`.
    pub kind: &'static str,
    /// The regular expression. Written so that this source file never
    /// matches itself.
    pub pattern: &'static str,
}

/// The built-in secret shapes, most specific first.
pub const KEY_SHAPES: &[KeyShape] = &[
    KeyShape {
        kind: "private_key",
        pattern: r"(?s)-----BEGIN ([A-Z0-9]+ )*PRIVATE KEY-----.*?(-----END ([A-Z0-9]+ )*PRIVATE KEY-----|\z)",
    },
    KeyShape {
        kind: "private_key_body",
        pattern: r"(?mR)^(?:[A-Za-z0-9+/]{60,76}={0,2}\r?\n){2,}[A-Za-z0-9+/]{60,76}={0,2}(?:\r?\n[A-Za-z0-9+/]{1,75}={0,2})?$",
    },
    KeyShape {
        kind: "jwt",
        pattern: r"\beyJ[A-Za-z0-9_-]{5,}\.eyJ[A-Za-z0-9_-]{5,}\.[A-Za-z0-9_-]*",
    },
    KeyShape {
        kind: "aws_access_key",
        pattern: r"(AKIA|ASIA)[0-9A-Z]{16}",
    },
    KeyShape {
        kind: "github_token",
        pattern: "github_pat_[A-Za-z0-9_]{22,}",
    },
    KeyShape {
        kind: "github_token",
        pattern: "ghp_[A-Za-z0-9]{36}",
    },
    // GitHub OAuth, user-to-server, installation and refresh tokens. An
    // installation token may be `ghs_<app id>_<JWT>`, hence the dotted tail.
    KeyShape {
        kind: "github_token",
        pattern: r"gh[ousr]_[A-Za-z0-9_]{36,}(?:\.[A-Za-z0-9_-]+)*",
    },
    KeyShape {
        kind: "slack_token",
        pattern: "xox[bp]-[0-9A-Za-z-]{10,}",
    },
    KeyShape {
        kind: "gitlab_token",
        pattern: r"glpat-[0-9A-Za-z_-]{20,}(?:\.[0-9A-Za-z_-]+)*",
    },
    KeyShape {
        kind: "stripe_key",
        pattern: "[sr]k_live_[0-9A-Za-z]{16,}",
    },
    KeyShape {
        kind: "api_key",
        pattern: "sk-[A-Za-z0-9_-]{20,}",
    },
    KeyShape {
        kind: "google_api_key",
        pattern: "AIza[0-9A-Za-z_-]{35}",
    },
    KeyShape {
        kind: "huggingface_token",
        pattern: "hf_[A-Za-z0-9]{20,}",
    },
];

/// Shortest environment value that is redacted because its variable's
/// name looks secret. Shorter values (`1`, `true`, a port) would replace
/// ordinary text. A variable named in `secret_names`, such as the policy's
/// key variable, is redacted whatever its length.
pub const MIN_ENV_VALUE_LEN: usize = 8;

/// The kind of a password in a URL.
pub const URL_PASSWORD_KIND: &str = "url_password";

/// Credentials in a URL, `scheme://user:password@host`: the text up to
/// the password is the first group and the password the second. The user
/// may be empty. A password ends at the first `@`, `/` or white space, so
/// `https://host:8443/a@b` is not one.
static URL_PASSWORD: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(\b[A-Za-z][A-Za-z0-9+.-]*://[^\s/:@]*:)([^\s/@]+)@").ok());

/// The longest kind name a policy pattern may use.
const MAX_KIND_LEN: usize = 40;

/// Why a policy-supplied pattern cannot be used.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RedactError {
    /// The kind is empty, too long, or not lowercase letters, digits, `_`
    /// and `-`.
    #[error(
        "redaction kind `{kind}` must be 1 to {MAX_KIND_LEN} lowercase letters, digits, `_` or `-`"
    )]
    Kind {
        /// The kind as written.
        kind: String,
    },
    /// The regular expression does not compile.
    #[error("redaction pattern `{kind}` is not a valid regular expression: {reason}")]
    Regex {
        /// The pattern's kind.
        kind: String,
        /// What the regex parser said.
        reason: String,
    },
    /// The regular expression matches the empty string, so it would insert
    /// a marker between every character.
    #[error("redaction pattern `{kind}` matches the empty string")]
    MatchesEmpty {
        /// The pattern's kind.
        kind: String,
    },
}

/// A pattern to redact besides the built-in ones: a kind and a regex.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtraPattern {
    /// The kind written into `[REDACTED:<kind>]`.
    pub kind: String,
    /// The regular expression.
    pub regex: String,
}

/// Checks a pattern a policy supplies.
///
/// # Arguments
///
/// * `kind` - The kind name.
/// * `regex` - The regular expression.
///
/// # Returns
///
/// The compiled expression.
///
/// # Errors
///
/// A [`RedactError`] naming the pattern.
pub fn compile_extra(kind: &str, regex: &str) -> Result<Regex, RedactError> {
    let kind_ok = !kind.is_empty()
        && kind.len() <= MAX_KIND_LEN
        && kind
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
    if !kind_ok {
        return Err(RedactError::Kind {
            kind: kind.to_owned(),
        });
    }
    let compiled = Regex::new(regex).map_err(|error| RedactError::Regex {
        kind: kind.to_owned(),
        reason: error.to_string(),
    })?;
    if compiled.is_match("") {
        return Err(RedactError::MatchesEmpty {
            kind: kind.to_owned(),
        });
    }
    Ok(compiled)
}

/// Text after redaction, with what was replaced.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Redacted {
    /// The text with every match replaced by `[REDACTED:<kind>]`.
    pub text: String,
    /// How many matches of each kind were replaced. Never holds a value.
    pub counts: BTreeMap<String, usize>,
}

impl Redacted {
    /// The number of replacements of every kind.
    ///
    /// # Returns
    ///
    /// The sum of [`Redacted::counts`].
    pub fn total(&self) -> usize {
        self.counts.values().sum()
    }
}

/// Replaces secrets in text. Cheap to share behind an `Arc`.
#[derive(Debug, Clone)]
pub struct Redactor {
    /// Kinds and compiled patterns: the built-in shapes, then the policy's.
    patterns: Vec<(String, Regex)>,
    /// Exact environment values, longest first, with `env:<NAME>` kinds.
    values: Vec<(String, String)>,
    /// Exact values learned during the session, with their kinds: an
    /// access token that did not exist when the session began. Every
    /// clone shares this list, so a value added through one is redacted
    /// by all.
    learned: Arc<RwLock<Vec<(String, String)>>>,
}

impl Default for Redactor {
    fn default() -> Self {
        Self::builtin()
    }
}

impl Redactor {
    /// A redactor with the built-in shapes only.
    ///
    /// # Returns
    ///
    /// The redactor.
    pub fn builtin() -> Self {
        let patterns = KEY_SHAPES
            .iter()
            .filter_map(|shape| {
                Regex::new(shape.pattern)
                    .ok()
                    .map(|re| (shape.kind.to_owned(), re))
            })
            .collect::<Vec<_>>();
        debug_assert_eq!(
            patterns.len(),
            KEY_SHAPES.len(),
            "every built-in key shape must compile"
        );
        Self {
            patterns,
            values: Vec::new(),
            learned: Arc::default(),
        }
    }

    /// Adds a secret that came into being during the session, such as an
    /// access token. From now on this redactor and every clone of it
    /// replace the exact value. A value cannot be taken out again.
    ///
    /// # Arguments
    ///
    /// * `kind` - The kind the marker shows.
    /// * `value` - The secret. An empty value is ignored.
    pub fn add_secret(&self, kind: &str, value: &str) {
        let value = value.trim();
        if value.is_empty() {
            return;
        }
        let mut learned = self
            .learned
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !learned.iter().any(|(_, known)| known == value) {
            learned.push((kind.to_owned(), value.to_owned()));
        }
    }

    /// The built-in shapes, the given extra patterns and environment values.
    ///
    /// # Arguments
    ///
    /// * `extra` - Patterns from the policy.
    /// * `env` - Variable names and values to consider, usually
    ///   `std::env::vars()`.
    /// * `secret_names` - Names whose values count as secrets even when
    ///   they do not look secret, such as the policy's `api_key_env`.
    ///
    /// # Returns
    ///
    /// The redactor.
    ///
    /// # Errors
    ///
    /// A [`RedactError`] when an extra pattern is unusable.
    pub fn new(
        extra: &[ExtraPattern],
        env: impl IntoIterator<Item = (String, String)>,
        secret_names: &[String],
    ) -> Result<Self, RedactError> {
        let mut redactor = Self::builtin();
        for pattern in extra {
            let compiled = compile_extra(&pattern.kind, &pattern.regex)?;
            redactor.patterns.push((pattern.kind.clone(), compiled));
        }
        redactor.values = secret_values(env, secret_names);
        Ok(redactor)
    }

    /// Replaces every secret in `text`.
    ///
    /// UTF-16 text read as bytes (`s`, NUL, `k`, NUL, ...) is decoded first
    /// ([`decode_wide`]), so it is matched, and returned, in its decoded
    /// form. Environment values go next, so a key held in a variable is
    /// reported by its variable's name; then the password of a URL with
    /// credentials; the patterns follow in order.
    ///
    /// # Arguments
    ///
    /// * `text` - Any text.
    ///
    /// # Returns
    ///
    /// The redacted text and the count of each kind.
    pub fn redact(&self, text: &str) -> Redacted {
        self.redact_with(text, false)
    }

    /// Replaces every secret in `text` and keeps its line count: a match
    /// that spans lines becomes the marker followed by as many line breaks
    /// as it held, so line numbers after it stay right.
    ///
    /// The file tools redact a whole file this way before they cut out
    /// the lines they show, so a key block is redacted whichever of its
    /// lines are shown.
    ///
    /// # Arguments
    ///
    /// * `text` - Any text.
    ///
    /// # Returns
    ///
    /// The redacted text and the count of each kind.
    pub fn redact_lines(&self, text: &str) -> Redacted {
        self.redact_with(text, true)
    }

    /// [`Redactor::redact`] and [`Redactor::redact_lines`] in one.
    fn redact_with(&self, text: &str, keep_lines: bool) -> Redacted {
        let mut out = Redacted {
            text: decode_wide(text),
            counts: BTreeMap::new(),
        };
        let replacement = |kind: &str, found: &str| {
            let mut marker = marker(kind);
            if keep_lines {
                marker.extend(std::iter::repeat_n('\n', found.matches('\n').count()));
            }
            marker
        };
        let learned = self
            .learned
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for (kind, value) in learned.iter().chain(&self.values) {
            let found = out.text.matches(value.as_str()).count();
            if found > 0 {
                out.text = out.text.replace(value.as_str(), &replacement(kind, value));
                *out.counts.entry(kind.clone()).or_default() += found;
            }
        }
        if let Some(re) = URL_PASSWORD.as_ref() {
            // A password an earlier step already replaced is left as it is.
            let is_new = |caps: &regex::Captures<'_>| !caps[2].starts_with("[REDACTED:");
            let found = re.captures_iter(&out.text).filter(is_new).count();
            if found > 0 {
                out.text = re
                    .replace_all(&out.text, |caps: &regex::Captures<'_>| {
                        if is_new(caps) {
                            format!("{}{}@", &caps[1], marker(URL_PASSWORD_KIND))
                        } else {
                            caps[0].to_owned()
                        }
                    })
                    .into_owned();
                *out.counts.entry(URL_PASSWORD_KIND.to_owned()).or_default() += found;
            }
        }
        for (kind, re) in &self.patterns {
            let found = re.find_iter(&out.text).count();
            if found > 0 {
                out.text = re
                    .replace_all(&out.text, |caps: &regex::Captures<'_>| {
                        replacement(kind, &caps[0])
                    })
                    .into_owned();
                *out.counts.entry(kind.clone()).or_default() += found;
            }
        }
        out
    }
}

/// A run of at least four characters that each have a NUL after them:
/// what ASCII text encoded as UTF-16 looks like when its bytes are read
/// as UTF-8. A NUL before the run belongs to it (big-endian order).
static WIDE_RUN: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"\x00?(?:[^\x00]\x00){4,}").ok());

/// `text` with every run of UTF-16-encoded ASCII ([`WIDE_RUN`]) replaced
/// by its characters, so a key in the output of `git show` for a UTF-16
/// file is one a pattern can match. A NUL anywhere else stays, so binary
/// content still looks binary.
fn decode_wide(text: &str) -> String {
    match WIDE_RUN.as_ref() {
        Some(re) if text.contains('\0') => re
            .replace_all(text, |caps: &regex::Captures<'_>| caps[0].replace('\0', ""))
            .into_owned(),
        _ => text.to_owned(),
    }
}

/// The text that replaces a secret of `kind`.
///
/// # Arguments
///
/// * `kind` - The kind.
///
/// # Returns
///
/// `[REDACTED:<kind>]`.
pub fn marker(kind: &str) -> String {
    format!("[REDACTED:{kind}]")
}

/// The values of variables that hold secrets, longest first, with kinds.
///
/// A variable in `secret_names` counts whenever its value is not empty.
/// Any other counts when its name looks secret
/// ([`crate::child_env::looks_secret`]) and its value is at least
/// [`MIN_ENV_VALUE_LEN`] characters and not a placeholder.
fn secret_values(
    env: impl IntoIterator<Item = (String, String)>,
    secret_names: &[String],
) -> Vec<(String, String)> {
    let mut values: Vec<(String, String)> = env
        .into_iter()
        .filter(|(name, value)| {
            let value = value.trim();
            if secret_names.iter().any(|n| n.eq_ignore_ascii_case(name)) {
                return !value.is_empty();
            }
            crate::child_env::looks_secret(name)
                && value.len() >= MIN_ENV_VALUE_LEN
                && !is_placeholder(value)
        })
        .map(|(name, value)| (format!("env:{name}"), value.trim().to_owned()))
        .collect();
    values.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));
    values.dedup_by(|a, b| a.1 == b.1);
    values
}

/// Whether a value is a placeholder nobody filled in: empty, or wrapped in
/// `<` and `>`.
fn is_placeholder(value: &str) -> bool {
    let value = value.trim();
    value.is_empty() || (value.starts_with('<') && value.ends_with('>'))
}

/// Secret-shaped strings built at run time, so this file never holds one.
#[cfg(test)]
pub(crate) mod fakes {
    /// A fake `sk-` key.
    pub fn api_key() -> String {
        format!("sk-{}", "a1".repeat(20))
    }

    /// A fake AWS access key id.
    pub fn aws() -> String {
        format!("{}{}", "AKIA", "ABCDEFGHIJ234567")
    }

    /// A fake JWT.
    pub fn jwt() -> String {
        format!(
            "{}{}.{}{}.{}",
            "eyJ", "hbGciOiJIUzI1NiJ9", "eyJ", "zdWIiOiIxIn0", "c2lnbmF0dXJl"
        )
    }

    /// The base64 body of a fake key: four full lines and a short one.
    pub fn pem_body() -> String {
        let full = "TUlJRXZRSUJBREFOQmdrcWhraUc5dzBCQVFFRkFBU0NCS2N3Z2dTakFnRUFBb0lC";
        format!("{full}\n{full}\n{full}\n{full}\nAQAB==")
    }

    /// A fake PEM private key block.
    pub fn pem() -> String {
        let label = ["PRIVATE", "KEY"].join(" ");
        format!("-----BEGIN {label}-----\nMIIBVQIBADANBgkqhkiG\n-----END {label}-----")
    }
}

#[cfg(test)]
mod tests {
    use super::fakes::*;
    use super::*;

    #[test]
    fn every_built_in_shape_is_replaced_with_its_kind() {
        let redactor = Redactor::builtin();
        let cases = [
            (api_key(), "api_key"),
            (aws(), "aws_access_key"),
            (jwt(), "jwt"),
            (pem(), "private_key"),
            (format!("ghp_{}", "b".repeat(36)), "github_token"),
            (format!("github_pat_{}", "c".repeat(30)), "github_token"),
            (format!("AIza{}", "d".repeat(35)), "google_api_key"),
            (format!("hf_{}", "e".repeat(24)), "huggingface_token"),
        ];
        for (secret, kind) in cases {
            let out = redactor.redact(&format!("before {secret} after"));
            assert_eq!(
                out.text,
                format!("before [REDACTED:{kind}] after"),
                "{kind}"
            );
            assert_eq!(out.counts.get(kind), Some(&1), "{kind}");
            assert!(!format!("{out:?}").contains(&secret), "{kind}");
        }
    }

    #[test]
    fn a_private_key_cut_off_by_truncation_is_redacted_to_the_end() {
        let pem = pem();
        let cut = &pem[..pem.len() - 10];
        let out = Redactor::builtin().redact(&format!("x\n{cut}"));
        assert_eq!(out.text, "x\n[REDACTED:private_key]");
    }

    #[test]
    fn environment_values_are_redacted_by_variable_name_only_when_secret() {
        let env = [
            ("GITHUB_TOKEN".to_owned(), "tok-value-12345".to_owned()),
            ("MY_ENDPOINT".to_owned(), "endpoint-value-678".to_owned()),
            ("PATH".to_owned(), "/usr/local/bin".to_owned()),
            ("SHORT_KEY".to_owned(), "abc".to_owned()),
            ("EMPTY_SECRET".to_owned(), "<fill me>".to_owned()),
        ];
        let redactor = Redactor::new(&[], env, &["MY_ENDPOINT".to_owned()]).expect("builds");
        let out = redactor.redact("a tok-value-12345 b endpoint-value-678 c /usr/local/bin abc");
        assert_eq!(
            out.text,
            "a [REDACTED:env:GITHUB_TOKEN] b [REDACTED:env:MY_ENDPOINT] c /usr/local/bin abc"
        );
        assert_eq!(out.total(), 2);
    }

    #[test]
    fn policy_patterns_are_added_and_checked() {
        let extra = [ExtraPattern {
            kind: "employee_id".to_owned(),
            regex: r"\bEMP-[0-9]{6}\b".to_owned(),
        }];
        let redactor = Redactor::new(&extra, [], &[]).expect("builds");
        let out = redactor.redact("EMP-123456 and EMP-654321");
        assert_eq!(
            out.text,
            "[REDACTED:employee_id] and [REDACTED:employee_id]"
        );
        assert_eq!(out.counts.get("employee_id"), Some(&2));

        assert!(matches!(
            compile_extra("Bad Kind", "x"),
            Err(RedactError::Kind { .. })
        ));
        assert!(matches!(
            compile_extra("k", "("),
            Err(RedactError::Regex { .. })
        ));
        assert!(matches!(
            compile_extra("k", "a*"),
            Err(RedactError::MatchesEmpty { .. })
        ));
    }

    #[test]
    fn a_private_key_body_without_its_header_is_redacted() {
        let body = pem_body();
        let out = Redactor::builtin().redact(&format!("x\n{body}\ny"));
        assert_eq!(out.text, "x\n[REDACTED:private_key_body]\ny");
        assert_eq!(out.counts.get("private_key_body"), Some(&1));
        let crlf = body.replace('\n', "\r\n");
        let out = Redactor::builtin().redact(&format!("x\r\n{crlf}\r\ny"));
        assert_eq!(out.text, "x\r\n[REDACTED:private_key_body]\r\ny");
    }

    #[test]
    fn two_long_base64_lines_are_not_a_key_body() {
        let line = "QUJD".repeat(16);
        let text = format!("{line}\n{line}\n");
        assert_eq!(Redactor::builtin().redact(&text).text, text);
    }

    #[test]
    fn redact_lines_keeps_the_line_count() {
        let text = format!("a\n{}\nb\n{}\nc", pem(), pem_body());
        let out = Redactor::builtin().redact_lines(&text);
        assert_eq!(out.text.lines().count(), text.lines().count());
        assert!(out.text.ends_with("\nc"), "{}", out.text);
        assert!(!out.text.contains("MIIB"), "{}", out.text);
        assert_eq!(out.total(), 2);
    }

    #[test]
    fn an_aws_key_id_glued_to_a_word_is_redacted() {
        let out = Redactor::builtin().redact(&format!("_x{}y", aws()));
        assert_eq!(out.text, "_x[REDACTED:aws_access_key]y");
    }

    #[test]
    fn github_slack_gitlab_and_stripe_tokens_are_redacted() {
        let redactor = Redactor::builtin();
        let cases = [
            (format!("gho_{}", "a1B2".repeat(9)), "github_token"),
            (format!("ghu_{}", "a1B2".repeat(9)), "github_token"),
            (format!("ghs_{}", "a1B2".repeat(9)), "github_token"),
            (format!("ghr_{}", "a1B2".repeat(9)), "github_token"),
            (
                format!(
                    "xoxb-{}-{}-{}",
                    "1".repeat(12),
                    "2".repeat(13),
                    "aB3".repeat(8)
                ),
                "slack_token",
            ),
            (
                format!(
                    "xoxp-{}-{}-{}",
                    "1".repeat(12),
                    "2".repeat(13),
                    "aB3".repeat(8)
                ),
                "slack_token",
            ),
            (format!("glpat-{}", "a1B2_".repeat(4)), "gitlab_token"),
            (format!("sk_live_{}", "a1B2".repeat(6)), "stripe_key"),
            (format!("rk_live_{}", "a1B2".repeat(6)), "stripe_key"),
        ];
        for (secret, kind) in cases {
            let out = redactor.redact(&format!("before {secret} after"));
            assert_eq!(
                out.text,
                format!("before [REDACTED:{kind}] after"),
                "{}",
                &secret[..5]
            );
            assert_eq!(out.counts.get(kind), Some(&1), "{}", &secret[..5]);
        }
    }

    #[test]
    fn a_password_in_a_url_is_redacted_and_the_rest_of_the_url_stays() {
        let redactor = Redactor::builtin();
        for (text, want) in [
            (
                "postgres://app:hunter2secret@db.internal:5432/main",
                "postgres://app:[REDACTED:url_password]@db.internal:5432/main",
            ),
            (
                "url = https://deploy:p%40ss-w0rd@git.example/r.git",
                "url = https://deploy:[REDACTED:url_password]@git.example/r.git",
            ),
            (
                "ftp://:onlypass@host and amqp://u:pw@h",
                "ftp://:[REDACTED:url_password]@host and amqp://u:[REDACTED:url_password]@h",
            ),
        ] {
            let out = redactor.redact(text);
            assert_eq!(out.text, want);
            assert_eq!(out.counts.get("url_password"), Some(&out.total()), "{text}");
        }
        for plain in [
            "https://example.com:8443/path@v2",
            "http://localhost:8080/a?b=c@d",
            "git@github.com:owner/repo.git",
            "https://user@example.com/x",
            "https://example.com/a:b@c",
        ] {
            assert_eq!(redactor.redact(plain).text, plain, "{plain}");
        }
    }

    #[test]
    fn utf16_text_is_redacted_on_its_decoded_form() {
        let key = api_key();
        // What `git show` prints for a UTF-16 file, read as bytes: a byte
        // order mark, then a NUL after (or before) every ASCII character.
        let little: String = format!("key={key}\n")
            .chars()
            .flat_map(|c| [c, '\0'])
            .collect();
        let big: String = format!("key={key}\n")
            .chars()
            .flat_map(|c| ['\0', c])
            .collect();
        for text in [format!("\u{fffd}\u{fffd}{little}"), big] {
            let out = Redactor::builtin().redact(&text);
            assert_eq!(out.counts.get("api_key"), Some(&1), "{out:?}");
            assert!(out.text.contains("key=[REDACTED:api_key]\n"), "{out:?}");
            let lines = Redactor::builtin().redact_lines(&text);
            assert_eq!(lines.counts.get("api_key"), Some(&1));
            assert_eq!(lines.text.matches('\n').count(), text.matches('\n').count());
            assert!(!lines.text.contains('\0'));
        }
        let binary = "todo\0binary\0\0\0x";
        assert_eq!(Redactor::builtin().redact(binary).text, binary);
    }

    #[test]
    fn the_policys_key_value_is_redacted_whatever_its_length_or_shape() {
        let named = ["MODEL_ACCESS".to_owned()];
        for value in ["abc12", "x", "<placeholder-looking-key>"] {
            let env = [("MODEL_ACCESS".to_owned(), format!(" {value} "))];
            let redactor = Redactor::new(&[], env, &named).expect("builds");
            let out = redactor.redact(&format!("Bearer {value}; echoed {value}"));
            assert_eq!(
                out.text,
                "Bearer [REDACTED:env:MODEL_ACCESS]; echoed [REDACTED:env:MODEL_ACCESS]"
            );
            assert_eq!(out.total(), 2);
        }
        let empty = [("MODEL_ACCESS".to_owned(), "  ".to_owned())];
        let redactor = Redactor::new(&[], empty, &named).expect("builds");
        assert_eq!(
            redactor.redact("a b").text,
            "a b",
            "an unset key is no value"
        );
        // A variable that only looks secret keeps the length and
        // placeholder rules, so `1` or `true` is not replaced everywhere.
        let looks = [("SHORT_KEY".to_owned(), "abc".to_owned())];
        let redactor = Redactor::new(&[], looks, &named).expect("builds");
        assert_eq!(redactor.redact("abc").text, "abc");
    }

    #[test]
    fn ordinary_text_is_left_alone() {
        let text = "fn main() { let sk = \"sk-short\"; } // AKIA in prose; eyJ.eyJ.";
        assert_eq!(Redactor::builtin().redact(text).text, text);
    }

    #[test]
    fn a_secret_learned_during_the_session_is_redacted_by_every_clone() {
        let redactor = Redactor::builtin();
        let clone = redactor.clone();
        let token = "opaque-session-token-0123456789";
        assert!(clone.redact(token).text.contains(token));
        redactor.add_secret("entra_token", token);
        redactor.add_secret("entra_token", token);
        redactor.add_secret("entra_token", "  ");
        let out = clone.redact(&format!("Bearer {token} and again {token}"));
        assert_eq!(
            out.text,
            "Bearer [REDACTED:entra_token] and again [REDACTED:entra_token]"
        );
        assert_eq!(out.counts.get("entra_token"), Some(&2));
        assert_eq!(clone.redact("nothing secret").text, "nothing secret");
    }
}
