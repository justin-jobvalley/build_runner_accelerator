# ADR 0084 — Share imported names during type resolution

- Status: Experimental, only in the worker reuse experiment
- Extends [ADR 0083](0083-worker-reuse.md)

## Context

A new model field can invalidate a large cycle of Dart libraries in two
different phases. Replaying a previous edit can hit both linked bundles
and hide this cost. Rebuilding every import scope eagerly also walks the
same exported names hundreds of times.

## Decision

In the private analyzer 14.7.0 copy, share a name index across scopes during
one synchronous type resolution pass for a cycle of at least 16 libraries.
Export tables are complete by this point and metadata resolution comes later.
Restore the previous index in a finally block. Use library identity within
one element factory. The link and automatic profiles restrict sharing during requirement recording to whole-library dependencies (ADR 0086).

Share only unfiltered imports with at least 32 exports in record-enabled
libraries. Earlier imports use the ordinary eager path. After the first
shared index, retain later imports in order, filtering each by its own
combinators and language features. Register extensions eagerly and combine
getters, setters, conflicts and deprecation flags through the original
merge logic on first name lookup, including checks for prefix shadowing.
An individual scope keeps its own lookup results for its normal lifetime.

This changes when conflicts are constructed. It relies on the analyzer's
internal ordering and on stable export entries during type resolution.
Keep it behind the existing worker reuse setting and exact source checks.
Do not skip actions, change phase visibility or share indexes across edits.

## Validation

Run the worker reuse probe from ADR 0083. For each cold watch measurement,
start with an empty accelerator cache, no local build state or SDK summary,
and measure from the first source write immediately after readiness. Rotate
which model changes first. Check changed and reverted source outputs and
cached parts against independent builds with the original dependencies.
Report startup separately and keep the warm replay as a separate sample.
