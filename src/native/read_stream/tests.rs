use super::super::stream_projection::{shared_replicas, BoardView};
use super::*;
use crate::{
    backend::Backend,
    engine::{self, CreateReq, UpdateReq},
    quipu_backend::QuipuBackend,
    vocab,
};
use quipu::{
    asof_share::{self, Limits},
    replicate_source::Session,
    signing::SigningIdentity,
};
use ring::signature::Ed25519KeyPair;
use std::sync::Arc;

const GRAPH: &str = "urn:test:ipc-board";
struct Fixture {
    _dir: tempfile::TempDir,
    config_path: PathBuf,
    config: Config,
    cfg: Resolved,
    board: StreamBoard,
    source: QuipuBackend,
    session: Session,
    identity: Arc<SigningIdentity>,
    challenge_calls: u64,
    id: String,
}
fn context() -> Ctx {
    Ctx {
        now: "2026-10-29T00:00:00Z".into(),
        actor: "reader".into(),
        prefix: "sd".into(),
        claims: Claims::default(),
    }
}
/// Cut `source` and write its signed manifest and bootstrap, each named with
/// `prefix`. Returns the packet that pins them.
fn pinned_packet(
    dir: &Path,
    prefix: &str,
    source: &QuipuBackend,
    identity: &SigningIdentity,
    destination: quipu::share_scrub::ShareDestination,
) -> Value {
    let mut graphs = vec![GRAPH.to_string(), vocab::ephemeral_graph(GRAPH)];
    graphs.sort();
    let cut = asof_share::cut(
        source.store(),
        &asof_share::Request {
            graphs,
            context_graphs: vec![],
            tx: None,
            expected_store_id: source.store().store_id().unwrap(),
            destination,
        },
        dir,
        &Limits {
            disk_floor_bytes: 1 << 26,
            ..Limits::default()
        },
    )
    .unwrap();
    let records: Vec<Value> = fs::read_to_string(&cut.spool)
        .unwrap()
        .lines()
        .flat_map(|s| {
            serde_json::from_str::<Value>(s).unwrap()["records"]
                .as_array()
                .unwrap()
                .clone()
        })
        .collect();
    let signature = quipu::replica_manifest::sign_manifest(&cut.manifest, identity).unwrap();
    let raw = encode(&cut.manifest).unwrap();
    let manifest = dir.join(format!("{prefix}manifest.json"));
    private_write(&manifest, &raw);
    let bootstrap = dir.join(format!("{prefix}bootstrap.sse"));
    private_write(
        &bootstrap,
        format!(
            "event: quipu.asof\ndata: {}\n\n",
            json!({"manifest":cut.manifest,"records":records,"manifest_signature":signature})
        )
        .as_bytes(),
    );
    json!({"primary_url":"http://127.0.0.1:1","graph":GRAPH,"principal":"fixture-principal", "replication_credential_file":dir.join("replicate-token"), "store_id":cut.manifest.source.store_id,"log_epoch":cut.manifest.source.log_epoch,"scope_digest":cut.manifest.scope_digest,"policy_digest":cut.manifest.policy_digest,"stream_key":identity.public_key_hex(),"manifest":manifest,"manifest_sha256":super::super::attest::sha256_hex(&raw),"bootstrap":bootstrap,"socket":dir.join("read.sock"),"max_freshness_ms":5000})
}
fn private_write(path: &Path, bytes: &[u8]) {
    fs::write(path, bytes).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}
impl Fixture {
    fn new() -> Self {
        Self::with_destination(quipu::share_scrub::ShareDestination::Outward)
    }

    fn with_destination(destination: quipu::share_scrub::ShareDestination) -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let mut source = QuipuBackend::in_memory(GRAPH).unwrap();
        source
            .store()
            .graph_create(&vocab::ephemeral_graph(GRAPH))
            .unwrap();
        let id = engine::create(
            &mut source,
            &context(),
            &CreateReq {
                title: "before".into(),
                ..Default::default()
            },
        )
        .unwrap()
        .0
        .id;
        let doc = Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).unwrap();
        let key = Ed25519KeyPair::from_pkcs8(doc.as_ref()).unwrap();
        let identity = Arc::new(SigningIdentity::new(key, "fixture"));
        let c = pinned_packet(dir.path(), "", &source, &identity, destination);
        let config_path = dir.path().join("consumer.json");
        private_write(&config_path, &encode(&c).unwrap());
        let cfg = super::super::config::resolve(&super::super::config::Inputs {
            cwd: dir.path().into(),
            flag_url: Some("http://127.0.0.1:1".into()),
            flag_graph: Some(GRAPH.into()),
            ..Default::default()
        })
        .unwrap();
        let config = Config::load(&config_path, &cfg).unwrap();
        let mut board = config.bootstrap().unwrap();
        let req = board.stream_request().unwrap();
        let (session, open) = Session::open(
            source.store(),
            &req,
            "fixture-session".into(),
            identity.clone(),
        )
        .unwrap();
        board.apply_frame(open.event, &open.data, 1).unwrap();
        Self {
            _dir: dir,
            config_path,
            config,
            cfg,
            board,
            source,
            session,
            identity,
            challenge_calls: 0,
            id,
        }
    }
    fn prove(&mut self, nonce: u8, now: u64) {
        self.challenge_calls += 1;
        self.board.challenge([nonce; 16], now).unwrap();
        let (frames, answered) = self
            .session
            .poll(self.source.store(), 100, Some([nonce; 16]))
            .unwrap();
        assert!(answered);
        for frame in frames {
            self.board
                .apply_frame(frame.event, &frame.data, now + 1)
                .unwrap();
        }
    }
    fn request(&self, args: &[&str]) -> Request {
        request_for(&self.config, args)
    }
}
/// What a client of this packet sends for `args`.
fn request_for(c: &Config, args: &[&str]) -> Request {
    let cli = Cli::try_parse_from(args).unwrap();
    let values = match &cli.command {
        Command::List(a) => serde_json::to_value(a),
        Command::Ready(a) => serde_json::to_value(a),
        Command::Show(a) => serde_json::to_value(a),
        Command::Blocked(a) => serde_json::to_value(a),
        _ => panic!("read only"),
    }
    .unwrap();
    Request {
        version: 1,
        primary_url: c.primary_url.clone(),
        graph: GRAPH.into(),
        principal: c.principal.clone(),
        command: cli.command.name().into(),
        args: values,
        json: true,
        format: None,
        actor: context().actor,
        now: context().now,
        max_ms: 5000,
        park_ms: None,
        typed_directive: None,
        debug_phases: false,
        diagnostic: None,
    }
}

/// The projection cannot see typed Directive links, so its ready rows say the
/// ordering is partial; the source store sees every graph and does not. Check
/// that marker, then compare the rest exactly.
fn unmark_partial(cli: &Cli, stdout: &str) -> String {
    if !matches!(cli.command, Command::Ready(_)) {
        return stdout.to_string();
    }
    // Text output carries no per-row marker (the warning goes to stderr).
    let Ok(mut rows) = serde_json::from_str::<Value>(stdout) else {
        return stdout.to_string();
    };
    for row in rows.as_array_mut().unwrap() {
        let marker = row.as_object_mut().unwrap().remove("directive_ordering");
        assert_eq!(marker, Some(json!("partial")), "{row}");
    }
    rows.to_string()
}

#[test]
fn ready_hauls_is_opt_in_on_the_reader_wire() {
    let mut f = Fixture::new();
    let plain = f.request(&["sd", "ready"]);
    assert!(plain.args.get("hauls").is_none());
    let request = f.request(&["sd", "ready", "--hauls"]);
    assert_eq!(request.args["hauls"], true);

    let ids: Vec<_> = ["Head", "Tail"]
        .into_iter()
        .map(|title| {
            engine::create(
                &mut f.source,
                &context(),
                &CreateReq {
                    title: title.into(),
                    labels: vec!["repo:example/project".into()],
                    ..Default::default()
                },
            )
            .unwrap()
            .0
            .id
        })
        .collect();
    let group = crate::haul::create(
        &mut f.source,
        &context(),
        "Group",
        &ids,
        &[],
        crate::haul::Config::default().plan(),
    )
    .unwrap();
    f.prove(1, 3);
    let got = render(&mut f.board, &f.config, &f.cfg, request, 4).unwrap();
    let rows: Vec<Value> = serde_json::from_str(&got.result.stdout).unwrap();
    assert_eq!(rows.len(), 2);
    let row = rows.iter().find(|r| r["id"] == group.id).unwrap();
    assert_eq!(row["bound_members"][0]["id"], ids[0]);
    assert_eq!(row["bound_members"][1]["id"], ids[1]);
}

#[test]
fn ready_selection_excludes_reservations_and_tracks_signed_prerequisite_changes() {
    use crate::quipu_backend::ReadPhase;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static QUERIES: AtomicUsize = AtomicUsize::new(0);
    let mut f = Fixture::new();
    let select = |f: &mut Fixture, now, queries| {
        let (ids, _, _) = f
            .board
            .read(now, MAX_FRESH_MS, |backend, _| {
                backend.set_read_observer(Some(|phase, begin| {
                    if begin && matches!(phase, ReadPhase::SelectionQuery) {
                        QUERIES.fetch_add(1, Ordering::Relaxed);
                    }
                }));
                backend.ready_ids(None)
            })
            .unwrap();
        assert_eq!(QUERIES.swap(0, Ordering::Relaxed), queries);
        assert_eq!(ids, f.source.ready_ids(None).unwrap());
        ids
    };
    // A scan for the first read, and for the first label and edge, whose terms
    // the scan before them did not know. Other commits need none.
    let prove_and_check = |f: &mut Fixture, nonce, now, scans, expected: &str| {
        f.prove(nonce, now);
        let ids = [expected];
        assert_eq!(select(f, now + 1, scans), ids);
        assert_eq!(select(f, now + 2, 0), ids);
    };
    let prerequisite = f.id.clone();
    prove_and_check(&mut f, 1, 3, 1, &prerequisite);
    engine::create(
        &mut f.source,
        &context(),
        &CreateReq {
            title: "reservation".into(),
            labels: vec!["other".into(), vocab::DEPLOY_OPERATION.into()],
            ..Default::default()
        },
    )
    .unwrap();
    let waiting = engine::create(
        &mut f.source,
        &context(),
        &CreateReq {
            title: "waiting".into(),
            ..Default::default()
        },
    )
    .unwrap()
    .0
    .id;
    engine::dep_add(&mut f.source, &context(), &waiting, &prerequisite, "blocks").unwrap();
    prove_and_check(&mut f, 2, 1503, 1, &prerequisite);

    let ids = std::slice::from_ref(&prerequisite);
    engine::close(&mut f.source, &context(), ids, Some("done"), false).unwrap();
    prove_and_check(&mut f, 3, 3003, 0, &waiting);

    engine::reopen(&mut f.source, &context(), ids, None).unwrap();
    prove_and_check(&mut f, 4, 4503, 0, &prerequisite);

    engine::close(&mut f.source, &context(), ids, Some("done"), false).unwrap();
    prove_and_check(&mut f, 5, 6003, 0, &waiting);
}

#[test]
fn warm_ready_refuses_expired_proof_until_renewed() {
    use crate::quipu_backend::ReadPhase;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static READS: AtomicUsize = AtomicUsize::new(0);
    let mut f = Fixture::new();
    f.prove(1, 3);
    f.board
        .read(4, MAX_FRESH_MS, |backend, _| {
            backend.set_read_observer(Some(|phase, begin| {
                if begin && matches!(phase, ReadPhase::FactsRead) {
                    READS.fetch_add(1, Ordering::Relaxed);
                }
            }));
            Ok(())
        })
        .unwrap();

    let ready = |f: &mut Fixture, now| {
        let request = f.request(&["sd", "ready", "--limit", "5"]);
        render(&mut f.board, &f.config, &f.cfg, request, now).map(|reply| {
            assert_eq!(reply.result.code, 0);
            serde_json::from_str::<Vec<Value>>(&reply.result.stdout).unwrap()
        })
    };
    let rows = ready(&mut f, 4).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["id"], f.id);
    assert_eq!(rows[0]["title"], "before");
    let cold = READS.swap(0, Ordering::Relaxed);
    assert!(cold > 0);
    assert_eq!(ready(&mut f, 5).unwrap(), rows);
    assert_eq!(READS.load(Ordering::Relaxed), 0, "cold reads: {cold}");

    let expired = 3 + MAX_FRESH_MS + 1;
    let assert_expired = |f: &mut Fixture, now| {
        assert!(f.board.staleness_bound(now).unwrap() > MAX_FRESH_MS);
        let error = ready(f, now).unwrap_err();
        assert_eq!(error.kind, crate::error::ErrorKind::Refused);
        assert_eq!(error.message, "replica bounded freshness is UNKNOWN");
    };
    assert_expired(&mut f, expired);
    let heartbeat = f.session.heartbeat();
    f.board
        .apply_frame(heartbeat.event, &heartbeat.data, expired + 1)
        .unwrap();
    assert_expired(&mut f, expired + 2);

    f.prove(2, expired + 3);
    assert_eq!(ready(&mut f, expired + 4).unwrap(), rows);
}

#[test]
fn ready_reuses_facts_across_heartbeat_and_renewed_proof() {
    use crate::quipu_backend::ReadPhase;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static READS: AtomicUsize = AtomicUsize::new(0);
    let mut f = Fixture::new();
    f.prove(1, 3);
    f.board
        .read(4, 5000, |backend, _| {
            backend.set_read_observer(Some(|phase, begin| {
                if begin && matches!(phase, ReadPhase::FactsRead) {
                    READS.fetch_add(1, Ordering::Relaxed);
                }
            }));
            Ok(())
        })
        .unwrap();
    let ready = |f: &mut Fixture, now| {
        let r = f.request(&["sd", "ready", "--limit", "5"]);
        render(&mut f.board, &f.config, &f.cfg, r, now)
            .unwrap()
            .result
            .stdout
    };
    let first = ready(&mut f, 4);
    let cold = READS.swap(0, Ordering::Relaxed);
    assert!(cold > 0);
    let heartbeat = f.session.heartbeat();
    f.board
        .apply_frame(heartbeat.event, &heartbeat.data, 5)
        .unwrap();
    f.prove(2, 1503);
    assert_eq!(ready(&mut f, 1504), first);
    assert_eq!(
        READS.swap(0, Ordering::Relaxed),
        0,
        "cold read took {cold} fact reads"
    );

    engine::update(
        &mut f.source,
        &context(),
        std::slice::from_ref(&f.id),
        &UpdateReq {
            title: Some("changed title".into()),
            ..Default::default()
        },
    )
    .unwrap();
    f.prove(3, 3003);
    assert!(ready(&mut f, 3004).contains("changed title"));
    assert!(READS.load(Ordering::Relaxed) > 0);
}

#[test]
fn actual_shared_applier_renders_existing_board_plate_ready_and_show_outputs() {
    let mut f = Fixture::new();
    let r = f.request(&["sd", "list"]);
    assert!(render(&mut f.board, &f.config, &f.cfg, r, 1).is_err());
    let heartbeat = f.session.heartbeat();
    f.board
        .apply_frame(heartbeat.event, &heartbeat.data, 2)
        .unwrap();
    let r = f.request(&["sd", "ready"]);
    assert!(render(&mut f.board, &f.config, &f.cfg, r, 2).is_err());
    f.prove(1, 3);
    for args in [
        vec!["sd", "--json", "list"],
        vec!["sd", "--json", "ready"],
        vec!["sd", "--json", "blocked"],
        vec!["sd", "--json", "show", f.id.as_str()],
        vec!["sd", "--json", "list", "--assignee", "reader"],
    ] {
        let r = f.request(&args);
        let got = render(&mut f.board, &f.config, &f.cfg, r, 4).unwrap();
        let cli = Cli::try_parse_from(args).unwrap();
        let expected = super::super::dispatch(&cli, &f.cfg, &context(), &mut f.source).unwrap();
        assert_eq!(unmark_partial(&cli, &got.result.stdout), expected.stdout);
        assert_eq!(got.result.code, expected.code);
        assert_eq!(got.source_tx, f.source.snapshot(None).unwrap().tx);
    }
    engine::update(
        &mut f.source,
        &context(),
        std::slice::from_ref(&f.id),
        &UpdateReq {
            title: Some("after push".into()),
            assignee: Some("reader".into()),
            ..Default::default()
        },
    )
    .unwrap();
    f.prove(2, 5);
    for _ in 0..20 {
        let r = f.request(&["sd", "list", "--assignee", "reader"]);
        let got = render(&mut f.board, &f.config, &f.cfg, r, 6).unwrap();
        assert!(got.result.stdout.contains("after push"));
    }
}

#[test]
#[ignore = "large signed replica timing qualification; run explicitly"]
fn large_signed_replica_read_latency() {
    use crate::vocab::term;
    use quipu::{Datum, Op, Value as QValue};
    let mut f = Fixture::new();
    let store = f.source.store();
    let graph = store.lookup(GRAPH).unwrap().unwrap();
    let ty = store.intern(vocab::RDF_TYPE).unwrap();
    let class = store.intern(&term::work_item()).unwrap();
    let status = store.intern(&term::status()).unwrap();
    let id = store.intern(&term::identifier()).unwrap();
    let title = store.intern(&term::name()).unwrap();
    let label = store.intern(&term::label()).unwrap();
    let blocker = store.intern(&term::blocked_on()).unwrap();
    let mut facts = Vec::new();
    let items: usize = std::env::var("SEEDS_PROFILE_ITEMS")
        .ok()
        .map(|v| v.parse().unwrap())
        .unwrap_or(7000);
    for n in 0..items {
        let entity = store
            .intern(&vocab::item_iri(&format!("sd-load-{n:05}")))
            .unwrap();
        let mut fields = vec![
            (ty, QValue::Ref(class)),
            (status, QValue::Str("open".into())),
            (id, QValue::Str(format!("sd-load-{n:05}"))),
            (title, QValue::Str(format!("Synthetic item {n}"))),
            (label, QValue::Str(format!("group-{}", n % 8))),
        ];
        if n % 3 == 1 {
            let parent = store
                .intern(&vocab::item_iri(&format!("sd-load-{:05}", n - 1)))
                .unwrap();
            fields.push((blocker, QValue::Ref(parent)));
        }
        facts.extend(fields.into_iter().map(|(attribute, value)| Datum {
            entity,
            attribute,
            value,
            valid_from: context().now,
            valid_to: None,
            op: Op::Assert,
        }));
    }
    let comments: usize = std::env::var("SEEDS_PROFILE_COMMENTS")
        .ok()
        .map(|v| v.parse().unwrap())
        .unwrap_or(items * 2);
    let comment_on = store.intern(&term::comment_on()).unwrap();
    let text = store.intern("https://schema.org/text").unwrap();
    let parent = store.intern(&vocab::item_iri(&f.id)).unwrap();
    for n in 0..comments {
        let entity = store.intern(&format!("urn:test:comment:{n}")).unwrap();
        for (attribute, value) in [
            (comment_on, QValue::Ref(parent)),
            (text, QValue::Str("Synthetic comment body ".repeat(16))),
        ] {
            facts.push(Datum {
                entity,
                attribute,
                value,
                valid_from: context().now,
                valid_to: None,
                op: Op::Assert,
            });
        }
    }
    eprintln!(
        "qualification fixture: {items} items, {comments} comments, {} facts",
        facts.len()
    );
    // Keep each signed update small enough for a single proof round.
    let mut now = 4;
    for batch in facts.chunks(5000) {
        f.source
            .store_mut()
            .transact_to_graph(batch, &context().now, None, None, graph)
            .unwrap();
        f.prove(u8::try_from(f.challenge_calls + 1).unwrap(), now - 1);
        now += 2;
    }
    let mut previous = None;
    for (command, format, state) in [
        ("ready", "json", "cold"),
        ("list", "json", "after-ready"),
        ("ready", "text", "renewed"),
        ("list", "json", "warm"),
        ("ready", "json", "warm"),
        ("ready", "text", "renewed"),
        ("list", "json", "warm"),
        ("ready", "json", "warm"),
        ("ready", "text", "renewed"),
        ("ready", "json", "invalidated"),
        ("ready", "json", "repeated"),
        ("ready", "json", "preselected"),
        ("ready", "json", "repeated"),
    ] {
        // Make ready the first read after a real incremental transaction.
        if matches!(state, "invalidated" | "preselected") {
            let change = Datum {
                entity: parent,
                attribute: label,
                value: QValue::Str(format!("qualification-{state}")),
                valid_from: context().now,
                valid_to: None,
                op: Op::Assert,
            };
            f.source
                .store_mut()
                .transact_to_graph(&[change], &context().now, None, None, graph)
                .unwrap();
        }
        // The periodic probe runs across proof renewals even on a quiet board.
        if matches!(state, "renewed" | "invalidated" | "preselected") {
            now += super::CHALLENGE_INTERVAL_MS;
            f.prove(u8::try_from(f.challenge_calls + 1).unwrap(), now - 1);
        }
        // The selection spans include deferred and blocked candidates too.
        // Isolate them after a second write without warming entity facts.
        if state == "preselected" {
            let (ids, _, _) = f
                .board
                .read(now, 5000, |backend, _| {
                    let started = Instant::now();
                    let ids = backend.ready_ids(None)?;
                    eprintln!("ready ids only: {} ms", started.elapsed().as_millis());
                    Ok(ids)
                })
                .unwrap();
            let started = Instant::now();
            assert_eq!(ids, f.source.ready_ids(None).unwrap());
            eprintln!(
                "direct ready ids only: {} ms",
                started.elapsed().as_millis()
            );
        }
        let args = ["sd", "--format", format, command, "--limit", "5"];
        let mut request = f.request(&args);
        request.json = format == "json";
        request.format = Some(format.into());
        let challenges_before = f.challenge_calls;
        f.board.debug_phases(command == "ready");
        let phases = (command == "ready").then(debug_phases::Capture::new);
        let started = Instant::now();
        let capture = super::super::list_spans::ReaderCapture::new();
        let got = render(&mut f.board, &f.config, &f.cfg, request, now).unwrap();
        let elapsed = started.elapsed();
        if let Some(phases) = phases {
            let sample = phases.finish(Duration::ZERO, Duration::ZERO, elapsed, Duration::ZERO);
            eprintln!("ready {state} {}", serde_json::to_string(&sample).unwrap());
            if format == "json" {
                let output = encode(&got.result).unwrap();
                if matches!(state, "warm" | "repeated") {
                    assert_eq!(previous.as_ref(), Some(&output));
                }
                previous = Some(output);
            }
        } else {
            eprintln!("{}", capture.line().unwrap_or_default());
        }
        drop(capture);
        eprintln!(
            "{}",
            memory_line(&fs::read_to_string("/proc/self/status").unwrap())
        );
        let cli = Cli::try_parse_from(args).unwrap();
        let expected = super::super::dispatch(&cli, &f.cfg, &context(), &mut f.source).unwrap();
        assert_eq!(unmark_partial(&cli, &got.result.stdout), expected.stdout);
        assert_eq!(f.challenge_calls - challenges_before, 0);
        eprintln!(
            "synthetic signed replica {command} {format} {state}: {} ms; warm_read_challenges=0",
            elapsed.as_millis()
        );
    }
    let request = f.request(&["sd", "ready", "--limit", "5"]);
    assert!(render(&mut f.board, &f.config, &f.cfg, request, now + 5000).is_err());
}

#[test]
fn missing_expired_disconnected_and_changed_bindings_never_return_an_empty_board() {
    let mut f = Fixture::new();
    f.prove(1, 3);
    for field in [
        "source",
        "graph",
        "principal",
        "command",
        "version",
        "budget",
    ] {
        let mut r = f.request(&["sd", "list"]);
        match field {
            "source" => r.primary_url.push_str("/foreign"),
            "graph" => r.graph = "urn:foreign".into(),
            "principal" => r.principal = "other".into(),
            "command" => r.command = "create".into(),
            "version" => r.version = 2,
            _ => r.max_ms = 5001,
        }
        assert!(
            render(&mut f.board, &f.config, &f.cfg, r, 4).is_err(),
            "{field}"
        );
    }
    let r = f.request(&["sd", "list"]);
    assert!(render(&mut f.board, &f.config, &f.cfg, r, 5004).is_err());
    f.board.disconnect();
    let r = f.request(&["sd", "ready"]);
    assert!(render(&mut f.board, &f.config, &f.cfg, r, 5).is_err());
    f.board.clock_discontinuity();
    let r = f.request(&["sd", "list"]);
    assert!(render(&mut f.board, &f.config, &f.cfg, r, 5).is_err());
}

#[test]
fn accepted_ipc_waits_for_delayed_frame_without_blocking_the_listener() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("delayed.sock");
    let listener = UnixListener::bind(&path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut client = UnixStream::connect(&path).unwrap();
    let (mut accepted, _) = listener.accept().unwrap();
    let writer = thread::spawn(move || {
        thread::sleep(Duration::from_millis(50));
        send(&mut client, &json!({"delayed": "complete"}), MAX_REQUEST).unwrap();
    });
    // On Darwin this stream inherits nonblocking mode from the listener.
    // The production setup must wait for the actual frame, not refuse at once.
    timeout(&accepted).unwrap();
    let value: Value = receive(&mut accepted, MAX_REQUEST).unwrap();
    assert_eq!(value, json!({"delayed": "complete"}));
    writer.join().unwrap();
    assert!(matches!(listener.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock));
}

#[test]
fn actual_private_ipc_preserves_json_and_charges_client_roundtrip() {
    let mut f = Fixture::new();
    f.prove(1, 3);
    let request = f.request(&["sd", "list"]);
    let reply = render(&mut f.board, &f.config, &f.cfg, request, 4).unwrap();
    let expected = reply.result.stdout.clone();
    let listener = UnixListener::bind(&f.config.socket).unwrap();
    fs::set_permissions(&f.config.socket, fs::Permissions::from_mode(0o600)).unwrap();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        timeout(&stream).unwrap();
        let r: Request = receive(&mut stream, MAX_REQUEST).unwrap();
        assert_eq!(r.command, "list");
        send(&mut stream, &Ok::<_, String>(reply), MAX_REPLY).unwrap();
    });
    let cli = Cli::try_parse_from(["sd", "--json", "list"]).unwrap();
    let got = read(&cli, &f.cfg, &context(), &f.config_path).unwrap();
    assert_eq!(got.stdout, expected);
    assert!(got.stderr.contains("push read source tx"));
    server.join().unwrap();
}

#[test]
fn cli_configured_read_has_no_primary_fallback_and_mutations_are_not_ipc_operations() {
    let f = Fixture::new();
    let mut cfg = f.cfg.clone();
    cfg.read_stream_config = Some(f.config_path);
    let cli = Cli::try_parse_from(["sd", "list"]).unwrap();
    let error = super::super::run_with(&cli, &cfg).unwrap_err();
    assert!(
        error.message.contains("push read UNKNOWN")
            && error.message.contains("no primary polling fallback")
    );
    for args in [
        vec!["sd", "create", "x"],
        vec!["sd", "update", "sd-a", "--claim"],
        vec!["sd", "close", "sd-a"],
    ] {
        let cli = Cli::try_parse_from(args).unwrap();
        assert!(cli.command.writes());
        assert!(!eligible(&cli.command));
    }
}

#[test]
fn pinned_input_checks_refuse_modified_manifest_and_unsafe_socket_or_packet() {
    let mut f = Fixture::new();
    assert!(run(&f.cfg, &f.config_path, true, None).is_ok());
    fs::write(&f.config.manifest, b"{}").unwrap();
    assert!(run(&f.cfg, &f.config_path, true, None).is_err());
    fs::set_permissions(&f.config_path, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(Config::load(&f.config_path, &f.cfg).is_err());
    fs::set_permissions(&f.config_path, fs::Permissions::from_mode(0o600)).unwrap();
    f.cfg.location = Location::Url("https://other.invalid".into());
    assert!(Config::load(&f.config_path, &f.cfg).is_err());
}

#[test]
fn sse_envelope_preserves_payload_and_rejects_truncation_or_extra_fields() {
    let good = b": heartbeat\r\nevent: quipu.replicate.coverage\r\ndata: {\r\ndata: }\r\n\r\n";
    assert_eq!(
        Frames::new(&good[..]).next_frame().unwrap(),
        Some(("quipu.replicate.coverage".into(), "{\n}".into()))
    );
    // Quipu's barrier frames carry a standard SSE cursor id (exact shape of a
    // real /share/asof commit frame: id line first). It is discarded.
    let barrier = b"event: quipu.asof.commit\nid: 1311146\ndata: {\"source_tx\":1311146}\n\n";
    assert_eq!(
        Frames::new(&barrier[..]).next_frame().unwrap(),
        Some(("quipu.asof.commit".into(), "{\"source_tx\":1311146}".into()))
    );
    let id_first = b"id: 7\r\nevent: quipu.changes.commit\r\ndata: {}\r\n\r\nevent: quipu.replicate.coverage\ndata: {}\n\n";
    let mut frames = Frames::new(&id_first[..]);
    assert_eq!(
        frames.next_frame().unwrap(),
        Some(("quipu.changes.commit".into(), "{}".into()))
    );
    // The id is per envelope: the next frame may omit it.
    assert_eq!(
        frames.next_frame().unwrap(),
        Some(("quipu.replicate.coverage".into(), "{}".into()))
    );
    assert_eq!(frames.next_frame().unwrap(), None);
    for bad in [
        "event: x\ndata: {}",
        "event: x\nid: unsigned\ndata: {}\n\n",
        "event: x\nid: 1\nid: 2\ndata: {}\n\n",
        "event: x\nid: -1\ndata: {}\n\n",
        "event: x\nid:\ndata: {}\n\n",
        "event: x\nid: 99999999999999999999\ndata: {}\n\n",
        "event: x\nid: 1 \ndata: {}\n\n",
        "id: 5\n\n",
        "event: x\nretry: 10\ndata: {}\n\n",
        "data: {}\n\n",
        "event: x\nevent: y\ndata: {}\n\n",
    ] {
        assert!(Frames::new(bad.as_bytes()).next_frame().is_err(), "{bad}");
    }
}
#[test]
fn projection_query_preserves_rows_and_refuses_uncovered_scope() {
    let mut f = Fixture::new();
    f.prove(1, 10);
    let query = format!("SELECT ?title WHERE {{ GRAPH <{GRAPH}> {{ ?s <https://schema.org/name> ?title }} }} LIMIT 10");
    let request = Request {
        version: 1,
        primary_url: f.config.primary_url.clone(),
        graph: GRAPH.into(),
        principal: f.config.principal.clone(),
        command: "read-stream-query".into(),
        args: json!({"query":query}),
        json: true,
        format: None,
        actor: "reader".into(),
        now: context().now,
        max_ms: 5000,
        park_ms: None,
        typed_directive: None,
        debug_phases: false,
        diagnostic: None,
    };
    let result = render(&mut f.board, &f.config, &f.cfg, request, 11).unwrap();
    let value: Value = serde_json::from_str(&result.result.stdout).unwrap();
    assert_eq!(value["count"], 1);
    assert_eq!(value["rows"][0]["title"], "before");
    for text in [
        "SELECT * WHERE { ?s ?p ?o }",
        "SELECT * WHERE { GRAPH <urn:foreign> { ?s ?p ?o } }",
        "SELECT * WHERE { GRAPH ?g { ?s ?p ?o } }",
        "SELECT * FROM <urn:test:ipc-board> WHERE { ?s ?p ?o }",
        "ASK { SERVICE <https://remote.example> { ?s ?p ?o } }",
        "ASK { GRAPH <urn:test:ipc-board> { ?s ?p ?o FILTER EXISTS { GRAPH <urn:foreign> { ?a ?b ?c } } } }",
        "SELECT (EXISTS { GRAPH <urn:foreign> { ?a ?b ?c } } AS ?x) WHERE {}",
        "INSERT DATA { <urn:a> <urn:b> <urn:c> }",
        "CONSTRUCT { ?s ?p ?o } WHERE { GRAPH <urn:test:ipc-board> { ?s ?p ?o } }",
    ] {
        assert!(query_scope::evaluate(&f.source,GRAPH,0,text).is_err(),"admitted {text}");
    }
}

#[test]
fn private_inputs_refuse_fifo_symlink_and_growth_before_reading() {
    let dir = tempfile::tempdir().unwrap();
    let fifo = dir.path().join("fifo");
    let name = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    let start = Instant::now();
    assert!(private_file(&fifo, 1024).is_err());
    assert!(start.elapsed() < Duration::from_secs(1));
    let file = dir.path().join("file");
    fs::write(&file, b"1234").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&file, &link).unwrap();
    assert!(private_file(&link, 1024).is_err());
    assert!(private_file(&file, 3).is_err());
    assert_eq!(private_file(&file, 4).unwrap(), b"1234");
}

#[test]
fn internal_destination_bootstrap_preserves_strict_manifest_validation() {
    let mut fx = Fixture::with_destination(quipu::share_scrub::ShareDestination::Internal);
    let mut manifest: Value =
        serde_json::from_slice(&fs::read(&fx.config.manifest).unwrap()).unwrap();
    assert_eq!(manifest["destination"], "internal");
    assert!(fx.config.bootstrap().is_ok());

    // The new wire fields are understood; arbitrary extensions remain refused
    // even when the operator's byte pin matches the changed input.
    manifest["unrecognized_extension"] = json!(true);
    let bytes = serde_json::to_vec(&manifest).unwrap();
    fs::write(&fx.config.manifest, &bytes).unwrap();
    fx.config.manifest_sha256 = super::super::attest::sha256_hex(&bytes);
    let error = fx.config.bootstrap().err().unwrap().to_string();
    assert!(error.contains("invalid bounded protocol input"), "{error}");
}

#[test]
fn unsigned_bootstrap_refusal_names_the_applier_reason() {
    // quipu 0.18.1 served pooled cuts with `"manifest_signature": null`
    // (aegis-xdvg.4). The applier refuses the bootstrap frame; the operator must
    // see why, not only the later generic "replica bootstrap is incomplete".
    let fx = Fixture::new();
    let raw = fs::read_to_string(&fx.config.bootstrap).unwrap();
    let data = raw
        .strip_prefix("event: quipu.asof\ndata: ")
        .and_then(|s| s.strip_suffix("\n\n"))
        .unwrap();
    let mut frame: Value = serde_json::from_str(data).unwrap();
    frame["manifest_signature"] = Value::Null;
    fs::write(
        &fx.config.bootstrap,
        format!("event: quipu.asof\ndata: {frame}\n\n"),
    )
    .unwrap();
    let error = fx.config.bootstrap().err().unwrap().to_string();
    assert!(error.contains("bootstrap refused"), "{error}");
    assert!(error.contains("signed admitted descriptor"), "{error}");
}

#[test]
fn bootstrap_streams_up_to_the_cut_ceiling_and_still_refuses_bad_input() {
    // A measured full-board cut is ~0.8 GB; the old 256 MiB in-memory read
    // refused it outright. The ceiling now matches the server's cut spool quota.
    const { assert!(MAX_BOOTSTRAP >= 8 * 1024 * 1024 * 1024) };
    const { assert!(MAX_BOOTSTRAP > 256 * 1024 * 1024) };
    let fx = Fixture::new();
    let len = fs::metadata(&fx.config.bootstrap).unwrap().len();
    // Exactly at the ceiling streams to a complete, requestable board.
    let board = fx.config.bootstrap_bounded(len).unwrap();
    assert!(board.stream_request().is_ok());
    // One byte over the ceiling refuses before reading any frame.
    assert!(fx.config.bootstrap_bounded(len - 1).is_err());
    // A truncated bootstrap is never an empty success, streamed or not.
    let full = fs::read(&fx.config.bootstrap).unwrap();
    fs::write(&fx.config.bootstrap, &full[..full.len() / 2]).unwrap();
    assert!(fx.config.bootstrap_bounded(MAX_BOOTSTRAP).is_err());
    // A bootstrap with an extra trailing frame fragment is refused, not applied.
    let mut grown = full.clone();
    grown.extend_from_slice(b"event: quipu.asof\ndata: {}");
    fs::write(&fx.config.bootstrap, &grown).unwrap();
    assert!(fx.config.bootstrap_bounded(MAX_BOOTSTRAP).is_err());
    // Restored exact bytes stream again.
    fs::write(&fx.config.bootstrap, &full).unwrap();
    assert!(fx.config.bootstrap_bounded(MAX_BOOTSTRAP).is_ok());
}

#[test]
fn replication_credential_is_separate_rotated_and_never_falls_back() {
    let f = Fixture::new();
    let file = &f.config.replication_credential_file;
    fs::write(file, b"replication-fixture-one\n").unwrap();
    fs::set_permissions(file, fs::Permissions::from_mode(0o600)).unwrap();
    let transport = transport::Transport::new(&f.cfg, &f.config).unwrap();
    let first = transport.request("/replicate/stream").unwrap();
    assert_eq!(
        first.header("Authorization"),
        Some("Bearer replication-fixture-one")
    );
    assert!(first.header(super::super::attest::HEADER).is_none());
    assert!(transport.request("/query").is_err());
    assert!(transport.request("/update").is_err());
    assert!(transport.request("/identity").is_err());
    fs::write(file, b"replication-fixture-two\r\n").unwrap();
    assert_eq!(
        transport
            .request("/replicate/challenge")
            .unwrap()
            .header("Authorization"),
        Some("Bearer replication-fixture-two")
    );
    for bytes in [
        b"".as_slice(),
        b"one\ntwo",
        b"bad\r\nHeader: value",
        b"\xff",
    ] {
        fs::write(file, bytes).unwrap();
        assert!(transport.request("/replicate/challenge").is_err());
    }
    fs::write(file, b"valid-fixture").unwrap();
    fs::set_permissions(file, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(transport.request("/replicate/challenge").is_err());
    fs::remove_file(file).unwrap();
    assert!(transport.request("/replicate/challenge").is_err());
}

#[test]
fn replication_wire_uses_only_dedicated_bearer_and_does_not_follow_redirects() {
    use std::net::TcpListener;
    let mut f = Fixture::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    f.config.primary_url = format!("http://{}", listener.local_addr().unwrap());
    f.cfg.location = Location::Url(f.config.primary_url.clone());
    fs::write(&f.config.replication_credential_file, b"wire-fixture").unwrap();
    fs::set_permissions(
        &f.config.replication_credential_file,
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    let destination = TcpListener::bind("127.0.0.1:0").unwrap();
    destination.set_nonblocking(true).unwrap();
    let redirect = format!("http://{}/query", destination.local_addr().unwrap());
    let server = thread::spawn(move || {
        let mut paths = Vec::new();
        for response in ["HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string(),
            format!("HTTP/1.1 307 Temporary Redirect\r\nLocation: {redirect}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")] {
            let (mut peer,_)=crate::native::test_tcp::accept_until(&listener, std::time::Instant::now()+Duration::from_secs(2), || false).unwrap().unwrap();
            peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut request=BufReader::new(peer.try_clone().unwrap());
            let mut headers=String::new();
            loop { let mut line=String::new(); request.read_line(&mut line).unwrap();
                headers.push_str(&line); if line=="\r\n" {break;} }
            assert!(headers.to_ascii_lowercase().contains("authorization: bearer wire-fixture\r\n"));
            assert!(!headers.to_ascii_lowercase().contains("x-quipu-attest:"));
            paths.push(headers.lines().next().unwrap().to_string());
            let mut body=[0;2];request.read_exact(&mut body).unwrap();assert_eq!(&body,b"{}");
            peer.write_all(response.as_bytes()).unwrap();
        }
        paths
    });
    let transport = transport::Transport::new(&f.cfg, &f.config).unwrap();
    assert!(transport
        .request("/replicate/stream")
        .unwrap()
        .send_bytes(b"{}")
        .is_err());
    let redirected = transport
        .request("/replicate/challenge")
        .unwrap()
        .send_bytes(b"{}");
    assert!(redirected.is_err() || redirected.unwrap().status() == 307);
    assert_eq!(
        server.join().unwrap(),
        vec![
            "POST /replicate/stream HTTP/1.1",
            "POST /replicate/challenge HTTP/1.1"
        ]
    );
    assert!(matches!(destination.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
}

#[test]
fn demo_cli_push_projection_without_primary_queries() {
    use std::net::TcpListener;
    let mut f = Fixture::new();
    let primary = TcpListener::bind("127.0.0.1:0").unwrap();
    primary.set_nonblocking(true).unwrap();
    // Positive control: this listener really observes the configured destination.
    let control = std::net::TcpStream::connect(primary.local_addr().unwrap()).unwrap();
    let until = std::time::Instant::now() + Duration::from_secs(2);
    let (observed, _) = crate::native::test_tcp::accept_until(&primary, until, || false)
        .unwrap()
        .unwrap();
    drop(observed);
    drop(control);
    f.config.primary_url = format!("http://{}", primary.local_addr().unwrap());
    f.cfg.location = Location::Url(f.config.primary_url.clone());
    f.cfg.read_stream_config = Some(f.config_path.clone());
    let mut packet: Value = decode(&fs::read(&f.config_path).unwrap()).unwrap();
    packet["primary_url"] = json!(f.config.primary_url);
    fs::write(&f.config_path, encode(&packet).unwrap()).unwrap();
    f.prove(1, 3);
    let listener = UnixListener::bind(&f.config.socket).unwrap();
    fs::set_permissions(&f.config.socket, fs::Permissions::from_mode(0o600)).unwrap();
    let (replies, rx) = mpsc::sync_channel::<Reply>(1);
    let server = thread::spawn(move || {
        for reply in rx {
            let (mut stream, _) = listener.accept().unwrap();
            timeout(&stream).unwrap();
            let request: Request = receive(&mut stream, MAX_REQUEST).unwrap();
            assert_eq!(request.command, "list");
            send(&mut stream, &Ok::<_, String>(reply), MAX_REPLY).unwrap();
        }
    });
    let cli = Cli::try_parse_from(["sd", "--json", "list"]).unwrap();
    for (nonce, now, title) in [(2, 5, "before"), (3, 8, "after push")] {
        engine::update(
            &mut f.source,
            &context(),
            std::slice::from_ref(&f.id),
            &UpdateReq {
                title: Some(title.into()),
                ..Default::default()
            },
        )
        .unwrap();
        f.prove(nonce, now);
        let request = f.request(&["sd", "--json", "list"]);
        let reply = render(&mut f.board, &f.config, &f.cfg, request, now + 1).unwrap();
        replies.send(reply).unwrap();
        let result = super::super::run_with(&cli, &f.cfg).unwrap();
        assert!(result.stdout.contains(title));
        let value: Value = serde_json::from_str(&result.stdout).unwrap();
        println!(
            "sd --json list: .issues[0].title => {}",
            value["issues"][0]["title"]
        );
        println!("{}", result.stderr);
    }
    drop(replies);
    server.join().unwrap();
    f.board.disconnect();
    let request = f.request(&["sd", "--json", "list"]);
    assert!(render(&mut f.board, &f.config, &f.cfg, request, 10).is_err());
    let error = super::super::run_with(&cli, &f.cfg).unwrap_err();
    assert!(error.message.contains("UNKNOWN"));
    println!("disconnected consumer => {}", error.message);
    assert!(matches!(primary.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
    println!("observed primary HTTP connections: 0 (local fixture, not deployed traffic)");
}

#[test]
fn fresh_projection_preserves_not_found_exit_and_json_contract() {
    let mut f = Fixture::new();
    f.prove(1, 3);
    let known = f.request(&["sd", "--json", "show", &f.id]);
    let present = render(&mut f.board, &f.config, &f.cfg, known, 4).unwrap();
    assert!(present.result.stdout.contains("before"));
    let cli = Cli::try_parse_from(["sd", "--json", "show", "sd-missing"]).unwrap();
    let original = super::super::dispatch(&cli, &f.cfg, &context(), &mut f.source).unwrap_err();
    assert_eq!(original.exit_code(), 3);
    let expected = super::super::error_outcome(cli.wants_json(), &original, vec![]);
    let request = f.request(&["sd", "--json", "show", "sd-missing"]);
    let reply = render(&mut f.board, &f.config, &f.cfg, request, 4).unwrap();
    assert_eq!(reply.result.code, expected.code);
    assert_eq!(reply.result.stdout, expected.stdout);
    assert_eq!(reply.result.stderr, expected.stderr);
    f.board.disconnect();
    let request = f.request(&["sd", "--json", "show", "sd-missing"]);
    assert!(render(&mut f.board, &f.config, &f.cfg, request, 5).is_err());
}

// aegis-xdvg.4 ruling A' (4 s), the #292 review findings, and aegis-az3d.2
// (1.5 s: the scheduled peak must fit the read-headroom window).
#[test]
fn challenge_cadence_stays_inside_the_freshness_cap() {
    assert_eq!(super::CHALLENGE_INTERVAL_MS, 1_500);
    let mut live = super::Liveness::new();
    let mut count = 0;
    for t in (0..3_600_000u64).step_by(10) {
        if live.challenge_due(t) {
            live.challenge_sent(t);
            count += 1;
        }
    }
    assert_eq!(count, 2_400); // ~2400/h per healthy reader, not 4800
}

#[test]
fn a_failed_issue_does_not_burn_the_slot_and_reconnect_or_clock_jump_challenge_at_once() {
    let mut live = super::Liveness::new();
    assert!(live.challenge_due(0));
    // board had no session yet: nothing sent, still due next tick
    assert!(live.challenge_due(10));
    live.challenge_sent(10);
    assert!(!live.challenge_due(1_000));
    live.clock_jump();
    assert!(live.challenge_due(1_000)); // re-prove at once after a clock jump
    live.challenge_sent(3_000);
    live.disconnected(3_500, 0);
    assert!(!live.challenge_due(3_600)); // never while disconnected
    live.reconnected();
    assert!(live.challenge_due(3_700)); // first challenge immediately on reconnect
}

/// Exercise the signed source and applier offline. Model the HTTP producer's
/// eight-slot inbox: while polls keep emitting pages it does not dequeue
/// challenges. Advance a synthetic clock one challenge interval per page.
fn replay_with_challenge_pressure(fact_target: usize, batch_size: usize, page_size: usize) {
    use crate::backend::{SeedWrite, WriteBatch};
    let mut f = Fixture::new();
    let template = f.source.snapshot(None).unwrap().seeds[&f.id].clone();
    let facts_per_batch = batch_size * template.facts().len();
    let batches = fact_target.div_ceil(facts_per_batch);
    let mut head = 0;
    for batch in 0..batches {
        let seeds = (0..batch_size)
            .map(|row| {
                let mut seed = template.clone();
                seed.id = format!("sd-replay{}", batch * batch_size + row);
                SeedWrite {
                    seed,
                    expected_revision: None,
                }
            })
            .collect();
        head = f
            .source
            .commit(
                &WriteBatch {
                    seeds,
                    source: "seeds:create".into(),
                    ..Default::default()
                },
                &context(),
            )
            .unwrap();
    }

    let started = Instant::now();
    let mut live = Liveness::new();
    let mut inbox = Vec::new();
    let mut now = 1;
    let mut refused = 0;
    loop {
        let (frames, _) = f.session.poll(f.source.store(), page_size, None).unwrap();
        if frames.is_empty() {
            break;
        }
        for frame in frames {
            let outcome = f.board.apply_frame(frame.event, &frame.data, now).unwrap();
            live.frame_applied(now, &outcome);
        }
        assert!(live.challenge_due(now));
        let nonce = u128::from(now).to_be_bytes();
        f.board.challenge(nonce, now).unwrap();
        live.challenge_sent(now);
        let status = if inbox.len() < 8 {
            inbox.push(nonce);
            202
        } else {
            refused += 1;
            429
        };
        assert!(!live.challenge_failed(live.generation(), Some(status)));
        assert!(f.board.staleness_bound(now).is_none());
        now += CHALLENGE_INTERVAL_MS;
    }
    assert!(refused > 0);
    assert_eq!(f.board.applied_source_tx(), Some(head as i64));
    for nonce in inbox {
        let (frames, answered) = f
            .session
            .poll(f.source.store(), page_size, Some(nonce))
            .unwrap();
        assert!(answered);
        for frame in frames {
            f.board.apply_frame(frame.event, &frame.data, now).unwrap();
        }
    }
    // Only a fresh challenge can now admit reads.
    f.prove(255, now);
    assert!(has_headroom(&f.board, now + 1));
    eprintln!(
        "{} facts in {batches} transactions, {refused} busy replies, one session in {:?}",
        batches * facts_per_batch,
        started.elapsed()
    );
}

#[test]
fn signed_replay_survives_challenge_pressure() {
    replay_with_challenge_pressure(300, 1, 1);
}

#[test]
#[ignore = "large offline replay with two in-memory stores"]
fn signed_replay_board_scale() {
    replay_with_challenge_pressure(2_100_000, 50, 64);
}

#[test]
fn reconnect_after_short_replay_resets_wait_and_tolerates_a_full_challenge_queue() {
    let mut live = super::Liveness::new();
    for tx in 1..=20 {
        let now = tx * 10_000;
        live.disconnected(now, 0);
        live.reconnected();
        live.frame_applied(
            now + 500,
            &quipu::applier::Outcome::Applied {
                source_txs: vec![tx as i64],
            },
        );
        let generation = live.generation();
        assert!(!live.challenge_failed(generation - 1, None));
        assert!(!live.challenge_failed(generation, Some(429)));
        assert!(live.challenge_failed(generation, Some(429)));
        live.disconnected(now + 600, 0);
        assert_eq!(
            live.next_reconnect - (now + 600),
            super::RECONNECT_INITIAL_MS / 2
        );
        live.reconnected();
        assert!(live.challenge_failed(live.generation(), Some(403)));
    }
}

#[test]
fn reconnect_backoff_is_jittered_capped_and_resets_after_a_quiet_live_minute() {
    // jitter 0 gives backoff/2, jitter 999 just under backoff
    for (jitter, expect) in [
        (
            0u64,
            [500u64, 1_000, 2_000, 4_000, 8_000, 16_000, 30_000, 30_000],
        ),
        (
            999,
            [999, 1_999, 3_998, 7_996, 15_992, 31_984, 59_970, 59_970],
        ),
    ] {
        let mut live = super::Liveness::new();
        let mut now = 1_000;
        for want in expect {
            live.frame_applied(now, &quipu::applier::Outcome::Duplicate);
            live.disconnected(now + 10, jitter);
            assert_eq!(live.next_reconnect - (now + 10), want);
            assert!(live.reconnect_due(live.next_reconnect));
            now = live.next_reconnect;
            live.reconnected();
        }
        assert_eq!(live.backoff, super::RECONNECT_MAX_MS);
    }
    // a connect that hangs > 60 s and fails without ever applying a frame
    let mut live = super::Liveness::new();
    live.disconnected(10, 0);
    live.reconnected();
    let before = live.backoff;
    live.disconnected(200_000, 0);
    assert_eq!(
        live.backoff,
        (before * 2).min(super::RECONNECT_MAX_MS),
        "no reset without a live frame"
    );
    // a session live for a minute resets
    live.reconnected();
    live.frame_applied(300_000, &quipu::applier::Outcome::Duplicate);
    live.disconnected(300_000 + super::RECONNECT_HEALTHY_MS, 0);
    assert_eq!(
        live.next_reconnect - (300_000 + super::RECONNECT_HEALTHY_MS),
        super::RECONNECT_INITIAL_MS / 2
    );
    // a refused reconnect backs off too, never past the cap
    for _ in 0..20 {
        live.reconnect_failed(0, 999);
    }
    assert_eq!(live.backoff, super::RECONNECT_MAX_MS);
}

#[test]
fn a_moved_source_is_rechecked_at_a_fixed_slow_interval_until_it_returns() {
    use super::Moved;
    let mut live = super::Liveness::new();
    let mut now = 1_000;
    // Moved on the open stream, then refused again on every recheck. Halfway,
    // the source starts to refuse the cursor for good.
    for round in 0..20 {
        let why = [Moved::Graphs, Moved::Boundary][round / 10];
        let news = live.source_moved(why, now, 999, super::MOVED_RECHECK_MS);
        assert_eq!(news, round % 10 == 0, "round {round}: logged once each");
        assert!(!live.connected() && !live.in_flight(now) && !live.on_demand_due(now));
        let wait = live.next_reconnect - now;
        assert!((30_000..60_000).contains(&wait), "round {round}: {wait}");
        now = live.next_reconnect;
        live.reconnected();
    }
    // A recheck that fails for another reason keeps the interval too.
    live.disconnected(now, 0);
    assert_eq!(live.next_reconnect - now, super::MOVED_RECHECK_MS / 2);
    // Back: an ordinary drop reconnects quickly again.
    live.reconnected();
    live.source_returned();
    live.disconnected(now, 0);
    assert_eq!(live.next_reconnect - now, super::RECONNECT_INITIAL_MS / 2);
    assert!(live.source_moved(Moved::Boundary, now, 0, super::MOVED_RECHECK_MS));
}

#[test]
fn only_a_refused_stream_request_with_409_and_the_exact_code_needs_a_new_copy() {
    use super::Moved;
    let error = |status: u16, body: &Value| {
        let body = body.to_string();
        ureq::Error::Status(
            status,
            ureq::Response::new(status, "Status", &body).unwrap(),
        )
    };
    let coded = |code: Value| json!({"code": code, "error": "text"});
    let exact = coded(json!("member_migration_boundary"));
    let on_stream = |status, body: &Value| super::stream_refused_by(error(status, body));
    assert_eq!(on_stream(409, &exact), Some(Moved::Boundary));
    assert_eq!(super::moved_by(error(409, &exact)), None, "a challenge");
    for status in [400, 403, 503] {
        assert_eq!(on_stream(status, &exact), None, "{status}");
    }
    for body in [
        coded(json!("Member_migration_boundary")),
        coded(json!("member_migration_boundary ")),
        coded(json!(["member_migration_boundary"])),
        coded(Value::Null),
        json!({"error": "member_migration_boundary"}),
        json!("member_migration_boundary"),
    ] {
        assert_eq!(on_stream(409, &body), None, "{body}");
    }
    // Another code beside a named move is still that move.
    let mut named = coded(json!("other"));
    named["error"] = json!("a replication graph moved to another owner");
    assert_eq!(on_stream(409, &named), Some(Moved::Graphs));
}

#[test]
fn only_the_source_naming_a_move_counts_as_one() {
    use super::Moved;
    let answer = |status: u16, body: &str| {
        super::moved_by(ureq::Error::Status(
            status,
            ureq::Response::new(status, "Status", body).unwrap(),
        ))
    };
    let error = |text: &str| json!({ "error": text }).to_string();
    for (status, text, moved) in [
        (
            400,
            "a replication graph moved to another owner; this stream no longer covers it",
            Moved::Graphs,
        ),
        (
            409,
            "a replication graph moved to another owner; this stream no longer covers it",
            Moved::Graphs,
        ),
        (400, "replication requires one routed owner", Moved::Graphs),
        (
            400,
            "replication source store identity mismatch",
            Moved::Store,
        ),
        (400, "owner history refused: unknown store_id", Moved::Store),
        (409, "the source log epoch changed", Moved::Epoch),
        (
            400,
            "owner history refused: unknown or stale log_epoch",
            Moved::Epoch,
        ),
    ] {
        assert_eq!(answer(status, &error(text)), Some(moved), "{text}");
        assert_eq!(answer(503, &error(text)), None, "only a refusal counts");
    }
    for (status, body) in [
        (400, error("the cursor is not a transaction of this source")),
        (
            400,
            error("owner history refused: local_tx exceeds published owner head"),
        ),
        (409, error("owner replication boundary unavailable")),
        (403, String::new()),
        (404, error("no open stream session with that id")),
        (429, error("too many unanswered challenges on this session")),
        (400, "a replication graph moved to another owner".into()),
        (409, String::new()),
    ] {
        assert_eq!(answer(status, &body), None, "{status} {body}");
    }
}

#[test]
fn every_stream_gets_a_new_generation_for_its_challenge_replies() {
    let mut live = super::Liveness::new();
    let first = live.generation();
    live.disconnected(5, 500);
    live.reconnected();
    assert_ne!(live.generation(), first); // a late reply tagged `first` is ignored
}

// aegis-ygz: a reader refusal kept its reason on neither side of the IPC
// boundary, so a freshness-budget refusal of a heavy owner-plate read surfaced
// as "consumer refused freshness or read binding" and, one layer up, as
// "SDK refused or response exceeded budget".
#[test]
fn a_reader_refusal_reaches_the_consumer_with_its_reason() {
    let budget = super::unknown("read exceeded proof budget");
    let relayed = super::relayed_refusal(&super::refusal_reason(&budget.message));
    assert_eq!(relayed.message, budget.message);
    assert!(relayed.message.contains("read exceeded proof budget"));

    // A pre-fix reader sends the generic protocol line; it passes through as-is.
    let old = "push read UNKNOWN; no primary polling fallback";
    assert_eq!(super::relayed_refusal(old).message, old);

    // Anything not in protocol form is still reported as an UNKNOWN push read.
    let foreign = super::relayed_refusal("engine said\nno\tthanks");
    assert!(foreign
        .message
        .starts_with("push read UNKNOWN: reader refused: engine said no thanks"));
    assert_eq!(foreign.kind, budget.kind);
}

#[test]
fn a_relayed_reason_is_one_bounded_line() {
    let long = "x".repeat(10_000);
    let reason = super::refusal_reason(&format!("a\r\nb\u{1b}[31m{long}"));
    assert!(!reason.chars().any(char::is_control));
    assert!(reason.starts_with("a b [31m"));
    assert_eq!(reason.chars().count(), super::MAX_REASON + 1); // + the ellipsis
    assert_eq!(super::refusal_reason("short"), "short");
}

#[test]
fn actual_private_ipc_relays_the_reader_refusal_reason() {
    let f = Fixture::new();
    let listener = UnixListener::bind(&f.config.socket).unwrap();
    fs::set_permissions(&f.config.socket, fs::Permissions::from_mode(0o600)).unwrap();
    let refusal = super::unknown("read exceeded proof budget").message;
    let sent = refusal.clone();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        timeout(&stream).unwrap();
        let _: Request = receive(&mut stream, MAX_REQUEST).unwrap();
        send(&mut stream, &Err::<Reply, _>(sent), MAX_REPLY).unwrap();
    });
    let cli = Cli::try_parse_from(["sd", "--json", "list"]).unwrap();
    let error = read(&cli, &f.cfg, &context(), &f.config_path).unwrap_err();
    assert_eq!(error.message, refusal);
    server.join().unwrap();
}

// aegis-ygz, Sattler ruling A: an on-demand challenge for a read that lacks
// freshness headroom, capped IN CODE at one per interval.
#[test]
fn on_demand_challenges_are_capped_at_one_per_interval() {
    let mut live = super::Liveness::new();
    // Worst case: a headroom-starved read arrives every 10 ms for an hour.
    for t in (0..3_600_000u64).step_by(10) {
        if live.challenge_due(t) {
            live.challenge_sent(t);
        }
        if live.on_demand_due(t) {
            live.on_demand_sent(t);
        }
    }
    let per_hour = 3_600_000 / super::CHALLENGE_INTERVAL_MS;
    assert!(
        live.on_demand_sent <= per_hour,
        "on-demand {}",
        live.on_demand_sent
    );
    assert!(
        live.scheduled_sent + live.on_demand_sent <= 2 * per_hour,
        "total {}",
        live.scheduled_sent + live.on_demand_sent
    );
    assert!(live.on_demand_sent > 0);
}

#[test]
fn idle_reader_stays_at_the_scheduled_cadence() {
    let mut live = super::Liveness::new();
    for t in (0..3_600_000u64).step_by(10) {
        if live.challenge_due(t) {
            live.challenge_sent(t);
        }
    }
    let per_hour = 3_600_000 / super::CHALLENGE_INTERVAL_MS;
    assert_eq!((live.scheduled_sent, live.on_demand_sent), (per_hour, 0));
}

#[test]
fn on_demand_waits_for_an_in_flight_challenge_and_restarts_the_schedule() {
    let mut live = super::Liveness::new();
    live.challenge_sent(0);
    assert!(live.in_flight(500));
    assert!(!live.on_demand_due(500)); // a proof is already coming
    assert!(live.on_demand_due(super::CHALLENGE_RTT_HEADROOM_MS));
    live.on_demand_sent(2_500);
    assert!(!live.on_demand_due(2_500 + super::CHALLENGE_INTERVAL_MS - 1));
    assert!(!live.challenge_due(2_500 + super::CHALLENGE_INTERVAL_MS - 1));
    assert!(live.challenge_due(2_500 + super::CHALLENGE_INTERVAL_MS));
    // A dropped stream issues nothing on demand.
    live.disconnected(3_000, 0);
    assert!(!live.on_demand_due(100_000));
}

#[test]
fn headroom_is_the_read_budget_inside_the_freshness_cap() {
    let mut f = Fixture::new();
    assert!(!super::has_headroom(&f.board, 0)); // no proof yet: UNKNOWN
    f.prove(1, 1_000);
    let fresh = f.board.staleness_bound(1_000).unwrap();
    let limit = super::MAX_FRESH_MS - super::READ_HEADROOM_MS;
    assert!(super::has_headroom(&f.board, 1_000));
    assert!(super::has_headroom(&f.board, 1_000 + limit - fresh));
    assert!(!super::has_headroom(&f.board, 1_000 + limit - fresh + 1));
    // The measured refusal: a bound of ~4.2 s left no room for a 0.84 s read.
    assert!(!super::has_headroom(&f.board, 1_000 + 4_200));
}

#[test]
fn replication_http_budget_covers_stream_and_challenge_dispatch() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, Ordering};

    const CHILD: &str = "SEEDS_REPLICATION_BUDGET_TEST_CHILD";
    if std::env::var_os(CHILD).is_none() {
        for limit in ["0", "1", "invalid"] {
            let cache = tempfile::tempdir().unwrap();
            // libtest names omit the crate prefix from module_path!(). Require
            // one actual executed test so an incorrect filter cannot pass.
            let name = format!(
                "{}::replication_http_budget_covers_stream_and_challenge_dispatch",
                module_path!().split_once("::").unwrap().1,
            );
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &name, "--nocapture"])
                .env(CHILD, "1")
                .env("ST_QUIPU_READS_PER_MINUTE", limit)
                .env("XDG_CACHE_HOME", cache.path())
                .output()
                .unwrap();
            assert!(
                result.status.success()
                    && String::from_utf8_lossy(&result.stdout).contains("1 passed"),
                "replication budget control {limit}: {} {}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr),
            );
        }
        return;
    }
    let mut f = Fixture::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    f.config.primary_url = format!("http://{}", listener.local_addr().unwrap());
    fs::write(
        &f.config.replication_credential_file,
        "fixture-only-token\n",
    )
    .unwrap();
    fs::set_permissions(
        &f.config.replication_credential_file,
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    let transport = transport::Transport::new(&f.cfg, &f.config);
    let limit = std::env::var("ST_QUIPU_READS_PER_MINUTE").unwrap();
    if limit == "invalid" {
        assert!(transport.is_err());
        assert!(matches!(listener.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock));
        return;
    }
    let transport = transport.unwrap();
    assert!(transport.request("/query").is_err());
    let done = Arc::new(AtomicBool::new(false));
    let stop = done.clone();
    let worker = std::thread::spawn(move || {
        let mut paths = Vec::new();
        loop {
            match crate::native::test_tcp::accept_until(
                &listener,
                std::time::Instant::now() + Duration::from_secs(30),
                || stop.load(Ordering::Acquire),
            ) {
                Ok(Some((mut stream, _))) => {
                    stream
                        .set_read_timeout(Some(Duration::from_secs(2)))
                        .unwrap();
                    let mut bytes = Vec::new();
                    let mut byte = [0];
                    while !bytes.ends_with(b"\r\n\r\n") {
                        assert_eq!(stream.read(&mut byte).unwrap(), 1);
                        bytes.push(byte[0]);
                        assert!(bytes.len() < 16384);
                    }
                    let header = String::from_utf8(bytes).unwrap();
                    paths.push(header.lines().next().unwrap().to_owned());
                    assert!(header.contains("Bearer fixture-only-token"));
                    stream
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        )
                        .unwrap();
                }
                Ok(None) => return paths,
                Err(e) => panic!("loopback accept failed: {e}"),
            }
        }
    });
    assert!(transport
        .request("/replicate/stream")
        .unwrap()
        .call()
        .is_ok());
    let challenge = transport.request("/replicate/challenge").unwrap().call();
    done.store(true, Ordering::Release);
    let paths = worker.join().unwrap();
    if limit == "1" {
        assert!(challenge
            .unwrap_err()
            .to_string()
            .contains("local Quipu read budget"));
        assert_eq!(paths, ["POST /replicate/stream HTTP/1.1"]);
    } else {
        assert!(challenge.is_ok());
        assert_eq!(
            paths,
            [
                "POST /replicate/stream HTTP/1.1",
                "POST /replicate/challenge HTTP/1.1"
            ]
        );
    }
}

#[test]
fn memory_line_reads_the_proc_status_fields_and_marks_missing_ones() {
    let status = "Name:\tsd\nVmData:\t 3980332 kB\nVmRSS:\t 3963540 kB\nThreads:\t3\n";
    assert_eq!(
        memory_line(status),
        "rss_kb=3963540 data_kb=3980332 swap_kb=?"
    );
    assert_eq!(memory_line(""), "rss_kb=? data_kb=? swap_kb=?");
    // A prefix of another field name is not that field.
    assert_eq!(
        memory_line("VmRSSx:\t1 kB\nVmSwap:\tbad kB\n"),
        "rss_kb=? data_kb=? swap_kb=?"
    );
}

#[test]
fn operations_log_show_checks_scope_and_board_binding_before_connect() {
    let f = Fixture::new();
    let mut cfg = f.cfg.clone();
    cfg.read_stream_config = Some(f.config_path);
    cfg.graph = Some("urn:test:unrelated".into());
    for args in [
        vec!["sd", "show", "--operations-log", "sd-1", "sd-2"],
        vec!["sd", "--at", "1", "show", "--operations-log", "sd-1"],
    ] {
        let cli = Cli::try_parse_from(args).unwrap();
        let err = super::super::run_with(&cli, &cfg).unwrap_err();
        assert!(err.message.contains("one current ID"), "{err:?}");
    }
    let cli = Cli::try_parse_from(["sd", "show", "--operations-log", "sd-1"]).unwrap();
    let err = super::super::run_with(&cli, &cfg).unwrap_err();
    assert!(err.message.contains("binding mismatch"), "{err:?}");
}

/// aegis-az3d.2: a bounded closed-inclusive list goes to the primary; an
/// open-scope read, a show, or an unbounded page stays on the reader.
#[test]
fn bounded_closed_inclusive_lists_are_primary_scope() {
    let scope = |args: &[&str]| primary_scope(&Cli::try_parse_from(args).unwrap().command);
    assert!(scope(&["sd", "list", "--all"]));
    assert!(scope(&["sd", "list", "--all", "--limit", "200"]));
    assert!(scope(&["sd", "list", "-a"]));
    assert!(scope(&["sd", "list", "--status", "closed"]));
    assert!(scope(&["sd", "list", "--status", "open,Closed"]));
    assert!(!scope(&["sd", "list"]));
    assert!(!scope(&["sd", "list", "--limit", "200"]));
    assert!(!scope(&["sd", "list", "--status", "open"]));
    assert!(!scope(&["sd", "list", "--all", "--limit", "0"]));
    assert!(!scope(&["sd", "ready"]));
    assert!(!scope(&["sd", "show", "sd-1"]));
    assert!(scope(&["sd", "show", "--operations-log", "sd-1"]));
}

/// aegis-az3d.2: time parked is not staleness of the cut answered after it.
/// The client charges the reader's bound plus only the round trip the reader
/// did not hold; an older reader (held 0) is charged the whole trip.
#[test]
fn end_to_end_freshness_charges_transit_not_the_park() {
    // Parked 3 s, a fresh 400 ms cut rendered, 20 ms of IPC on top.
    assert_eq!(end_to_end_ms(400, 3_000, 3_020), 420);
    // Older reader: no held time, the whole round trip is charged.
    assert_eq!(end_to_end_ms(400, 0, 3_020), 3_420);
    assert_eq!(end_to_end_ms(u64::MAX, 0, 1), u64::MAX);
}

/// aegis-az3d.2: the reader honours a shorter caller wait but never extends
/// its own; the client waits for the park plus the ordinary IO timeout.
#[test]
fn park_deadline_is_the_shorter_of_caller_and_reader() {
    let f = Fixture::new();
    let mut r = f.request(&["sd", "list"]);
    assert_eq!(
        f.cfg.read_park_ms,
        super::super::config::DEFAULT_READ_PARK_MS
    );
    assert_eq!(park_ms(&r, &f.cfg), 5_000);
    r.park_ms = Some(1_000);
    assert_eq!(park_ms(&r, &f.cfg), 1_000);
    r.park_ms = Some(9_000);
    assert_eq!(park_ms(&r, &f.cfg), 5_000);
    assert_eq!(reply_timeout(5_000), Duration::from_millis(7_000));
    // A reader configured longer than the default never parks a default
    // caller (which sends no park_ms) past that caller's 7 s reply timeout.
    let mut long = f.cfg.clone();
    long.read_park_ms = super::super::config::MAX_READ_PARK_MS;
    r.park_ms = None;
    assert_eq!(park_ms(&r, &long), 5_000);
    r.park_ms = Some(9_000);
    assert_eq!(park_ms(&r, &long), 9_000);
    // The default wait is not sent, so an older reader still decodes it.
    let r = f.request(&["sd", "list"]);
    assert!(!String::from_utf8(encode(&r).unwrap())
        .unwrap()
        .contains("park_ms"));
    // An older reader's reply has no held_ms; it decodes as 0.
    let old: Reply = serde_json::from_value(json!({
        "version":1,"primary_url":"u","graph":"g","principal":"p","store_id":"s",
        "log_epoch":"e","scope_digest":"d","policy_digest":"q","source_tx":1,
        "local_tx":1,"bound_ms":10,"result":{"stdout":"","stderr":"","code":0}
    }))
    .unwrap();
    assert_eq!(old.held_ms, 0);
}

/// A refusal after a wait names the replica's state, never a bare UNKNOWN.
#[test]
fn lag_line_names_bound_frame_age_and_cursors() {
    let mut f = Fixture::new();
    let line = f.board.lag(1);
    assert!(line.contains("staleness bound UNKNOWN"), "{line}");
    f.prove(1, 10);
    let line = f.board.lag(11);
    assert!(
        line.contains("staleness bound ") && !line.contains("bound UNKNOWN"),
        "{line}"
    );
    assert!(
        line.contains("source tx ") && line.contains("local tx "),
        "{line}"
    );
}

/// The `Reply` an older client decodes: no `held_ms`, unknown fields denied.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct OldReply {
    version: u32,
    primary_url: String,
    graph: String,
    principal: String,
    store_id: String,
    log_epoch: String,
    scope_digest: String,
    policy_digest: String,
    source_tx: u64,
    local_tx: u64,
    bound_ms: u64,
    result: Outcome,
}

/// aegis-az3d.2 review: a read that did not park sends no `held_ms`, so an
/// older client still decodes the reply; a parked read reports its hold from
/// the `since` it was accepted at, never longer than the time since then.
#[test]
fn unparked_reply_decodes_with_an_older_client_and_parked_hold_starts_at_accept() {
    let mut f = Fixture::new();
    let mut clock = Clock::new();
    let (now, _) = clock.sample();
    f.prove(1, now);
    let (mut server, mut client) = UnixStream::pair().unwrap();
    let request = f.request(&["sd", "list"]);
    answer(
        &mut server,
        request,
        &mut f.board,
        &f.config,
        &f.cfg,
        &mut clock,
        now,
        0,
        &Mutex::default(),
    );
    let mut header = [0; 4];
    client.read_exact(&mut header).unwrap();
    let mut bytes = vec![0; u32::from_be_bytes(header) as usize];
    client.read_exact(&mut bytes).unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains("held_ms"));
    let old: std::result::Result<OldReply, String> = decode(&bytes).unwrap();
    assert!(old.is_ok());

    // Parked: accepted at `since`, released `waited` ms later.
    let started = Instant::now();
    let (since, _) = clock.sample();
    thread::sleep(Duration::from_millis(30));
    let (released, _) = clock.sample();
    f.prove(2, released);
    let request = f.request(&["sd", "list"]);
    answer(
        &mut server,
        request,
        &mut f.board,
        &f.config,
        &f.cfg,
        &mut clock,
        since,
        released - since,
        &Mutex::default(),
    );
    let reply: std::result::Result<Reply, String> = receive(&mut client, MAX_REPLY).unwrap();
    let held = reply.unwrap().held_ms;
    let elapsed = u64::try_from(started.elapsed().as_millis()).unwrap();
    assert!(held >= 30, "held {held} ms");
    assert!(held <= elapsed + 2, "held {held} ms past {elapsed} ms");
}

/// One loop pass as `run` does it: apply a frame, observe, then release at
/// most `RELEASE_PER_PASS` reads. Returns the reads released per pass.
fn passes(q: &mut ParkQueue<u32>, frames: &mut u32, mut now: u64, connected: bool) -> Vec<usize> {
    let mut out = Vec::new();
    while !q.is_empty() && out.len() < 100 {
        *frames += 1; // the pass applies its frames before any render
        q.observe(true, true);
        let mut n = 0;
        while n < RELEASE_PER_PASS {
            if q.next(now, connected).is_none() {
                break;
            }
            n += 1;
        }
        out.push(n);
        now += 10;
    }
    out
}

#[test]
fn a_release_of_all_parked_reads_is_bounded_per_pass_and_apply_runs_between() {
    let mut q = ParkQueue::default();
    for i in 0..MAX_PARKED as u32 {
        assert!(!q.full());
        q.park(i, 0, 5_000);
    }
    assert!(q.full());
    let mut frames = 0;
    let per_pass = passes(&mut q, &mut frames, 100, true);
    assert!(
        per_pass.iter().all(|&n| n <= RELEASE_PER_PASS),
        "{per_pass:?}"
    );
    assert_eq!(per_pass.iter().sum::<usize>(), MAX_PARKED);
    assert_eq!(per_pass.len(), MAX_PARKED.div_ceil(RELEASE_PER_PASS));
    // A frame was applied before every batch: apply kept pace with release.
    assert_eq!(frames as usize, per_pass.len());
}

#[test]
fn released_reads_keep_going_without_a_new_frame_until_headroom_is_lost() {
    let mut q = ParkQueue::default();
    for i in 0..20u32 {
        q.park(i, 0, 5_000);
    }
    q.observe(true, true);
    assert_eq!(q.next(10, true).map(|r| r.0), Some(0)); // oldest first
    q.observe(false, true); // no frame this pass, still fresh
    assert_eq!(q.next(20, true).map(|r| r.0), Some(1));
    q.observe(false, false); // headroom gone: wait again
    assert!(q.next(30, true).is_none());
    q.observe(false, true); // fresh again but nothing moved: still waiting
    assert!(q.next(40, true).is_none());
    q.observe(true, true);
    assert_eq!(q.next(50, true).map(|r| r.0), Some(2));
}

#[test]
fn a_parked_read_goes_at_its_deadline_or_when_the_stream_drops() {
    let mut q = ParkQueue::default();
    q.park(1u32, 0, 5_000);
    q.park(2u32, 100, 300);
    q.observe(false, false);
    assert!(q.next(299, true).is_none());
    assert_eq!(q.next(300, true), Some((2, 100))); // deadline, out of order
    assert!(q.next(301, true).is_none());
    assert_eq!(q.next(302, false), Some((1, 0))); // stream down
    assert!(q.is_empty());
}

#[test]
fn a_zero_park_never_waits() {
    let f = Fixture::new();
    let mut r = f.request(&["sd", "list"]);
    let mut off = f.cfg.clone();
    off.read_park_ms = 0;
    assert_eq!(park_ms(&r, &off), 0);
    r.park_ms = Some(0);
    assert_eq!(park_ms(&r, &f.cfg), 0);
}

/// Exercise the real server answer and the client relay, without a live service.
#[test]
fn refused_answer_sends_stable_code_and_counts_reason() {
    let mut f = Fixture::new();
    let mut clock = Clock::new();
    let refusals = Mutex::new(refusals::Refusals::default());
    let (mut server, mut client) = UnixStream::pair().unwrap();
    let request = f.request(&["sd", "list"]);
    answer(
        &mut server,
        request,
        &mut f.board,
        &f.config,
        &f.cfg,
        &mut clock,
        0,
        5006,
        &refusals,
    );
    let refusals = refusals.into_inner().unwrap();
    let reply: std::result::Result<Reply, String> = receive(&mut client, MAX_REPLY).unwrap();
    let error = relayed_refusal(&reply.err().expect("unproved replica must refuse"));
    assert!(
        error.message.contains("[reason=freshness_unknown]"),
        "{}",
        error.message
    );
    assert!(error.message.contains("after waiting 5006 ms"));
    assert!(refusals
        .counters()
        .contains("refusals_total{reason=freshness_unknown}=1"));
}

/// Synthetic private IPC replies: exercise the real client validation, retry,
/// output selection and warning path without sleeping or touching a service.
#[test]
fn client_warns_and_retries_over_cap_freshness_once() {
    for (enabled, bounds) in [false, true].into_iter().flat_map(|enabled| {
        [vec![1], vec![5_201, 1], vec![5_201, 5_401]]
            .into_iter()
            .map(move |bounds| (enabled, bounds))
    }) {
        let mut f = Fixture::new();
        f.prove(1, 3);
        let replies: Vec<_> = bounds
            .iter()
            .enumerate()
            .map(|(attempt, bound)| {
                let request = f.request(&["sd", "blocked"]);
                let mut reply = render(&mut f.board, &f.config, &f.cfg, request, 4).unwrap();
                reply.bound_ms = *bound;
                reply.result.stdout = format!("attempt {attempt}");
                reply.result.stderr = "reader notice".into();
                reply
            })
            .collect();
        let listener = UnixListener::bind(&f.config.socket).unwrap();
        fs::set_permissions(&f.config.socket, fs::Permissions::from_mode(0o600)).unwrap();
        let server = thread::spawn(move || {
            for reply in replies {
                let (mut stream, _) = listener.accept().unwrap();
                timeout(&stream).unwrap();
                let request: Request = receive(&mut stream, MAX_REQUEST).unwrap();
                assert_eq!(request.command, "blocked");
                if request.debug_phases {
                    send(&mut stream, &(), MAX_REPLY).unwrap();
                    send(&mut stream, &(), MAX_REPLY).unwrap();
                    send(
                        &mut stream,
                        &debug_phases::Packet {
                            result: Ok(reply),
                            phases: debug_phases::Phases::default(),
                        },
                        MAX_REPLY,
                    )
                    .unwrap();
                } else {
                    send(&mut stream, &Ok::<_, String>(reply), MAX_REPLY).unwrap();
                }
            }
        });
        let cli = Cli::try_parse_from(["sd", "--json", "blocked"]).unwrap();
        let result = read_diagnostic(&cli, &f.cfg, &context(), &f.config_path, enabled).unwrap();
        server.join().unwrap();
        assert_eq!(result.stdout, format!("attempt {}", bounds.len() - 1));
        assert!(result.stderr.starts_with("reader notice"));
        assert!(result.stderr.contains("freshness bound <="));
        assert_eq!(
            result.stderr.matches("sd: WARNING:").count(),
            bounds.iter().filter(|&&b| b > 5000).count()
        );
        if bounds.len() == 2 {
            assert!(result.stderr.contains("exceeds 5000 ms"));
            assert!(result.stderr.contains("reader bound 5201 ms"));
            assert!(result.stderr.contains("retrying once"));
            assert_eq!(
                result.stderr.contains("bounded retry exhausted"),
                bounds[1] > 5000
            );
        }
    }
}

#[test]
fn client_freshness_retry_does_not_bypass_binding_or_reader_refusals() {
    for retry in [false, true] {
        for binding_mismatch in [false, true] {
            let mut f = Fixture::new();
            f.prove(1, 3);
            let mut replies = Vec::new();
            if retry {
                let request = f.request(&["sd", "blocked"]);
                let mut reply = render(&mut f.board, &f.config, &f.cfg, request, 4).unwrap();
                reply.bound_ms = 5_201;
                replies.push(Ok(reply));
            }
            if binding_mismatch {
                let request = f.request(&["sd", "blocked"]);
                let mut reply = render(&mut f.board, &f.config, &f.cfg, request, 4).unwrap();
                reply.graph = "urn:wrong-scope".into();
                reply.bound_ms = 5_401;
                replies.push(Ok(reply));
            } else {
                replies.push(Err("reader refused fixture".to_string()));
            }
            let listener = UnixListener::bind(&f.config.socket).unwrap();
            fs::set_permissions(&f.config.socket, fs::Permissions::from_mode(0o600)).unwrap();
            let server = thread::spawn(move || {
                for reply in replies {
                    let (mut stream, _) = listener.accept().unwrap();
                    timeout(&stream).unwrap();
                    let _: Request = receive(&mut stream, MAX_REQUEST).unwrap();
                    send(&mut stream, &reply, MAX_REPLY).unwrap();
                }
            });
            let cli = Cli::try_parse_from(["sd", "blocked"]).unwrap();
            let error =
                read_diagnostic(&cli, &f.cfg, &context(), &f.config_path, false).unwrap_err();
            assert!(error.message.contains(if binding_mismatch {
                "binding"
            } else {
                "reader refused fixture"
            }));
            server.join().unwrap();
        }
    }
}

#[test]
fn instrumented_reader_still_refuses_expired_proof_and_emits_span() {
    let mut f = Fixture::new();
    f.prove(1, 0);
    let mut clock = Clock::new();
    // Advance the monotonic test origin without sleeping or changing system time.
    clock.origin = Instant::now() - Duration::from_millis(5001);
    clock.last = (Duration::from_millis(5001), SystemTime::now());
    let (mut server, mut client) = UnixStream::pair().unwrap();
    let mut refusals = refusals::Refusals::default();
    refusals.freshness.proof(0, 4500);
    let refusals = Mutex::new(refusals);
    let request = f.request(&["sd", "list"]);
    answer(
        &mut server,
        request,
        &mut f.board,
        &f.config,
        &f.cfg,
        &mut clock,
        5001,
        0,
        &refusals,
    );
    let refusals = refusals.into_inner().unwrap();
    let reply: std::result::Result<Reply, String> = receive(&mut client, MAX_REPLY).unwrap();
    assert!(reply
        .err()
        .expect("expired proof must refuse")
        .contains("dominant_phase=send_to_receive"));
    assert!(refusals
        .freshness
        .histograms()
        .contains("_count{phase=\"total\",outcome=\"refused\"} 1"));
    assert!(refusals.spans.emitted(spans::category("list")));
    let line = spans::last_emitted().expect("reader refusal must emit phase span");
    assert!(line.contains("side=reader category=list"));
    assert!(line.contains("render_ms=") && line.contains("send_ms="));
}

/// Synthetic replica only: inner list succeeds but the unchanged outer proof
/// gate refuses it. The SAME diagnostic must never claim freshness accepted.
#[test]
fn list_backend_phase_receipt_preserves_outer_freshness_refusal() {
    fn delayed(phase: crate::quipu_backend::ReadPhase, begin: bool) {
        super::super::list_spans::observe_backend(phase, begin);
        if begin && matches!(phase, crate::quipu_backend::ReadPhase::SelectionQuery) {
            // Synthetic selection/probe calls cross the slow-log threshold
            // as well as the proof cap.
            thread::sleep(Duration::from_millis(300));
        }
    }
    let mut f = Fixture::new();
    let mut clock = Clock::new();
    let (now, _) = clock.sample();
    f.prove(1, now);
    f.board
        .read(now, 5000, |b, _| {
            b.set_read_observer(Some(delayed));
            Ok(())
        })
        .unwrap();
    let (mut server, mut client) = UnixStream::pair().unwrap();
    let mut request = f.request(&["sd", "list"]);
    request.max_ms = 500;
    let mut refusals = refusals::Refusals::default();
    refusals.freshness.proof(now, now + 1);
    let refusals = Mutex::new(refusals);
    answer(
        &mut server,
        request,
        &mut f.board,
        &f.config,
        &f.cfg,
        &mut clock,
        now,
        0,
        &refusals,
    );
    let refusals = refusals.into_inner().unwrap();
    let reply: std::result::Result<Reply, String> = receive(&mut client, MAX_REPLY).unwrap();
    assert!(reply
        .err()
        .expect("outer proof must refuse")
        .contains("proof_budget"));
    assert!(refusals
        .freshness
        .histograms()
        .contains("_count{phase=\"total\",outcome=\"refused\"} 1"));
    let line = super::super::list_spans::last_line().unwrap();
    assert!(line.contains("failed=false"), "{line}");
    assert!(line.contains("freshness_outcome=refused"), "{line}");
    assert!(line.contains("selection_query_calls=4"), "{line}");
    assert!(line.contains("phase_accounting_valid=true"), "{line}");
    assert!(!line.contains(GRAPH));
    assert!(!line.contains(&f.id));
}

#[test]
fn debug_phases_preserves_outputs_and_reports_refusals_over_private_ipc() {
    for (args, expired) in [
        (vec!["sd", "--json", "list"], false),
        (vec!["sd", "--json", "ready"], false),
        (vec!["sd", "--json", "blocked"], false),
        (vec!["sd", "--json", "list"], true),
    ] {
        let mut f = Fixture::new();
        f.prove(1, 0);
        let cfg = f.cfg.clone();
        let path = f.config_path.clone();
        let expected = if expired {
            None
        } else {
            let request = f.request(&args);
            Some(
                render(&mut f.board, &f.config, &f.cfg, request, 1)
                    .unwrap()
                    .result
                    .stdout,
            )
        };
        // Rendering `expected` warmed the read memo; diagnose a cold read so
        // every phase it reports is one the read actually ran.
        f.board.drop_read_memo();
        let listener = UnixListener::bind(&f.config.socket).unwrap();
        fs::set_permissions(&f.config.socket, fs::Permissions::from_mode(0o600)).unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            timeout(&stream).unwrap();
            let mut request: Request = receive(&mut stream, MAX_REQUEST).unwrap();
            assert!(request.debug_phases);
            assert!(request.diagnostic.is_none());
            request.diagnostic = Some(debug_phases::Pending::new());
            send(&mut stream, &(), MAX_REPLY).unwrap();
            let mut clock = Clock::new();
            if expired {
                clock.origin = Instant::now() - Duration::from_millis(5001);
                clock.last = (Duration::from_millis(5001), SystemTime::now());
            }
            let accepted = clock.sample().0;
            answer(
                &mut stream,
                request,
                &mut f.board,
                &f.config,
                &f.cfg,
                &mut clock,
                accepted,
                0,
                &Mutex::default(),
            );
        });
        let cli = Cli::try_parse_from(args).unwrap();
        let result = read_diagnostic(&cli, &cfg, &context(), &path, true);
        if let Some(expected) = expected {
            assert_eq!(result.unwrap().stdout, expected);
        } else {
            assert!(result.unwrap_err().message.contains("push read UNKNOWN"));
        }
        server.join().unwrap();
        let line = debug_phases::last_line().unwrap();
        let value: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["failed"], expired);
        assert!(value["reach_reader_ms"].is_number());
        assert!(value["reply_transport_ms"].is_number());
        assert!(value["proof_check_ms"].as_f64().unwrap() > 0.0);
        if !expired && cli.command.name() == "list" {
            assert!(value["selection_ms"].as_f64().unwrap() > 0.0);
            assert!(value["hydration_ms"].as_f64().unwrap() > 0.0);
            assert!(value["snapshot_build_ms"].as_f64().unwrap() > 0.0);
        }
        assert!(!line.contains("before"));
        assert!(!line.contains(GRAPH));
    }
}

/// The wait before the reader accepts and the wait after it land in different
/// fields. Each case holds only one side, well above scheduling noise.
#[test]
fn accept_wait_is_separate_from_the_wait_after_acceptance() {
    let hold = Duration::from_secs(1);
    for (before_accept, after_accept) in [(hold, Duration::ZERO), (Duration::ZERO, hold)] {
        let mut f = Fixture::new();
        f.prove(1, 0);
        let (cfg, path) = (f.cfg.clone(), f.config_path.clone());
        let listener = UnixListener::bind(&f.config.socket).unwrap();
        fs::set_permissions(&f.config.socket, fs::Permissions::from_mode(0o600)).unwrap();
        let server = thread::spawn(move || {
            // The client connects now; its connection sits in the backlog.
            thread::sleep(before_accept);
            let (mut stream, _) = listener.accept().unwrap();
            timeout(&stream).unwrap();
            let mut request: Request = receive(&mut stream, MAX_REQUEST).unwrap();
            request.diagnostic = Some(debug_phases::Pending::new());
            send(&mut stream, &(), MAX_REPLY).unwrap();
            thread::sleep(after_accept);
            let mut clock = Clock::new();
            let accepted = clock.sample().0;
            answer(
                &mut stream,
                request,
                &mut f.board,
                &f.config,
                &f.cfg,
                &mut clock,
                accepted,
                0,
                &Mutex::default(),
            );
        });
        let cli = Cli::try_parse_from(["sd", "--json", "list"]).unwrap();
        read_diagnostic(&cli, &cfg, &context(), &path, true).unwrap();
        server.join().unwrap();
        let line = debug_phases::last_line().unwrap();
        let value: Value = serde_json::from_str(&line).unwrap();
        let ms = |key: &str| value[key].as_f64().unwrap();
        let (waited, short) = if after_accept.is_zero() {
            ("connect_to_accept_ms", "queue_wait_ms")
        } else {
            ("queue_wait_ms", "connect_to_accept_ms")
        };
        assert!(ms(waited) >= 500.0, "{line}");
        assert!(ms(short) < 500.0, "{line}");
        assert!(
            ms("connect_to_accept_ms") <= ms("reach_reader_ms"),
            "{line}"
        );
    }
}

/// A reader that takes the request and dies never confirms acceptance. That
/// wait is unavailable, not zero and not the time until the failure.
#[test]
fn accept_wait_without_a_marker_is_null() {
    let f = Fixture::new();
    let listener = UnixListener::bind(&f.config.socket).unwrap();
    fs::set_permissions(&f.config.socket, fs::Permissions::from_mode(0o600)).unwrap();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        timeout(&stream).unwrap();
        let _: Request = receive(&mut stream, MAX_REQUEST).unwrap();
    });
    let cli = Cli::try_parse_from(["sd", "--json", "list"]).unwrap();
    assert!(read_diagnostic(&cli, &f.cfg, &context(), &f.config_path, true).is_err());
    server.join().unwrap();
    let line = debug_phases::last_line().unwrap();
    let value: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(value["failed"], true);
    assert!(value["connect_to_accept_ms"].is_null(), "{line}");
}

#[test]
fn debug_phases_off_omits_wire_fields_and_does_not_emit_json() {
    // Test harness threads may have hosted another diagnostic test first.
    let _ = debug_phases::last_line();
    let f = Fixture::new();
    let request = f.request(&["sd", "list"]);
    let value = serde_json::to_value(&request).unwrap();
    assert!(value.get("debug_phases").is_none());
    assert!(value.get("diagnostic").is_none());
    let decoded: Request = serde_json::from_value(value).unwrap();
    assert!(!decoded.debug_phases);
    assert!(decoded.diagnostic.is_none());
    let cli = Cli::try_parse_from(["sd", "list"]).unwrap();
    assert!(read_diagnostic(&cli, &f.cfg, &context(), &f.config_path, false).is_err());
    assert!(debug_phases::last_line().is_none());
}

#[test]
fn projected_list_uses_scoped_reads_at_the_proven_cut() {
    let mut f = Fixture::new();
    f.prove(1, 1);
    let expected = engine::list(&f.source, &engine::ListReq::default(), None).unwrap();
    for _ in 0..20 {
        let span = super::super::list_spans::Span::new();
        let actual = f.board.list(&engine::ListReq::default(), 2, 5000).unwrap();
        assert_eq!(
            crate::output::list_json(&actual.value),
            crate::output::list_json(&expected)
        );
        let line = span.line();
        assert!(line.contains("whole_query_calls=0"), "{line}");
    }
}

#[test]
fn projected_list_filters_before_limit_across_proof_expiry_and_renewal() {
    let mut f = Fixture::new();
    // The unassigned bootstrap task "before" sorts ahead of both matches.
    for title in ["second", "first"] {
        engine::create(
            &mut f.source,
            &context(),
            &CreateReq {
                title: title.into(),
                assignee: Some("reader".into()),
                ..Default::default()
            },
        )
        .unwrap();
    }
    let req = engine::ListReq {
        filter: engine::Filter {
            assignee: Some("reader".into()),
            ..Default::default()
        },
        sort: Some("title".into()),
        limit: Some(1),
        ..Default::default()
    };
    f.prove(1, 3);
    let expected = engine::list(&f.source, &req, None).unwrap();
    assert_eq!(expected.total, 2);
    assert_eq!(expected.issues.len(), 1);
    assert_eq!(expected.issues[0].title, "first");
    assert!(expected.has_more);

    let assert_page = |f: &Fixture, now| {
        let span = super::super::list_spans::Span::new();
        let actual = f.board.list(&req, now, MAX_FRESH_MS).unwrap();
        assert_eq!(
            crate::output::list_json(&actual.value),
            crate::output::list_json(&expected)
        );
        let line = span.line();
        let calls = |prefix: &str| {
            line.split_whitespace()
                .find_map(|field| field.strip_prefix(prefix))
                .unwrap()
                .parse::<usize>()
                .unwrap()
        };
        assert!(calls("selection_query_calls=") > 0, "{line}");
        assert_eq!(calls("whole_query_calls="), 0, "{line}");
    };
    assert_page(&f, 4);

    let expired = 3 + MAX_FRESH_MS + 1;
    let assert_expired = |f: &Fixture, now| {
        let error = f.board.list(&req, now, MAX_FRESH_MS).unwrap_err();
        assert_eq!(error.kind, crate::error::ErrorKind::Refused);
        assert_eq!(error.message, "replica bounded freshness is UNKNOWN");
    };
    assert_expired(&f, expired);
    let heartbeat = f.session.heartbeat();
    f.board
        .apply_frame(heartbeat.event, &heartbeat.data, expired + 1)
        .unwrap();
    assert_expired(&f, expired + 2);

    f.prove(2, expired + 3);
    assert_page(&f, expired + 4);
}

#[test]
fn render_accounting_preserves_budget_and_legacy_wire_shape() {
    let mut f = Fixture::new();
    f.prove(1, 3);
    for parked in [false, true] {
        let req = f.request(&["sd", "list"]);
        let mut reply = render(&mut f.board, &f.config, &f.cfg, req, 4).unwrap();
        reply.bound_ms = 1000;
        account_render(&mut reply, 2500, 3500, parked, 5000, false).unwrap();
        assert_eq!(
            end_to_end_ms(
                reply.bound_ms,
                reply.held_ms,
                if parked { 3520 } else { 2520 }
            ),
            3520
        );
        if !parked {
            let old: OldReply = decode(&encode(&reply).unwrap()).unwrap();
            assert_eq!(old.bound_ms, 1000);
        }
        reply.bound_ms = 3000;
        assert!(account_render(&mut reply, 2500, 3500, parked, 5000, false).is_err());
        reply.bound_ms = 0;
        assert!(account_render(&mut reply, 0, 0, parked, 5000, true).is_err());
    }
}

#[test]
fn single_slow_unparked_render_does_not_retry() {
    let mut f = Fixture::new();
    f.prove(1, 3);
    let mut config: Value = serde_json::from_slice(&fs::read(&f.config_path).unwrap()).unwrap();
    config["max_freshness_ms"] = json!(500);
    fs::write(&f.config_path, encode(&config).unwrap()).unwrap();
    let req = f.request(&["sd", "list"]);
    let mut reply = render(&mut f.board, &f.config, &f.cfg, req, 4).unwrap();
    reply.bound_ms = 50;
    account_render(&mut reply, 300, 300, false, 500, false).unwrap();
    let listener = UnixListener::bind(&f.config.socket).unwrap();
    fs::set_permissions(&f.config.socket, fs::Permissions::from_mode(0o600)).unwrap();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let _: Request = receive(&mut stream, MAX_REQUEST).unwrap();
        thread::sleep(Duration::from_millis(300));
        send(&mut stream, &Ok::<_, String>(reply), MAX_REPLY).unwrap();
        // Closing the listener makes any unexpected retry fail immediately.
    });
    let cli = Cli::try_parse_from(["sd", "list"]).unwrap();
    let result = read_diagnostic(&cli, &f.cfg, &context(), &f.config_path, false).unwrap();
    server.join().unwrap();
    assert!(!result.stderr.contains("retrying"), "{}", result.stderr);
}

#[test]
fn a_typed_hand_off_completes_projection_ready_for_that_read_only() {
    let mut f = Fixture::new();
    f.prove(1, 3);
    let args = ["sd", "--json", "ready"];
    let cli = Cli::try_parse_from(args).unwrap();
    let expected = super::super::dispatch(&cli, &f.cfg, &context(), &mut f.source).unwrap();
    let mut request = f.request(&args);
    request.typed_directive = Some(typed_side::Typed {
        targets: vec!["sd-elsewhere".into()],
        age_s: 12,
    });
    let got = render(&mut f.board, &f.config, &f.cfg, request, 4).unwrap();
    // Typed evidence known: the same rows as a store holding every graph.
    assert_eq!(got.result.stdout, expected.stdout);
    assert!(got.result.stderr.contains("cached side-read 12 s old"));
    // A stale hand-off is not admitted, and none leaks into the next read.
    for typed in [
        Some(typed_side::Typed {
            targets: vec![],
            age_s: typed_side::TTL_S + 1,
        }),
        None,
    ] {
        let mut request = f.request(&args);
        request.typed_directive = typed;
        let got = render(&mut f.board, &f.config, &f.cfg, request, 4).unwrap();
        assert_eq!(unmark_partial(&cli, &got.result.stdout), expected.stdout);
        assert!(got.result.stderr.contains("PARTIAL"));
    }
}

/// The reader never drops the directive order silently: a page that needs more
/// parent links than the bound is answered in the ordinary order, and every
/// row and a warning say so.
#[test]
fn the_reader_marks_a_page_whose_parent_links_pass_the_bound() {
    use quipu::{Datum, Op, Value as Fact};
    let mut f = Fixture::new();
    let entity = f.source.store().lookup(&vocab::item_iri(&f.id)).unwrap();
    let entity = entity.unwrap();
    let graph = f.source.store().lookup(GRAPH).unwrap().unwrap();
    let store = f.source.store_mut();
    store.shacl_config_mut().validate_on_write = false;
    let parent = store.intern(&vocab::term::child_of()).unwrap();
    let label = store.intern(&vocab::term::label()).unwrap();
    let mut facts = vec![(label, Fact::Str("stiwi-directive".into()))];
    for n in 0..=crate::directive_rank::MAX_LINKS {
        let far = store.intern(&vocab::item_iri(&format!("far-{n}"))).unwrap();
        facts.push((parent, Fact::Ref(far)));
    }
    let facts: Vec<Datum> = facts
        .into_iter()
        .map(|(attribute, value)| Datum {
            entity,
            attribute,
            value,
            valid_from: context().now,
            valid_to: None,
            op: Op::Assert,
        })
        .collect();
    store
        .transact_to_graph(&facts, &context().now, None, None, graph)
        .unwrap();
    f.prove(1, 3);
    let request = f.request(&["sd", "--json", "ready"]);
    let got = render(&mut f.board, &f.config, &f.cfg, request, 4).unwrap();
    assert_eq!(got.result.code, 0);
    let rows: Value = serde_json::from_str(&got.result.stdout).unwrap();
    assert_eq!(rows[0]["id"], f.id.as_str());
    assert_eq!(rows[0]["directive_ordering"], "unavailable");
    let warning = &got.result.stderr;
    assert!(warning.contains("UNAVAILABLE (directive rank link bound)"));
}

#[test]
fn a_restart_resumes_the_snapshot_and_falls_back_to_the_pinned_bootstrap() {
    let mut fx = Fixture::new();
    let path = fx._dir.path().join("replica.snapshot");
    fx.config.snapshot = Some(path.clone());
    let start = |c: &Config| {
        let (board, origin) = c.startup_board().unwrap();
        if let (snapshot::Origin::Bootstrap, Some(path)) = (&origin, &c.snapshot) {
            assert!(finish_refresh(
                &board,
                path,
                &mut snapshot::Refresh::new(snapshot::Origin::Bootstrap),
                0
            ));
        }
        (board.applied_source_tx(), origin)
    };
    let pinned = fx.board.applied_source_tx();
    // First start: no image yet. Replay the cut, then write a private image.
    assert!(matches!(start(&fx.config), (tx, snapshot::Origin::Bootstrap) if tx == pinned));
    let meta = fs::symlink_metadata(&path).unwrap();
    assert!(meta.is_file() && meta.mode() & 0o777 == 0o600);
    // A restart resumes it.
    assert!(matches!(start(&fx.config), (tx, snapshot::Origin::Snapshot) if tx == pinned));
    // A damaged image falls back to the cut and is replaced by a good one.
    fs::write(&path, b"not a store").unwrap();
    assert!(matches!(
        start(&fx.config),
        (_, snapshot::Origin::Bootstrap)
    ));
    assert!(matches!(start(&fx.config), (_, snapshot::Origin::Snapshot)));
    // An image readable by others is not trusted.
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(matches!(
        start(&fx.config),
        (_, snapshot::Origin::Bootstrap)
    ));
    assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
    // A symlinked image is never followed; the write replaces the link itself.
    let elsewhere = fx._dir.path().join("elsewhere");
    fs::rename(&path, &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &path).unwrap();
    assert!(matches!(
        start(&fx.config),
        (_, snapshot::Origin::Bootstrap)
    ));
    assert!(fs::symlink_metadata(&path).unwrap().is_file());
    // A stream that ends the lineage deletes the image: the next start replays.
    snapshot::discard(&path);
    assert!(fs::symlink_metadata(&path).is_err());
    assert!(matches!(
        start(&fx.config),
        (_, snapshot::Origin::Bootstrap)
    ));
    // Without a snapshot configured, every start replays the cut.
    fx.config.snapshot = None;
    assert!(matches!(
        start(&fx.config),
        (_, snapshot::Origin::Bootstrap)
    ));
}

/// A packet copy with one field changed, loaded through the normal path.
fn packet_with(fx: &Fixture, name: &str, change: impl FnOnce(&mut Value)) -> Config {
    let mut packet: Value = serde_json::from_slice(&fs::read(&fx.config_path).unwrap()).unwrap();
    change(&mut packet);
    let path = fx._dir.path().join(name);
    fs::write(&path, encode(&packet).unwrap()).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    Config::load(&path, &fx.cfg).unwrap()
}

/// A fresh private staging directory under the fixture.
fn staging(fx: &Fixture) -> PathBuf {
    let dir = fx._dir.path().join("staging");
    fs::create_dir_all(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

/// A non-empty private file with known bytes.
fn sentinel(path: &Path) -> Vec<u8> {
    let bytes = format!("sentinel {}", path.display()).into_bytes();
    fs::write(path, &bytes).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    bytes
}

/// No temporary file is left in `dir`.
fn no_temps(dir: &Path, case: &str) {
    let temps: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(temps.is_empty(), "{case}: temporary left: {temps:?}");
}

/// An image that writes cleanly but is not a store.
fn not_a_store(_: &StreamBoard, _: &Path, file: &mut fs::File) -> Result<()> {
    file.write_all(b"written, not a store")
        .map_err(|e| SdError::refused(e.to_string()))
}

#[test]
fn an_offline_image_resumes_at_the_bootstrap_cursor_without_network_or_socket() {
    let fx = Fixture::new();
    let staged = staging(&fx).join("replica.snapshot");
    let active = fx._dir.path().join("replica.snapshot");
    packet_with(&fx, "live.json", |p| p["snapshot"] = json!(active));
    let live_path = fx._dir.path().join("live.json");
    let live = Config::load(&live_path, &fx.cfg).unwrap();
    // The fixture's credential file does not exist and its URL is closed: any
    // credential read or network call would fail this.
    let out = write_snapshot(&fx.cfg, &live_path, &staged).unwrap();
    let pinned = fx.config.bootstrap().unwrap().applied_source_tx().unwrap();
    assert_eq!(out.code, 0);
    let data: Value = serde_json::from_str(&out.stdout).unwrap();
    assert_eq!(data["source_tx"], json!(pinned));
    assert_eq!(data["verified"], json!("resumed"));
    assert_eq!(
        (&data["network"], &data["socket"]),
        (&json!(false), &json!(false))
    );
    assert!(!fx.config.socket.exists(), "no socket is bound");
    assert!(!fx.config.replication_credential_file.exists());
    let meta = fs::symlink_metadata(&staged).unwrap();
    assert!(meta.is_file() && meta.mode() & 0o777 == 0o600 && meta.nlink() == 1);
    assert_eq!(data["bytes"], json!(meta.len()));
    assert!(!active.exists(), "the active image path is not touched");
    no_temps(staged.parent().unwrap(), "success");
    // Installed at the active path, the serving start resumes it.
    fs::rename(&staged, &active).unwrap();
    let (board, origin) = live.startup_board().unwrap();
    assert!(matches!(origin, snapshot::Origin::Snapshot));
    assert_eq!(board.applied_source_tx(), Some(pinned));
}

#[test]
fn an_offline_write_never_replaces_or_removes_an_input() {
    // malcolm's review fixture: each input the command reads, given as the
    // staged path, must be refused and left byte-for-byte unchanged.
    for name in ["packet", "manifest", "bootstrap", "credential"] {
        let fx = Fixture::new();
        let destination = match name {
            "packet" => fx.config_path.clone(),
            "manifest" => fx.config.manifest.clone(),
            "bootstrap" => fx.config.bootstrap.clone(),
            _ => fx.config.replication_credential_file.clone(),
        };
        if name == "credential" {
            sentinel(&destination);
        }
        let before = fs::read(&destination).unwrap();
        assert!(!before.is_empty());
        let out = write_snapshot(&fx.cfg, &fx.config_path, &destination);
        assert!(out.is_err(), "{name}: accepted as a staged path");
        assert_eq!(fs::read(&destination).ok(), Some(before), "{name}: changed");
        no_temps(fx._dir.path(), name);
    }
    // Inputs that do not exist yet are refused by name: the credential, the
    // socket and the active image, however the path is spelled.
    let fx = Fixture::new();
    let active = fx._dir.path().join("replica.snapshot");
    let live = packet_with(&fx, "live.json", |p| p["snapshot"] = json!(active));
    let sub = staging(&fx);
    for staged in [
        live.replication_credential_file.clone(),
        live.socket.clone(),
        active.clone(),
        sub.join("..").join("replica.snapshot"),
    ] {
        let e = live.write_offline_snapshot(&staged).unwrap_err();
        assert!(e.message.contains("names a reader input"), "{}", e.message);
        assert!(!staged.exists(), "{} was created", staged.display());
    }
}

#[test]
fn an_existing_staged_path_is_refused_and_left_untouched() {
    let fx = Fixture::new();
    let dir = staging(&fx);
    // A file, a hard link to the active image, a directory, and symlinks
    // (live and dangling) to the active image.
    let active = fx._dir.path().join("replica.snapshot");
    let live = packet_with(&fx, "live.json", |p| p["snapshot"] = json!(active));
    let file = dir.join("stale.snapshot");
    let stale = sentinel(&file);
    assert!(live.write_offline_snapshot(&file).is_err());
    assert_eq!(fs::read(&file).unwrap(), stale);
    let unborn = dir.join("dangling.snapshot");
    std::os::unix::fs::symlink(&active, &unborn).unwrap();
    assert!(live.write_offline_snapshot(&unborn).is_err());
    assert!(!active.exists(), "a dangling link was not followed");
    let image = sentinel(&active);
    let hard = dir.join("hard.snapshot");
    fs::hard_link(&active, &hard).unwrap();
    let soft = dir.join("soft.snapshot");
    std::os::unix::fs::symlink(&active, &soft).unwrap();
    let sub = dir.join("sub.snapshot");
    fs::create_dir(&sub).unwrap();
    for staged in [&hard, &soft, &sub] {
        let e = live.write_offline_snapshot(staged).unwrap_err();
        assert!(e.message.contains("existing staged path"), "{}", e.message);
    }
    assert_eq!(fs::read(&active).unwrap(), image);
    assert!(fs::symlink_metadata(&sub).unwrap().is_dir());
    no_temps(&dir, "existing");
}

#[test]
fn an_offline_image_does_not_resume_under_another_pin_or_when_damaged() {
    let fx = Fixture::new();
    let staged = staging(&fx).join("replica.snapshot");
    let tx = fx.config.write_offline_snapshot(&staged).unwrap().source_tx;
    assert_eq!(fx.config.verify_image(&staged, tx).unwrap(), tx);
    assert!(fx.config.verify_image(&staged, tx + 1).is_err());
    // Another stream key is another pin.
    let other = packet_with(&fx, "other-key.json", |p| {
        p["stream_key"] = json!("ab".repeat(32))
    });
    assert!(other.resume(&staged).is_err());
    // A manifest that no longer matches its operator pin.
    let repinned = packet_with(&fx, "other-pin.json", |p| {
        p["manifest_sha256"] = json!("00".repeat(32))
    });
    assert!(repinned.resume(&staged).is_err());
    // Truncated, then corrupted.
    let image = fs::read(&staged).unwrap();
    fs::write(&staged, &image[..image.len() / 2]).unwrap();
    assert!(fx.config.resume(&staged).is_err());
    let mut bad = image.clone();
    for b in bad.iter_mut().skip(100).step_by(97) {
        *b ^= 0xff;
    }
    fs::write(&staged, &bad).unwrap();
    assert!(fx.config.resume(&staged).is_err());
}

#[test]
fn a_failed_offline_write_publishes_nothing_and_removes_only_its_temp() {
    let fx = Fixture::new();
    let dir = staging(&fx);
    let staged = dir.join("replica.snapshot");
    // The active image is named what the first writer derived as the staged
    // path's partial; a foreign partial sits beside it. Both are inputs that
    // no path may touch.
    let active = dir.join("replica.snapshot.partial");
    let live = packet_with(&fx, "live.json", |p| p["snapshot"] = json!(active));
    let foreign = dir.join("other.snapshot.partial");
    let (active_bytes, foreign_bytes) = (sentinel(&active), sentinel(&foreign));
    let manifest = fs::read(&live.manifest).unwrap();
    let intact = |case: &str| {
        assert_eq!(fs::read(&active).unwrap(), active_bytes, "{case}: active");
        assert_eq!(
            fs::read(&foreign).unwrap(),
            foreign_bytes,
            "{case}: foreign"
        );
        assert_eq!(
            fs::read(&live.manifest).unwrap(),
            manifest,
            "{case}: manifest"
        );
        no_temps(&dir, case);
    };
    // An image that writes but does not resume: nothing is published.
    let e = live
        .write_offline_snapshot_with(&staged, not_a_store)
        .unwrap_err();
    assert!(e.message.contains("not a store image"), "{}", e.message);
    assert!(!staged.exists());
    intact("verify failure");
    // A write error.
    let e = live
        .write_offline_snapshot_with(&staged, |_, _, _| Err(SdError::refused("disk full")))
        .unwrap_err();
    assert!(e.message.contains("disk full"));
    assert!(!staged.exists());
    intact("write error");
    // A bootstrap failure (the manifest no longer matches its pin).
    let broken = packet_with(&fx, "broken.json", |p| {
        p["snapshot"] = json!(active);
        p["manifest_sha256"] = json!("00".repeat(32));
    });
    assert!(broken.write_offline_snapshot(&staged).is_err());
    assert!(!staged.exists());
    intact("bootstrap failure");
    // A file that appears at the staged path after the check (a racing
    // writer) is never replaced: publication is link(), not rename().
    let raced = live
        .write_offline_snapshot_with(&staged, |board, temp, _| {
            sentinel(&staged);
            board.snapshot(temp)
        })
        .unwrap_err();
    assert!(
        raced.message.to_lowercase().contains("exists"),
        "{}",
        raced.message
    );
    assert_eq!(
        fs::read(&staged).unwrap(),
        format!("sentinel {}", staged.display()).into_bytes()
    );
    fs::remove_file(&staged).unwrap();
    intact("raced destination");
    // A staged path outside a private directory is refused before any replay.
    let open = fx._dir.path().join("open");
    fs::create_dir(&open).unwrap();
    fs::set_permissions(&open, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(live
        .write_offline_snapshot(&open.join("x.snapshot"))
        .is_err());
    assert!(!open.join("x.snapshot").exists());
    // Success, then the serving writer, which still replaces its own image.
    live.write_offline_snapshot(&staged).unwrap();
    intact("success");
    let board = live.bootstrap().unwrap();
    let serving = dir.join("serving.snapshot");
    assert!(finish_refresh(
        &board,
        &serving,
        &mut snapshot::Refresh::new(snapshot::Origin::Bootstrap),
        0
    ));
    assert!(finish_refresh(
        &board,
        &serving,
        &mut snapshot::Refresh::new(snapshot::Origin::Bootstrap),
        0
    ));
    intact("serving write");
}

#[test]
fn a_failed_temp_cleanup_is_reported_with_the_published_state() {
    let fx = Fixture::new();
    let dir = staging(&fx);
    let staged = dir.join("replica.snapshot");
    let injected = || std::io::Error::other("injected unlink failure");
    // After publication: the image stays published and verified, and the
    // leftover temporary file is named, never silently ignored.
    let written = fx
        .config
        .write_offline_snapshot_using(
            &staged,
            |board, temp, _| board.snapshot(temp),
            |_| Err(injected()),
        )
        .unwrap();
    let (temp, error) = written.temp_left.clone().expect("cleanup failure reported");
    assert!(error.contains("injected"), "{error}");
    assert!(temp.exists() && temp.parent() == staged.parent());
    assert_eq!(written.bytes, fs::metadata(&staged).unwrap().len());
    assert_eq!(
        fx.config.verify_image(&staged, written.source_tx).unwrap(),
        written.source_tx
    );
    let out = offline_outcome(&written);
    assert_eq!(out.code, 1, "an unattended run must see the leftover");
    let data: Value = serde_json::from_str(&out.stdout).unwrap();
    assert_eq!(data["published"], json!(true));
    assert_eq!(data["temp_left"]["path"], json!(temp));
    assert!(out.stderr.contains("not removed"), "{}", out.stderr);
    fs::remove_file(&temp).unwrap();
    // A clean run reports exit 0 and no leftover.
    let clean = dir.join("clean.snapshot");
    let written = fx.config.write_offline_snapshot(&clean).unwrap();
    assert!(written.temp_left.is_none());
    let out = offline_outcome(&written);
    assert_eq!(out.code, 0);
    assert!(serde_json::from_str::<Value>(&out.stdout)
        .unwrap()
        .get("temp_left")
        .is_none());
    no_temps(&dir, "clean");
    // Before publication: the run fails, nothing is published, and the
    // error names the temporary file that was not removed.
    let failed = dir.join("failed.snapshot");
    let e = fx
        .config
        .write_offline_snapshot_using(&failed, not_a_store, |_| Err(injected()))
        .unwrap_err();
    assert!(e.message.contains("not a store image"), "{}", e.message);
    assert!(
        e.message.contains("was not removed: injected"),
        "{}",
        e.message
    );
    assert!(!failed.exists());
}

#[test]
fn the_result_envelope_says_whether_a_cleanup_failure_published() {
    let fx = Fixture::new();
    let dir = staging(&fx);
    let envelope = |staged: &Path, outcome: Outcome| {
        let cli = Cli::try_parse_from([
            "sd",
            "--result-json",
            "read-stream",
            "--config",
            fx.config_path.to_str().unwrap(),
            "--write-snapshot",
            staged.to_str().unwrap(),
        ])
        .unwrap();
        let out = super::super::result::capture(&cli, None, || outcome);
        // A failure envelope is body-free: no path and no OS text leaves it.
        if out.code != 0 {
            for leak in [staged.to_str().unwrap(), dir.to_str().unwrap(), "injected"] {
                assert!(
                    !out.stdout.contains(leak) && !out.stderr.contains(leak),
                    "{leak} leaked"
                );
            }
        }
        (
            out.code,
            serde_json::from_str::<Value>(&out.stdout).unwrap(),
        )
    };
    // Published and verified, then the temporary file's removal failed.
    let staged = dir.join("published.snapshot");
    let written = fx.config.write_offline_snapshot_using(
        &staged,
        |board, temp, _| board.snapshot(temp),
        |_| Err(std::io::Error::other("injected unlink failure")),
    );
    let temp = written.as_ref().unwrap().temp_left.clone().unwrap().0;
    let (code, env) = envelope(&staged, offline_result(written).unwrap());
    assert_eq!(code, 1);
    assert_eq!(env["ok"], json!(false));
    assert_eq!(env["error"]["code"], json!(PUBLISHED_CLEANUP_FAILED));
    assert_eq!(env["error"]["category"], json!("PARTIAL"));
    assert!(staged.exists());
    fs::remove_file(&temp).unwrap();
    // Not published (the image did not resume), and the removal failed too.
    let failed = dir.join("failed.snapshot");
    let written = fx
        .config
        .write_offline_snapshot_using(&failed, not_a_store, |_| {
            Err(std::io::Error::other("injected unlink failure"))
        });
    let outcome = offline_result(written).unwrap();
    assert_ne!(outcome.code, 0);
    let (code, env) = envelope(&failed, outcome);
    assert_ne!(code, 0);
    assert_eq!(env["error"]["code"], json!(UNPUBLISHED_CLEANUP_FAILED));
    assert_ne!(env["error"]["category"], json!("PARTIAL"));
    assert!(!failed.exists());
    // A failure whose cleanup succeeded keeps its ordinary error.
    let plain = dir.join("plain.snapshot");
    let e = offline_result(fx.config.write_offline_snapshot_with(&plain, not_a_store)).unwrap_err();
    assert!(e.message.contains("not a store image"), "{}", e.message);
    // And success is exit 0 with its data intact.
    let ok = dir.join("ok.snapshot");
    let (code, env) = envelope(
        &ok,
        offline_result(fx.config.write_offline_snapshot(&ok)).unwrap(),
    );
    assert_eq!((code, &env["ok"]), (0, &json!(true)));
    assert_eq!(env["data"]["published"], json!(true));
    for entry in fs::read_dir(&dir).unwrap().filter_map(|e| e.ok()) {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.ends_with(".tmp") {
            fs::remove_file(entry.path()).unwrap();
        }
    }
}

#[test]
fn write_snapshot_excludes_check_and_needs_a_staged_path() {
    let base = ["sd", "read-stream", "--config", "/p/reader.json"];
    assert!(
        Cli::try_parse_from(base.iter().chain(&["--check", "--write-snapshot", "/s/i"])).is_err()
    );
    assert!(Cli::try_parse_from(base.iter().chain(&["--write-snapshot"])).is_err());
    let cli = Cli::try_parse_from(base.iter().chain(&["--write-snapshot", "/s/i"])).unwrap();
    assert!(matches!(cli.command,
        Command::ReadStream { check: false, write_snapshot: Some(ref p), .. } if p == Path::new("/s/i")));
}

#[test]
fn a_missing_pinned_parent_names_its_input_without_path_text() {
    // An offline --write-snapshot once failed rc 5 saying only "local transport or pinned input
    // unavailable" when the snapshot directory was absent.
    let fx = Fixture::new();
    let gone = fx._dir.path().join("absent-dir");
    let mut packet: Value = serde_json::from_slice(&fs::read(&fx.config_path).unwrap()).unwrap();
    let original = packet.clone();
    let load = |packet: &Value| {
        fs::write(&fx.config_path, encode(packet).unwrap()).unwrap();
        Config::load(&fx.config_path, &fx.cfg)
    };
    for (key, label) in [("snapshot", "snapshot parent"), ("socket", "socket parent")] {
        packet = original.clone();
        packet[key] = json!(gone.join("x"));
        let error = load(&packet).unwrap_err();
        assert!(
            error
                .message
                .contains(&format!("pinned input unavailable: {label}")),
            "{}",
            error.message
        );
        assert!(!error.message.contains("absent-dir"), "{}", error.message);
    }
    let config = load(&original).unwrap();
    let error = config
        .write_offline_snapshot(&gone.join("image"))
        .unwrap_err();
    assert!(
        error
            .message
            .contains("pinned input unavailable: staged snapshot parent"),
        "{}",
        error.message
    );
    assert!(!error.message.contains("absent-dir"));
}

#[test]
fn an_offline_write_needs_neither_the_socket_nor_the_active_snapshot_directory() {
    // --write-snapshot reads no socket and never the active image, so a packet
    // naming them in directories that do not exist yet still stages an image.
    let fx = Fixture::new();
    let gone = fx._dir.path().join("absent-dir");
    let write = |name: &str, change: &dyn Fn(&mut Value)| {
        let mut packet: Value =
            serde_json::from_slice(&fs::read(&fx.config_path).unwrap()).unwrap();
        change(&mut packet);
        let path = fx._dir.path().join(name);
        fs::write(&path, encode(&packet).unwrap()).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        path
    };
    let live_path = write("live.json", &|p| {
        p["snapshot"] = json!(gone.join("replica.snapshot"));
        p["socket"] = json!(gone.join("reader.sock"));
    });
    let error = Config::load(&live_path, &fx.cfg).unwrap_err();
    assert!(error
        .message
        .contains("pinned input unavailable: socket parent"));
    let staged = staging(&fx).join("replica.snapshot");
    let out = write_snapshot(&fx.cfg, &live_path, &staged).unwrap();
    assert_eq!(out.code, 0);
    assert!(staged.is_file());
    assert!(!gone.exists(), "no directory is created");
    // The packet's pins are still checked: a relative path stays refused.
    for key in ["snapshot", "socket"] {
        let relative = write("relative.json", &|p| p[key] = json!("relative/x"));
        let error = write_snapshot(&fx.cfg, &relative, &staging(&fx).join(key)).unwrap_err();
        assert!(
            error
                .message
                .contains(&format!("absolute local {key} required")),
            "{}",
            error.message
        );
    }
}

#[test]
fn a_snapshot_path_must_be_absolute_in_a_private_directory() {
    let fx = Fixture::new();
    let mut packet: Value = serde_json::from_slice(&fs::read(&fx.config_path).unwrap()).unwrap();
    let load = |packet: &Value| {
        fs::write(&fx.config_path, encode(packet).unwrap()).unwrap();
        Config::load(&fx.config_path, &fx.cfg)
    };
    packet["snapshot"] = json!(fx._dir.path().join("replica.snapshot"));
    assert!(load(&packet).unwrap().snapshot.is_some());
    packet["snapshot"] = json!("relative.snapshot");
    assert!(load(&packet).is_err());
    let open = fx._dir.path().join("open");
    fs::create_dir(&open).unwrap();
    fs::set_permissions(&open, fs::Permissions::from_mode(0o755)).unwrap();
    packet["snapshot"] = json!(open.join("replica.snapshot"));
    assert!(load(&packet).is_err());
}

#[test]
fn snapshot_refresh_waits_for_applied_frames_and_the_interval() {
    let mut refresh = snapshot::Refresh::new(snapshot::Origin::Snapshot);
    assert!(
        !refresh.due(snapshot::REFRESH_EVERY_MS * 2),
        "nothing applied"
    );
    refresh.applied();
    assert!(!refresh.due(snapshot::REFRESH_EVERY_MS - 1));
    assert!(refresh.due(snapshot::REFRESH_EVERY_MS));
    let f = Fixture::new();
    assert!(finish_refresh(
        &f.board,
        &f._dir.path().join("image"),
        &mut refresh,
        snapshot::REFRESH_EVERY_MS
    ));
    assert!(
        !refresh.due(snapshot::REFRESH_EVERY_MS * 3),
        "clean after a write"
    );
    use quipu::applier::Outcome as O;
    assert!(!snapshot::ends_lineage(&O::Buffered { source_tx: 1 }));
}

#[test]
fn a_failed_snapshot_write_is_not_fatal_to_the_serving_loop_or_startup() {
    let mut fx = Fixture::new();
    let dir = staging(&fx);
    let every = snapshot::REFRESH_EVERY_MS;
    // The image path names a non-empty directory: every write fails.
    let path = dir.join("replica.snapshot");
    fs::create_dir(&path).unwrap();
    let kept = sentinel(&path.join("kept"));
    let mut refresh = snapshot::Refresh::new(snapshot::Origin::Snapshot);
    assert_eq!(
        snapshot::refresh_if_due(&fx.board, &path, &mut refresh, every),
        None,
        "nothing applied"
    );
    refresh.applied();
    assert!(!finish_refresh(&fx.board, &path, &mut refresh, every));
    // The loop goes on: the board still holds its cursor, nothing at the path
    // changed, no temporary is left, and the retry waits a full interval.
    assert_eq!(
        fx.board.applied_source_tx(),
        fx.config.bootstrap().unwrap().applied_source_tx()
    );
    assert_eq!(fs::read(path.join("kept")).unwrap(), kept);
    no_temps(&dir, "failed refresh");
    refresh.applied();
    assert_eq!(
        snapshot::refresh_if_due(&fx.board, &path, &mut refresh, every * 2 - 1),
        None
    );
    // Once the path is writable again, the next due write lands and resumes.
    fs::remove_dir_all(&path).unwrap();
    assert!(finish_refresh(&fx.board, &path, &mut refresh, every * 2));
    let tx = fx.board.applied_source_tx().unwrap();
    assert_eq!(fx.config.verify_image(&path, tx).unwrap(), tx);
    // A starting reader whose image cannot be written still serves its cut.
    let blocked = dir.join("blocked.snapshot");
    fs::create_dir(&blocked).unwrap();
    sentinel(&blocked.join("kept"));
    fx.config.snapshot = Some(blocked.clone());
    let (board, origin) = fx.config.startup_board().unwrap();
    assert!(matches!(origin, snapshot::Origin::Bootstrap));
    assert_eq!(board.applied_source_tx(), Some(tx));
    assert!(fs::symlink_metadata(&blocked).unwrap().is_dir());
    assert!(!finish_refresh(
        &board,
        &blocked,
        &mut snapshot::Refresh::new(origin),
        0
    ));
    no_temps(&dir, "failed startup write");
}

#[test]
fn strict_query_requires_matching_versions_and_preserves_the_legacy_reply() {
    let mut f = Fixture::new();
    f.prove(1, 10);
    let text = r#"SELECT ?iri ?literal WHERE { VALUES (?iri ?literal) { (<https://schema.org/name> "https://schema.org/name") } }"#;
    let primary_url = f.config.primary_url.clone();
    let principal = f.config.principal.clone();
    let request = |version, args| Request {
        version,
        primary_url: primary_url.clone(),
        graph: GRAPH.into(),
        principal: principal.clone(),
        command: "read-stream-query".into(),
        args,
        json: true,
        format: None,
        actor: "reader".into(),
        now: context().now,
        max_ms: 5000,
        park_ms: None,
        typed_directive: None,
        debug_phases: false,
        diagnostic: None,
    };
    let legacy = json!({"query":text});
    let typed = json!({"query":text,"term_format":"rdf-terms-v2"});
    let before = render(
        &mut f.board,
        &f.config,
        &f.cfg,
        request(1, legacy.clone()),
        11,
    )
    .unwrap();
    for bad in [
        request(1, typed.clone()),
        request(2, legacy.clone()),
        request(2, json!({"query":text,"term_format":"unknown"})),
        request(
            2,
            json!({"query":text,"term_format":"rdf-terms-v2","profile":true}),
        ),
        request(
            2,
            json!({"query":"ASK { ?s ?p ?o }","term_format":"rdf-terms-v2"}),
        ),
    ] {
        assert!(render(&mut f.board, &f.config, &f.cfg, bad, 11).is_err());
    }
    let reply = render(&mut f.board, &f.config, &f.cfg, request(2, typed), 11).unwrap();
    assert_eq!(reply.version, 2);
    query_terms::validate(&reply.result.stdout).unwrap();
    let result: Value = decode(reply.result.stdout.as_bytes()).unwrap();
    let row = &result["rows"][0];
    assert_eq!(row["iri"]["type"], "uri");
    assert_eq!(row["literal"]["type"], "literal");
    assert_eq!(row["iri"]["value"], row["literal"]["value"]);
    let after = render(&mut f.board, &f.config, &f.cfg, request(1, legacy), 11).unwrap();
    assert_eq!(after.version, 1);
    assert_eq!(before.result.stdout, after.result.stdout);
}

#[test]
fn strict_projection_rejects_incomplete_or_malformed_cells() {
    let contract = quipu::rdf_terms_v2::CONTRACT;
    let select = |row: Value| {
        json!({"contract":contract,"result_kind":"select","count":2,
        "columns":["x"],"rows":[row,row],"truncated":false})
        .to_string()
    };
    for cell in [
        json!(null),
        json!({"type":"bnode","value":"b1"}),
        json!({"type":"literal","value":"hello","xml:lang":"en","datatype":"http://www.w3.org/1999/02/22-rdf-syntax-ns#langString"}),
        json!({"type":"literal","value":"not-a-number","datatype":"http://www.w3.org/2001/XMLSchema#integer"}),
    ] {
        query_terms::validate(&select(json!({"x":cell}))).unwrap();
    }
    for row in [
        json!({}),
        json!({"x":null,"extra":null}),
        json!({"x":"urn:item"}),
        json!({"x":{"type":"uri","value":"not an iri"}}),
        json!({"x":{"type":"literal","value":"x"}}),
        json!({"x":{"type":"literal","value":"x","datatype":"urn:type","xml:lang":null}}),
        json!({"x":{"type":"bnode","value":"b1","datatype":"urn:type"}}),
    ] {
        assert!(query_terms::validate(&select(row)).is_err());
    }
    query_terms::validate(
        &json!({"contract":contract,"result_kind":"ask","result":false}).to_string(),
    )
    .unwrap();
    assert!(query_terms::validate(r#"{"result":false}"#).is_err());
}

/// A configured read while the reader is still loading its bootstrap: the
/// socket is not bound yet, so the client used to answer UNKNOWN, the same as
/// a broken binding. With the reader's startup marker it is a typed, retryable
/// BUSY (exit 9); without one (or with a dead or unsafe one) it stays UNKNOWN.
#[test]
fn a_read_while_the_reader_starts_is_busy_with_a_retry_hint_not_unknown() {
    let f = Fixture::new();
    let mut cfg = f.cfg.clone();
    cfg.read_stream_config = Some(f.config_path.clone());
    let show = Cli::try_parse_from(["sd", "--json", "show", "sd-a"]).unwrap();
    let before = super::super::run_with(&show, &cfg).unwrap_err();
    assert_eq!(before.kind, ErrorKind::Refused);
    assert!(
        before.message.starts_with("push read UNKNOWN"),
        "{before:?}"
    );

    let at = SystemTime::now() - Duration::from_secs(12);
    let guard = starting::announce_at(&f.config.socket, std::process::id(), at).unwrap();
    let marker = starting::marker_path(&f.config.socket);
    let mode = fs::symlink_metadata(&marker).unwrap().mode();
    assert_eq!(mode & 0o077, 0, "the marker is private");
    for args in [
        vec!["sd", "--json", "show", "sd-a"],
        vec!["sd", "list"],
        vec!["sd", "ready"],
    ] {
        let cli = Cli::try_parse_from(args).unwrap();
        let busy = super::super::run_with(&cli, &cfg).unwrap_err();
        assert_eq!(busy.kind, ErrorKind::Busy, "{busy:?}");
        assert_eq!(busy.exit_code(), 9);
        assert!(busy.message.starts_with("push read BUSY"), "{busy:?}");
        assert!(!busy.message.contains("UNKNOWN"));
        let details = busy.details.unwrap();
        assert_eq!(details["code"], "reader_starting");
        assert_eq!(details["retryable"], true);
        assert_eq!(details["retry_after_ms"], starting::RETRY_AFTER_MS);
        assert!(details["starting_ms"].as_u64().unwrap() >= 12_000);
    }
    // A socket left behind that nobody listens on is the same "not yet".
    drop(UnixListener::bind(&f.config.socket).unwrap());
    fs::set_permissions(&f.config.socket, fs::Permissions::from_mode(0o600)).unwrap();
    let busy = super::super::run_with(&show, &cfg).unwrap_err();
    assert_eq!(busy.kind, ErrorKind::Busy, "{busy:?}");
    fs::remove_file(&f.config.socket).unwrap();

    // Ready (or failed): the marker is gone and the old answer is back.
    drop(guard);
    assert!(!marker.exists());
    let after = super::super::run_with(&show, &cfg).unwrap_err();
    assert!(after.message.starts_with("push read UNKNOWN"), "{after:?}");

    // A marker whose process is gone is a dead start, not a busy one.
    let mut child = std::process::Command::new("true").spawn().unwrap();
    let dead = child.id();
    child.wait().unwrap();
    let stale = starting::announce_at(&f.config.socket, dead, SystemTime::now()).unwrap();
    let error = super::super::run_with(&show, &cfg).unwrap_err();
    assert!(error.message.starts_with("push read UNKNOWN"), "{error:?}");
    drop(stale);

    // A marker that is not private to this UID is not trusted.
    let open = starting::announce_at(&f.config.socket, std::process::id(), at).unwrap();
    fs::set_permissions(&marker, fs::Permissions::from_mode(0o644)).unwrap();
    let error = super::super::run_with(&show, &cfg).unwrap_err();
    assert!(error.message.starts_with("push read UNKNOWN"), "{error:?}");
    drop(open);
}

/// BUSY lasts only until the reader is ready: once its socket is bound and
/// the marker removed, the same read is served.
#[test]
fn a_busy_read_is_served_once_the_reader_is_ready() {
    let mut f = Fixture::new();
    f.prove(1, 3);
    let guard = starting::announce(&f.config.socket).unwrap();
    let cli = Cli::try_parse_from(["sd", "--json", "list"]).unwrap();
    let busy = read(&cli, &f.cfg, &context(), &f.config_path).unwrap_err();
    assert_eq!(busy.kind, ErrorKind::Busy, "{busy:?}");

    let request = f.request(&["sd", "list"]);
    let reply = render(&mut f.board, &f.config, &f.cfg, request, 4).unwrap();
    let expected = reply.result.stdout.clone();
    let listener = UnixListener::bind(&f.config.socket).unwrap();
    fs::set_permissions(&f.config.socket, fs::Permissions::from_mode(0o600)).unwrap();
    drop(guard);
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        timeout(&stream).unwrap();
        let _: Request = receive(&mut stream, MAX_REQUEST).unwrap();
        send(&mut stream, &Ok::<_, String>(reply), MAX_REPLY).unwrap();
    });
    let got = read(&cli, &f.cfg, &context(), &f.config_path).unwrap();
    assert_eq!(got.stdout, expected);
    server.join().unwrap();
}

/// The reader announces its start before it loads, and a start that fails
/// removes the marker, so a broken reader never reads as merely busy.
#[test]
fn a_failed_reader_start_leaves_no_startup_marker() {
    let f = Fixture::new();
    fs::write(&f.config.manifest, b"{}").unwrap();
    assert!(run(&f.cfg, &f.config_path, false, None).is_err());
    assert!(!starting::marker_path(&f.config.socket).exists());
    assert!(!f.config.socket.exists());
}

/// A write never goes through the reader, so a starting reader cannot hold,
/// queue or drop it: it goes to the primary at once, and a primary that does
/// not take it fails loudly with its own code, never BUSY and never success.
#[test]
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
fn a_write_while_the_reader_starts_goes_to_the_primary_and_fails_loudly() {
    let f = Fixture::new();
    let _guard = starting::announce(&f.config.socket).unwrap();
    let primary = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", primary.local_addr().unwrap());
    let server = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut seen = 0;
        while let Ok(Some((mut stream, _))) =
            crate::native::test_tcp::accept_until(&primary, deadline, || false)
        {
            seen += 1;
            let mut head = [0u8; 4096];
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let _ = stream.read(&mut head);
            let _ = stream.write_all(
                b"HTTP/1.1 503 Service Unavailable\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
            );
            if seen >= 1 {
                break;
            }
        }
        seen
    });
    let mut cfg = f.cfg.clone();
    cfg.location = Location::Url(url);
    cfg.read_stream_config = Some(f.config_path.clone());
    let cli = Cli::try_parse_from(["sd", "comments", "add", "sd-a", "note"]).unwrap();
    assert!(cli.command.writes() && !eligible(&cli.command));
    let error = super::super::run_with(&cli, &cfg).unwrap_err();
    assert_ne!(error.kind, ErrorKind::Busy, "{error:?}");
    assert!(!error.message.contains("push read"), "{error:?}");
    assert_ne!(error.exit_code(), 0);
    assert_eq!(server.join().unwrap(), 1, "the write reached the primary");
}

/// The fixture reader's real answer to the gate's request.
fn answer_head(f: &mut Fixture, now: u64) -> Reply {
    let query = head_request(&f.config);
    render(&mut f.board, &f.config, &f.cfg, query, now).unwrap()
}

/// A serving reader that answers one request with `reply` and returns what it was asked.
fn serve_once(f: &Fixture, reply: std::result::Result<Reply, String>) -> thread::JoinHandle<Value> {
    let _ = fs::remove_file(&f.config.socket);
    let listener = UnixListener::bind(&f.config.socket).unwrap();
    fs::set_permissions(&f.config.socket, fs::Permissions::from_mode(0o600)).unwrap();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        timeout(&stream).unwrap();
        let asked: Value = receive(&mut stream, MAX_REQUEST).unwrap();
        send(&mut stream, &reply, MAX_REPLY).unwrap();
        asked
    })
}

#[test]
fn a_staged_image_is_refused_past_its_lag_bound_and_passes_within_it() {
    let mut f = Fixture::new();
    let staged = staging(&f).join("replica.snapshot");
    write_snapshot(&f.cfg, &f.config_path, &staged).unwrap();
    let image = u64::try_from(f.config.bootstrap().unwrap().applied_source_tx().unwrap()).unwrap();
    let bytes = fs::read(&staged).unwrap();
    // The source moves past the pinned cut; the serving reader proves its head.
    for (nonce, now, title) in [(2, 2, "a"), (3, 4, "b"), (4, 6, "c")] {
        engine::update(
            &mut f.source,
            &context(),
            std::slice::from_ref(&f.id),
            &UpdateReq {
                title: Some(title.into()),
                ..Default::default()
            },
        )
        .unwrap();
        f.prove(nonce, now);
    }
    let head = answer_head(&mut f, 8).source_tx;
    assert!(head > image, "the head {head} moved past the image {image}");
    let lag = head - image;

    // Exactly at the bound: passes, reports both cursors, installs nothing.
    let reply = answer_head(&mut f, 8);
    let server = serve_once(&f, Ok(reply));
    let out = check_snapshot(&f.cfg, &f.config_path, &staged, lag).unwrap();
    let asked = server.join().unwrap();
    let data: Value = serde_json::from_str(&out.stdout).unwrap();
    assert_eq!(
        (
            &data["image_source_tx"],
            &data["head_source_tx"],
            &data["lag_tx"],
            &data["installed"]
        ),
        (&json!(image), &json!(head), &json!(lag), &json!(false))
    );
    // The serving reader was asked one version-1 query with no optional fields,
    // the shape an older reader decodes (its Request denies unknown fields).
    assert_eq!(asked["version"], json!(1));
    assert_eq!(asked["command"], json!("read-stream-query"));
    for absent in ["park_ms", "debug_phases", "typed_directive"] {
        assert!(asked.get(absent).is_none(), "{absent} was sent");
    }

    // One past the bound: refused as a lag, not as UNKNOWN.
    let reply = answer_head(&mut f, 8);
    let server = serve_once(&f, Ok(reply));
    let refused = check_snapshot(&f.cfg, &f.config_path, &staged, lag - 1).unwrap_err();
    server.join().unwrap();
    assert!(
        refused
            .message
            .contains(&format!("lags the live head by {lag} tx")),
        "{}",
        refused.message
    );
    assert!(refused.message.contains("re-stage") && !refused.message.contains("UNKNOWN"));

    assert_eq!(
        fs::read(&staged).unwrap(),
        bytes,
        "the staged image is unchanged"
    );
    no_temps(staged.parent().unwrap(), "check");
}

#[test]
fn an_unreadable_live_head_is_unknown_never_a_pass() {
    let mut f = Fixture::new();
    let staged = staging(&f).join("replica.snapshot");
    write_snapshot(&f.cfg, &f.config_path, &staged).unwrap();
    f.prove(2, 2);
    let huge = u64::MAX;
    // No serving reader at all.
    let e = check_snapshot(&f.cfg, &f.config_path, &staged, huge).unwrap_err();
    assert!(
        e.message.contains("UNKNOWN") && e.message.contains("socket unavailable"),
        "{}",
        e.message
    );
    // A reply under another binding, a stale bound and a relayed refusal: each UNKNOWN,
    // even with an unlimited lag bound.
    let mut foreign = answer_head(&mut f, 3);
    foreign.store_id.push('x');
    let mut stale = answer_head(&mut f, 3);
    stale.bound_ms = f.config.max_freshness_ms + 1;
    for (case, reply) in [
        ("binding", Ok(foreign)),
        ("stale", Ok(stale)),
        (
            "refused",
            Err("push read UNKNOWN: proof expired".to_string()),
        ),
    ] {
        let server = serve_once(&f, reply);
        let e = check_snapshot(&f.cfg, &f.config_path, &staged, huge).unwrap_err();
        server.join().unwrap();
        assert!(e.message.contains("UNKNOWN"), "{case}: {}", e.message);
    }
}

/// The gate's query names no pattern, so no board size can make it scan.
#[test]
fn the_live_head_query_reads_no_facts() {
    use spargebra::{algebra::GraphPattern, Query, SparqlParser};
    let query = SparqlParser::new().parse_query(HEAD_QUERY).unwrap();
    let Query::Ask {
        dataset: None,
        pattern: GraphPattern::Project { inner, .. },
        ..
    } = &query
    else {
        panic!("{query:?}")
    };
    assert!(
        matches!(&**inner, GraphPattern::Bgp { patterns } if patterns.is_empty()),
        "{query:?}"
    );
}

/// The gate's query on a large board, beside the scan it replaced, which
/// already runs out of the reader's deadline at this size in a debug build.
/// `SEEDS_HEAD_FACTS` sets the fact count.
#[test]
#[ignore = "generates a large board; run explicitly"]
fn the_live_head_query_is_fast_on_a_large_board() {
    use quipu::{Datum, Op, Value as QValue};
    let facts: usize = std::env::var("SEEDS_HEAD_FACTS")
        .ok()
        .map_or(200_000, |v| v.parse().unwrap());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("board.db");
    let store = quipu::Store::open(path.to_str().unwrap()).unwrap();
    let mut board = QuipuBackend::writable(store, GRAPH).unwrap();
    let graph = board.store().lookup(GRAPH).unwrap().unwrap();
    let fact = Datum {
        entity: board.store().intern("urn:test:fact").unwrap(),
        attribute: board.store().intern("https://schema.org/text").unwrap(),
        value: QValue::Str("template".into()),
        valid_from: context().now,
        valid_to: None,
        op: Op::Assert,
    };
    board
        .store_mut()
        .transact_to_graph(&[fact], &context().now, None, None, graph)
        .unwrap();
    // The rest are copies of that committed row with their own values: the
    // guarded write path takes minutes for this many in a debug build.
    let mut bulk = rusqlite::Connection::open(&path).unwrap();
    bulk.execute_batch(
        "PRAGMA foreign_keys=OFF; PRAGMA synchronous=OFF; PRAGMA cache_size=-1000000;",
    )
    .unwrap();
    let rows = bulk.transaction().unwrap();
    {
        let mut copy = rows
            .prepare(
                "INSERT INTO facts (e, a, v, g, tx, valid_from, valid_to, op) \
                 SELECT e, a, ?1, g, tx, valid_from, valid_to, op FROM facts \
                 WHERE rowid = ?2",
            )
            .unwrap();
        let template: i64 = rows
            .query_row(
                "SELECT rowid FROM facts WHERE g = ?1 AND v = ?2",
                (graph, QValue::Str("template".into()).to_bytes()),
                |row| row.get(0),
            )
            .unwrap();
        let body = "synthetic body ".repeat(16);
        for n in 1..facts {
            let value = QValue::Str(format!("{n:08} {body}")).to_bytes();
            assert_eq!(copy.execute((value, template)).unwrap(), 1);
        }
    }
    rows.commit().unwrap();
    let tx = u64::try_from(board.store().transaction_head().unwrap()).unwrap();
    let timed = |query: &str| {
        let started = Instant::now();
        let answer = query_scope::evaluate(&board, GRAPH, tx, query);
        let elapsed = started.elapsed();
        eprintln!("{facts} facts, {query}: {elapsed:?} {answer:?}");
        (answer, elapsed)
    };
    let (scan, _) = timed(&format!("ASK {{ GRAPH <{GRAPH}> {{ ?s ?p ?o }} }}"));
    assert!(scan.unwrap_err().message.contains("query timeout"));
    let (head, elapsed) = timed(HEAD_QUERY);
    assert_eq!(head.unwrap(), json!({"result": true}));
    assert!(elapsed < Duration::from_secs(1), "{elapsed:?}");
}

/// A reader may hold the gate's request while it waits for a fresh proof,
/// longer than the ordinary IO timeout.
#[test]
fn a_parked_live_head_is_waited_for() {
    let mut f = Fixture::new();
    f.prove(2, 2);
    let mut reply = answer_head(&mut f, 3);
    let head = reply.source_tx;
    let held = IO_TIMEOUT + Duration::from_millis(200);
    reply.held_ms = u64::try_from(held.as_millis()).unwrap();
    let listener = UnixListener::bind(&f.config.socket).unwrap();
    fs::set_permissions(&f.config.socket, fs::Permissions::from_mode(0o600)).unwrap();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let _: Value = receive(&mut stream, MAX_REQUEST).unwrap();
        thread::sleep(held);
        let _ = send(&mut stream, &Ok::<_, String>(reply), MAX_REPLY);
    });
    let got = serving_head(&f.config);
    server.join().unwrap();
    assert_eq!(got.unwrap(), head);
}

/// A serving reader that answers each request with the next of `replies`. It
/// publishes a new image at `staged`, by rename, before the first `replace`.
fn serve_replacing(
    f: &Fixture,
    staged: &Path,
    replies: Vec<Reply>,
    replace: usize,
) -> thread::JoinHandle<usize> {
    let _ = fs::remove_file(&f.config.socket);
    let listener = UnixListener::bind(&f.config.socket).unwrap();
    fs::set_permissions(&f.config.socket, fs::Permissions::from_mode(0o600)).unwrap();
    let staged = staged.to_owned();
    thread::spawn(move || {
        let mut answered = 0;
        for reply in replies {
            let (mut stream, _) = listener.accept().unwrap();
            timeout(&stream).unwrap();
            let _: Value = receive(&mut stream, MAX_REQUEST).unwrap();
            if answered < replace {
                let next = staged.with_extension("next");
                fs::copy(&staged, &next).unwrap();
                fs::rename(&next, &staged).unwrap();
            }
            send(&mut stream, &Ok::<_, String>(reply), MAX_REPLY).unwrap();
            answered += 1;
        }
        answered
    })
}

#[test]
fn a_replaced_image_restarts_the_check_once_then_is_unknown() {
    let mut f = Fixture::new();
    let staged = staging(&f).join("replica.snapshot");
    write_snapshot(&f.cfg, &f.config_path, &staged).unwrap();
    f.prove(2, 2);
    let mut replies = || vec![answer_head(&mut f, 3), answer_head(&mut f, 3)];
    let (once, twice) = (replies(), replies());

    // Replaced once: the second run is on a settled file and gives the verdict.
    let server = serve_replacing(&f, &staged, once, 1);
    let out = check_snapshot(&f.cfg, &f.config_path, &staged, u64::MAX).unwrap();
    assert_eq!(server.join().unwrap(), 2, "one restart");
    let data: Value = serde_json::from_str(&out.stdout).unwrap();
    assert!(data["lag_tx"].is_u64(), "{data}");

    // Replaced again: UNKNOWN, with no third run and no pass.
    let server = serve_replacing(&f, &staged, twice, 2);
    let e = check_snapshot(&f.cfg, &f.config_path, &staged, u64::MAX).unwrap_err();
    assert_eq!(server.join().unwrap(), 2, "no third run");
    assert!(
        e.message.contains("UNKNOWN") && e.message.contains("replaced twice"),
        "{}",
        e.message
    );
}

#[test]
fn an_error_from_a_replaced_image_is_retried_and_a_settled_one_is_not() {
    let dir = tempfile::tempdir().unwrap();
    let staged = dir.path().join("image");
    fs::write(&staged, "0").unwrap();
    // The reader's own swap makes the load fail; the next load succeeds.
    let mut runs = 0;
    let got = on_one_image(&staged, || {
        runs += 1;
        if runs == 1 {
            let next = dir.path().join("next");
            fs::write(&next, "1").unwrap();
            fs::rename(&next, &staged).unwrap();
            return Err(unknown("snapshot changed while it was read"));
        }
        Ok(runs)
    });
    assert_eq!(got.unwrap(), 2);
    // An image that stayed put keeps its error, after one run.
    let mut runs = 0;
    let e = on_one_image::<()>(&staged, || {
        runs += 1;
        Err(unknown("no head"))
    })
    .unwrap_err();
    assert_eq!((runs, e.message.contains("no head")), (1, true));
}

#[test]
fn check_snapshot_needs_a_lag_bound_and_excludes_the_other_modes() {
    let base = ["sd", "read-stream", "--config", "/p/reader.json"];
    let parse = |extra: &[&str]| Cli::try_parse_from(base.iter().chain(extra));
    assert!(parse(&["--status"]).is_ok());
    assert!(parse(&["--status", "--check"]).is_err());
    assert!(parse(&["--status", "--write-snapshot", "/s/i"]).is_err());
    assert!(parse(&["--check-snapshot", "/s/i"]).is_err(), "no bound");
    assert!(
        parse(&["--max-lag-tx", "5"]).is_err(),
        "bound without image"
    );
    assert!(parse(&["--check", "--check-snapshot", "/s/i", "--max-lag-tx", "5"]).is_err());
    assert!(parse(&[
        "--write-snapshot",
        "/s/j",
        "--check-snapshot",
        "/s/i",
        "--max-lag-tx",
        "5"
    ])
    .is_err());
    let cli = parse(&["--check-snapshot", "/s/i", "--max-lag-tx", "5"]).unwrap();
    assert!(matches!(cli.command,
        Command::ReadStream { check: false, write_snapshot: None, check_snapshot: Some(ref p), max_lag_tx: Some(5), .. }
            if p == Path::new("/s/i")));
}

/// A projection query request at `version` with `args`, as the client sends it.
fn query_request(f: &Fixture, version: u32, command: &str, args: Value) -> Request {
    Request {
        version,
        primary_url: f.config.primary_url.clone(),
        graph: GRAPH.into(),
        principal: f.config.principal.clone(),
        command: command.into(),
        args,
        json: true,
        format: None,
        actor: "reader".into(),
        now: context().now,
        max_ms: 5000,
        park_ms: None,
        typed_directive: None,
        debug_phases: false,
        diagnostic: None,
    }
}

/// The fixture reader's answer to a projection request.
fn ask_reader(f: &mut Fixture, version: u32, command: &str, args: Value) -> Result<Reply> {
    let request = query_request(f, version, command, args);
    render(&mut f.board, &f.config, &f.cfg, request, 11)
}

/// The same strict query answered by the primary store directly, with push off.
fn primary_terms(source: &QuipuBackend, text: &str) -> String {
    let store = source.store();
    let ctx = query_scope::context(None);
    let result =
        quipu::rdf_terms_v2::evaluate(|| quipu::sparql::query_temporal(store, text, &ctx)).unwrap();
    let bytes = quipu::rdf_terms_v2::serialize_bounded(
        store,
        &result,
        false,
        quipu::rdf_terms_v2::MAX_RESPONSE_BYTES,
    )
    .unwrap();
    String::from_utf8(bytes).unwrap()
}

#[test]
fn strict_item_and_context_reads_are_byte_equal_with_push_on_and_off() {
    let mut f = Fixture::new();
    f.prove(1, 10);
    let item = vocab::item_iri(&f.id);
    let ephemeral = vocab::ephemeral_graph(GRAPH);
    // The item reader: every fact of one seed. The context reader: the facts
    // around it, across both board graphs. Both are frozen at the fixture's cut.
    let item_query = format!(
        "SELECT ?p ?o WHERE {{ GRAPH <{GRAPH}> {{ <{item}> ?p ?o }} }} ORDER BY STR(?p) STR(?o)"
    );
    let context_query = format!(
        "SELECT ?s ?p ?o WHERE {{ {{ GRAPH <{GRAPH}> {{ ?s ?p ?o }} }} UNION {{ GRAPH <{ephemeral}> {{ ?s ?p ?o }} }} }} ORDER BY STR(?s) STR(?p) STR(?o)"
    );
    for text in [&item_query, &context_query] {
        let args = json!({"query":text,"term_format":"rdf-terms-v2"});
        let pushed = ask_reader(&mut f, 2, "read-stream-query", args).unwrap();
        assert_eq!(pushed.version, 2);
        query_terms::validate(&pushed.result.stdout).unwrap();
        assert_eq!(
            pushed.result.stdout,
            primary_terms(&f.source, text),
            "push on/off differ for {text}"
        );
    }
    // The item read is not vacuous: it names the seed's title and a typed time.
    let pushed = ask_reader(
        &mut f,
        2,
        "read-stream-query",
        json!({"query":item_query,"term_format":"rdf-terms-v2"}),
    )
    .unwrap();
    let value: Value = decode(pushed.result.stdout.as_bytes()).unwrap();
    let cells: Vec<&Value> = value["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| &row["o"])
        .collect();
    assert!(cells.contains(&&json!({"type":"literal","value":"before",
        "datatype":"http://www.w3.org/2001/XMLSchema#string"})));
    assert!(cells
        .iter()
        .any(|c| c["datatype"] == "http://www.w3.org/2001/XMLSchema#dateTime"));
    assert!(cells.iter().any(|c| c["type"] == "uri"));
}

#[test]
fn strict_cells_keep_term_kind_datatype_language_and_lexical_form() {
    let mut f = Fixture::new();
    f.prove(1, 10);
    const XSD: &str = "http://www.w3.org/2001/XMLSchema#";
    let text = format!(
        r#"SELECT ?iri ?same ?when ?day ?count ?padded ?label ?plain WHERE {{ VALUES (?iri ?same ?when ?day ?count ?padded ?label ?plain) {{
        (<urn:seed:a> "urn:seed:a" "2026-10-29T00:00:00Z"^^<{XSD}dateTime> "2026-10-29"^^<{XSD}date>
         "42"^^<{XSD}integer> "007"^^<{XSD}integer> "graine"@fr "graine") }} }}"#
    );
    let reply = ask_reader(
        &mut f,
        2,
        "read-stream-query",
        json!({"query":text,"term_format":"rdf-terms-v2"}),
    )
    .unwrap();
    query_terms::validate(&reply.result.stdout).unwrap();
    let value: Value = decode(reply.result.stdout.as_bytes()).unwrap();
    let literal =
        |v: &str, t: &str| json!({"type":"literal","value":v,"datatype":format!("{XSD}{t}")});
    assert_eq!(
        value["rows"][0],
        json!({
            "iri": {"type":"uri","value":"urn:seed:a"},
            "same": literal("urn:seed:a", "string"),
            "when": literal("2026-10-29T00:00:00Z", "dateTime"),
            "day": literal("2026-10-29", "date"),
            "count": literal("42", "integer"),
            "padded": literal("007", "integer"),
            "label": {"type":"literal","value":"graine",
                "datatype":"http://www.w3.org/1999/02/22-rdf-syntax-ns#langString","xml:lang":"fr"},
            "plain": literal("graine", "string"),
        })
    );
}

#[test]
fn strict_reads_refuse_out_of_projection_scope_profiling_and_other_commands() {
    let mut f = Fixture::new();
    f.prove(1, 10);
    // Out of the projection (ROOT, foreign, variable graphs) is UNKNOWN, never empty.
    for text in [
        "SELECT * WHERE { ?s ?p ?o }",
        "ASK { ?s ?p ?o }",
        "SELECT * WHERE { GRAPH <urn:foreign> { ?s ?p ?o } }",
        "SELECT * WHERE { GRAPH ?g { ?s ?p ?o } }",
        "SELECT * FROM <urn:test:ipc-board> WHERE { ?s ?p ?o }",
    ] {
        let Err(refused) = ask_reader(
            &mut f,
            2,
            "read-stream-query",
            json!({"query":text,"term_format":"rdf-terms-v2"}),
        ) else {
            panic!("admitted {text}");
        };
        assert!(
            refused.message.contains("UNKNOWN"),
            "{text}: {}",
            refused.message
        );
    }
    let text = format!("SELECT * WHERE {{ GRAPH <{GRAPH}> {{ ?s ?p ?o }} }}");
    for (version, command, args) in [
        // Primary profiling is not a projection option in either representation.
        (
            2,
            "read-stream-query",
            json!({"query":text,"term_format":"rdf-terms-v2","profile":true}),
        ),
        (1, "read-stream-query", json!({"query":text,"profile":true})),
        // The strict version is admitted only for projection queries.
        (2, "show", json!({"ids":[f.id.clone()]})),
    ] {
        assert!(
            ask_reader(&mut f, version, command, args).is_err(),
            "{command} v{version}"
        );
    }
}

#[test]
fn a_client_refuses_a_strict_reply_from_a_mismatched_or_legacy_reader() {
    let mut f = Fixture::new();
    f.prove(1, 10);
    let text = format!("SELECT ?s WHERE {{ GRAPH <{GRAPH}> {{ ?s ?p ?o }} }} LIMIT 1");
    let legacy = ask_reader(&mut f, 1, "read-stream-query", json!({"query":text})).unwrap();
    // An installed reader that still answers in the legacy shape is not a v2 answer.
    assert!(query_terms::validate(&legacy.result.stdout).is_err());
    let strict = ask_reader(
        &mut f,
        2,
        "read-stream-query",
        json!({"query":text,"term_format":"rdf-terms-v2"}),
    )
    .unwrap();
    // A different contract identifier is a version mismatch, not a looser parse.
    let renamed =
        strict
            .result
            .stdout
            .replacen(quipu::rdf_terms_v2::CONTRACT, "quipu.query/rdf-terms-v3", 1);
    assert!(query_terms::validate(&renamed).is_err());
    query_terms::validate(&strict.result.stdout).unwrap();
}

fn finish_refresh(
    board: &StreamBoard,
    path: &Path,
    refresh: &mut snapshot::Refresh,
    now: u64,
) -> bool {
    let started = Instant::now();
    loop {
        if let Some(result) = snapshot::refresh_if_due(board, path, refresh, now) {
            return result;
        }
        assert!(started.elapsed() < Duration::from_secs(10));
        thread::sleep(Duration::from_millis(1));
    }
}

fn update_during_copy(f: &mut Fixture, nonce: u8) {
    engine::update(
        &mut f.source,
        &context(),
        std::slice::from_ref(&f.id),
        &UpdateReq {
            title: Some(format!("update {nonce}")),
            ..Default::default()
        },
    )
    .unwrap();
    f.prove(nonce, u64::from(nonce) * 10);
}

fn pause_steps(
    refresh: &mut snapshot::Refresh,
    count: usize,
) -> (mpsc::Receiver<()>, mpsc::SyncSender<()>) {
    let (entered, waiting) = mpsc::channel();
    let (resume, gate) = mpsc::sync_channel(0);
    refresh.step_hook = Some(Box::new(move |step| {
        if (1..=count).contains(&step) {
            entered.send(()).unwrap();
            gate.recv_timeout(Duration::from_secs(10)).unwrap();
        }
    }));
    (waiting, resume)
}

#[test]
fn slow_snapshot_does_not_pause_reads() {
    let mut f = Fixture::new();
    let path = f._dir.path().join("slow.snapshot");
    f.config.snapshot = Some(path.clone());
    let (_, origin) = f.config.startup_board().unwrap();
    assert!(!path.exists());
    let mut refresh = snapshot::Refresh::new(origin);
    let (waiting, resume) = pause_steps(&mut refresh, 1);
    let started = Instant::now();
    snapshot::refresh_if_due(&f.board, &path, &mut refresh, 0);
    assert!(
        started.elapsed() < Duration::from_millis(250),
        "pause {:?}",
        started.elapsed()
    );
    waiting.recv_timeout(Duration::from_secs(5)).unwrap();
    let blocked = Instant::now();
    update_during_copy(&mut f, 2);
    let tx = f.board.applied_source_tx().unwrap();
    refresh.applied();
    let mut longest = Duration::ZERO;
    let mut reads = 0;
    while blocked.elapsed() < Duration::from_millis(600) || reads < 5 {
        let pass = Instant::now();
        assert!(!refresh.due(snapshot::REFRESH_EVERY_MS));
        snapshot::refresh_if_due(&f.board, &path, &mut refresh, 1);
        let (title, _, _) = f
            .board
            .read(22, 5000, |b, _| {
                Ok(b.snapshot(None)?.seeds[&f.id].title.clone())
            })
            .unwrap();
        assert_eq!(title, "update 2");
        reads += 1;
        longest = longest.max(pass.elapsed());
        thread::sleep(Duration::from_millis(5));
    }
    assert!(reads > 1);
    assert!(longest < Duration::from_millis(250), "pause {longest:?}");
    assert!(!path.exists());
    resume.send(()).unwrap();
    assert!(finish_refresh(&f.board, &path, &mut refresh, 2));
    assert!(refresh.due(2 + snapshot::REFRESH_EVERY_MS));
    assert!(refresh
        .stats(&refresh.status(SystemTime::now(), Some(tx + 3)))
        .contains("snapshot_age_tx=3 snapshot_source_tx="));
    f.board = f.config.resume(&path).unwrap();
    assert_eq!(f.board.applied_source_tx(), Some(tx));
    let (session, open) = Session::open(
        f.source.store(),
        &f.board.stream_request().unwrap(),
        "restart".into(),
        f.identity.clone(),
    )
    .unwrap();
    f.session = session;
    f.board.apply_frame(open.event, &open.data, 30).unwrap();
    f.prove(3, 31);
    let (title, _, _) = f
        .board
        .read(33, 5000, |b, _| {
            Ok(b.snapshot(None)?.seeds[&f.id].title.clone())
        })
        .unwrap();
    assert_eq!(title, "update 2");
}

#[test]
fn snapshot_status_survives_failed_refresh_and_restart() {
    let mut f = Fixture::new();
    let path = staging(&f).join("image");
    write_snapshot(&f.cfg, &f.config_path, &path).unwrap();
    update_during_copy(&mut f, 2);
    let before = fail_two_refreshes(&f, &path);
    let saved = before["snapshot_source_tx"].as_i64().unwrap();
    let resumed = restart_refresh(&f, &path);
    let head = Some(saved + 5);
    let status = resumed.status(SystemTime::now(), head);
    let after = json!(status);
    assert_eq!(after["snapshot_source_tx"], saved);
    assert_eq!(
        after["snapshot_last_success_seconds"],
        before["snapshot_last_success_seconds"]
    );
    assert!(status
        .metrics()
        .contains("seeds_push_read_snapshot_age_tx 5\n"));
    if xattr::list(&path).is_ok() {
        assert_eq!(after["snapshot_failed_writes"], 2);
    }
    fs::remove_file(&path).unwrap();
    assert!(json!(resumed.status(SystemTime::now(), head))["snapshot_age_tx"].is_null());
}

fn restart_refresh(f: &Fixture, path: &Path) -> snapshot::Refresh {
    let board = f.config.resume(path).unwrap();
    snapshot::Refresh::startup(snapshot::Origin::Snapshot, Some(path), &board)
}

fn fail_two_refreshes(f: &Fixture, path: &Path) -> serde_json::Value {
    let mut refresh = restart_refresh(f, path);
    let before = json!(refresh.status(SystemTime::now(), None));
    let saved = before["snapshot_source_tx"].as_i64().unwrap();
    refresh.follow_with(snapshot::Follower::new(
        f.config.clone(),
        Arc::new(|_| Err(unknown("stream unavailable"))),
        Duration::from_secs(1),
    ));
    for attempt in 1..=2 {
        refresh.force_due();
        assert!(!finish_refresh(&f.board, path, &mut refresh, attempt));
        let status = refresh.status(SystemTime::now(), Some(saved + attempt as i64));
        assert_eq!(json!(status)["snapshot_failed_writes"], attempt);
        assert_eq!(json!(status)["snapshot_age_tx"], attempt);
    }
    before
}

#[test]
fn snapshot_recovery_clears_failed_writes_across_restart() {
    let mut f = Fixture::new();
    let path = staging(&f).join("image");
    write_snapshot(&f.cfg, &f.config_path, &path).unwrap();
    update_during_copy(&mut f, 2);
    let before = fail_two_refreshes(&f, &path);
    let head = f.board.applied_source_tx().unwrap();
    assert!(head > before["snapshot_source_tx"].as_i64().unwrap());

    let mut resumed = restart_refresh(&f, &path);
    if xattr::list(&path).is_ok() {
        let status = resumed.status(SystemTime::now(), Some(head));
        assert_eq!(json!(status)["snapshot_failed_writes"], 2);
    }
    assert!(refresh_with_follower(&f, &path, &mut resumed));

    let check = |refresh: &snapshot::Refresh| {
        let status = refresh.status(SystemTime::now(), Some(head));
        let fields = json!(status);
        assert_eq!(fields["snapshot_source_tx"], head);
        assert_eq!(fields["snapshot_age_tx"], 0);
        assert_eq!(fields["snapshot_failed_writes"], 0);
        let metrics = status.metrics();
        assert!(metrics.contains(&format!("seeds_push_read_snapshot_source_tx {head}\n")));
        assert!(metrics.contains("seeds_push_read_snapshot_age_tx 0\n"));
        assert!(metrics.contains("seeds_push_read_snapshot_failed_writes 0\n"));
    };
    check(&resumed);
    drop(resumed);
    check(&restart_refresh(&f, &path));
}

#[test]
fn snapshot_status_over_private_socket_needs_no_freshness_proof() {
    let f = Fixture::new();
    let listener = UnixListener::bind(&f.config.socket).unwrap();
    fs::set_permissions(&f.config.socket, fs::Permissions::from_mode(0o600)).unwrap();
    let config = f.config.clone();
    let worker = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        let mut request: Request = receive(&mut socket, MAX_REQUEST).unwrap();
        assert_eq!(request.command, STATUS);
        let refresh = snapshot::Refresh::new(snapshot::Origin::Bootstrap);
        let result = status_reply(&config, &request, &refresh, Some(12)).map_err(|e| e.message);
        send(&mut socket, &result, MAX_REPLY).unwrap();
        request.graph.clear();
        assert!(status_reply(&config, &request, &refresh, None).is_err());
    });
    let out = status(&f.cfg, &f.config_path).unwrap();
    worker.join().unwrap();
    let value: Value = serde_json::from_str(&out.stdout).unwrap();
    assert_eq!(
        value,
        json!({"snapshot_age_s":null,"snapshot_age_tx":null,
        "snapshot_source_tx":null,"snapshot_last_success_seconds":null,"snapshot_failed_writes":0})
    );
}

#[test]
fn snapshot_status_over_private_socket_reports_saved_tx_before_catch_up() {
    let mut f = Fixture::new();
    let path = staging(&f).join("image");
    let pinned = f.board.applied_source_tx().unwrap();
    update_during_copy(&mut f, 2);
    let saved = f.board.applied_source_tx().unwrap();
    assert!(saved > pinned);
    let mut refresh = snapshot::Refresh::new(snapshot::Origin::Bootstrap);
    assert!(finish_refresh(&f.board, &path, &mut refresh, 22));

    f.config.snapshot = Some(path);
    let (mut board, origin) = f.config.startup_board().unwrap();
    assert!(matches!(origin, snapshot::Origin::Snapshot));
    let refresh = snapshot::Refresh::startup(origin, f.config.snapshot.as_deref(), &board);
    let listener = UnixListener::bind(&f.config.socket).unwrap();
    fs::set_permissions(&f.config.socket, fs::Permissions::from_mode(0o600)).unwrap();
    let config = f.config.clone();
    let worker = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        timeout(&socket).unwrap();
        let request: Request = receive(&mut socket, MAX_REQUEST).unwrap();
        assert_eq!(request.command, STATUS);
        let result = status_reply(&config, &request, &refresh, None).map_err(|e| e.message);
        send(&mut socket, &result, MAX_REPLY).unwrap();
    });
    let out = status(&f.cfg, &f.config_path).unwrap();
    worker.join().unwrap();
    let value: Value = serde_json::from_str(&out.stdout).unwrap();
    assert_eq!(value["snapshot_source_tx"], saved);
    assert_eq!(value.get("snapshot_age_tx"), Some(&Value::Null));
    let error = board.read(23, MAX_FRESH_MS, |_, _| Ok(())).unwrap_err();
    assert!(error.message.contains("bounded freshness is UNKNOWN"));
}

#[test]
fn snapshot_restart_limit_preserves_previous_image() {
    let mut f = Fixture::new();
    let dir = staging(&f);
    let path = dir.join("image");
    let kept = sentinel(&path);
    let mut refresh = snapshot::Refresh::new(snapshot::Origin::Snapshot);
    refresh.applied();
    let (waiting, resume) = pause_steps(&mut refresh, 3);
    let now = snapshot::REFRESH_EVERY_MS;
    snapshot::refresh_if_due(&f.board, &path, &mut refresh, now);
    for nonce in 2..=4 {
        waiting.recv_timeout(Duration::from_secs(5)).unwrap();
        update_during_copy(&mut f, nonce);
        resume.send(()).unwrap();
    }
    assert!(!finish_refresh(&f.board, &path, &mut refresh, now));
    assert!(!refresh.due(now + 59_999));
    assert!(refresh.due(now + 60_000));
    assert!(refresh
        .stats(&refresh.status(SystemTime::now(), None))
        .contains("snapshot_attempts=1 snapshot_restart_limits=1"));
    assert_eq!(fs::read(path).unwrap(), kept);
    no_temps(&dir, "restart limit");
}

#[test]
fn snapshot_shutdown_and_lineage_end_cancel_without_waiting() {
    let f = Fixture::new();
    let dir = staging(&f);
    let path = dir.join("image");
    for end in [false, true] {
        let kept = sentinel(&path);
        let mut refresh = snapshot::Refresh::new(snapshot::Origin::Bootstrap);
        let (waiting, resume) = pause_steps(&mut refresh, 1);
        snapshot::refresh_if_due(&f.board, &path, &mut refresh, 0);
        waiting.recv_timeout(Duration::from_secs(5)).unwrap();
        if end {
            refresh.end_lineage(&path);
            refresh.applied();
            assert!(!refresh.due(snapshot::REFRESH_EVERY_MS));
        }
        drop(refresh);
        // The rendezvous can only succeed if cancellation returned while
        // the worker was still paused. Its receive timeout bounds a join.
        resume.send(()).expect("cancellation waited for the worker");
        let started = Instant::now();
        while fs::read_dir(&dir).unwrap().count() > usize::from(!end) {
            assert!(started.elapsed() < Duration::from_secs(5));
            thread::sleep(Duration::from_millis(1));
        }
        if end {
            assert!(!path.exists());
        } else {
            assert_eq!(fs::read(&path).unwrap(), kept);
        }
        no_temps(&dir, "cancelled");
    }
}

/// Run alone with --ignored --nocapture so VmHWM belongs to this fixture.
/// Pad a small signed replica with SQLite pages to isolate image copy costs.
#[test]
#[ignore = "requires about 4 GiB of RAM and 4 GiB of disk"]
fn snapshot_peak_memory() {
    let mut f = Fixture::new();
    let path = f._dir.path().join("scale.snapshot");
    f.board.image_source().unwrap().pad_for_measurement(3365);
    f.prove(2, 20);
    let memory = || {
        let status = fs::read_to_string("/proc/self/status").unwrap_or_default();
        eprintln!(
            "{} {}",
            memory_line(&status),
            status
                .lines()
                .find(|l| l.starts_with("VmHWM:"))
                .unwrap_or("")
        );
    };
    memory();
    let mut refresh = snapshot::Refresh::new(snapshot::Origin::Bootstrap);
    let mut reads = 0;
    let mut longest = Duration::ZERO;
    loop {
        if let Some(ok) = snapshot::refresh_if_due(&f.board, &path, &mut refresh, 0) {
            assert!(ok);
            break;
        }
        let started = Instant::now();
        f.board.drop_read_memo();
        f.board.read(22, 5000, |b, _| b.snapshot(None)).unwrap();
        longest = longest.max(started.elapsed());
        reads += 1;
        thread::sleep(Duration::from_millis(5));
    }
    memory();
    eprintln!(
        "bytes={} reads={reads} longest_read={longest:?}",
        fs::metadata(path).unwrap().len()
    );
}

/// Whether an image write slows the reads beside it. Compares cold `ready`
/// reads without and with one. Run it alone, with --release --ignored
/// --nocapture and TMPDIR on a disk, inside a memory limit like the service's:
/// systemd-run --user --scope -p MemoryHigh=1500M -p MemoryMax=1900M.
/// The slowdown it looks for needs the image not to fit in that limit.
#[test]
#[ignore = "requires about 2 GiB of RAM and 2 GiB of disk; prints a comparison"]
fn snapshot_read_contention() {
    let mut f = Fixture::new();
    for chunk in 0..6u8 {
        let items: Vec<_> = (0..250)
            .map(|i| engine::BulkItem {
                req: CreateReq {
                    title: format!("seed {chunk} {i}"),
                    description: Some("body text ".repeat(30)),
                    ..Default::default()
                },
                notes: None,
                design: None,
            })
            .collect();
        engine::create_many(&mut f.source, &context(), &items, false).unwrap();
        f.prove(2 + chunk, 20 + u64::from(chunk));
    }
    f.board.image_source().unwrap().pad_for_measurement(1024);
    f.prove(9, 40);
    let path = f._dir.path().join("contention.snapshot");
    let read = |f: &mut Fixture| {
        f.board.drop_read_memo();
        let request = f.request(&["sd", "--json", "ready"]);
        let started = Instant::now();
        render(&mut f.board, &f.config, &f.cfg, request, 42).unwrap();
        started.elapsed()
    };
    let report = |name: &str, mut took: Vec<Duration>| {
        took.sort();
        let mean = took.iter().sum::<Duration>() / u32::try_from(took.len()).unwrap();
        eprintln!(
            "{name}: reads={} mean={mean:?} median={:?} longest={:?}",
            took.len(),
            took[took.len() / 2],
            took[took.len() - 1]
        );
    };
    read(&mut f);
    for _ in 0..3 {
        report("no write", (0..15).map(|_| read(&mut f)).collect());
        let mut refresh = snapshot::Refresh::new(snapshot::Origin::Bootstrap);
        let mut took = vec![];
        while snapshot::refresh_if_due(&f.board, &path, &mut refresh, 0).is_none() {
            let one = read(&mut f);
            took.push(one);
            // As the serving loop does, leave time between reads.
            thread::sleep(one);
        }
        report("write", took);
    }
}

#[path = "tests/ready_cost.rs"]
mod ready_cost;

#[path = "tests/owner.rs"]
mod owner;

/// What starts an image copy over: only a commit to the in-memory replica,
/// which each source transaction makes twice (its records, then the coverage
/// that moves the watermark). Reads, challenges and a proof that leaves the
/// watermark where it is commit nothing.
#[test]
fn snapshot_restart_causes() {
    let mut f = Fixture::new();
    f.prove(2, 20);
    f.board.image_source().unwrap().pad_for_measurement(4);
    f.prove(3, 30);
    let dir = f._dir.path().to_owned();
    let mut n = 0;
    let mut restarts = |f: &mut Fixture, act: &mut dyn FnMut(&mut Fixture)| {
        n += 1;
        let source = f.board.image_source().unwrap();
        source.restarted_by(&dir.join(format!("probe{n}")), || act(f))
    };
    assert!(!restarts(&mut f, &mut |_| {}));
    assert!(!restarts(&mut f, &mut |f| {
        f.board.drop_read_memo();
        f.board.read(40, 5000, |b, _| b.snapshot(None)).unwrap();
    }));
    assert!(!restarts(&mut f, &mut |f| {
        f.board.challenge([9; 16], 41).unwrap();
    }));
    assert!(!restarts(&mut f, &mut |f| f.prove(4, 50)));
    update_during_copy(&mut f, 5);
    f.board.challenge([10; 16], 55).unwrap();
    engine::create(
        &mut f.source,
        &context(),
        &CreateReq {
            title: "during".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let (frames, answered) = f
        .session
        .poll(f.source.store(), 100, Some([10; 16]))
        .unwrap();
    assert!(answered);
    let mut causes = vec![];
    for frame in frames {
        if restarts(&mut f, &mut |f| {
            f.board.apply_frame(frame.event, &frame.data, 60).unwrap();
        }) {
            causes.push(frame.event);
        }
    }
    assert_eq!(causes, ["quipu.replicate.tx", "quipu.replicate.coverage"]);
}

/// How a harness writes its images.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Writes {
    /// No image writes at all: the read-latency baseline.
    None,
    /// The old way: an online backup of the in-memory replica.
    Copy,
    /// Refresh the image file from the stream, beside the replica.
    Refresh,
}

/// A refresh follower for tests: each session it opens is served by the
/// harness from the fixture's source, through the returned channel.
fn test_follower(
    config: &Config,
    limit: Duration,
) -> (
    snapshot::Follower,
    mpsc::Receiver<(Request2, mpsc::SyncSender<Incoming>)>,
) {
    let (sessions, opened) = mpsc::channel();
    let sessions = std::sync::Mutex::new(sessions);
    let open: snapshot::OpenStream = Arc::new(move |board: &StreamBoard| {
        let (frames, incoming) = mpsc::sync_channel(4096);
        sessions
            .lock()
            .unwrap()
            .send((board.stream_request()?, frames))
            .map_err(|_| unknown("no harness"))?;
        Ok(incoming)
    });
    (snapshot::Follower::new(config.clone(), open, limit), opened)
}

type Request2 = quipu::replicate_source::StreamRequest;

/// Serve the refresh's own stream session from the source, as the source
/// would: its open frame, then whatever it has past the cursor.
struct Served {
    opened: mpsc::Receiver<(Request2, mpsc::SyncSender<Incoming>)>,
    live: Option<(Session, mpsc::SyncSender<Incoming>)>,
    sessions: usize,
}

impl Served {
    fn pump(&mut self, f: &Fixture) {
        if let Ok((request, frames)) = self.opened.try_recv() {
            let (session, open) = Session::open(
                f.source.store(),
                &request,
                format!("refresh{}", self.sessions),
                f.identity.clone(),
            )
            .unwrap();
            self.sessions += 1;
            let _ = frames.send(Ok((open.event.into(), open.data, Instant::now())));
            self.live = Some((session, frames));
        }
        if let Some((session, frames)) = &mut self.live {
            let (out, _) = session.poll(f.source.store(), 100, None).unwrap();
            for frame in out {
                if frames
                    .send(Ok((frame.event.into(), frame.data, Instant::now())))
                    .is_err()
                {
                    self.live = None;
                    break;
                }
            }
        }
    }
}

/// A refresh that runs out of time publishes the transactions it applied, and
/// one that applied none fails and leaves the old image.
#[test]
fn a_refresh_that_runs_out_of_time_keeps_its_progress() {
    let mut f = Fixture::new();
    f.prove(2, 20);
    let path = staging(&f).join("image");
    fs::File::create(&path).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    f.board.snapshot(&path).unwrap();
    let old = f.board.applied_source_tx().unwrap();
    let mut heads = Vec::new();
    for n in 0..3u64 {
        engine::update(
            &mut f.source,
            &context(),
            std::slice::from_ref(&f.id),
            &UpdateReq {
                title: Some(format!("late {n}")),
                ..Default::default()
            },
        )
        .unwrap();
        let (frames, _) = f.session.poll(f.source.store(), 100, None).unwrap();
        for frame in frames {
            f.board
                .apply_frame(frame.event, &frame.data, 100 + n)
                .unwrap();
        }
        heads.push(f.board.applied_source_tx().unwrap());
    }
    // How many of the three transactions the source delivers in time.
    for (delivered, written, expected) in [(0usize, false, old), (1, true, heads[0])] {
        let (follower, opened) = test_follower(&f.config, Duration::from_secs(2));
        let mut refresh =
            snapshot::Refresh::startup(snapshot::Origin::Snapshot, Some(&path), &f.board);
        refresh.follow_with(follower);
        refresh.force_due();
        assert_eq!(
            snapshot::refresh_if_due(&f.board, &path, &mut refresh, 1),
            None
        );
        let (request, frames) = opened.recv_timeout(Duration::from_secs(60)).unwrap();
        let (mut session, open) = Session::open(
            f.source.store(),
            &request,
            "late".into(),
            f.identity.clone(),
        )
        .unwrap();
        // A second copy finds the frame that completes the first transaction.
        let mut probe = f.config.resume(&path).unwrap();
        probe.apply_frame(open.event, &open.data, 1).unwrap();
        frames
            .send(Ok((open.event.into(), open.data, Instant::now())))
            .unwrap();
        if delivered > 0 {
            let (out, _) = session.poll(f.source.store(), 100, None).unwrap();
            for frame in out {
                probe.apply_frame(frame.event, &frame.data, 1).unwrap();
                frames
                    .send(Ok((frame.event.into(), frame.data, Instant::now())))
                    .unwrap();
                if probe.applied_source_tx() == Some(heads[0]) {
                    break;
                }
            }
        }
        // The session stays open and silent until the limit passes.
        let outcome = loop {
            if let Some(outcome) = snapshot::refresh_if_due(&f.board, &path, &mut refresh, 2) {
                break outcome;
            }
            thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(outcome, written);
        assert_eq!(snapshot::image_tx(&path), Some(expected));
    }
}

/// This process's resident memory in bytes, if it can be read.
fn resident_bytes() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let statm = fs::read_to_string("/proc/self/statm").ok()?;
        let pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
        let page = u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).ok()?;
        Some(pages * page)
    }
    #[cfg(target_os = "macos")]
    {
        let mut info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_taskinfo>() as libc::c_int;
        // SAFETY: `info` is a writable proc_taskinfo of `size` bytes.
        let n = unsafe {
            libc::proc_pidinfo(
                std::process::id() as libc::c_int,
                libc::PROC_PIDTASKINFO,
                0,
                (&raw mut info).cast(),
                size,
            )
        };
        (n == size).then_some(info.pti_resident_size)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    None
}

/// What a harness run measured.
#[derive(Debug, Default)]
struct WriteRun {
    /// The most resident memory any write added over the start of it.
    extra_bytes: u64,
    written: usize,
    longest: Duration,
    commits: u64,
    reads: Vec<Duration>,
}

impl WriteRun {
    fn read_us(&self, quantile: f64) -> u128 {
        let mut reads = self.reads.clone();
        reads.sort();
        reads
            .get(((reads.len() as f64 - 1.0) * quantile) as usize)
            .map_or(0, Duration::as_micros)
    }
}

/// Image writes beside a board that commits `every_ms` (0: scripted), with
/// a challenge every scheduled interval and a read every 25 ms, run like
/// the serving loop. Returns how many of `attempts` writes succeeded. Each
/// written image must hold a transaction the board had while it was written;
/// the last one is resumed and must catch up with the source. Scripted runs
/// commit once to start each write and `during` times while it is in flight.
fn image_writes_beside_commits(
    mib: usize,
    every_ms: u64,
    during: usize,
    attempts: usize,
    writes: Writes,
) -> WriteRun {
    let mut f = Fixture::new();
    f.prove(2, 20);
    if mib > 0 {
        f.board.image_source().unwrap().pad_for_measurement(mib);
    }
    let dir = staging(&f);
    let path = dir.join("image");
    // The first image, as after a full replay.
    fs::File::create(&path).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    f.board.snapshot(&path).unwrap();
    let origin = Instant::now();
    let clock = || 1_000 + u64::try_from(origin.elapsed().as_millis()).unwrap();
    let (mut next_commit, mut next_challenge) = (clock(), clock());
    let mut next_read = clock();
    let (mut nonce, mut pending) = (0u128, None);
    let mut run = WriteRun::default();
    let mut done = 0;
    let mut writing: Option<(i64, Instant)> = None;
    let mut resident_at_start = 0u64;
    let (follower, opened) = test_follower(&f.config, Duration::from_secs(120));
    let mut served = Served {
        opened,
        live: None,
        sessions: 0,
    };
    let fresh = |follower: &snapshot::Follower, board: &StreamBoard| {
        let mut refresh = match writes {
            Writes::Refresh => {
                let mut r =
                    snapshot::Refresh::startup(snapshot::Origin::Snapshot, Some(&path), board);
                r.follow_with(follower.clone());
                r.force_due();
                r
            }
            _ => snapshot::Refresh::new(snapshot::Origin::Bootstrap),
        };
        let steps =
            (writes == Writes::Copy && during > 0).then(|| pause_steps(&mut refresh, during));
        (refresh, steps)
    };
    let (mut refresh, mut steps) = fresh(&follower, &f.board);
    let mut remaining = 0;
    let started = Instant::now();
    while done < attempts {
        let now = clock();
        // An unbounded commit per pass makes the next refresh chase a
        // scheduler-dependent backlog, which can outgrow the restart poll.
        let commit = if every_ms == 0 {
            writing.is_none() || remaining > 0
        } else {
            now >= next_commit
        };
        if commit {
            if remaining > 0 {
                if let Some((waiting, _)) = &steps {
                    waiting.recv_timeout(Duration::from_secs(5)).unwrap();
                }
            }
            run.commits += 1;
            engine::update(
                &mut f.source,
                &context(),
                std::slice::from_ref(&f.id),
                &UpdateReq {
                    title: Some(format!("commit {}", run.commits)),
                    ..Default::default()
                },
            )
            .unwrap();
            next_commit += every_ms;
        }
        if now >= next_challenge && pending.is_none() {
            nonce += 1;
            let n = nonce.to_be_bytes();
            f.board.challenge(n, now).unwrap();
            pending = Some(n);
            next_challenge = now + CHALLENGE_INTERVAL_MS;
        }
        let (frames, answered) = f.session.poll(f.source.store(), 100, pending).unwrap();
        if answered {
            pending = None;
        }
        for frame in frames {
            f.board.apply_frame(frame.event, &frame.data, now).unwrap();
            refresh.applied();
        }
        if remaining > 0 {
            if let Some((_, resume)) = &steps {
                resume.send(()).unwrap();
            }
            remaining -= 1;
        }
        // Keep the refresh open across the same commits as the copy.
        if remaining == 0 {
            served.pump(&f);
        }
        if now >= next_read {
            next_read = now + 25;
            let read = Instant::now();
            let _ = f.board.read(now, 5000, |b, _| b.snapshot(None));
            run.reads.push(read.elapsed());
        }
        if writes == Writes::None {
            // As long as the slowest attempt below may take, once per attempt.
            if started.elapsed() > Duration::from_secs(2) * (done as u32 + 1) {
                done += 1;
            }
        } else {
            if writing.is_some() {
                let extra = resident_bytes()
                    .unwrap_or(0)
                    .saturating_sub(resident_at_start);
                run.extra_bytes = run.extra_bytes.max(extra);
            }
            match snapshot::refresh_if_due(&f.board, &path, &mut refresh, now) {
                None if writing.is_none() && refresh.writing() => {
                    resident_at_start = resident_bytes().unwrap_or(0);
                    remaining = during;
                    writing = Some((f.board.applied_source_tx().unwrap(), Instant::now()));
                }
                None => {}
                Some(ok) => {
                    let (from, began) = writing.take().unwrap();
                    run.longest = run.longest.max(began.elapsed());
                    done += 1;
                    if ok {
                        run.written += 1;
                        let tx = snapshot::image_tx(&path).unwrap();
                        assert!(from <= tx && tx <= f.board.applied_source_tx().unwrap());
                    }
                    (refresh, steps) = fresh(&follower, &f.board);
                }
            }
        }
        thread::sleep(Duration::from_millis(1));
    }
    drop(refresh);
    let leftovers: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n != "image")
        .collect();
    eprintln!(
        "board {mib} MiB, a commit every {every_ms} ms, {writes:?}: {} of {attempts} written, \
         longest attempt {:?}, {} commits, read p50 {} us p99 {} us max {} us, \
         extra resident {} MiB",
        run.written,
        run.longest,
        run.commits,
        run.read_us(0.5),
        run.read_us(0.99),
        run.read_us(1.0),
        run.extra_bytes >> 20
    );
    if writes == Writes::None {
        return run;
    }
    // A worker may still be removing its temporary file.
    thread::sleep(Duration::from_millis(200));
    assert!(
        leftovers.iter().all(|n| n.ends_with(".tmp")),
        "{leftovers:?}"
    );
    if run.written > 0 {
        let source_tx = f.source.store().latest_tx_id().unwrap();
        f.board = f.config.resume(&path).unwrap();
        let (session, open) = Session::open(
            f.source.store(),
            &f.board.stream_request().unwrap(),
            "restart".into(),
            f.identity.clone(),
        )
        .unwrap();
        f.session = session;
        let now = clock();
        f.board.apply_frame(open.event, &open.data, now).unwrap();
        f.prove(200, now + 1);
        assert!(f.board.applied_source_tx().unwrap() >= source_tx);
        let (title, _, _) = f
            .board
            .read(now + 2, 5000, |b, _| {
                Ok(b.snapshot(None)?.seeds[&f.id].title.clone())
            })
            .unwrap();
        assert_eq!(title, format!("commit {}", run.commits));
    }
    run
}

/// A copy of the in-memory replica is started over by every commit to it; a
/// refresh of the image file follows the stream instead, so on a board that
/// commits all the time every refresh is written and the copy is not.
#[test]
fn snapshot_writes_on_a_busy_board() {
    // Three intervening commits exhaust the copy's restart budget.
    let refreshed = image_writes_beside_commits(4, 0, 3, 10, Writes::Refresh);
    let copied = image_writes_beside_commits(4, 0, 3, 10, Writes::Copy);
    assert_eq!((refreshed.commits, refreshed.written), (40, 10));
    assert_eq!((copied.commits, copied.written), (40, 0));
}

/// The same at 15 and 60 commits a minute on a board of real size, against
/// the old copy and a run without image writes (the read-latency noise).
/// Run it with --release --ignored --nocapture; SD_TEST_BOARD_MIB sets the
/// size.
#[test]
#[ignore = "requires about 2 GiB of RAM and 3 GiB of disk; several minutes"]
fn snapshot_writes_at_real_size() {
    let mib = std::env::var("SD_TEST_BOARD_MIB").map_or(1024, |v| v.parse().unwrap());
    for every_ms in [4_000, 1_000] {
        let base = image_writes_beside_commits(mib, every_ms, 0, 10, Writes::None);
        let refreshed = image_writes_beside_commits(mib, every_ms, 0, 10, Writes::Refresh);
        let control = image_writes_beside_commits(mib, every_ms, 0, 10, Writes::Copy);
        assert_eq!(refreshed.written, 10, "refreshes written");
        // On a fast disk a copy can finish inside a 4 s gap between
        // commits; at a commit a second it cannot.
        if every_ms <= 1_000 {
            assert!(control.written < 9, "{} copies written", control.written);
        }
        eprintln!(
            "{} of 10 copies written; read p99: none {} us, refresh {} us, copy {} us",
            control.written,
            base.read_us(0.99),
            refreshed.read_us(0.99),
            control.read_us(0.99)
        );
    }
}

/// Feasibility: a copied image opened in place follows the signed stream with
/// the same guarded applier, and still resumes afterwards.
#[test]
fn a_file_board_follows_the_stream_into_a_copied_image() {
    let mut f = Fixture::new();
    f.prove(2, 20);
    let dir = staging(&f);
    let image = dir.join("image");
    fs::File::create(&image).unwrap();
    f.board.snapshot(&image).unwrap();
    let from = f.board.applied_source_tx().unwrap();
    for i in 0..5 {
        engine::update(
            &mut f.source,
            &context(),
            std::slice::from_ref(&f.id),
            &UpdateReq {
                title: Some(format!("after {i}")),
                ..Default::default()
            },
        )
        .unwrap();
    }
    let head = f.source.store().latest_tx_id().unwrap();
    let temp = dir.join("refresh");
    fs::copy(&image, &temp).unwrap();
    fs::set_permissions(&temp, fs::Permissions::from_mode(0o600)).unwrap();
    let mut board = f.config.follow_file(&temp).unwrap();
    let (mut session, open) = Session::open(
        f.source.store(),
        &board.stream_request().unwrap(),
        "refresh".into(),
        f.identity.clone(),
    )
    .unwrap();
    board.apply_frame(open.event, &open.data, 100).unwrap();
    board.challenge([7; 16], 100).unwrap();
    let (frames, answered) = session.poll(f.source.store(), 100, Some([7; 16])).unwrap();
    assert!(answered);
    for frame in frames {
        board.apply_frame(frame.event, &frame.data, 101).unwrap();
    }
    let tx = board.applied_source_tx().unwrap();
    assert!(tx > from && tx >= head, "{from} -> {tx}, head {head}");
    drop(board);
    let c = rusqlite::Connection::open(&temp).unwrap();
    let mode: String = c
        .query_row("PRAGMA journal_mode=DELETE", [], |r| r.get(0))
        .unwrap();
    assert_eq!(mode, "delete");
    drop(c);
    eprintln!(
        "files: {:?}",
        fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect::<Vec<_>>()
    );
    assert_eq!(f.config.verify_image(&temp, tx).unwrap(), tx);
    let mut resumed = f.config.resume(&temp).unwrap();
    let (s2, open) = Session::open(
        f.source.store(),
        &resumed.stream_request().unwrap(),
        "after".into(),
        f.identity.clone(),
    )
    .unwrap();
    f.session = s2;
    resumed.apply_frame(open.event, &open.data, 200).unwrap();
    f.board = resumed;
    f.prove(8, 201);
    let (title, _, _) = f
        .board
        .read(203, 5000, |b, _| {
            Ok(b.snapshot(None)?.seeds[&f.id].title.clone())
        })
        .unwrap();
    assert_eq!(title, "after 4");
}

/// Run one refresh of the image at `path` beside the fixture, serving its
/// own stream session. Returns whether it was written.
fn refresh_once(f: &mut Fixture, path: &Path) -> bool {
    let mut refresh = snapshot::Refresh::startup(snapshot::Origin::Snapshot, Some(path), &f.board);
    refresh_with_follower(f, path, &mut refresh)
}

fn refresh_with_follower(f: &Fixture, path: &Path, refresh: &mut snapshot::Refresh) -> bool {
    let (follower, opened) = test_follower(&f.config, Duration::from_secs(120));
    let mut served = Served {
        opened,
        live: None,
        sessions: 0,
    };
    refresh.follow_with(follower);
    refresh.force_due();
    let started = Instant::now();
    loop {
        served.pump(f);
        if let Some(ok) = snapshot::refresh_if_due(&f.board, path, refresh, 1_000) {
            return ok;
        }
        assert!(started.elapsed() < Duration::from_secs(60));
        thread::sleep(Duration::from_millis(1));
    }
}

/// Every file in `dir` but the image.
fn beside(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n != "image")
        .collect();
    names.sort();
    names
}

/// A refreshed image holds the same facts as a full replay of the source,
/// and nothing is left beside it.
#[test]
fn a_refreshed_image_has_the_facts_of_a_full_replay() {
    let mut f = Fixture::new();
    f.prove(2, 20);
    let dir = staging(&f);
    let path = dir.join("image");
    fs::File::create(&path).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    f.board.snapshot(&path).unwrap();
    for i in 0..4 {
        engine::update(
            &mut f.source,
            &context(),
            std::slice::from_ref(&f.id),
            &UpdateReq {
                title: Some(format!("refresh {i}")),
                ..Default::default()
            },
        )
        .unwrap();
    }
    engine::create(
        &mut f.source,
        &context(),
        &CreateReq {
            title: "another".into(),
            ..Default::default()
        },
    )
    .unwrap();
    f.prove(3, 30);
    let head = f.board.applied_source_tx().unwrap();
    assert!(refresh_once(&mut f, &path));
    assert_eq!(snapshot::image_tx(&path), Some(head));
    assert!(beside(&dir).is_empty(), "{:?}", beside(&dir));
    // The rollback-journal format of every image, which older readers open.
    let header = fs::read(&path).unwrap();
    assert_eq!(&header[18..20], &[1, 1]);
    let read = |board: &mut StreamBoard, session: &mut Session, f: &Fixture, now: u64| {
        board.challenge([now as u8; 16], now).unwrap();
        let (frames, _) = session
            .poll(f.source.store(), 100, Some([now as u8; 16]))
            .unwrap();
        for frame in frames {
            board
                .apply_frame(frame.event, &frame.data, now + 1)
                .unwrap();
        }
        let (snap, _, _) = board.read(now + 2, 5000, |b, _| b.snapshot(None)).unwrap();
        format!("{:?} {:?}", snap.seeds, snap.comments)
    };
    let mut resumed = f.config.resume(&path).unwrap();
    let (mut s1, open) = Session::open(
        f.source.store(),
        &resumed.stream_request().unwrap(),
        "resumed".into(),
        f.identity.clone(),
    )
    .unwrap();
    resumed.apply_frame(open.event, &open.data, 40).unwrap();
    let mut replayed = f.config.bootstrap().unwrap();
    let (mut s2, open) = Session::open(
        f.source.store(),
        &replayed.stream_request().unwrap(),
        "replayed".into(),
        f.identity.clone(),
    )
    .unwrap();
    replayed.apply_frame(open.event, &open.data, 40).unwrap();
    assert_eq!(
        read(&mut resumed, &mut s1, &f, 50),
        read(&mut replayed, &mut s2, &f, 60)
    );
}

/// A broken, truncated or foreign image is refused: it stays as it was, and
/// the refresh leaves nothing beside it.
#[test]
fn a_refresh_refuses_a_bad_image_and_keeps_it() {
    let mut f = Fixture::new();
    f.prove(2, 20);
    let dir = staging(&f);
    let path = dir.join("image");
    fs::File::create(&path).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    f.board.snapshot(&path).unwrap();
    let good = fs::read(&path).unwrap();
    let mut other = Fixture::new();
    other.prove(2, 20);
    let foreign = staging(&other).join("image");
    fs::File::create(&foreign).unwrap();
    other.board.snapshot(&foreign).unwrap();
    let mut broken = good.clone();
    for b in &mut broken[4096..8192] {
        *b = 0x5a;
    }
    update_during_copy(&mut f, 3);
    for (what, bytes) in [
        ("truncated", good[..good.len() / 2].to_vec()),
        ("broken", broken),
        ("foreign", fs::read(&foreign).unwrap()),
        ("not a database", b"not a database".repeat(512)),
    ] {
        fs::write(&path, &bytes).unwrap();
        assert!(!refresh_once(&mut f, &path), "{what} image refreshed");
        assert!(fs::read(&path).unwrap() == bytes, "{what} image changed");
        assert!(beside(&dir).is_empty(), "{what}: {:?}", beside(&dir));
    }
    fs::write(&path, &good).unwrap();
    assert!(refresh_once(&mut f, &path));
}

/// What a refresh or copy left when its process ended in the middle is
/// removed at the next start; nothing else beside the image is.
#[test]
fn a_start_removes_what_a_stopped_refresh_left() {
    let f = Fixture::new();
    let dir = staging(&f);
    let path = dir.join("image");
    let ours = [
        ".image.123.456.7.tmp",
        ".image.123.456.7.tmp-wal",
        ".image.123.456.7.tmp-shm",
        ".image.123.456.7.tmp.writer-lease",
    ];
    let theirs = [
        ".image.tmp",
        ".image.x.456.7.tmp",
        ".other.123.456.7.tmp",
        "image-wal",
        "notes",
    ];
    for name in ours.iter().chain(&theirs) {
        fs::write(dir.join(name), b"left").unwrap();
    }
    snapshot::Refresh::startup(snapshot::Origin::Snapshot, Some(&path), &f.board);
    let mut theirs: Vec<_> = theirs.iter().map(|s| s.to_string()).collect();
    theirs.sort();
    assert_eq!(beside(&dir), theirs);
}
