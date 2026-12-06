//! Thin PyO3 bridge exposing `axiomatic-core`'s CSR graph, DSM analysis, and cut planner.

use std::sync::Arc;

use axiomatic_core::csr::CsrDigraph;
use axiomatic_core::cut_plan::{plan_scc_cuts as core_plan_scc_cuts, Cut, PlanConfig};
use axiomatic_core::replay::{
    compute_zero_cycle_plan as core_compute_zero_cycle_plan,
    simulate_what_if_batch as core_simulate_what_if_batch, CutStats,
};
use axiomatic_core::scc::{
    analyze_dsm as core_analyze_dsm, cut_stats as core_cut_stats,
    exact_feedback_order as core_exact_feedback_order, local_cut_eval as core_local_cut_eval,
    lower_triangular_order as core_lower_triangular_order,
    propagation_cost as core_propagation_cost, tarjan_scc as core_tarjan_scc, DsmAnalysis,
};
use pyo3::prelude::{pyclass, pymethods, Bound, PyModule, PyModuleMethods, PyResult, Python};
use pyo3::types::PyBytes;

type PlanStepTuple = (u32, u32, i64, usize, usize, usize, f64);
type ZeroCyclePlanTuple = (Vec<Cut>, i64, i64, bool, Vec<PlanStepTuple>, f64);
type LocalCutEvalTuple = (Vec<Vec<u32>>, Vec<usize>, Vec<Vec<usize>>, usize, usize, usize);
type LowerOrderTuple = (Vec<u32>, Vec<Vec<u32>>, Vec<u32>);
type SccPlanTuple = (Vec<Cut>, i64, i64, bool);

fn make_plan_config(budgets: (usize, usize, usize)) -> PlanConfig {
    PlanConfig {
        exact_fas_max_nodes: budgets.0,
        reverse_insertion_budget: budgets.1,
        lower_bound_budget: budgets.2,
    }
}

fn words_to_le_bytes(words: &[u64]) -> Vec<u8> {
    let mut out = Vec::with_capacity(words.len() * 8);
    for &w in words {
        out.extend_from_slice(&w.to_le_bytes());
    }
    out
}

/// Precomputed single-pass DSM analysis held in Rust RAM for zero-copy what-if and zero-cycle replay.
#[pyclass]
pub struct NativeDsmAnalysis {
    graph: Arc<CsrDigraph>,
    analysis: DsmAnalysis,
}

#[pymethods]
impl NativeDsmAnalysis {
    fn order(&self) -> Vec<u32> {
        self.analysis.order.clone()
    }

    fn pos(&self) -> Vec<u32> {
        self.analysis.pos.clone()
    }

    fn cycles(&self) -> Vec<Vec<u32>> {
        self.analysis.cycles.clone()
    }

    fn node_layer(&self) -> Vec<u32> {
        self.analysis.node_layer.clone()
    }

    fn sccs(&self) -> Vec<Vec<u32>> {
        self.analysis.sccs.clone()
    }

    fn ordered_cids(&self) -> Vec<usize> {
        self.analysis.ordered_cids.clone()
    }

    fn comp_of(&self) -> Vec<usize> {
        self.analysis.comp_of.clone()
    }

    fn comp_deps(&self) -> Vec<Vec<usize>> {
        self.analysis.comp_deps.clone()
    }

    fn comp_rdeps(&self) -> Vec<Vec<usize>> {
        self.analysis.comp_rdeps.clone()
    }

    fn dep_bytes<'py>(&self, py: Python<'py>) -> (Bound<'py, PyBytes>, usize) {
        let bytes = words_to_le_bytes(&self.analysis.dep_masks.data);
        let stride = self.analysis.dep_masks.words * 8;
        (PyBytes::new(py, &bytes), stride)
    }

    fn rdep_bytes<'py>(&self, py: Python<'py>) -> (Bound<'py, PyBytes>, usize) {
        let bytes = words_to_le_bytes(&self.analysis.rdep_masks.data);
        let stride = self.analysis.rdep_masks.words * 8;
        (PyBytes::new(py, &bytes), stride)
    }

    fn propagation_cost(&self) -> f64 {
        self.analysis.propagation_cost
    }

    fn simulate_what_if(
        &self,
        py: Python<'_>,
        candidates: Vec<(u32, u32)>,
    ) -> Vec<CutStats> {
        let graph = Arc::clone(&self.graph);
        let analysis = &self.analysis;
        py.detach(|| core_simulate_what_if_batch(&graph, analysis, &candidates))
    }

    fn compute_zero_cycle_plan(
        &self,
        py: Python<'_>,
        max_steps: usize,
        budgets: (usize, usize, usize),
    ) -> Option<ZeroCyclePlanTuple> {
        let graph = Arc::clone(&self.graph);
        let analysis = &self.analysis;
        let cfg = make_plan_config(budgets);
        let res = py.detach(|| core_compute_zero_cycle_plan(&graph, analysis, max_steps, cfg))?;
        Some((
            res.cuts,
            res.total_weight,
            res.lower_bound,
            res.proven_optimal,
            res.steps,
            res.final_propagation_cost,
        ))
    }
}

/// Compact CSR weighted digraph owned in Rust memory and shared across queries.
#[pyclass]
pub struct NativeDigraph {
    graph: Arc<CsrDigraph>,
}

#[pymethods]
impl NativeDigraph {
    #[new]
    fn new(n: usize, edges: Vec<(u32, u32, i64)>) -> Self {
        Self {
            graph: Arc::new(CsrDigraph::from_edges(n, &edges)),
        }
    }

    #[staticmethod]
    fn from_wsucc(n: usize, wsucc: Vec<Vec<(u32, i64)>>) -> Self {
        Self {
            graph: Arc::new(CsrDigraph::from_sorted_adj(n, &wsucc)),
        }
    }

    fn analyze_dsm(&self, py: Python<'_>) -> NativeDsmAnalysis {
        let graph = Arc::clone(&self.graph);
        let analysis = py.detach(|| core_analyze_dsm(&graph));
        NativeDsmAnalysis { graph, analysis }
    }

    fn lower_triangular_order(
        &self,
        py: Python<'_>,
        removed: Option<Vec<(u32, u32)>>,
    ) -> LowerOrderTuple {
        let graph = Arc::clone(&self.graph);
        py.detach(|| match removed {
            Some(rem) if !rem.is_empty() => core_lower_triangular_order(&graph.without_edges(&rem)),
            _ => core_lower_triangular_order(&graph),
        })
    }

    fn components(&self, py: Python<'_>, removed: Option<Vec<(u32, u32)>>) -> Vec<Vec<u32>> {
        let graph = Arc::clone(&self.graph);
        py.detach(|| match removed {
            Some(rem) if !rem.is_empty() => core_tarjan_scc(&graph.without_edges(&rem)),
            _ => core_tarjan_scc(&graph),
        })
    }

    fn exact_feedback_order(&self, py: Python<'_>, members: Vec<u32>) -> Vec<u32> {
        let graph = Arc::clone(&self.graph);
        py.detach(|| core_exact_feedback_order(&graph, &members))
    }

    fn propagation_cost(&self, py: Python<'_>, removed: Option<Vec<(u32, u32)>>) -> f64 {
        let graph = Arc::clone(&self.graph);
        py.detach(|| match removed {
            Some(rem) if !rem.is_empty() => core_propagation_cost(&graph.without_edges(&rem)),
            _ => core_propagation_cost(&graph),
        })
    }

    fn cut_stats(
        &self,
        py: Python<'_>,
        removed: Option<Vec<(u32, u32)>>,
        with_pc: bool,
    ) -> CutStats {
        let graph = Arc::clone(&self.graph);
        py.detach(|| match removed {
            Some(rem) if !rem.is_empty() => core_cut_stats(&graph.without_edges(&rem), with_pc),
            _ => core_cut_stats(&graph, with_pc),
        })
    }

    fn local_cut_eval(
        &self,
        py: Python<'_>,
        removed: Option<Vec<(u32, u32)>>,
        count_upper: bool,
    ) -> LocalCutEvalTuple {
        let graph = Arc::clone(&self.graph);
        let res = py.detach(|| match removed {
            Some(rem) if !rem.is_empty() => {
                core_local_cut_eval(&graph.without_edges(&rem), count_upper)
            }
            _ => core_local_cut_eval(&graph, count_upper),
        });
        (
            res.sccs,
            res.ordered_cids,
            res.comp_deps,
            res.cyc_sccs,
            res.cyc_mods,
            res.upper,
        )
    }

    fn plan_scc_cuts(
        &self,
        py: Python<'_>,
        budgets: (usize, usize, usize),
    ) -> SccPlanTuple {
        let graph = Arc::clone(&self.graph);
        let cfg = make_plan_config(budgets);
        let plan = py.detach(|| core_plan_scc_cuts(&graph, cfg));
        (plan.cuts, plan.weight, plan.lower_bound, plan.proven_optimal)
    }
}

pub fn register_graph_module(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<NativeDigraph>()?;
    m.add_class::<NativeDsmAnalysis>()?;
    Ok(())
}
