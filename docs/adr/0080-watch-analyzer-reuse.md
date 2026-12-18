# ADR 0080 — Retain the Analyzer across watch edits

- Status: Accepted in the performance fork
- Date: 2026-12-18
- Extends [ADR 0054](0054-frontend-asset-digests.md), [ADR 0059](0059-analyzer-driver-reuse-on-package-switch.md) and [ADR 0069](0069-analyzer-driver-change-filtering-and-batching.md)

## Context

A watch process can keep its PID while replacing the entire analysis driver
on every edit. A syntax probe immediately before a library lookup then
invalidates thousands of files that the dependency walk is about to reload.
The recorded application read about 73 MB from 6,050 sources per edit.

## Decision

A healthy worker handling a same-signature reset retains its driver. It still
disposes resources, clears step state, overlays, source visibility, learned
fingerprints and the cycle graph, and starts an empty filesystem. Recreate
the BuildResolver wrapper so cached SDK elements do not cross this boundary.
Poisoned workers and reinitialization still take the full replacement path.

The empty filesystem records temporary removals. During syntax-only probes
apply current file updates normally. Merge the removals with the first
transitive walk before exposing elements. Flush them first for SDK enumeration,
library lookup by name and fragment queries that can bypass the walk. The
existing driver comparison checks existence and content hashes, including
files that stay missing. A failed refresh poisons the driver.

The old read cache can supply at most one generation of candidates (8,192
entries and 80 MiB of raw bytes per worker, plus decoded strings and metadata).
The new build starts with no readable entries. Require an explicit digest
delta, a positive current path from the frontend and a worker-computed BLAKE3
match against the new snapshot. Apply normal visibility, primary-input and
read-tracking checks first. Batch path requests for prior sources in groups
of 512. Missing evidence falls back to ordinary reads. The first verification
can cost more than subsequent edits. Snapshot stability and queued edits
follow ADR 0054. A matching content key never waives a builder action.

A resident watch pool can consume the preflight snapshot directly because
the subscription already covers that scan. Rescan after initial subscription
or pool replacement. Use a 15 ms quiet window for a single Dart path and
200 ms for other changes, including bursts spanning multiple paths.
An explicit --interval-ms overrides both.

## Validation

Compare complete edits and reversals against independently generated parts.
Measure from the file write to build completion, reporting the initial pair
separately. Exercise missing and recreated parts, imports, SDK enumeration,
poison recovery, cache invalidation, blocked reads and generated-output
deletion. One-shot builds have no preceding live worker to reuse.
