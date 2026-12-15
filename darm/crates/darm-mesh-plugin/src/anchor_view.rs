//! `AnchorView` over the node: which context heads are anchored by a
//! finalized signed memory. The store library never reads the ledger; this
//! is the only bridge.

use crate::node::DarmNode;
use darm_context::{ANCHOR_TAG, AnchorView, AnchoredHead, NamespaceName, parse_anchor};
use darm_core::{Hash32, NodeId};

/// Most anchor memories examined per query.
const MAX_SCAN: usize = 8192;

pub struct NodeAnchorView<'a> {
    pub node: &'a DarmNode,
}

impl<'a> NodeAnchorView<'a> {
    pub fn new(node: &'a DarmNode) -> Self {
        Self { node }
    }

    /// Every (id, ns, epoch, head, author) anchor memory the node holds.
    fn anchors(&self) -> impl Iterator<Item = (Hash32, NamespaceName, u64, Hash32, NodeId)> + '_ {
        let memory = self.node.memory();
        memory
            .inventory(MAX_SCAN)
            .into_iter()
            .filter_map(move |id| {
                let signed = memory.get(&id)?;
                if !signed.record.tags.iter().any(|t| t == ANCHOR_TAG) {
                    return None;
                }
                let (ns, epoch, head) = parse_anchor(&signed.record.content)?;
                Some((id, ns, epoch, head, signed.record.author))
            })
    }
}

impl AnchorView for NodeAnchorView<'_> {
    fn finalized_anchor(&self, ns: &NamespaceName, head_id: &Hash32) -> Option<AnchoredHead> {
        let committed = self.node.ledger().state();
        self.anchors()
            .filter(|(_, n, _, head, _)| n == ns && head == head_id)
            .map(|(id, _, epoch, _, owner)| AnchoredHead {
                owner,
                epoch,
                memory_id: id,
                finalized: committed.is_committed(&id),
            })
            .max_by_key(|a| (a.finalized, a.epoch))
    }

    fn latest_epoch(&self, ns: &NamespaceName, owner: &NodeId) -> Option<u64> {
        self.anchors()
            .filter(|(_, n, _, _, author)| n == ns && author == owner)
            .map(|(_, _, epoch, _, _)| epoch)
            .max()
    }
}
