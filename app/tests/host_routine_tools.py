#!/usr/bin/env python3
"""Exercise CLI and terminal MCP routine access against one isolated headless host."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

from host_fixture import session_host


# Stand in for the part of the stock launcher that reads its MCP arguments and
# makes tools/call. This fixture needs no provider or subscription credentials.
CODEX = """
import json, os, sys, urllib.request

prefix = "mcp_servers.ox_workers.url="
url = json.loads(next(arg[len(prefix):] for arg in sys.argv if arg.startswith(prefix)))
request = urllib.request.Request(
    url,
    data=os.environ["OX_FIXTURE_ROUTINE_RPC"].encode(),
    headers={"Authorization": "Bearer " + os.environ["OX_WORKER_SESSION"],
             "Content-Type": "application/json"},
)
with urllib.request.urlopen(request, timeout=10) as response:
    print(response.read().decode())
"""


def exercise(ox, host, root):
    paths = {name: root / name for name in ("home", "codex", "state", "config", "work", "other", "bin")}
    for path in paths.values():
        path.mkdir()
    (paths["codex"] / "auth.json").write_text(json.dumps({
        "auth_mode": "chatgpt", "tokens": {"access_token": "fixture-account-marker"},
    }))
    fake = paths["bin"] / "codex"
    fake.write_text(f"#!{sys.executable}\n{CODEX}")
    fake.chmod(0o700)
    env = {key: value for key, value in os.environ.items() if not key.startswith(("OX_", "CODEX_"))}
    env.update(
        HOME=str(paths["home"]), CODEX_HOME=str(paths["codex"]),
        XDG_STATE_HOME=str(paths["state"]), XDG_CONFIG_HOME=str(paths["config"]),
    )
    env["PATH"] = f"{paths['bin']}{os.pathsep}{env['PATH']}"

    def cli(*args, content=None, expected=0):
        result = subprocess.run(
            [ox, "routine", "--json", *args],
            input=json.dumps(content) if content is not None else "",
            text=True, capture_output=True, env=env, cwd=paths["work"], timeout=15,
        )
        assert result.returncode == expected, (args, result.stdout, result.stderr)
        return json.loads(result.stdout)

    def mcp(method, params=None, extra_args=()):
        rpc = json.dumps({"jsonrpc": "2.0", "id": 4, "method": method, "params": params or {}})
        result = subprocess.run(
            [ox, "codex", "--chatgpt", "--no-alt-screen", *extra_args],
            text=True, capture_output=True, env={**env, "OX_FIXTURE_ROUTINE_RPC": rpc},
            cwd=paths["work"], timeout=15,
        )
        assert result.returncode == 0, result.stderr
        return json.loads(result.stdout)["result"]

    def tool(name, extra_args=(), **arguments):
        return mcp("tools/call", {"name": name, "arguments": arguments}, extra_args=extra_args)

    definition = {
        "title": "Notes digest", "instructions": "Summarize the working notes.",
        "folder": str(paths["work"].resolve()),
        "primary": {"route": {"runtime": "codex", "billing": "subscription"}, "access": "read_only"},
        "event": {"source": "fixture", "name": "custom-work"},
    }
    event = {"source": "fixture", "name": "custom-work", "id": "test-2026-1", "payload": {"note": "hello"}}

    with session_host(host, root, env):
        assert cli("list")["definitions"] == []
        names = {tool["name"] for tool in mcp("tools/list")["tools"]}
        assert {
            "list_ox_routines", "save_ox_routine", "get_ox_routine", "run_ox_routine",
            "cancel_ox_routine_run", "recover_ox_routine_run", "preview_ox_routine_schedule",
        } <= names
        assert "list_ox_routines" in mcp("initialize")["instructions"]
        assert tool("list_ox_routines")["structuredContent"]["definitions"] == []

        made = tool("save_ox_routine", definition=definition)
        assert not made.get("isError"), made
        first = made["structuredContent"]["definitions"][0]
        assert first["revision"] == 1

        # Read-only, workspace-write, and unverified terminal launches CANNOT create,
        # edit, clear, re-time, or run a routine gate_command, whereas verified YOLO can.
        ro_args = ("--sandbox", "read-only")
        wr_args = ("--sandbox", "workspace-write")
        yolo_args = ("--yolo",)
        for denied_args in ((), ro_args, wr_args):
            assert tool(
                "save_ox_routine",
                extra_args=denied_args,
                definition={**definition, "title": "Denied gate", "gate_command": "echo nope"},
            )["isError"], denied_args
            assert tool(
                "save_ox_routine",
                extra_args=denied_args,
                definition={**first, "gate_command": "echo nope"},
            )["isError"], denied_args

        verified_gated = tool(
            "save_ox_routine",
            extra_args=yolo_args,
            definition={
                **definition,
                "title": "Verified YOLO gate",
                "gate_command": "true",
                "gate_timeout_seconds": 120,
                "event": None,
            },
        )
        assert not verified_gated.get("isError"), verified_gated
        gated_row = verified_gated["structuredContent"]["definitions"][0]
        assert gated_row.get("gate_command") == "true"
        assert gated_row.get("gate_timeout_seconds") == 120
        assert gated_row.get("gate_authorized_by", "").startswith("terminal-agent:yolo:")

        # Read-only, workspace-write, and unverified launches cannot clear gate_command,
        # modify gate_timeout_seconds, or trigger run_ox_routine on a gated routine.
        for denied_args in ((), ro_args, wr_args):
            assert tool(
                "save_ox_routine",
                extra_args=denied_args,
                definition={**gated_row, "gate_command": None},
            )["isError"], denied_args
            assert tool(
                "save_ox_routine",
                extra_args=denied_args,
                definition={**gated_row, "gate_timeout_seconds": 0},
            )["isError"], denied_args
            assert tool(
                "run_ox_routine",
                extra_args=denied_args,
                routine=gated_row["id"],
            )["isError"], denied_args

        # Verified YOLO can update gate_timeout_seconds to 0 (disabled timeout).
        retimed_gated = tool(
            "save_ox_routine",
            extra_args=yolo_args,
            definition={**gated_row, "gate_timeout_seconds": 0},
        )
        assert not retimed_gated.get("isError"), retimed_gated
        gated_row = retimed_gated["structuredContent"]["definitions"][0]
        assert gated_row.get("gate_timeout_seconds") == 0

        # Workspace-write can still archive an existing gated routine without altering its gate or timeout.
        archived_gated = tool(
            "save_ox_routine",
            extra_args=wr_args,
            definition={**gated_row, "archived": True},
        )
        assert not archived_gated.get("isError"), archived_gated
        hidden = cli("create", content={
            **definition, "title": "Different workspace", "folder": str(paths["other"].resolve()),
        })["definitions"][0]
        scoped = tool("list_ox_routines")["structuredContent"]["definitions"]
        assert {row["id"] for row in scoped} == {first["id"], gated_row["id"]}, scoped
        assert tool("get_ox_routine", routine=hidden["id"])["isError"]
        assert tool("recover_ox_routine_run", run="unknown-run")["isError"]
        assert tool("save_ox_routine", definition={**definition, "folder": hidden["folder"]})["isError"]

        edit = {**first, "instructions": "Write a draft agenda."}
        saved = cli("edit", content=edit)["definitions"][0]
        assert saved["revision"] == 2
        stale = tool("save_ox_routine", definition=edit)
        assert stale["isError"] and stale["structuredContent"]["definitions"][0] == saved
        assert cli("edit", content=edit, expected=1)["definitions"] == [saved]
        assert len(cli("emit", content=event)["runs"]) == 2
        assert cli("emit", content=event)["runs"] == []

    with session_host(host, root, env):
        assert cli("emit", content=event)["runs"] == []
        history = cli("status", first["id"])["runs"]
        assert len(history) == 1 and history[0]["revision"] == 2
        assert cli("pause", first["id"], "2")["definitions"][0]["enabled"] is False
        assert cli("inspect", hidden["id"])["definitions"][0]["folder"] == str(paths["other"].resolve())


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit("Usage: host_routine_tools.py /path/to/ox /path/to/ox-host")
    with tempfile.TemporaryDirectory(prefix="ox-routine-tools-") as tmp:
        exercise(*(Path(arg).resolve() for arg in sys.argv[1:]), Path(tmp))
    print("Routine CLI and terminal MCP share edits, access scope and durable event claims.")
