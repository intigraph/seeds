//! The opt-in Spend line of `sd show` (`[spend]`, default off).
//!
//! The numbers come from one configured Quipu stored query, asked once per
//! shown seed under one short deadline shared by the whole command. This is an
//! observation beside the seed: any answer that is not complete and well
//! formed is shown as unavailable with a reason, never as zero, and it never
//! changes the exit code. Nothing is cached, retried or written.
use super::cli::{Cli, Command};
use super::config::{Location, Resolved, Spend};
use super::{provenance, remote, Outcome};
use serde_json::{json, Map, Value as Json};
use std::io::Read;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// The largest answer read. A spend answer is a few rows.
const MAX_BYTES: u64 = 1024 * 1024;

/// Token columns, which are also the `--json` keys, and their words in text.
const COUNTS: [(&str, &str); 4] = [
    ("input_tokens", "input"),
    ("output_tokens", "output"),
    ("cache_read_tokens", "cache-read"),
    ("cache_write_tokens", "cache-write"),
];

/// Why there are no numbers: a stable code for `--json`, and words for people.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Unavailable {
    reason: &'static str,
    detail: String,
}

fn unavailable(reason: &'static str, detail: impl Into<String>) -> Unavailable {
    Unavailable {
        reason,
        detail: detail.into(),
    }
}

fn malformed(what: &str) -> Unavailable {
    unavailable("malformed", format!("malformed answer: {what}"))
}

/// The summary row. `None` in a token field means the query did not state it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Measured {
    partial: bool,
    tokens: [Option<u64>; 4],
    attributed: u64,
    unattributed: u64,
    start: Option<String>,
    end: Option<String>,
}

type Reading = std::result::Result<Measured, Unavailable>;

/// Add the spend of every shown seed to a successful `show`. Any other
/// command, and `show` without `[spend] query`, returns its bytes unchanged.
pub(super) fn decorate(cli: &Cli, cfg: &Resolved, mut o: Outcome) -> Outcome {
    let (Command::Show(a), Some(spend)) = (&cli.command, &cfg.spend) else {
        return o;
    };
    if o.code != 0 || a.operations_log {
        return o;
    }
    let readings = |ids: &[String]| -> Vec<Reading> {
        if cli.at.is_some() {
            let e = unavailable("historical", "spend is not read for --at");
            return ids.iter().map(|_| Err(e.clone())).collect();
        }
        match &cfg.location {
            Location::Url(url) => read(cfg, spend, url, ids),
            Location::Store(_) => {
                let e = unavailable("no_server", "a local store has no spend query");
                ids.iter().map(|_| Err(e.clone())).collect()
            }
        }
    };
    if cli.wants_json() {
        let Ok(Json::Array(mut rows)) = serde_json::from_str::<Json>(&o.stdout) else {
            return o;
        };
        let ids: Vec<String> = rows
            .iter()
            .map(|r| r["id"].as_str().unwrap_or_default().to_owned())
            .collect();
        for (row, reading) in rows.iter_mut().zip(readings(&ids)) {
            row["spend"] = to_json(&reading, &spend.query);
        }
        o.stdout = Json::Array(rows).to_string();
    } else {
        for (id, reading) in a.ids.iter().zip(readings(&a.ids)) {
            let label = if a.ids.len() == 1 {
                String::new()
            } else {
                format!(" {id}")
            };
            o.stdout
                .push_str(&format!("\nSpend{label}: {}", to_text(&reading)));
        }
    }
    o
}

/// Ask for each id in turn until the shared deadline passes. The requests run
/// on their own thread, so name resolution or a local read budget that blocks
/// outside the HTTP timeout still cannot hold the command past the deadline.
fn read(cfg: &Resolved, spend: &Spend, url: &str, ids: &[String]) -> Vec<Reading> {
    let deadline = Instant::now() + Duration::from_millis(spend.timeout_ms);
    let late = || {
        unavailable(
            "timeout",
            format!("no complete answer within {} ms", spend.timeout_ms),
        )
    };
    // Built here, not on the worker: the client label belongs to this thread.
    let request = match request(cfg, url) {
        Ok(r) => r,
        Err(e) => return ids.iter().map(|_| Err(e.clone())).collect(),
    };
    let bodies: Vec<String> = ids
        .iter()
        .map(|id| {
            let mut params = Map::new();
            params.insert(spend.item_param.clone(), crate::vocab::item_iri(id).into());
            json!({"name": spend.query, "params": params}).to_string()
        })
        .collect();
    let (tx, rx) = mpsc::channel();
    let base = url.to_owned();
    std::thread::spawn(move || {
        for body in bodies {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || tx.send(ask(&request, &base, left, &body)).is_err() {
                return;
            }
        }
    });
    ids.iter()
        .map(
            |_| match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(Ok(text)) => parse(&text, &spend.query),
                Ok(Err(Some(e))) => Err(e),
                Ok(Err(None)) | Err(_) => Err(late()),
            },
        )
        .collect()
}

/// The one request shape, with the read bearer when this URL may receive it.
fn request(cfg: &Resolved, url: &str) -> std::result::Result<ureq::Request, Unavailable> {
    let refused = |e: crate::error::SdError| unavailable("not_sent", clean(&e.message));
    let token = super::read_token(cfg, url, cfg.location_from_project).map_err(refused)?;
    let agent = remote::one_shot_agent(
        url,
        token.is_some(),
        &cfg.allow_plain_http_hosts,
        cfg.ca_file.as_deref(),
        cfg.ca_sha256.as_deref(),
    )
    .map_err(refused)?;
    let mut request = provenance::apply_read(
        agent.post(&format!("{}/ask", url.trim_end_matches('/'))),
        "show-spend",
    )
    .set("Content-Type", "application/json")
    .set("Accept", "application/json");
    if let Some(token) = token {
        request = request.set("Authorization", &format!("Bearer {token}"));
    }
    Ok(request)
}

/// One attempt. `Err(None)` is a timeout.
fn ask(
    request: &ureq::Request,
    url: &str,
    left: Duration,
    body: &str,
) -> std::result::Result<String, Option<Unavailable>> {
    let response = match request.clone().timeout(left).send_string(body) {
        Ok(r) if r.status() == 200 => r,
        Ok(r) => return Err(Some(status_failure(r.status()))),
        Err(ureq::Error::Status(408 | 504, _)) => return Err(None),
        Err(ureq::Error::Status(code, _)) => return Err(Some(status_failure(code))),
        Err(ureq::Error::Transport(t)) => {
            let e = remote::transport(url, &t);
            return Err(
                match e.details.as_ref().map(|d| d["category"] == "TIMEOUT") {
                    Some(true) => None,
                    Some(false) => Some(unavailable("unreachable", "cannot reach the server")),
                    // The local read budget said no before anything was sent.
                    None => Some(unavailable("not_sent", clean(&e.message))),
                },
            );
        }
    };
    let mut bytes = Vec::new();
    match response
        .into_reader()
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
    {
        Ok(_) if bytes.len() as u64 > MAX_BYTES => {
            Err(Some(unavailable("incomplete", "the answer is too large")))
        }
        Ok(_) => String::from_utf8(bytes).map_err(|_| Some(malformed("not UTF-8"))),
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
            ) =>
        {
            Err(None)
        }
        Err(_) => Err(Some(unavailable("incomplete", "the answer was cut off"))),
    }
}

fn status_failure(code: u16) -> Unavailable {
    if (400..500).contains(&code) && code != 429 {
        unavailable(
            "refused",
            format!("the server refused the query, HTTP {code}"),
        )
    } else {
        unavailable("server_error", format!("the server answered HTTP {code}"))
    }
}

/// Accept a complete, well-formed answer or say why not. Numbers come from the
/// one `summary` row; `detail` rows are never added up, because requests of
/// one session can appear in more than one of them.
fn parse(text: &str, query: &str) -> Reading {
    let v: Json = serde_json::from_str(text).map_err(|_| malformed("not JSON"))?;
    if v.get("query").is_some_and(|q| q != query) {
        return Err(malformed("another query's answer"));
    }
    // Older servers do not say whether an answer is whole, so nobody can.
    if v["truncated"].as_bool().is_none() {
        return Err(unavailable(
            "incomplete",
            "the server does not say whether the answer is complete",
        ));
    }
    if ["truncated", "partial", "has_more", "coverage_partial"]
        .iter()
        .any(|k| v.get(k).is_some_and(|f| !f.is_null() && f != false))
    {
        return Err(unavailable("incomplete", "the server cut the answer short"));
    }
    let rows = v["rows"].as_array().ok_or_else(|| malformed("no rows"))?;
    if v["count"].as_u64() != Some(rows.len() as u64) {
        return Err(malformed("count and rows differ"));
    }
    if rows.is_empty() {
        return Err(unavailable("no_records", "no usage records for this item"));
    }
    if let Some(why) = rows.iter().find_map(|r| present(r, "refused")) {
        let why = clean(why.as_str().unwrap_or("no reason given"));
        return Err(unavailable("refused", format!("the query refused: {why}")));
    }
    if rows
        .iter()
        .any(|r| !matches!(r["row_kind"].as_str(), Some("detail" | "summary")))
    {
        return Err(malformed("unknown row kind"));
    }
    let mut summaries = rows.iter().filter(|r| r["row_kind"] == "summary");
    let (Some(row), None) = (summaries.next(), summaries.next()) else {
        return Err(malformed("not exactly one summary row"));
    };
    let partial = match row["status"].as_str() {
        Some("measured") => false,
        Some("partial") => true,
        _ => return Err(malformed("unknown status")),
    };
    let count = |key: &str| match present(row, key) {
        None => Ok(None),
        Some(n) => n.as_u64().map(Some).ok_or_else(|| malformed(key)),
    };
    let required = |key: &str| count(key)?.ok_or_else(|| malformed(key));
    let mut tokens = [None; 4];
    for (slot, (column, _)) in tokens.iter_mut().zip(COUNTS) {
        *slot = count(column)?;
    }
    let attributed = required("attributed_requests")?;
    let unattributed = required("unattributed_requests_in_same_sources")?;
    if attributed == 0 || (!partial && unattributed > 0) {
        return Err(malformed("the status contradicts the request counts"));
    }
    let start = instant(row, "window_start")?;
    let end = instant(row, "window_end")?;
    if let (Some((a, _)), Some((b, _))) = (&start, &end) {
        if a > b {
            return Err(malformed("the window ends before it starts"));
        }
    }
    Ok(Measured {
        partial,
        tokens,
        attributed,
        unattributed,
        start: start.map(|(_, s)| s),
        end: end.map(|(_, s)| s),
    })
}

fn present<'a>(row: &'a Json, key: &str) -> Option<&'a Json> {
    row.get(key).filter(|v| !v.is_null())
}

/// A window bound: a plain string, or Quipu's typed `{datatype, value}`.
fn instant(
    row: &Json,
    key: &str,
) -> std::result::Result<Option<(jiff::Timestamp, String)>, Unavailable> {
    let Some(v) = present(row, key) else {
        return Ok(None);
    };
    let text = v.as_str().or_else(|| v["value"].as_str());
    text.and_then(|s| Some((s.parse().ok()?, s.to_owned())))
        .map(Some)
        .ok_or_else(|| malformed(key))
}

/// Server words for a terminal: one line, no control characters, bounded.
fn clean(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).take(160).collect()
}

fn to_text(r: &Reading) -> String {
    let m = match r {
        Ok(m) => m,
        Err(e) => return format!("unavailable ({})", e.detail),
    };
    let tokens: Vec<String> = COUNTS
        .iter()
        .zip(m.tokens)
        .map(|((_, word), n)| match n {
            Some(n) => format!("{n} {word}"),
            None => format!("unknown {word}"),
        })
        .collect();
    let bound = |b: &Option<String>| b.clone().unwrap_or_else(|| "unknown".into());
    format!(
        "{} tokens ({}; {} requests attributed, {} unattributed in the same sources; window {} to {})",
        tokens.join(", "),
        if m.partial { "partial" } else { "measured" },
        m.attributed,
        m.unattributed,
        bound(&m.start),
        bound(&m.end),
    )
}

/// Every key is always present; what is not known is null.
fn to_json(r: &Reading, query: &str) -> Json {
    let mut v = json!({
        "status": "unavailable", "reason": null, "detail": null,
        "attributed_requests": null, "unattributed_requests": null,
        "window_start": null, "window_end": null, "query": query,
    });
    for (key, _) in COUNTS {
        v[key] = Json::Null;
    }
    match r {
        Err(e) => {
            v["reason"] = json!(e.reason);
            v["detail"] = json!(e.detail);
        }
        Ok(m) => {
            v["status"] = json!(if m.partial { "partial" } else { "measured" });
            for ((key, _), n) in COUNTS.iter().zip(m.tokens) {
                v[*key] = json!(n);
            }
            v["attributed_requests"] = json!(m.attributed);
            v["unattributed_requests"] = json!(m.unattributed);
            v["window_start"] = json!(m.start);
            v["window_end"] = json!(m.end);
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::super::{config, test_tcp};
    use super::*;
    use clap::Parser;
    use std::io::Write;
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    // Answers of a real Quipu server to a stored spend query over synthetic
    // records; only the query text and the names were replaced.
    const MEASURED: &str = include_str!("../../tests/fixtures/spend/measured.json");
    const PARTIAL: &str = include_str!("../../tests/fixtures/spend/partial.json");
    const QUERY: &str = "example_item_spend";

    /// A loopback server that records every request and gives one fixed reply.
    struct Server {
        url: String,
        stop: Arc<AtomicBool>,
        worker: Option<std::thread::JoinHandle<Vec<String>>>,
    }

    impl Server {
        fn new(status: &'static str, body: String, delay: Duration) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let stop = Arc::new(AtomicBool::new(false));
            let stopped = stop.clone();
            let worker = std::thread::spawn(move || {
                let mut seen = Vec::new();
                let deadline = Instant::now() + Duration::from_secs(30);
                while let Some((mut stream, _)) =
                    test_tcp::accept_until(&listener, deadline, || stopped.load(Ordering::Relaxed))
                        .unwrap()
                {
                    stream
                        .set_read_timeout(Some(Duration::from_secs(5)))
                        .unwrap();
                    let mut request = Vec::new();
                    let mut byte = [0];
                    while !request.ends_with(b"\r\n\r\n") {
                        stream.read_exact(&mut byte).unwrap();
                        request.push(byte[0]);
                    }
                    let head = String::from_utf8(request).unwrap();
                    let length = head
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|n| n.trim().parse::<usize>().unwrap())
                        })
                        .unwrap();
                    let mut payload = vec![0; length];
                    stream.read_exact(&mut payload).unwrap();
                    seen.push(format!("{head}{}", String::from_utf8(payload).unwrap()));
                    std::thread::sleep(delay);
                    // The client may be gone already: that is the timeout case.
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                }
                seen
            });
            Self {
                url,
                stop,
                worker: Some(worker),
            }
        }

        fn requests(mut self) -> Vec<String> {
            self.stop.store(true, Ordering::Relaxed);
            self.worker.take().unwrap().join().unwrap()
        }
    }

    fn cfg(url: &str, spend: bool) -> Resolved {
        let mut cfg = config::resolve(&config::Inputs {
            cwd: std::env::temp_dir(),
            flag_url: Some(url.into()),
            ..Default::default()
        })
        .unwrap();
        cfg.spend = spend.then(|| Spend {
            query: QUERY.into(),
            item_param: "workitem".into(),
            timeout_ms: config::MAX_SPEND_TIMEOUT_MS,
        });
        cfg
    }

    fn cli(args: &[&str]) -> Cli {
        Cli::try_parse_from(std::iter::once(&"sd").chain(args)).unwrap()
    }

    fn shown(stdout: &str) -> Outcome {
        Outcome {
            code: 0,
            stdout: stdout.into(),
            stderr: String::new(),
        }
    }

    fn reason(text: &str) -> &'static str {
        parse(text, QUERY).unwrap_err().reason
    }

    fn edited(change: impl FnOnce(&mut Json)) -> String {
        let mut v: Json = serde_json::from_str(PARTIAL).unwrap();
        change(&mut v);
        v.to_string()
    }

    #[test]
    fn unset_config_sends_nothing_and_keeps_every_byte() {
        let server = Server::new("200 OK", MEASURED.into(), Duration::ZERO);
        let cfg = cfg(&server.url, false);
        // Odd spacing on purpose: re-encoding the JSON would change it.
        for (args, out) in [
            (vec!["show", "sd-a"], "sd-a  a title\n"),
            (vec!["show", "sd-a", "--json"], "[ {\"id\" : \"sd-a\"} ]"),
        ] {
            assert_eq!(decorate(&cli(&args), &cfg, shown(out)).stdout, out);
        }
        assert!(server.requests().is_empty());
    }

    #[test]
    fn only_a_successful_show_asks() {
        let server = Server::new("200 OK", MEASURED.into(), Duration::ZERO);
        let cfg = cfg(&server.url, true);
        for args in [
            vec!["list", "--json"],
            vec!["show", "sd-a", "--operations-log"],
        ] {
            assert_eq!(decorate(&cli(&args), &cfg, shown("[]")).stdout, "[]");
        }
        let mut failed = shown("{}");
        failed.code = 3;
        let args = cli(&["show", "sd-a", "--json"]);
        assert_eq!(decorate(&args, &cfg, failed).stdout, "{}");
        // A past state has no spend of its own, and no request is made for it.
        let o = decorate(&cli(&["show", "sd-a", "--at", "7"]), &cfg, shown("a"));
        assert_eq!(
            o.stdout,
            "a\nSpend: unavailable (spend is not read for --at)"
        );
        assert!(server.requests().is_empty());
    }

    #[test]
    fn measured_is_one_request_for_the_full_item_iri() {
        let server = Server::new("200 OK", MEASURED.into(), Duration::ZERO);
        let cfg = cfg(&server.url, true);
        let o = decorate(&cli(&["show", "sd-a"]), &cfg, shown("a"));
        assert_eq!(
            o.stdout,
            "a\nSpend: 111 input, 222 output, 333 cache-read, 444 cache-write tokens \
             (measured; 3 requests attributed, 0 unattributed in the same sources; \
             window 2026-12-01T01:00:00Z to 2026-12-01T03:00:00Z)"
        );
        assert_eq!(o.code, 0);
        let seen = server.requests();
        assert_eq!(seen.len(), 1, "{seen:?}");
        assert!(seen[0].starts_with("POST /ask HTTP/1.1\r\n"), "{seen:?}");
        let body: Json = serde_json::from_str(seen[0].split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(
            body,
            json!({"name": QUERY, "params": {"workitem": crate::vocab::item_iri("sd-a")}})
        );
    }

    #[test]
    fn partial_attribution_keeps_its_numbers_and_unknown_is_not_zero() {
        let server = Server::new("200 OK", PARTIAL.into(), Duration::ZERO);
        let cfg = cfg(&server.url, true);
        let args = cli(&["show", "sd-a", "sd-b", "--json"]);
        let o = decorate(&args, &cfg, shown(r#"[{"id":"sd-a"},{"id":"sd-b"}]"#));
        let v: Json = serde_json::from_str(&o.stdout).unwrap();
        let expected = json!({
            "status": "partial", "reason": null, "detail": null, "query": QUERY,
            "input_tokens": 111, "output_tokens": 222, "cache_read_tokens": 333,
            "cache_write_tokens": null, "attributed_requests": 3, "unattributed_requests": 1,
            "window_start": "2026-12-01T01:00:00Z", "window_end": "2026-12-01T03:00:00Z",
        });
        assert_eq!(v[0], json!({"id": "sd-a", "spend": expected}));
        assert_eq!(v[1]["spend"], v[0]["spend"]);
        assert_eq!(server.requests().len(), 2);
        let text = to_text(&parse(PARTIAL, QUERY));
        assert!(
            text.contains("unknown cache-write tokens (partial;"),
            "{text}"
        );
    }

    #[test]
    fn a_slow_server_is_unavailable_within_the_deadline() {
        let server = Server::new("200 OK", MEASURED.into(), Duration::from_millis(1500));
        let mut cfg = cfg(&server.url, true);
        cfg.spend.as_mut().unwrap().timeout_ms = 100;
        let start = Instant::now();
        let o = decorate(&cli(&["show", "sd-a", "sd-b"]), &cfg, shown("a\n\nb"));
        // Generous for a busy host, and still well before the server answers.
        assert!(start.elapsed() < Duration::from_millis(1200));
        let line = "unavailable (no complete answer within 100 ms)";
        assert_eq!(
            o.stdout,
            format!("a\n\nb\nSpend sd-a: {line}\nSpend sd-b: {line}")
        );
        assert_eq!(server.requests().len(), 1, "no retry and no second item");
    }

    #[test]
    fn http_failures_are_reasons_and_are_not_retried() {
        for (status, want) in [
            ("400 Bad Request", "refused"),
            ("401 Unauthorized", "refused"),
            ("408 Request Timeout", "timeout"),
            ("429 Too Many Requests", "server_error"),
            ("302 Found\r\nLocation: /elsewhere", "server_error"),
            ("503 Service Unavailable", "server_error"),
        ] {
            let server = Server::new(status, MEASURED.into(), Duration::ZERO);
            let cfg = cfg(&server.url, true);
            let args = cli(&["show", "sd-a", "--json"]);
            let o = decorate(&args, &cfg, shown(r#"[{"id":"sd-a"}]"#));
            let v: Json = serde_json::from_str(&o.stdout).unwrap();
            assert_eq!(v[0]["spend"]["status"], "unavailable", "{status}");
            assert_eq!(v[0]["spend"]["reason"], want, "{status}");
            assert!(v[0]["spend"]["input_tokens"].is_null());
            assert_eq!(server.requests().len(), 1, "{status}");
        }
        let closed = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", closed.local_addr().unwrap());
        drop(closed);
        let o = decorate(&cli(&["show", "sd-a"]), &cfg(&url, true), shown("a"));
        assert!(o.stdout.contains("\nSpend: unavailable ("), "{}", o.stdout);
    }

    #[test]
    fn answers_that_are_not_whole_or_not_sound_are_never_numbers() {
        assert!(parse(PARTIAL, QUERY).is_ok(), "the unedited answer is fine");
        let empty = edited(|v| {
            v["rows"] = json!([]);
            v["count"] = json!(0);
        });
        assert_eq!(reason(&empty), "no_records");
        // Incomplete transport is not partial attribution.
        for key in ["truncated", "partial", "has_more", "coverage_partial"] {
            assert_eq!(reason(&edited(|v| v[key] = json!(true))), "incomplete");
        }
        let old_server = edited(|v| {
            v.as_object_mut().unwrap().remove("truncated");
        });
        assert_eq!(reason(&old_server), "incomplete");
        let refused = edited(|v| v["rows"][0]["refused"] = json!("no\u{1b}[31m such item"));
        let e = parse(&refused, QUERY).unwrap_err();
        assert_eq!(e.reason, "refused");
        assert_eq!(e.detail, "the query refused: no[31m such item");

        assert_eq!(reason("<html>"), "malformed");
        assert_eq!(reason("[]"), "incomplete");
        let last = 3;
        for (what, bad) in [
            ("count", edited(|v| v["count"] = json!(3))),
            ("rows", edited(|v| v["rows"] = json!({}))),
            ("other query", edited(|v| v["query"] = json!("other"))),
            (
                "no summary",
                edited(|v| v["rows"][last]["row_kind"] = json!("detail")),
            ),
            (
                "two summaries",
                edited(|v| v["rows"][0]["row_kind"] = json!("summary")),
            ),
            (
                "row kind",
                edited(|v| v["rows"][0]["row_kind"] = json!("total")),
            ),
            (
                "status",
                edited(|v| v["rows"][last]["status"] = json!("estimated")),
            ),
            (
                "tokens",
                edited(|v| v["rows"][last]["input_tokens"] = json!(-1)),
            ),
            (
                "text tokens",
                edited(|v| v["rows"][last]["input_tokens"] = json!("1")),
            ),
            (
                "requests",
                edited(|v| v["rows"][last]["attributed_requests"] = json!(0)),
            ),
            (
                "no requests",
                edited(|v| v["rows"][last]["attributed_requests"] = Json::Null),
            ),
            (
                "measured",
                edited(|v| v["rows"][last]["status"] = json!("measured")),
            ),
            (
                "window",
                edited(|v| v["rows"][last]["window_start"] = json!("yesterday")),
            ),
            (
                "window order",
                edited(|v| v["rows"][last]["window_end"] = json!("2026-01-01T00:00:00Z")),
            ),
        ] {
            assert_eq!(reason(&bad), "malformed", "{what}");
        }
    }
}
