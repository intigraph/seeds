use super::*;
use crate::backend::SeedWrite;
use crate::engine::{create, CreateReq};
use oxigraph::{sparql::SparqlEvaluator, store::Store};

fn execute(store: &Store, update: &str) {
    SparqlEvaluator::new()
        .parse_update(update)
        .unwrap()
        .on_store(store)
        .execute()
        .unwrap();
}

#[test]
fn closed_children_guard_checks_the_wire_update_at_commit() {
    for state in ["open", "in_review", "awaiting_acceptance"] {
        check_guarded_close(state);
    }
}

fn check_guarded_close(state: &str) {
    let graph = "urn:fixture:work";
    let ctx = ctx83l();
    let mut local = crate::quipu_backend::QuipuBackend::in_memory(graph).unwrap();
    let (mut seed, _) = create(
        &mut local,
        &ctx,
        &CreateReq {
            title: "parent".into(),
            ..Default::default()
        },
    )
    .unwrap();
    seed.status = state.into();
    let parent = vocab::item_iri(&seed.id);
    let comment = vocab::comment_iri(&seed.id, 1);
    let (base, seen) =
        recording_server_with_replies(None, vec![("200 OK", r#"{"asserted":0,"retracted":0}"#)]);
    let mut remote = RemoteBackend::connect(&base, graph, None, None, &[]).unwrap();
    remote.last_items.replace(Some(ItemRead {
        subjects: BTreeSet::from([parent.clone(), comment.clone()]),
        main: BTreeMap::from([(parent.clone(), seed.facts())]),
        ..Default::default()
    }));
    seed.status = "closed".into();
    seed.revision += 1;
    seed.closed_at = Some(ctx.now.clone());
    let batch = WriteBatch {
        comments: vec![crate::model::Comment {
            seed: seed.id.clone(),
            index: 1,
            author: ctx.actor.clone(),
            text: "done".into(),
            created_at: ctx.now.clone(),
            extra: Default::default(),
        }],
        seeds: vec![SeedWrite {
            seed,
            expected_revision: Some(1),
        }],
        source: "seeds:update".into(),
        ..Default::default()
    };
    let err = remote
        .commit_if_closed_children(&batch, &ctx, &["child".into()])
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::Conflict);
    let requests = seen.lock().unwrap();
    let updates: Vec<_> = requests
        .iter()
        .filter(|(line, _)| line.starts_with("POST /update "))
        .collect();
    assert_eq!(updates.len(), 1);
    let body = &updates[0]
        .1
        .iter()
        .find(|(key, _)| key == "test-body")
        .unwrap()
        .1;
    let update = url::form_urlencoded::parse(body.as_bytes())
        .find(|(key, _)| key == "update")
        .unwrap()
        .1;
    let child = vocab::item_iri("child");
    let edge = term::child_of();
    let status = term::status();
    let rev = term::revision();
    let ephemeral = vocab::ephemeral_graph(graph);
    let initial = format!(
        r#"INSERT DATA {{ GRAPH <{graph}> {{
        <{parent}> <{rev}> 1 ; <{status}> "{state}" .
        <{child}> <{edge}> <{parent}> ; <{status}> "closed" .
    }} }}"#
    );
    for race in [
        format!("INSERT DATA {{ GRAPH <{graph}> {{ <urn:new> <{edge}> <{parent}> }} }}"),
        format!("INSERT DATA {{ GRAPH <{ephemeral}> {{ <urn:new> <{edge}> <{parent}> }} }}"),
        format!(
            r#"DELETE DATA {{ GRAPH <{graph}> {{ <{child}> <{status}> "closed" }} }};
                   INSERT DATA {{ GRAPH <{graph}> {{ <{child}> <{status}> "open" }} }}"#
        ),
        format!(
            "DELETE DATA {{ GRAPH <{graph}> {{ <{child}> <{edge}> <{parent}> }} }};
                 INSERT DATA {{ GRAPH <{graph}> {{ <{child}> <{edge}> <urn:other> }} }}"
        ),
        format!(r#"DELETE DATA {{ GRAPH <{graph}> {{ <{child}> <{status}> "closed" }} }}"#),
        format!(r#"INSERT DATA {{ GRAPH <{graph}> {{ <{child}> <{status}> "open" }} }}"#),
        format!("DELETE DATA {{ GRAPH <{graph}> {{ <{parent}> <{rev}> 1 }} }}"),
        format!("INSERT DATA {{ GRAPH <{graph}> {{ <{parent}> <{rev}> 2 }} }}"),
        format!(r#"INSERT DATA {{ GRAPH <{graph}> {{ <{parent}> <{status}> "closed" }} }}"#),
        format!(r#"INSERT DATA {{ GRAPH <{graph}> {{ <{comment}> <urn:text> "occupied" }} }}"#),
        format!(
            r#"INSERT DATA {{ GRAPH <{graph}> {{ <urn:added> <{edge}> <{parent}> ; <{status}> "closed" }} }}"#
        ),
    ] {
        let store = Store::new().unwrap();
        execute(&store, &initial);
        execute(&store, &race);
        let before = store.to_string();
        execute(&store, &update);
        assert_eq!(store.to_string(), before, "{race}");
    }
    let store = Store::new().unwrap();
    execute(&store, &initial);
    execute(&store, &update);
    let after = store.to_string();
    assert!(after.contains(&format!(r#"<{parent}> <{status}> "closed""#)));
    assert!(!after.contains(&format!(r#"<{parent}> <{status}> "{state}""#)));
    assert!(after.contains(&format!("<{comment}>")));
    execute(&store, &update);
    assert_eq!(store.to_string(), after);
}

#[test]
fn closed_children_empty_snapshot_excludes_new_children() {
    let graph = "urn:fixture:work";
    let guard = closed_children_guard([graph, "urn:fixture:ephemeral"], "parent", 1, &[]);
    let parent = vocab::item_iri("parent");
    let edge = term::child_of();
    let status = term::status();
    let update = format!(
        "INSERT {{ GRAPH <{graph}> {{ <urn:marker> <urn:passed> true }} }} WHERE {{ {guard} }}"
    );
    let store = Store::new().unwrap();
    execute(
        &store,
        &format!(
            r#"INSERT DATA {{ GRAPH <{graph}> {{
        <{parent}> <{status}> "open" . <urn:new> <{edge}> <{parent}>
    }} }}"#
        ),
    );
    execute(&store, &update);
    assert!(!store.to_string().contains("<urn:marker>"));
    execute(
        &store,
        &format!("DELETE DATA {{ GRAPH <{graph}> {{ <urn:new> <{edge}> <{parent}> }} }}"),
    );
    execute(&store, &update);
    assert!(store.to_string().contains("<urn:marker>"));
}
