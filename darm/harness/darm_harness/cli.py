"""``darm-harness``: Harness² on a DARM-ANN-LLM node.

  roles            which mesh model takes which harness² role
  env              HARNESS2_* settings pointing harness² at the mesh (eval-safe)
  opencode-config  an OpenCode provider config for the mesh's models
  demo             offline harness^(n) demonstration (no models, no network)
  tower            harness^(n) over a harness² benchmark, with mesh models
  sync             push a harness² experience library into DARM memory
  recall           pull harness lessons from DARM memory
  attest           record rollouts as a compute-pool job, committed on the ledger
"""

from __future__ import annotations

import argparse
import json
import os
import sys
from pathlib import Path

from .mesh import MeshClient, MeshError
from .roles import (
    VIRTUAL_MODELS,
    assign_roles,
    harness2_env,
    opencode_provider,
    shell_exports,
)
from .tower import (
    MAX_DEPTH,
    Budget,
    BudgetExceeded,
    Guidance,
    Tower,
    TowerConfig,
    seed_stack,
    with_lessons,
)


def _count(minimum: int):
    def parse(text: str) -> int:
        try:
            value = int(text)
        except ValueError:
            raise argparse.ArgumentTypeError(f"{text!r} is not an integer") from None
        if value < minimum:
            raise argparse.ArgumentTypeError(f"must be >= {minimum}, got {value}")
        return value

    return parse


def _client(args) -> MeshClient:
    return MeshClient.from_env(args.mesh)


def _json(obj) -> None:
    print(json.dumps(obj, indent=2, default=str))


def _write_new(path: Path, text: str, force: bool) -> None:
    if path.exists() and not force:
        raise SystemExit(f"{path} exists; pass --force to overwrite")
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")


def cmd_roles(args) -> int:
    roles = assign_roles(_client(args).models(), prefer_darm=not args.no_darm)
    _json(roles.to_dict())
    if not roles.independent_judge:
        print("warning: the judge shares a model with the solver or improver; serve another "
              "model on the mesh for independent judging", file=sys.stderr)
    elif roles.solver in VIRTUAL_MODELS:
        print(f"warning: {roles.solver} may answer with any model, also the judge; use --no-darm "
              "for a solver that is never its own judge", file=sys.stderr)
    return 0


def cmd_env(args) -> int:
    client = _client(args)
    env = harness2_env(assign_roles(client.models(), prefer_darm=not args.no_darm),
                       client.base_url)
    if args.opencode_config:
        env["OPENCODE_CONFIG"] = str(Path(args.opencode_config).resolve())
    print(shell_exports(env))
    return 0


def cmd_opencode(args) -> int:
    client = _client(args)
    cfg = opencode_provider(client.base_url, client.models())
    _write_new(Path(args.out), json.dumps(cfg, indent=2) + "\n", args.force)
    print(f"wrote {args.out}; use it with OPENCODE_CONFIG={args.out}")
    return 0


def _run_tower(tower: Tower, config: TowerConfig, stack: list[Guidance], out: Path) -> int:
    result = tower.run(config, stack)
    report = result.to_dict()
    (out / "tower.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    for lvl in report["levels"]:
        print(f"level {lvl['level']}: kept {lvl['chosen']} (score {lvl['score']:.3f}); "
              f"tried {lvl['candidates']}")
    print(f"harness^{result.depth}: best score {result.score:.3f} after "
          f"{result.evaluations} harness² run(s), {result.rollouts} rollout(s)"
          + (f"; stopped: {result.stopped}" if result.stopped else ""))
    print(f"report: {out / 'tower.json'}")
    return 0


def cmd_demo(args) -> int:
    from harness2.core.spec import ChannelSpec
    from harness2.demo import DemoAdapter

    from .demo import AnswerScorer, DemoMetaProposer, TowerDemoProposer, demo_stack

    out = Path(args.output).resolve()
    out.mkdir(parents=True, exist_ok=True)
    adapter = DemoAdapter(out / "bench")
    tower = Tower(
        adapter=adapter,
        improver=TowerDemoProposer(ChannelSpec("opencode", "local/deterministic")),
        meta=DemoMetaProposer(),
        scorer=AnswerScorer(adapter),
        work_dir=out / "tower",
        budget=Budget(max_runs=args.max_runs),
    )
    config = TowerConfig("accounting", adapter.tasks(), k=args.k, candidates_per_level=1)
    return _run_tower(tower, config, demo_stack(args.depth), out)


def cmd_tower(args) -> int:
    from harness2.cli._common import make_adapter
    from harness2.core.proposer import Proposer
    from harness2.preflight import require_ready

    from .library import recall_lessons
    from .meta import MeshMetaProposer

    client = _client(args)
    roles = assign_roles(client.models())
    for k, v in harness2_env(roles, client.base_url).items():
        os.environ.setdefault(k, v)
    adapter = make_adapter(args.bench, args.subset, args.substrate, None)
    require_ready(adapter, judge=False)
    tasks = [t for t in adapter.tasks(args.split) if adapter.domain_of(t) == args.domain]
    tasks = tasks[: args.max_tasks]
    if not tasks:
        raise SystemExit(f"no tasks in domain {args.domain!r}")
    out = Path(args.output).resolve()
    out.mkdir(parents=True, exist_ok=True)
    stack = seed_stack(args.depth)
    if args.recall:
        lessons = recall_lessons(client, f"{args.bench} {args.domain}",
                                 include_unconfirmed=args.include_unconfirmed)
        stack[0] = with_lessons(stack[0], lessons)
    tower = Tower(
        adapter=adapter,
        improver=Proposer(adapter.spec.channels["proposer"], audit_dir=out / "audit"),
        meta=MeshMetaProposer(client, roles.meta),
        work_dir=out / "tower",
        budget=Budget(max_runs=args.max_runs, max_rollouts=args.max_rollouts),
    )
    config = TowerConfig(args.domain, tasks, k=args.k, candidates_per_level=args.candidates)
    return _run_tower(tower, config, stack, out)


def cmd_sync(args) -> int:
    from .library import push_library

    ids = push_library(_client(args), Path(args.library), level=args.level, share=args.share)
    _json({"stored": len(ids), "ids": ids, "shared": args.share})
    return 0


def cmd_recall(args) -> int:
    from .library import recall_lessons

    text = recall_lessons(_client(args), args.query, limit=args.limit,
                          include_unconfirmed=args.include_unconfirmed)
    if args.out:
        _write_new(Path(args.out), text + "\n", args.force)
    else:
        print(text or "(no lessons)")
    return 0


def cmd_attest(args) -> int:
    from .probes import attest_rollouts

    att = attest_rollouts(_client(args), Path(args.executions), redundancy=args.redundancy,
                          commit=not args.no_commit)
    _json(att.to_dict())
    return 0 if att.committed or args.no_commit else 1


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(prog="darm-harness", description=__doc__,
                                formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--mesh", help="node URL (default $DARM_MESH_URL or http://127.0.0.1:3131, "
                   "the console port, which serves /v1 and the DARM operations)")
    sub = p.add_subparsers(dest="cmd", required=True)

    s = sub.add_parser("roles", help="show the multi-model role assignment")
    s.add_argument("--no-darm", action="store_true", help="do not use the darm model as solver")
    s.set_defaults(fn=cmd_roles)

    s = sub.add_parser("env", help="print HARNESS2_* exports for the mesh")
    s.add_argument("--no-darm", action="store_true")
    s.add_argument("--opencode-config", help="also export OPENCODE_CONFIG=<path>")
    s.set_defaults(fn=cmd_env)

    s = sub.add_parser("opencode-config", help="write an OpenCode provider config for the mesh")
    s.add_argument("--out", required=True)
    s.add_argument("--force", action="store_true")
    s.set_defaults(fn=cmd_opencode)

    def tower_args(s, default_depth):
        s.add_argument("--depth", type=int, default=default_depth, choices=range(1, MAX_DEPTH + 1),
                       help="n in harness^(n): levels of recursive harnessing")
        s.add_argument("--k", type=_count(1), default=1, help="harness² task-level budget per run")
        s.add_argument("--max-runs", type=_count(1), default=16, help="cap on harness² runs")
        s.add_argument("--output", required=True)

    s = sub.add_parser("demo", help="offline harness^(n) demo")
    tower_args(s, 3)
    s.set_defaults(fn=cmd_demo)

    s = sub.add_parser("tower", help="harness^(n) over a benchmark with mesh models")
    tower_args(s, 2)
    s.add_argument("--bench", required=True, choices=("jb", "wb", "lab"))
    s.add_argument("--subset", default=None)
    s.add_argument("--substrate", default="oc", choices=("oc", "cx"))
    s.add_argument("--split", default="all")
    s.add_argument("--domain", required=True)
    s.add_argument("--max-tasks", type=_count(1), default=2)
    s.add_argument("--max-rollouts", type=_count(1), default=200)
    s.add_argument("--candidates", type=_count(0), default=1, help="meta proposals per level")
    s.add_argument("--recall", action="store_true",
                   help="seed with ledger-finalized lessons from DARM memory")
    s.add_argument("--include-unconfirmed", action="store_true",
                   help="with --recall, also use unconfirmed lessons (untrusted)")
    s.set_defaults(fn=cmd_tower)

    s = sub.add_parser("sync", help="store a harness² library's lessons in DARM memory")
    s.add_argument("--library", required=True)
    s.add_argument("--level", type=int, default=1)
    s.add_argument("--share", action="store_true", help="mesh-scoped (needs DARM_SHARE=1)")
    s.set_defaults(fn=cmd_sync)

    s = sub.add_parser("recall", help="recall harness lessons from DARM memory")
    s.add_argument("--query", required=True)
    s.add_argument("--limit", type=_count(1), default=5)
    s.add_argument("--include-unconfirmed", action="store_true",
                   help="also return lessons not yet finalized on the ledger (untrusted)")
    s.add_argument("--out")
    s.add_argument("--force", action="store_true")
    s.set_defaults(fn=cmd_recall)

    s = sub.add_parser("attest", help="attest rollouts on the ledger (compute pool)")
    s.add_argument("--executions", required=True, help="harness² executions directory")
    s.add_argument("--redundancy", type=_count(1), default=1)
    s.add_argument("--no-commit", action="store_true")
    s.set_defaults(fn=cmd_attest)
    return p


def _require_harness2() -> None:
    try:
        import harness2  # noqa: F401
    except ImportError:
        raise SystemExit(
            "darm-harness needs the vendored Harness² from this repository:\n"
            "  pip install -e darm/harness2 -e darm/harness\n"
            "(never `pip install harness2` from an index: that name is not published "
            "by the Harness² authors)"
        ) from None


def main(argv=None) -> int:
    _require_harness2()
    args = build_parser().parse_args(argv)
    try:
        return int(args.fn(args) or 0)
    except (MeshError, BudgetExceeded, ValueError, OSError) as e:  # user/environment errors
        print(f"darm-harness: {e}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
