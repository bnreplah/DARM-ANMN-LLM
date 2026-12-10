use darm_context::{ContextError, ContextId, ContextLimits, ContextRef, NamespaceName};
use darm_core::Hash32;

#[test]
fn skeleton_compiles_and_fails_closed() {
    let ns = NamespaceName::parse("notes.main").expect("valid namespace");
    assert_eq!(ns.tag(), "ns:notes.main");
    assert!(NamespaceName::parse("_ctx").is_err());
    assert!(NamespaceName::parse("Bad Name").is_err());
    let r = ContextRef {
        id: ContextId(Hash32::ZERO),
        range: None,
    };
    assert!(r.to_string().starts_with("darm://ctx/"));
    assert!(matches!(
        "darm://ctx/x".parse::<ContextRef>(),
        Err(ContextError::Unimplemented(_))
    ));
    assert_eq!(
        ContextLimits {
            max_blob_bytes: u64::MAX,
            ..ContextLimits::default()
        }
        .clamped()
        .max_blob_bytes,
        ContextLimits::HARD.max_blob_bytes
    );
}

#[test]
fn profile_and_audit_fail_closed() {
    use darm_context::{AuditEvent, AuditKind, verify_chain};
    let event = AuditEvent {
        seq: 0,
        at_ms: 0,
        principal: "operator".into(),
        kind: AuditKind::Resolve { id: Hash32::ZERO },
        prev: Hash32::ZERO,
    };
    assert!(matches!(
        verify_chain(&[event]),
        Err(ContextError::Unimplemented(_))
    ));
}
