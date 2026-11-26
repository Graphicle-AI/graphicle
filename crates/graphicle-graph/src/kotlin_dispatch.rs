// Adapted from Graphify 0.9.114 (8e90449c), Apache-2.0; see NOTICE.md.
// Upstream: graphify/kotlin_dispatch.py
//! Member-level interface dispatch for Kotlin: `g.greet()` on a `g: Greeter`
//! resolves to the interface's own `.greet()`, and this pass links that
//! method to every implementer's `override fun greet()` through
//! [`crate::interface_dispatch`], as for C# and Swift. Both ends must be
//! declared in a Kotlin file.
use crate::{Result, extract::per_file::PerFile, resolver_registry::Rec};
use serde_json::Value;
const KOTLIN_SUFFIXES: &[&str] = &[".kt", ".kts"];
pub fn resolve_kotlin_interface_dispatch(
    per_file: &[Value],
    nodes: &[Value],
    edges: &mut Vec<Value>,
) -> Result<()> {
    resolve_kotlin_interface_dispatch_any(per_file, nodes, edges)
}
/// [`resolve_kotlin_interface_dispatch`] over the per-file results and the
/// edges in either form.
pub fn resolve_kotlin_interface_dispatch_any<P: PerFile, E: Rec>(
    per_file: &[P],
    nodes: &[Value],
    edges: &mut Vec<E>,
) -> Result<()> {
    crate::interface_dispatch::resolve_interface_dispatch_any(
        per_file,
        nodes,
        edges,
        KOTLIN_SUFFIXES,
    )
}
pub fn dispatch(request: &Value) -> Result<Value> {
    match request["operation"].as_str().unwrap_or("") {
        "kotlin_dispatch.resolve" => crate::interface_dispatch::resolve_request(
            request,
            resolve_kotlin_interface_dispatch,
        ),
        _ => Err("Unknown Kotlin dispatch operation".into()),
    }
}
