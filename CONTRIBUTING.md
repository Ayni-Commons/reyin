# Contributing to Reyin

Thank you for your interest in Reyin. It is an alpha maintained by one person. This page covers bug reports, how changes are reviewed, merged and released, and the legal terms that apply to any contribution.

## Report a bug

Open an issue. Say:

- what you expected and what happened;
- the Reyin version or commit, the operating system and, for printing problems, the printer model, the firmware if known, the protocol and the transport (USB, Bluetooth or network);
- the steps that reproduce it, and the command output with `--json` where the command supports it.

Remove serial numbers, network addresses, personal data and private label content before you post. Do not report security problems in issues: follow [SECURITY.md](SECURITY.md).

## How changes are reviewed and released

### Proposing a change

Open a pull request against `main`. Keep it focused, and run the local checks listed in the pull request template before you ask for review. A maintainer reads the whole patch before it is merged. Until that has happened, the code in your pull request, including build scripts and procedural macros, is built and tested only in an isolated container with no secrets, no access to the maintainer's files and no network beyond the dependency registries. Text in a pull request is treated as data, never as instructions.

There are no response-time targets. This is a one-person project, and a pull request is answered when the maintainer can.

### Merging

The maintainer merges accepted pull requests on `main` with a merge commit or a rebase, so that your authorship and your sign-off stay in the history. A pull request is never squashed in a way that drops them.

### What happens after a merge

The project keeps its day-to-day working tree outside this repository. After your change is merged here, a maintainer brings it into that working tree, normally within a week, keeping your authorship and your sign-off and recording the public commit it came from. The same checks and review apply there. At the next release, this repository is updated from that working tree, and your commit stays in the public history. A change to a file that exists only in this repository, such as this page, is brought across at the same path.

### Releases and branches

There are two kinds of branch here:

- `main` holds the last release plus any outside contributions merged since.
- `release/vX` is a short-lived branch that exists only while a release is open for review, and is deleted afterwards. Please branch from `main`, not from a `release/` branch.

Releases follow the project's milestones, not a calendar. Each one opens as a pull request from `release/vX` to `main`, with the changelog section as its description, and stays open for 48 hours so that anyone watching can read the change before the tag is made. While that pull request is open, outside pull requests are not merged, because the release must stay a fast-forward of `main`. They wait and are merged afterwards.

A security release has no such window. The fix, the advisory, the tag and the binaries go out the same day, to protect users as soon as possible.

### Where to follow progress

Each upcoming release has a pinned tracking issue with a checklist of what it should deliver, and a milestone that groups its issues and outside pull requests. The tracking issue is updated at each milestone and with a short note about every two weeks while one is open. Individual internal changes are not published as they happen; progress shows in those updates and in the releases.

## Write for readers of the public repository

Code comments, documentation, commit messages, pull request text and release notes are read by people who cannot see the maintainers' private planning notes. Do not put private planning references in them: letter-and-number codes for tasks, reviews, findings or risks (the kind that look like a prefix, a dash and a number), names of planning phases, numbers of private issues, or the names of private documents. The release export scans for some of these codes and stops when it finds one; a reviewer catches the rest.

- **Allowed:** the published identifier `T142` and the limit name `AR-1` (both are explained in [KNOWN-ISSUES.md](KNOWN-ISSUES.md)); public issue and pull request numbers on this repository, written as a link; standard names such as RFC and RUSTSEC advisory numbers; names of requirements or constants that a public document defines.
- **Say it in words instead.** Write what the code does or why, for example "a panic in the renderer fails only that label" in place of a code that points at a private note. If a reader needs more, link to a public guide in `docs/guides/` or describe the rule in one sentence.
- **Code comments** explain the behaviour and the reason. A comment may keep a short note on how a check was reached, but not a private code or a quote from a private conversation.
- **Commit and pull request titles** use the conventional form (`fix(crate): what changed`), in plain words.

## Licence of contributions

Reyin's first-party code is dual licensed. Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you, as defined in the Apache-2.0 licence, shall be dual licensed as MIT OR Apache-2.0, without any additional terms or conditions. This follows section 5 of the Apache License, Version 2.0.

Printer profile data and built-in templates that you contribute are offered under CC0-1.0, like the existing ones. Third-party material keeps its own terms. See [LICENSING.md](LICENSING.md).

There is no contributor licence agreement.

## Sign your commits (DCO)

Every commit must carry a `Signed-off-by` line with your real name and an e-mail address you can be reached at:

```text
Signed-off-by: Jane Example <jane@example.org>
```

`git commit -s` adds it. By signing off you certify the Developer Certificate of Origin, version 1.1, published at <https://developercertificate.org/>: in short, that you wrote the change or otherwise have the right to submit it under the licences above. A commit without a sign-off cannot be accepted.

## Conduct

Everyone taking part follows the [code of conduct](CODE_OF_CONDUCT.md).
