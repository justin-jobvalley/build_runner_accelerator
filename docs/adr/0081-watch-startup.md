# ADR 0081 — Prepare the first watch rebuild

- Status: Accepted in the performance fork
- Date: 2026-12-18
- Extends [ADR 0080](0080-watch-analyzer-reuse.md)

## Context

Watch pins its worker for the session. A background AOT compile can compete
with the first build and leave every edit on a JIT worker. With a restored
graph, the first edit may be the first time any worker needs analysis.
A fresh build also discovers dependencies before frontend digests exist.

## Decision

On a cold, unfiltered watch with a large local import cluster and capacity
for parallel analysis, start the existing targeted linker and request an
early AOT worker. Require an absent graph, an enabled shared store, and the
existing cold-store checks. Select this policy only if the helper starts.
Keep explicit worker and compilation choices. Keep background compilation
as the default for other watches and leave one-shot scheduling unchanged.

After a successful startup with a large existing graph, a single generated
AOT worker may receive the optional one-way `warm_watch` message. Select
a recorded resolver entrypoint from a high-read action. Offer 2,048 to
8,192 known package sources up to 80 MiB, excluding recorded outputs.
Skip filtered and check-only sessions. Setting
`BUILD_RUNNER_ACCELERATOR_ANALYSIS_PREWARM=0` disables both preparations.

A worker without a driver can seed a temporary filesystem, prime existing
digest-keyed dependency records and request library elements. It resets
before processing the next message and replaces the resolver on failure.
Rust does not wait for linking. An immediate edit can queue behind it.
This spends idle CPU and memory even if the user never edits a source.

Keep a bounded generation of source candidates across healthy package
switches that do no analysis. Require the current visibility, path and
digest checks from ADR 0080 before reuse. A complete dependency read may
use the owned bytes' BLAKE3 key on first discovery if the very same text
was decoded losslessly. Keep the existing fallback for partial contents,
leading byte order marks and missing evidence. These optimizations supply
no graph evidence, waive no actions and never publish speculative output.

The worker can retain immutable parsed directives under the same exact
keys after successful storage or lookup. Limit the resident map to 8,192
entries and 65,536 dependency edges. Every hit still runs the phase read
to feed the current Analyzer. A disabled dependency cache retains nothing.

A generator may rewrite an unchanged source while a user edits a model.
For a burst of two to eight Dart paths, compare regular files up to 256 KiB
with their committed digests after a successful build. Use the existing
15 ms quiet window if exactly one path remains unmatched. Count missing
evidence as a possible change. Keep the 200 ms default for other bursts
and respect explicit intervals. Keep every path in the scan, including
the ones that matched. The comparison only selects a timer.

## Validation

Test source selection and limits, capability parsing, changed digests,
missing sources, package switches and poisoning. Measure launch to watch
readiness separately from write to rebuild completion. Compare the first
edit and reversal with clean generation, both when restoring a graph and
when the same worker performed full generation.
