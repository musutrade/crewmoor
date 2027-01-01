#!/usr/bin/env python3
"""Deterministic batch teardown for the CrewMoor four-role issue workflow.

Hard-validates batch/team ownership, presence and cleanliness of all four
worktrees and private targets/<role> directories, and unmodified temporary
hook files before calling `crewmoor team stop`; then verifies Codex
session_store bindings are ended, rolls back only batch-created temporary
`.agents/hooks.json` additions, removes worktrees and empty temp dirs, and
preserves the batch archive.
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
EXPECTED_ROLES = ("dispatcher", "dev", "audit", "release")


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


def load_required_json(path: Path, label: str, errors: list[str]) -> dict | None:
    if not path.is_file():
        errors.append(f"missing {label}: {path}")
        return None
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        errors.append(f"unreadable {label} ({path}): {exc}")
        return None
    if not isinstance(data, dict):
        errors.append(f"{label} must be a JSON object: {path}")
        return None
    return data


def verify_ownership(
    team_dir: Path,
    batch_dir: Path,
    meta: dict,
    team: dict,
    errors: list[str],
) -> tuple[list[Path], list[Path]]:
    meta_batch = meta.get("batch")
    team_name = team.get("team")
    if not meta_batch or meta_batch != team_name:
        errors.append(
            f"team/batch mismatch: team.json team={team_name!r}, batch-meta batch={meta_batch!r}"
        )
    meta_dir = meta.get("batch_dir")
    if not meta_dir or Path(meta_dir).resolve() != batch_dir:
        errors.append(
            f"batch directory mismatch: expected {batch_dir}, batch-meta has {meta_dir!r}"
        )
    team_roles = team.get("roles")
    meta_wts = meta.get("worktrees")
    meta_targets = meta.get("targets")
    if not isinstance(team_roles, list) or not team_roles:
        errors.append(f"team.json has no roles: {team_dir / 'team.json'}")
        return [], []
    if not isinstance(meta_wts, dict) or not isinstance(meta_targets, dict):
        errors.append("batch-meta.json missing worktrees or targets map")
        return [], []

    expected_roles = set(EXPECTED_ROLES)
    team_role_map = {
        r["role"]: r for r in team_roles if isinstance(r, dict) and isinstance(r.get("role"), str)
    }
    if (
        len(team_role_map) != len(team_roles)
        or set(team_role_map.keys()) != expected_roles
        or set(meta_wts.keys()) != expected_roles
        or set(meta_targets.keys()) != expected_roles
    ):
        errors.append(
            f"role set must equal {sorted(expected_roles)}: "
            f"team.json={sorted(team_role_map.keys())}, "
            f"worktrees={sorted(meta_wts.keys())}, targets={sorted(meta_targets.keys())}"
        )

    wt_root = batch_dir / "worktrees"
    target_root = batch_dir / "targets"
    if wt_root.is_symlink() or not wt_root.is_dir():
        errors.append(f"refusing missing or symlink worktrees root: {wt_root}")
        return [], []
    if target_root.is_symlink() or not target_root.is_dir():
        errors.append(f"refusing missing or symlink targets root: {target_root}")
        return [], []

    worktrees: list[Path] = []
    targets: list[Path] = []
    for role in EXPECTED_ROLES:
        role_cfg = team_role_map.get(role) or {}
        raw_wt = meta_wts.get(role)
        raw_target = meta_targets.get(role)
        role_cwd = role_cfg.get("cwd")
        expected_wt = wt_root / role
        expected_target = target_root / role

        if not raw_wt:
            errors.append(f"missing worktree entry for role {role}")
        else:
            wt_raw = Path(raw_wt)
            if wt_raw.is_symlink():
                errors.append(f"refusing symlink worktree directory for role {role}: {wt_raw}")
            elif not wt_raw.is_dir():
                errors.append(f"missing worktree directory for role {role}: {wt_raw}")
            elif wt_raw.resolve() != expected_wt:
                errors.append(
                    f"worktree path for role {role} must equal {expected_wt}, got {wt_raw}"
                )
            elif not role_cwd or Path(role_cwd).resolve() != expected_wt:
                errors.append(
                    f"worktree mismatch for role {role}: team.json cwd={role_cwd!r}, expected={expected_wt}"
                )
            else:
                worktrees.append(expected_wt)

        if not raw_target:
            errors.append(f"missing target entry for role {role}")
        else:
            target_raw = Path(raw_target)
            if target_raw.is_symlink():
                errors.append(f"refusing symlink target directory for role {role}: {target_raw}")
            elif not target_raw.is_dir():
                errors.append(f"missing target directory for role {role}: {target_raw}")
            elif target_raw.resolve() != expected_target:
                errors.append(
                    f"target path for role {role} must equal {expected_target}, got {target_raw}"
                )
            else:
                targets.append(expected_target)
    return worktrees, targets


def preflight_clean(worktrees: list[Path], targets: list[Path], errors: list[str]) -> None:
    for wt in worktrees:
        rc, out, err = run_cmd(["git", "-C", str(wt), "status", "--porcelain"])
        if rc != 0:
            errors.append(f"worktree git status failed ({wt}): {(err or out).strip()}")
        elif out.strip():
            errors.append(f"dirty worktree ({wt}): {out.strip()}")
    for target in targets:
        leftovers = sorted(p.name for p in target.iterdir())
        if leftovers:
            errors.append(f"non-empty target directory ({target}): {', '.join(leftovers[:10])}")


def verify_hook_record_target(rec: dict, approved_worktrees: set[Path]) -> tuple[Path | None, str | None]:
    raw_wt = rec.get("worktree")
    raw_hook = rec.get("hooks_path")
    if not raw_wt or not raw_hook:
        return None, f"incomplete hook record missing worktree or hooks_path: {rec!r}"
    wt = Path(raw_wt).resolve()
    if wt not in approved_worktrees:
        return None, f"hook record worktree is not an approved batch worktree: {raw_wt}"
    hooks_path = Path(raw_hook)
    expected_agents = wt / ".agents"
    expected_hook = expected_agents / "hooks.json"
    if (
        expected_agents.is_symlink()
        or expected_hook.is_symlink()
        or hooks_path.is_symlink()
        or hooks_path.parent.is_symlink()
    ):
        return None, f"refusing symlink hook path: {hooks_path}"
    if hooks_path.parent.resolve() != expected_agents or hooks_path.name != "hooks.json":
        return None, f"hook path does not match approved worktree hook file ({expected_hook}): {hooks_path}"
    return hooks_path, None


def expected_git_exclude(worktree: Path) -> tuple[Path | None, str | None]:
    rc, out, err = run_cmd(["git", "-C", str(worktree), "rev-parse", "--git-path", "info/exclude"])
    if rc != 0 or not out.strip():
        return None, f"git rev-parse --git-path info/exclude failed ({worktree}): {(err or out).strip()}"
    ex = Path(out.strip())
    if not ex.is_absolute():
        ex = worktree / ex
    return ex.resolve(), None


def verify_exclude_path(rec: dict, worktree: Path) -> tuple[Path | None, str | None]:
    if not rec.get("added_exclude"):
        return None, None
    raw_ex = rec.get("exclude_path")
    if not raw_ex:
        return None, f"hook record sets added_exclude without exclude_path: {rec!r}"
    ex_file = Path(raw_ex)
    if ex_file.is_symlink():
        return None, f"refusing symlink exclude_path: {ex_file}"
    expected, err = expected_git_exclude(worktree)
    if err is not None:
        return None, err
    assert expected is not None
    if ex_file.resolve() != expected:
        return None, f"exclude_path ({ex_file}) does not match git info/exclude ({expected})"
    return ex_file, None


def other_active_worktree_uses_hook(
    repo: Path,
    approved_worktrees: set[Path],
    batch_dir: Path,
    exclude_path: Path,
) -> bool:
    rc, out, _ = run_cmd(["git", "-C", str(repo), "worktree", "list", "--porcelain"])
    if rc == 0:
        for line in out.splitlines():
            if not line.startswith("worktree "):
                continue
            wt = Path(line[len("worktree ") :].strip()).resolve()
            if wt in approved_worktrees:
                continue
            hook = wt / ".agents" / "hooks.json"
            if hook.is_file() and not hook.is_symlink():
                try:
                    data = json.loads(hook.read_text(encoding="utf-8"))
                    if isinstance(data, dict) and HOOK_BLOCK_KEY in data:
                        return True
                except (OSError, json.JSONDecodeError):
                    return True
    batches_root = batch_dir.parent
    if batches_root.is_dir():
        for sibling in batches_root.iterdir():
            if sibling.resolve() == batch_dir or not sibling.is_dir():
                continue
            meta_file = sibling / "config" / "batch-meta.json"
            if not meta_file.is_file():
                continue
            try:
                other = json.loads(meta_file.read_text(encoding="utf-8"))
            except (OSError, json.JSONDecodeError):
                continue
            if other.get("status") not in ("ready", "preparing"):
                continue
            for hrec in other.get("hook_records") or []:
                raw_ex = hrec.get("exclude_path")
                if hrec.get("added_exclude") and raw_ex and Path(raw_ex).resolve() == exclude_path.resolve():
                    if any(Path(p).is_dir() for p in (other.get("worktrees") or {}).values()):
                        return True
    return False


def preflight_hooks(
    hook_records: list[dict],
    approved_worktrees: set[Path],
    errors: list[str],
) -> None:
    for rec in hook_records:
        hooks_path, err = verify_hook_record_target(rec, approved_worktrees)
        if err is not None:
            errors.append(err)
            continue
        assert hooks_path is not None
        wt = Path(rec["worktree"]).resolve()
        _, ex_err = verify_exclude_path(rec, wt)
        if ex_err is not None:
            errors.append(ex_err)
            continue
        if rec.get("action") == "unchanged":
            continue
        if not hooks_path.exists():
            continue
        if not hooks_path.is_file():
            errors.append(f"invalid hook file location: {hooks_path}")
            continue
        expected = rec.get("written_content")
        current = hooks_path.read_text(encoding="utf-8")
        if expected is None or current != expected:
            errors.append(
                f"hook file was modified after preparation ({hooks_path}); refusing to discard user edits"
            )


def verify_codex_stores_ended(
    team_dir: Path,
    team: dict,
    crewmoor: str,
    checker: str,
    override_store: Path | None,
) -> list[dict]:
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
            raise RuntimeError(f"role {role} context.json missing instance id")
        rc, out, err = run_cmd([crewmoor, "feedback", "show", str(registry), str(instance), "--summary"])
        if rc != 0 or not out.strip():
            raise RuntimeError(
                f"crewmoor feedback show failed for {role} (rc={rc}): {(err or out).strip()}"
            )
        try:
            fb = json.loads(out)
        except json.JSONDecodeError as exc:
            raise RuntimeError(f"invalid feedback show JSON for {role}: {exc}") from exc
        if not isinstance(fb, dict):
            raise RuntimeError(f"feedback show output for {role} must be a JSON object")
        session_id = fb.get("native_session")
        if not session_id:
            for ev in fb.get("events") or []:
                if (
                    ev.get("source") == "native-hook"
                    and ev.get("event") == "SessionStart"
                    and ev.get("native_session_id")
                ):
                    session_id = ev["native_session_id"]
                    break
        if not session_id:
            session_id = (
                ((fb.get("context") or {}).get("registration") or {}).get("native_session_id")
            )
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
            raise RuntimeError(
                f"Codex session_store for {role} ({session_id}) is still active after team stop"
            )
        checked.append(
            {
                "role": role,
                "store": store,
                "session": session_id,
                "status": "ended",
                "revision": state.get("revision"),
            }
        )
    return checked


def rollback_hooks(
    hook_records: list[dict],
    approved_worktrees: set[Path],
    repo: Path,
    batch_dir: Path,
) -> list[str]:
    reverted: list[str] = []
    for rec in hook_records:
        hooks_path, err = verify_hook_record_target(rec, approved_worktrees)
        if err is not None:
            raise RuntimeError(f"hook rollback refused: {err}")
        assert hooks_path is not None
        wt = Path(rec["worktree"]).resolve()
        ex_file, ex_err = verify_exclude_path(rec, wt)
        if ex_err is not None:
            raise RuntimeError(f"exclude rollback refused: {ex_err}")
        action = rec.get("action")
        if action == "unchanged":
            continue
        if hooks_path.is_file():
            expected = rec.get("written_content")
            if expected is None or hooks_path.read_text(encoding="utf-8") != expected:
                raise RuntimeError(f"hook file changed before rollback: {hooks_path}")
            if action == "created" or rec.get("created_file"):
                hooks_path.unlink()
                reverted.append(str(hooks_path))
            elif action == "merged":
                original = rec.get("original_content")
                if original is None:
                    raise RuntimeError(f"missing original_content for merged hook: {hooks_path}")
                hooks_path.write_text(original, encoding="utf-8")
                reverted.append(f"restored:{hooks_path}")
        if rec.get("created_dir"):
            agents_dir = hooks_path.parent
            if agents_dir.is_dir() and not agents_dir.is_symlink() and not any(agents_dir.iterdir()):
                agents_dir.rmdir()
        if ex_file is not None and ex_file.is_file():
            if other_active_worktree_uses_hook(repo, approved_worktrees, batch_dir, ex_file):
                reverted.append(f"exclude-retained:{ex_file}")
            else:
                entry = rec.get("exclude_entry", ".agents/hooks.json")
                lines = ex_file.read_text(encoding="utf-8").splitlines()
                new_lines = [line for line in lines if line != entry]
                ex_file.write_text(("\n".join(new_lines) + "\n") if new_lines else "", encoding="utf-8")
                reverted.append(f"exclude:{ex_file}")
    return reverted


def resolve_repo(meta: dict, override: Path | None) -> Path:
    if override is not None:
        return override.resolve()
    if meta.get("repo"):
        return Path(meta["repo"]).resolve()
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

    # 1. Hard pre-checks before ANY mutation or `team stop` call.
    errors: list[str] = []
    meta = load_required_json(batch_dir / "config" / "batch-meta.json", "batch-meta.json", errors)
    team = load_required_json(team_dir / "team.json", "team.json", errors)
    worktrees: list[Path] = []
    targets: list[Path] = []
    approved_worktrees: set[Path] = set()
    if meta is not None and team is not None:
        worktrees, targets = verify_ownership(team_dir, batch_dir, meta, team, errors)
        approved_worktrees = set(worktrees)
        preflight_clean(worktrees, targets, errors)
        preflight_hooks(meta.get("hook_records") or [], approved_worktrees, errors)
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

    assert meta is not None and team is not None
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

    # 2. Stop team via crewmoor team stop.
    rc, stop_out, stop_err = run_cmd([crewmoor, "team", "stop", str(team_dir)])
    if rc != 0:
        raise RuntimeError(f"crewmoor team stop failed (rc={rc}): {(stop_err or stop_out).strip()}")

    # 3. Verify Codex session_store bindings are ended (fail preserves hooks/worktrees).
    codex_checks = verify_codex_stores_ended(team_dir, team, crewmoor, checker, args.codex_store)

    # 4. Roll back only batch-created temporary `.agents/hooks.json` additions.
    repo = resolve_repo(meta, args.repo)
    reverted_hooks = rollback_hooks(meta.get("hook_records") or [], approved_worktrees, repo, batch_dir)

    # 5. Remove worktrees via git worktree remove.
    removed_worktrees: list[str] = []
    for wt in worktrees:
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
