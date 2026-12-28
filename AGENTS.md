# Brook

Brook is a desktop download manager. Keep one Cargo package and one application process. Temporary child processes may inspect public media, transfer it and assemble the output. Stop them with their task. Keep ordinary file downloads independent of media tools.

## Working approach

- Read the affected code and check the working tree first. State assumptions that change behavior or risk. Resolve ambiguity from the project where possible and ask when the remaining choice matters.
- For nontrivial changes, define the observable result and how to verify it. Reproduce a bug before fixing it. For refactors, compare behavior before and after.
- When you find a bug in a third-party package or application, report it explicitly to the user in chat, even if a workaround lets you continue. Name the affected software, its version if known and the impact. Distinguish suspected causes from confirmed bugs.
- Use the simplest change that covers the agreed cases. Reuse existing patterns. Avoid speculative features, configuration and abstractions.
- Keep the diff focused. Preserve unrelated work and comments. Remove leftovers introduced by your own changes. Review the diff, run the relevant checks and fix failures. Report any unverified behavior.

## Code

- Keep GPUI and OS integration in `main.rs`, `ui.rs`, `ui/` and `desktop.rs`. The library builds without the `desktop` feature. Send commands to the manager and render its snapshots.
- Keep scheduling and state changes in the manager. Keep chunk arithmetic independent of I/O. Put HTTP response checks in `http.rs`, filesystem operations in `files.rs` and SQLite statements in `db.rs` or `db/`.
- Protect existing files and partial progress. Confirm a chunk only after a complete, validated response and a successful disk sync. Require explicit confirmation before discarding progress.
- Run media tools only from verified installations. Keep browser sessions and personal tool settings out of media requests. Never let a helper overwrite the only copy of a checkpoint or publish a file over an existing destination.
- English is the project language. Use English for the UI, errors, logs, documentation, comments, workflows, development instructions, commits and release notes. Preserve license text and multilingual test data. Keep examples and regression tests in sync with behavior.

## Coordination

For cross-subsystem changes and risky persistence work, use the repository skill [$brook-flow](.agents/skills/brook-flow/SKILL.md). The primary coordinator delegates independent areas to the relevant project subagents, integrates their work and requests a separate review of the complete patch. Only the coordinator delegates. Handle small isolated changes directly unless explicitly asked to use the workflow.

## Verification

- Use `just fmt` and run `just check` before committing. The latter runs nightly rustfmt, Clippy and tests with and without the desktop feature. Run targeted Cargo tests for cases outside the standard recipes.
- For changes to chunking or resume, also run the [1 GiB recovery test](docs/chunking.md) and compare the resulting bytes.
- Run manual checks with a temporary `BROOK_APP_DIR` and a separate download folder. Use local HTTP fixtures and disposable SQLite profiles. Keep personal data out of screenshots and test files.

## Git

- Write branch names, commits and pull requests in English. Use Conventional Commits for commit subjects and PR titles, with an imperative lowercase subject and no trailing period.
- Omit all references to generation tools, assistants, models and their providers from branch names, commits and pull or merge requests. This includes titles, descriptions, comments, signatures and co-author trailers.
- Follow [CONTRIBUTING.md](CONTRIBUTING.md). Every pull or merge request must use the level-two headings Summary, Review notes, Verification and Changelog in that order. Under each heading write one short paragraph in English. Use prose without lists or checkboxes.
- Use a topic branch and squash merges. Do not push directly to main or force-push shared branches.
