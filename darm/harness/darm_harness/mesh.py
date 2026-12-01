"""A small, hardened client for one DARM-ANN-LLM node.

Two surfaces, both served by mesh-llm's console/management port (3131 by
default). The plain API port (9337) serves only ``/v1`` and answers 503 for
``/api/plugins``, so the client defaults to 3131:

- the OpenAI-compatible API (``/v1/models``, ``/v1/chat/completions``);
- DARM operations (``POST /api/plugins/darm/tools/<name>``).

Security properties:

- plain HTTP only to loopback; anything else must be HTTPS. URLs with
  credentials, query strings or fragments are refused;
- redirects are never followed (a redirect could carry the bearer token to
  another host);
- loopback requests bypass any configured proxy; responses are size-capped;
- operation names are allow-listed to ``darm_*`` identifiers;
- the optional bearer token is read from a file that only its owner can
  read (``DARM_MESH_TOKEN_FILE``), never from an environment variable, so it
  cannot leak into rollout subprocesses.
"""

from __future__ import annotations

import ipaddress
import json
import os
import re
import stat
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path
from typing import Any

DEFAULT_URL = "http://127.0.0.1:3131"
MAX_RESPONSE_BYTES = 4 * 1024 * 1024
OPERATION = re.compile(r"^darm_[a-z][a-z_]{0,47}\Z")
MODEL_ID = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._:/@+-]{0,127}\Z")
_UNPRINTABLE = re.compile(r"[\x00-\x1f\x7f-\x9f\u202a-\u202e\u2066-\u2069]")


class MeshError(RuntimeError):
    """The node could not be reached or answered with an error."""


def _is_loopback(host: str) -> bool:
    if host == "localhost":
        return True
    try:
        return ipaddress.ip_address(host.strip("[]")).is_loopback
    except ValueError:
        return False


def validate_base_url(url: str) -> str:
    """Normalize and check a node URL (see the module docs for the rules)."""
    parts = urllib.parse.urlsplit(url.strip())
    if parts.scheme not in ("http", "https") or not parts.hostname:
        raise MeshError(f"node URL must be http(s)://host[:port], got {url!r}")
    if parts.username or parts.password or parts.query or parts.fragment:
        raise MeshError("node URL must not carry credentials, a query or a fragment")
    if parts.scheme == "http" and not _is_loopback(parts.hostname):
        raise MeshError("plain http is only allowed to loopback; use https for remote nodes")
    path = parts.path.rstrip("/")
    if path.endswith("/v1"):
        path = path[: -len("/v1")]
    return urllib.parse.urlunsplit((parts.scheme, parts.netloc, path, "", ""))


def read_token_file(path: str | os.PathLike) -> str:
    """Read a bearer token from a file only its owner can read."""
    p = Path(path)
    st = p.stat()
    if os.name == "posix" and st.st_mode & (stat.S_IRWXG | stat.S_IRWXO):
        raise MeshError(f"{p} is readable by other users; run: chmod 600 {p}")
    token = p.read_text(encoding="utf-8").strip()
    if not token or any(c.isspace() for c in token) or len(token) > 4096:
        raise MeshError(f"{p} does not hold a single token")
    return token


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):  # noqa: D102
        raise MeshError(f"refusing to follow a redirect to {newurl!r}")


class MeshClient:
    def __init__(
        self,
        base_url: str = DEFAULT_URL,
        *,
        token: str | None = None,
        timeout: float = 120.0,
        plugin: str = "darm",
    ) -> None:
        self.base_url = validate_base_url(base_url)
        self._token = token
        self.timeout = timeout
        if not re.fullmatch(r"[a-z][a-z0-9_-]{0,31}", plugin):
            raise MeshError("bad plugin name")
        self.plugin = plugin
        host = urllib.parse.urlsplit(self.base_url).hostname or ""
        handlers: list[Any] = [_NoRedirect()]
        if _is_loopback(host):
            handlers.append(urllib.request.ProxyHandler({}))
        self._opener = urllib.request.build_opener(*handlers)

    @classmethod
    def from_env(cls, base_url: str | None = None, **kw) -> "MeshClient":
        """``DARM_MESH_URL`` (default loopback) and ``DARM_MESH_TOKEN_FILE``."""
        token_file = os.environ.get("DARM_MESH_TOKEN_FILE")
        token = read_token_file(token_file) if token_file else None
        return cls(base_url or os.environ.get("DARM_MESH_URL") or DEFAULT_URL, token=token, **kw)

    def __repr__(self) -> str:
        return f"MeshClient({self.base_url!r}, token={'set' if self._token else 'none'})"

    @property
    def openai_base(self) -> str:
        return self.base_url + "/v1"

    def _request(self, method: str, path: str, body: Any = None) -> Any:
        data = None if body is None else json.dumps(body).encode("utf-8")
        req = urllib.request.Request(self.base_url + path, data=data, method=method)  # noqa: S310
        req.add_header("Accept", "application/json")
        if data is not None:
            req.add_header("Content-Type", "application/json")
        if self._token:
            req.add_header("Authorization", f"Bearer {self._token}")
        deadline = time.monotonic() + self.timeout
        try:
            with self._opener.open(req, timeout=self.timeout) as resp:
                raw = b""
                while len(raw) <= MAX_RESPONSE_BYTES:  # a total deadline, not just per read
                    chunk = resp.read1(65536)
                    if not chunk:
                        break
                    raw += chunk
                    if time.monotonic() > deadline:
                        raise TimeoutError(f"response not complete within {self.timeout}s")
        except urllib.error.HTTPError as e:
            detail = _UNPRINTABLE.sub(" ", e.read(2048).decode("utf-8", "replace"))[:500]
            raise MeshError(f"{method} {path}: HTTP {e.code}: {detail}") from None
        except (urllib.error.URLError, TimeoutError, OSError) as e:
            raise MeshError(f"{method} {path}: {e}") from None
        if len(raw) > MAX_RESPONSE_BYTES:
            raise MeshError(f"{method} {path}: response exceeds {MAX_RESPONSE_BYTES} bytes")
        try:
            return json.loads(raw.decode("utf-8"))
        except (UnicodeDecodeError, json.JSONDecodeError) as e:
            raise MeshError(f"{method} {path}: response is not JSON ({e})") from None

    # ----- OpenAI-compatible surface --------------------------------------

    def models(self) -> list[str]:
        """Model ids the mesh serves (concrete models plus virtual ones like ``darm``)."""
        body = self._request("GET", "/v1/models")
        data = body.get("data") if isinstance(body, dict) else None
        if not isinstance(data, list):
            raise MeshError("GET /v1/models: response has no model list")
        ids = [m.get("id") for m in data if isinstance(m, dict)]
        return sorted({i for i in ids if isinstance(i, str) and MODEL_ID.match(i)})

    def chat(self, model: str, messages: list[dict], **params: Any) -> str:
        if not MODEL_ID.match(model):
            raise MeshError(f"bad model id {model!r}")
        body = self._request(
            "POST", "/v1/chat/completions", {"model": model, "messages": messages, **params}
        )
        try:
            content = body["choices"][0]["message"]["content"]
        except (KeyError, IndexError, TypeError):
            raise MeshError(f"chat with {model}: no message in response") from None
        if isinstance(content, list):
            content = "\n".join(p.get("text", "") for p in content if isinstance(p, dict))
        if not isinstance(content, str) or not content.strip():
            raise MeshError(f"chat with {model}: empty reply")
        return content

    # ----- DARM operations ------------------------------------------------

    def tool(self, name: str, args: dict | None = None) -> Any:
        if not OPERATION.match(name):
            raise MeshError(f"refusing to call non-DARM operation {name!r}")
        body = self._request("POST", f"/api/plugins/{self.plugin}/tools/{name}", args or {})
        if not isinstance(body, dict):
            raise MeshError(f"{name}: expected a JSON object, got {type(body).__name__}")
        return body
