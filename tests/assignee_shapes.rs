//! Assignees are optional scalar principal references.
#![cfg(all(feature = "shacl", not(target_arch = "wasm32")))]
use seeds::{
    backend::Ctx,
    engine::{self, CreateReq},
    model::{Fact, Obj},
    quipu_backend::QuipuBackend,
    validate::push_ntriples,
    vocab,
};

#[test]
fn assignee_shape_admits_zero_or_one_principal_and_refuses_two() {
    let ctx = Ctx {
        now: "2026-01-01T00:00:00Z".into(),
        actor: "fixture".into(),
        prefix: "test".into(),
        claims: Default::default(),
    };
    let mut backend = QuipuBackend::in_memory("urn:fixture:assignee-shape").unwrap();
    let seed = engine::create(
        &mut backend,
        &ctx,
        &CreateReq {
            title: "Assignment control".into(),
            ..Default::default()
        },
    )
    .unwrap()
    .0;
    let conforms = |extra: Vec<Fact>| {
        let mut facts = seed.facts();
        facts.extend(extra);
        let mut nt = String::new();
        push_ntriples(&mut nt, "https://example.invalid/item/control", &facts);
        quipu::validate_shapes(vocab::SHAPES_TURTLE, &nt)
            .unwrap()
            .conforms
    };
    let assignee = |name| {
        (
            vocab::term::assigned_to(),
            Obj::Iri(vocab::principal_iri(name)),
        )
    };
    assert!(conforms(vec![]));
    assert!(conforms(vec![assignee("a")]));
    assert!(!conforms(vec![assignee("a"), assignee("b")]));
    assert!(!conforms(vec![(
        vocab::term::assigned_to(),
        Obj::Str("a".into())
    )]));
}
