# Security policy

Fixes go into the newest release only, so stay on the latest version.

## How to report

Use GitHub's private reporting:
[open a security advisory](https://github.com/ognjen004028/atlas/security/advisories/new). Public issues are the
wrong place for this. Include the steps to reproduce, what an attacker could do, and the output of `atlas version`.
You'll get an answer quickly, and you'll be credited in the advisory unless you ask not to be.

The areas I care about most:

- **The work item token** (`ATLAS_ADO_TOKEN`): any way it could end up in a log, on a command line or at a host other
  than the configured one.
- **Untrusted text**: commit messages, branch names, work item titles or config values that get atlas to run a program
  or git command it shouldn't. Port scripts are only printed, never run by atlas.
- **Updates**: atlas installs new releases by itself, so any way to make it fetch or run something other than its own
  release.
- **The local servers**: the web UI (`atlas serve`) or MCP server (`atlas mcp`) exposing or changing more than they
  should, or being reachable from other machines.
