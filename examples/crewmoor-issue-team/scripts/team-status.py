#!/usr/bin/env python3
"""One-shot, read-only status snapshot for a CrewMoor team.

Diagnostics only (never polls, mutates state, or equates admission/SessionStart
with business receipt or completion).
"""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys

DEFAULT_CODEX_STORE = (
    Path.home()
    / ".codex/plugins/data/tool-rule-hook-tool-rule-hook-local/tool-rule-hook"
)
DEFAULT_CHECKER = str(Path.home() / ".local/opt/tool-rule-hook/bin/tool-rule-hook")


def run_cmd(cmd: list[str], *, stdin_text: str | None = None, timeout: float = 10.0) -> tuple[int, str, str]:
    try:
        proc = subprocess.run(
            cmd,
            input=stdin_text,
            text=True,
            capture_output=True,
            timeout=timeout,
        )
        return proc.returncode, proc.stdout, proc.stderr
    except (OSError, subprocess.SubprocessError) as exc:
        return -1, "", str(exc)


def hc_terminals_map() -> dict[str, dict]:
    if not shutil.which("hc"):
        return {}
    rc, out, _ = run_cmd(["hc", "ls", "--json"])
    if rc != 0 or not out.strip():
        return {}
    try:
        data = json.loads(out)
    except json.JSONDecodeError:
        return {}
    result: dict[str, dict] = {}
    for item in data.get("terminals") or []:
        addr = item.get("address")
        if addr:
            result[addr] = item
    return result


def hc_terminal_info(handle: str, terms_map: dict[str, dict]) -> dict:
    info = {"status": "unknown", "where": "-", "trust_prompt": False}
    if not handle or not shutil.which("hc"):
        return info
    entry = terms_map.get(handle)
    if entry:
        info["status"] = str(entry.get("status", "unknown"))
        info["where"] = str(entry.get("where", "-"))
    rc2, screen, _ = run_cmd(["hc", "read", handle])
    if rc2 == 0 and "Hooks need review" in screen:
        info["trust_prompt"] = True
    return info


def codex_store_status(checker: str, store: Path, session_id: str | None) -> str:
    if not session_id:
        return "awaiting_session_start"
    if not store.exists():
        return "store_missing"
    if not Path(checker).exists():
        return "checker_missing"
    req = json.dumps({"scope": session_id, "session": session_id})
    rc, out, err = run_cmd([checker, "codex-session-show", str(store)], stdin_text=req)
    if rc != 0:
        msg = (err or out).strip().splitlines()
        return f"unbound({msg[0]})" if msg else "unbound"
    try:
        data = json.loads(out)
        return f"rev={data.get('revision')} ended={data.get('ended')}"
    except json.JSONDecodeError:
        return "invalid_json"


def inspect_team(team_dir: Path, codex_store: Path, checker: str) -> list[dict]:
    team_json = team_dir / "team.json"
    if not team_json.is_file():
        raise FileNotFoundError(f"Missing team.json: {team_json}")
    team = json.loads(team_json.read_text(encoding="utf-8"))
    registry = team.get("feedback_registry") or str(Path.home() / ".local/state/crewmoor/feedback")
    dispatcher_name = team.get("dispatcher", "dispatcher")
    crewmoor = shutil.which("crewmoor") or str(Path.home() / ".local/bin/crewmoor")

    terms_map = hc_terminals_map()
    rows: list[dict] = []
    for r in team.get("roles", []):
        role = r["role"]
        agent = r.get("agent", "unknown")
        role_dir = team_dir / "roles" / role
        record_path = role_dir / "launch" / "record.json"
        record = json.loads(record_path.read_text(encoding="utf-8")) if record_path.is_file() else {}
        handle = record.get("handle") or "-"
        instance = (record.get("config") or {}).get("feedback_instance")
        if not instance and (role_dir / "context.json").is_file():
            instance = json.loads((role_dir / "context.json").read_text(encoding="utf-8")).get("instance")

        native_session = None
        latest_event = "none"
        session_rejected = False
        if instance:
            rc, out, _ = run_cmd([crewmoor, "feedback", "show", registry, instance])
            if rc == 0 and out.strip():
                fb = json.loads(out)
                events = fb.get("events") or []
                for ev in events:
                    if ev.get("event") == "SessionStart" and ev.get("native_session_id"):
                        native_session = ev["native_session_id"]
                        break
                latest = fb.get("latest_native_event") or {}
                if latest:
                    latest_event = latest.get("event", "unknown")
                session_rejected = fb.get("latest_session_rejection") is not None

        if role == dispatcher_name:
            binding_state = "dispatcher(entry)"
        else:
            binding_path = role_dir / "binding.json"
            binding_state = "bound" if binding_path.is_file() else "unbound"

        term = hc_terminal_info(handle if handle != "-" else "", terms_map)
        codex_bind = (
            codex_store_status(checker, codex_store, native_session)
            if agent == "codex"
            else "n/a"
        )

        rows.append(
            {
                "role": role,
                "agent": agent,
                "handle": handle,
                "where": term["where"],
                "hc_status": term["status"],
                "trust_prompt": term["trust_prompt"],
                "native_session_id": native_session or "-",
                "latest_event": latest_event,
                "session_rejected": session_rejected,
                "binding": binding_state,
                "codex_plugin_bind": codex_bind,
            }
        )
    return rows


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("team_dir", type=Path, help="Path to TEAM_DIR (e.g. ~/.local/state/crewmoor/teams/<team>)")
    parser.add_argument("--codex-store", type=Path, default=DEFAULT_CODEX_STORE)
    parser.add_argument("--checker", default=os.environ.get("TOOL_RULE_HOOK_EXECUTABLE", DEFAULT_CHECKER))
    parser.add_argument("--json", action="store_true", dest="as_json")
    args = parser.parse_args()

    rows = inspect_team(args.team_dir, args.codex_store, args.checker)
    if args.as_json:
        print(json.dumps(rows, ensure_ascii=False, indent=2))
        return 0

    headers = ["ROLE", "AGENT", "HANDLE", "WHERE", "EVENT", "BINDING", "CODEX_STORE", "TRUST_WAIT", "SESSION_ID"]
    table = [
        [
            r["role"],
            r["agent"],
            r["handle"],
            r["where"],
            r["latest_event"] + ("!REJECTED" if r["session_rejected"] else ""),
            r["binding"],
            r["codex_plugin_bind"],
            "YES(Hooks need review)" if r["trust_prompt"] else "no",
            r["native_session_id"],
        ]
        for r in rows
    ]
    widths = [max(len(h), *(len(row[i]) for row in table)) for i, h in enumerate(headers)]
    fmt = "  ".join(f"{{:{w}}}" for w in widths)
    print(fmt.format(*headers))
    print(fmt.format(*("-" * w for w in widths)))
    for row in table:
        print(fmt.format(*row))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
