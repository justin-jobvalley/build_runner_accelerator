# ADR 0075: Dependency-aware scheduling experiments

- Status: Experimental, opt-in
- Date: 2026-12-18
- Extends [ADR 0066](0066-closure-aware-analysis-single-flight.md) and
  [ADR 0073](0073-process-pool-expansion.md)

## Context

A short queue can include both a small input and an input that pulls in most
of a Flutter application. Probing those requests serially delays the second
worker. Starting every worker immediately also has a cost on small builds.
The goal is to estimate shared work before the first resolver call.

## Decision

Use one lazy, read-only index per loaded workspace. Index simple relative and
same-package import and export lines in the first 32 KiB of each library,
with budgets of 32 MiB and 32,768 directory entries. Skip symlinks. Rank
local libraries by direct importer count with a stable path tie-break. Walk
the reverse edges in that order, assigning each input to its first reachable
hub. This bounds traversal even for cycles and avoids a transitive set per
input. The scan does not follow URIs into the filesystem.

The index may miss dynamic, conditional or multiline edges, include comments,
or become stale for a resident watch process. Dart alone resolves actual
dependencies. No hint enters graph validity, visibility, invalidation, or
publication decisions. The following environment settings are independent.
Use the prefix `BUILD_RUNNER_ACCELERATOR_` and the value `1`.

- `ANALYSIS_GRAPH` materializes the index at dispatch for measuring scan cost.
  The other settings request it on demand.
- `SMART_START` lets a second process initialize concurrently with the first
  lease on a homogeneous batch of 2–16 normal requests if the batch spans
  different groups and one has at least 32 members. This is a conservative
  heuristic. Existing process and resolver ceilings still apply.
- `WORKER_AFFINITY` prefers a stable slot for each group at a given pool
  width. Workers steal contiguous ranges when their lane is empty. The
  controller still adapts lease sizes and returns results in request order.
  These policies apply to ordinary single-package dispatch. Separate explicit
  workspace scheduling and recursive lazy demand are unchanged.
- `TARGETED_PREWARM` starts one analyzer helper for up to three hubs in
  a one-shot build with no local graph and no shared SDK fingerprint. It
  links library elements through the existing byte store and startup gate.
  The build owns and reaps it on every exit path. A stale fingerprint can
  suppress prewarming. A competing worker may wait for an unrelated library
  while the helper holds the gate. Keep it off by default.

All four honor a disabled shared analysis store. The prewarmer also honors
the analysis prewarm opt-out and skips verification-only builds.

## Consequences

The shared index trades bounded local I/O for scheduling information. Small
batches, high fan-in, and unrelated work within the same group can make its
predictions inaccurate. Measure wall time, process starts and output bytes
against both the default and the release before changing defaults.
