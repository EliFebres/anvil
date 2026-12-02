//! The workspace jail: which paths anvil's own file tools may open.
//!
//! Every file tool (`read_file`, `write_file`, `edit_file`, `glob`, `grep`,
//! `list_dir`, `outline`) resolves its path, symlinks and `..` included,
//! before it opens anything. The resolved path must lie inside the project
//! root; nothing widens that. On top of that, files that hold secrets or
//! credentials are refused wherever they are, and the policy file and the
//! log folder are never written.
//!
//! This confines anvil's file tools only. A `shell` command the policy
//! allows and the user approves runs with the user's own rights and is not
//! confined here.

use std::path::{Component, Path, PathBuf};

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};

/// Compiled path globs the file tools refuse; see [`deny_globs`].
pub type DeniedPaths = GlobSet;

/// Paths the file tools refuse on top of the built-in secret list, and
/// paths they never write.
#[derive(Debug, Clone, Default)]
pub struct Workspace {
    /// Path globs the tools refuse and searches skip, from the policy's
    /// `[files] deny`; see [`deny_globs`].
    pub denied: Option<DeniedPaths>,
    /// Paths the tools never write, wherever they lie, in any letter case
    /// and whether or not they exist yet: the policy file and the log
    /// folder with everything under it.
    pub protected: Vec<PathBuf>,
}

impl Workspace {
    /// Whether the file tools must not open `path`: it holds secrets
    /// ([`holds_secrets`]) or matches a denied glob.
    ///
    /// # Arguments
    ///
    /// * `path` - The path, ideally already resolved.
    ///
    /// # Returns
    ///
    /// `true` when the tools refuse it and searches skip it.
    pub fn refuses(&self, path: &Path) -> bool {
        holds_secrets(path)
            || self
                .denied
                .as_ref()
                .is_some_and(|globs| globs.is_match(path))
    }
}

/// Compiles path globs for [`Workspace::denied`], without regard to case.
///
/// # Arguments
///
/// * `patterns` - Globs such as `**/*.kdbx`, matched against the whole
///   resolved path with `/` as the separator.
///
/// # Returns
///
/// The set, or `None` when there are no patterns.
///
/// # Errors
///
/// A message naming the first pattern that does not compile.
pub fn deny_globs(patterns: &[String]) -> Result<Option<DeniedPaths>, String> {
    if patterns.is_empty() {
        return Ok(None);
    }
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        let glob = GlobBuilder::new(pattern)
            .case_insensitive(true)
            .literal_separator(true)
            .build()
            .map_err(|error| format!("`{pattern}` is not a valid glob: {error}"))?;
        builder.add(glob);
    }
    builder
        .build()
        .map(Some)
        .map_err(|error| format!("the deny globs do not compile: {error}"))
}

/// Path pieces that mark a credential, key or browser store, as consecutive
/// path components compared without regard to case. Any path that contains
/// one of these sequences is refused.
const SECRET_DIRS: &[&[&str]] = &[
    // SSH, cloud and cluster credentials.
    &[".ssh"],
    &[".aws"],
    &[".azure"],
    &[".config", "gcloud"],
    &[".kube"],
    &[".docker", "config.json"],
    &[".gnupg"],
    &[".password-store"],
    // A repository's own git config can hold remote URLs with tokens.
    &[".git", "config"],
    // Browser profiles.
    &[".mozilla"],
    &[".config", "google-chrome"],
    &[".config", "chromium"],
    &[".config", "microsoft-edge"],
    &["library", "application support", "google", "chrome"],
    &["library", "application support", "firefox"],
    &["library", "application support", "microsoft edge"],
    &["library", "cookies"],
    &["appdata", "local", "google", "chrome", "user data"],
    &["appdata", "local", "microsoft", "edge", "user data"],
    &["appdata", "roaming", "mozilla", "firefox"],
    // Keychains and credential stores.
    &["library", "keychains"],
    &[".local", "share", "keyrings"],
    &["appdata", "roaming", "microsoft", "credentials"],
    &["appdata", "local", "microsoft", "credentials"],
    &["appdata", "roaming", "microsoft", "protect"],
];

/// File names that hold credentials wherever they are.
const SECRET_FILES: &[&str] = &[
    ".netrc",
    "_netrc",
    ".git-credentials",
    ".pgpass",
    ".npmrc",
    ".pypirc",
];

/// Starts of file names that hold private keys or credentials: SSH keys
/// (`id_rsa`, `id_ed25519`, `id_ecdsa`, `id_dsa`, their `_sk` security-key
/// forms and their `.pub` and backup copies) and any `credentials*` file.
const SECRET_PREFIXES: &[&str] = &["id_rsa", "id_ed25519", "id_ecdsa", "id_dsa", "credentials"];

/// Extensions of key and certificate stores: PEM and PKCS#12 files, PuTTY
/// private keys, Java key stores and KeePass databases.
const SECRET_EXTENSIONS: &[&str] = &[
    ".pem",
    ".key",
    ".pfx",
    ".p12",
    ".ppk",
    ".jks",
    ".keystore",
    ".kdbx",
];

/// Suffixes of `.env.*` files that hold examples rather than secrets.
const ENV_EXAMPLE_SUFFIXES: &[&str] = &[".example", ".sample", ".template"];

/// Whether `path` is, or lies inside, a place that holds secrets: a `.env`
/// file, a key or certificate file (`*.pem`, `*.key`, `*.pfx`, `*.p12`,
/// `id_rsa*`, `id_ed25519*`, `id_ecdsa*`, `id_dsa*`), a credentials file (`credentials*`,
/// `.netrc`, `.npmrc`, `.pypirc`, `.git-credentials`), a repository's
/// `.git/config`, an SSH, cloud or GPG folder, a browser profile, or a
/// keychain.
///
/// # Arguments
///
/// * `path` - The path, ideally already resolved.
///
/// # Returns
///
/// `true` when the file tools must not open it.
pub fn holds_secrets(path: &Path) -> bool {
    let parts: Vec<String> = path
        .components()
        .filter_map(|component| match component {
            Component::Normal(part) => Some(part.to_string_lossy().to_lowercase()),
            _ => None,
        })
        .collect();
    if let Some(name) = parts.last()
        && (is_env_file(name)
            || SECRET_FILES.contains(&name.as_str())
            || SECRET_PREFIXES
                .iter()
                .any(|prefix| name.starts_with(prefix))
            || SECRET_EXTENSIONS
                .iter()
                .any(|extension| name.ends_with(extension)))
    {
        return true;
    }
    SECRET_DIRS.iter().any(|pattern| {
        parts
            .windows(pattern.len())
            .any(|window| window.iter().zip(pattern.iter()).all(|(a, b)| a == b))
    })
}

/// Whether `path` is, or lies inside, a git directory: a `.git` folder or
/// file at any depth (which covers worktrees and submodules, whose git
/// directories live under the main `.git`), or a folder git itself would
/// take for one because it holds `HEAD`, `objects` and `refs` (a bare
/// repository or a separate git directory).
///
/// Writing there could plant a git hook script or change the config that
/// git, and anvil's own git calls, read.
///
/// # Arguments
///
/// * `path` - The path, already resolved.
///
/// # Returns
///
/// `true` when the file tools must not write to it.
pub fn inside_git_dir(path: &Path) -> bool {
    let named_git = path.components().any(
        |component| matches!(component, Component::Normal(part) if part.eq_ignore_ascii_case(".git")),
    );
    named_git || path.ancestors().any(is_git_directory)
}

/// Whether `dir` has the three entries git checks to recognise a git directory.
fn is_git_directory(dir: &Path) -> bool {
    dir.join("HEAD").is_file() && dir.join("objects").is_dir() && dir.join("refs").is_dir()
}

/// The path Windows opens for `path`: trailing dots and spaces stripped
/// from every component, as the Win32 layer does before it reaches the
/// file system.
///
/// # Arguments
///
/// * `path` - The path as the model wrote it.
///
/// # Returns
///
/// The folded path, or `None` when a component contains `:` (an
/// alternate data stream such as `::$DATA`) or folds to nothing.
pub fn win32_fold(path: &Path) -> Option<PathBuf> {
    let mut folded = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(name) => {
                let name = name.to_string_lossy();
                let trimmed = name.trim_end_matches(['.', ' ']);
                if trimmed.is_empty() || name.contains(':') {
                    return None;
                }
                folded.push(trimmed);
            }
            other => folded.push(other),
        }
    }
    Some(folded)
}

/// Whether a lower-cased file name is `.env` or a `.env.*` that is not an example.
fn is_env_file(name: &str) -> bool {
    name == ".env"
        || (name.starts_with(".env.")
            && !ENV_EXAMPLE_SUFFIXES
                .iter()
                .any(|suffix| name.ends_with(suffix)))
}

/// Whether `path` lies inside `dir`, comparing both in their canonical form.
///
/// # Arguments
///
/// * `dir` - The folder.
/// * `path` - A path already resolved against the file system.
///
/// # Returns
///
/// `true` when `path` is `dir` or below it.
pub fn is_within(dir: &Path, path: &Path) -> bool {
    path.starts_with(canonical(dir))
}

/// Whether `path` lies inside `dir`, ignoring letter case, with `dir`
/// resolved as far as it exists.
///
/// For paths that must stay closed whether or not they exist yet: a
/// folder nobody has created is still compared in the canonical form of
/// its nearest existing parent, and on a file system that ignores case
/// `C:\LOGS` is the same folder as `C:\logs`.
///
/// # Arguments
///
/// * `dir` - The folder.
/// * `path` - A path already resolved against the file system.
///
/// # Returns
///
/// `true` when `path` is `dir` or below it.
pub fn is_within_any_case(dir: &Path, path: &Path) -> bool {
    let fold = |path: &Path| -> Vec<String> {
        path.components()
            .map(|part| part.as_os_str().to_string_lossy().to_lowercase())
            .collect()
    };
    let (dir, path) = (fold(&canonical_prefix(dir)), fold(path));
    path.len() >= dir.len() && path[..dir.len()] == dir[..]
}

/// `path` with its longest existing ancestor in canonical form and the
/// rest appended as written.
pub(crate) fn canonical_prefix(path: &Path) -> PathBuf {
    let mut tail = Vec::new();
    let mut current = path;
    loop {
        if let Ok(resolved) = std::fs::canonicalize(current) {
            return tail.iter().rev().fold(resolved, |out, part| out.join(part));
        }
        match (current.parent(), current.file_name()) {
            (Some(parent), Some(name)) => {
                tail.push(name.to_owned());
                current = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

/// The canonical form of `path`, or `path` itself when it cannot be resolved.
pub(crate) fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_files_hold_secrets_and_examples_do_not() {
        for path in [".env", "a/.env", "a/.env.local", "a/.ENV.Production"] {
            assert!(holds_secrets(Path::new(path)), "{path}");
        }
        for path in [
            ".env.example",
            "a/.env.sample",
            "env.rs",
            "src/environment.md",
        ] {
            assert!(!holds_secrets(Path::new(path)), "{path}");
        }
    }

    #[test]
    fn credential_and_browser_stores_hold_secrets_on_every_system() {
        for path in [
            "/home/u/.ssh/id_ed25519",
            "/home/u/.aws/credentials",
            "/home/u/.config/gcloud/application_default_credentials.json",
            "/home/u/.kube/config",
            "/home/u/.docker/config.json",
            "/home/u/.netrc",
            "/home/u/.git-credentials",
            "/home/u/.mozilla/firefox/x.default/logins.json",
            "/home/u/.local/share/keyrings/login.keyring",
            "/Users/u/Library/Keychains/login.keychain-db",
            "/Users/u/Library/Application Support/Google/Chrome/Default/Cookies",
            r"C:\Users\u\AppData\Local\Google\Chrome\User Data\Default\Login Data",
            r"C:\Users\u\AppData\Local\Microsoft\Edge\User Data\Default\Login Data",
            r"C:\Users\u\AppData\Roaming\Microsoft\Credentials\ABC",
            r"C:\Users\u\AppData\Roaming\Microsoft\Protect\S-1-5",
        ] {
            let path = path.replace(['\\', '/'], std::path::MAIN_SEPARATOR_STR);
            assert!(holds_secrets(Path::new(&path)), "{path}");
        }
    }

    #[test]
    fn putty_java_and_password_manager_stores_hold_secrets() {
        for path in [
            "keys/server.ppk",
            "android/release.jks",
            "android/debug.KEYSTORE",
            "vault/passwords.kdbx",
        ] {
            let path = path.replace('/', std::path::MAIN_SEPARATOR_STR);
            assert!(holds_secrets(Path::new(&path)), "{path}");
        }
    }

    #[test]
    fn keys_certificates_and_credential_files_hold_secrets_anywhere() {
        for path in [
            "certs/server.pem",
            "deploy/tls.KEY",
            "win/cert.pfx",
            "win/cert.p12",
            "keys/id_rsa",
            "keys/id_rsa.pub",
            "backup/id_ed25519.old",
            "keys/id_ecdsa",
            "keys/id_ecdsa.pub",
            "keys/id_ecdsa_sk",
            "keys/id_ed25519_sk.old",
            "keys/id_dsa",
            "credentials",
            "config/credentials.json",
            "home/.npmrc",
            "home/.pypirc",
            "repo/.git/config",
            "repo/.GIT/Config",
        ] {
            let path = path.replace('/', std::path::MAIN_SEPARATOR_STR);
            assert!(holds_secrets(Path::new(&path)), "{path}");
        }
        for path in [
            "src/keyboard.rs",
            "docs/pem-format.md",
            "src/credential_store.rs",
            ".git/HEAD",
            "config/git.toml",
        ] {
            assert!(!holds_secrets(Path::new(path)), "{path}");
        }
    }

    #[test]
    fn ordinary_project_files_do_not_hold_secrets() {
        for path in [
            "src/main.rs",
            "docs/ssh.md",
            ".github/workflows/ci.yml",
            "config/docker.json",
            "library/cookies.rs",
        ] {
            assert!(!holds_secrets(Path::new(path)), "{path}");
        }
    }

    #[test]
    fn win32_fold_strips_trailing_dots_and_spaces_and_refuses_streams() {
        let fold = |text: &str| win32_fold(Path::new(text));
        assert_eq!(
            fold("etc/policy.toml."),
            Some(PathBuf::from("etc/policy.toml"))
        );
        assert_eq!(
            fold("etc/policy.toml "),
            Some(PathBuf::from("etc/policy.toml"))
        );
        assert_eq!(
            fold("etc./policy.toml"),
            Some(PathBuf::from("etc/policy.toml"))
        );
        assert_eq!(fold("notes.md. . "), Some(PathBuf::from("notes.md")));
        assert_eq!(fold("../a/./b.txt"), Some(PathBuf::from("../a/b.txt")));
        assert_eq!(fold("src/main.rs"), Some(PathBuf::from("src/main.rs")));
        assert_eq!(fold("etc/policy.toml::$DATA"), None);
        assert_eq!(fold("notes.txt:hidden"), None);
        assert_eq!(
            fold("a/.../b"),
            None,
            "a name of only dots folds to nothing"
        );
    }

    #[test]
    fn a_protected_path_is_matched_in_any_case_and_before_it_exists() {
        let dir = tempfile::tempdir().expect("dir");
        let root = canonical(dir.path());
        let logs = root.join("logs");
        assert!(is_within_any_case(
            &logs,
            &root.join("logs").join("a.jsonl")
        ));
        assert!(is_within_any_case(
            &logs,
            &root.join("LOGS").join("day").join("A.JSONL")
        ));
        assert!(is_within_any_case(&logs, &root.join("Logs")));
        assert!(!is_within_any_case(&logs, &root.join("logs.txt")));
        assert!(!is_within_any_case(&logs, &root));
        let policy = root.join("policy.toml");
        assert!(is_within_any_case(&policy, &root.join("POLICY.toml")));
        assert!(!is_within_any_case(&policy, &root.join("policy.toml.bak")));
    }

    #[test]
    fn within_compares_canonical_paths() {
        let dir = tempfile::tempdir().expect("dir");
        std::fs::create_dir(dir.path().join("sub")).expect("mkdir");
        let inside = canonical(&dir.path().join("sub"));
        assert!(is_within(dir.path(), &inside));
        assert!(!is_within(&dir.path().join("sub"), &canonical(dir.path())));
    }

    #[test]
    fn denied_globs_match_whole_paths_without_regard_to_case() {
        let workspace = Workspace {
            denied: deny_globs(&["**/*.kdbx".to_owned(), "**/secrets/**".to_owned()])
                .expect("compiles"),
            ..Workspace::default()
        };
        assert!(workspace.refuses(Path::new("/work/repo/Vault.KDBX")));
        assert!(workspace.refuses(Path::new("/work/repo/secrets/a.txt")));
        assert!(!workspace.refuses(Path::new("/work/repo/src/main.rs")));
        assert!(
            Workspace::default().refuses(Path::new("/work/.env")),
            "the built-in list"
        );
        assert!(deny_globs(&["a[".to_owned()]).is_err());
        assert!(deny_globs(&[]).expect("empty").is_none());
    }
}
