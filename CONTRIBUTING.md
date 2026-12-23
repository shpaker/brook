# Contributing to Brook

English is the project language for code, comments, documentation, user-facing text, tests, issues, commits and reviews. Keep localized test data where it exercises Unicode handling. Preserve attribution and license text.

Create a topic branch from main. Keep changes focused and use squash merges. Follow [AGENTS.md](AGENTS.md) for architectural boundaries and verification. Run `just fmt` and `just check`. Install nightly rustfmt and the pinned Rust toolchain with Clippy. For changes to chunking or resume, run the [1 GiB recovery test](docs/chunking.md#verification). Run `cargo audit` and `python3 -m unittest discover -s .github/scripts` with Python 3.11+ and OpenSSL 3 for automation changes.

For coordinated development in a trusted Codex checkout, invoke `$brook-flow` or request a cross-subsystem change. The coordinator assigns disjoint work, integrates the patch and requests independent review. See the [workflow](.agents/skills/brook-flow/SKILL.md) and [roles](.codex/agents/).

## Pull requests

Use the [template](.github/pull_request_template.md) for every pull or merge request. Keep the four level-two headings in order. Write one short English paragraph under each, without lists or checkboxes. Remove instructions and mention only checks actually performed. Omit generation tools, providers and automated attribution from branch names, commits and pull requests.

Example for a retry change, assuming the stated checks passed:

```markdown
## Summary

Concurrent retries could overload a server. Brook now coordinates retries across downloads from the same origin.

## Review notes

Start with the request queue. Check that concurrent refusals count once and waiting requests release capacity.

## Verification

The engine tests passed on Linux. A local fixture confirmed that a second origin kept transferring during the wait. Windows and macOS remain untested.

## Changelog

Brook shows a countdown when a server limits downloads and resumes gradually when the wait ends.
```

The coordinator and reviewer check the problem and result, review entry point and risk, test evidence and standalone release note. The release script extracts Changelog and falls back to the title for missing or empty notes.

## Versioning

Use English Conventional Commits with an imperative lowercase subject and no trailing period. Keep the PR title when squashing. Only the title determines the version change.

| Title | Result from 0.2.0 |
| --- | --- |
| `fix(http): retry interrupted downloads`, `perf: reduce memory usage` | 0.2.1 |
| `feat: add download queue` | 0.3.0 |
| `refactor(db)!: remove legacy profiles` | 0.3.0 before 1.0, major increment thereafter |
| build, chore, ci, docs, refactor, revert, style or test without a breaking change | No release |

The version check compares Cargo.toml and Cargo.lock with the base commit and PR title. For same-repository branches the version workflow commits the calculated version. Fetch that commit before pushing again. Refresh the branch after other merges. Fork contributors can use cargo-edit's `cargo set-version` or edit the manifest and run `cargo check` to refresh the lockfile. Commit both files.

After checks on main pass, eligible squash commits produce a tag and [signed release](docs/architecture.md#releases).
