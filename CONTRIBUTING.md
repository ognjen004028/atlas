# Contributing to atlas

Pull requests are welcome.

## How to contribute

1. For anything larger than a small fix, open an issue first, so we can agree on the change before you spend time
   on it.
2. Make your change on a branch.
3. Run the checks: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` (README,
   "Development").
4. Open a pull request to `main` and fill in its checklist. It can be merged once the `lint`, `test` and `deny`
   checks pass and review comments are resolved; its branch is deleted after the merge.

## Company specifics stay out of git

atlas is used against private repositories. Organisation names, Azure DevOps URLs, remote names, real work item or
PR ids and local paths belong only in your git-ignored `atlas.toml`. Docs and tests use generic examples
(`origin/release/release-5`, work item 123456).

## Code style

Match the code around your change (`rustfmt.toml`: 120 columns). Keep changes focused: one pull request, one change.
Commit messages are one line: `feat: …`, `fix: …` or `chore: …`.
