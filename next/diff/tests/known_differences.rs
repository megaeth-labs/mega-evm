//! The accepted-difference logic of the gates: only exactly the listed difference passes; an
//! unlisted difference, a mismatching value or frame and a stale entry all fail.

use mega_evm2_diff::gate::{
    AUTH_PREFLIGHT_READS, DELEGATE_REFUSAL, DEPOSIT_HISTORY, DUP_STACK_LABEL, HALTED_FIRST_FRAME,
    HINT_PRICE, INVALID_IMMEDIATE_LABEL, KEYLESS_VALUE_NONCE, Known, LIMIT_EXCEEDED,
    MEMORY_LIMIT_LABEL, MODEXP_FORMULA_PRICE, MST_PACKING_BUDGETS, ONCE_PER_BLOCK_RESOLUTION,
    ORACLE_READ_BEFORE_CHARGE, REFUSAL_COSTS_NOTHING, RESERVOIR_GIVE_BACK, STOPPED_PRECOMPILE,
    SYSTEM_CONTRACT_DEPLOYMENT, VOLATILE_DATA_ACCESS_DISABLED, Verdict, classify, compared_frames,
    delegate_refusal_outcome, known_classes, known_differences, known_replay_differences,
};
use serde_json::{Value, json};

/// No frames on either side.
const NO_FRAMES: (&Value, &Value) = (&Value::Null, &Value::Null);

/// No accepted class.
const NO_CLASS: &[String] = &[];

fn known() -> Vec<Known> {
    vec![Known {
        scenario: "s".into(),
        field: "halt".into(),
        reference: "StackOverflow".into(),
        candidate: "StackUnderflow".into(),
    }]
}

fn outcome(halt: &str) -> Value {
    json!({"status": "halt", "halt": halt, "gas_used": 1})
}

#[test]
fn test_listed_difference_is_known() {
    let (r, c) = (outcome("StackOverflow"), outcome("StackUnderflow"));
    assert_eq!(
        classify(&known(), NO_CLASS, "s", vec!["halt".into()], &r, &c, NO_FRAMES),
        Verdict::Known
    );
}

#[test]
fn test_listed_scenario_with_another_field_differs() {
    let (r, c) = (outcome("StackOverflow"), outcome("StackUnderflow"));
    let verdict = classify(
        &known(),
        NO_CLASS,
        "s",
        vec!["halt".into(), "gas_used".into()],
        &r,
        &c,
        NO_FRAMES,
    );
    assert_eq!(verdict, Verdict::Differ(vec!["gas_used".into()]));
}

#[test]
fn test_listed_field_with_other_values_differs() {
    let (r, c) = (outcome("StackOverflow"), outcome("InvalidJump"));
    assert!(matches!(
        classify(&known(), NO_CLASS, "s", vec!["halt".into()], &r, &c, NO_FRAMES),
        Verdict::Differ(_)
    ));
    let (r, c) = (outcome("OutOfGas"), outcome("StackUnderflow"));
    assert!(matches!(
        classify(&known(), NO_CLASS, "s", vec!["halt".into()], &r, &c, NO_FRAMES),
        Verdict::Differ(_)
    ));
}

#[test]
fn test_listed_entry_that_no_longer_differs_is_stale() {
    let (r, c) = (outcome("StackUnderflow"), outcome("StackUnderflow"));
    assert!(
        matches!(classify(&known(), NO_CLASS, "s", vec![], &r, &c, NO_FRAMES), Verdict::Differ(d) if d[0].contains("stale"))
    );
}

#[test]
fn test_unlisted_scenario_differs_or_matches() {
    let (r, c) = (outcome("StackOverflow"), outcome("StackUnderflow"));
    assert_eq!(
        classify(&known(), NO_CLASS, "other", vec!["halt".into()], &r, &c, NO_FRAMES),
        Verdict::Differ(vec!["halt".into()])
    );
    assert_eq!(classify(&known(), NO_CLASS, "other", vec![], &r, &r, NO_FRAMES), Verdict::Match);
}

/// A halted level-0 call frame, as the inspector records it.
fn halted_call(gas_limit: u64) -> Value {
    json!([{"kind": "Call", "level": 0, "gas_limit": gas_limit, "reservoir": 0, "value": "1",
            "status": "halt", "output": "0x", "gas_left": 0, "reservoir_left": 0}])
}

fn frames_known() -> Vec<Known> {
    vec![Known {
        scenario: "s".into(),
        field: "frames".into(),
        reference: "[]".into(),
        candidate: r#"[{"kind": "Call", "level": 0, "gas_limit": 100, "reservoir": 0,
            "value": "1", "status": "halt"}]"#
            .into(),
    }]
}

#[test]
fn test_listed_frames_are_known() {
    let (o, none, call) = (outcome("OutOfGas"), json!([]), halted_call(100));
    let d = vec!["frame count 0 vs 1".into()];
    assert_eq!(classify(&frames_known(), NO_CLASS, "s", d, &o, &o, (&none, &call)), Verdict::Known);
}

#[test]
fn test_listed_frames_with_another_frame_differ() {
    let (o, none) = (outcome("OutOfGas"), json!([]));
    let d = || vec!["frame count 0 vs 1".to_string()];
    let other = halted_call(101);
    assert!(matches!(
        classify(&frames_known(), NO_CLASS, "s", d(), &o, &o, (&none, &other)),
        Verdict::Differ(d) if d[0].contains("did not occur as listed")
    ));
    // The same frame on the reference side is not the listed case either.
    let call = halted_call(100);
    assert!(matches!(
        classify(&frames_known(), NO_CLASS, "s", d(), &o, &o, (&call, &none)),
        Verdict::Differ(_)
    ));
}

#[test]
fn test_listed_frames_with_a_field_difference_differ() {
    let (o, none, call) = (outcome("OutOfGas"), json!([]), halted_call(100));
    let d = vec!["frame count 0 vs 1".into(), "gas_used".into()];
    assert_eq!(
        classify(&frames_known(), NO_CLASS, "s", d, &o, &o, (&none, &call)),
        Verdict::Differ(vec!["gas_used".into()])
    );
}

#[test]
fn test_listed_frames_that_no_longer_differ_are_stale() {
    let (o, call) = (outcome("OutOfGas"), halted_call(100));
    assert!(matches!(
        classify(&frames_known(), NO_CLASS, "s", vec![], &o, &o, (&call, &call)),
        Verdict::Differ(d) if d[0].contains("stale")
    ));
}

#[test]
fn test_compared_frames_keep_what_the_comparison_reads() {
    let cut = compared_frames(&halted_call(100)).unwrap();
    assert_eq!(
        cut,
        json!([{"kind": "Call", "level": 0, "gas_limit": 100, "reservoir": 0, "value": "1",
                "status": "halt"}])
    );
    assert_eq!(compared_frames(&Value::Null), None);
}

/// The class the replay entries of the file state.
const HALTED_FIRST_FRAME_ENTRY: &str =
    "frame count 0 vs 1, halted level-0 frame in the runtime gas phase";

#[test]
fn test_known_differences_file_lists_exactly_its_entries() {
    let k = known_differences();
    let listed: Vec<_> = k
        .iter()
        .filter(|k| !k.scenario.starts_with("port_"))
        .map(|k| {
            (k.scenario.as_str(), k.field.as_str(), k.reference.as_str(), k.candidate.as_str())
        })
        .collect();
    let label = ("OpcodeNotFound", "InvalidImmediateEncoding");
    assert_eq!(
        listed,
        [
            ("p6_dupn", "halt", "StackOverflow", "StackUnderflow"),
            ("p6_dupn_invalid_immediate", "halt", label.0, label.1),
            ("p6_swapn_invalid_immediate", "halt", label.0, label.1),
            ("p6_swapn_invalid_immediate_7f", "halt", label.0, label.1),
            ("p6_exchange_invalid_immediate", "halt", label.0, label.1),
        ]
    );
    // The cases the ported tests found where both sides refuse the transaction before it runs and
    // only the error name differs, each by its two pinned records (the owner's rule for label-only
    // differences).
    let pending: Vec<_> = k
        .iter()
        .filter(|k| k.scenario.starts_with("port_"))
        .map(|k| (k.scenario.as_str(), k.field.as_str()))
        .collect();
    assert_eq!(
        pending,
        [
            ("port_valid_calldata_cap_3124766", "record"),
            ("port_valid_body_data_limit_3124812", "record"),
            ("port_valid_body_data_limit_3124813", "record"),
            ("port_valid_auth_list_25587", "record"),
            ("port_valid_auth_list_25588", "record"),
        ]
    );
    assert_eq!(
        known_classes(),
        [
            DUP_STACK_LABEL,
            INVALID_IMMEDIATE_LABEL,
            MEMORY_LIMIT_LABEL,
            HALTED_FIRST_FRAME,
            AUTH_PREFLIGHT_READS,
            MODEXP_FORMULA_PRICE,
            RESERVOIR_GIVE_BACK,
            DEPOSIT_HISTORY,
            ORACLE_READ_BEFORE_CHARGE,
            REFUSAL_COSTS_NOTHING,
            MST_PACKING_BUDGETS,
            SYSTEM_CONTRACT_DEPLOYMENT,
            ONCE_PER_BLOCK_RESOLUTION,
            DELEGATE_REFUSAL,
            HINT_PRICE,
            KEYLESS_VALUE_NONCE,
            STOPPED_PRECOMPILE,
        ]
    );
    let text = include_str!("../known-differences.toml");
    assert_eq!(text.matches(HALTED_FIRST_FRAME_ENTRY).count(), 2);
    // Five entries, three classes, two replay entries and the five refusal-label entries.
    assert_eq!(text.matches("owner sign-off 2026-11-05").count(), 15);
    // The two classes of the decisions of 2026-11-08 the reference has not made yet, each by its
    // rule.
    for rule in ["SATIN-AUTH-005", "SATIN-PCMP-007"] {
        assert_eq!(text.matches(&format!("owner decision 2026-11-08 ({rule})")).count(), 1);
    }
    assert_eq!(text.matches("2026-11-08").count(), 3);
    // The give-back rule's class and the six of the system-contract and block decisions, each
    // decided on 2026-11-09 and signed off by its main rule, and no entry of their own.
    for rule in [
        "SATIN-POOL-014",
        "SATIN-HIST-016",
        "SATIN-ORCL-004",
        "SATIN-MAC-003",
        "SATIN-BLK-007",
        "SATIN-SYSC-003",
        "SATIN-REG-002",
    ] {
        assert_eq!(text.matches(&format!("owner decision 2026-11-09 ({rule})")).count(), 1);
    }
    assert_eq!(text.matches("2026-11-09").count(), 7);
    // The delegate refusal's class, signed off on 2026-11-16, and no entry of its own.
    assert_eq!(text.matches("owner sign-off 2026-11-16").count(), 1);
    assert_eq!(text.matches("2026-11-16").count(), 1);
    // The memory-limit label's class, signed off on 2026-12-10, and no entry of its own.
    assert_eq!(text.matches("owner sign-off 2026-12-10").count(), 1);
    assert_eq!(text.matches("2026-12-10").count(), 1);
    // The decisions of 2026-12-29 the reference has not made yet, each class signed off by its
    // main rule, and no entry of their own.
    let decided = ["SATIN-ORCL-014", "SATIN-KEY-013", "SATIN-STOP-014"];
    for rule in decided {
        assert_eq!(text.matches(&format!("owner decision 2026-12-29 ({rule})")).count(), 1);
    }
    assert_eq!(text.matches("2026-12-29").count(), decided.len());
    // No entry waits for a fix.
    assert_eq!(text.matches("pending fix (").count(), 0);
}

#[test]
fn test_known_replay_differences_are_keyed_by_set_block_and_index() {
    let k = known_replay_differences();
    let keys: Vec<_> = k.iter().map(|k| (k.set.as_str(), k.block, k.index)).collect();
    assert_eq!(keys, [("d4", 8_064_067, 11), ("d4", 6_780_842, 14_807)]);
    assert_eq!(k[0].known.scenario, "d4:8064067:11");
    assert!(k.iter().all(|k| k.hash.len() == 66 && k.known.field == "frames"));
}

// --- the class `halted_first_frame`
// ---------------------------------------------------------------

fn class() -> Vec<String> {
    vec![HALTED_FIRST_FRAME.into()]
}

fn ran_out_of_gas() -> Value {
    json!({"status": "halt", "halt": "Base(OutOfGas(Basic))", "gas_used": 1_000_000})
}

fn frame_count() -> Vec<String> {
    vec!["frame count 0 vs 1".into()]
}

/// One halted level-0 frame of `kind`.
fn root_halt(kind: &str) -> Value {
    json!([{"kind": kind, "level": 0, "gas_limit": 948_200, "reservoir": 0, "value": "1",
            "status": "halt", "output": "0x", "gas_left": 0, "reservoir_left": 0}])
}

#[test]
fn test_the_class_accepts_exactly_its_shape() {
    let (o, none) = (ran_out_of_gas(), json!([]));
    for kind in ["Call", "Create"] {
        let f = root_halt(kind);
        assert_eq!(
            classify(&[], &class(), "s", frame_count(), &o, &o, (&none, &f)),
            Verdict::Class(HALTED_FIRST_FRAME)
        );
    }
    // A failed deposit is a run that failed too.
    let d = json!({"status": "halt", "halt": "FailedDeposit", "gas_used": 150_000});
    let f = root_halt("Call");
    assert_eq!(
        classify(&[], &class(), "s", frame_count(), &d, &d, (&none, &f)),
        Verdict::Class(HALTED_FIRST_FRAME)
    );
}

#[test]
fn test_the_class_is_off_unless_the_file_enables_it() {
    let (o, none, f) = (ran_out_of_gas(), json!([]), root_halt("Call"));
    assert_eq!(
        classify(&[], NO_CLASS, "s", frame_count(), &o, &o, (&none, &f)),
        Verdict::Differ(frame_count())
    );
}

#[test]
fn test_the_class_takes_no_other_difference() {
    let (o, none, f) = (ran_out_of_gas(), json!([]), root_halt("Call"));
    for other in
        ["gas_used", "reads", "candidate_inspected:gas_used", "reference_plain_vs_inspected"]
    {
        let mut d = frame_count();
        d.push(other.into());
        assert_eq!(
            classify(&[], &class(), "s", d.clone(), &o, &o, (&none, &f)),
            Verdict::Differ(d)
        );
    }
    // Only the frame count: a frame difference of the same count is not the class.
    let d = vec!["frame 0 gas_limit: 1 vs 2".to_string()];
    assert_eq!(classify(&[], &class(), "s", d.clone(), &o, &o, (&none, &f)), Verdict::Differ(d));
}

#[test]
fn test_the_class_takes_only_a_frameless_reference_and_one_halted_root() {
    let (o, none) = (ran_out_of_gas(), json!([]));
    let d = frame_count;
    let reject = |frames: (&Value, &Value)| {
        assert_eq!(classify(&[], &class(), "s", d(), &o, &o, frames), Verdict::Differ(d()));
    };
    // The reference opened a frame.
    reject((&root_halt("Call"), &root_halt("Call")));
    // The engine's frame is not a halted root of a transaction.
    let mut child = root_halt("Call");
    child[0]["level"] = json!(1);
    reject((&none, &child));
    let mut reverted = root_halt("Call");
    reverted[0]["status"] = json!("revert");
    reject((&none, &reverted));
    reject((&none, &root_halt("Create2")));
    // Two frames, or none.
    let two = json!([root_halt("Call")[0].clone(), root_halt("Call")[0].clone()]);
    reject((&none, &two));
    reject((&none, &none));
    // Not a list.
    reject((&Value::Null, &root_halt("Call")));
}

#[test]
fn test_the_class_takes_only_a_run_that_failed() {
    let (none, f) = (json!([]), root_halt("Call"));
    for o in [
        json!({"status": "success", "halt": null, "gas_used": 21_000}),
        json!({"status": "revert", "halt": null, "gas_used": 21_000}),
        json!({"status": "halt", "halt": "Base(StackUnderflow)", "gas_used": 1_000_000}),
        json!({"status": "halt", "halt": "Base(OutOfGas(Basic))", "error": "x", "gas_used": 0}),
    ] {
        assert_eq!(
            classify(&[], &class(), "s", frame_count(), &o, &o, (&none, &f)),
            Verdict::Differ(frame_count()),
            "{o}"
        );
    }
    // The two sides are each checked: an outcome difference would be a difference of its own, but
    // the rule does not rest on that.
    let ok = json!({"status": "success", "halt": null, "gas_used": 1_000_000});
    assert_eq!(
        classify(&[], &class(), "s", frame_count(), &ran_out_of_gas(), &ok, (&none, &f)),
        Verdict::Differ(frame_count())
    );
}

#[test]
fn test_a_listed_case_is_held_to_its_entry_not_to_the_class() {
    let (o, none) = (ran_out_of_gas(), json!([]));
    // The entry lists another frame: the class does not take the case instead.
    let other = halted_call(101);
    assert!(matches!(
        classify(&frames_known(), &class(), "s", frame_count(), &o, &o, (&none, &other)),
        Verdict::Differ(d) if d[0].contains("did not occur as listed")
    ));
    // The entry's own frame: known, not class.
    let call = halted_call(100);
    assert_eq!(
        classify(&frames_known(), &class(), "s", frame_count(), &o, &o, (&none, &call)),
        Verdict::Known
    );
}

/// The four scenarios the file listed one by one before the class was accepted, with the frames
/// the engine records for them: the class takes each.
#[test]
fn test_the_class_takes_the_cases_it_replaced() {
    let none = json!([]);
    for (kind, gas_limit, value, halt) in [
        ("Call", 948_200, "1", "Base(OutOfGas(Basic))"),
        ("Create", 944_782, "0", "Base(OutOfGas(Basic))"),
        ("Call", 129_000, "5", "FailedDeposit"),
        ("Call", 95_400, "5", "FailedDeposit"),
    ] {
        let o = json!({"status": "halt", "halt": halt, "gas_used": 1_000_000});
        let f = json!([{"kind": kind, "level": 0, "gas_limit": gas_limit, "reservoir": 0,
                        "value": value, "status": "halt", "output": "0x", "gas_left": 0,
                        "reservoir_left": 0}]);
        assert_eq!(
            classify(&[], &class(), "s", frame_count(), &o, &o, (&none, &f)),
            Verdict::Class(HALTED_FIRST_FRAME)
        );
    }
}

// --- the class `invalid_immediate_label`
// -----------------------------------------------------------

fn label() -> Vec<String> {
    vec![INVALID_IMMEDIATE_LABEL.into()]
}

#[test]
fn test_the_label_class_accepts_exactly_its_label() {
    let (r, c) = (outcome("Base(OpcodeNotFound)"), outcome("InvalidImmediateEncoding"));
    let halt = || vec!["halt".to_string()];
    assert_eq!(
        classify(&[], &label(), "s", halt(), &r, &c, NO_FRAMES),
        Verdict::Class(INVALID_IMMEDIATE_LABEL)
    );
    // Off unless the file enables it.
    assert_eq!(classify(&[], NO_CLASS, "s", halt(), &r, &c, NO_FRAMES), Verdict::Differ(halt()));
    // Another difference with it, the labels the other way round, or another label.
    let mut more = halt();
    more.push("gas_used".into());
    assert_eq!(
        classify(&[], &label(), "s", more.clone(), &r, &c, NO_FRAMES),
        Verdict::Differ(more)
    );
    for (a, b) in [
        ("InvalidImmediateEncoding", "Base(OpcodeNotFound)"),
        ("Base(OpcodeNotFound)", "StackUnderflow"),
        ("Base(StackOverflow)", "InvalidImmediateEncoding"),
    ] {
        let (r, c) = (outcome(a), outcome(b));
        assert_eq!(
            classify(&[], &label(), "s", halt(), &r, &c, NO_FRAMES),
            Verdict::Differ(halt()),
            "{a} vs {b}"
        );
    }
    // The #871 class does not take a label difference, nor the label class a frame difference.
    assert_eq!(classify(&[], &class(), "s", halt(), &r, &c, NO_FRAMES), Verdict::Differ(halt()));
    let (o, none, f) = (ran_out_of_gas(), json!([]), root_halt("Call"));
    assert_eq!(
        classify(&[], &label(), "s", frame_count(), &o, &o, (&none, &f)),
        Verdict::Differ(frame_count())
    );
}

// --- the class `dup_stack_label`
// -----------------------------------------------------------

fn dupn() -> Vec<String> {
    vec![DUP_STACK_LABEL.into()]
}

#[test]
fn test_the_dup_class_accepts_exactly_its_label() {
    let (r, c) = (outcome("Base(StackOverflow)"), outcome("StackUnderflow"));
    let halt = || vec!["halt".to_string()];
    assert_eq!(
        classify(&[], &dupn(), "s", halt(), &r, &c, NO_FRAMES),
        Verdict::Class(DUP_STACK_LABEL)
    );
    // Off unless the file enables it.
    assert_eq!(classify(&[], NO_CLASS, "s", halt(), &r, &c, NO_FRAMES), Verdict::Differ(halt()));
    // Another difference with it, the labels the other way round, another label, or a run that
    // did not halt.
    let mut more = halt();
    more.push("gas_used".into());
    assert_eq!(classify(&[], &dupn(), "s", more.clone(), &r, &c, NO_FRAMES), Verdict::Differ(more));
    for (a, b) in [
        ("StackUnderflow", "Base(StackOverflow)"),
        ("Base(StackOverflow)", "OutOfGas"),
        ("Base(OutOfGas(Basic))", "StackUnderflow"),
        ("Base(OpcodeNotFound)", "InvalidImmediateEncoding"),
    ] {
        let (r, c) = (outcome(a), outcome(b));
        assert_eq!(
            classify(&[], &dupn(), "s", halt(), &r, &c, NO_FRAMES),
            Verdict::Differ(halt()),
            "{a} vs {b}"
        );
    }
    let reverted = json!({"status": "revert", "halt": "StackUnderflow", "gas_used": 1});
    assert_eq!(
        classify(&[], &dupn(), "s", halt(), &r, &reverted, NO_FRAMES),
        Verdict::Differ(halt())
    );
    // The other label class does not take it, nor this class the other's label.
    assert_eq!(classify(&[], &label(), "s", halt(), &r, &c, NO_FRAMES), Verdict::Differ(halt()));
    let (r2, c2) = (outcome("Base(OpcodeNotFound)"), outcome("InvalidImmediateEncoding"));
    assert_eq!(classify(&[], &dupn(), "s", halt(), &r2, &c2, NO_FRAMES), Verdict::Differ(halt()));
    // A case with an entry of its own is held to it.
    assert_eq!(classify(&known(), &dupn(), "s", halt(), &r, &c, NO_FRAMES), Verdict::Known);
}

// --- the class `memory_limit_label`
// -----------------------------------------------------------

fn memory_limit() -> Vec<String> {
    vec![MEMORY_LIMIT_LABEL.into()]
}

#[test]
fn test_the_memory_limit_class_accepts_exactly_its_label() {
    let (r, c) = (outcome("Base(OutOfGas(MemoryLimit))"), outcome("MemoryOOG"));
    let halt = || vec!["halt".to_string()];
    assert_eq!(
        classify(&[], &memory_limit(), "s", halt(), &r, &c, NO_FRAMES),
        Verdict::Class(MEMORY_LIMIT_LABEL)
    );
    // Off unless the file enables it.
    assert_eq!(classify(&[], NO_CLASS, "s", halt(), &r, &c, NO_FRAMES), Verdict::Differ(halt()));
    // Another difference with it, the labels the other way round, another label, or a run that
    // did not halt.
    let mut more = halt();
    more.push("gas_used".into());
    assert_eq!(
        classify(&[], &memory_limit(), "s", more.clone(), &r, &c, NO_FRAMES),
        Verdict::Differ(more)
    );
    for (a, b) in [
        ("MemoryOOG", "Base(OutOfGas(MemoryLimit))"),
        ("Base(OutOfGas(MemoryLimit))", "OutOfGas"),
        ("Base(OutOfGas(Basic))", "MemoryOOG"),
        ("Base(OutOfGas(Memory))", "OutOfGas"),
    ] {
        let (r, c) = (outcome(a), outcome(b));
        assert_eq!(
            classify(&[], &memory_limit(), "s", halt(), &r, &c, NO_FRAMES),
            Verdict::Differ(halt()),
            "{a} vs {b}"
        );
    }
    let reverted = json!({"status": "revert", "halt": "MemoryOOG", "gas_used": 1});
    assert_eq!(
        classify(&[], &memory_limit(), "s", halt(), &r, &reverted, NO_FRAMES),
        Verdict::Differ(halt())
    );
    // The other label classes do not take it, nor this class their labels.
    assert_eq!(classify(&[], &dupn(), "s", halt(), &r, &c, NO_FRAMES), Verdict::Differ(halt()));
    assert_eq!(classify(&[], &label(), "s", halt(), &r, &c, NO_FRAMES), Verdict::Differ(halt()));
    let (r2, c2) = (outcome("Base(StackOverflow)"), outcome("StackUnderflow"));
    assert_eq!(
        classify(&[], &memory_limit(), "s", halt(), &r2, &c2, NO_FRAMES),
        Verdict::Differ(halt())
    );
    // A case with an entry of its own is held to it.
    let entry = vec![Known {
        scenario: "s".into(),
        field: "halt".into(),
        reference: "MemoryLimitOOG".into(),
        candidate: "MemoryOOG".into(),
    }];
    assert_eq!(classify(&entry, &memory_limit(), "s", halt(), &r, &c, NO_FRAMES), Verdict::Known);
}

// --- the classes checked by a run under the reference's rule: `auth_preflight_reads`,
// `modexp_formula_price`, `reservoir_give_back` and the decisions of 2026-11-09 -----------

/// The engine's records of `s` (plain, inspected), as its harness renders them.
fn engine_runs(s: &mega_evm2_scenarios::Scenario) -> (Value, Value) {
    (mega_evm2_diff::driver::run(s, false), mega_evm2_diff::driver::run(s, true))
}

/// The engine's records `(plain, inspected)` shaped as a reference record: no price record, the
/// inspected run's frames, the two runs equal.
fn as_reference((plain, inspected): (Value, Value)) -> Value {
    let mut r = plain;
    let o = r.as_object_mut().unwrap();
    o.remove("priced");
    o.insert("frames".into(), inspected["frames"].clone());
    o.insert("inspected_equal".into(), json!(true));
    r
}

fn scenario(name: &str) -> mega_evm2_scenarios::Scenario {
    let mut s = mega_evm2_scenarios::by_name(name).expect("a scenario");
    mega_evm2_scenarios::add_chain_accounts(&mut s);
    s
}

/// The verdict of `s` against `reference`, with the accepted `classes` and the engine's reruns.
fn rerun_verdict(
    classes: &[String],
    s: &mega_evm2_scenarios::Scenario,
    reference: &Value,
) -> Verdict {
    use mega_evm2_diff::{driver::runs_under, gate::scenario_verdict};
    let (plain, inspected) = engine_runs(s);
    scenario_verdict(&[], classes, s.name, reference, &plain, &inspected, |rules| {
        runs_under(s, rules)
    })
}

#[test]
fn test_a_rerun_class_takes_a_case_whose_only_difference_is_its_rule() {
    use mega_evm2::ReferenceRule;
    use mega_evm2_diff::driver::runs_under;
    let both: Vec<String> = [
        AUTH_PREFLIGHT_READS,
        MODEXP_FORMULA_PRICE,
        RESERVOIR_GIVE_BACK,
        DEPOSIT_HISTORY,
        ORACLE_READ_BEFORE_CHARGE,
        REFUSAL_COSTS_NOTHING,
        DELEGATE_REFUSAL,
        HINT_PRICE,
        KEYLESS_VALUE_NONCE,
        STOPPED_PRECOMPILE,
    ]
    .map(String::from)
    .to_vec();
    for (name, rule, class) in [
        (
            "e17_authority_charges_out_of_gas",
            ReferenceRule::ShortListUnsimulated,
            AUTH_PREFLIGHT_READS,
        ),
        // The label (gas between the minimum and the formula price), and detained calls decided
        // the other way from their price, in both directions.
        (
            "edge_modexp_huge_lengths_forward_below_formula",
            ReferenceRule::ModexpBoundFirst,
            MODEXP_FORMULA_PRICE,
        ),
        (
            "edge_modexp_over_bound_detained_allowance_above_500",
            ReferenceRule::ModexpBoundFirst,
            MODEXP_FORMULA_PRICE,
        ),
        (
            "edge_modexp_over_bound_detained_allowance_below_500",
            ReferenceRule::ModexpBoundFirst,
            MODEXP_FORMULA_PRICE,
        ),
        // A give-back into a reservoir (a revert's rollback, a lock's clear, a destruction
        // table's, the keyless `gasUsed` that nets both pools) and a legacy share.
        ("gb_t3_slot_m1", ReferenceRule::Eip8037GiveBack, RESERVOIR_GIVE_BACK),
        ("gb_t2_lock_res_m4", ReferenceRule::Eip8037GiveBack, RESERVOIR_GIVE_BACK),
        ("gb_ex_keyless_revert", ReferenceRule::Eip8037GiveBack, RESERVOIR_GIVE_BACK),
        (
            "gb_ex_destroyed_creation_beneficiary",
            ReferenceRule::Eip8037GiveBack,
            RESERVOIR_GIVE_BACK,
        ),
        ("gb_t1_handler_res_m1", ReferenceRule::Eip8037GiveBack, RESERVOIR_GIVE_BACK),
        // The decisions of 2026-11-09: a deposit's and a Mega System Transaction's history, an
        // Oracle read marked before its cold access, a refused read that costs nothing.
        ("par_dep_returns", ReferenceRule::DepositHistoryExempt, DEPOSIT_HISTORY),
        ("par_dep_short_of_body_history", ReferenceRule::DepositHistoryExempt, DEPOSIT_HISTORY),
        ("par_mst_pays_history", ReferenceRule::DepositHistoryExempt, DEPOSIT_HISTORY),
        (
            "par_orcl_read_short_of_cold_access",
            ReferenceRule::OracleColdSkip,
            ORACLE_READ_BEFORE_CHARGE,
        ),
        (
            "par_refused_extcodecopy_1mib",
            ReferenceRule::RefusalAfterStaticGas,
            REFUSAL_COSTS_NOTHING,
        ),
        (
            "par_refused_blockhash_empty_stack",
            ReferenceRule::RefusalAfterStaticGas,
            REFUSAL_COSTS_NOTHING,
        ),
        // A call refused at its target's delegate: a warm target's in the transaction's own
        // frame, cold targets' after the guard and with gas to spare.
        (
            "t05_call_follows_delegation_refused",
            ReferenceRule::DelegateRefusalOnStaticGas,
            DELEGATE_REFUSAL,
        ),
        (
            "bd_staticcall_delegated_cold_guard_at",
            ReferenceRule::DelegateRefusalOnStaticGas,
            DELEGATE_REFUSAL,
        ),
        ("z4_cold_target_5400", ReferenceRule::DelegateRefusalOnStaticGas, DELEGATE_REFUSAL),
        // The decisions of 2026-12-29, a case of each class a scenario reaches.
        (
            "edge_keyless_signer_is_sender_value",
            ReferenceRule::KeylessValueAnyNonce,
            KEYLESS_VALUE_NONCE,
        ),
        (
            "s2_value_to_precompile_stopped",
            ReferenceRule::StoppedPrecompileUnpaid,
            STOPPED_PRECOMPILE,
        ),
        ("h08_direct_hint", ReferenceRule::HintUnpriced, HINT_PRICE),
    ] {
        let s = scenario(name);
        // The reference runs under its own rule: the engine's run under that rule.
        let reference = as_reference(runs_under(&s, &[rule]));
        assert_eq!(rerun_verdict(&both, &s, &reference), Verdict::Class(class), "{name}");
        // Off unless the file enables it.
        let others: Vec<String> = both.iter().filter(|c| *c != class).cloned().collect();
        assert!(matches!(rerun_verdict(&others, &s, &reference), Verdict::Differ(_)), "{name}");
        // Any other difference: the run under the reference's rule no longer matches.
        let mut other = reference.clone();
        other["gas_used"] = json!(other["gas_used"].as_u64().unwrap() + 1);
        assert!(matches!(rerun_verdict(&both, &s, &other), Verdict::Differ(_)), "{name}");
    }
}

#[test]
fn test_a_rerun_class_takes_no_extra_read_its_rule_does_not_make() {
    // A transaction without a list that ran out of gas before its first frame, whose reference
    // read one account less: the read set has the preflight class's look, and is not the class.
    let s = scenario("edge_start_record_unpaid_absent_recipient");
    let both = vec![
        AUTH_PREFLIGHT_READS.to_string(),
        MODEXP_FORMULA_PRICE.to_string(),
        RESERVOIR_GIVE_BACK.to_string(),
    ];
    let mut reference = as_reference(engine_runs(&s));
    let accounts = reference["reads"]["accounts"].as_array_mut().unwrap();
    assert!(accounts.len() > 1);
    accounts.pop();
    assert!(matches!(rerun_verdict(&both, &s, &reference), Verdict::Differ(_)));
    // A case that differs in nothing matches; one that runs neither rule's code and differs is no
    // class.
    let s = scenario("p6_add");
    let reference = as_reference(engine_runs(&s));
    assert_eq!(rerun_verdict(&both, &s, &reference), Verdict::Match);
    let mut other = reference.clone();
    other["gas_used"] = json!(other["gas_used"].as_u64().unwrap() + 1);
    assert!(matches!(rerun_verdict(&both, &s, &other), Verdict::Differ(_)));
}

/// A whole-record entry accepts a case only when both records are exactly the pinned ones, and
/// then takes every field difference of it.
#[test]
fn test_a_record_entry_pins_both_whole_records() {
    let (r, c) = (outcome("OutOfGas"), json!({"error": "InvalidNonce { expected: 1, got: 0 }"}));
    let pin = |a: &Value, b: &Value| Known {
        scenario: "s".into(),
        field: "record".into(),
        reference: gate_canonical(a).to_string(),
        candidate: gate_canonical(b).to_string(),
    };
    let diffs = || vec!["status".to_string(), "halt".into(), "gas_used".into(), "error".into()];
    let known = vec![pin(&r, &c)];
    assert_eq!(classify(&known, NO_CLASS, "s", diffs(), &r, &c, NO_FRAMES), Verdict::Known);
    // Another candidate record, or an extra difference no field of the record names, differs.
    let other = json!({"error": "IntrinsicGasTooLow { required: 2, got: 1 }"});
    assert!(matches!(
        classify(&known, NO_CLASS, "s", diffs(), &r, &other, NO_FRAMES),
        Verdict::Differ(_)
    ));
    let mut more = diffs();
    more.push("frame count 0 vs 1".into());
    assert!(matches!(classify(&known, NO_CLASS, "s", more, &r, &c, NO_FRAMES), Verdict::Differ(_)));
}

fn gate_canonical(v: &Value) -> Value {
    mega_evm2_diff::gate::canonical(v)
}

/// The probe `line` as a scenario, with the chain's accounts.
fn probe(line: &str) -> mega_evm2_scenarios::Scenario {
    let mut s = mega_evm2_scenarios::probe::parse_line(line, 1).expect("a probe line");
    mega_evm2_scenarios::add_chain_accounts(&mut s);
    s
}

/// The verdicts of `s` that meet the decided changes of `classes` (`rules`, in that order) at
/// once, against the reference record the engine's run under every rule makes: `taken` when every
/// class is accepted; a difference with any one class only (neither rule alone accounts for the
/// case), and with any other difference.
fn assert_meets_two_decided_changes(
    s: &mega_evm2_scenarios::Scenario,
    rules: [mega_evm2::ReferenceRule; 2],
    classes: [&str; 2],
    taken: &'static str,
) {
    use mega_evm2_diff::driver::runs_under;
    let reference = as_reference(runs_under(s, &rules));
    let all: Vec<String> = classes.map(String::from).to_vec();
    assert_eq!(rerun_verdict(&all, s, &reference), Verdict::Class(taken));
    for rules in [&rules[..1], &rules[1..]] {
        let (plain, inspected) = runs_under(s, rules);
        assert!(
            !mega_evm2_diff::gate::scenario_differences(&reference, &plain, &inspected).is_empty(),
            "{rules:?}"
        );
    }
    for one in classes {
        let only = vec![one.to_string()];
        assert!(matches!(rerun_verdict(&only, s, &reference), Verdict::Differ(_)), "{one}");
    }
    let mut other = reference.clone();
    other["gas_used"] = json!(other["gas_used"].as_u64().unwrap() + 1);
    assert!(matches!(rerun_verdict(&all, s, &other), Verdict::Differ(_)));
}

/// A deposit whose Oracle read cannot pay the cold access meets two decisions of 2026-11-09 at
/// once — it pays history gas, and its read is made and marked before the cold access is charged
/// — and is of the first class whose rule the run under every enabled rule cannot do without
/// (`gate::rerun_class`); neither rule alone accounts for it, and with either class off, or any
/// other difference, it differs.
#[test]
fn test_a_deposit_reading_the_oracle_short_of_its_cold_access_meets_two_decided_changes() {
    use mega_evm2::ReferenceRule;
    let s = probe(
        r#"{"name": "par_orcl_read_short_of_cold_access~dep", "base": "par_orcl_read_short_of_cold_access", "deposit": 0, "gas_price": 0}"#,
    );
    assert_meets_two_decided_changes(
        &s,
        [ReferenceRule::DepositHistoryExempt, ReferenceRule::OracleColdSkip],
        [DEPOSIT_HISTORY, ORACLE_READ_BEFORE_CHARGE],
        DEPOSIT_HISTORY,
    );
}

/// A case that meets two decided changes at once — a deposit's history gas and the give-back rule
/// (here a reverting child whose fresh slot's charges are given back into its reservoir) — is of
/// the other change's class when both classes are accepted and the run under both reference rules
/// has no difference; with either class off, or any other difference, it differs.
#[test]
fn test_a_rerun_class_combines_with_the_give_back_rule() {
    use mega_evm2::ReferenceRule;
    let s = probe(
        r#"{"name": "gb_t3_slot_m1~dep", "base": "gb_t3_slot_m1", "deposit": 0, "gas_price": 0}"#,
    );
    assert_meets_two_decided_changes(
        &s,
        [ReferenceRule::DepositHistoryExempt, ReferenceRule::Eip8037GiveBack],
        [DEPOSIT_HISTORY, RESERVOIR_GIVE_BACK],
        DEPOSIT_HISTORY,
    );
}

// --- the class `c2_delegate_refusal`
// ---------------------------------------------------------------

/// The outcome a delegate refusal gives, which the class's case must hold: a frame reverted with
/// `VolatileDataAccessDisabled(10)`, or stopped with `MegaLimitExceeded(2, limit)`.
#[test]
fn test_the_delegate_refusal_class_needs_the_refusals_outcome() {
    use alloy_primitives::keccak256;
    let selector = |signature: &str| {
        format!("0x{}", alloy_primitives::hex::encode(&keccak256(signature)[..4]))
    };
    assert_eq!(VOLATILE_DATA_ACCESS_DISABLED, selector("VolatileDataAccessDisabled(uint8)"));
    assert_eq!(LIMIT_EXCEEDED, selector("MegaLimitExceeded(uint8,uint64)"));
    let word = |v: u64| format!("{v:064x}");
    let frames = |status: &str, output: String| {
        json!({"frames": [
            {"status": "success", "output": "0x"},
            {"status": status, "output": output},
        ]})
    };
    let refused = format!("{VOLATILE_DATA_ACCESS_DISABLED}{}", word(10));
    let stopped = format!("{LIMIT_EXCEEDED}{}{}", word(2), word(6_269));
    assert!(delegate_refusal_outcome(&frames("revert", refused.clone())));
    assert!(delegate_refusal_outcome(&frames("revert", stopped)));
    // Another access type, another limit, a halt, or no such frame: not the outcome.
    let other_type = format!("{VOLATILE_DATA_ACCESS_DISABLED}{}", word(2));
    assert!(!delegate_refusal_outcome(&frames("revert", other_type)));
    let other_limit = format!("{LIMIT_EXCEEDED}{}{}", word(1), word(6_269));
    assert!(!delegate_refusal_outcome(&frames("revert", other_limit)));
    assert!(!delegate_refusal_outcome(&frames("halt", refused)));
    assert!(!delegate_refusal_outcome(&frames("revert", "0x".into())));
    assert!(!delegate_refusal_outcome(&json!({"frames": []})));
}

/// A case whose rerun under the delegate refusal's settlement matches the reference is not the
/// class's when the engine's run holds no refusal's outcome; with the outcome it is.
#[test]
fn test_the_delegate_refusal_class_takes_a_case_only_with_the_refusals_outcome() {
    use mega_evm2::ReferenceRule;
    use mega_evm2_diff::gate::scenario_verdict;
    let s = scenario("t05_call_follows_delegation_refused");
    let classes = vec![DELEGATE_REFUSAL.to_string()];
    let rule = [ReferenceRule::DelegateRefusalOnStaticGas];
    let reference = as_reference(mega_evm2_diff::driver::runs_under(&s, &rule));
    let (plain, inspected) = engine_runs(&s);
    assert!(delegate_refusal_outcome(&inspected));
    let under = |rules: &[ReferenceRule]| mega_evm2_diff::driver::runs_under(&s, rules);
    let verdict = scenario_verdict(&[], &classes, s.name, &reference, &plain, &inspected, under);
    assert_eq!(verdict, Verdict::Class(DELEGATE_REFUSAL));
    // The same records with the refusal's frame output erased: no class.
    let erase = |mut v: Value| {
        for f in v["frames"].as_array_mut().unwrap() {
            if f["status"] == "revert" {
                f["output"] = json!("0x");
            }
        }
        v
    };
    let (plain, inspected) = (erase(plain), erase(inspected));
    assert!(!delegate_refusal_outcome(&inspected));
    let verdict = scenario_verdict(&[], &classes, s.name, &reference, &plain, &inspected, under);
    assert!(matches!(verdict, Verdict::Differ(_)), "{verdict:?}");
}
