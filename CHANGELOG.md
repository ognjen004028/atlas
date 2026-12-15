# Changelog

Every atlas release and its changes, latest at the top. The README's "Releasing" section explains how a release is made.

## [0.3.1] - 2026-12-15

### Fixed
- A commit that reached a line through a sync pull request ("update release with the latest from main") now gets its
  own card and shows the line it reached. Sync and roll-up merges no longer link the work they carry, so they stop
  gluing unrelated changes into one oversized card that search could not find. A pull request merge no longer takes
  other pull requests along, and two commits with the same generic subject are linked only when they touch a file in
  common. Indexes regroup on the next `atlas index`; run `atlas enrich` afterwards to describe the regrouped cards.

## [0.3.0] - 2026-12-14

### Added
- `atlas update` installs the latest release in place of the running binary, after checking it against its
  `.sha256`. It works while `atlas serve` or `atlas mcp` are running; they keep the old version until they restart.
  `atlas version` says when a newer release is out. While `atlas serve` runs it looks once a day and offers the new
  release in a banner, with its notes and an *Update* button; `check_updates = false` in `atlas.toml` turns that off.
- Filters on *Search* and *Matrix*: status on any branch or environment (as many conditions as you like), last change
  between two days, author, variant-only changes shown, hidden or alone, and work item type and state. The matrix can
  hide columns. Search works with filters alone, and the tab, text and filters are kept in the URL, so a filtered view
  can be bookmarked.
- The job bar shows a spinner while a job runs, then done or failed with how long it took, and opens to a log of
  every step (fetching and indexing each repo, describing, importing titles, saving settings, updating).
- *Compare* has a button to swap the two sides, which reruns the comparison the other way.

### Changed
- Branches and environments show as separate groups on change cards and in the detail panel, and the matrix groups
  its environment columns under their own header.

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
