//! The child directory and the converter hand-off, without a real model.

use darm_child::library::{Library, Source};
use darm_child::staging::stage;
use darm_council::children::Child;
use darm_council::roster::Rank;
use std::path::Path;

fn child(name: &str) -> Child {
    Child {
        name: name.into(),
        rank: Rank::Reflex,
        group: vec!["code".into()],
        sha256: String::new(),
        chat_template: false,
        repeat_penalty_milli: Some(1_150),
    }
}

fn write(dir: &Path, name: &str, text: &str) {
    std::fs::write(dir.join(name), text).unwrap();
}

/// A minimal well-formed model directory.
fn model() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "config.json", r#"{"model_type":"llama"}"#);
    write(
        dir.path(),
        "tokenizer_config.json",
        r#"{"eos_token":"</s>"}"#,
    );
    write(dir.path(), "model.safetensors", "weights");
    dir
}

#[test]
fn a_child_is_added_verified_served_from_its_own_file_and_removed() {
    let dir = tempfile::tempdir().unwrap();
    let gguf = dir.path().join("in.gguf");
    std::fs::write(&gguf, b"GGUF rest").unwrap();
    let home = dir.path().join("children");
    let mut library = Library::open(&home).unwrap();
    library
        .add(
            child("tiny"),
            &Source::Gguf(gguf.clone()),
            Some("{{ messages }}"),
        )
        .unwrap();

    let mut reopened = Library::open(&home).unwrap();
    reopened.verify().unwrap();
    let preset = reopened.preset(None, 4);
    assert!(
        preset.starts_with("[tiny]\n"),
        "no keys before the first section"
    );
    assert!(preset.contains("[tiny]") && preset.contains("models/tiny.gguf"));
    assert!(preset.contains("repeat-penalty = 1.150") && preset.contains("tiny.jinja"));

    let command = reopened.server(Path::new("llama-server"), 1, None).unwrap();
    let args: Vec<_> = command.get_args().filter_map(|a| a.to_str()).collect();
    assert!(
        args.windows(2).any(|a| a == ["--cache-ram", "0"]),
        "past prompts must not pile up in memory"
    );
    assert!(
        args.windows(2).any(|a| a == ["-b", "128"]),
        "a model must be stoppable while it reads a long prompt"
    );

    let again = reopened.add(child("tiny"), &Source::Gguf(gguf.clone()), None);
    assert!(again.is_err(), "names are unique");
    std::fs::write(
        home.canonicalize().unwrap().join("models/tiny.gguf"),
        b"GGUF evil",
    )
    .unwrap();
    assert!(reopened.verify().is_err());
    assert!(reopened.server(Path::new("llama-server"), 1, None).is_err());

    reopened.remove("tiny").unwrap();
    assert!(!home.join("models/tiny.gguf").exists());
}

#[test]
fn bad_names_checksums_and_files_leave_nothing_behind() {
    let dir = tempfile::tempdir().unwrap();
    let gguf = dir.path().join("in.gguf");
    std::fs::write(&gguf, b"GGUF rest").unwrap();
    let text = dir.path().join("in.txt");
    std::fs::write(&text, b"not a model").unwrap();
    let home = dir.path().join("children");
    let mut library = Library::open(&home).unwrap();
    assert!(
        library
            .add(child("../../evil"), &Source::Gguf(gguf.clone()), None)
            .is_err()
    );
    let wrong = Child {
        sha256: "b".repeat(64),
        ..child("tiny")
    };
    assert!(library.add(wrong, &Source::Gguf(gguf), None).is_err());
    assert!(
        library
            .add(child("tiny"), &Source::Gguf(text), None)
            .is_err()
    );
    assert_eq!(std::fs::read_dir(home.join("models")).unwrap().count(), 0);
    assert!(library.manifest.children.is_empty());
}

#[test]
fn only_data_files_reach_the_converter() {
    let source = model();
    write(source.path(), "modeling_evil.py", "import os");
    write(source.path(), "pytorch_model.bin", "pickle");
    let out = tempfile::tempdir().unwrap();
    stage(source.path(), out.path()).unwrap();
    let mut names: Vec<String> = std::fs::read_dir(out.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(
        names,
        ["config.json", "model.safetensors", "tokenizer_config.json"]
    );
}

#[test]
fn models_that_ask_for_code_or_outside_files_are_refused() {
    let refused = |change: &dyn Fn(&Path)| {
        let source = model();
        change(source.path());
        let out = tempfile::tempdir().unwrap();
        stage(source.path(), out.path()).is_err()
    };
    assert!(!refused(&|_| {}));
    assert!(refused(&|d| write(
        d,
        "tokenizer_config.json",
        r#"{"auto_map":{"AutoTokenizer":["evil/repo--tok.Tok",null]}}"#
    )));
    assert!(refused(&|d| write(
        d,
        "model.safetensors.index.json",
        r#"{"weight_map":{"a":"../../secret.safetensors"}}"#
    )));
    assert!(refused(&|d| std::fs::remove_file(
        d.join("model.safetensors")
    )
    .unwrap()));
    #[cfg(unix)]
    assert!(refused(&|d| {
        std::os::unix::fs::symlink("/etc/passwd", d.join("tokenizer.json")).unwrap();
    }));
}

#[test]
fn arranging_moves_children_and_places_mesh_models() {
    use darm_council::children::{Placement, Startup};
    let dir = tempfile::tempdir().unwrap();
    let gguf = dir.path().join("in.gguf");
    std::fs::write(&gguf, b"GGUF rest").unwrap();
    let home = dir.path().join("children");
    let mut library = Library::open(&home).unwrap();
    library
        .add(child("tiny"), &Source::Gguf(gguf), None)
        .unwrap();
    let seat = |model: &str, rank, group: &str| Placement {
        model: model.into(),
        rank,
        group: vec![group.into()],
    };
    let seats = vec![
        seat("tiny", Rank::Deliberative, "math"),
        seat("org/Big-70B:Q4", Rank::Consolidator, "judges"),
    ];
    library.arrange(seats, Startup::default()).unwrap();
    let saved = Library::open(&home).unwrap().manifest;
    assert_eq!(saved.children[0].sha256.len(), 64, "the checksum is kept");
    let (rank, group) = saved.place("tiny").unwrap();
    assert_eq!((rank, group[0].as_str()), (Rank::Deliberative, "math"));
    assert_eq!(saved.place("org/Big-70B:Q4").unwrap().0, Rank::Consolidator);
    let bad = vec![seat("x", Rank::Reflex, "../up")];
    assert!(library.arrange(bad, Startup::default()).is_err());
    assert_eq!(library.manifest, saved, "a refused change changes nothing");
}

#[test]
fn the_highest_rank_has_the_cores_to_itself() {
    let dir = tempfile::tempdir().unwrap();
    let gguf = dir.path().join("in.gguf");
    std::fs::write(&gguf, b"GGUF rest").unwrap();
    let mut library = Library::open(&dir.path().join("children")).unwrap();
    let mut add = |name: &str, rank| {
        let new = Child {
            rank,
            ..child(name)
        };
        library.add(new, &Source::Gguf(gguf.clone()), None).unwrap();
    };
    add("a", Rank::Reflex);
    add("b", Rank::Deliberative);
    let threads = |preset: &str| -> Vec<String> {
        let lines = preset.lines().filter_map(|l| l.strip_prefix("threads = "));
        lines.map(str::to_string).collect()
    };
    add("c", Rank::Consolidator);
    assert_eq!(threads(&library.preset(None, 4)), ["2", "2", "4"]);
    assert_eq!(threads(&library.preset(None, 1)), ["1", "1", "1"]);
    assert_eq!(threads(&library.preset(Some(3), 4)), ["3", "3", "3"]);
}
