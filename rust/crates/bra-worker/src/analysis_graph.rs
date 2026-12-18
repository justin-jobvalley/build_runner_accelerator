//! Best-effort scheduling hints. Only Dart's resolver may report build
//! dependencies. Missing, stale or approximate edges can only change timing.
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::Read;
use std::path::Path;

#[derive(Debug, Default)]
pub struct AnalysisGraph {
    // Each asset maps to the most widely imported local library it reaches.
    groups: HashMap<String, usize>,
    sizes: Vec<usize>,
    seeds: Vec<String>,
}

impl AnalysisGraph {
    /// Index the package once, without following symlinks or opening paths
    /// taken from source text. Limit speculative IO on very large checkouts.
    pub fn scan(root: &Path, package: &str) -> Self {
        let _span = bra_telemetry::wall::Span::new("analysis_graph");
        let lib = root.join("lib");
        if !lib.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            return Self::default();
        }
        let mut dirs = vec![lib];
        let mut sources = BTreeMap::new();
        let mut budget = 32 * 1024 * 1024;
        let mut entries = 0;
        while let Some(dir) = dirs.pop() {
            let Ok(children) = fs::read_dir(dir) else {
                continue;
            };
            for entry in children.flatten() {
                entries += 1;
                if entries > 32_768 || budget == 0 {
                    return Self::default();
                }
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                let path = entry.path();
                if kind.is_dir() {
                    dirs.push(path);
                } else if kind.is_file() && path.extension().is_some_and(|x| x == "dart") {
                    let Some(name) = path.strip_prefix(root).ok().and_then(Path::to_str) else {
                        continue;
                    };
                    let Ok(file) = fs::File::open(&path) else {
                        continue;
                    };
                    let mut data = Vec::new();
                    if file
                        .take(budget.min(32_768))
                        .read_to_end(&mut data)
                        .is_err()
                    {
                        continue;
                    }
                    budget -= data.len() as u64;
                    let name = name.replace(std::path::MAIN_SEPARATOR, "/");
                    let text = String::from_utf8_lossy(&data);
                    let deps = text
                        .lines()
                        .filter_map(|line| local_import(package, &name, line))
                        .collect::<Vec<_>>();
                    sources.insert(name, deps);
                }
            }
        }
        Self::from_edges(package, sources)
    }

    fn from_edges(package: &str, sources: BTreeMap<String, Vec<String>>) -> Self {
        let names: Vec<_> = sources.keys().collect();
        let ids: HashMap<_, _> = names
            .iter()
            .enumerate()
            .map(|(i, name)| (name.as_str(), i))
            .collect();
        let mut incoming = vec![Vec::new(); names.len()];
        for (i, deps) in sources.values().enumerate() {
            for dep in deps {
                if let Some(&j) = ids.get(dep.as_str())
                    && incoming[j].last() != Some(&i)
                {
                    incoming[j].push(i);
                }
            }
        }
        let mut hubs: Vec<_> = (0..names.len())
            .filter(|&i| incoming[i].len() >= 2 && !sources[names[i]].is_empty())
            .collect();
        hubs.sort_by_key(|&i| (std::cmp::Reverse(incoming[i].len()), i));
        let mut graph = Self::default();
        let mut assigned = vec![false; names.len()];
        // Propagate labels backwards. Each node is visited once, even in a
        // cycle, without materializing a closure for every possible input.
        for hub in hubs {
            if assigned[hub] {
                continue;
            }
            let group = graph.sizes.len();
            let mut work = vec![hub];
            let mut size = 0;
            while let Some(i) = work.pop() {
                if std::mem::replace(&mut assigned[i], true) {
                    continue;
                }
                graph
                    .groups
                    .insert(format!("{package}|{}", names[i]), group);
                size += 1;
                work.extend(incoming[i].iter().copied());
            }
            graph.sizes.push(size);
            if graph.seeds.len() < 3 {
                graph.seeds.push(names[hub].clone());
            }
        }
        graph
    }

    /// Only speculate on a large local cluster. This is a cost estimate,
    /// never evidence of a resolver dependency.
    pub fn has_large_cluster(&self) -> bool {
        self.sizes.iter().any(|&size| size >= 128)
    }

    pub fn prewarm_inputs(&self) -> Vec<String> {
        self.seeds.clone()
    }

    pub(crate) fn group(&self, asset: &str) -> Option<usize> {
        self.groups.get(asset).copied()
    }

    pub(crate) fn widely_shared(&self, asset: &str) -> bool {
        self.group(asset).is_some_and(|i| self.sizes[i] >= 32)
    }
}

// Parse only simple root-package URIs. Conditional, multiline and escaped
// imports can be missing here. Never use this index to skip a builder.
fn local_import(package: &str, source: &str, line: &str) -> Option<String> {
    let line = line.trim_start();
    let value = line
        .strip_prefix("import ")
        .or_else(|| line.strip_prefix("export "))?
        .trim_start();
    let quote = value.chars().next().filter(|q| matches!(q, '\'' | '"'))?;
    let uri = value[1..].split_once(quote)?.0;
    if let Some(rest) = uri.strip_prefix("package:") {
        let (owner, path) = rest.split_once('/')?;
        return (owner == package).then(|| format!("lib/{path}"));
    }
    if uri.contains(':') || uri.starts_with('/') {
        return None;
    }
    let mut parts: Vec<_> = source.split('/').collect();
    parts.pop();
    for piece in uri.split('/') {
        match piece {
            "." => {}
            ".." if parts.len() > 1 => {
                parts.pop();
            }
            ".." => return None,
            x => parts.push(x),
        }
    }
    Some(parts.join("/"))
}

impl AnalysisGraph {
    /// Expand small batches only if they mix a widely shared dependency with
    /// another closure. A pure single-cluster batch still uses the normal probe.
    pub(crate) fn should_expand<'a>(&self, inputs: impl Iterator<Item = &'a str>) -> bool {
        let mut first = None;
        let mut distinct = false;
        let mut heavy = false;
        for input in inputs {
            let group = self.group(input);
            distinct |= *first.get_or_insert(group) != group;
            heavy |= self.widely_shared(input);
        }
        distinct && heavy
    }

    pub(crate) fn preferred_slots<'a>(
        &self,
        inputs: impl Iterator<Item = &'a str>,
        slots: usize,
    ) -> Option<Vec<usize>> {
        let mut grouped = false;
        let owners: Vec<_> = inputs
            .map(|input| {
                if let Some(group) = self.group(input) {
                    grouped = true;
                    group % slots
                } else {
                    // Keep unknown inputs contiguous, away from the busiest hub.
                    slots - 1
                }
            })
            .collect();
        (grouped && owners.iter().any(|slot| *slot != owners[0])).then_some(owners)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;

    #[test]
    fn cycles_aliases_and_external_imports_are_only_scheduling_hints() {
        let temp = TempDir::new("analysis-graph");
        let lib = temp.path().join("lib");
        fs::create_dir_all(lib.join("sub")).unwrap();
        fs::write(lib.join("hub.dart"), "export 'sub/a.dart';").unwrap();
        fs::write(lib.join("sub/a.dart"), "import '../hub.dart';").unwrap();
        fs::write(lib.join("b.dart"), "import \"package:app/hub.dart\";").unwrap();
        fs::write(lib.join("other.dart"), "import 'package:other/hub.dart';").unwrap();
        let graph = AnalysisGraph::scan(temp.path(), "app");
        assert_eq!(graph.prewarm_inputs(), ["lib/hub.dart"]);
        assert_eq!(graph.group("app|lib/sub/a.dart"), Some(0));
        assert_eq!(graph.group("app|lib/b.dart"), Some(0));
        assert_eq!(graph.group("app|lib/other.dart"), None);
        assert_eq!(graph.group("other|lib/hub.dart"), None);
        assert!(!graph.should_expand(["app|lib/b.dart", "app|lib/other.dart"].into_iter()));
        assert_eq!(
            local_import("app", "lib/a.dart", "import '../out.dart';"),
            None
        );
    }

    #[test]
    fn prewarm_needs_one_large_cluster() {
        let mut graph = AnalysisGraph::default();
        assert!(!graph.has_large_cluster());
        graph.sizes = vec![127, 127];
        assert!(!graph.has_large_cluster());
        graph.sizes.push(128);
        assert!(graph.has_large_cluster());
    }

    #[test]
    fn split_only_mixed_batches_with_large_shared_groups() {
        let mut sources = BTreeMap::new();
        for n in 0..40 {
            sources.insert(format!("lib/{n}.dart"), vec!["lib/hub.dart".into()]);
        }
        sources.insert("lib/hub.dart".into(), vec!["lib/0.dart".into()]);
        let graph = AnalysisGraph::from_edges("app", sources);
        let same = ["app|lib/1.dart", "app|lib/2.dart"];
        let mixed = ["app|lib/1.dart", "app|lib/unrelated.dart", "app|lib/2.dart"];
        assert!(!graph.should_expand(same.into_iter()));
        assert!(graph.should_expand(mixed.into_iter()));
        assert_eq!(graph.preferred_slots(same.into_iter(), 2), None);
        assert_eq!(
            graph.preferred_slots(mixed.into_iter(), 2),
            Some(vec![0, 1, 0])
        );
    }

    #[cfg(unix)]
    #[test]
    fn never_walk_symlinks() {
        let temp = TempDir::new("analysis-symlink");
        fs::create_dir(temp.path().join("lib")).unwrap();
        std::os::unix::fs::symlink(temp.path(), temp.path().join("lib/parent")).unwrap();
        assert!(
            AnalysisGraph::scan(temp.path(), "app")
                .prewarm_inputs()
                .is_empty()
        );
    }
}
