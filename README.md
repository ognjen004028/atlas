# Atlas

**Where does a feature live?** Atlas indexes the git history of your repos and release branches and answers four questions:

- **Has anyone built this already?** Search by meaning ("watermark on pdf", "default quorum mandatory", a work item id or title, a PR number, a sha).
- **Which branches and environments have it?** Every change shows its status on each tracked branch and environment: `✓` on the branch, `✓cp` copied there (cherry-pick or replay), `◐` partly, `✗` missing, `–` not expected there (a variant-only change, see [Twins](#twins-and-variant-only-changes)).
- **What does branch B still lack from branch A?** A first-parent gap list, oldest first, with the `git cherry-pick` command for each commit (`-m 1` for merges).
- **How do I bring this change over?** A *Port →* script per branch that lacks it: a new local branch and the cherry-picks, oldest first. Atlas never runs or pushes anything.

It runs as a small local web UI, in its own window on Windows and in your browser elsewhere, and as an MCP server, so agents can ask the same questions before they implement or port something.

A few MB to download, ~15 MB of RAM while its window is closed, no runtime and no system service. Search takes milliseconds because it is plain SQLite FTS5. The "meaning" is written once at index time: Claude describes each change in a sentence and adds English keywords.

## How changes are matched

A *change* is one piece of work: a work item, else a pull request, else a commit. Commits are grouped by:

1. a shared **work item id** (from subjects, branch names in merge messages, `Related work items: #…`)
2. a shared **PR number** (`Merged PR 1234: …`)
3. a shared **patch-id** (`git patch-id --stable`, lockfiles left out), which catches clean cherry-picks
4. a shared **normalised subject** (prefixes such as `Merged PR n:`, `fix(scope):` or a leading id are stripped), which catches replays onto a different line where SHA and patch-id both differ
5. a PR or feature merge, together with the short side branch it brought in (sync merges of whole lines are left out)

Within a change, copies of the same commit form one part. A change is `✓` on a branch when every part's original commit is there, and `✓cp` when every part is there but at least one as a copy.

## Twins and variant-only changes

Some lines are replayed into each other rather than merged, for example a release with a new auth stack and the same release without it. List them as `twins`, the variant line first. Commits that belong only to the variant (every file matches `variant_only_paths`, or the subject matches `variant_only_subjects`) are flagged. On the second line of a pair such a change shows `–` instead of `✗`, Compare lists it apart and leaves it out of the cherry-picks, and Port scripts comment it out.

## Environments

An environment is a name and the ref deployed there: a branch, a tag or a sha. It is indexed like a branch, so it gets a name on every search result, a column in the matrix, and can be either side of Compare ("what is on the release branch that PROD does not have yet").

Where the tracker's API is out of reach, *Settings* reads them from a screenshot: *Import from screenshot* under
Environments takes a picture of a pipeline's Releases list, and Claude reads which release is on each stage (it needs
the Claude CLI, like *Describe*; Atlas does not keep the picture). Each environment is pinned to the commit its release
was made from: the last one on the branch before the release was created, so an estimate, shown with `≈`, and read in this
computer's time zone. You check the list first, and name the stages whose label is cut off; Atlas remembers those names.
It is as current as the screenshot, and its `note` in `atlas.toml` says from when.

## Work item titles

Titles show under each change and are searched like everything else. Two ways in:

- `atlas import query.csv`: a CSV export of a work item query (needs `ID` and `Title`, reads `Work Item Type` and `State`, and takes the deepest `Title n` of a tree query). Works where the tracker's API is out of reach, and from the web UI (*Import titles from CSV*).
- `atlas titles`: the Azure DevOps REST API, with `work_item_api` set and a token in `ATLAS_ADO_TOKEN` (or the variable `work_item_token_env` names). The token goes to `curl` on stdin, never on a command line. *Fetch & index* in the web UI does this too.

Titles are also given to Claude by `enrich`, which makes the summaries better.

## Install

Windows, one line in PowerShell:

```powershell
powershell -ExecutionPolicy Bypass -c "irm https://github.com/ognjen004028/atlas/releases/latest/download/atlas-installer.ps1 | iex; & $HOME\.local\bin\atlas.exe app"
```

This installs Atlas and opens it. From then on it has an icon in the Start menu and on the desktop.

Linux (x86_64 or arm64) and macOS (Apple silicon), one line in a terminal:

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/ognjen004028/atlas/releases/latest/download/atlas-installer.sh | sh
```

Both scripts copy `atlas` to `~/.local/bin` (`%USERPROFILE%\.local\bin` on Windows) and put that folder on your PATH.
If you'd rather do it by hand, each [release](https://github.com/ognjen004028/atlas/releases) has a zip (Windows) or
`.tar.gz` (Linux, macOS) per platform with a `.sha256` next to it. Atlas needs `git` on the PATH, and `curl` for
`atlas titles`.

Any platform, built from the latest source (needs [Rust](https://rustup.rs)):

```powershell
cargo install --locked --git https://github.com/ognjen004028/atlas
```

or build it yourself with `cargo build --release` (add `--features app` for the Windows app). The binary is `target/release/atlas` (`atlas.exe` on Windows). Run `atlas version` to
see what you have installed and whether a newer release is out.

### Updating

```powershell
atlas update
```

downloads the latest release for your platform, checks it against its `.sha256`, checks that it runs, and puts it in
place of the binary you ran, wherever that is.

You rarely need to: while Atlas runs, it looks for a newer release once a day and installs it by itself. The header
then says the new version is ready, with its release notes and *Restart now*; otherwise it is used the next time Atlas
starts, which the Windows app does by itself while its window is closed. An agent's `atlas mcp` switches to the new version on its next request, in the same session. Builds in a
cargo `target` folder are never replaced on their own. `check_updates = false` in `atlas.toml` turns all of this off;
`atlas update` works either way.

## Use

### The Windows app

Atlas in its own window, opened from its icon. It needs no terminal and no browser tab. Closing the window keeps Atlas
in the tray, next to the clock, where it takes about as much memory as a small tool and opens at once; *Settings* has a
choice to quit instead. The icon's menu can also fetch and index, restart into an update and quit.

`atlas app` opens it from a terminal, and `atlas app --config <path>` makes it use, and remember, another `atlas.toml`.
It takes a free port when the configured one is in use, so it runs next to an `atlas serve`.

On Linux and macOS, `atlas serve --open` shows the same pages in your browser.

### The command line

```powershell
atlas app                               # the Windows app
atlas serve --open                      # http://127.0.0.1:4377, and the setup on the first start
atlas index --fetch                     # git fetch --all, then index what moved
atlas enrich --limit 200                # optional: Claude describes changes for search
atlas search pdf watermark
atlas where 123456
atlas port 123456 origin/release/release-5   # cherry-pick script, printed, not run
atlas import query.csv                        # work item titles from a CSV export
atlas titles                                  # work item titles from Azure DevOps
```

Indexing is incremental: only branches whose tip moved are re-read, and only commits that are new get their metadata and patch-id. `serve` and `mcp` catch up on start, without fetching.

`enrich` runs `claude -p` with no tools and no session saved, 20 changes per call and 4 calls at a time (`enrich_parallel` in `atlas.toml`, 1 to 16). Results are cached per change key, so they survive re-indexing. It needs a signed-in Claude CLI: run `claude auth login` once, or `claude setup-token` and set `CLAUDE_CODE_OAUTH_TOKEN`.

### First start

Without an `atlas.toml`, the page sets Atlas up in three steps:

1. **Repositories.** The git repositories on this computer, most recently used first. Pick some, or paste a folder path.
   Atlas looks through your home folder and fixed drives for them only while this screen is open, and nothing it finds
   leaves the computer.
2. **Branches.** The main branch and the newest releases are ticked. *Track new release branches* also takes in the ones
   made later (`release-7` and up, not `release-3`). How far back to read is 6, 12 or 24 months.
3. **First index.** Search opens as soon as the first repository is done. Links to commits, pull requests and work items
   are worked out from a GitHub or Azure DevOps remote. Optional from there: adding `atlas mcp` to Claude Code, having
   Claude describe changes, and naming environments.

The result is a plain `~/.atlas/atlas.toml`. Setup never replaces a file that is there. A file that does not load opens in
*Settings*, with what is wrong with it. To write the file by hand instead, start from
[atlas.example.toml](atlas.example.toml).

## Filters

*Search* and *Matrix* share a filter panel. Every condition must hold:

- **Status on a branch or environment**, as many as you like: *missing or partly on* `release-5`, *on* `PROD`,
  *copied to*, *not expected on* and so on.
- **Last change** between two days, **author** (part of a name), **variant-only** changes shown, hidden or alone, and
  **work item type and state** once titles are imported.
- **Columns** (Matrix): hide branches and environments you don't need to see.

With filters, Search works without any text too, listing what passes, newest first. The tab, its text and its filters
are kept in the URL, so a filtered view can be bookmarked or shared. *Clear filters* removes them all.

Next to the filters, a sort choice orders the results: *best match* (Search's default), *newest first* (the Matrix's
default), *oldest first*, *title A to Z* and *most missing* (most tracked branches lacking the change first). Any order
but best match applies to every match before the result limit (on Search, every change with all the words), so
*oldest first* finds the oldest match, not the oldest of the first page. It is kept in the URL too, and *Clear filters* leaves it alone.

## Settings

The web UI's *Settings* tab edits `atlas.toml` in two ways that stay in step:

- **Visually.** Every branch in git, newest first, with *Track* (adds a pattern for exactly that branch) or *Untrack*
  (removes a pattern that matches only it). Tracked patterns show what they match. Twin pairs and environments are
  added and removed from lists, and *Check* tells whether two lines fit a twin pair: a line that merges the other in
  needs none. These edits rewrite the draft without losing its comments or layout.
- **As TOML**, in a highlighted editor. Every change is checked as you type, as `atlas` would load it: a broken line is
  marked, and patterns that match nothing, twins that are not tracked and environments that do not resolve are
  flagged.

*Add repository* finds another repository on this computer and picks its branches, the way the first start does, and adds
it to the draft.

Nothing is written until *Save & reload* (Ctrl+S). It refuses a draft that would not load, or a file that changed on
disk meanwhile, and otherwise puts the new config in force at once: the server indexes the branches it now tracks
and, when the port changed, moves there and takes the page along. An `atlas mcp` server started before still has the
old config until it is restarted.

The web API answers only pages that Atlas served itself: requests must name this machine as Host, and anything that
changes something must carry an `X-Atlas` header, which a page from another site cannot add.

## MCP

```powershell
claude mcp add atlas --scope user -- C:\path\to\atlas.exe mcp --config C:\path\to\atlas.toml
```

Tools:

| tool | what it answers |
| --- | --- |
| `find_feature(query, repo?, limit?)` | changes that match, each with its status per branch |
| `where_is(query, repo?)` | a work item, PR, sha or text, and the branches that have it |
| `compare_branches(repo, source, destination)` | what source has and destination lacks, with cherry-pick commands; either side may be an environment |
| `port_change(query, branch, repo?)` | the commits and script that bring one change onto a branch |
| `list_repos()` | configured repos, tracked branches, environments, twins, index size |
| `reindex(fetch?)` | re-read branches that moved |

## Config

See [`atlas.example.toml`](atlas.example.toml). Keep `atlas.toml` out of git: it holds local paths, remote names and organisation URLs.

## Tests

```powershell
cargo test
```

The tests build a throwaway git repo with a clean cherry-pick, a conflicting replay, a missing change, a release-only fix, a variant-only change and an environment pinned to a tag, then check every status, the compare lists, port plans, incremental indexing, search, CSV import and the Azure DevOps title fetch (against a local stand-in server). On the same repo they drive the MCP server line by line (every method and tool, and its errors), call every web route in-process (the Settings routes and the local-only guard included), check the visual config edits against comments and layout and the twin check against merged, replayed and unrelated lines, and run `enrich` with a stand-in for Claude: batching, halving after unusable replies, the cache that survives a rebuild, and reading the CLI's reply.

## Development

```powershell
cargo run -- serve --open          # the web UI on this folder's atlas.toml
cargo run --bin atlas-app --features app   # the Windows app
cargo test                         # the tests below
cargo fmt --check                  # formatting (rustfmt.toml: 120 columns)
cargo clippy --all-targets --features app -- -D warnings
cargo deny check                   # licenses, sources, advisories (deny.toml)
dist plan                          # what a release would build (cargo-dist)
```

Every pull request and every push to `main` goes through `.github/workflows/rust.yml`: formatting and clippy (`lint`)
and the tests (`test`) on a Windows runner, the same tests on Linux and macOS (`test-unix`), then cargo-deny for licenses, duplicate crates and sources (`deny`) and for
security advisories (`advisories`). `lint`, `test` and `deny` must pass before a pull request can merge. Once a week
Dependabot proposes crate and action updates.

### Releasing

Releases are driven by tags. When a `v1.2.3` tag reaches GitHub, `.github/workflows/release.yml` builds an archive per
platform (Windows, Linux x86_64 and arm64, macOS on Apple silicon), their checksums and the PowerShell and shell
installers, and publishes them as a GitHub release. cargo-dist writes that
workflow from `dist-workspace.toml`; whenever the config changes, regenerate it with `dist generate`.

1. Describe the release at the top of [CHANGELOG.md](CHANGELOG.md) under a heading like `## [0.2.1] - 2026-11-02`,
   grouped into `### Added`, `### Changed` and `### Fixed`. That text becomes the release notes.
2. Set the new `version` in `Cargo.toml`, following semver: new features raise the minor number (0.3.0), fixes the
   patch number (0.2.1).
3. Check that `cargo test` and `dist plan` are happy, then merge it into `main` through a pull request.
4. Tag the merge commit on `main` and push the tag:

   ```powershell
   git switch main
   git pull
   git tag v0.2.1
   git push origin v0.2.1
   ```

## Community

- **Found a bug or have an idea?** Open an issue from the [templates](https://github.com/ognjen004028/atlas/issues/new/choose).
- **Want to help?** Start with [CONTRIBUTING.md](CONTRIBUTING.md). The [code of conduct](CODE_OF_CONDUCT.md) applies
  everywhere.
- **Security issue?** Report it privately as described in [SECURITY.md](SECURITY.md).

## License

atlas is source-available under the [atlas Source-Available License](LICENSE). You can install it and run it as a
tool for anything you like, at home or at work, for yourself or for your employer. You need written permission to go
further: redistributing or reselling it, hosting it for others, shipping changed versions or keeping a separate fork.
Ask in this repository.

Contributions are welcome. A fork may only be used to prepare pull requests, and every contribution is made under the
Contributor Agreement in [CONTRIBUTING.md](CONTRIBUTING.md).
