//! Dependency ordering between services (`requires`).

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt;

use crate::config::Service;

#[derive(Debug, PartialEq, Eq)]
pub enum GraphError {
    UnknownDependency {
        service: String,
        dependency: String,
    },
    /// Names along the cycle, first name repeated at the end.
    Cycle(Vec<String>),
}

impl fmt::Display for GraphError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            GraphError::UnknownDependency {
                service,
                dependency,
            } => write!(
                f,
                "service {service:?} requires unknown service {dependency:?}"
            ),
            GraphError::Cycle(path) => write!(f, "dependency cycle: {}", path.join(" -> ")),
        }
    }
}

impl core::error::Error for GraphError {}

/// Resolved dependency graph, by index into the service list.
#[derive(Debug)]
pub struct Graph {
    /// `deps[i]`: services that `i` requires.
    pub deps: Vec<Vec<usize>>,
    /// `dependents[i]`: services that require `i`.
    pub dependents: Vec<Vec<usize>>,
    /// Every service appears after all of its dependencies.
    pub start_order: Vec<usize>,
}

impl Graph {
    pub fn build(services: &[Service]) -> Result<Graph, GraphError> {
        let index: BTreeMap<&str, usize> = services
            .iter()
            .enumerate()
            .map(|(i, s)| (s.name.as_str(), i))
            .collect();

        let n = services.len();
        let mut deps = vec![Vec::new(); n];
        let mut dependents = vec![Vec::new(); n];
        for (i, svc) in services.iter().enumerate() {
            for dep in &svc.requires {
                let &d = index
                    .get(dep.as_str())
                    .ok_or_else(|| GraphError::UnknownDependency {
                        service: svc.name.clone(),
                        dependency: dep.clone(),
                    })?;
                if !deps[i].contains(&d) {
                    deps[i].push(d);
                    dependents[d].push(i);
                }
            }
        }

        // Kahn's algorithm. Always take the lowest ready index so the order
        // is stable (services load sorted by file name).
        let mut remaining: Vec<usize> = deps.iter().map(Vec::len).collect();
        let mut ready: Vec<usize> = (0..n).filter(|&i| remaining[i] == 0).collect();
        let mut start_order = Vec::with_capacity(n);
        while let Some(pos) = ready
            .iter()
            .enumerate()
            .min_by_key(|(_, i)| **i)
            .map(|(p, _)| p)
        {
            let i = ready.swap_remove(pos);
            start_order.push(i);
            for &d in &dependents[i] {
                remaining[d] -= 1;
                if remaining[d] == 0 {
                    ready.push(d);
                }
            }
        }

        if start_order.len() < n {
            let stuck = (0..n).find(|&i| remaining[i] > 0).unwrap();
            return Err(GraphError::Cycle(find_cycle(
                services, &deps, &remaining, stuck,
            )));
        }

        Ok(Graph {
            deps,
            dependents,
            start_order,
        })
    }
}

/// Walk unresolved dependencies from `start` until a node repeats.
/// Every unresolved node has at least one unresolved dependency, so the walk
/// always finds a cycle.
fn find_cycle(
    services: &[Service],
    deps: &[Vec<usize>],
    remaining: &[usize],
    start: usize,
) -> Vec<String> {
    let mut path = vec![start];
    let mut cur = start;
    loop {
        cur = *deps[cur].iter().find(|&&d| remaining[d] > 0).unwrap();
        if let Some(pos) = path.iter().position(|&p| p == cur) {
            let mut names: Vec<String> = path[pos..]
                .iter()
                .map(|&i| services[i].name.clone())
                .collect();
            names.push(services[cur].name.clone());
            return names;
        }
        path.push(cur);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn svc(name: &str, requires: &[&str]) -> Service {
        let mut s = Service::parse(r#"exec = ["/bin/true"]"#, name).unwrap();
        s.requires = requires.iter().map(|r| r.to_string()).collect();
        s
    }

    fn names(services: &[Service], order: &[usize]) -> Vec<String> {
        order.iter().map(|&i| services[i].name.clone()).collect()
    }

    #[test]
    fn dependencies_come_first() {
        let services = vec![
            svc("app", &["logd", "netd"]),
            svc("devd", &[]),
            svc("logd", &["devd"]),
            svc("netd", &["devd"]),
        ];
        let g = Graph::build(&services).unwrap();
        assert_eq!(
            names(&services, &g.start_order),
            ["devd", "logd", "netd", "app"]
        );
        assert_eq!(g.dependents[1], vec![2, 3]);
    }

    #[test]
    fn unknown_dependency() {
        let services = vec![svc("app", &["missing"])];
        assert_eq!(
            Graph::build(&services).unwrap_err(),
            GraphError::UnknownDependency {
                service: "app".into(),
                dependency: "missing".into()
            }
        );
    }

    #[test]
    fn cycle_is_reported() {
        let services = vec![
            svc("a", &["b"]),
            svc("b", &["c"]),
            svc("c", &["a"]),
            svc("d", &[]),
        ];
        match Graph::build(&services).unwrap_err() {
            GraphError::Cycle(path) => {
                assert_eq!(path.len(), 4);
                assert_eq!(path.first(), path.last());
            }
            e => panic!("expected cycle, got {e}"),
        }
    }
}
