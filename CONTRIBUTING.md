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

The coordinator and reviewer check the problem and result, review entry point and risk, test evidence and standalone release note. The release script groups all changes by type and links each PR. It uses the Changelog paragraph, falling back to the PR title or the commit subject if no PR is available.

## Versioning

Use English Conventional Commits with an imperative lowercase subject and no trailing period. Keep the PR title when squashing. Leave Brook's version unchanged in both Cargo.toml and Cargo.lock. The required version check validates the title and both files.

To publish, open **Actions → CI and release → Run workflow**, select `main` and choose a version bump. The default `auto` takes the largest change across all squash commits since the last published stable release and applies it once.

| Commit subject | Automatic bump | Result from 0.7.1 |
| --- | --- | --- |
| `fix(http): retry interrupted downloads`, `perf: reduce memory usage` | Patch | 0.7.2 |
| `feat: add download queue` | Minor | 0.8.0 |
| `refactor(db)!: remove legacy profiles` | Minor before 1.0, major thereafter | 0.8.0 |
| build, chore, ci, docs, refactor, revert, style or test without a breaking change | None | No release on their own |

Choose `patch`, `minor` or `major` to override the automatic calculation, including for maintenance releases. If a squash subject violates the title rules, `auto` stops. Review the changes and select an explicit bump to include that commit under Maintenance. With no new commits, every mode skips publication.

A successful run publishes a [signed release](docs/architecture.md#releases). Check out its tag to build that version locally. Builds from `main` report the version checked into the branch.
