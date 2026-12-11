# Security

## Supported versions

Only the latest release gets fixes.

## Reporting a vulnerability

Please don't open a public issue. Report it privately on GitHub:
[Security → Report a vulnerability](https://github.com/ognjen004028/atlas/security/advisories/new). Say what you
found, how to reproduce it and which version you ran (`atlas version`). You'll hear back as soon as possible, and the
fix and its advisory credit you unless you'd rather they didn't.

What matters most:

- **Tokens**: the work item token (`ATLAS_ADO_TOKEN`) and anything that could leak it to a log, a command line or
  another host.
- **Commands from outside**: a commit message, branch name, work item title or config value that makes atlas run a
  program or a git command it shouldn't. Atlas never runs or pushes the Port scripts it writes.
- **The local servers**: the web UI (`atlas serve`) and the MCP server (`atlas mcp`) reading or changing more than
  they should, or answering anything but this machine.
