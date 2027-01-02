#!/usr/bin/env python3
"""One-shot CrewMoor -> Alma operator escalation sink example (Issue #155).

Reads one structured CrewMoor EscalationRecord JSON object from stdin and delivers
a single notification via the real `alma` CLI (never a daemon, never retries):

  - Channel chat mode (default):
      alma send text [--platform <platform>] [--chat <id>] --file -
  - Thread notice mode (--thread <thread_id>):
      alma thread notify <thread_id> [--no-context] <text>

Resolves `alma` from $ALMA_BIN, $PATH (shutil.which), or ~/.local/bin/alma.
Zero hardcoded user paths.
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path


def resolve_alma_bin() -> str:
    env_bin = os.environ.get("ALMA_BIN", "").strip()
    if env_bin:
        return env_bin
    found = shutil.which("alma")
    if found:
        return found
    fallback = Path.home() / ".local" / "bin" / "alma"
    if fallback.is_file() and os.access(fallback, os.X_OK):
        return str(fallback)
    raise FileNotFoundError("alma CLI not found in $ALMA_BIN, $PATH, or ~/.local/bin/alma")


def format_escalation(record: dict) -> str:
    team = record.get("team", "unknown")
    role = record.get("role", "unknown")
    kind = record.get("kind", "unknown")
    esc_id = record.get("escalation_id", "unknown")
    summary = record.get("summary", "")
    msg_id = record.get("message_id")
    lines = [
        f"[CrewMoor Escalation] team={team} role={role} kind={kind}",
        f"id: {esc_id}",
    ]
    if msg_id:
        lines.append(f"message_id: {msg_id}")
    lines.append(f"summary: {summary}")
    lines.append("action: inspect via `crewmoor escalation list` / `crewmoor team status --compact`")
    return "\n".join(lines) + "\n"


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Deliver one CrewMoor escalation JSON via Alma CLI.")
    parser.add_argument("--platform", choices=["weixin", "telegram", "discord", "feishu", "lark", "dingtalk"])
    parser.add_argument("--chat", help="Target Alma channel chat address (see `alma send chats`)")
    parser.add_argument("--thread", help="Use `alma thread notify <id>` instead of `alma send text`")
    parser.add_argument("--no-context", action="store_true", help="Pass --no-context to `alma thread notify`")
    return parser.parse_args(argv)


def main(argv: list[str]) -> int:
    args = parse_args(argv)
    raw = sys.stdin.read().strip()
    if not raw:
        sys.stderr.write("alma-escalation-sink: empty stdin\n")
        return 2
    record = json.loads(raw)
    body = format_escalation(record)
    alma_bin = resolve_alma_bin()

    if args.thread:
        cmd = [alma_bin, "thread", "notify", args.thread]
        if args.no_context:
            cmd.append("--no-context")
        cmd.append(body.strip())
        res = subprocess.run(cmd, check=False)
        return res.returncode

    cmd = [alma_bin, "send", "text"]
    if args.platform:
        cmd.extend(["--platform", args.platform])
    if args.chat:
        cmd.extend(["--chat", args.chat])
    cmd.extend(["--file", "-"])
    res = subprocess.run(cmd, input=body.encode("utf-8"), check=False)
    return res.returncode


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
