//! The workspace jail: which paths anvil's own file tools may open.
//!
//! Every file tool (`read_file`, `write_file`, `replace_lines`, `glob`, `grep`,
//! `list_dir`, `outline`) resolves its path, symlinks and `..` included,
//! before it opens anything. The resolved path must lie inside the project
//! root; nothing widens that. On top of that, files that hold secrets or
//! credentials are refused wherever they are, and the policy file and the
//! log folder are never written.
//!
//! This confines anvil's file tools only. A `shell` command the policy
//! allows and the user approves runs with the user's own rights and is not
//! confined here.

use std::path::{Component, Path, PathBuf, Prefix};

use anvil_types::deny::DenyList;

/// Compiled patterns the file tools refuse; see [`deny_globs`].
pub type DeniedPaths = DenyList;

/// Paths the file tools refuse on top of the built-in secret list, and
/// paths they never write.
#[derive(Debug, Clone, Default)]
pub struct Workspace {
    /// Patterns the tools refuse and searches skip, from the policy's
    /// `[files] deny`; see [`deny_globs`].
    pub denied: Option<DeniedPaths>,
    /// Paths the tools never write, wherever they lie, in any letter case
    /// and whether or not they exist yet: the policy file and the log
    /// folder with everything under it.
    pub protected: Vec<PathBuf>,
    /// The log file this session writes. The check after a command leaves
    /// it out, because anvil itself appends to it while a command runs.
    pub session_log: Option<PathBuf>,
}

impl Workspace {
    /// Whether the file tools must not open `path`: it holds secrets
    /// ([`holds_secrets`]) or matches the policy's `[files] deny`.
    ///
    /// # Arguments
    ///
    /// * `root` - The project root, which deny patterns are relative to.
    /// * `path` - The path, ideally already resolved.
    ///
    /// # Returns
    ///
    /// `true` when the tools refuse it and searches skip it.
    pub fn refuses(&self, root: &Path, path: &Path) -> bool {
        holds_secrets(path) || self.denies(root, path)
    }

    /// Whether a listing or a search may name `path`. The path is judged
    /// as it is written and as it resolves, so a denied file is not named
    /// through a link or a junction that leads to it under another name.
    ///
    /// # Arguments
    ///
    /// * `root` - The project root, which deny patterns are relative to.
    /// * `path` - An entry found while listing or walking.
    ///
    /// # Returns
    ///
    /// `false` for an entry that is refused under either name.
    pub fn may_name(&self, root: &Path, path: &Path) -> bool {
        if self.refuses(root, path) {
            return false;
        }
        // An entry that cannot be resolved cannot be opened either, so
        // its name alone tells nothing about a denied file.
        std::fs::canonicalize(path).map_or(true, |resolved| !self.refuses(root, &resolved))
    }

    /// Every path the file tools refuse to open, as globs from the
    /// project root: the built-in secret list ([`secret_globs`]) and the
    /// policy's `[files] deny`. An allowlisted git command excludes these
    /// from what it prints.
    ///
    /// # Returns
    ///
    /// The globs; a file below a folder that one matches is refused too.
    pub fn refused_globs(&self) -> Vec<String> {
        let mut globs = secret_globs();
        if let Some(denied) = &self.denied {
            globs.extend(denied.globs());
        }
        globs
    }

    /// Whether `path` matches the policy's `[files] deny`.
    ///
    /// # Arguments
    ///
    /// * `root` - The project root, which the patterns are relative to.
    /// * `path` - An absolute path below the root, or a relative one.
    ///
    /// # Returns
    ///
    /// `true` when a pattern matches the path from the root down.
    pub fn denies(&self, root: &Path, path: &Path) -> bool {
        self.denied
            .as_ref()
            .is_some_and(|denied| denied.matches(&parts_below(root, path)))
    }
}

/// The names of `path` from `root` down, in lower case. The root is tried
/// as written and in canonical form, because a resolved path is canonical
/// and a walked one is not. A path that is not below the root keeps all
/// its names.
fn parts_below(root: &Path, path: &Path) -> Vec<String> {
    let names = |path: &Path| -> Vec<String> {
        path.components()
            .filter_map(|component| match component {
                Component::Normal(part) => Some(part.to_string_lossy().to_lowercase()),
                _ => None,
            })
            .collect()
    };
    let parts = names(path);
    if path.is_relative() {
        return parts;
    }
    for root in [names(root), names(&canonical(root))] {
        if parts.len() >= root.len() && parts[..root.len()] == root[..] {
            return parts[root.len()..].to_vec();
        }
    }
    parts
}

/// Compiles the policy's `[files] deny` for [`Workspace::denied`].
///
/// # Arguments
///
/// * `patterns` - Patterns relative to the project root, matched the way
///   [`anvil_types::deny`] describes: `*.kdbx` at any depth, `private/**`
///   below the root, without regard to case.
///
/// # Returns
///
/// The list, or `None` when there are no patterns.
///
/// # Errors
///
/// A message naming the first pattern that does not compile.
pub fn deny_globs(patterns: &[String]) -> Result<Option<DeniedPaths>, String> {
    if patterns.is_empty() {
        return Ok(None);
    }
    DenyList::parse(patterns).map(Some)
}

/// Why the text of a path is refused before the file system is asked
/// anything about it.
///
/// Opening, resolving or even asking for the attributes of a network path
/// makes Windows contact the server it names, with the user's
/// credentials. So these are refused by their spelling alone:
///
/// - a path that starts with two separators, in any mix of `\` and `/`:
///   UNC (`\\server\share`, `//server/share`, `\\host@port\DavWWWRoot`),
///   device and verbatim paths (`\\.\`, `\\?\`, `\\?\UNC\`,
///   `\\?\Volume{...}`), and the NT form `\??\`;
/// - a drive letter other than the project root's own, which may be a
///   mapped network drive;
/// - a drive letter without a separator after it (`C:x`), which is
///   relative to that drive's own current folder.
///
/// Every path a model supplies passes through here first: the file tools
/// and the plan's files ([`super::ToolContext::path_refusal`]), command
/// arguments, undo, the snapshot's roots and the guidance file all
/// resolve through [`super::permissions::resolve_path`], which calls this
/// before anything else and again for the target of every link.
///
/// # Arguments
///
/// * `root` - The project root.
/// * `path` - The path as written.
///
/// # Returns
///
/// The reason, or `None` when the spelling may be resolved.
pub fn shape_refusal(root: &Path, path: &str) -> Option<String> {
    let text = path.replace('/', "\\");
    if text.starts_with("\\\\") || text.starts_with("\\??\\") {
        return Some(format!(
            "`{path}` is a network or device path; only paths inside the project are opened"
        ));
    }
    let bytes = text.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        if bytes.get(2) != Some(&b'\\') {
            return Some(format!(
                "`{path}` is relative to a drive's own current folder; write the path from the project root"
            ));
        }
        if drive_letter(root) != Some(bytes[0].to_ascii_uppercase()) {
            return Some(format!(
                "`{path}` is on another drive than the project; only paths inside the project are opened"
            ));
        }
    }
    None
}

/// The drive letter of a path, in upper case, when it has one.
fn drive_letter(path: &Path) -> Option<u8> {
    match path.components().next()? {
        Component::Prefix(prefix) => match prefix.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                Some(letter.to_ascii_uppercase())
            }
            _ => None,
        },
        _ => None,
    }
}

/// The target of a link as a path that may be resolved, or `None` when it
/// leaves the project's drive: a link to a network share, a volume or
/// another drive is not followed, because following it would contact that
/// place.
///
/// # Arguments
///
/// * `root` - The project root.
/// * `target` - The link's target as the file system stores it.
///
/// # Returns
///
/// The target without a verbatim prefix; relative when the link is.
pub fn link_target(root: &Path, target: &Path) -> Option<PathBuf> {
    let text = target.to_string_lossy().replace('/', "\\");
    let plain = text
        .strip_prefix("\\\\?\\")
        .or_else(|| text.strip_prefix("\\??\\"))
        .unwrap_or(&text);
    let verbatim = plain.len() != text.len();
    let bytes = plain.as_bytes();
    let has_drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    if verbatim && !has_drive {
        return None;
    }
    shape_refusal(root, plain)
        .is_none()
        .then(|| PathBuf::from(plain))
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
/// file, a key or certificate store (`SECRET_EXTENSIONS`, and the SSH key
/// names of `SECRET_PREFIXES`), a credentials file (`credentials*` and
/// `SECRET_FILES`), a repository's `.git/config`, or one of the folders
/// of `SECRET_DIRS`: SSH, cloud, cluster, GPG and password-store
/// folders, browser profiles and keychains.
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

/// The names [`holds_secrets`] refuses, as globs from the project root:
/// `**/.env`, `**/*.pem`, `**/id_rsa*`, `**/.ssh` and the rest. Every
/// `.env.*` file is covered, the examples included, because a glob cannot
/// leave them out.
///
/// # Returns
///
/// One glob per entry of the secret lists.
pub fn secret_globs() -> Vec<String> {
    let mut globs = vec!["**/.env".to_owned(), "**/.env.*".to_owned()];
    globs.extend(SECRET_FILES.iter().map(|name| format!("**/{name}")));
    globs.extend(SECRET_PREFIXES.iter().map(|prefix| format!("**/{prefix}*")));
    globs.extend(SECRET_EXTENSIONS.iter().map(|end| format!("**/*{end}")));
    globs.extend(
        SECRET_DIRS
            .iter()
            .map(|dir| format!("**/{}", dir.join("/"))),
    );
    globs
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
pub(crate) fn is_git_directory(dir: &Path) -> bool {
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

/// Names Windows opens as devices, whatever folder they are written in.
const DEVICE_NAMES: &[&str] = &["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"];

/// Device names that take one digit: `COM1` to `COM9` and `LPT1` to `LPT9`,
/// also written with a superscript digit.
const NUMBERED_DEVICES: &[&str] = &["COM", "LPT"];

/// The Windows device a path names, if any of its components is one.
///
/// Windows opens `NUL`, `CON`, `PRN`, `AUX`, `COM1` to `COM9`, `LPT1` to
/// `LPT9`, `CONIN$` and `CONOUT$` as devices in any folder, in any letter
/// case, with any extension (`NUL.txt`) and with trailing dots or spaces.
///
/// # Arguments
///
/// * `path` - The path as the model wrote it.
///
/// # Returns
///
/// The device name in upper case, or `None` when no component is one.
pub fn reserved_device(path: &Path) -> Option<String> {
    path.components().find_map(|component| {
        let Component::Normal(name) = component else {
            return None;
        };
        let name = name.to_string_lossy();
        let stem = name
            .split('.')
            .next()
            .unwrap_or_default()
            .trim_end_matches(' ')
            .to_uppercase();
        let numbered = NUMBERED_DEVICES.iter().any(|device| {
            stem.strip_prefix(device).is_some_and(|digit| {
                matches!(digit, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9")
                    || matches!(digit, "\u{b9}" | "\u{b2}" | "\u{b3}")
            })
        });
        (numbered || DEVICE_NAMES.contains(&stem.as_str())).then_some(stem)
    })
}

/// Whether a file name has the shape of an 8.3 short name: a `~` followed
/// by a digit before the extension, as in `PROGRA~1` or `SECRET~1.PEM`.
///
/// # Arguments
///
/// * `name` - One path component.
///
/// # Returns
///
/// `true` for the shape, whether or not such a short name exists.
pub fn short_name_shape(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default();
    stem.as_bytes()
        .windows(2)
        .any(|pair| pair[0] == b'~' && pair[1].is_ascii_digit())
}

/// The first component of a resolved path that does not exist and has the
/// shape of a short name.
///
/// An existing short name was already replaced by the long name it stands
/// for when the path was resolved. One that does not exist cannot be
/// resolved: Windows may later hand that very short name to another file,
/// so what a write to it would reach cannot be known.
///
/// # Arguments
///
/// * `resolved` - A path from `resolve_path`.
///
/// # Returns
///
/// The component, or `None`.
pub fn unresolved_short_name(resolved: &Path) -> Option<String> {
    let missing: Vec<&Path> = resolved
        .ancestors()
        .take_while(|path| std::fs::symlink_metadata(path).is_err())
        .collect();
    missing.iter().rev().find_map(|path| {
        let name = path.file_name()?.to_string_lossy();
        short_name_shape(&name).then(|| name.into_owned())
    })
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
    fn the_secret_globs_cover_every_name_the_secret_list_refuses() {
        let globs = DenyList::parse(&secret_globs()).expect("the globs are patterns");
        let parts = |path: &str| -> Vec<String> { path.split('/').map(str::to_owned).collect() };
        for path in [
            ".env",
            "a/.env",
            "a/.ENV.Production",
            "server.pem",
            "certs/tls.KEY",
            "deploy/store.pfx",
            "x/client.p12",
            "x/key.ppk",
            "x/app.jks",
            "x/release.keystore",
            "x/vault.kdbx",
            "keys/id_rsa",
            "keys/id_ed25519.pub",
            "home/credentials.json",
            ".netrc",
            "x/_netrc",
            "x/.git-credentials",
            "x/.pgpass",
            ".npmrc",
            "x/.pypirc",
            ".ssh/known_hosts",
            "home/.aws/config",
            "home/.config/gcloud/a/b.json",
            "home/.docker/config.json",
            "x/.git/config",
            "u/AppData/Roaming/Mozilla/Firefox/profiles.ini",
        ] {
            assert!(holds_secrets(Path::new(path)), "{path} is on the list");
            assert!(globs.matches(&parts(path)), "no glob covers {path}");
        }
        for path in ["src/main.rs", "docs/ssh.md", "env.rs", "a/keys.txt"] {
            assert!(!globs.matches(&parts(path)), "{path}");
        }
        assert_eq!(
            secret_globs().len(),
            2 + SECRET_FILES.len()
                + SECRET_PREFIXES.len()
                + SECRET_EXTENSIONS.len()
                + SECRET_DIRS.len(),
            "one glob for each entry"
        );
    }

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
    fn reserved_device_names_are_found_in_any_case_extension_and_component() {
        for path in [
            "NUL",
            "nul",
            "Con",
            "PRN",
            "aux",
            "COM1",
            "com9",
            "LPT1",
            "lpt9",
            "COM\u{b9}",
            "CONIN$",
            "conout$",
            "NUL.txt",
            "nul.tar.gz",
            "con.rs",
            "AUX .txt",
            "src/NUL",
            "src\\aux.h",
            "nul/inner.txt",
            "a/b/Com3.log",
        ] {
            assert!(reserved_device(Path::new(path)).is_some(), "{path}");
        }
        assert_eq!(
            reserved_device(Path::new("src/nul.txt")).as_deref(),
            Some("NUL")
        );
        for path in [
            "null.txt",
            "console.rs",
            "com10.txt",
            "COM0",
            "com",
            "lpt",
            "auxiliary.rs",
            "src/printer.rs",
            "a.nul",
            "x/con_fig",
        ] {
            assert_eq!(reserved_device(Path::new(path)), None, "{path}");
        }
    }

    #[test]
    fn short_name_shape_is_a_tilde_and_a_digit_before_the_extension() {
        for name in ["PROGRA~1", "SECRET~1.PEM", "a~2.txt", "LONGDI~12", "x~9"] {
            assert!(short_name_shape(name), "{name}");
        }
        for name in ["notes.txt", "a~b.txt", "~", "file.~1", "backup~", "~tmp"] {
            assert!(!short_name_shape(name), "{name}");
        }
        let dir = tempfile::tempdir().expect("dir");
        let root = canonical(dir.path());
        std::fs::create_dir(root.join("real~1")).expect("mkdir");
        assert_eq!(
            unresolved_short_name(&root.join("real~1").join("new.txt")),
            None,
            "a folder that exists under that very name is what it says"
        );
        assert_eq!(
            unresolved_short_name(&root.join("NEWDIR~1").join("new.txt")).as_deref(),
            Some("NEWDIR~1")
        );
        assert_eq!(
            unresolved_short_name(&root.join("sub").join("SECRET~1.PEM")).as_deref(),
            Some("SECRET~1.PEM")
        );
        assert_eq!(unresolved_short_name(&root.join("plain.txt")), None);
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
    fn denied_patterns_are_relative_to_the_project_root_without_regard_to_case() {
        let root = Path::new(r"C:\work\repo");
        let workspace = Workspace {
            denied: deny_globs(&[
                "**/*.kdbx".to_owned(),
                "**/secrets/**".to_owned(),
                "*.secret".to_owned(),
                "private/**".to_owned(),
                "/top.txt".to_owned(),
            ])
            .expect("compiles"),
            ..Workspace::default()
        };
        for path in [
            r"C:\work\repo\Vault.KDBX",
            r"C:\work\repo\secrets\a.txt",
            r"C:\work\repo\a\b\db.secret",
            r"c:\WORK\Repo\Private\deep\x.txt",
            r"C:\work\repo\top.txt",
            r"\\?\C:\work\repo\private\x.txt",
            r"private\x.txt",
            "a/db.SECRET",
        ] {
            assert!(workspace.refuses(root, Path::new(path)), "{path}");
        }
        for path in [
            r"C:\work\repo\src\main.rs",
            r"C:\work\repo\src\private\x.txt",
            r"C:\work\repo\sub\top.txt",
            r"C:\work\repo\private",
        ] {
            assert!(!workspace.refuses(root, Path::new(path)), "{path}");
        }
        assert!(
            Workspace::default().refuses(root, Path::new(r"C:\work\.env")),
            "the built-in list"
        );
        assert!(deny_globs(&["a[".to_owned()]).is_err());
        assert!(deny_globs(&[]).expect("empty").is_none());
    }
}
