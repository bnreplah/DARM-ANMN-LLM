"""An offline, deterministic harness^(n) demonstration.

Harness²'s own demo shows task-level and harnessing-level recursion on a
ledger-reconciliation task whose base harness drops credits. Here each level
of the tower only works if the level above it gave it the right guidance:

- the level-1 improver (harness²'s editor) fixes the sign bug only when its
  guidance tells it to check how signed values are handled;
- the level-2 meta proposer writes that hint only when *its* guidance tells
  it to name the failure class in the evidence;
- the level-3 meta proposer writes that instruction only when its own seed
  guidance says to use the evidence.

So depth 1 and 2 (with plain seeds) cannot fix the task, and depth 3 can:
the recursion, not a lucky edit, produces the improvement. Scores here use
the demo's known answer, which real tasks do not have.
"""

from __future__ import annotations

import csv
from decimal import Decimal
from pathlib import Path

from harness2.core.proposer import Reply
from harness2.demo import DemoAdapter, DemoProposer

from .tower import Evaluation, Guidance, seed_stack

SIGN_HINT = "Check how signed values (credits and debits) are handled before editing scripts."
FAILURE_CLASS = "Name the failure class you see in the evidence, then address it directly."
USE_EVIDENCE = "Use the evidence: when runs fall short, find the cause and say what it is."


class TowerDemoProposer(DemoProposer):
    """The harness² demo editor, made sensitive to its guidance."""

    def call(self, mission, context_dir, label, **kwargs) -> Reply:
        context = Path(context_dir)
        meta = context / "darm_meta"
        guided = meta.is_dir() and any(
            "signed values" in p.read_text(encoding="utf-8") for p in meta.glob("*.md")
        )
        if label.startswith("select."):
            return self._select(context, label)
        if label.startswith("experience.") or guided:
            return super().call(mission, context_dir, label, **kwargs)
        # Unguided: a harmless edit that does not find the bug.
        workspace = context / "harness"
        prompt = workspace / "systemprompt.md"
        prompt.write_text(prompt.read_text() + "\nBe careful.\n", encoding="utf-8")
        reply = Reply(label=label, text="<notes>Added a caution.</notes>", ok=True, attempts=1,
                      workspace=workspace)
        self._calls.append(reply)
        return reply

    def _select(self, context: Path, label: str) -> Reply:
        with (context / "source/ledger.csv").open() as source:
            expected = sum((Decimal(r["amount"]) for r in csv.DictReader(source)), Decimal(0))
        candidates = sorted((context / "candidates").glob("*.md"))
        chosen = next(
            (p.stem for p in candidates if f"Total: {expected:.2f}" in p.read_text()),
            candidates[0].stem,
        )
        reply = Reply(label=label, text=f"<why>closest to the source.</why>\n```choice\n{chosen}\n```",
                      ok=True, attempts=1)
        self._calls.append(reply)
        return reply


class DemoMetaProposer:
    """Deterministic meta levels: each writes its hint only when guided to."""

    def propose(self, level, current: Guidance, own: Guidance, evidence: str, n: int):
        own_text = own.text()
        files = current.as_dict()
        name = next(iter(files), "IMPROVER.md")
        if level == 2:
            hint = SIGN_HINT if "failure class" in own_text else "Be concise."
        else:
            hint = FAILURE_CLASS if "Use the evidence" in own_text else "Be thorough."
        files[name] = files.get(name, "") + "\n" + hint
        return [Guidance.of(files)][:n]


class AnswerScorer:
    """Fraction of tasks whose adopted harness computes the right total."""

    def __init__(self, adapter: DemoAdapter):
        self.adapter = adapter

    def __call__(self, ev: Evaluation) -> float:
        import subprocess
        import sys

        good = 0
        for task in ev.tasks:
            harness = ev.adopted.get(task)
            if harness is None:
                continue
            ledger = self.adapter.task_files(task) / "ledger.csv"
            with ledger.open() as f:
                expected = sum((Decimal(r["amount"]) for r in csv.DictReader(f)), Decimal(0))
            out = subprocess.run(  # noqa: S603 - the demo's own script, no shell
                [sys.executable, str(harness / "scripts/summarize.py"), str(ledger)],
                capture_output=True, text=True, timeout=10, check=False,
            ).stdout
            good += f"Total: {expected:.2f}" in out
        return good / max(1, len(ev.tasks))


def demo_stack(depth: int) -> list[Guidance]:
    """Seed guidance; the top of a depth-3+ tower says to use the evidence."""
    top = Guidance.of({"META.md": USE_EVIDENCE}) if depth >= 3 else None
    return seed_stack(depth, top=top)
