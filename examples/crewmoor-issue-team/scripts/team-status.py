#!/usr/bin/env python3
"""One-shot, zero-write, read-only status snapshot wrapper for a CrewMoor team.

Delegates directly to native `crewmoor team status TEAM_DIR [--json|--compact]`
without reading terminal screens (`hc read`), acquiring locks, mutating state,
or equating launch admission / `Stop` with business receipt or completion.
"""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys


def resolve_crewmoor(explicit: str | None) -> str:
    if explicit:
        return explicit
    return shutil.which("crewmoor") or str(Path.home() / ".local/bin/crewmoor")


def run_team_status(
    crewmoor: str,
    team_dir: Path,
    fmt: str,
    trusted_checker: str | None,
) -> tuple[int, str, str]:
    env = os.environ.copy()
    if trusted_checker:
        env["TOOL_RULE_HOOK_EXECUTABLE"] = trusted_checker
    cmd = [crewmoor, "team", "status", str(team_dir), fmt]
    try:
        proc = subprocess.run(
            cmd,
            text=True,
            capture_output=True,
            timeout=15.0,
            env=env,
        )
        return proc.returncode, proc.stdout, proc.stderr
    except (OSError, subprocess.SubprocessError) as exc:
        return 1, "", str(exc)


def format_event(role: dict) -> str:
    fb = role.get("feedback") or {}
    ev = fb.get("latest_native_event")
    if not ev:
        return "none"
    name = ev.get("event", "unknown")
    source = ev.get("source", "unknown")
    if role.get("agent") == "antigravity" and name == "Stop":
        idle = ev.get("fully_idle")
        idle_text = "true" if idle is True else ("false" if idle is False else "null")
        return f"Stop({source},fully_idle={idle_text})"
    return f"{name}({source})"


def format_context(role: dict) -> str:
    ctx = role.get("context") or {}
    status = ctx.get("status")
    agy = ctx.get("antigravity")
    if status == "compacted_awaiting_request" and isinstance(agy, dict):
        ckpt = (agy.get("checkpoint") or {}).get("status") or "unknown"
        return f"ctx=compacted({ckpt},awaiting_request)"
    if status == "observed" and isinstance(agy, dict):
        parts = []
        if agy.get("step_index") is not None:
            parts.append(f"idx={agy['step_index']}")
        if agy.get("input_tokens") is not None:
            parts.append(f"in={agy['input_tokens']}")
        if agy.get("cache_read_tokens") is not None:
            parts.append(f"cache_read={agy['cache_read_tokens']}")
        if agy.get("output_tokens") is not None:
            parts.append(f"out={agy['output_tokens']}")
        ckpt = (agy.get("checkpoint") or {}).get("status")
        if ckpt:
            parts.append(f"ckpt={ckpt}")
        return f"ctx=step({','.join(parts)})"
    return "ctx=unknown"


def format_halt(role: dict) -> str:
    fb = role.get("feedback")
    if not fb:
        return "-"
    halt = (fb.get("halt") or {}).get("status", "unknown")
    suffix = []
    if fb.get("latest_report_session_rejection"):
        suffix.append("report_rej")
    if fb.get("latest_hook_rejection"):
        suffix.append("hook_rej")
    return f"{halt}[{','.join(suffix)}]" if suffix else halt


def format_store(role: dict) -> str:
    store = role.get("session_store") or {}
    status = store.get("status", "unknown")
    rev = store.get("revision")
    if rev is not None:
        return f"{status}(rev={rev})"
    return status


def format_tickets(role: dict) -> str:
    tickets = role.get("antigravity_pending_tickets")
    if not tickets:
        return "-"
    return str(tickets.get("status", "unknown"))


def format_phase(role: dict) -> str:
    launch = role.get("launch") or {}
    return str(launch.get("phase") or launch.get("status") or "unknown")


def render_table(snapshot: dict) -> str:
    headers = [
        "ROLE",
        "AGENT",
        "HANDLE",
        "PHASE",
        "EVENT",
        "HALT",
        "BINDING",
        "STORE",
        "TICKETS",
        "CONTEXT",
        "SESSION_ID",
    ]
    rows: list[list[str]] = []
    for role in snapshot.get("roles") or []:
        launch = role.get("launch") or {}
        fb = role.get("feedback") or {}
        binding = role.get("binding") or {}
        rows.append(
            [
                str(role.get("role", "-")),
                str(role.get("agent", "unknown")),
                str(launch.get("handle") or "-"),
                format_phase(role),
                format_event(role),
                format_halt(role),
                str(binding.get("status", "unknown")),
                format_store(role),
                format_tickets(role),
                format_context(role),
                str(fb.get("native_session") or "-"),
            ]
        )
    widths = [max(len(h), *(len(row[i]) for row in rows)) if rows else len(h) for i, h in enumerate(headers)]
    fmt = "  ".join(f"{{:{w}}}" for w in widths)
    lines = [fmt.format(*headers), fmt.format(*("-" * w for w in widths))]
    for row in rows:
        lines.append(fmt.format(*row))
    return "\n".join(lines)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "team_dir",
        type=Path,
        help="Path to TEAM_DIR (e.g. ~/.local/state/crewmoor/teams/<team>)",
    )
    parser.add_argument("--crewmoor", help="Path to crewmoor CLI")
    parser.add_argument(
        "--checker",
        help="Explicitly trusted tool-rule-hook binary (sets TOOL_RULE_HOOK_EXECUTABLE for read-only session_store queries)",
    )
    group = parser.add_mutually_exclusive_group()
    group.add_argument("--json", action="store_true", dest="as_json", help="Pass through native JSON snapshot")
    group.add_argument("--compact", action="store_true", help="Pass through native compact one-line-per-role output")
    args = parser.parse_args(argv)

    crewmoor = resolve_crewmoor(args.crewmoor)
    fmt = "--compact" if args.compact else "--json"
    rc, out, err = run_team_status(crewmoor, args.team_dir, fmt, args.checker)

    if args.as_json or args.compact:
        if out:
            sys.stdout.write(out)
        if err:
            sys.stderr.write(err)
        return rc

    if not out.strip():
        if err:
            sys.stderr.write(err)
        return rc if rc != 0 else 1

    try:
        snapshot = json.loads(out)
    except json.JSONDecodeError as exc:
        sys.stderr.write(f"invalid crewmoor team status JSON: {exc}\n")
        if err:
            sys.stderr.write(err)
        return 1

    print(render_table(snapshot))
    if err:
        sys.stderr.write(err)
    return rc


if __name__ == "__main__":
    raise SystemExit(main())
