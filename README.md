# Atlas

**Where does a feature live?** Atlas indexes the git history of your repos and release branches and answers three questions:

- **Has anyone built this already?** Search by meaning ("watermark on pdf", "default quorum mandatory", a work item id, a PR number, a sha).
- **Which branches have it?** Every change shows its status on each tracked branch: `✓` on the branch, `✓cp` copied there (cherry-pick or replay), `◐` partly, `✗` missing.
- **What does branch B still lack from branch A?** A first-parent gap list, oldest first, with the `git cherry-pick` command for each commit (`-m 1` for merges).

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

## Install

```powershell
cargo install --git https://github.com/ognjen004028/atlas
```

or build it yourself with `cargo build --release`. The binary is `target/release/atlas.exe`.

## Use

```powershell
copy atlas.example.toml atlas.toml     # then edit: repos, tracked branches, twins
atlas index --fetch                     # git fetch --all, then index what moved
atlas serve --open                      # http://127.0.0.1:4377
atlas enrich --limit 200                # optional: Claude describes changes for search
atlas search pdf watermark
atlas where 123456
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
| `compare_branches(repo, source, destination)` | what source has and destination lacks, with cherry-pick commands |
| `list_repos()` | configured repos, tracked branches, index size |
| `reindex(fetch?)` | re-read branches that moved |

## Config

See [`atlas.example.toml`](atlas.example.toml). Keep `atlas.toml` out of git: it holds local paths, remote names and organisation URLs.

## Tests

```powershell
cargo test
```

The tests build a throwaway git repo with a clean cherry-pick, a conflicting replay, a missing change and a release-only fix, then check every status, the compare list, incremental indexing and search.
