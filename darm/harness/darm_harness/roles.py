"""Spread harness² roles across the mesh's models.

Harness² has distinct roles: the **solver** executes tasks, the **improver**
proposes harness edits, the **selector** picks among candidates, the
**judge** scores deliverables, and (here) the **meta** role refines improver
guidance one level up (:mod:`darm_harness.tower`).

DARM-ANN Paper 2 shows that agreement between validators that share a model
is weak evidence: their errors are correlated. The same holds when a model
judges its own work. So the assignment puts the judge, and where possible
the selector, on a *different* model from the solver and the improver, and
reports whether it managed to (``independent_judge``). That compares names:
a ``darm`` solver may route a turn to any model, the judge included.

The solver prefers the ``darm`` virtual model: it recalls relevant memories
(including harness lessons stored by :mod:`darm_harness.library`) and routes
each turn across the mesh by pheromone trails and pooled compute.
"""

from __future__ import annotations

import shlex
from dataclasses import asdict, dataclass

from .mesh import MODEL_ID, MeshError

PROVIDER = "mesh"
DARM_MODEL = "darm"
# Names that stand for "whichever model fits", not for one model.
VIRTUAL_MODELS = frozenset({DARM_MODEL, "mesh"})


@dataclass(frozen=True)
class Roles:
    solver: str
    improver: str
    selector: str
    judge: str
    meta: str

    @property
    def independent_judge(self) -> bool:
        return self.judge not in (self.solver, self.improver)

    def to_dict(self) -> dict:
        return {**asdict(self), "independent_judge": self.independent_judge}


def assign_roles(models: list[str], *, prefer_darm: bool = True) -> Roles:
    """Deterministic, diversity-first assignment over the models a mesh serves."""
    pool = sorted({m for m in models if isinstance(m, str) and MODEL_ID.match(m)})
    if not pool:
        raise MeshError("the mesh serves no models; start one with: mesh-llm serve --model <model>")
    concrete = [m for m in pool if m not in VIRTUAL_MODELS] or pool
    solver = DARM_MODEL if prefer_darm and DARM_MODEL in pool else concrete[0]

    def pick(*avoid: str) -> str:
        for m in concrete:
            if m not in avoid:
                return m
        return concrete[0]

    improver = pick(solver)
    judge = pick(solver, improver)
    if judge in (solver, improver) and solver in concrete and len(concrete) == 2:
        # Two models: let the solver improve its own harness so the judge can be independent.
        improver, judge = solver, pick(solver)
    selector = pick(solver, improver, judge) if len(concrete) > 2 else judge
    meta = pick(solver, judge) if improver == judge else improver
    return Roles(solver=solver, improver=improver, selector=selector, judge=judge, meta=meta)


def opencode_provider(base_url: str, models: list[str]) -> dict:
    """An OpenCode config fragment exposing the mesh as an OpenAI-compatible provider.

    Harness²'s OpenCode executor and improver then address models as
    ``mesh/<model>``. Merge it into ``opencode.json`` (or the harness's
    workspace config); no API key is involved for a loopback node.
    """
    ids = sorted({m for m in models if MODEL_ID.match(m)})
    return {
        "$schema": "https://opencode.ai/config.json",
        "provider": {
            PROVIDER: {
                "npm": "@ai-sdk/openai-compatible",
                "name": "DARM-ANN-LLM mesh",
                "options": {"baseURL": base_url.rstrip("/") + "/v1"},
                "models": {m: {"name": m} for m in ids},
            }
        },
    }


def harness2_env(roles: Roles, base_url: str) -> dict[str, str]:
    """``HARNESS2_*`` settings that point every harness² role at the mesh."""
    v1 = base_url.rstrip("/") + "/v1"
    return {
        "HARNESS2_SOLVER_MODEL": f"{PROVIDER}/{roles.solver}",
        "HARNESS2_IMPROVER_MODEL": f"{PROVIDER}/{roles.improver}",
        "HARNESS2_JUDGE_MODEL": roles.judge,
        "HARNESS2_JUDGE_BASE_URL": v1,
        "HARNESS2_CODEX_MODEL": roles.solver,
        "HARNESS2_CODEX_BASE_URL": v1,
    }


def shell_exports(env: dict[str, str]) -> str:
    """Render settings as ``export`` lines that are safe to ``eval``."""
    return "\n".join(f"export {k}={shlex.quote(v)}" for k, v in sorted(env.items()))
