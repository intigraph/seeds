//! `sd waits`: the adapter over [`crate::waits`], with the signature check the
//! wasm-clean core cannot do.
use super::{cli::WaitsCommand, ok, Outcome};
use crate::{
    backend::{Backend, Ctx},
    error::{Result, SdError},
    waits::{self, SettleReq, StartReq},
};
use serde_json::json;

fn hex<const N: usize>(text: &str) -> Option<[u8; N]> {
    if text.len() != N * 2 || !text.is_ascii() {
        return None;
    }
    let mut out = [0; N];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

fn verify(key: &str, signature: &str, message: &[u8]) -> bool {
    let (Some(key), Some(signature)) = (hex::<32>(key), hex::<64>(signature)) else {
        return false;
    };
    ed25519_dalek::VerifyingKey::from_bytes(&key).is_ok_and(|key| {
        key.verify_strict(message, &ed25519_dalek::Signature::from_bytes(&signature))
            .is_ok()
    })
}

pub(super) fn run(
    command: &WaitsCommand,
    ctx: &Ctx,
    b: &mut dyn Backend,
    as_json: bool,
    at: Option<u64>,
) -> Result<Outcome> {
    if at.is_some() {
        return Err(SdError::usage("waits require current state; omit --at"));
    }
    let value = match command {
        WaitsCommand::Start {
            issue,
            resource,
            pr,
            head,
            resource_graph,
            workflow_run,
        } => {
            let req = StartReq {
                resource: resource.clone(),
                graph: resource_graph.clone(),
                pull_request: pr.clone(),
                head: head.clone(),
                workflow_run: workflow_run.clone(),
            };
            let tx = waits::start(b, ctx, issue, &req)?;
            json!({"issue_id": issue, "resource": resource, "started": tx.is_some(), "tx": tx})
        }
        WaitsCommand::Settle {
            issue,
            resource,
            event,
            event_graph,
            identity_graph,
        } => {
            let req = SettleReq {
                resource: resource.clone(),
                event: event.clone(),
                event_graph: event_graph.clone(),
                identity_graph: identity_graph.clone(),
            };
            json!(waits::settle(b, ctx, issue, &req, &verify)?)
        }
        WaitsCommand::List { resource } => {
            json!({"waits": waits::list(b, resource.as_deref(), &ctx.now)?})
        }
    };
    Ok(ok(as_json, value.clone(), value.to_string(), vec![]))
}
