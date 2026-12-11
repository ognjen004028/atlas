# Atlas

**Where does a feature live?** Atlas indexes the git history of your repos and release branches and answers four questions:

- **Has anyone built this already?** Search by meaning ("watermark on pdf", "default quorum mandatory", a work item id or title, a PR number, a sha).
- **Which branches and environments have it?** Every change shows its status on each tracked branch and environment: `✓` on the branch, `✓cp` copied there (cherry-pick or replay), `◐` partly, `✗` missing, `–` not expected there (a variant-only change, see [Twins](#twins-and-variant-only-changes)).
- **What does branch B still lack from branch A?** A first-parent gap list, oldest first, with the `git cherry-pick` command for each commit (`-m 1` for merges).
- **How do I bring this change over?** A *Port →* script per branch that lacks it: a new local branch and the cherry-picks, oldest first. Atlas never runs or pushes anything.

It runs as a small local web UI and as an MCP server, so agents can ask the same questions before they implement or port something.

One ~4 MB binary, ~15 MB of RAM, no runtime, no background service. Search takes milliseconds because it is plain SQLite FTS5. The "meaning" is written once at index time: Claude describes each change in a sentence and adds keywords in English and Serbian.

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

An environment is a name and the ref deployed there: a branch, a tag or a sha. It is indexed like a branch, so it gets a chip on every change, a column in the matrix, and can be either side of Compare ("what is on the release branch that PROD does not have yet").

## Work item titles

Titles show under each change and are searched like everything else. Two ways in:

- `atlas import query.csv`: a CSV export of a work item query (needs `ID` and `Title`, reads `Work Item Type` and `State`, and takes the deepest `Title n` of a tree query). Works where the tracker's API is out of reach, and from the web UI (*Import titles*).
- `atlas titles`: the Azure DevOps REST API, with `work_item_api` set and a token in `ATLAS_ADO_TOKEN` (or the variable `work_item_token_env` names). The token goes to `curl` on stdin, never on a command line. *Fetch & index* in the web UI does this too.

Titles are also given to Claude by `enrich`, which makes the summaries better.

## Install

In PowerShell:

```powershell
powershell -ExecutionPolicy Bypass -c "irm https://github.com/ognjen004028/atlas/releases/latest/download/atlas-installer.ps1 | iex"
```

It puts `atlas.exe` in `%USERPROFILE%\.local\bin` and adds that to your PATH. Every release also has the zip and its
`.sha256` on the [releases page](https://github.com/ognjen004028/atlas/releases). On Linux or macOS, or from the
latest source (with [Rust](https://rustup.rs)):

```powershell
cargo install --locked --git https://github.com/ognjen004028/atlas
```

or build it yourself with `cargo build --release`. The binary is `target/release/atlas.exe`. `atlas version` shows
which one you have.

## Use

```powershell
copy atlas.example.toml atlas.toml     # then edit: repos, tracked branches, twins
atlas index --fetch                     # git fetch --all, then index what moved
atlas serve --open                      # http://127.0.0.1:4377
atlas enrich --limit 200                # optional: Claude describes changes for search
atlas search pdf watermark
atlas where 123456
atlas port 123456 origin/release/release-5   # cherry-pick script, printed, not run
atlas import query.csv                        # work item titles from a CSV export
atlas titles                                  # work item titles from Azure DevOps
```

Indexing is incremental: only branches whose tip moved are re-read, and only commits that are new get their metadata and patch-id. `serve` and `mcp` catch up on start, without fetching.

`enrich` runs `claude -p` with no tools and no session saved, 20 changes per call. Results are cached per change key, so they survive re-indexing. It needs a signed-in Claude CLI: run `claude auth login` once, or `claude setup-token` and set `CLAUDE_CODE_OAUTH_TOKEN`.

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

The tests build a throwaway git repo with a clean cherry-pick, a conflicting replay, a missing change, a release-only fix, a variant-only change and an environment pinned to a tag, then check every status, the compare lists, port plans, incremental indexing, search, CSV import and the Azure DevOps title fetch (against a local stand-in server).

## Development

```powershell
cargo run -- serve --open          # the web UI on this folder's atlas.toml
cargo test                         # the tests below
cargo fmt --check                  # formatting (rustfmt.toml: 120 columns)
cargo clippy --all-targets -- -D warnings
cargo deny check                   # licenses, sources, advisories (deny.toml)
dist plan                          # what a release would build (cargo-dist)
```

CI (`.github/workflows/rust.yml`) runs `lint` (fmt and clippy) and `test` on Windows, and `deny` (licenses, bans and
sources) and `advisories` with cargo-deny, on every push to `main` and every pull request. Dependabot opens weekly
updates for the crates and the actions.

### Releasing

A release is a tag: pushing `v1.2.3` builds the Windows binary and publishes the GitHub release with it, its
`.sha256` and the PowerShell installer (`.github/workflows/release.yml`, made by cargo-dist from
`dist-workspace.toml`; after changing that file, `dist generate`).

1. Add a section on top of [CHANGELOG.md](CHANGELOG.md): `## [0.2.1] - 2026-11-02` and what changed, under
   `### Added` / `### Changed` / `### Fixed`. The release notes are taken from it.
2. Bump `version` in `Cargo.toml` (semantic versioning: a new feature 0.3.0, a fix 0.2.1).
3. Run the tests and `dist plan`, commit, then tag and push:

   ```powershell
   git tag v0.2.1
   git push origin main v0.2.1
   ```

The installer downloads the release without signing in, so it works only while the repo is public; from a private
repo, download the zip from the releases page while signed in, or use `cargo install`.

## Community

- **Bugs and ideas**: the [issue forms](https://github.com/ognjen004028/atlas/issues/new/choose).
- **Contributing**: [CONTRIBUTING.md](CONTRIBUTING.md); everyone follows the [code of conduct](CODE_OF_CONDUCT.md).
- **Security problems**: privately, as [SECURITY.md](SECURITY.md) says.
