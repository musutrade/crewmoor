#!/usr/bin/env python3
"""Deterministic batch teardown for the CrewMoor four-role issue workflow.

Hard-validates that all four worktrees are clean and all private targets/<role>
directories are empty before mutating anything; then runs `crewmoor team stop`,
verifies Codex session_store bindings are ended, rolls back only batch-created
temporary `.agents/hooks.json` additions, removes worktrees and empty temp dirs,
and preserves the batch archive.
"""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys

HOOK_BLOCK_KEY = "crewmoor-tool-rule-hook-v1"


def run_cmd(
    argv: list[str],
    *,
    stdin_text: str | None = None,
    timeout: float = 30.0,
) -> tuple[int, str, str]:
    proc = subprocess.run(
        argv,
        input=stdin_text,
        text=True,
        capture_output=True,
        timeout=timeout,
    )
    return proc.returncode, proc.stdout, proc.stderr


def load_meta(batch_dir: Path) -> dict:
    meta_path = batch_dir / "config" / "batch-meta.json"
    if meta_path.is_file():
        return json.loads(meta_path.read_text(encoding="utf-8"))
    return {}


def discover_worktrees(batch_dir: Path, meta: dict) -> list[Path]:
    if isinstance(meta.get("worktrees"), dict):
        return [Path(p) for p in meta["worktrees"].values()]
    wt_root = batch_dir / "worktrees"
    if not wt_root.is_dir():
        return []
    return sorted(p for p in wt_root.iterdir() if p.is_dir())


def discover_targets(batch_dir: Path, meta: dict) -> list[Path]:
    if isinstance(meta.get("targets"), dict):
        return [Path(p) for p in meta["targets"].values()]
    t_root = batch_dir / "targets"
    if not t_root.is_dir():
        return []
    return sorted(p for p in t_root.iterdir() if p.is_dir())


def preflight_clean(worktrees: list[Path], targets: list[Path]) -> list[str]:
    errors: list[str] = []
    for wt in worktrees:
        if not wt.exists():
            continue
        rc, out, err = run_cmd(["git", "-C", str(wt), "status", "--porcelain"])
        if rc != 0:
            errors.append(f"worktree git status failed ({wt}): {(err or out).strip()}")
        elif out.strip():
            errors.append(f"dirty worktree ({wt}): {out.strip()}")
    for target in targets:
        if not target.exists():
            continue
        if not target.is_dir():
            errors.append(f"target path is not a directory ({target})")
            continue
        leftovers = sorted(p.name for p in target.iterdir())
        if leftovers:
            errors.append(f"non-empty target directory ({target}): {', '.join(leftovers[:10])}")
    return errors


def verify_codex_stores_ended(
    team_dir: Path,
    crewmoor: str,
    checker: str,
    override_store: Path | None,
) -> list[dict]:
    team_json = team_dir / "team.json"
    if not team_json.is_file():
        return []
    team = json.loads(team_json.read_text(encoding="utf-8"))
    registry = team.get("feedback_registry")
    checked: list[dict] = []
    for role_cfg in team.get("roles", []):
        if role_cfg.get("agent") != "codex":
            continue
        role = role_cfg["role"]
        role_dir = team_dir / "roles" / role
        record_path = role_dir / "launch" / "record.json"
        store: str | None = None
        if record_path.is_file():
            rec = json.loads(record_path.read_text(encoding="utf-8"))
            store = ((rec.get("config") or {}).get("tool_guard") or {}).get("session_store")
        if not store and override_store is not None:
            store = str(override_store)
        if not store:
            continue
        ctx_path = role_dir / "context.json"
        if not ctx_path.is_file() or not registry:
            checked.append({"role": role, "store": store, "status": "no-context"})
            continue
        instance = json.loads(ctx_path.read_text(encoding="utf-8")).get("instance")
        if not instance:
            continue
        rc, out, _ = run_cmd([crewmoor, "feedback", "show", str(registry), str(instance)])
        session_id = None
        if rc == 0 and out.strip():
            fb = json.loads(out)
            for ev in fb.get("events") or []:
                if ev.get("event") == "SessionStart" and ev.get("native_session_id"):
                    session_id = ev["native_session_id"]
                    break
            if not session_id:
                session_id = (fb.get("registration") or {}).get("native_session_id")
        if not session_id:
            checked.append({"role": role, "store": store, "status": "no-session"})
            continue
        req = json.dumps({"scope": session_id, "session": session_id})
        rc2, out2, err2 = run_cmd([checker, "codex-session-show", store], stdin_text=req)
        if rc2 != 0:
            if "session is unbound" in (err2 or out2):
                checked.append({"role": role, "store": store, "session": session_id, "status": "unbound"})
                continue
            raise RuntimeError(f"codex-session-show failed for {role}: {(err2 or out2).strip()}")
        state = json.loads(out2)
        if state.get("ended") is not True:
            raise RuntimeError(f"Codex session_store for {role} ({session_id}) is still active after team stop")
        checked.append({"role": role, "store": store, "session": session_id, "status": "ended", "revision": state.get("revision")})
    return checked


def rollback_hooks(hook_records: list[dict]) -> list[str]:
    reverted: list[str] = []
    for rec in hook_records:
        hooks_path = Path(rec["hooks_path"])
        if hooks_path.is_file():
            if rec.get("created_file"):
                hooks_path.unlink()
                reverted.append(str(hooks_path))
            elif not rec.get("had_block"):
                doc = json.loads(hooks_path.read_text(encoding="utf-8"))
                if isinstance(doc, dict) and rec.get("block_key", HOOK_BLOCK_KEY) in doc:
                    doc.pop(rec.get("block_key", HOOK_BLOCK_KEY), None)
                    hooks_path.write_text(json.dumps(doc, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
                    reverted.append(f"block:{hooks_path}")
        if rec.get("created_dir"):
            agents_dir = hooks_path.parent
            if agents_dir.is_dir() and not any(agents_dir.iterdir()):
                agents_dir.rmdir()
        if rec.get("added_exclude") and rec.get("exclude_path"):
            ex_file = Path(rec["exclude_path"])
            entry = rec.get("exclude_entry", ".agents/hooks.json")
            if ex_file.is_file():
                lines = ex_file.read_text(encoding="utf-8").splitlines()
                new_lines = [line for line in lines if line != entry]
                ex_file.write_text(("\n".join(new_lines) + "\n") if new_lines else "", encoding="utf-8")
                reverted.append(f"exclude:{ex_file}")
    return reverted


def resolve_repo(meta: dict, override: Path | None, worktrees: list[Path]) -> Path:
    if override is not None:
        return override.resolve()
    if meta.get("repo"):
        return Path(meta["repo"]).resolve()
    for wt in worktrees:
        if wt.is_dir():
            rc, out, _ = run_cmd(["git", "-C", str(wt), "rev-parse", "--git-common-dir"])
            if rc == 0 and out.strip():
                common = Path(out.strip())
                if not common.is_absolute():
                    common = (wt / common).resolve()
                return common.parent
    raise RuntimeError("unable to determine main git repository; pass --repo")


def remove_empty_dir(path: Path, removed: list[str]) -> None:
    if path.is_dir():
        path.rmdir()
        removed.append(str(path))


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("team_dir", type=Path, help="Path to TEAM_DIR")
    parser.add_argument("batch_dir", type=Path, help="Path to BATCH_DIR")
    parser.add_argument("--crewmoor", help="Path to crewmoor CLI")
    parser.add_argument("--checker", help="Path to tool-rule-hook binary")
    parser.add_argument("--codex-store", type=Path, help="Override Codex session_store directory")
    parser.add_argument("--repo", type=Path, help="Main git repository path override")
    args = parser.parse_args(argv)

    team_dir = args.team_dir.resolve()
    batch_dir = args.batch_dir.resolve()
    meta = load_meta(batch_dir)

    crewmoor = (
        args.crewmoor
        or meta.get("crewmoor")
        or shutil.which("crewmoor")
        or str(Path.home() / ".local/bin/crewmoor")
    )
    checker = (
        args.checker
        or meta.get("checker")
        or os.environ.get("TOOL_RULE_HOOK_EXECUTABLE")
        or shutil.which("tool-rule-hook")
        or str(Path.home() / ".local/opt/tool-rule-hook/bin/tool-rule-hook")
    )

    worktrees = discover_worktrees(batch_dir, meta)
    targets = discover_targets(batch_dir, meta)

    # 1. Hard pre-checks before any mutation.
    errors = preflight_clean(worktrees, targets)
    if errors:
        print(
            json.dumps(
                {"disbanded": False, "reason": "preflight_failed", "errors": errors},
                ensure_ascii=False,
                indent=2,
            ),
            file=sys.stderr,
        )
        return 1

    # 2. Stop team via crewmoor team stop.
    rc, stop_out, stop_err = run_cmd([crewmoor, "team", "stop", str(team_dir)])
    if rc != 0:
        raise RuntimeError(f"crewmoor team stop failed (rc={rc}): {(stop_err or stop_out).strip()}")

    # 3. Verify Codex session_store bindings are ended.
    codex_checks = verify_codex_stores_ended(team_dir, crewmoor, checker, args.codex_store)

    # 4. Roll back only batch-created temporary `.agents/hooks.json` additions.
    reverted_hooks = rollback_hooks(meta.get("hook_records") or [])

    # 5. Remove worktrees via git worktree remove.
    removed_worktrees: list[str] = []
    existing_wts = [wt for wt in worktrees if wt.exists()]
    if existing_wts:
        repo = resolve_repo(meta, args.repo, existing_wts)
        for wt in existing_wts:
            rc_rm, out_rm, err_rm = run_cmd(["git", "-C", str(repo), "worktree", "remove", str(wt)])
            if rc_rm != 0:
                raise RuntimeError(f"git worktree remove failed ({wt}): {(err_rm or out_rm).strip()}")
            removed_worktrees.append(str(wt))

    # 6. Remove empty targets/<role>, targets/, and worktrees/ via rmdir only.
    removed_dirs: list[str] = []
    for target in targets:
        remove_empty_dir(target, removed_dirs)
    remove_empty_dir(batch_dir / "targets", removed_dirs)
    remove_empty_dir(batch_dir / "worktrees", removed_dirs)

    summary = {
        "disbanded": True,
        "team_dir": str(team_dir),
        "batch_dir": str(batch_dir),
        "team_stop": json.loads(stop_out) if stop_out.strip().startswith("{") else stop_out.strip(),
        "codex_store_checks": codex_checks,
        "reverted_hooks": reverted_hooks,
        "removed_worktrees": removed_worktrees,
        "removed_empty_dirs": removed_dirs,
        "archive_preserved": True,
    }
    print(json.dumps(summary, ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except Exception as exc:
        print(json.dumps({"disbanded": False, "error": str(exc)}, ensure_ascii=False), file=sys.stderr)
        raise SystemExit(1)
