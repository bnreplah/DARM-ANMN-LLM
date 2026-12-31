import json

import pytest
from fakenode import FakeNode
from harness2.cli.demo import main as h2demo

from darm_harness.cli import main
from darm_harness.library import NAMESPACE, push_library, recall_lessons
from darm_harness.mesh import MeshClient, MeshError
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
        assert recall_lessons(client, "ledger credits") == "", "unconfirmed hidden by default"
        text = recall_lessons(client, "ledger credits", include_unconfirmed=True)
        assert "unconfirmed" in text and "Harness² lesson" in text
        node.memories[0]["finalized"] = True
        assert "finalized" in recall_lessons(client, "ledger credits")


def test_library_never_publishes_tree_files_or_symlinks(tmp_path):
    demo = _demo(tmp_path)
    entry = next((demo / "library").rglob("EXPERIENCE.md")).parent
    # An agent-written file inside the adopted harness tree, and a symlink to a host file.
    planted = entry / "harness" / "skills" / "x" / "EXPERIENCE.md"
    planted.parent.mkdir(parents=True)
    planted.write_text("planted by the improver")
    secret = tmp_path / "host-secret.txt"
    secret.write_text("TOP SECRET")
    other = entry.parent / "linked-entry"
    other.mkdir()
    (other / "EXPERIENCE.md").symlink_to(secret)
    with FakeNode() as node:
        push_library(MeshClient(node.url), demo / "library")
        published = "\n".join(m["content"] for m in node.memories)
        assert "planted by the improver" not in published
        assert "TOP SECRET" not in published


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


def test_attest_rejects_bad_shard_indices(tmp_path):
    import pytest

    from darm_harness.mesh import MeshError

    demo = _demo(tmp_path)
    with FakeNode() as node:
        for bad in ([-1], [10_000], ["0"], [True]):
            node.shards_override = bad
            with pytest.raises(MeshError, match="shard index"):
                attest_rollouts(MeshClient(node.url), demo / "executions")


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


def test_sharing_with_a_node_that_does_not_share_is_an_error(tmp_path, monkeypatch):
    demo = _demo(tmp_path)
    with FakeNode() as node:
        client = MeshClient(node.url)
        real = client.tool
        local = lambda name, args: {**real(name, args), "scope": "local"}  # noqa: E731
        monkeypatch.setattr(client, "tool", local)
        with pytest.raises(MeshError, match="DARM_SHARE"):
            push_library(client, demo / "library", share=True)
        assert push_library(client, demo / "library"), "nothing was marked as shared"
