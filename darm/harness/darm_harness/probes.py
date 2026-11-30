"""Harness² rollouts as compute-pool work, attested on the DARM ledger.

Every rollout harness² runs (base executions, candidate probes, finals) is
real work on some node's CPU or GPU. :func:`attest_rollouts` records it the
way DARM-ANN records any pooled work:

1. plan a ``harnessing`` job whose shard inputs are hashes of the rollout ids
   (``darm_compute_plan``);
2. each assigned worker signs a receipt over the hash of what its rollout
   produced (``darm_compute_receipt``);
3. the coordinator tallies receipts at the job's admission threshold and,
   when every shard is agreed, commits a ``ComputeCommit`` to the ledger
   (``darm_compute_tally``, proof of useful work).

Rollouts that already ran here are attested with ``sync_class="tight"`` so
every shard stays on this node. When other nodes re-run shards for
redundancy, any shard assigned elsewhere is returned as ``remote`` and the job
stays uncommitted until those receipts arrive. Automatic shard dispatch over
``darm.v1`` is on the DARM roadmap.
"""

from __future__ import annotations

import hashlib
import re
import time
from dataclasses import dataclass, field
from pathlib import Path

from .library import tree_fingerprint
from .mesh import MeshClient, MeshError

_HEX64 = re.compile(r"^[0-9a-f]{64}\Z")


def rollout_input(run_id: str) -> str:
    return hashlib.sha256(f"harness2-rollout|{run_id}".encode()).hexdigest()


def rollout_dirs(executions_root: Path) -> list[Path]:
    """Leaf execution directories (each holds one rollout's outputs)."""
    root = Path(executions_root)
    leaves = []
    for d in sorted(p for p in root.rglob("*") if p.is_dir()):
        if any(c.is_file() for c in d.iterdir()) and not any(c.is_dir() for c in d.iterdir()):
            leaves.append(d)
    return leaves


@dataclass
class Attestation:
    job: str
    shards: int
    local_receipts: list[dict] = field(default_factory=list)
    remote: list[dict] = field(default_factory=list)
    tally: dict | None = None

    @property
    def committed(self) -> bool:
        return bool(self.tally and self.tally.get("ledger_entry"))

    def to_dict(self) -> dict:
        return {
            "job": self.job,
            "shards": self.shards,
            "local_receipts": len(self.local_receipts),
            "remote_assignments": self.remote,
            "complete": bool(self.tally and self.tally.get("complete")),
            "ledger_entry": (self.tally or {}).get("ledger_entry"),
        }


def attest_rollouts(
    client: MeshClient,
    executions_root: Path,
    *,
    redundancy: int = 1,
    threshold: str | None = None,
    commit: bool = True,
    max_shards: int = 4096,
    sync_class: str = "tight",
) -> Attestation:
    """Attest rollouts that already ran on THIS node.

    ``sync_class="tight"`` (the Locality Doctrine's coordinator-only class)
    keeps every shard on this node, which is the only node that holds the
    outputs. Use another class only when other nodes really re-run shards.
    """
    runs = rollout_dirs(executions_root)[:max_shards]
    if not runs:
        raise MeshError(f"no rollouts under {executions_root}")
    ids = [p.relative_to(executions_root).as_posix() for p in runs]
    inputs = [rollout_input(i) for i in ids]
    args = {
        "workload": "harnessing",
        "inputs": inputs,
        "redundancy": int(redundancy),
        "sync_class": sync_class,
    }
    if threshold:
        args["threshold"] = threshold
    plan = client.tool("darm_compute_plan", args)
    job = str(plan.get("job", ""))
    if not _HEX64.match(job):
        raise MeshError("compute plan returned no job id")
    me = str(client.tool("darm_status", {}).get("node_id", ""))
    att = Attestation(job=job, shards=len(inputs))
    assignments = plan.get("assignments", [])
    if not isinstance(assignments, list):
        raise MeshError("compute plan returned no assignment list")
    for a in assignments:
        shard = a.get("shard") if isinstance(a, dict) else None
        if type(shard) is not int or not 0 <= shard < len(inputs):
            raise MeshError(f"compute plan returned an invalid shard index in {a!r:.200}")
        if str(a.get("worker")) != me:
            att.remote.append({"shard": shard, "run": ids[shard], "worker": a.get("worker"),
                               "mesh_peer": a.get("mesh_peer"), "device": a.get("device")})
            continue
        started = time.monotonic()
        output = tree_fingerprint(runs[shard])
        att.local_receipts.append(
            client.tool(
                "darm_compute_receipt",
                {
                    "job": job,
                    "shard": shard,
                    "input": inputs[shard],
                    "output": output,
                    "device": str(a.get("device", "cpu")),
                    "backend": str(a.get("backend", "cpu")),
                    "units": 1,
                    "elapsed_ms": max(1, int((time.monotonic() - started) * 1000)),
                },
            )
        )
    att.tally = client.tool(
        "darm_compute_tally",
        {"job": job, "receipts": att.local_receipts, "commit": bool(commit and not att.remote)},
    )
    return att
