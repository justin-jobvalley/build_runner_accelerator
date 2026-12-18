# ADR 0077 — Scope resolver reuse to one declared edit

- Status: Experimental, disabled by default
- Date: 2026-12-18
- Related to [ADR 0056](0056-api-signature-early-cutoff.md) and [ADR 0076](0076-hermetic-ci-reuse.md)

## Context

An edit to a frequently imported library may invalidate many consumers.
Distributing those consumers across more processes repeats analyzer startup
and linking. Some builders inspect only their primary library for a particular
edit. The resolver entrypoint alone cannot establish this property. A builder
can follow a Dart element to another library without recording an asset read.

## Decision

Allow a disposable benchmark to supply a JSON object in
`BUILD_RUNNER_ACCELERATOR_LOCAL_EDIT`. For example:

```json
{
  "input": "lib/item.dart",
  "before": "required int id,",
  "after": "required int id,\n    int? count,",
  "builders": ["example:generate"]
}
```

The caller asserts that, for this replacement, the listed builders running
on other inputs cannot observe any change through implicit resolution of the
edited library or its generated part. This includes effects on other types
and their members. An incorrect assertion can produce stale outputs. Never
set this globally or use the resulting files for a release. Compare all
generated sources and intermediate parts against a separate clean build.

The normal unfiltered build must start from a compatible unfiltered graph.
Check mode, watch, modified-output retention, shared parts, cache conflicts
and API cutoff are excluded. Only one existing root Dart source under
`lib/` may change. The new text must occur once, and reversing the edit must
reproduce the old file digest. Require one matching non-optional producer
with a successful prior action and a single unchanged source output linked
by a part directive. Missing evidence falls back to normal invalidation.

Only successful allowlisted actions that resolved their own primary as their
sole entrypoint are eligible. Recorded reads of either file veto the waiver.
Primary inputs, direct reads, glob changes and other producer outputs still
invalidate consumers. Walk this part's ancestors separately so that an
unrelated output can still reach the same consumers. No generator identity
or application layout is built into this policy.

A successful experimental build records an incompatible configuration digest.
The next build must reconcile the full graph unless a verified checkpoint is
restored. Keep these runs out of checkpoint publication. The default dependency
policy and the API cutoff proof rules remain unchanged.

## Measurements

On an 18-core Mac with Flutter 3.50.3 and Dart 3.14.3, the same Rust frontend
(release, optimization level 1, LTO disabled) ran three paired samples per
model with one AOT worker and a restored graph. Background verification was
running. The original student app at 7a95725 required 116 actions for each
field addition. The experiment ran 14. Median elapsed times including graph
restore were 2036 vs 554 ms, 2023 vs 544 ms and 2060 vs 550 ms. All three
edits matched stock generation. These samples measure a single warm edit.
They exclude cold compilation and the eventual cost of reconciliation.
