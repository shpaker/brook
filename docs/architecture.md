# Brook architecture

One Cargo package contains a [GPUI desktop application](../src/main.rs) and a [headless engine](../src/lib.rs). Both run locally in one application process. Only media operations can start temporary download helpers. Build with `--no-default-features` to test the engine without GPUI.

```text
GPUI  ── Command ──► DownloadManager ──► Transfer ──► HTTP and disk
  ▲                        │                 │
  └── Snapshot ────────────┤◄── Event ───────┘
                           └──► SQLite
```

The [manager](../src/manager.rs) serializes commands and events and owns the database connection. The watch channel publishes the newest snapshot. Its Downloads collection preserves indexing and ordered iteration, sharing an immutable base with an index and recent results across progress ticks. Active records overlay that base. Structural changes rebuild the index.

[Chunk arithmetic](../src/chunks.rs) is independent of I/O. [Transfers](../src/transfer.rs) request permits before each HTTP operation, including redirects. [Response validation](../src/http.rs) handles validators, ranges, redirects and Retry-After. The [scheduler](../src/manager/requests.rs) updates origin limits and persists [cooldowns](chunking.md#rate-limits). File ownership and publication belong to [files.rs](../src/files.rs).

## Public media

[Local classification](../src/media.rs) only suggests which controls to show. Analysis runs in the background using a verified [tool bundle](media-tools.md). The manager persists the selected track IDs, format properties, original link and catalog revision. Session cookies and resolved stream URLs are excluded. The next attempt resolves the original link again.

The [media transfer](../src/transfer/media.rs) takes a single shared permit. Direct tracks use the [media HTTP client](../src/http/media.rs). Fragmented tracks and tracks requiring temporary cookies issued to the anonymous extractor stream through yt-dlp using the same analysis. Brook never imports browser cookies. These requests are separate from the parallel file scheduler and its automatic rate limit retries. The [process wrapper](../src/media/process.rs) drains bounded output, ignores personal yt-dlp settings and stops the helper group on cancellation. Deno can run extractor scripts. FFmpeg receives a separate output handle reserved by the manager. Only Brook publishes the finished file.

## Desktop lifetime

The [frontend](frontend.md) uses one session for the tray, queue and history. The queue opens in a compact panel or a regular window when the tray is unavailable. These surfaces share a view, a snapshot subscription and one in-memory download draft. The session owns the manager and stays alive with all windows closed.

## Pausing

The view sends Pause with an ID. The manager signals cancellation, interrupts network waits and drains pending writes. It recomputes confirmed progress, persists Paused and publishes a snapshot. Quit waits for the manager to publish all previously queued commands before checking for active downloads. After a confirmed PauseAll, the session waits for a snapshot acknowledging the pause with no busy or unsaved records. See [recovery](resume.md) and [engine tests](../tests/engine.rs).

## Releases

The [version check](../.github/workflows/version.yml) compares the PR title and both Cargo versions against the base. After a failed version check on a repository branch, a workflow_run trigger revalidates the PR against the current base and head. The [update job](../.github/workflows/update-version.yml) uses code from main and reads the PR's Cargo files without checking out its sources. It verifies the two changed version lines and rechecks the title, branch and revisions before pushing. The brook-version environment restricts BROOK_VERSION_KEY to main. Rotate this deploy key separately from the release key.

[CI](../.github/workflows/ci.yml) tests the engine on three operating systems before merge and checks RustSec advisories weekly and on changes. Dependabot checks for Cargo and GitHub Actions version updates quarterly. After squash merge, release-plan finds the PR by commit and compares its version with the parent. Unchanged versions skip release builds except for BROOK_INITIAL_PR at 0.2.0.

Each platform packages and verifies its application, including an isolated installation test. The publisher signs the exact SHA256SUMS bytes with Ed25519 using OpenSSL 3. Only the signing step receives BROOK_UPDATE_KEY from the main-only brook-release environment. [Publication](../.github/scripts/publish.py) verifies the signature against the embedded public key, checks the tag and remote digests, then publishes the draft. Retry the same commit to finish an interrupted draft. Published files are never overwritten.

## Desktop updates

Release builds defer automatic checks while downloads are busy. The [updater](../src/ui/update.rs) queries stable releases over HTTPS independently of user history. It restricts redirects, checks the expected versioned archive name and verifies the signed digest before caching and again before installation. On failure it reports the type of error and offers a manual retry.

Only known payload paths are extracted into a fresh staging directory next to the installation. The session waits for PauseAll and saved progress before replacing the application. After successful installation, GPUI restarts Brook from the installation path once the previous process exits and releases the profile. The new process opens the queue.

For planned key rotation, distribute a transition build signed with the current key that trusts the successor before switching signing keys. Clients that miss the transition may require manual installation. A lost or compromised signing key requires a separately authenticated manual recovery release.
