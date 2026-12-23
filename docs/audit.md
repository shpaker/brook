# Brook reliability audit

Baseline: `9d57161` (0.2.0). Local validation used Apple silicon, disposable profiles and loopback HTTP. The results below distinguish observed failures, structural gaps and risks that could not be reproduced.

## Reliability and security

| Area | Finding and change | Evidence and remaining risk |
| --- | --- | --- |
| Publication | Confirmed. The old code required a hard link. Try no-replace rename, then exclusive creation and a synced, verified copy on unsupported volumes. | Disposable FAT32 and exFAT images on macOS exercised publication and collisions. exFAT rejected exclusive rename. Copying needs room for a second file and the destination can be visible until verification. The copy runs synchronously. An exit between exclusive creation and recording the destination identity may leave an empty or one-byte candidate. Recovery preserves unfamiliar files and retries with a free name. Network volumes remain untested. |
| Crash consistency | Confirmed gaps around creation, collision renaming, cancellation and cleanup. Profile v5 tracks reservations and cleanup alongside SQLite changes. | [Child-process tests](../src/db/crash.rs) exit before and after checkpoints, publication, cancellation and migration. A second open checks recovery. These simulate process loss, not sudden storage failure. Ambiguous identities never authorize deletion. |
| Integrity | The baseline already synchronized complete ranges before acknowledging them. No evidence that it counted partial chunks as saved. Single streams lacked a digest for publication recovery. | The engine now records a stream digest. Altered output, changed ETags, short responses, sparse maps and the 1 GiB recovery case are tested. Legacy data without an initial digest cannot establish historical integrity. |
| Ownership | Path checks and subsequent opens could refer to different files. Check the opened handle and refuse symlinks. | Tests cover substituted files and links. The final path-based link and unlink operations still assume a trusted destination directory. Concurrent mutation by another writer with directory permissions remains a risk. |
| Names and lengths | Existing name filtering and range arithmetic rejected traversal and many malformed values. Probe size validation was incomplete. | Tests cover nonportable names, invalid ranges, oversized totals, unexpected probe lengths and empty outputs. System capacity limits still apply. |
| Transport | Redirect parsing permitted HTTPS downgrade. Block it while retaining direct HTTP. No query-string leakage was reproduced on the tested request failures. | [HTTP tests](../src/http.rs) and [engine tests](../tests/engine.rs) check redirects and credential redaction. Profiles still contain original URLs. Protect the profile as private data. |
| Origin metadata | Missing in the baseline. Add best-effort macOS quarantine and Windows Zone.Identifier without URLs. | Unsupported filesystems can omit these attributes. Native shell enforcement is outside the engine. |
| Scheduling | Reproduced a blocked small request after twelve stalled permits in the baseline using late_small_download_can_start_while_ranges_are_stalled. Indefinite starvation with completing requests was not established. | The [queue](../src/manager/requests.rs) prefers fewer held permits, breaks ties in arrival order and reserves the final slot for a different file. Existing origin limits still apply. |
| Dependencies | RustSec initially reported vulnerabilities. Updated direct and transitive dependencies. Removed the unused protocol lint job. | cargo-audit 0.23.0 reported zero vulnerabilities and seven unmaintained packages including chrono, paste, ttf-parser, unsafe-libyaml, zbus_names, zvariant and zvariant_derive. No advisories were suppressed. |

## Pre-merge review

A rejected SQLite transaction after publication could force a restart even when the final file was intact. Retry now verifies that file offline and commits completion again. Regression tests inject SQLite failures after a move or copy and reopen the profile.

The macOS installer now refuses to replace bundles containing unexpected files. Windows backup cleanup requires the identities of both the previous and newly installed executable. Release retries compare the uploaded digests, including the signature, before accepting an existing release.

## Measurements

Run the optional benchmarks serially on a quiet machine.

```sh
cargo test --release --locked --no-default-features --lib measure_ -- --ignored --nocapture --test-threads=1
```

[Snapshot benchmark](../src/manager/views.rs), 201 samples per case. Times in microseconds compare cloning all rows with refreshing the active overlay. Full GPUI rendering, file status polling, watch delivery and structural changes are outside this microbenchmark.

| History | Active | Old p50 | Old p95 | New p50 | New p95 |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 100 | 1 | 6.791 | 8.125 | 0.125 | 0.167 |
| 100 | 12 | 7.584 | 7.750 | 1.166 | 1.416 |
| 1,000 | 1 | 68.916 | 77.375 | 0.125 | 0.167 |
| 1,000 | 12 | 71.500 | 77.208 | 1.125 | 1.209 |
| 10,000 | 1 | 695.625 | 737.000 | 0.125 | 0.167 |
| 10,000 | 12 | 697.250 | 731.250 | 1.167 | 3.708 |

In the last case each progress tick now clones 12 download records instead of 10,012. History search and periodic file availability checks still scale with history size. The public Downloads collection replaces the previous Arc slice.

[Disk benchmark](../src/manager/measure.rs), 256 MiB files on the local volume. Each chunk was written, hashed and synced. Full verification is the median of five warm reads. Half verification reads the saved 128 MiB. These are elapsed times, not physical device counters.

| Chunk MiB | Syncs | Write and sync ms | Full verification ms | Half verification ms |
| ---: | ---: | ---: | ---: | ---: |
| 128 | 2 | 613 | 131.5 | 66.0 |
| 64 | 4 | 778 | 131.7 | 65.6 |
| 32 | 8 | 959 | 131.2 | 65.3 |

A fresh segmented download reads back the full file once. Resume checks the saved portion before network access and rereads all parts before publication to detect edits during transfer. An already complete checkpoint skips the network and second transfer pass. The copy fallback requires another read of the source and verification of the destination. Removing any of these checks would miss changes.

The pause fixture sends three 1 MiB responses each one byte short. Zero ranges are confirmed, including after reopening. At the default 128 MiB maximum the in-flight upper bound falls from 1,536 MiB to 1,408 MiB for a single file with eleven permits. This is a bound, not a measured network loss. Halving the chunk size would halve that bound but double syncs and requests. The local measurements do not justify a universal size reduction. Existing plans retain their layout.

## Verification and release

Run `just check`, the [1 GiB test](chunking.md#verification), `cargo audit`, and `python3 -m unittest discover -s .github/scripts`. Use `cargo test --locked --bin brook install_packaged_release -- --ignored` only with the matching platform archive in dist. Local validation exercised the macOS package. Native Windows and Linux execution belongs to the CI matrix. Signed manifest tests use disposable keys. Live key use requires a release from main. Do not downgrade an upgraded profile to a v4-only build.
