//! Opt-in mini routing precedes all ordinary store and remote command paths.
use super::*;
use crate::mini_backend::MiniBackend;
use quipu::store::graph_owner::mini_fork::local::MiniQuipu;

pub(super) fn run(cli: &Cli) -> Outcome {
    let mut identity = json!({"store_id":null,"log_epoch":null,"base_cut":null});
    let mut execute = || {
        let result = (|| {
            let _lock = if cli.command.writes() && !matches!(cli.command, Command::Sync(_)) {
                Some(store::lock_writer(
                    cli.mini.as_deref().expect("mini selected"),
                )?)
            } else {
                None
            };
            let mini = MiniQuipu::open_recorded(cli.mini.as_deref().expect("mini selected"))?;
            let owner = if let Some(path) = &cli.mini_descriptor {
                let descriptor: Json =
                    serde_json::from_slice(&std::fs::read(path).map_err(|e| {
                        SdError::refused(format!("cannot read mini descriptor: {e}"))
                    })?)
                    .map_err(|e| SdError::refused(format!("invalid mini descriptor JSON: {e}")))?;
                Some(MiniBackend::check_descriptor(mini.entry(), &descriptor)?)
            } else {
                None
            };
            let entry = mini.entry();
            identity = json!({"store_id":entry.store_id,"log_epoch":entry.log_epoch,"base_cut":entry.base});
            if let Some(owner) = owner {
                identity["descriptor_owner"] = json!(owner);
                identity["descriptor_owner_verified"] = json!(false);
            }
            match &cli.command {
                Command::Sync(_) => {
                    return Err(SdError::refused(
                        "mini proposals merge back through `quipu mini merge`",
                    ))
                }
                Command::Create(_)
                | Command::Update(_)
                | Command::Comments { .. }
                | Command::Show(_)
                | Command::List(_)
                | Command::Ready(_)
                | Command::Count(_)
                | Command::Close(_) => (),
                _ => {
                    return Err(SdError::refused(
                        "this command is unavailable in mini proposal mode",
                    ))
                }
            }
            if cli.command.writes() && cli.at.is_some() {
                return Err(SdError::usage(
                    "--at pins a read; a write always applies to the current state",
                ));
            }
            let inputs = config::Inputs::from_env(None, None, cli.graph.clone())?;
            let mut cfg = config::resolve(&inputs)?;
            let (graph, _) = config::project_graph(&cfg, false)?;
            let graph = graph.ok_or_else(|| {
                SdError::usage("mini mode requires the project's graph or --graph")
            })?;
            cfg.graph = Some(graph.clone());
            result::record_graph(&graph);
            let ctx = Ctx {
                now: now(),
                actor: actor(cli),
                prefix: cfg.prefix.clone(),
                claims: claims(cli)?,
            };
            let mut backend = MiniBackend::new(mini, &graph);
            result::request_phase(cli.command.writes());
            dispatch(cli, &cfg, &ctx, &mut backend)
        })();
        match result {
            Ok(o) => o,
            Err(e) => error_outcome(cli.wants_json(), &e, vec![]),
        }
    };
    let mut o = if cli.result_json {
        result::capture(cli, cli.graph.clone(), execute)
    } else {
        execute()
    };
    if cli.wants_json() || cli.result_json {
        if let Ok(mut value) = serde_json::from_str::<Json>(&o.stdout) {
            if !value.is_object() {
                value = json!({"data": value});
            }
            let object = value.as_object_mut().expect("object");
            object.insert("mode".into(), json!("mini-proposal"));
            for (key, value) in identity.as_object().expect("identity").iter() {
                object.insert(key.clone(), value.clone());
            }
            o.stdout = format!("{}\n", serde_json::to_string_pretty(&value).expect("JSON"));
        }
    } else if o.code == 0 {
        o.stderr
            .push_str("\nmini-proposal: local proposal only; merge through quipu mini merge\n");
    }
    o
}
