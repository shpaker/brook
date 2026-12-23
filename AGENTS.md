# Brook

Brook is a desktop download manager. Keep one Cargo package and one local process.

## Code

- Keep GPUI and OS integration in `main.rs`, `ui.rs`, `ui/` and `desktop.rs`. The library builds without the `desktop` feature. Send commands to the manager and render its snapshots.
- Keep scheduling and state changes in the manager. Keep chunk arithmetic independent of I/O. Put HTTP response checks in `http.rs`, filesystem operations in `files.rs` and SQLite statements in `db.rs` or `db/`.
- Protect existing files and partial progress. Confirm a chunk only after a complete, validated response and a successful disk sync. Require explicit confirmation before discarding progress.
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
