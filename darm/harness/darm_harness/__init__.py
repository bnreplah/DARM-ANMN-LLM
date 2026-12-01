"""Harness² built into DARM-ANN-LLM.

Harness² (vendored at ``darm/harness2``) refines the *harness* around a model:
prompts, guardrails, memory, tools, subagents, skills, scripts and plugins.
This package embeds it in the DARM-ANN-LLM design:

- :mod:`darm_harness.mesh` talks to a node: the mesh's OpenAI-compatible API
  (every model in the mesh, including the memory-augmented ``darm`` model)
  and the DARM operations (memory, compute pool, ledger).
- :mod:`darm_harness.roles` spreads harness² roles (solver, improver,
  selector, judge, meta-improver) across *different* mesh models, so judging
  is not done by the model being judged (correlated error, DARM-ANN Paper 2).
- :mod:`darm_harness.tower` is harness^(n): level ℓ refines the harness of
  the improver at level ℓ−1, on top of harness²'s own two recursion levels,
  under hard budgets and a never-worse-than-incumbent rule.
- :mod:`darm_harness.library` keeps adopted harnesses and lessons in DARM
  memory, where other nodes and the ``darm`` chat model recall them.
- :mod:`darm_harness.probes` records rollouts as compute-pool jobs with signed
  receipts and a ledger ``ComputeCommit`` (proof of useful work).
"""

__version__ = "0.1.0"
