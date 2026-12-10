use darm_core::NodeIdentity;
use darm_cortex::{AbuseLimits, Cortex, CortexError, LearnParams, Weight, WorkingWindow};

#[test]
fn skeleton_compiles_and_fails_closed() {
    assert_eq!(Weight::saturating(u64::MAX).0, Weight::CAP);
    let id = NodeIdentity::generate().expect("identity");
    let cortex = Cortex::new(id.node_id(), LearnParams::default(), AbuseLimits::default());
    assert!(cortex.snapshot().is_none());
    assert!(matches!(
        cortex.advance_epoch(0),
        Err(CortexError::Unimplemented(_))
    ));
    assert_eq!(
        WorkingWindow::new(u32::MAX).capacity_tokens(),
        WorkingWindow::MAX_CAPACITY_TOKENS
    );
}
