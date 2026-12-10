// Test code: long scenario tests are intentional.
#![allow(
    clippy::cognitive_complexity,
    clippy::type_complexity,
    clippy::cloned_ref_to_slice_refs,
    clippy::needless_borrow
)]
mod common;
use common::*;
use darm_context::*;
use darm_core::Hash32;

fn api(names: &[&str]) -> Principal {
    Principal::Api {
        allowed: names.iter().map(|n| ns(n)).collect(),
    }
}

fn agent(read: &[&str], write: &[&str]) -> Principal {
    Principal::Agent {
        run: Hash32::digest("t", b"run"),
        task: "t".into(),
        read: read.iter().map(|n| ns(n)).collect(),
        write: write.iter().map(|n| ns(n)).collect(),
    }
}

const ALL_OPS: [Op; 6] = [
    Op::Read,
    Op::Write,
    Op::Delete,
    Op::List,
    Op::Anchor,
    Op::Serve,
];

fn allowed(pol: &ContextPolicy, who: &Principal, n: &str, op: Op) -> bool {
    pol.check(who, &ns(n), op, 10).is_ok()
}

#[test]
fn policy_matrix_every_op_principal_namespace() {
    let me = node(1);
    let other = node(2);
    let pol = matrix_policy(&me);
    let closed = "unlisted"; // closed default
    let op = Principal::Operator;
    // Operator: everything but Serve; Anchor only when owner + Mesh.
    for n in [closed, "shared", "team", "apiread", "local"] {
        for o in ALL_OPS {
            let expect = match o {
                Op::Serve => false,
                Op::Anchor => matches!(n, "shared" | "team"),
                _ => true,
            };
            assert_eq!(allowed(&pol, &op, n, o), expect, "operator {n} {o:?}");
        }
    }
    // Api listed on everything: read/list only where readers != Owners.
    let a = api(&[closed, "shared", "team", "apiread", "local"]);
    for n in [closed, "shared", "team", "apiread", "local"] {
        for o in ALL_OPS {
            let expect = matches!(o, Op::Read | Op::List) && matches!(n, "shared" | "apiread");
            assert_eq!(allowed(&pol, &a, n, o), expect, "api {n} {o:?}");
        }
    }
    // Api not listing the namespace: never.
    let a0 = api(&[]);
    for n in [closed, "shared", "apiread"] {
        for o in ALL_OPS {
            assert!(!allowed(&pol, &a0, n, o));
        }
    }
    // Agent: exactly its lists, never Anchor/Serve.
    let g = agent(&["shared", closed], &["team"]);
    for n in [closed, "shared", "team", "apiread", "local"] {
        for o in ALL_OPS {
            let expect = match o {
                Op::Read | Op::List => matches!(n, "shared") || n == closed,
                Op::Write | Op::Delete => n == "team",
                _ => false,
            };
            assert_eq!(allowed(&pol, &g, n, o), expect, "agent {n} {o:?}");
        }
    }
    // Peer: Serve only, only on Mesh; owner peer reads Owners-readable Mesh.
    for (who, label) in [
        (Principal::Peer(other), "stranger"),
        (Principal::Peer(me), "owner"),
    ] {
        for n in [closed, "shared", "team", "apiread", "local"] {
            for o in ALL_OPS {
                let expect = o == Op::Serve
                    && match n {
                        "shared" => true,
                        "team" => label == "owner",
                        _ => false,
                    };
                assert_eq!(allowed(&pol, &who, n, o), expect, "{label} {n} {o:?}");
            }
        }
    }
}

#[test]
fn denial_codes_and_size() {
    let me = node(1);
    let pol = matrix_policy(&me);
    let big = 2 * 1024 * 1024;
    assert_eq!(
        pol.check(&Principal::Operator, &ns("shared"), Op::Write, big),
        Err(ContextError::Denied(DenyCode::Size))
    );
    assert_eq!(
        pol.check(&api(&[]), &ns("shared"), Op::Read, 0),
        Err(ContextError::Denied(DenyCode::Namespace))
    );
    assert_eq!(
        pol.check(&Principal::Peer(node(2)), &ns("local"), Op::Serve, 0),
        Err(ContextError::Denied(DenyCode::Remote))
    );
    // Closed default has 1 MiB cap too.
    let closed = ContextPolicy::closed(me);
    assert!(
        closed
            .check(&Principal::Operator, &ns("any"), Op::Write, 1024 * 1024)
            .is_ok()
    );
    assert!(
        closed
            .check(&Principal::Operator, &ns("any"), Op::Write, 1024 * 1024 + 1)
            .is_err()
    );
    assert!(
        closed
            .check(&api(&["any"]), &ns("any"), Op::Read, 0)
            .is_err()
    );
}

#[test]
fn policy_json_validation_and_bounds() {
    let me = node(1);
    let o = me.to_hex();
    let good = |extra: &str| {
        format!(
            r#"{{"namespaces":{{"a":{{"owners":["{o}"],"readers":"Owners","max_blob_bytes":1000,"max_total_bytes":100000,"default_ttl_ms":10,"max_ttl_ms":20,"replicate":"LocalOnly","require_anchor":true,"remote_inference":false{extra}}}}}}}"#
        )
    };
    assert!(ContextPolicy::from_json(good("").as_bytes(), me).is_ok());
    assert!(ContextPolicy::from_json(good(r#","bogus":1"#).as_bytes(), me).is_err());
    // default ttl above max ttl
    let bad_ttl = good("").replace(r#""default_ttl_ms":10"#, r#""default_ttl_ms":30"#);
    assert!(ContextPolicy::from_json(bad_ttl.as_bytes(), me).is_err());
    // duplicate namespace key
    let one = good("");
    let inner = one
        .strip_prefix(r#"{"namespaces":{"#)
        .and_then(|s| s.strip_suffix("}}"))
        .unwrap();
    let dup = format!(r#"{{"namespaces":{{{inner},{inner}}}}}"#);
    assert!(ContextPolicy::from_json(dup.as_bytes(), me).is_err());
    // reserved name, bad factor, oversize, deep nesting
    assert!(
        ContextPolicy::from_json(good("").replace("\"a\"", "\"_ctx\"").as_bytes(), me).is_err()
    );
    let bad_factor = good("").replace(r#""LocalOnly""#, r#"{"Mesh":{"factor":9}}"#);
    assert!(ContextPolicy::from_json(bad_factor.as_bytes(), me).is_err());
    assert!(ContextPolicy::from_json(&vec![b' '; 300_000], me).is_err());
    let deep = format!("{}{}", "[".repeat(5000), "]".repeat(5000));
    assert!(ContextPolicy::from_json(deep.as_bytes(), me).is_err());
    // 65 namespaces rejected
    let many: Vec<String> = (0..65)
        .map(|i| inner.replacen("\"a\"", &format!("\"n{i}\""), 1))
        .collect();
    let body = format!(r#"{{"namespaces":{{{}}}}}"#, many.join(","));
    assert!(ContextPolicy::from_json(body.as_bytes(), me).is_err());
}

#[test]
fn put_resolve_list_forget_roundtrip_and_hash_is_not_a_capability() {
    let me = node(1);
    let mut s = mem_store(1, matrix_policy(&me));
    let op = Principal::Operator;
    let body: Vec<u8> = (0..40_000u32).map(|i| (i % 251) as u8).collect();
    let (r, e) = s.put(&op, &ns("shared"), &body, meta(), me, 1_000).unwrap();
    assert_eq!(e.len, 40_000);
    // Same bytes dedupe within a namespace.
    let (r2, _) = s.put(&op, &ns("shared"), &body, meta(), me, 2_000).unwrap();
    assert_eq!(r, r2);
    let got = s.resolve(&op, &ns("shared"), &r, 1_500).unwrap();
    assert_eq!(got.bytes, body);
    assert!(got.anchored);
    assert_eq!(got.origin, Origin::Local);
    // Range forms.
    let b = ContextRef {
        id: r.id,
        range: Some(RefRange::Bytes { start: 10, end: 20 }),
    };
    assert_eq!(
        s.resolve(&op, &ns("shared"), &b, 1_500).unwrap().bytes,
        body[10..20]
    );
    let c = ContextRef {
        id: r.id,
        range: Some(RefRange::Chunk(1)),
    };
    assert_eq!(
        s.resolve(&op, &ns("shared"), &c, 1_500).unwrap().bytes,
        body[16384..32768]
    );
    let c2 = ContextRef {
        id: r.id,
        range: Some(RefRange::Chunk(3)),
    };
    assert!(s.resolve(&op, &ns("shared"), &c2, 1_500).is_err());
    // Hash known, but not in this namespace's catalog.
    assert_eq!(
        s.resolve(&op, &ns("team"), &r, 1_500),
        Err(ContextError::NotFound)
    );
    let apiu = api(&["apiread", "shared"]);
    assert_eq!(
        s.resolve(&apiu, &ns("apiread"), &r, 1_500),
        Err(ContextError::NotFound)
    );
    // Denied (not just NotFound) when the principal may not read at all.
    assert!(matches!(
        s.resolve(&api(&[]), &ns("shared"), &r, 1_500),
        Err(ContextError::Denied(_))
    ));
    // list: ordered, bounded.
    assert_eq!(s.list(&op, &ns("shared"), None, 10).unwrap().len(), 1);
    assert!(s.list(&op, &ns("shared"), None, 201).is_err());
    // Missing hash.
    let ghost = ContextRef {
        id: ContextId(Hash32::ZERO),
        range: None,
    };
    assert_eq!(
        s.resolve(&op, &ns("shared"), &ghost, 1),
        Err(ContextError::NotFound)
    );
    // TTL.
    assert_eq!(
        s.resolve(&op, &ns("shared"), &r, 1_000 + 604_800_001),
        Err(ContextError::Expired)
    );
    // Forget.
    assert!(s.forget(&op, &ns("shared"), &r.id, 3_000).unwrap());
    assert!(!s.forget(&op, &ns("shared"), &r.id, 3_000).unwrap());
    assert_eq!(
        s.resolve(&op, &ns("shared"), &r, 3_100),
        Err(ContextError::NotFound)
    );
    assert_eq!(s.stats().blobs, 0);
}

#[test]
fn limits_are_enforced() {
    let me = node(1);
    let mut s = mem_store(1, matrix_policy(&me));
    let op = Principal::Operator;
    // Over the store max_blob_bytes (4 MiB) but under the namespace cap is impossible;
    // over the namespace cap (1 MiB) is denied.
    let big = vec![1u8; 1024 * 1024 + 1];
    assert!(matches!(
        s.put(&op, &ns("shared"), &big, meta(), me, 1),
        Err(ContextError::Denied(DenyCode::Size))
    ));
    assert!(s.put(&op, &ns("shared"), b"", meta(), me, 1).is_err());
    let mut m = meta();
    m.media = "bad media!".into();
    assert!(s.put(&op, &ns("shared"), b"x", m, me, 1).is_err());
    let mut m = meta();
    m.name = Some("a\nb".into());
    assert!(s.put(&op, &ns("shared"), b"x", m, me, 1).is_err());
    // TTL is capped by policy.
    let mut m = meta();
    m.ttl_ms = Some(u64::MAX);
    let (_, e) = s.put(&op, &ns("shared"), b"ttl", m, me, 100).unwrap();
    assert_eq!(e.expires_ms, Some(100 + 604_800_000));
    // Total quota (per namespace) - small policy.
    let o = me.to_hex();
    let small = format!(
        r#"{{"namespaces":{{"q":{{"owners":["{o}"],"readers":"Owners","max_blob_bytes":100,"max_total_bytes":150,"default_ttl_ms":1000,"max_ttl_ms":1000,"replicate":"LocalOnly","require_anchor":true,"remote_inference":false}}}}}}"#
    );
    let mut s = mem_store(1, ContextPolicy::from_json(small.as_bytes(), me).unwrap());
    s.put(&op, &ns("q"), &[1u8; 100], meta(), me, 1).unwrap();
    assert!(matches!(
        s.put(&op, &ns("q"), &[2u8; 100], meta(), me, 1),
        Err(ContextError::Denied(DenyCode::Quota))
    ));
    // sweep: expiry.
    let rep = s.sweep(1_000_000);
    assert_eq!(rep.expired, 1);
    assert_eq!(rep.freed_bytes, 100);
    s.put(&op, &ns("q"), &[2u8; 100], meta(), me, 2_000_000)
        .unwrap();
}

#[test]
fn global_quota_rejects_when_full() {
    let me = node(1);
    let limits = ContextLimits {
        max_total_bytes: 250,
        ..ContextLimits::default()
    };
    let mut s = ContextStore::open(None, me, limits, ContextPolicy::closed(me), vdb()).unwrap();
    let op = Principal::Operator;
    s.put(&op, &ns("a"), &[1u8; 100], meta(), me, 10).unwrap();
    s.put(&op, &ns("a"), &[2u8; 100], meta(), me, 20).unwrap();
    assert!(s.put(&op, &ns("a"), &[3u8; 100], meta(), me, 30).is_err());
    assert_eq!(s.sweep(40).evicted, 0);
    assert_eq!(s.stats().bytes, 200);
}

#[test]
fn persistence_restart_and_tamper_detection() {
    let me = node(1);
    let dir = tempfile::tempdir().unwrap();
    let op = Principal::Operator;
    let body: Vec<u8> = (0..20_000u32).map(|i| (i % 199) as u8).collect();
    let (r, _) = {
        let mut s = open_dir(dir.path(), 1, matrix_policy(&me)).unwrap();
        let out = s.put(&op, &ns("shared"), &body, meta(), me, 5).unwrap();
        s.scribe_ingest(&op, &ns("shared"), draft("persisted segment", 7), me, 6)
            .unwrap();
        out
    };
    // Restart: everything is back and verified.
    {
        let mut s = open_dir(dir.path(), 1, matrix_policy(&me)).unwrap();
        assert_eq!(s.resolve(&op, &ns("shared"), &r, 10).unwrap().bytes, body);
        assert_eq!(s.segment_count(&ns("shared")), 1);
        assert!(s.audit_len() >= 3);
    }
    // Blob file on disk: flip one byte -> verification failure, never wrong bytes.
    let hex = r.id.0.to_hex();
    let path = dir
        .path()
        .join("blobs")
        .join(&hex[..2])
        .join(&hex[2..4])
        .join(&hex);
    let mut raw = std::fs::read(&path).unwrap();
    raw[100] ^= 1;
    std::fs::write(&path, &raw).unwrap();
    {
        let mut s = open_dir(dir.path(), 1, matrix_policy(&me)).unwrap();
        assert!(matches!(
            s.resolve(&op, &ns("shared"), &r, 10),
            Err(ContextError::Verification(_))
        ));
        // Truncated blob likewise; an absent blob is `Missing`, not an error about content.
        std::fs::write(&path, &raw[..50]).unwrap();
        assert!(matches!(
            s.resolve(&op, &ns("shared"), &r, 11),
            Err(ContextError::Verification(_))
        ));
        std::fs::remove_file(&path).unwrap();
        assert_eq!(
            s.resolve(&op, &ns("shared"), &r, 12),
            Err(ContextError::Missing(r.id))
        );
    }
    // Tamper a catalog log byte (mid-log): replay refuses to open.
    let cat = dir.path().join("catalog.log");
    let mut log = std::fs::read(&cat).unwrap();
    log[20] ^= 0xff;
    std::fs::write(&cat, &log).unwrap();
    assert!(matches!(
        open_dir(dir.path(), 1, matrix_policy(&me)),
        Err(ContextError::Corrupt(_))
    ));
}

#[test]
fn torn_tail_is_truncated_but_midlog_audit_tamper_is_corrupt() {
    let me = node(1);
    let dir = tempfile::tempdir().unwrap();
    let op = Principal::Operator;
    {
        let mut s = open_dir(dir.path(), 1, matrix_policy(&me)).unwrap();
        s.put(&op, &ns("shared"), b"one", meta(), me, 1).unwrap();
        s.put(&op, &ns("shared"), b"two", meta(), me, 2).unwrap();
    }
    let cat = dir.path().join("catalog.log");
    let full = std::fs::read(&cat).unwrap();
    std::fs::write(&cat, &full[..full.len() - 5]).unwrap();
    let s = open_dir(dir.path(), 1, matrix_policy(&me)).unwrap();
    assert_eq!(s.list(&op, &ns("shared"), None, 10).unwrap().len(), 1);
    drop(s);
    // Audit log: rewrite one event's payload but keep its frame checksum valid ->
    // chain check fails on open.
    let aud = dir.path().join("audit.log");
    let mut raw = std::fs::read(&aud).unwrap();
    let n = raw.len();
    raw[n / 3] ^= 0x01;
    std::fs::write(&aud, &raw).unwrap();
    assert!(open_dir(dir.path(), 1, matrix_policy(&me)).is_err());
}

#[cfg(unix)]
#[test]
fn files_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let me = node(1);
    let dir = tempfile::tempdir().unwrap();
    let mut s = open_dir(dir.path(), 1, matrix_policy(&me)).unwrap();
    let (r, _) = s
        .put(
            &Principal::Operator,
            &ns("shared"),
            b"private",
            meta(),
            me,
            1,
        )
        .unwrap();
    let hex = r.id.0.to_hex();
    let path = dir
        .path()
        .join("blobs")
        .join(&hex[..2])
        .join(&hex[2..4])
        .join(&hex);
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&path), 0o600);
    assert_eq!(mode(path.parent().unwrap()), 0o700);
    assert_eq!(mode(&dir.path().join("catalog.log")), 0o600);
    assert_eq!(mode(&dir.path().join("audit.log")), 0o600);
}

#[test]
fn denied_operations_are_audited_and_do_not_leak() {
    let me = node(1);
    let mut s = mem_store(1, matrix_policy(&me));
    let before = s.audit_len();
    let a = api(&[]);
    assert!(s.put(&a, &ns("shared"), b"x", meta(), me, 1).is_err());
    assert!(
        s.resolve(
            &a,
            &ns("shared"),
            &ContextRef {
                id: ContextId(Hash32::ZERO),
                range: None
            },
            2
        )
        .is_err()
    );
    assert!(
        s.forget(&a, &ns("shared"), &ContextId(Hash32::ZERO), 3)
            .is_err()
    );
    let tail = s.audit_tail(10);
    assert_eq!(s.audit_len(), before + 3);
    assert!(
        tail.iter()
            .all(|e| matches!(e.kind, AuditKind::Deny { .. }))
    );
    assert!(tail.iter().all(|e| e.principal == "api"));
    verify_chain(s.audit_tail(1000).as_slice()).unwrap();
}

#[test]
fn agents_cannot_touch_ctx_or_other_namespaces() {
    assert!(NamespaceName::parse("_ctx").is_err());
    let me = node(1);
    let mut s = mem_store(1, matrix_policy(&me));
    let g = agent(&["shared"], &["team"]);
    assert!(s.put(&g, &ns("team"), b"agent data", meta(), me, 1).is_ok());
    assert!(matches!(
        s.put(&g, &ns("shared"), b"nope", meta(), me, 1),
        Err(ContextError::Denied(_))
    ));
    assert!(matches!(
        s.list(&g, &ns("team"), None, 5),
        Err(ContextError::Denied(_))
    ));
}

#[test]
fn audit_event_rewritten_with_valid_frame_checksum_breaks_chain_on_open() {
    let me = node(1);
    let dir = tempfile::tempdir().unwrap();
    {
        let mut s = open_dir(dir.path(), 1, matrix_policy(&me)).unwrap();
        for i in 0..3u8 {
            s.put(
                &Principal::Operator,
                &ns("shared"),
                &[i + 1; 10],
                meta(),
                me,
                1,
            )
            .unwrap();
        }
    }
    let aud = dir.path().join("audit.log");
    let frames = util::read_frames(&aud, 1 << 20, 1000).unwrap();
    assert_eq!(frames.len(), 3);
    let mut ev: AuditEvent = serde_json::from_slice(&frames[1]).unwrap();
    ev.at_ms += 1; // history rewrite, valid framing
    std::fs::remove_file(&aud).unwrap();
    let mut f = util::open_log_append(&aud).unwrap();
    for (i, frame) in frames.iter().enumerate() {
        let bytes = if i == 1 {
            serde_json::to_vec(&ev).unwrap()
        } else {
            frame.clone()
        };
        util::append_frame(&mut f, &bytes).unwrap();
    }
    drop(f);
    assert!(matches!(
        open_dir(dir.path(), 1, matrix_policy(&me)),
        Err(ContextError::Corrupt(_))
    ));
}
