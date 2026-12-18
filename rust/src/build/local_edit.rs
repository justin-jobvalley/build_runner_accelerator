//! One-shot experiment for builders with a caller-declared observation
//! boundary. The import graph alone cannot establish that contract (ADR 0077).
use super::{cutoff::CutoffEvidence, planning::PlannedActions};
use crate::builder::BuildTo;
use crate::graph::{ActionState, DirtyContext, GraphState};
use crate::snapshot::Snapshot;
use crate::workspace::Workspace;
use std::collections::BTreeSet;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Contract {
    input: String,
    before: String,
    after: String,
    builders: BTreeSet<String>,
}

pub(super) fn assess(
    workspace: &Workspace,
    state: &GraphState,
    current: &Snapshot,
    context: &DirtyContext<'_>,
    plan: &PlannedActions,
) -> Option<CutoffEvidence> {
    let value = std::env::var("BUILD_RUNNER_ACCELERATOR_LOCAL_EDIT").ok()?;
    assess_contract(workspace, state, current, context, plan, &value)
}

pub(super) fn assess_contract(
    workspace: &Workspace,
    state: &GraphState,
    current: &Snapshot,
    context: &DirtyContext<'_>,
    plan: &PlannedActions,
    value: &str,
) -> Option<CutoffEvidence> {
    let contract: Contract = serde_json::from_str(value).ok()?;
    let input = format!("{}|{}", workspace.root_package, contract.input);
    if context.changed().len() != 1
        || !context.changed().contains(input.as_str())
        || !state.assets.get(&input)?.exists
        || !current.get(&input)?.exists
        || plan.generated_output_locations.contains_key(&input)
        || state.output_locations.contains_key(&input)
        || !contract.input.starts_with("lib/")
    {
        return None;
    }
    let stem = input.strip_suffix(".dart")?;
    // A shell setting left over from an earlier edit must not cover an
    // unrelated change to the same file. Bind both ends of the replacement.
    let bytes = workspace.read_asset_or_cache_shared(&input).ok()?;
    let source = std::str::from_utf8(&bytes).ok()?;
    if contract.after.is_empty()
        || source.matches(&contract.after).count() != 1
        || crate::digest::digest_bytes(&bytes) != current.get(&input)?.digest
        || crate::digest::digest_bytes(
            source
                .replacen(&contract.after, &contract.before, 1)
                .as_bytes(),
        ) != state.assets.get(&input)?.digest
    {
        return None;
    }
    let deps = state.resolver_dep_graph.get(&input)?;
    let mut candidate = None;
    for spec in plan.specs.iter().filter(|s| s.input == input) {
        let builder = &spec.instance.builder;
        if builder.build_to != BuildTo::Source || builder.is_optional {
            continue;
        }
        let Some(suffix) = &spec.instance.part_directive_suffix else {
            continue;
        };
        let part = format!("{stem}{suffix}");
        if !spec.outputs.contains(&part) || !deps.contains(&part) {
            continue;
        }
        let key = spec.action_key();
        let owner = state.actions.get(&key)?;
        if candidate.is_some()
            || !spec.instance.is_root
            || owner.input != input
            || owner.builder != builder.id
            || owner.output_digests.get(&part)? != &current.get(&part)?.digest
            || !super::part_directive::declares_part_directive(source, part.rsplit('/').next()?)
            || owner.outputs.as_slice() != [part.as_str()]
            || owner.status != "success"
            || !current.get(&part)?.exists
            || *state.output_locations.get(&part)?
        {
            return None;
        }
        candidate = Some((key, part));
    }
    let (owner, part) = candidate?;
    let clean_actions: BTreeSet<_> = state
        .actions
        .iter()
        .filter(|(_, action)| contract.covers(action, &input, &part))
        .map(|(key, _)| key.clone())
        .collect();
    if clean_actions.is_empty() {
        return None;
    }
    eprintln!("Experimental local edit: {input} and {part} (verify against a clean build)");
    Some(CutoffEvidence {
        local_part: Some((owner, part)),
        clean_actions,
        ..Default::default()
    })
}

impl Contract {
    fn covers(&self, action: &ActionState, input: &str, part: &str) -> bool {
        action.status == "success"
            && action.input != input
            && action.input != part
            && self.builders.contains(&action.builder)
            && action.resolver_entrypoints.as_slice() == [action.input.as_str()]
            && !action
                .reads
                .iter()
                .chain(&action.resolver_content_reads)
                .any(|id| id == input || id == part)
    }
}
