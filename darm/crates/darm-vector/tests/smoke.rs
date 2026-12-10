use darm_vector::{CollectionPath, VectorDb, VectorError, VectorLimits};

#[test]
fn skeleton_compiles_and_fails_closed() {
    let path = CollectionPath::parse("mem/default").expect("valid path");
    assert_eq!(path.depth(), 2);
    assert!(CollectionPath::parse("../x").is_err());
    assert!(CollectionPath::parse("a//b").is_err());
    let clamped = VectorLimits {
        max_dim: u32::MAX,
        ..VectorLimits::default()
    }
    .clamped();
    assert_eq!(clamped.max_dim, VectorLimits::HARD.max_dim);
    assert!(matches!(
        VectorDb::open(None, VectorLimits::default()),
        Err(VectorError::Unimplemented(_))
    ));
}
