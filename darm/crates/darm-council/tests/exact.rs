//! Arithmetic is computed; everything else is left alone.

use darm_council::exact::solve;

fn value(question: &str) -> Option<String> {
    solve(question).map(|v| v.to_string())
}

#[test]
fn sums_are_exact() {
    for (question, expected) in [
        ("What is 33 + 48?", "81"),
        ("what is 9 times 8", "72"),
        ("Calculate (2 + 3) * 4 - 6 / 4.", "18.5"),
        ("What is 1,000 minus 458?", "542"),
        ("What is 15% of 80?", "12"),
        ("What is 12 squared?", "144"),
        ("What is 2 ^ 3 ^ 2?", "512"),
        ("what is -3 ^ 2 + 1", "-8"),
        ("0.1 + 0.2 =", "0.3"),
        ("What is 10 divided by 3?", "10/3 (about 3.333333)"),
        ("What is 2 / 3?", "2/3 (about 0.666667)"),
        (
            "What is 0 - 29999999 / 30000000?",
            "-29999999/30000000 (about -1.000000)",
        ),
        ("20 divided by 10% of 50", "4"),
        ("100 / 50% of 10", "20"),
        ("What is 20 divided by 25 percent of 8?", "10"),
        ("What is 100 - 10% of 50 + 3?", "98"),
        ("What is 10% of 50% of 80?", "4"),
        ("What is 10% of 2 ^ 3?", "0.8"),
        (
            "What is 12345678901 x 98765432109?",
            "1219326311336229232209",
        ),
    ] {
        assert_eq!(value(question).as_deref(), Some(expected), "{question}");
    }
}

#[test]
fn anything_doubtful_is_left_to_the_models() {
    for question in [
        "What is 9/11?",
        "What is 24/7?",
        "What is 2024-12-30?",
        "What is 555-1234?",
        "What is 42?",
        "What is 1 / 0?",
        "What is 2 ^ 1000?",
        "What is 5 + apples?",
        "What is 5 + ?",
        "What is 5 % 3?",
        "What is 5 \u{1} 3?",
        "What is (5 + 3?",
        "What is 5 + 3)?",
        "What is 1,00 + 1?",
        "What is 99999999999999999999 * 99999999999999999999 * 99999999999999999999?",
        "Who was king in 1066 + why?",
        "",
    ] {
        assert_eq!(value(question), None, "{question}");
    }
    let nested = format!("{}1{}", "(".repeat(5_000), ")".repeat(5_000));
    assert_eq!(value(&nested), None);
}

#[test]
fn a_models_answer_is_checked_by_its_last_number() {
    let truth = solve("What is 33 + 48?").unwrap();
    for right in ["81", "33 + 48 = 81.", "The sum is **81**", "81.0"] {
        assert!(truth.agrees(right), "{right}");
    }
    for wrong in ["131", "-81", "181", "81.5", "eighty", "81, or maybe 82", ""] {
        assert!(!truth.agrees(wrong), "{wrong}");
    }
    let below = solve("What is 3 - 10?").unwrap();
    assert!(below.agrees("The answer is -7") && !below.agrees("7"));
    assert!(solve("What is 1000 * 5?").unwrap().agrees("It is 5,000"));
}
