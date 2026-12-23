---
name: brook-flow
description: Coordinate parallel Brook changes across engine, desktop and release boundaries, then independently review the integrated patch. Use for multi-area work, risky persistence changes or an explicit workflow request.
---

# Brook development workflow

The primary thread coordinates. Read AGENTS.md and CONTRIBUTING.md, inspect the baseline and record existing user changes. Define acceptance tests, shared interfaces, file ownership and merge order before editing.

Delegate disjoint work in parallel to the applicable project roles brook_core, brook_desktop and brook_release. Give each task a specific result, paths, invariants and test commands. Keep shared manifest edits with one owner. Use at most three concurrent subagents. Workers must not recursively delegate, reset other changes, publish or commit. Respect planning and read-only requests throughout.

For a suspected defect, first reproduce it against the baseline. Record the evidence, regression case, fix and remaining uncertainty. Preserve partial progress and unknown files. Use local fixtures and isolated profiles.

Wait for all workers, reconcile the combined diff and run repository checks. Close finished workers before starting brook_reviewer with the original requirements, baseline, combined changes including new files, verification results and proposed PR text. Ask for findings ordered by severity with concrete locations. Resolve or explain each finding, repeat affected tests and request another review for changed behavior.

Report outcomes, skipped checks and remaining risks. Before any authorized PR submission, both coordinator and reviewer check the four sections against CONTRIBUTING.md, actual tests and release notes. Do not infer publication or merge authority from this workflow.
