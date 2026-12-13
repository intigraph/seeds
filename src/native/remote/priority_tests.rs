//! Isolate environment opt-in in child processes; never mutate the test runner's env.
use super::*;
use std::io::{BufRead, BufReader, Read, Write};

#[test]
fn background_priority_wire() {
    const CHILD: &str = "SEEDS_TEST_PRIORITY_CHILD";
    if std::env::var_os(CHILD).is_none() {
        for priority in ["", "background", "unknown"] {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args([
                    "--exact",
                    "native::remote::priority_tests::background_priority_wire",
                ])
                .env(CHILD, "1")
                .env_remove("SEEDS_PRIORITY");
            if !priority.is_empty() {
                child.env("SEEDS_PRIORITY", priority);
            }
            assert!(child.status().unwrap().success(), "priority {priority:?}");
        }
        return;
    }
    let background = super::super::config::background_reads();
    if background {
        super::tests::signed_background_retry_wire();
    }
    for status in [429, 503, 408] {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let worker = std::thread::spawn(move || {
            let expected = if background { 4 } else { 3 };
            let mut requests = Vec::new();
            for n in 0..expected {
                let (stream, _) = crate::native::test_tcp::accept_until(
                    &listener,
                    std::time::Instant::now() + Duration::from_secs(10),
                    || false,
                )
                .unwrap()
                .unwrap();
                let mut reader = BufReader::new(stream);
                let mut headers = String::new();
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                    headers.push_str(&line.to_ascii_lowercase());
                }
                reader.read_exact(&mut vec![0; length]).unwrap();
                requests.push(headers);
                let write = n == expected - 1;
                let busy = background && n > 0;
                let code = if write {
                    503
                } else if busy {
                    status
                } else {
                    200
                };
                let body = if code == 200 { "{}" } else { "busy" };
                write!(reader.get_mut(), "HTTP/1.1 {code} Test\r\nRetry-After: 0\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
            requests
        });
        let remote = RemoteBackend::connect(&base, "urn:test", None, None, &[]).unwrap();
        let result = remote.send("/query", "application/json", "{}", false);
        if background {
            let (_, error) = result.unwrap_err();
            assert!(error.message.contains("busy"));
            assert_eq!(error.details.as_ref().unwrap()["http_status"], status);
        } else {
            assert!(result.is_ok());
        }
        assert!(remote
            .send(
                "/update",
                "application/sparql-update",
                "INSERT DATA {}",
                true
            )
            .is_err());
        let requests = worker.join().unwrap();
        for read in &requests[..requests.len() - 1] {
            assert_eq!(
                read.contains("x-quipu-priority: background"),
                background,
                "{read}"
            );
        }
        assert!(!requests.last().unwrap().contains("x-quipu-priority"));
    }
}
