//! Glue shared by every fabric tool: the combined handle, lock helpers and
//! error mapping. Nothing here reaches the network.

use crate::SharedNode;
use crate::ctx_runtime::{CtxRuntime, SharedCtx, lock_ctx};
use crate::node::DarmNode;
use darm_context::{ContextError, NamespaceName};
use mesh_llm_plugin::PluginError;
use std::sync::Arc;

/// The node and the fabric runtime. Lock order: node, then ctx.
#[derive(Clone)]
pub struct Fabric {
    pub node: SharedNode,
    pub ctx: SharedCtx,
}

impl Fabric {
    pub fn new(node: SharedNode, ctx: SharedCtx) -> Self {
        Self { node, ctx }
    }

    /// Run `f` with both locks held (node first). Poisoned locks are errors.
    pub fn with_both<T>(
        &self,
        f: impl FnOnce(&mut DarmNode, &mut CtxRuntime) -> Result<T, PluginError>,
    ) -> Result<T, PluginError> {
        let mut node = self
            .node
            .lock()
            .map_err(|_| PluginError::internal("node state is unavailable"))?;
        let mut rt = lock_ctx(&self.ctx)?;
        f(&mut node, &mut rt)
    }

    /// Run `f` with only the fabric runtime locked.
    pub fn with_ctx<T>(
        &self,
        f: impl FnOnce(&mut CtxRuntime) -> Result<T, PluginError>,
    ) -> Result<T, PluginError> {
        let mut rt = lock_ctx(&self.ctx)?;
        f(&mut rt)
    }

    pub fn shared(node: &SharedNode, ctx: &SharedCtx) -> Self {
        Self::new(Arc::clone(node), Arc::clone(ctx))
    }
}

/// Map a context error to a tool error. Caller mistakes become
/// `invalid_params`; storage faults become `internal` with a fixed text so no
/// path or key material can leak.
pub fn ctx_err(error: ContextError) -> PluginError {
    match error {
        ContextError::Corrupt(_) | ContextError::Io(_) | ContextError::Unimplemented(_) => {
            PluginError::internal("context store error")
        }
        other => PluginError::invalid_params(other.to_string()),
    }
}

pub fn bad(message: impl Into<String>) -> PluginError {
    PluginError::invalid_params(message)
}

/// Parse a namespace argument. `_ctx` is reserved for anchors and is
/// rejected here (and by `NamespaceName::parse` itself).
pub fn parse_ns(text: &str) -> Result<NamespaceName, PluginError> {
    NamespaceName::parse(text).map_err(|_| bad("namespace must be 1..=40 characters of [a-z0-9_.-] and not _ctx"))
}

/// `true` when `namespace` is the reserved anchor namespace in any spelling
/// the memory tag mapping would collapse onto `ns:_ctx`.
pub fn is_reserved_namespace(namespace: &str) -> bool {
    crate::node::namespace_tag(namespace) == "ns:_ctx"
}
