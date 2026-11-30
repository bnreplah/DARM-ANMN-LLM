import json

from fakenode import FakeNode
from harness2.cli.demo import main as h2demo

from darm_harness.cli import main
from darm_harness.library import NAMESPACE, push_library, recall_lessons
from darm_harness.mesh import MeshClient
from darm_harness.probes import attest_rollouts, rollout_dirs


def _demo(tmp_path):
    assert h2demo(["--output", str(tmp_path / "demo"), "--k", "1", "--mode", "parallel"]) == 0
    return tmp_path / "demo"


def test_library_lessons_round_trip_through_darm_memory(tmp_path):
    demo = _demo(tmp_path)
    with FakeNode() as node:
        client = MeshClient(node.url)
        ids = push_library(client, demo / "library")
        assert ids and all(len(i) == 64 for i in ids)
        assert push_library(client, demo / "library") == [], "already pushed"
        stored = node.memories[0]
        assert stored["namespace"] == NAMESPACE and stored["kind"] == "procedural"
        assert not stored["share"], "local unless asked"
        assert len(stored["content"].encode()) <= 12 * 1024
        assert all(len(t) <= 48 for t in stored["tags"])
        text = recall_lessons(client, "ledger credits")
        assert "unconfirmed" in text and "Harness² lesson" in text


def test_rollouts_are_attested_on_the_ledger(tmp_path):
    demo = _demo(tmp_path)
    runs = rollout_dirs(demo / "executions")
    assert runs
    with FakeNode() as node:
        att = attest_rollouts(MeshClient(node.url), demo / "executions")
        plan = next(b for p, b in node.calls if p.endswith("darm_compute_plan"))
        assert plan["workload"] == "harnessing" and plan["sync_class"] == "tight"
        assert att.committed and len(att.local_receipts) == len(runs)
        assert node.ledger


def test_cli_end_to_end(tmp_path, capsys):
    demo = _demo(tmp_path)
    capsys.readouterr()  # drop the demo's own progress output
    with FakeNode() as node:
        assert main(["--mesh", node.url, "roles"]) == 0
        roles = json.loads(capsys.readouterr().out)
        assert roles["independent_judge"]
        assert main(["--mesh", node.url, "env"]) == 0
        assert "HARNESS2_SOLVER_MODEL=mesh/darm" in capsys.readouterr().out
        cfg = tmp_path / "opencode.json"
        assert main(["--mesh", node.url, "opencode-config", "--out", str(cfg)]) == 0
        try:
            main(["--mesh", node.url, "opencode-config", "--out", str(cfg)])
            raise AssertionError("must refuse to overwrite")
        except SystemExit:
            pass
        assert main(["--mesh", node.url, "sync", "--library", str(demo / "library")]) == 0
        assert main(["--mesh", node.url, "attest", "--executions", str(demo / "executions")]) == 0
    assert main(["--mesh", "http://remote.example", "roles"]) == 2
