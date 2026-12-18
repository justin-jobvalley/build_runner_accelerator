# ADR 0083 — Experimental reuse inside a worker

- Status: Experimental, off by default
- Date: 2026-12-18
- Extends [ADR 0047](0047-experimental-compile-isolation.md)

## Measurement boundary

Set `BUILD_RUNNER_ACCELERATOR_EXPERIMENTAL_COMPILE_ISOLATION=reuse`
for analyzer 14.7.0 and dart_style 3.1.14. The existing isolation mode
`1` remains separate. Only private compiler copies are changed. Keep Pub's
original package configuration, asset roots and licenses. Include the
patched source identity in compiler resolution and reject unsupported
versions or unmatched patch context. Use the same mode for every command
sharing the prepared worker. Leave it unset to return to stock dependencies.

## Decision

Repeated calls to `getParsedLibraryByElement` parse a library and all its
parts again. Keep one successful result per session and current builder
zone using weak zone keys. Check consistency and element ownership first.
Bypass reuse for pending changes, obsolete sessions and the root zone.
Build Runner gives nested builders distinct logging zones. No lookup
waits on another builder or holds a lock across a resolver operation.

A formatter call with an identical complete source and language version
can reuse the previous successful text. Require default formatting options,
no URI and no experiments. Bound each worker to 512 entries and 4,194,304
UTF-16 code units across keys and results. Bypass large units.
Errors and selections are never cached.

Both mechanisms still execute every builder and preserve dependency reads.
Parsed AST objects are shared within a zone. A builder that mutates them,
depends on object identity or runs outside the expected zone discipline
can observe a difference. The experiment is for read-only consumers and
must stay isolated from ordinary builds.

## Validation

After preparing a worker run
`dart --packages=<path-to-worker-reuse-package_config.json> scripts/check_worker_reuse.dart`.
Check separate zones and sessions, edits, formatter options, eviction and
byte equality. Compare against an independently compiled depth-two worker
with original dependencies, using the same full generation, immediate
model edits, undo operations and action counts. Record cold and reused
worker timings separately.
