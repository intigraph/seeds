"""Run python3 tests/routed_parity.py <sd> with Quipu's docs/probes/seeds-routed-lab on PYTHONPATH."""
from datetime import datetime
import json
from pathlib import Path
import shutil
import sys
import tempfile

from probe import Lab, Witness, prepare


def logical(value):
    """Keep rows and ordering, normalize independent clocks and transaction numbers."""
    if isinstance(value, list):
        return [logical(v) for v in value]
    if isinstance(value, dict):
        return {k: logical(v) if k not in ("elapsed_ms", "tx") else type(v).__name__
                for k, v in value.items()}
    if isinstance(value, str) and value.endswith("Z") and "T" in value:
        try:
            datetime.fromisoformat(value)
            return "$TIME"
        except ValueError:
            pass
    return value


def exercise(lab, servers):
    lab.run(["git", "init", "-q"])
    profile = lab.root / "history-profile.json"
    profile.chmod(0o600)
    owner = json.loads(profile.read_text())
    reader = lab.root / "reader/seeds"
    reader.mkdir(parents=True)
    config = lab.root / "config/seeds/config.toml"
    lab.write(reader / "config.toml", config.read_text().replace("/token", "/read-token"))

    split = lab.root / "split/seeds"
    split.mkdir(parents=True)
    lab.write(split / "config.toml", config.read_text() + "owner_snapshots = true\n")
    split_env = dict(lab.env, XDG_CONFIG_HOME=str(split.parent))
    covered = set()

    def split_command(*args):
        return lab.run([lab.client, "--quipu", servers[1], "--graph", lab.graph,
                        "--actor", "lab", "--json", *args], env=split_env, check=False)

    def pair(*args, expected=0):
        covered.add(args[0])
        values = []
        for i, url in enumerate(servers):
            env = split_env if i else lab.env
            if i and args[0] == "history":
                env = dict(env, XDG_CONFIG_HOME=str(reader.parent),
                           SEEDS_GRAPH_SET_PROFILE=str(profile))
            directory = f"pendant-{i}"
            argv = [directory if arg == "PENDANT" else arg for arg in args]
            result = lab.run([lab.client, "--quipu", url, "--graph", lab.graph,
                              "--actor", "lab", "--json", *argv], env=env, check=False)
            assert result.returncode == expected, (args, i, result)
            text = result.stdout.replace(url, "$SERVER").replace(directory, "PENDANT")
            if args[0] in ("completions", "merge-driver"):
                values.append(text)
                continue
            value = json.loads(text)
            if args[0] == "export":
                assert value["artifact_origin"].pop("store_id")
                assert value["artifact_origin"].pop("tx_anchor") > 0
                assert value.pop("export_hash").startswith("sha256:")
            if args[0] == "history":
                if i:
                    identity = value.pop("owner")
                    assert identity == {k: owner[k] for k in ("store_id", "log_epoch")}
                    first = value["versions"][0]
                    pin = dict(identity, local_tx=first["tx"])
                    replay = split_command("show", args[1], "--at", json.dumps(pin))
                    assert replay.returncode == 0, replay
                    result = json.loads(replay.stdout)
                    assert result["at"] == pin and result["data"][0]["title"] == first["title"]
                txs = [v["tx"] for v in value["versions"]]
                assert len(txs) > 1 and txs == sorted(set(txs))
            if args[0] == "prime":
                assert value["live"]["status"] == "ok", value["live"]
            values.append(logical(value))
        assert values[0] == values[1], (args, values)
        print("PASS", *args[:2], flush=True)
        return values[0]

    def rows(url, graph, pattern):
        reply = lab.http(url, "/query", {"query": f"SELECT * WHERE {{ GRAPH <{graph}> {{ {pattern} }} }}"})
        body = reply["body"]
        assert reply["status"] == 200 and body["truncated"] is False, reply
        assert body["count"] == len(body["rows"])
        return body["rows"]

    send = ("msg", "send", "--to", "lab", "--key", "example", "hello")
    message = pair(*send)
    retry = pair(*send)
    assert message["written"] and retry == dict(message, written=False)
    mid, window = message["id"], message["window"]
    assert window.startswith(lab.graph + "/messages/")
    for url in servers:
        binding = rows(url, lab.graph + "/message-bindings",
                       f"<https://seeds.local/message/{mid}> <https://schema.org/isPartOf> ?window")
        assert binding == [{"window": window}]
        assert rows(url, window + "#seeds-provenance",
                    f"?write <https://seeds.local/ontology/wrote> <https://seeds.local/message/{mid}>")
    assert pair("msg", "list", "--to", "lab")[0]["id"] == mid
    pair("msg", "show", mid)
    pair("msg", "count", "--to", "lab")
    pair("msg", "inbox", "--to", "lab")
    pair("msg", "ack", mid, "--to", "lab", "--window", window)
    pair("msg", "read", mid)
    assert pair("msg", "count", "--to", "lab", "--unread")["count"] == 0

    def create(step):
        return pair("create", step, "--workflow-run", "urn:lab:run",
                    "--step", step, "--visit", "1")["id"]

    item = create("Original")
    assert pair("count")["count"] == 1
    for command in ("show @", "list", "ready", "search Original", "stats",
                    "blocked", "stale", "lint", "orphans", "graph @", "spec-state @",
                    "spec-events", "spec-changes", "changelog", "epic status",
                    "blockers migrate --dry-run", "info", "where", "doctor", "prime",
                    "version", "spec-query-definition", "schema issue", "config list",
                    "completions bash"):
        pair(*command.replace("@", item).split())
    contract = pair("capabilities")
    for command in ("query", "upgrade", "gate", "scheduler", "audit", "robot-docs"):
        pair(command, expected=21)
    for command in ("due-backfill", "init --prefix test", "sync --dry-run",
                    "cutover export --file out.jsonl"):
        pair(*command.split(), expected=2)
    for command in ("identity", "read-stream-query", "migrate-project", "read-stream --check --config missing",
                    "ask-settle --profile missing --request-file missing"):
        pair(*command.split(), expected=5)
    pair("key", "show", expected=6)
    pair("update", item, "--title", "Edited", "--if-revision", "1")
    pair("update", item, "--title", "Stale", "--if-revision", "1", expected=4)
    history = pair("history", item)
    assert [v["title"] for v in history["versions"]] == ["Original", "Edited"]
    for args in (("history", item), ("show", item, "--at", "1")):
        refused = split_command(*args)
        assert refused.returncode == 5 and json.loads(refused.stdout)["error"], refused
    blocker = create("Prerequisite")
    pair("dep", "add", item, blocker)
    assert pair("blocked")["issues"]
    pair("dep", "list", item)
    pair("dep", "remove", item, blocker)
    pair("delete", blocker)
    pair("label", "add", item, "tag")
    pair("label", "list", item)
    pair("comments", "add", item, "comment")
    pair("comments", "list", item)
    pair("defer", item)
    pair("undefer", item)
    pair("close", item, "--reason", "complete")
    lab.write(lab.root / "protect", {"items": []})
    moved = pair("archive", "--closed-before", "2099-01-01T00:00:00Z",
                 "--protect", "protect", "--execute", "--log", "moves")
    assert moved["moved_subjects"] == 2
    assert pair("show", item)[0]["archived"] == [item]
    assert pair("unarchive", item, "--execute")["restored_subjects"] == 2
    assert pair("show", item)[0]["comments"][0]["text"] == "comment"
    pair("reopen", item)
    pair("update", item, "--assignee", "lab")
    lab.write(lab.root / "spec", "Updated spec")
    pair("rescope", item, "--spec-file", "spec", "--quote", "request",
         "--summary", "changed", "--session", "example")
    assert pair("spec-events")["events"]
    pair("spec-receipt", item, "1")
    pair("spec-receipt-ack", item, "1", "--receipt", "delivered")
    pair("ack", item, "--version", "1")
    child = pair("q", "Other", "--parent", item)["id"]
    pair("dupes", "resolve", item, child, "--distinct")
    pair("haul", "create", "Test", item, child, "--for-harness", "codex",
         "--estimate-k", "2,2", expected=5)
    pair("export", "--to", "PENDANT")
    pair("import", "PENDANT")
    for name in ("base", "ours", "theirs"):
        lab.write(lab.root / name, "")
    pair("merge-driver", "base", "ours", "theirs")
    assert {c["name"].split()[0] for c in contract["commands"]} <= covered
    versions = []
    for url in servers:
        records = rows(url, lab.graph + "#seeds-provenance",
                       f"?write <https://seeds.local/ontology/wrote> <https://seeds.local/item/{item}> ; "
                       "<https://seeds.local/ontology/actor> ?actor ; "
                       "<https://seeds.local/ontology/version> ?version")
        versions.append(sorted((r["actor"], r["version"]) for r in records))
    assert ("lab", item + "@1") in versions[0] and versions[0] == versions[1]

    # The disposable owner file contains the project family only. The
    # binding, week and its write record must still be available without it.
    owners = lab.root / "owners"
    (owners / "seeds.db").rename(owners / "unavailable.db")
    # Even a message command must fail the board vocabulary check here.
    for args in (("count",), ("msg", "show", mid)):
        result = split_command(*args)
        assert result.returncode != 0 and json.loads(result.stdout)["error"], result
    for graph in (lab.graph + "/message-bindings", window, window + "#seeds-provenance"):
        assert rows(servers[1], graph, "?s ?p ?o")


with tempfile.TemporaryDirectory(dir=Path.cwd()) as tmp:
    root = Path(tmp)
    lab = Lab(root, Path(shutil.which("quipu")).parent, root / "results.json",
              Path(sys.argv[1]).resolve())
    witness = Witness(root)
    try:
        exercise(lab, prepare(lab, witness, owner_history=True))
    finally:
        lab.close()
        witness.close()
