//! PyO3 entry point exposing `axiomatic._native`.

mod extract_bridge;
mod graph_bridge;

use pyo3::prelude::{pymodule, Bound, PyModule, PyResult};

#[pymodule]
fn _native(m: &Bound<'_, PyModule>) -> PyResult<()> {
    graph_bridge::register_graph_module(m)?;
    extract_bridge::register_extract_module(m)?;
    Ok(())
}
