# Changelog

Every atlas release and its changes, latest at the top. The README's "Releasing" section explains how a release is made.

## [0.9.0] - 2026-12-24

### Added
- *Import from screenshot* in *Settings*, under Environments: paste a picture of a releases dashboard and Claude reads
  which release is on each stage, for when the tracker's API is out of reach. You check the list before anything
  changes, and name the stages whose label is cut off; Atlas remembers those names.
- Imported environments are pinned to the commit their release was made from, not to the branch, so work merged after a
  deployment does not show as live. `≈` marks a commit estimated from the release's time.
- Environments can have a `note` in `atlas.toml`, shown in *Settings* and *Compare* instead of the ref. Imports fill it
  with the branch, the release and the date.

### Changed
- *Import titles* is now called *Import titles from CSV*.

## [0.8.0] - 2026-12-22

### Added
- Atlas is an app on Windows: its own window, with icons in the Start menu and on the desktop, and no terminal or
  browser tab. The install line opens it. If you update from 0.7.0, run `atlas app` once: it adds the app and the icons.
- A tray icon opens Atlas, starts *Fetch and index* and quits. Closing the window keeps Atlas in the tray, or quits it if
  you choose that in *Settings* (`on_close` in `atlas.toml`).
- Atlas sets itself up. Without an `atlas.toml`, it finds the git repositories on your computer, suggests their main and
  release branches, and indexes them while you add links, environments and Claude Code. *Add repository* in *Settings*
  works the same way.
- *Track new release branches* follows releases that don't exist yet, so nobody has to add each one.
- Search starts with the latest changes instead of an empty page.

### Changed
- Updates install by themselves. The header says when one is ready, with *Restart now*, and the app moves to it on its own
  while its window is closed. `check_updates = false` turns this off.
- From this version on, an agent's `atlas mcp` moves to a new version within the same session. Sessions still open on
  0.7.0 keep working, and new ones start on the new version.
- Release notes in the page are formatted instead of raw markdown.
- `atlas serve` starts without a config, or with a broken one, and the page helps to fix it.

### Fixed
- A repository that fails to index no longer stops the ones after it.

## [0.7.0] - 2026-12-22

### Added
- A soft light follows the pointer over the search results: on the card under it, and on the edges of the cards around
  it. Touch screens and people who prefer reduced motion keep the plain hover.

## [0.6.0] - 2026-12-16

### Added
- Search and the matrix can be sorted: best match (Search's default), newest first (the matrix's default), oldest
  first, title A to Z, or most missing (most tracked branches lacking the change first). The order applies to every
  match before the result limit, so oldest first finds the oldest match, not the oldest of the first page. On Search,
  any order but best match lists the changes that have every word. The choice is kept in the URL with the filters,
  and the web API takes it as `sort`.

## [0.5.0] - 2026-12-16

### Added
- The header shows the running version, linked to its release notes. An available update shows next to it instead of
  in a banner, with the notes and the *Update* button.
- Search results list every tracked branch by name, grouped by remote and then environments: mint with a check where
  the change is, grey where it is not. An italic sentence sums it up ("On 2 of 9 branches, not in PROD").
- Words you search or filter for are marked on results and in the matrix: titles, summaries, ids, short shas and
  branch names.
- Keyboard shortcuts: `/` focuses the search, `↑` and `↓` move through results or matrix rows, `Enter` opens one and
  `Esc` closes.

### Changed
- A quieter, pastel look in warm greys, without outlined chips, uppercase labels or rules between sections.
- The matrix shows short branch names once in a sticky header, grouped by remote, with dots in the cells. Ids have
  their own column. About four times as many branch columns fit on screen.
- The job log is a console row under the header that is always there: the latest step with a spinner while a job
  runs, and the full log when opened.
- The detail drawer starts with where the change is, with a *Port to …* button on each branch that lacks it.
- Shorter help texts on Compare and in Settings.

### Fixed
- A search word's stem drops one common ending (`handled` finds `handle`, `notified` finds `notify`). Before, the
  last three letters were cut, so `legacy` also found `legal`.

## [0.4.0] - 2026-12-15

### Changed
- Search puts the changes that have every word of the query first, then those that have every word or its stem
  (`notified` finds `notify`), then those that have any of them. A commit searched by its own subject now finds its
  card in the top five far more often, most of all on large cards that hold many commits.
- `atlas enrich` describes several batches at once. The new `enrich_parallel` setting (default 4, 1 to 16) says how
  many; 80 changes took 27 s instead of 152 s.
- `atlas enrich` writes its keywords in English only. Changes described before keep their keywords until they are
  described again.

### Fixed
- A merge takes into its card only the commits git says it brought in. A pull request stacked on another one, or
  landing on a branch atlas does not track, no longer pulls in work an earlier pull request already brought, which
  had made oversized cards that showed as partly present on branches that had the work.
- A pull request that names several work items (six to fifteen), and does not read as a sync, is a card of its own
  that can be found by its number, its work items and its words. Its work items do not link it to other cards.
  Before, it was taken for a sync and could not be found at all.
- A pull request number quoted in a subject (a revert, a cherry-pick pull request, a pull request merged on from
  another line) links to that pull request instead of being read as a work item.

Indexes regroup on the next `atlas index`, which also reads what each merge brought in once. Run `atlas enrich`
afterwards to describe the regrouped cards.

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
