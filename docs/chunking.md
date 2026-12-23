# Parallel transfers

## Partitioning

The [probe](../src/http.rs) requests byte zero. A valid 206 response with a known total, a strong ETag and multiple parts enables parallel downloads. A full 200 response supplies the file directly.

The default [plan](../src/chunks.rs) rounds the target chunk length up to a power of two and clamps it to 16–128 MiB.

```text
size  = clamp(next_power_of_two(ceil(total / 128)), 16 MiB, 128 MiB)
count = ceil(total / size)
start = i × size
end   = min(start + size, total)
```

Local ranges exclude the end. HTTP specifies the inclusive end minus one. A 100 MiB file has six 16 MiB chunks and one 4 MiB tail. Resuming retains the saved plan.

## Scheduling

The worker count is the ceiling of log2 of the size in 10 MiB units rounded up, clamped to 1–12 and limited by remaining chunks. A 1 GiB file has 64 parts and up to seven concurrent requests. Each failed range starts over at its original offset, for at most ten attempts. The progress counter removes the unconfirmed bytes.

The [queue](../src/manager/requests.rs) grants at most twelve live requests across probes, redirects and transfers. A single file may hold eleven, leaving room for another file. Eligible requests with fewer held permits go first, with FIFO tie breaking. Blocked origins and retry delays consume no permits.

## Rate limits

On HTTP 429 the manager blocks new requests sharing the same scheme, host and port. Active requests can finish. Concurrent refusals in one wave count once per affected file. Brook keeps the latest deadline. Retry-After accepts seconds or an HTTP date. Without a usable value, waits increase from 30 through 60, 120 and 240 to 300 seconds.

One request is allowed after the deadline. Each confirmed range increases concurrency toward the normal limit and clears that file's refusal counter. After ten consecutive refusals without progress the affected file becomes Interrupted. Resuming clears its counter and honors any remaining origin cooldown.

## Verification

Run the byte-for-byte recovery test with a disposable 1 GiB file.

```sh
cargo test --locked --no-default-features --test profile resume_sparse_gib -- --ignored
```

The exact_partition test checks boundaries. [Engine tests](../tests/engine.rs) cover pausing, a short final chunk, retry accounting and rate limiting. See the [audit](audit.md) for measurements.
