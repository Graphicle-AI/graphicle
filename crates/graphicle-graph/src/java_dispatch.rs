// Adapted from Graphify 0.9.126 (554d23c8), Apache-2.0; see NOTICE.md.
// Upstream: graphify/java_dispatch.py
//! Member-level interface dispatch for Java (#5323): `this.worker.run()` on
//! a field typed with the interface `Worker` resolves to `Worker.run()`,
//! and this pass links that method to every implementer's `run()` through
//! [`crate::interface_dispatch`], as for C#, Swift, Go and Kotlin. Both ends
//! must be declared in a `.java` file, and a lone interface method and a
//! lone implementer method of one name pair only when their parameter
//! counts match.
//!
//! Known limits, as upstream: an abstract base (`extends`) arrives as
//! `inherits` and is not read; an interface extending another is not walked
//! transitively; a `default` method nobody overrides gets no edge; types are
//! not compared, only counts; `implements a.Worker` written fully qualified
//! without an import binds to a sourceless stub and gets no edge.
use crate::{Result, extract::per_file::PerFile, resolver_registry::Rec};
use serde_json::Value;
const JAVA_SUFFIXES: &[&str] = &[".java"];
pub fn resolve_java_interface_dispatch(
    per_file: &[Value],
    nodes: &[Value],
    edges: &mut Vec<Value>,
) -> Result<()> {
    resolve_java_interface_dispatch_any(per_file, nodes, edges)
}
/// [`resolve_java_interface_dispatch`] over the per-file results and the
/// edges in either form.
pub fn resolve_java_interface_dispatch_any<P: PerFile, E: Rec>(
    per_file: &[P],
    nodes: &[Value],
    edges: &mut Vec<E>,
) -> Result<()> {
    crate::interface_dispatch::resolve_interface_dispatch_with(
        per_file,
        nodes,
        edges,
        JAVA_SUFFIXES,
        true,
    )
}
pub fn dispatch(request: &Value) -> Result<Value> {
    match request["operation"].as_str().unwrap_or("") {
        "java_dispatch.resolve" => {
            crate::interface_dispatch::resolve_request(request, resolve_java_interface_dispatch)
        }
        _ => Err("Unknown Java dispatch operation".into()),
    }
}
