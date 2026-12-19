# ADR 0085 — Check recorded requirements before relinking

- Status: Experimental, isolated to the link worker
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

The SDK arrives as a summary without file states. Build SDK item manifests
from its linked libraries and store their identities under a versioned digest
of the summary bytes. Restore them before adding the SDK bundle on subsequent
starts. Give fine linked entries their own versioned keys. For multi-library
cycles include the cycle's own API signature so alternating part views can
coexist. Keep the analyzer's previous-manifest lookup for singleton libraries
so unchanged items can retain their identities when a sibling changes.

## Risks and verification

The analyzer disables this tracking in its standard build client. Coverage
of requirements is an internal implementation detail. An unrecorded access
could leave a stale linked library even if every builder ran. The experiment
also adds SDK manifest work to startup and stores additional bytes. Keep it
out of the default and reuse profiles. Bump both key versions on incompatible
format changes.

Run `dart --packages=<worker-link-package_config.json> scripts/check_worker_link.dart <sdk.sum>`
with artifacts from the same watch session. Check an unrelated field, a
consumed typedef, a new driver sharing the byte store and reversal of the
edit. Compare actual app outputs, intermediate parts and action counts to
clean generation under the standard worker.

## Bounding cold startup

Computing item identities throughout the SDK's clients was expensive even
when a watch edit could never affect those libraries. Limit identity
publication to cycles of at most four libraries spanning at most eight
transitive packages, with every dependency also publishing identities.
These are experimental cost thresholds. The SDK keeps its summary-backed
identities.

A cycle of at least 32 libraries in the package requested by the analyzer
can check requirements against those small dependencies. Its key binds
each remaining direct dependency to its complete transitive API signature.
Record the choice and dependency order in the key. A checked consumer does
not publish item identities, so its own callers still see the full API.
All other cycles use ordinary transitive invalidation. The requested
package only selects the optimization and cannot broaden cache reuse.

The mixed-cycle probe exercises both paths. It changes a used type in a
small library and renames a class re-exported from a larger dependency.
It also checks reuse after an unrelated edit and across driver restarts.
