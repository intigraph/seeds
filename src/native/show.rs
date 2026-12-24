//! Bounded current-state presentation; storage and full history are unchanged.
use super::{cli::ShowArgs, ok, Outcome};
use crate::{backend::Backend, engine, error::Result, output};
use serde_json::json;

pub(super) fn run(
    a: &ShowArgs,
    b: &dyn Backend,
    at: Option<u64>,
    as_json: bool,
    now: &str,
) -> Result<Outcome> {
    if a.operations_log {
        return Err(crate::error::SdError::refused(
            "operations-log reads require a remote project",
        ));
    }
    render(a, engine::show(b, &a.ids, at)?, Some((b, at)), as_json, now)
}

pub(super) fn render(
    a: &ShowArgs,
    mut views: Vec<engine::SeedView>,
    board: Option<(&dyn Backend, Option<u64>)>,
    as_json: bool,
    now: &str,
) -> Result<Outcome> {
    let totals: Vec<_> = views.iter().map(|v| v.comments.len()).collect();
    let limit = if a.all_comments {
        None
    } else {
        Some(a.comments_limit.unwrap_or(5))
    };
    let mut omitted_chars = vec![0; views.len()];
    if let Some(limit) = limit {
        for (view, chars) in views.iter_mut().zip(&mut omitted_chars) {
            let hidden = view.comments.len().saturating_sub(limit);
            *chars = view
                .comments
                .drain(..hidden)
                .map(|c| c.text.chars().count())
                .sum();
        }
    }
    let mut value = output::show_json(&views);
    let mut texts = Vec::new();
    for (((view, total), chars), row) in views
        .iter()
        .zip(totals)
        .zip(omitted_chars)
        .zip(value.as_array_mut().into_iter().flatten())
    {
        let folded = total - view.comments.len();
        row["comments_total"] = json!(total);
        row["comments_folded"] = json!(folded);
        // Full-history mode preserves the legacy JSON key set and text exactly.
        if !a.all_comments {
            row["comments_omitted"] = json!({"count": folded, "chars": chars});
        }
        let mut text = output::view_text(view);
        if folded > 0 {
            text.push_str(&format!(
                "\n  {folded} earlier comments ({chars} chars) omitted; use --all-comments"
            ));
        }
        let Some((b, at)) = board else {
            row["operations_log"] = json!(true);
            texts.push(format!("Operations log (read-only)\n{text}"));
            continue;
        };
        if total > 20 {
            text.push_str("\n  Consolidate current state with sd rescope; historical comments remain available.");
        }
        let gates = output::gates_json(&view.seed, Some(now));
        if gates["status"] == "unknown" || gates["gates"].as_array().is_some_and(|g| !g.is_empty())
        {
            text.push_str(&format!("\ngates: {gates}"));
        }
        row["gates"] = gates;
        let external = crate::blockers::display(b, &view.seed, at);
        if crate::blockers::has_metadata(&view.seed) {
            text.push_str(&format!("\nexternal blockers: {external}"));
        }
        row["external_blockers"] = external;
        let waits = crate::waits::display(&view.seed, Some(now));
        if waits["status"] == "unknown" || waits["active"].as_array().is_some_and(|w| !w.is_empty())
        {
            text.push_str(&format!("\nwaits: {waits}"));
        }
        row["waits"] = waits;
        texts.push(text);
    }
    Ok(ok(as_json, value, texts.join("\n\n"), vec![]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{backend::Ctx, engine::CreateReq, quipu_backend::QuipuBackend};

    const NOW: &str = "2026-01-01T00:00:00Z";

    #[test]
    fn large_seed_is_bounded_and_all_comments_keeps_legacy_bytes() {
        let mut b = QuipuBackend::in_memory("https://example.org/project/test").unwrap();
        let ctx = Ctx {
            now: NOW.into(),
            actor: "tester".into(),
            prefix: "test".into(),
            claims: Default::default(),
        };
        let req = CreateReq {
            title: "Investigation".into(),
            description: Some("Current scope".into()),
            ..Default::default()
        };
        let id = engine::create(&mut b, &ctx, &req).unwrap().0.id;
        for _ in 0..43 {
            engine::comment_add(&mut b, &ctx, &id, &"é".repeat(1000), None).unwrap();
        }
        let mut args = ShowArgs {
            operations_log: false,
            ids: vec![id],
            comments_limit: None,
            all_comments: false,
        };
        let bounded = run(&args, &b, None, true, NOW).unwrap();
        let value: serde_json::Value = serde_json::from_str(&bounded.stdout).unwrap();
        assert_eq!(value[0]["comments"].as_array().unwrap().len(), 5);
        assert_eq!(
            value[0]["comments_omitted"],
            json!({"count": 38, "chars": 38000})
        );
        assert!(bounded.stdout.len() < 13000);
        assert!(run(&args, &b, None, false, NOW)
            .unwrap()
            .stdout
            .contains("38 earlier comments (38000 chars) omitted; use --all-comments"));

        // The pre-window formatter emits full views plus blocker observations.
        let views = engine::show(&b, &args.ids, None).unwrap();
        let mut legacy_json = output::show_json(&views);
        legacy_json[0]["gates"] = output::gates_json(&views[0].seed, Some(NOW));
        legacy_json[0]["external_blockers"] = crate::blockers::display(&b, &views[0].seed, None);
        legacy_json[0]["waits"] = crate::waits::display(&views[0].seed, Some(NOW));
        let legacy_text = format!("{}\n  Consolidate current state with sd rescope; historical comments remain available.", output::view_text(&views[0]));
        args.all_comments = true;
        assert_eq!(
            run(&args, &b, None, true, NOW).unwrap().stdout.as_bytes(),
            legacy_json.to_string().as_bytes()
        );
        assert_eq!(
            run(&args, &b, None, false, NOW).unwrap().stdout.as_bytes(),
            legacy_text.as_bytes()
        );
    }
}
