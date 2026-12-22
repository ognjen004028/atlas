# Contributing to atlas

Improvements are welcome as pull requests. atlas is source-available, not open source: the [license](LICENSE) lets
you fork the repository only to work on pull requests, and every contribution comes in under the agreement below, so
that atlas stays in one place with one owner.

## Workflow

1. Bigger changes start with an issue. Describe what you want to change and wait for a go-ahead, so no work is wasted.
   Small fixes can go straight to a pull request.
2. Fork the repository and work on a branch in your fork (section B of the license covers what a fork may be used for).
3. Before you push, run `cargo fmt --check`, `cargo clippy --all-targets --features app -- -D warnings` and
   `cargo test` (README, "Development").
4. Open the pull request against `main`, complete the checklist and confirm the Contributor Agreement. CI has to
   pass (`lint`, `test`, `deny`) and every review thread has to be resolved before it is merged. Merged branches are
   deleted.
5. When you have no more pull requests in progress, delete your fork.

## Contributor Agreement

This agreement is between you and Ognjen Maričić (the "Author") and covers anything you submit to
https://github.com/ognjen004028/atlas: code, documentation, images or other material (your "Contribution").

- **Rights go to the Author.** You transfer to the Author all your rights in the Contribution, copyright included,
  everywhere in the world and for as long as those rights last.
- **Fallback licence.** If a transfer is not legally possible, you instead give the Author an exclusive, permanent,
  irrevocable, worldwide, free and transferable licence, which the Author may sublicense, to use, reproduce, modify,
  distribute and license the Contribution in any way, including commercially and under any other licence.
- **Moral rights.** To the extent the law allows, you give up your moral rights in the Contribution, or promise not
  to enforce them against the Author or the Author's licensees.
- **What you confirm.** The Contribution is your own work, or you are entitled to submit it on these terms. No one
  else, such as an employer or a client, holds rights in it that conflict with this agreement, or you have their
  written waiver. As far as you know it infringes no one's rights. Material written by someone else is pointed out
  in the pull request, together with its licence.
- **No commitments.** The Author may decline, change or remove the Contribution, and need not credit it.
- **Unpaid.** You receive no payment for the Contribution.

You accept this agreement by ticking its box in the pull request, or by submitting a Contribution in any other way.

## Company specifics stay out of git

atlas is used against private repositories. Organisation names, Azure DevOps URLs, remote names, real work item or
PR ids and local paths belong only in your git-ignored `atlas.toml`. Docs and tests use generic examples
(`origin/release/release-5`, work item 123456).

## Code style

Follow the style of the surrounding code (`rustfmt.toml`: 120 columns) and keep each pull request to a single change.
Commit messages are one line: `feat: …`, `fix: …` or `chore: …`.
