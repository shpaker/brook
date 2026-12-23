# Persistence and recovery

[SQLite](../src/db.rs) stores settings, download records and pending file operations. Brook takes an exclusive profile lock. It backs up supported v1 profiles as brook-v1-*.db.bak before [import](../src/db/legacy.rs). A transaction upgrades v4 to v5. Older builds cannot open a v5 profile. Unknown schemas are rejected. The [profile tests](../tests/profile.rs) exercise three historical layouts.

## Checkpoints

The manager reserves a random name in the destination directory and records the file identity. For parallel transfers Brook writes each range at its assigned offset, checks its length, synchronizes the data, then commits the chunk number and BLAKE3 digest. File length alone is never evidence of completion.

Live counters include in-flight bytes. Pausing keeps the sum of confirmed ranges. With 40 of 64 chunks saved at 16 MiB each, the checkpoint is 640 MiB. Resume needs a version probe and 24 missing requests. [Rate limits](chunking.md#rate-limits) persist even if the original download is canceled.

## Resuming

Brook validates ownership, size and chunk indices and checks saved hashes before resuming. Old profiles without digests acquire a baseline on first verification. Changes made before that baseline cannot be detected from those profiles.

Combining [HTTP ranges](https://www.rfc-editor.org/rfc/rfc9110.html#section-15.3.7.3) requires the same final URL, length and strong ETag. Each request uses If-Match. Brook requires a matching 206 response, validator, bounds and body length. On 412 it drains writers. If no chunks are confirmed it probes again and uses one stream, even if the validator changes. After confirmed progress, a changed source requires an explicit restart. Interrupted single streams with received data also need confirmation.

## Publication and cancellation

Brook rereads all completed ranges and compares digests before publication. It commits the candidate name, publishes without replacing existing files and records Completed with a pending cleanup entry. Where a hard link fails, supported platforms can rename exclusively. A collision selects a fresh name. If both are unsupported, Brook copies into a newly created destination and verifies it before completion. A failed publication retains the verified source for retry.

Startup reconciles pending publication and retries cleanup. Cancel, removal and restart commit their replacement state and cleanup obligation together. Unknown owners and ambiguous files are left untouched. If saving fails during shutdown, retry after restoring disk space or permissions. [Subprocess tests](../src/db/crash.rs) terminate at persistence boundaries without running normal shutdown.
