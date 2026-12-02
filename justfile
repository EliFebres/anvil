set windows-shell := ["powershell.exe", "-NoLogo", "-Command"]

# Run every check that must pass before a commit.
default: check

# Format the whole workspace in place.
fmt:
    cargo fmt --all

# fmt (check only), clippy with warnings denied, all tests, no old name.
# The first clippy run has no test targets, so anvil-core's `test-support`
# feature is off and production code that used a test double does not compile.
check: no-old-name
    cargo fmt --all --check
    cargo clippy -- -D warnings
    cargo clippy --all-targets -- -D warnings
    cargo test --all

# Advisories, licenses, banned crates and sources (deny.toml). CI runs it on
# every pull request; locally it needs `cargo install cargo-deny --locked`.
deny:
    cargo deny --all-features --locked check

# The program used to have another name, which may not appear anywhere in the
# tree; `f[o]rge` keeps this recipe from matching itself.
# git grep ships with git, so no extra tool is needed on any machine or runner. It
# exits 1 when nothing matched, which is the only passing outcome; a match (0) and
# an error such as running outside a repository (anything else) both fail.
no-old-name:
    git grep -i -I -E --untracked 'f[o]rge' -- . ; if ($LASTEXITCODE -ne 1) { exit 1 }; exit 0
