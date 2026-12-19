# ADR 0085 — Check recorded requirements before relinking

- Status: Experimental, extended by [ADR 0086](0086-automatic-watch.md)
- Extends [ADR 0084](0084-import-indexes.md)

## Context

Adding a field to a leaf model invalidates the transitive API signature of
a large import cycle twice, with different generated parts visible in each
phase. Loading and linking those libraries dominated the first watch edit.

## Decision

Select `BUILD_RUNNER_ACCELERATOR_EXPERIMENTAL_COMPILE_ISOLATION=link`
to extend the private reuse worker on analyzer 14.7.0. Enable the analyzer's
fine dependencies in its file graph and library context for the build client.
Keep normal resolved-unit and diagnostic invalidation. The build scheduler
still runs all affected actions and retains its full dependency graph.

Include the SHA-256 digest of the exact SDK summary in the analyzer's
element salt. This binds every linked entry to the SDK without the cost
of traversing and serializing every SDK declaration on startup.
Inherited members and re-exports from whole-library dependencies get a
lazy identity attached to the element. A new element instance gets a fresh
identity, which can conservatively trigger extra work after a restart.

Give fine linked entries their own keys. For multi-library
cycles include the cycle's own API signature so alternating part views can
coexist. Keep the analyzer's previous-manifest lookup for singleton libraries
so unchanged items can retain their identities when a sibling changes.

## Risks and verification

The analyzer disables this tracking in its standard build client. Coverage
of requirements is an internal implementation detail. An unrecorded access
could leave a stale linked library even if every builder ran. The automatic watch experiment in ADR 0086 limits this risk to exact compiler inputs.
Keep ordinary builds and the reuse control separate. Bump the linked entry
key versions on incompatible format changes.

Run `dart --packages=<worker-link-package_config.json> scripts/check_worker_link.dart <sdk.sum>`
with artifacts from the same watch session. Check an unrelated field, a
consumed typedef, a new driver sharing the byte store and reversal of the
edit. Compare actual app outputs, intermediate parts and action counts to
clean generation under the standard worker.

## Bounding cold startup

Computing item identities throughout the SDK's clients was expensive even
when a watch edit could never affect those libraries. Limit identity
publication to cycles in the requested package with at most four libraries
and eight transitive packages. These are experimental cost thresholds.
Include each dependency's full transitive API signature if it does not
publish item identities. For dependencies that publish identities, include
their manifest key and recursively carry the same boundary information.
This covers changes behind an unchanged intermediate library.

A cycle of at least 32 libraries in the package requested by the analyzer
can check requirements against those small dependencies. Its key binds
each remaining direct dependency to its complete transitive API signature.
Record the choice and dependency order in the key. A checked consumer does
not publish item identities, so its own callers still see the full API.
All other cycles use ordinary transitive invalidation. The requested
package only selects the optimization and cannot broaden cache reuse.

The mixed-cycle probe exercises both paths. It changes a used type in a
small library and renames a class re-exported from a larger dependency.
It moves a typedef behind an intermediate library that also re-exports an
SDK name and verifies that the resolved type changes across that boundary.
It also checks reuse after an unrelated edit and across driver restarts.
