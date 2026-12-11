# Changelog

Every atlas release and its changes, latest at the top. The README's "Releasing" section explains how a release is made.

## [0.1.0] - 2026-12-11

### Added
- The first version: atlas indexes the git history of your repos and release branches and shows, for every change (a work item, a pull request or a commit), which branches and environments have it - on the branch, copied there by cherry-pick or replay, partly, missing, or not expected there (variant-only changes on twin lines).
- Search by meaning, work item id or title, PR number or sha, over SQLite FTS5, with summaries and keywords written once at index time by Claude (`atlas enrich`).
- Compare two branches or environments: what one still lacks from the other, oldest first, with the `git cherry-pick` command for each commit, and a Port script per branch that lacks a change.
- Work item titles from a CSV export (`atlas import`) or the Azure DevOps API (`atlas titles`).
- A local web UI (`atlas serve`) and an MCP server (`atlas mcp`) for agents.
