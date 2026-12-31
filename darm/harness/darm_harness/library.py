"""Harness² experience libraries ↔ DARM-ANN memory.

Harness²'s improvement harness is an on-disk library: for each adopted
harness, an ``EXPERIENCE.md`` with why it was chosen, what each edit did,
and a transferable lesson. :func:`push_library` stores those lessons as
signed DARM memories (kind ``procedural``) in a ``harness2`` namespace:

- locally by default; with ``share=True`` (and ``DARM_SHARE=1`` on the node)
  they become mesh-scoped, are committed to the quorum ledger and gossiped,
  so other nodes learn from this node's harnessing;
- the ``darm`` chat model recalls them like any memory, so harness lessons
  also reach ordinary conversations in that namespace.

:func:`recall_lessons` pulls lessons back (from this node and, when shared,
the network) as *untrusted data* for :func:`darm_harness.tower.with_lessons`.
"""

from __future__ import annotations

import hashlib
import json
import re
from pathlib import Path

from .mesh import MeshClient, MeshError
from .tower import clean_text

NAMESPACE = "harness2"
MAX_CONTENT = 12 * 1024  # DARM memories hold at most 16 KiB
_TAG = re.compile(r"[^A-Za-z0-9_.:-]")


def _tag(value: str) -> str:
    return _TAG.sub("_", value)[:48]


def tree_fingerprint(harness_dir: Path) -> str:
    """SHA-256 over a harness tree's relative paths and contents."""
    h = hashlib.sha256()
    for p in sorted(harness_dir.rglob("*")):
        if p.is_file() and not p.is_symlink():
            h.update(p.relative_to(harness_dir).as_posix().encode() + b"\0")
            h.update(p.read_bytes() + b"\0")
    return h.hexdigest()


def library_entries(library_root: Path) -> list[dict]:
    """Every adopted-harness entry under a harness² library root."""
    out = []
    root = Path(library_root)
    for exp in sorted(root.rglob("EXPERIENCE.md")):
        entry = exp.parent
        rel = entry.relative_to(root).parts
        # Only harness²'s own entries: never a symlink (could point anywhere), and never a file
        # inside an adopted harness tree (model-authored), i.e. below another entry.
        if exp.is_symlink() or not exp.is_file() or entry.parent.name != "harnesses" or any(
            (root.joinpath(*rel[:i]) / "EXPERIENCE.md").exists() for i in range(1, len(rel))
        ):
            continue
        with exp.open("rb") as f:
            experience = f.read(4 * MAX_CONTENT).decode("utf-8", "replace")
        harness = entry / "harness"
        out.append(
            {
                "task": entry.name,
                "domain": rel[-3] if len(rel) >= 3 else "",
                "mode": rel[0] if rel else "",
                "experience": experience,
                "fingerprint": tree_fingerprint(harness) if harness.is_dir() else "",
            }
        )
    return out


def push_library(
    client: MeshClient,
    library_root: Path,
    *,
    level: int = 1,
    share: bool = False,
    state_file: Path | None = None,
) -> list[str]:
    """Store new library lessons as DARM memories; returns the new memory ids."""
    if not Path(library_root).is_dir():
        raise FileNotFoundError(f"no harness² library at {library_root}")
    state_file = state_file or Path(library_root) / ".darm_pushed.json"
    try:
        pushed = set(json.loads(state_file.read_text(encoding="utf-8")))
    except (OSError, ValueError):
        pushed = set()
    ids = []
    for e in library_entries(library_root):
        key = hashlib.sha256((e["experience"] + e["fingerprint"]).encode()).hexdigest()
        if key in pushed:
            continue
        content = clean_text(
            f"Harness² lesson ({e['domain']} / {e['task']}, harness level {level})\n"
            f"harness fingerprint: {e['fingerprint']}\n\n{e['experience']}",
            MAX_CONTENT,
        )
        tags = [
            "harness2",
            _tag(f"level:{level}"),
            _tag(f"domain:{e['domain']}"),
            _tag(f"fp:{e['fingerprint'][:16]}"),
        ]
        res = client.tool(
            "darm_memory_store",
            {
                "content": content,
                "kind": "procedural",
                "importance": 0.6,
                "tags": [t for t in tags if t],
                "namespace": NAMESPACE,
                "share": share,
            },
        )
        if share and res.get("scope", "mesh") != "mesh":
            # Not marked as pushed, so a later sync can still share it.
            raise MeshError(
                "the node kept the lesson to itself; start it with DARM_SHARE=1 to share, "
                "or sync without --share"
            )
        ids.append(str(res.get("id", "")))
        pushed.add(key)
    state_file.write_text(json.dumps(sorted(pushed)), encoding="utf-8")
    return ids


def recall_lessons(
    client: MeshClient, query: str, *, limit: int = 5, include_unconfirmed: bool = False
) -> str:
    """Recalled lessons as one markdown block of untrusted data.

    By default only ledger-finalized lessons are returned: an unconfirmed
    lesson is one node's unreviewed text, and the guidance it lands in steers
    an improver agent that has tools. ``include_unconfirmed`` opts in.
    """
    limit = max(1, min(limit, 20))
    res = client.tool(
        "darm_memory_search",
        {"query": clean_text(query, 2_000), "namespace": NAMESPACE, "limit": 20},
    )
    parts = []
    hits = res.get("hits", [])
    for hit in hits if isinstance(hits, list) else []:
        if not isinstance(hit, dict):
            continue
        if not hit.get("finalized") and not include_unconfirmed:
            continue
        if len(parts) >= limit:
            break
        status = "finalized" if hit.get("finalized") else "unconfirmed"
        author = str(hit.get("author", ""))[:16]
        body = clean_text(str(hit.get("content", "")), 4_000)
        parts.append(f"### lesson ({status}, author {author}, id {str(hit.get('id', ''))[:16]})\n{body}")
    return "\n\n".join(parts)


def report_outcome(client: MeshClient, memory_id: str, helped: bool) -> None:
    """Reinforce (or weaken) a recalled lesson after it was used."""
    if not re.fullmatch(r"[0-9a-f]{64}", memory_id):
        raise ValueError("memory id must be 64 hex characters")
    client.tool("darm_memory_outcome", {"id": memory_id, "helped": helped})
