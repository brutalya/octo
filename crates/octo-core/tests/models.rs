use octo_core::providers::{Effort, ModelInfo, antigravity, claude};

const ALL: [Effort; 5] = [
    Effort::Low,
    Effort::Medium,
    Effort::High,
    Effort::Xhigh,
    Effort::Max,
];

#[test]
fn claude_offers_the_aliases_with_every_effort() {
    let m = claude::models();
    let ids: Vec<_> = m.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, ["opus", "sonnet", "haiku", "fable"]);
    assert!(m.iter().all(|m| m.efforts == ALL));
}

#[test]
fn agy_models_are_grouped_by_effort_suffix() {
    // recorded `agy models` output (agy 1.5)
    let out = "Fetching available models...\n\
        gemini-4-hydrogen-high\tGemini 4 Hydrogen (High)\n\
        gemini-4-hydrogen-xhigh\tGemini 4 Hydrogen (XHigh)\n\
        gemini-4-hydrogen-medium\tGemini 4 Hydrogen (Medium)\n\
        gemini-4-hydrogen-low\tGemini 4 Hydrogen (Low)\n\
        other-flash\tOther Flash\n";
    assert_eq!(
        antigravity::parse_models(out),
        vec![
            ModelInfo {
                id: "gemini-4-hydrogen".into(),
                name: "Gemini 4 Hydrogen".into(),
                efforts: vec![Effort::Low, Effort::Medium, Effort::High, Effort::Xhigh],
                context: None,
            },
            ModelInfo {
                id: "other-flash".into(),
                name: "Other Flash".into(),
                efforts: vec![],
                context: None,
            },
        ]
    );
}

#[test]
fn agy_model_list_ignores_noise_and_bad_ids() {
    let out = "\n  \nWarning: something\n-evil\tEvil\nok-model\tOK\n";
    let m = antigravity::parse_models(out);
    assert_eq!(m.len(), 1);
    assert_eq!(m[0].id, "ok-model");
}

#[test]
fn effort_parses_its_own_names_only() {
    for e in ALL {
        assert_eq!(Effort::parse(e.as_str()), Some(e));
    }
    assert_eq!(Effort::parse("extreme"), None);
}
