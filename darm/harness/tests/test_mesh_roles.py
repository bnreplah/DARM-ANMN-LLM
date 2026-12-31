import os
import stat

import pytest
from fakenode import FakeNode

from darm_harness.mesh import MeshClient, MeshError, read_token_file, validate_base_url
from darm_harness.roles import assign_roles, harness2_env, opencode_provider, shell_exports


@pytest.mark.parametrize(
    "url,ok",
    [
        ("http://127.0.0.1:9337", True),
        ("http://localhost:9337/v1/", True),
        ("http://[::1]:9337", True),
        ("https://node.example", True),
        ("http://node.example", False),
        ("http://127.0.0.1.evil.example", False),
        ("https://user:pw@node.example", False),
        ("https://node.example/?x=1", False),
        ("file:///etc/passwd", False),
        ("ftp://node.example", False),
    ],
)
def test_url_rules(url, ok):
    if ok:
        assert validate_base_url(url).startswith(("http://", "https://"))
        assert not validate_base_url(url).endswith("/v1")
    else:
        with pytest.raises(MeshError):
            validate_base_url(url)


def test_token_file_must_be_private(tmp_path):
    f = tmp_path / "token"
    f.write_text("s3cret\n")
    os.chmod(f, 0o644)
    with pytest.raises(MeshError):
        read_token_file(f)
    os.chmod(f, stat.S_IRUSR | stat.S_IWUSR)
    assert read_token_file(f) == "s3cret"
    assert "s3cret" not in repr(MeshClient(token="s3cret"))


def test_client_round_trip_and_operation_allowlist():
    with FakeNode() as node:
        client = MeshClient(node.url, token="t0k")
        assert "darm" in client.models()
        assert client.tool("darm_status")["node_id"]
        assert node.calls[0][1]["auth"] == "Bearer t0k"
        for bad in ("admin_shutdown", "darm_../../x", "darm_Status", "DARM_status"):
            with pytest.raises(MeshError):
                client.tool(bad)
        node.chat_replies.append("hello")
        assert client.chat("qwen-7b", [{"role": "user", "content": "hi"}]) == "hello"
        with pytest.raises(MeshError):
            client.chat("bad model id!", [])


def test_redirects_are_never_followed():
    with FakeNode() as node:
        node.redirect = True
        with pytest.raises(MeshError, match="redirect"):
            MeshClient(node.url, token="t0k").models()


def test_roles_keep_the_judge_independent():
    roles = assign_roles(["darm", "qwen-7b", "llama-8b", "phi-3"])
    assert roles.solver == "darm"
    assert roles.independent_judge
    assert roles.judge not in (roles.solver, roles.improver)
    single = assign_roles(["only"])
    assert not single.independent_judge
    with pytest.raises(MeshError):
        assign_roles([])
    assert assign_roles(["a", "b"], prefer_darm=False).solver == "a"
    virtual = assign_roles(["darm", "mesh", "a"])
    assert virtual.judge == "a", "mesh stands for any model and cannot be a judge"


def test_env_and_opencode_config():
    roles = assign_roles(["darm", "m1", "m2"])
    env = harness2_env(roles, "http://127.0.0.1:9337")
    assert env["HARNESS2_SOLVER_MODEL"] == "mesh/darm"
    assert env["HARNESS2_JUDGE_BASE_URL"] == "http://127.0.0.1:9337/v1"
    cfg = opencode_provider("http://127.0.0.1:9337", ["darm", "m1", "bad id!"])
    assert set(cfg["provider"]["mesh"]["models"]) == {"darm", "m1"}
    exports = shell_exports({"X": "a'; rm -rf / #"})
    assert exports == "export X='a'\"'\"'; rm -rf / #'"
