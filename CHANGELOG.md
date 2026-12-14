# Changelog

Every atlas release and its changes, latest at the top. The README's "Releasing" section explains how a release is made.

## [0.2.0] - 2026-12-14

### Added
- Linux (x86_64 and arm64) and macOS (Apple silicon) builds on every release, with a shell installer:
  `curl --proto '=https' --tlsv1.2 -LsSf https://github.com/ognjen004028/atlas/releases/latest/download/atlas-installer.sh | sh`.
- Tests for the MCP server (every method and tool), the web UI's routes, and `enrich` (batching, retrying in halves,
  the description cache), now run on Windows, Linux and macOS.

### Fixed
- `atlas serve --open` opens the browser on macOS.

## [0.1.1] - 2026-12-14

### Added
- The LICENSE file (the atlas Source-Available License), also packed into the release zip.

### Changed
- The help text and the MCP tool descriptions talk about your repos rather than a company's.
- The README's install and release steps describe a public repository, with releases merged through pull requests.

### Fixed
- The tests no longer fail now and then when a cherry-pick lands in the same second as its original commit.

## [0.1.0] - 2026-12-11

### Added
- The first version: atlas indexes the git history of your repos and release branches and shows, for every change (a work item, a pull request or a commit), which branches and environments have it - on the branch, copied there by cherry-pick or replay, partly, missing, or not expected there (variant-only changes on twin lines).
- Search by meaning, work item id or title, PR number or sha, over SQLite FTS5, with summaries and keywords written once at index time by Claude (`atlas enrich`).
- Compare two branches or environments: what one still lacks from the other, oldest first, with the `git cherry-pick` command for each commit, and a Port script per branch that lacks a change.
- Work item titles from a CSV export (`atlas import`) or the Azure DevOps API (`atlas titles`).
- A local web UI (`atlas serve`) and an MCP server (`atlas mcp`) for agents.
