"""A stand-in DARM-ANN-LLM node: the OpenAI API and DARM operations, in-process."""

from __future__ import annotations

import hashlib
import json
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

NODE_ID = "ab" * 32


class FakeNode:
    def __init__(self, models=("darm", "qwen-7b", "llama-8b", "phi-3")):
        self.models = list(models)
        self.memories: list[dict] = []
        self.calls: list[tuple[str, dict]] = []
        self.chat_replies: list[str] = []
        self.ledger: list[dict] = []
        self.redirect = False
        node = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *a):  # quiet
                pass

            def _send(self, code, body):
                raw = json.dumps(body).encode()
                self.send_response(code)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)

            def do_GET(self):  # noqa: N802
                node.calls.append(("GET " + self.path, {"auth": self.headers.get("Authorization")}))
                if node.redirect:
                    self.send_response(302)
                    self.send_header("Location", "http://evil.example/steal")
                    self.end_headers()
                    return
                if self.path == "/v1/models":
                    return self._send(200, {"data": [{"id": m} for m in node.models]})
                self._send(404, {"error": "nope"})

            def do_POST(self):  # noqa: N802
                length = int(self.headers.get("Content-Length", 0))
                body = json.loads(self.rfile.read(length) or b"{}")
                node.calls.append((self.path, body))
                if self.path == "/v1/chat/completions":
                    text = node.chat_replies.pop(0) if node.chat_replies else "ok"
                    return self._send(200, {"choices": [{"message": {"content": text}}]})
                prefix = "/api/plugins/darm/tools/"
                if self.path.startswith(prefix):
                    return self._send(200, node.tool(self.path[len(prefix):], body))
                self._send(404, {"error": "nope"})

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_port}"
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)

    def tool(self, name, args):
        if name == "darm_status":
            return {"node_id": NODE_ID}
        if name == "darm_memory_store":
            mid = hashlib.sha256(json.dumps(args, sort_keys=True).encode()).hexdigest()
            self.memories.append({"id": mid, **args})
            return {"id": mid, "scope": "mesh" if args.get("share") else "local"}
        if name == "darm_memory_search":
            hits = [m for m in self.memories if m.get("namespace") == args.get("namespace")]
            return {"hits": [{"id": m["id"], "content": m["content"], "author": NODE_ID,
                              "finalized": m.get("finalized", False)}
                             for m in hits[: args.get("limit", 5)]]}
        if name == "darm_memory_outcome":
            return {"ok": True}
        if name == "darm_compute_plan":
            job = hashlib.sha256(json.dumps(args, sort_keys=True).encode()).hexdigest()
            self.plan = {"job": job, "inputs": args["inputs"]}
            shards = getattr(self, "shards_override", None) or range(len(args["inputs"]))
            return {"job": job, "assignments": [
                {"shard": i, "replica": 0, "worker": NODE_ID, "device": "cpu", "backend": "cpu"}
                for i in shards]}
        if name == "darm_compute_receipt":
            return {"receipt": dict(args, worker=NODE_ID), "signature": "ed25519:" + "00" * 64}
        if name == "darm_compute_tally":
            complete = len(args["receipts"]) == len(self.plan["inputs"])
            out = {"job": args["job"], "complete": complete}
            if complete and args.get("commit"):
                out["ledger_entry"] = "cd" * 32
                self.ledger.append(out)
            return out
        return {"error": f"unknown tool {name}"}

    def __enter__(self):
        self.thread.start()
        return self

    def __exit__(self, *exc):
        self.server.shutdown()
        self.server.server_close()
