//! Modules: a folder of records in the space the user picked, and the actions on them.
use octo_core::files::Files;
use octo_core::files::engine::Net;
use octo_core::modules::{Effect, Module, ModuleError, PRODUCTS};
use octo_core::policy::ModelReader;
use octo_core::providers::ProviderKind;
use octo_core::storage::Space;
use serde_json::{Value, json};

const LOCAL: &str = "http://127.0.0.1:8000/v1";

fn files() -> (Files, tempfile::TempDir) {
    let d = tempfile::tempdir().unwrap();
    (Files::open(d.path(), "node").unwrap(), d)
}

fn reader(space: Space, url: &str) -> ModelReader<'_> {
    ModelReader {
        space,
        provider: ProviderKind::Api,
        url,
    }
}

fn private(m: &Module, f: &Files, action: &str, input: Value) -> Result<Value, ModuleError> {
    m.call(f, &reader(Space::Private, LOCAL), action, &input)
}

#[test]
fn a_module_is_a_folder_in_the_picked_space() {
    for (space, other) in [
        (Space::Private, Space::Public),
        (Space::Public, Space::Private),
    ] {
        let (f, _d) = files();
        let m = Module::open(&f, space, &PRODUCTS).unwrap();
        let r = reader(space, LOCAL);
        m.call(&f, &r, "products_add", &json!({"name": "Milk"}))
            .unwrap();
        let paths: Vec<_> = f.list(space).unwrap().into_iter().map(|e| e.path).collect();
        assert!(paths.contains(&"Products/module.json".to_string()));
        assert!(paths.contains(&"Products/instructions.md".to_string()));
        assert!(paths.iter().any(|p| p.starts_with("Products/records/")));
        assert!(f.list(other).unwrap().is_empty());
    }
}

#[test]
fn adds_finds_and_changes() {
    let (f, _d) = files();
    let m = Module::open(&f, Space::Private, &PRODUCTS).unwrap();
    let milk = private(
        &m,
        &f,
        "products_add",
        json!({"name": "Молоко", "amount": 1.5, "unit": "l", "state": "to buy"}),
    )
    .unwrap();
    private(
        &m,
        &f,
        "products_add",
        json!({"name": "Bread", "state": "at home"}),
    )
    .unwrap();

    let found = private(&m, &f, "products_find", json!({"text": "молок"})).unwrap();
    assert_eq!(found, json!({"total": 1, "records": [milk]}));
    let found = private(&m, &f, "products_find", json!({"state": "at home"})).unwrap();
    assert_eq!(found["records"][0]["name"], "Bread");
    assert_eq!(
        private(&m, &f, "products_find", json!({})).unwrap()["total"],
        2
    );

    // only the given fields change, null clears one
    let changed = private(
        &m,
        &f,
        "products_change",
        json!({"id": milk["id"], "state": "at home", "unit": null}),
    )
    .unwrap();
    assert_eq!(
        changed,
        json!({"id": milk["id"], "name": "Молоко", "amount": 1.5, "state": "at home"})
    );
    let again = Module::open(&f, Space::Private, &PRODUCTS).unwrap();
    let found = private(&again, &f, "products_find", json!({"text": "Молоко"})).unwrap();
    assert_eq!(found["records"], json!([changed]));
}

#[test]
fn refuses_what_does_not_fit_the_fields() {
    let (f, _d) = files();
    let m = Module::open(&f, Space::Private, &PRODUCTS).unwrap();
    let id = private(&m, &f, "products_add", json!({"name": "Milk"})).unwrap()["id"].clone();
    for (action, input) in [
        ("products_add", json!({})),
        ("products_add", json!({"name": "  "})),
        ("products_add", json!({"name": "x", "amount": "two"})),
        ("products_add", json!({"name": "x", "state": "eaten"})),
        ("products_add", json!({"name": "x", "colour": "red"})),
        ("products_add", json!({"name": "x", "id": "mine"})),
        ("products_add", json!("Milk")),
        ("products_change", json!({"name": "x"})),
        ("products_change", json!({"id": id, "name": null})),
        ("products_change", json!({"id": "../module", "name": "x"})),
        ("products_find", json!({"limit": 5})),
        ("products_drop", json!({})),
    ] {
        let r = private(&m, &f, action, input.clone());
        assert!(matches!(r, Err(ModuleError::Input(_))), "{action} {input}");
    }
    let gone = json!({"id": uuid::Uuid::new_v4().to_string(), "name": "x"});
    assert!(matches!(
        private(&m, &f, "products_change", gone),
        Err(ModuleError::NoRecord)
    ));
    assert_eq!(
        private(&m, &f, "products_find", json!({})).unwrap()["total"],
        1
    );
}

#[test]
fn a_model_gets_a_module_only_of_its_space_and_private_only_locally() {
    let (f, _d) = files();
    let m = Module::open(&f, Space::Private, &PRODUCTS).unwrap();
    for r in [
        reader(Space::Public, LOCAL),
        reader(Space::Private, "https://api.example.com/v1"),
        ModelReader {
            space: Space::Private,
            provider: ProviderKind::Claude,
            url: "",
        },
    ] {
        for a in ["products_find", "products_add"] {
            let e = m.call(&f, &r, a, &json!({"name": "x"})).unwrap_err();
            assert!(matches!(e, ModuleError::Policy(_)), "{r:?} {a}");
        }
    }
}

#[test]
fn a_damaged_record_does_not_hide_the_others() {
    let (f, _d) = files();
    let m = Module::open(&f, Space::Private, &PRODUCTS).unwrap();
    private(&m, &f, "products_add", json!({"name": "Milk"})).unwrap();
    f.write(Space::Private, "Products/records/note.json", b"{oops")
        .unwrap();
    let found = private(&m, &f, "products_find", json!({})).unwrap();
    assert_eq!(found["total"], 1);
    assert_eq!(found["unreadable"], 1);
}

#[test]
fn the_folder_describes_the_fields() {
    let (f, _d) = files();
    f.write(
        Space::Private,
        "Products/module.json",
        br#"{"name": "Products", "collection": "products", "fields": [
            {"name": "name", "kind": "text", "required": true},
            {"name": "shop", "kind": "text"}]}"#,
    )
    .unwrap();
    let m = Module::open(&f, Space::Private, &PRODUCTS).unwrap();
    private(
        &m,
        &f,
        "products_add",
        json!({"name": "Milk", "shop": "Corner"}),
    )
    .unwrap();
    assert!(private(&m, &f, "products_add", json!({"name": "x", "amount": 1})).is_err());

    f.write(Space::Private, "Products/module.json", b"[]")
        .unwrap();
    assert!(matches!(
        Module::open(&f, Space::Private, &PRODUCTS),
        Err(ModuleError::Definition)
    ));
}

#[test]
fn describes_its_actions_for_a_model() {
    let (f, _d) = files();
    let m = Module::open(&f, Space::Private, &PRODUCTS).unwrap();
    let a = m.actions();
    let names: Vec<_> = a.iter().map(|a| (a.name.as_str(), a.effect)).collect();
    assert_eq!(
        names,
        [
            ("products_find", Effect::Read),
            ("products_add", Effect::Record),
            ("products_change", Effect::Record)
        ]
    );
    assert_eq!(a[1].input["required"], json!(["name"]));
    assert_eq!(a[1].input["additionalProperties"], json!(false));
    assert_eq!(
        a[1].input["properties"]["state"]["enum"],
        json!(["to buy", "at home"])
    );
    assert_eq!(a[2].input["required"], json!(["id"]));
}

#[test]
fn finds_words_in_any_order_and_names_in_any_case() {
    let (f, _d) = files();
    let m = Module::open(&f, Space::Private, &PRODUCTS).unwrap();
    private(
        &m,
        &f,
        "products_add",
        json!({"name": "Milk, oat", "unit": "l"}),
    )
    .unwrap();
    let total = |q: Value| private(&m, &f, "products_find", q).unwrap()["total"].clone();
    assert_eq!(total(json!({"text": "oat milk"})), 1);
    assert_eq!(total(json!({"text": "milk L"})), 1);
    assert_eq!(total(json!({"text": "oat bread"})), 0);
    assert_eq!(total(json!({"name": "milk, OAT"})), 1);
}

#[test]
fn a_long_answer_is_cut_and_says_how_many_there_are() {
    let (f, _d) = files();
    let m = Module::open(&f, Space::Private, &PRODUCTS).unwrap();
    for i in 0..120 {
        let name = format!("Product number {i} with a rather long name for the list");
        private(&m, &f, "products_add", json!({"name": name})).unwrap();
    }
    let found = private(&m, &f, "products_find", json!({})).unwrap();
    assert_eq!(found["total"], 120);
    assert!(found["records"].as_array().unwrap().len() > 20);
    assert!(found.to_string().len() < 9_000);
}

/// The second copy of a record that two devices changed apart from each other.
#[test]
fn a_conflict_copy_can_be_changed_too() {
    let (f, _d) = files();
    let m = Module::open(&f, Space::Private, &PRODUCTS).unwrap();
    let copy = "Products/records/3f (Laptop 2.0).json";
    f.write(Space::Private, copy, br#"{"name": "Milk"}"#)
        .unwrap();
    let id = private(&m, &f, "products_find", json!({})).unwrap()["records"][0]["id"].clone();
    private(&m, &f, "products_change", json!({"id": id, "amount": 2})).unwrap();
    assert!(
        String::from_utf8(f.read(Space::Private, copy).unwrap())
            .unwrap()
            .contains("2")
    );
}

/// Without auto-sync a device has the list, but not what the others put there.
#[test]
fn works_next_to_records_that_only_another_device_has() {
    let ((a, _da), d) = (files(), tempfile::tempdir().unwrap());
    let b = Files::open(d.path(), "other").unwrap();
    let net = || Net {
        members: ["node".to_string(), "other".to_string()].into(),
        online: ["node".to_string(), "other".to_string()].into(),
        storage: Default::default(),
        period_ms: 1 << 32,
    };
    let (pa, pb) = (a.private().unwrap(), b.private().unwrap());
    pa.set_net(net());
    pb.set_net(net());
    let m = Module::open(&a, Space::Private, &PRODUCTS).unwrap();
    private(&m, &a, "products_add", json!({"name": "Milk"})).unwrap();
    pb.merge(pa.since(&Default::default()).unwrap(), &|| true)
        .unwrap();
    assert!(b.list(Space::Private).unwrap().is_empty());

    let m = Module::open(&b, Space::Private, &PRODUCTS).unwrap();
    private(&m, &b, "products_add", json!({"name": "Bread"})).unwrap();
    let found = private(&m, &b, "products_find", json!({})).unwrap();
    assert_eq!(
        (&found["total"], &found["elsewhere"]),
        (&json!(1), &json!(1))
    );
}
