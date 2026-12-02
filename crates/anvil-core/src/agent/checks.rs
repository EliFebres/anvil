//! Names the command a project most likely runs its tests with.

use std::path::Path;

/// Names the project's likely test command from the files at its root.
///
/// Order: a `justfile` with a `check` recipe (`just check`), then
/// `Cargo.toml` (`cargo test`), `pyproject.toml` (`python -m pytest`),
/// `package.json` (`npm.cmd test`: npm is a batch file, which a policy names
/// with its suffix), then pytest's own evidence: `pytest.ini`,
/// `conftest.py`, or a `test_*.py` file at the root or under `tests/`.
/// Pytest is named as `python -m pytest`, which puts the project root on
/// `sys.path`; bare `pytest` does not when `tests/` has no `__init__.py`.
///
/// Nothing is run: this only reads file names and the justfile.
///
/// # Arguments
///
/// * `cwd` - The project root.
///
/// # Returns
///
/// The command line, or `None` when nothing is recognized.
pub fn likely_test_command(cwd: &Path) -> Option<String> {
    if justfile_has_check(cwd) {
        return Some("just check".to_owned());
    }
    let candidates = [
        ("Cargo.toml", "cargo test"),
        ("pyproject.toml", PYTEST),
        ("package.json", "npm.cmd test"),
    ];
    candidates
        .into_iter()
        .find(|(file, _)| cwd.join(file).is_file())
        .map(|(_, command)| command.to_owned())
        .or_else(|| has_pytest_tests(cwd).then(|| PYTEST.to_owned()))
}

/// How pytest is run: through the interpreter, so the project root is importable.
const PYTEST: &str = "python -m pytest";

/// Whether the project carries pytest tests without a `pyproject.toml`.
fn has_pytest_tests(cwd: &Path) -> bool {
    if ["pytest.ini", "conftest.py"]
        .iter()
        .any(|name| cwd.join(name).is_file())
    {
        return true;
    }
    [cwd.to_path_buf(), cwd.join("tests")]
        .iter()
        .filter_map(|dir| std::fs::read_dir(dir).ok())
        .flatten()
        .filter_map(Result::ok)
        .any(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with("test_") && name.ends_with(".py") && entry.path().is_file()
        })
}

/// Whether a `justfile` or `Justfile` defines a `check` recipe.
fn justfile_has_check(cwd: &Path) -> bool {
    ["justfile", "Justfile"]
        .iter()
        .filter_map(|name| std::fs::read_to_string(cwd.join(name)).ok())
        .any(|text| {
            text.lines().any(|line| {
                let line = line.trim_end();
                line.starts_with("check:") || line.starts_with("check ")
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_the_command_in_documented_order() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(likely_test_command(dir.path()), None);
        std::fs::write(dir.path().join("package.json"), "{}").expect("write");
        assert_eq!(
            likely_test_command(dir.path()).as_deref(),
            Some("npm.cmd test")
        );
        std::fs::write(dir.path().join("pyproject.toml"), "").expect("write");
        assert_eq!(
            likely_test_command(dir.path()).as_deref(),
            Some("python -m pytest")
        );
        std::fs::write(dir.path().join("Cargo.toml"), "").expect("write");
        assert_eq!(
            likely_test_command(dir.path()).as_deref(),
            Some("cargo test")
        );
        std::fs::write(dir.path().join("justfile"), "fmt:\n    cargo fmt\n").expect("write");
        assert_eq!(
            likely_test_command(dir.path()).as_deref(),
            Some("cargo test"),
            "no check recipe"
        );
        std::fs::write(dir.path().join("justfile"), "check:\n    cargo test\n").expect("write");
        assert_eq!(
            likely_test_command(dir.path()).as_deref(),
            Some("just check")
        );
    }

    #[test]
    fn names_pytest_from_tests_without_pyproject() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(dir.path().join("tests")).expect("mkdir");
        std::fs::write(dir.path().join("tests/helpers.py"), "").expect("write");
        assert_eq!(likely_test_command(dir.path()), None, "no test module yet");
        std::fs::write(dir.path().join("tests/test_slugify.py"), "").expect("write");
        assert_eq!(likely_test_command(dir.path()).as_deref(), Some(PYTEST));
        std::fs::remove_file(dir.path().join("tests/test_slugify.py")).expect("remove");
        std::fs::write(dir.path().join("test_app.py"), "").expect("write");
        assert_eq!(
            likely_test_command(dir.path()).as_deref(),
            Some(PYTEST),
            "root module"
        );
        std::fs::remove_file(dir.path().join("test_app.py")).expect("remove");
        std::fs::write(dir.path().join("conftest.py"), "").expect("write");
        assert_eq!(
            likely_test_command(dir.path()).as_deref(),
            Some(PYTEST),
            "conftest"
        );
        std::fs::write(dir.path().join("package.json"), "{}").expect("write");
        assert_eq!(
            likely_test_command(dir.path()).as_deref(),
            Some("npm.cmd test"),
            "a manifest wins over test files"
        );
    }
}
