//! Recursion limits for runs started through the Quantum API.

use std::collections::BTreeMap;

use quantum_agent_api::registry::GraphRegistry;

use crate::step_budget::{compiled_step_budget, effective_recursion_limit, hook_node_counts};

/// Graph-sized limits for registered graphs that compiled with a step budget.
pub fn graph_limits(graphs: &GraphRegistry, coordinator: usize) -> BTreeMap<String, usize> {
    let mut limits = BTreeMap::new();
    for graph_id in graphs.ids() {
        let Some(budget) = compiled_step_budget(&graph_id, coordinator) else {
            continue;
        };
        let Some(registered) = graphs.get(&graph_id) else {
            continue;
        };
        let hooks = hook_node_counts(registered.graph.nodes.keys().map(String::as_str));
        limits.insert(graph_id, effective_recursion_limit(budget, Some(hooks)));
    }
    limits
}

/// Fallback for runs that carry no `recursion_limit`.
///
/// The API keeps system default assistants read-only, so one process-wide
/// fallback has to cover every graph. The largest graph-sized limit lets each
/// `StepBudgetMiddleware` reach its own budget before the graph limit does.
pub fn process_limit(limits: &BTreeMap<String, usize>, coordinator: usize) -> usize {
    limits
        .values()
        .copied()
        .max()
        .unwrap_or_else(|| effective_recursion_limit(coordinator, None))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_limit_covers_the_largest_graph() {
        let limits = BTreeMap::from([
            ("decepticon".into(), 130),
            ("finding_verifier".into(), 6055),
        ]);
        assert_eq!(process_limit(&limits, 25), 6055);
    }

    #[test]
    fn process_limit_without_budgeted_graphs_uses_the_coordinator_budget() {
        assert_eq!(process_limit(&BTreeMap::new(), 80), 130);
    }
}
