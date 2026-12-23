# Offline native CLI wire controls; no production server or signing credentials.
import json
import os
import pathlib
import re
import subprocess
import tempfile
import threading
from urllib.parse import parse_qs, urlsplit
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

G = "https://seeds.local/project/aegis"
S = "https://seeds.local/item/aegis-probe"
SC = "https://schema.org/"
ON = "https://seeds.local/ontology/"


def term(v, t="literal"):
    d = {"type": t, "value": str(v)}
    if t == "integer":
        d.update(type="literal", datatype="http://www.w3.org/2001/XMLSchema#integer")
    return d


def bounded_preflight(query):
    # Exact bounded control exception to the seed-bound historical queries.
    # No general SELECT/graph-scan exemption: all three graph branches and
    # their limits, the sentinel and the outer ceiling must match.
    eph = G + "#seeds-ephemeral"
    expected = f"""SELECT ?probe WHERE {{ {{ BIND("complete" AS ?probe) }}
      UNION {{ SELECT ("main_legacy" AS ?probe) WHERE {{ GRAPH <{G}> {{ ?s <{ON}revision> ?r }} }} LIMIT 1 }}
      UNION {{ SELECT ("eph_legacy" AS ?probe) WHERE {{ GRAPH <{eph}> {{ ?s <{ON}revision> ?r }} }} LIMIT 1 }}
      UNION {{ SELECT ("eph_present" AS ?probe) WHERE {{ GRAPH <{eph}> {{ ?s ?p ?o }} }} LIMIT 1 }} }} LIMIT 5"""
    normalize = lambda text: re.sub(r"\s+", " ", text.strip())
    return normalize(query) == normalize(expected)


def run_fixture(mode, size):
    queries = []
    metadata_requests = []
    responses = []
    subjects = [S] + [
        f"https://seeds.local/item/aegis-other-{i:04}" for i in range(size - 1)
    ]

    def facts(s, tx=None):
        ident = s.rsplit("/", 1)[1]
        return [
            (SC + "identifier", term(ident)),
            (
                "http://www.w3.org/1999/02/22-rdf-syntax-ns#type",
                term(SC + "Action", "uri"),
            ),
            (
                SC + "name",
                term(
                    "version "
                    + str(3 if tx is None or tx >= 30 else 2 if tx >= 20 else 1)
                ),
            ),
            (ON + "status", term("open")),
            (ON + "priority", term(0, "integer")),
            (
                SC + "version",
                term(3 if tx is None or tx >= 30 else 2 if tx >= 20 else 1, "integer"),
            ),
        ]

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *a):
            pass

        def reply(self, d, status=200):
            b = json.dumps(d).encode()
            responses.append(len(b))
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(b)))
            self.end_headers()
            self.wfile.write(b)

        def do_GET(self):
            path = urlsplit(self.path)
            if path.path != "/transactions":
                self.reply({"status": "ok"})
                return
            params = parse_qs(path.query)
            assert set(params) == {"since", "limit"} and params["limit"] == ["1"], params
            since = int(params["since"][0])
            metadata_requests.append(since)
            if mode == "empty-feed":
                self.reply({"count": 0, "transactions": []})
                return
            if mode == "truncated-feed":
                self.reply({"count": 0, "transactions": [], "truncated": True})
                return
            if mode == "oversized-feed":
                self.reply({"count": 0, "transactions": [], "padding": "x" * 65536})
                return
            if mode == "bad-feed":
                self.reply({"count": 1, "transactions": [{"id": since}]})
                return
            if mode == "wide-feed":
                self.reply({"count": 2, "transactions": [{"id": since + 1}, {"id": since + 2}]})
                return
            if mode == "feed-error":
                self.reply({"error": "unavailable"}, 503)
                return
            commits = [1, 10, 20, 30] if mode == "gapped" else range(1, 31)
            rows = [{"id": tx} for tx in commits if tx > since][:1]
            self.reply({"count": len(rows), "transactions": rows})

        def do_POST(self):
            if self.path != "/query":
                self.send_error(405)
                return
            b = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            q = b["query"]
            queries.append(b)
            if "tx" in b and (b["tx"] > 30 or (mode == "gapped" and b["tx"] not in [1,10,20,30])):
                self.reply({"error": "not an existing committed source transaction"}, 400)
                return
            if "tx" in b and mode == "refused":
                self.reply(
                    {
                        "error": "as_of_tx refused for attached databases/file-local transaction IDs"
                    },
                    400,
                )
                return
            if bounded_preflight(q):
                self.reply({"head":{"vars":["probe"]},"results":{"bindings":[{"probe":term("complete")}]},"truncated":False})
                return
            if q.lstrip().startswith("ASK"):
                self.reply({"boolean": False})
                return
            eph = "#seeds-ephemeral" in q
            rows = []
            if "COUNT(*)" in q:
                rows = [{"n": term(0 if eph else size * 6, "integer")}]
            elif q.startswith("SELECT ?s WHERE") and SC + "Action" in q and not eph:
                rows = [{"s": term(s, "uri")} for s in sorted(subjects)]
            elif q.startswith("SELECT ?s ?p ?o") and not eph:
                selected = [s for s in subjects if "<" + s + ">" in q]
                rows = [
                    {"s": term(s, "uri"), "p": term(p, "uri"), "o": o}
                    for s in selected
                    if mode != "missing"
                    and (b.get("tx") is None or b["tx"] >= 10)
                    and not (
                        mode == "recreated"
                        and b.get("tx") is not None
                        and 15 <= b["tx"] < 20
                    )
                    for p, o in facts(s, b.get("tx"))
                ]
            self.reply(
                {
                    "head": {"vars": list(rows[0]) if rows else []},
                    "results": {"bindings": rows},
                    "count": len(rows),
                    "truncated": mode == "truncated"
                    and q.startswith("SELECT ?s ?p ?o"),
                }
            )

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    with tempfile.TemporaryDirectory() as td:
        env = {
            **os.environ,
            "HOME": td,
            "XDG_CONFIG_HOME": td,
            "QUIPU_AGENT": "history-wire-fixture",
            "SEEDS_AGENT_NAME": "history-wire-fixture",
        }
        for k in [
            "SEEDS_QUIPU_TOKEN",
            "QUIPU_AUTH_TOKEN",
            "SEEDS_QUIPU",
            "SEEDS_STORE",
        ]:
            env.pop(k, None)
        if mode == "routed-legacy":
            # A separate routed endpoint must receive no requests: a profile
            # that cannot be read refuses before connection, and the refusal's
            # command selects only the legacy one.
            routed_requests = []

            class RoutedHandler(BaseHTTPRequestHandler):
                def log_message(self, *args):
                    pass

                def do_GET(self):
                    routed_requests.append(self.path)
                    self.send_error(500)

                do_POST = do_GET

            routed = ThreadingHTTPServer(("127.0.0.1", 0), RoutedHandler)
            threading.Thread(target=routed.serve_forever, daemon=True).start()
            binary = pathlib.Path(os.environ.get("HISTORY_SD", "target/debug/sd")).resolve()
            env.update(
                PATH=str(binary.parent) + os.pathsep + os.environ["PATH"],
                SEEDS_QUIPU_URL=f"http://127.0.0.1:{routed.server_port}",
                SEEDS_GRAPH="urn:fixture:routed",
                SEEDS_GRAPH_SET_PROFILE=str(pathlib.Path(td) / "unread-profile.json"),
                SEEDS_LEGACY_QUIPU_URL=f"http://127.0.0.1:{server.server_port}",
                SEEDS_LEGACY_GRAPH=G,
            )
            refusal = subprocess.run(
                [str(binary), "history", "aegis-probe", "--json"],
                env=env, capture_output=True, text=True, timeout=30,
            )
            assert refusal.returncode == 2, refusal
            error = json.loads(refusal.stdout)["error"]
            assert error["details"]["code"] == "history_unsupported_routed", error
            command = error["details"]["legacy_command"]
            assert command in error["message"], error
            assert command.endswith("history -- aegis-probe"), command
            assert not queries and not routed_requests
            # Execute the exact advertised command, including shell expansion.
            plain = subprocess.run(
                command, shell=True, env=env, capture_output=True, text=True, timeout=30,
            )
            assert plain.returncode == 0, (plain.stdout, plain.stderr)
            assert all(f"version {i}" in plain.stdout for i in [1, 2, 3]), plain.stdout
            # Also inspect the same history in its structured form.
            proc = subprocess.run(
                command.replace(" history -- ", " --json history -- "),
                shell=True, env=env, capture_output=True, text=True, timeout=30,
            )
            assert proc.returncode == 0, (proc.stdout, proc.stderr)
            versions = json.loads(proc.stdout)["versions"]
            assert [v["title"] for v in versions] == ["version 1", "version 2", "version 3"], versions
            # Missing coordinates fail before any network call or fallback.
            before = len(queries)
            for missing in ["SEEDS_LEGACY_QUIPU_URL", "SEEDS_LEGACY_GRAPH"]:
                unset = {k: v for k, v in env.items() if k != missing}
                failed = subprocess.run(command, shell=True, env=unset, capture_output=True, timeout=30)
                assert failed.returncode != 0
                assert len(queries) == before
            assert not routed_requests
            routed.shutdown()
            server.shutdown()
            return None
        command = ["show", "aegis-probe", "--at", "31", "--json"] if mode == "future" else ["history", "aegis-probe", "--json"]
        proc = subprocess.run(
            [
                os.environ.get(
                    "HISTORY_SD",
                    str(
                        pathlib.Path(__file__).resolve().parents[1] / "target/debug/sd"
                    ),
                ),
                "--quipu",
                f"http://127.0.0.1:{server.server_port}",
                "--graph",
                G,
                *command,
            ],
            check=False,
            env=env,
            capture_output=True,
            text=True,
            timeout=30,
        )
    server.shutdown()
    return {
        "mode": mode,
        "board_items": size,
        "exit": proc.returncode,
        "queries": len(queries),
        "metadata_requests": len(metadata_requests),
        "response_bytes": sum(responses),
        "requests": queries,
        "stdout": proc.stdout,
        "stderr": proc.stderr,
    }


run_fixture("routed-legacy", 1)


# Routed (graph-set) owner-qualified history against a mock owner server.
# Every row is offline; bearers are synthetic. A row that is not admitted, or
# whose pinned read quipu refuses, must exit 2 with no versions and never
# contact any legacy server.
RG = "urn:fixture:routed"
OWNER = {"store_id": "fixture-owner", "log_epoch": "fixture-epoch"}
READ_GRAPHS = [RG] + [RG + suffix for suffix in [
    "#seeds-ephemeral", "#seeds-archive", "#operations-log",
    "#operations-log-seeds-ephemeral", "#operations-log-seeds-archive", "#seeds-provenance"]]
RS = "https://seeds.local/item/sd-routed"


def routed_cut(head, owner=OWNER):
    import base64
    members = {
        g: {"generation": 1, "local_tx": head, "log_epoch": owner["log_epoch"],
            "policy": "fixture-policy", "store_id": owner["store_id"]}
        for g in READ_GRAPHS
    }
    raw = json.dumps({"catalog_revision": 1, "members": members, "version": 1},
                     sort_keys=True, separators=(",", ":")).encode()
    return "qcut1." + base64.urlsafe_b64encode(raw).decode().rstrip("=")


def run_routed(mode, args=("history", "sd-routed"), *, profile_selected=True, exercise=None):
    # The seed is written at owner local_tx 10, 20 and 30; the head is 30.
    # "precutover": it arrived at cutover already at revision 4.
    first = 4 if mode == "precutover" else 1
    requests = []
    pinned = []

    def revision(tx):
        return None if tx is not None and tx < 10 else first + (2 if tx is None or tx >= 30 else 1 if tx >= 20 else 0)

    def facts(tx):
        r = revision(tx)
        if r is None:
            return []
        return [
            (SC + "identifier", term("sd-routed")),
            ("http://www.w3.org/1999/02/22-rdf-syntax-ns#type", term(SC + "Action", "uri")),
            (SC + "name", term(f"version {r}")),
            (ON + "status", term("open")),
            (ON + "priority", term(0, "integer")),
            (SC + "version", term(r, "integer")),
        ]

    class Owner(BaseHTTPRequestHandler):
        def log_message(self, *a):
            pass

        def reply(self, d, status=200, cut=None):
            b = json.dumps(d).encode()
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            if cut:
                self.send_header("quipu-composition-cut", cut)
            self.send_header("Content-Length", str(len(b)))
            self.end_headers()
            self.wfile.write(b)

        def answer(self, q, tx):
            if q.lstrip().startswith("ASK"):
                return {"boolean": True}
            if 'BIND("complete" AS ?probe)' in q:
                # The vocabulary/presence preflight: complete, nothing legacy.
                return {"head": {"vars": ["probe"]},
                        "results": {"bindings": [{"probe": term("complete")}]}, "truncated": False}
            rows = []
            if exercise and q.startswith("SELECT ?s ") and ON + "status" in q and "GRAPH <" + RG + ">" in q:
                rows = [{"s": term(RS, "uri")}]
            elif "<" + RS + ">" in q and "?p" in q and "?o" in q and "GRAPH <" + RG + ">" in q:
                rows = [{"s": term(RS, "uri"), "p": term(p, "uri"), "o": o} for p, o in facts(tx)]
                if q.startswith("SELECT ?g "):
                    for row in rows:
                        row["g"] = term("0")
            return {"head": {"vars": list(rows[0]) if rows else []},
                    "results": {"bindings": rows}, "truncated": False}

        def do_GET(self):
            path = urlsplit(self.path)
            requests.append(("GET", path.path, path.query))
            if path.path == "/version":
                self.reply({"routed_update_completion": {
                    "operation": "/update", "enabled": True,
                    "request_contract": "quipu.knot-completion/v2",
                    "status_contract": "quipu.update-completion/v1",
                    "status": "/update/status", "seal": "/update/seal"}})
                return
            if path.path == "/transactions":
                assert parse_qs(path.query) == {"qualified": ["true"], "limit": ["1"]}, path
                if mode == "legacy-shape":
                    self.reply({"count": 1, "transactions": [{"id": 1}]})
                    return
                if mode == "refused":
                    self.reply({"error": "synthetic-fixture-reader"}, 403)
                    return
                if mode == "truncated":
                    self.reply({"truncated": True, "next_cursor": []})
                    return
                if mode == "invalid-json":
                    self.send_response(200)
                    self.end_headers()
                    self.wfile.write(b"{")
                    return
                if mode == "malformed":
                    self.reply({"next_cursor": [{**OWNER, "local_tx": 1}, {"store_id": OWNER["store_id"]}]})
                    return
                owner = dict(OWNER)
                if mode == "stale-epoch":
                    owner["log_epoch"] = "fixture-epoch-retired"
                if mode == "foreign-owner":
                    owner["store_id"] = "fixture-other-owner"
                self.reply({"transactions": [], "next_cursor": [{**owner, "local_tx": 1}]})
                return
            self.reply({"status": "ok"})

        def do_POST(self):
            b = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            requests.append(("POST", self.path, b))
            if self.path == "/graph-sets/query":
                if b["graphs"] == ["urn:fixture:denied"]:
                    self.reply({"error": "composed read denied"}, 403)
                    return
                assert sorted(b["graphs"]) == sorted(READ_GRAPHS), b
                head = OWNER
                # Change the captured coordinate only after profile controls.
                if mode in BAD_PINS and any(
                    path == self.path and body["graphs"] == ["urn:fixture:denied"]
                    for _, path, body in requests
                ):
                    head = BAD_PINS[mode]
                self.reply(self.answer(b["query"], None), cut=routed_cut(30, head))
                return
            if self.path == "/query":
                tx = b["tx"]
                assert set(tx) == {"store_id", "log_epoch", "local_tx"}, tx
                assert {k: tx[k] for k in OWNER} == OWNER, tx
                # Single-owner historical read: an explicit dataset of this
                # owner's read graphs only, so quipu never adds ROOT.
                named = re.findall(r"FROM (?:NAMED )?<([^>]+)>", b["query"])
                assert named and set(named) <= set(READ_GRAPHS), b["query"]
                pinned.append(tx["local_tx"])
                if mode == "owner-unavailable":
                    self.reply({"error": "incomplete-read"}, 503)
                    return
                if mode == "pinned-400":
                    self.reply({"error": "historical read spans more than one owner"}, 400)
                    return
                answer = self.answer(b["query"], tx["local_tx"])
                if mode == "short-answer" and "results" in answer:
                    answer["truncated"] = True
                if mode == "before-move":
                    answer = {"boolean": False}
                self.reply(answer)
                return
            self.send_error(404)

    legacy_requests = []

    class Legacy(BaseHTTPRequestHandler):
        def log_message(self, *a):
            pass

        def do_GET(self):
            legacy_requests.append(self.path)
            self.send_error(500)

        do_POST = do_GET

    owner = ThreadingHTTPServer(("127.0.0.1", 0), Owner)
    legacy = ThreadingHTTPServer(("127.0.0.1", 0), Legacy)
    for srv in (owner, legacy):
        threading.Thread(target=srv.serve_forever, daemon=True).start()
    base = f"http://127.0.0.1:{owner.server_port}"
    with tempfile.TemporaryDirectory() as td:
        root = pathlib.Path(td)
        (root / "seeds").mkdir()
        token = root / "read-token"
        token.write_text("synthetic-fixture-reader\n")
        token.chmod(0o600)
        (root / "seeds/config.toml").write_text(
            f'[quipu]\ntoken_file = "{token}"\nread_token_file = "{token}"\n'
            'trusted_hosts = ["127.0.0.1"]\n')
        profile = root / "profile.json"
        profile.write_text(json.dumps({
            "base": base, "project": RG, **OWNER,
            "principal": "fixture-principal", "credential_id": "fixture-credential",
            "denied_control_graph": "urn:fixture:denied", "read_graphs": READ_GRAPHS}))
        profile.chmod(0o600)
        env = {k: v for k, v in os.environ.items()
               if not k.startswith(("SEEDS_", "QUIPU_"))}
        env.update(HOME=td, XDG_CONFIG_HOME=td, QUIPU_AGENT="history-wire-fixture",
                   SEEDS_AGENT_NAME="history-wire-fixture",
                   SEEDS_GRAPH_SET_PROFILE=str(profile),
                   SEEDS_LEGACY_QUIPU_URL=f"http://127.0.0.1:{legacy.server_port}",
                   SEEDS_LEGACY_GRAPH=G)
        binary = pathlib.Path(os.environ.get("HISTORY_SD", "target/debug/sd")).resolve()
        if not profile_selected:
            env.pop("SEEDS_GRAPH_SET_PROFILE")

        def invoke(fault, command, as_json=True):
            nonlocal mode
            mode = fault
            requests.clear()
            pinned.clear()
            proc = subprocess.run(
                [str(binary), "--quipu", base, "--graph", RG, *(["--json"] if as_json else []), *command],
                env=env, capture_output=True, text=True, timeout=60)
            assert not legacy_requests, (mode, legacy_requests)
            if not as_json:
                assert proc.stdout == "", proc
            out = json.loads(proc.stdout) if proc.stdout.strip() else {}
            return {"mode": mode, "exit": proc.returncode, "out": out, "stderr": proc.stderr,
                    "pinned": pinned.copy(), "requests": requests.copy()}

        try:
            if exercise:
                return exercise(invoke, profile_selected)
            return invoke(mode, args)
        finally:
            owner.shutdown()
            legacy.shutdown()


BAD_PINS = {
    "wrong-store": {**OWNER, "store_id": "fixture-other-owner"},
    "wrong-epoch": {**OWNER, "log_epoch": "fixture-epoch-retired"},
    "both": {"store_id": "fixture-other-owner", "log_epoch": "fixture-epoch-retired"},
}


def check_owner_errors(invoke, selected):
    cases = {
        "stale-epoch": ("owner_epoch_stale", "stale owner epoch in qualified log"),
        "foreign-owner": ("owner_absent", "store absent from qualified log: wrong owner or owner not attached"),
        "legacy-shape": ("owner_log_missing", "server does not serve owner-qualified history"),
        "truncated": ("owner_log_incomplete", "incomplete qualified log"),
        "invalid-json": ("owner_log_malformed", "qualified log JSON"),
        "malformed": ("owner_log_malformed", "qualified log JSON"),
        "refused": ("owner_log_refused", "authenticated request refused"),
    }
    if selected:
        cases["wrong-store"] = cases["both"] = ("owner_store_mismatch", "store_id differs from selected profile")
        cases["wrong-epoch"] = ("owner_epoch_mismatch", "log_epoch differs from selected profile")
    good = {**OWNER, "local_tx": 10}
    for verb in [["list"], ["show", "sd-routed"]]:
        for fault, (code, reason) in cases.items():
            for capture in (False, True):
                pin = "owner-head" if capture else json.dumps({**good, **BAD_PINS.get(fault, {})})
                for as_json in (False, True):
                    r = invoke(fault, [*verb, "--at", pin], as_json)
                    msg = f"graph-set mode: {reason}; no legacy fallback"
                    assert r["exit"] == 5 and not r["pinned"], r
                    assert r["stderr"].strip() == "sd: " + msg, r
                    if as_json:
                        error = r["out"]["error"]
                        assert error["code"] == "REFUSED" and error["message"] == msg, r
                        assert error["details"]["code"] == code, r
                        if fault == "refused":
                            assert error["details"]["http_status"] == 403, r
                        for secret in ("fixture-other-owner", "fixture-epoch-retired", "synthetic-fixture-reader"):
                            assert secret not in json.dumps(r["out"]), r
                    paths = [path for _, path, _ in r["requests"]]
                    expected = ["/health"]
                    if selected:
                        expected += ["/version", "/graph-sets/query", "/graph-sets/query"]
                    if capture:
                        expected.append("/graph-sets/query")
                    if fault not in BAD_PINS:
                        expected.append("/transactions")
                    assert paths == expected, r
                restored = invoke("admitted", [*verb, "--at", json.dumps(good)])
                assert restored["exit"] == 0 and restored["out"]["at"] == good, restored
                data = restored["out"]["data"]
                rows = data["issues"] if verb == ["list"] else data
                assert [(row["id"], row["title"]) for row in rows] == [("sd-routed", "version 1")], restored
                assert set(restored["pinned"]) == {10}, restored


for selected in (True, False):
    run_routed("admitted", profile_selected=selected, exercise=check_owner_errors)


for failure in ("owner-unavailable", "before-move", "short-answer", "pinned-400"):
    result = run_routed(failure, ["list", "--at", json.dumps({**OWNER, "local_tx": 10})])
    assert result["exit"] != 0 and "data" not in result["out"], result
    assert set(result["pinned"]) == {10}, result


routed = {m: run_routed(m) for m in
          ["admitted", "legacy-shape", "stale-epoch", "foreign-owner", "pinned-400", "precutover"]}
r = routed["admitted"]
assert r["exit"] == 0, r
versions = r["out"]["versions"]
assert [v["revision"] for v in versions] == [1, 2, 3], versions
assert [v["title"] for v in versions] == ["version 1", "version 2", "version 3"], versions
assert [v["tx"] for v in versions] == [10, 20, 30], versions
assert r["out"]["owner"] == OWNER, r["out"]
assert r["pinned"] and max(r["pinned"]) <= 30, r["pinned"]
for mode in ["legacy-shape", "stale-epoch", "foreign-owner"]:
    r = routed[mode]
    assert r["exit"] == 2, r
    details = r["out"]["error"]["details"]
    assert details["code"] == "history_unsupported_routed", r
    assert details["capability"], r
    assert details["legacy_command"].endswith("history -- sd-routed"), r
    assert "versions" not in r["out"] and not r["pinned"], r
r = routed["pinned-400"]
assert r["exit"] == 2, r
details = r["out"]["error"]["details"]
assert details["code"] == "history_owner_refused" and details["http_status"] == 400, r
assert details["pin"]["store_id"] == OWNER["store_id"], r
assert "spans more than one owner" in details["refusal"], r
assert "versions" not in r["out"], r
r = routed["precutover"]
assert r["exit"] == 2, r
details = r["out"]["error"]["details"]
assert details["code"] == "history_precutover_routed", r
assert details["earliest_routed_revision"] == 4, r
assert details["legacy_command"].endswith("history -- sd-routed"), r
assert "versions" not in r["out"], r
print(json.dumps({m: {"exit": r["exit"], "pinned": len(r["pinned"]),
                      "code": (r["out"].get("error") or {}).get("details", {}).get("code")}
                  for m, r in routed.items()}))
print("PASS: routed owner-qualified history: admitted parity, three admission refusals, pinned 400, pre-cutover")

results = [
    run_fixture(mode, size)
    for mode in ["refused", "versions", "gapped", "truncated", "missing", "recreated", "bad-feed", "wide-feed", "feed-error", "empty-feed", "truncated-feed", "oversized-feed", "future"]
    for size in [1, 101]
]

# The new exception is an exact bounded control query, not permission for a
# general projection, foreign graph, larger limit or whole-board fallback.
for result in results:
    assert bounded_preflight(result["requests"][0]["query"]), result
sample = results[0]["requests"][0]["query"]
for widened in [sample.replace(G,"urn:foreign:project"),
                sample.replace("LIMIT 1","LIMIT 2",1),
                sample.replace("LIMIT 5",""),
                sample + " UNION { ?s ?p ?o }"]:
    assert not bounded_preflight(widened), widened

print(
    json.dumps(
        [
            {k: v for k, v in r.items() if k not in ("requests", "stdout", "stderr")}
            for r in results
        ]
    )
)
for mode in ["refused", "versions", "gapped", "truncated", "missing", "recreated", "bad-feed", "wide-feed", "feed-error", "empty-feed", "truncated-feed", "oversized-feed", "future"]:
    pair = [r for r in results if r["mode"] == mode]
    assert pair[0]["queries"] == pair[1]["queries"], pair
    assert pair[0]["metadata_requests"] == pair[1]["metadata_requests"], pair
    assert pair[0]["metadata_requests"] <= 64, pair
    assert pair[0]["response_bytes"] == pair[1]["response_bytes"], pair
    for r in pair:
        if mode != "future":
            assert all(
                "COUNT(" not in b["query"]
                and (bounded_preflight(b["query"]) or "ASK" in b["query"] or "<" + S + ">" in b["query"])
                for b in r["requests"]
            ), r
        if mode in ("versions", "gapped"):
            assert r["exit"] == 0, r
            versions = json.loads(r["stdout"])["versions"]
            assert [v["tx"] for v in versions] == [10, 20, 30], versions
            assert [v["revision"] for v in versions] == [1, 2, 3], versions
        else:
            assert r["exit"] != 0, r
            if mode == "future":
                assert "existing committed source transaction" in r["stderr"], r
                assert r["metadata_requests"] == 0, r
            if mode == "refused":
                assert "as_of_tx" in r["stderr"], r
            if mode == "truncated":
                assert "truncated" in r["stderr"], r
            if mode == "recreated":
                assert "continuous version coverage" in r["stderr"], r
                assert "error" in json.loads(r["stdout"]), r
                assert "versions" not in json.loads(r["stdout"]), r
print(
    "PASS: exact historical versions, unrelated growth invariance, refusal/truncation/missing and every request scoped"
)
