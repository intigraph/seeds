"""Synthetic integration test. Put Quipu's docs/probes/seeds-routed-lab on PYTHONPATH."""
import hashlib
import json
from pathlib import Path
import shutil
import sys
import tempfile

from probe import Lab, Witness, prepare


class HistoricalLab(Lab):
    def qp(self, *args):
        # Give the owner a real transaction before the project has any facts.
        if args[:2] == ("db", "respace"):
            data = self.root / "before.nt"
            data.write_text('<urn:example:x> <urn:example:p> "earlier" .\n')
            super().qp(
                "ingest", data, "--graph", self.graph + "#seeds-provenance",
                "--timestamp", "2026-01-01T00:00:00Z", "--declare-count", "1",
                "--declare-sha256", hashlib.sha256(data.read_bytes()).hexdigest(),
                "--db", args[args.index("--db") + 1],
            )
        return super().qp(*args)


def exercise(lab, legacy, routed):
    lab.run(["git", "init", "-q"])
    create = ("create", "Original", "--workflow-run", "urn:lab:run",
              "--step", "control", "--visit", "1")
    original = json.loads(lab.sd(legacy, *create).stdout)
    item = original["id"]
    assert json.loads(lab.sd(routed, *create).stdout)["id"] == item
    # The lab grants central reads to its synthetic reader. Explicit graph-set
    # controls also require that reader in the separate graph-set registry.
    owners = lab.root / "owners"
    shutil.copyfile(owners / "crew.json", owners / "registry.json")
    profile = lab.root / "history-profile.json"
    profile.chmod(0o600)
    owner = json.loads(profile.read_text())
    commands = [
        ["show", item], ["list"], ["ready"], ["blocked"], ["search", "Original"],
        ["count"], ["stats"], ["graph", item], ["changelog"], ["lint"],
        ["orphans"], ["stale"], ["epic", "status"], ["dep", "list", item],
        ["comments", "list", item], ["label", "list", item], ["label", "list-all"],
        ["spec-state", item], ["epic", "close-eligible", "--dry-run"],
    ]
    failures = []

    def read(args, pin, success=True):
        result = lab.sd(routed, *args, "--at", pin, check=False)
        if (result.returncode == 0) != success:
            failures.append((args, pin, result.stdout[:240], result.stderr[:240]))
            return None
        if success:
            return json.loads(result.stdout)
        if pin == "1":
            assert "owner-head" in result.stdout + result.stderr, result

    def select(profile_mode):
        if profile_mode:
            lab.env["SEEDS_GRAPH_SET_PROFILE"] = str(profile)
        else:
            lab.env.pop("SEEDS_GRAPH_SET_PROFILE", None)

    head = read(["list"], "owner-head")
    assert head and head["data"]["issues"][0]["title"] == "Original", failures
    pin = head["at"]
    assert pin["local_tx"] > 1
    assert all(pin[k] == owner[k] for k in ("store_id", "log_epoch"))
    for url in legacy, routed:
        lab.sd(url, "update", item, "--title", "Changed", "--if-revision", "1")
    for args in commands[:2]:
        old = lab.sd(legacy, *args, "--at", str(original["tx"]))
        data = json.loads(old.stdout)
        assert (data["issues"] if args[0] == "list" else data)[0]["title"] == "Original"
    config = lab.root / "config/seeds"
    shutil.copyfile(config / "read-token", config / "token")
    for profile_mode in False, True:
        if profile_mode:
            shutil.copyfile(owners / "crew.json", owners / "registry.json")
        else:
            (owners / "registry.json").write_text(json.dumps({"version": 1, "credentials": []}))
        select(profile_mode)
        if profile_mode:
            latest = read(["list"], "owner-head")
            assert latest and latest["data"]["issues"][0]["title"] == "Changed", failures
        for args in commands:
            value = read(args, json.dumps(pin))
            if value is not None:
                assert value["at"] == pin
                if args[0] in ("list", "show", "ready", "search"):
                    data = value["data"]
                    assert (data["issues"] if isinstance(data, dict) else data)[0]["title"] == "Original", value
        for bad in ("1", json.dumps(dict(pin, local_tx=1)),
                    json.dumps(dict(pin, local_tx=pin["local_tx"] + 100)),
                    json.dumps(dict(pin, store_id="wrong")),
                    json.dumps(dict(pin, log_epoch="retired"))):
            read(["list"], bad, False)
    # Only the disposable lab owns this file. Neither mode may return the
    # empty project still present on the central server.
    (owners / "seeds.db").rename(owners / "unavailable.db")
    for mode in False, True:
        select(mode)
        for args in commands[:2]:
            read(args, json.dumps(pin), False)
    assert not failures, failures


with tempfile.TemporaryDirectory(dir=Path.cwd()) as tmp:
    root = Path(tmp)
    lab = HistoricalLab(root, Path(shutil.which("quipu")).parent, root / "results.json",
              Path(sys.argv[1]).resolve())
    witness = Witness(root)
    try:
        exercise(lab, *prepare(lab, witness))
    finally:
        lab.close()
        witness.close()
