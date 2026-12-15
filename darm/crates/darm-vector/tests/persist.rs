//! Persistence: replay, torn tails, corruption, compaction, modes, locking.
mod common;
use common::*;
use darm_vector::*;
use std::fs;
use std::path::PathBuf;

fn dir() -> tempfile::TempDir {
    tempfile::tempdir().expect("tempdir")
}

fn open(d: &std::path::Path) -> VectorDb {
    VectorDb::open(Some(d.to_path_buf()), VectorLimits::default()).expect("open")
}

fn populate(db: &mut VectorDb, n: usize) {
    let mut s = spec(vec![dense("text", 4, vec![2, 4])]);
    s.default_attrs.insert("src".into(), "t".into());
    db.create_collection(&path("a"), s).unwrap();
    db.create_collection(&path("a/b"), spec(vec![sparse("lex", 50)]))
        .unwrap();
    let mut rng = Rng(77);
    for i in 0..n {
        db.upsert(&path("a"), dense_rec(&format!("k{i:03}"), rng.vec(4)))
            .unwrap();
    }
    db.upsert(
        &path("a/b"),
        rec(
            "s",
            vec![(
                "lex",
                VectorValue::Sparse {
                    indices: vec![4],
                    values: vec![2.0],
                },
            )],
        ),
    )
    .unwrap();
    db.remove(&path("a"), "k001").unwrap();
    db.upsert(&path("a"), dense_rec("k002", vec![9.0, 9.0, 9.0, 9.0]))
        .unwrap();
}

fn log_path(d: &std::path::Path) -> PathBuf {
    d.join("vector.log")
}

#[test]
fn restart_and_compact_keep_the_commitment() {
    let d = dir();
    let (before, stats) = {
        let mut db = open(d.path());
        populate(&mut db, 20);
        db.sync().unwrap();
        (db.commitment(&path("a")).unwrap(), db.stats())
    };
    let mut db = open(d.path());
    assert_eq!(db.commitment(&path("a")).unwrap(), before);
    assert_eq!(db.stats(), stats);
    let size_before = fs::metadata(log_path(d.path())).unwrap().len();
    db.compact().unwrap();
    assert_eq!(db.commitment(&path("a")).unwrap(), before);
    let size_after = fs::metadata(log_path(d.path())).unwrap().len();
    assert!(
        size_after < size_before,
        "compaction dropped dead frames: {size_before} -> {size_after}"
    );
    // still writable after compaction, and survives another restart
    db.upsert(&path("a"), dense_rec("post", vec![1.0, 2.0, 3.0, 4.0]))
        .unwrap();
    let with_post = db.commitment(&path("a")).unwrap();
    drop(db);
    let db = open(d.path());
    assert_eq!(db.commitment(&path("a")).unwrap(), with_post);
    assert!(db.get(&path("a"), "post").unwrap().is_some());
    assert!(db.get(&path("a"), "k001").unwrap().is_none());
    // search works on the reopened store
    let q = dense_query(Scope::Exact(path("a")), vec![9.0, 9.0, 9.0, 9.0], 1);
    assert_eq!(db.search(&q).unwrap()[0].key, "k002");
}

#[test]
fn torn_tail_is_truncated_at_every_cut_point() {
    let d = dir();
    {
        let mut db = open(d.path());
        populate(&mut db, 6);
        db.sync().unwrap();
    }
    let full = fs::read(log_path(d.path())).unwrap();
    // Walk every possible truncation of the final frames: replay must either
    // succeed (torn tail dropped) or, never, silently skip a middle frame.
    let (mut ok_cuts, mut last_len) = (0usize, 0u64);
    for cut in (full.len().saturating_sub(400)..=full.len()).rev() {
        let d2 = dir();
        fs::write(log_path(d2.path()), &full[..cut]).unwrap();
        let db = VectorDb::open(Some(d2.path().to_path_buf()), VectorLimits::default());
        let db = db.unwrap_or_else(|e| panic!("cut {cut}: {e}"));
        ok_cuts += 1;
        // file was truncated to a frame boundary; reopening is stable
        let len = fs::metadata(log_path(d2.path())).unwrap().len();
        assert!(len as usize <= cut);
        let commit = db.commitment(&path("a")).unwrap();
        drop(db);
        let again = open(d2.path());
        assert_eq!(again.commitment(&path("a")).unwrap(), commit);
        last_len = len;
    }
    assert!(ok_cuts > 100 && last_len > 0);
    // the untouched file has the full state
    let db = open(d.path());
    assert!(db.get(&path("a"), "k002").unwrap().is_some());
}

#[test]
fn mid_log_corruption_fails_closed() {
    let d = dir();
    {
        let mut db = open(d.path());
        populate(&mut db, 10);
        db.sync().unwrap();
    }
    let full = fs::read(log_path(d.path())).unwrap();
    let mut flipped = 0;
    // flip one byte at many positions in the first 70% (never the tail frame)
    for pos in (12..full.len() * 7 / 10).step_by(7) {
        let mut bytes = full.clone();
        bytes[pos] ^= 0x40;
        let d2 = dir();
        fs::write(log_path(d2.path()), &bytes).unwrap();
        match VectorDb::open(Some(d2.path().to_path_buf()), VectorLimits::default()) {
            Err(VectorError::Corrupt(_)) => flipped += 1,
            Err(other) => panic!("pos {pos}: unexpected {other:?}"),
            Ok(_) => panic!("pos {pos}: corruption was accepted"),
        }
    }
    assert!(flipped > 20);
    // bad magic and newer version
    let mut bytes = full.clone();
    bytes[0] = b'X';
    let d2 = dir();
    fs::write(log_path(d2.path()), &bytes).unwrap();
    assert!(matches!(
        VectorDb::open(Some(d2.path().to_path_buf()), VectorLimits::default()),
        Err(VectorError::Corrupt(_))
    ));
    let mut bytes = full.clone();
    bytes[11] = 9;
    let d2 = dir();
    fs::write(log_path(d2.path()), &bytes).unwrap();
    let r = VectorDb::open(Some(d2.path().to_path_buf()), VectorLimits::default());
    assert!(matches!(r, Err(VectorError::Corrupt(ref m)) if m.contains("version")));
    assert_eq!(
        fs::read(log_path(d2.path())).unwrap(),
        bytes,
        "newer version: file untouched"
    );
}

#[test]
fn replay_revalidates_even_with_valid_checksums() {
    // Build a log by hand whose frames are checksummed but semantically wrong.
    let d = dir();
    {
        let mut db = open(d.path());
        populate(&mut db, 3);
        db.sync().unwrap();
    }
    let bytes = fs::read(log_path(d.path())).unwrap();
    // Reopen with a smaller dimension limit: replay must fail closed, not load.
    let d2 = dir();
    fs::write(log_path(d2.path()), &bytes).unwrap();
    let r = VectorDb::open(
        Some(d2.path().to_path_buf()),
        VectorLimits {
            max_dim: 2,
            ..VectorLimits::default()
        },
    );
    assert!(matches!(r, Err(VectorError::Corrupt(_))));
}

#[test]
fn drop_collection_and_remove_persist() {
    let d = dir();
    {
        let mut db = open(d.path());
        populate(&mut db, 5);
        assert_eq!(db.drop_collection(&path("a/b")).unwrap(), 1);
        db.sync().unwrap();
    }
    let db = open(d.path());
    assert_eq!(db.collections(), vec![path("a")]);
    assert!(db.get(&path("a"), "k001").unwrap().is_none());
}

#[cfg(unix)]
#[test]
fn file_and_dir_modes_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let d = dir();
    let sub = d.path().join("vec");
    {
        let mut db = open(&sub);
        populate(&mut db, 2);
        db.compact().unwrap();
    }
    let mode = |p: &std::path::Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&sub), 0o700);
    assert_eq!(mode(&sub.join("vector.log")), 0o600);
    assert_eq!(mode(&sub.join("vector.lock")), 0o600);
    // a pre-existing wide directory is tightened
    fs::set_permissions(&sub, fs::Permissions::from_mode(0o755)).unwrap();
    drop(open(&sub));
    assert_eq!(mode(&sub), 0o700);
}

#[test]
fn second_open_of_the_same_dir_is_refused() {
    let d = dir();
    let first = open(d.path());
    let second = VectorDb::open(Some(d.path().to_path_buf()), VectorLimits::default());
    assert!(matches!(second, Err(VectorError::Io(_))));
    drop(first);
    assert!(VectorDb::open(Some(d.path().to_path_buf()), VectorLimits::default()).is_ok());
}

#[test]
fn failed_validation_never_reaches_the_log() {
    let d = dir();
    let mut db = open(d.path());
    populate(&mut db, 2);
    let before = fs::metadata(log_path(d.path())).unwrap().len();
    assert!(
        db.upsert(&path("a"), dense_rec("bad", vec![f32::NAN, 0.0, 0.0, 0.0]))
            .is_err()
    );
    assert!(
        db.upsert(&path("zz"), dense_rec("x", vec![0.0; 4]))
            .is_err()
    );
    assert!(db.create_collection(&path("q/r"), spec(vec![])).is_err());
    assert_eq!(fs::metadata(log_path(d.path())).unwrap().len(), before);
}

#[test]
fn empty_and_short_files_open_cleanly() {
    let d = dir();
    fs::write(log_path(d.path()), b"DARM").unwrap();
    let mut db = open(d.path());
    populate(&mut db, 1);
    drop(db);
    let d2 = dir();
    fs::write(log_path(d2.path()), b"XXXX").unwrap();
    assert!(VectorDb::open(Some(d2.path().to_path_buf()), VectorLimits::default()).is_err());
}

#[cfg(unix)]
#[test]
fn foreign_directories_keep_their_mode_and_symlinked_logs_are_refused() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |p: &std::path::Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;

    // A populated directory that is not a store is not chmod-ed (opening a
    // shared data directory must not change its permissions).
    let d = dir();
    let shared = d.path().join("shared");
    fs::create_dir(&shared).unwrap();
    fs::write(shared.join("other.txt"), b"not ours").unwrap();
    fs::set_permissions(&shared, fs::Permissions::from_mode(0o755)).unwrap();
    drop(open(&shared));
    assert_eq!(mode(&shared), 0o755);
    assert_eq!(mode(&shared.join("vector.log")), 0o600);

    // A planted symlink for the log or the lock is refused, never followed.
    for name in ["vector.log", "vector.lock"] {
        let d = dir();
        let target = d.path().join("elsewhere");
        fs::write(&target, b"victim").unwrap();
        let store = d.path().join("store");
        fs::create_dir(&store).unwrap();
        std::os::unix::fs::symlink(&target, store.join(name)).unwrap();
        let r = VectorDb::open(Some(store.clone()), VectorLimits::default());
        assert!(matches!(r, Err(VectorError::Io(_))), "{name}");
        assert_eq!(fs::read(&target).unwrap(), b"victim");
    }
}
