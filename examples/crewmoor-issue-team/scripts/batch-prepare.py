#!/usr/bin/env python3
"""Deterministic batch preparation for the CrewMoor four-role issue workflow.

Creates the batch directory, four isolated Git worktrees, private target dirs,
per-role tool-rule-hook policies (validated with static + synthetic PreToolUse
checks), Antigravity workspace hook entries, brief.md, app-target.toml (core),
and team.toml via `crewmoor team generate`.
"""
from __future__ import annotations

import argparse
from datetime import date
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import sys

SKILL_DIR = Path(__file__).resolve().parent.parent
HOOK_BLOCK_KEY = "crewmoor-tool-rule-hook-v1"
DEFAULT_CODEX_STORE = (
    Path.home()
    / ".codex/plugins/data/tool-rule-hook-tool-rule-hook-local/tool-rule-hook"
)


def run_cmd(
    argv: list[str],
    *,
    cwd: Path | None = None,
    stdin_text: str | None = None,
    env: dict[str, str] | None = None,
    timeout: float = 30.0,
) -> tuple[int, str, str]:
    proc = subprocess.run(
        argv,
        cwd=str(cwd) if cwd else None,
        input=stdin_text,
        text=True,
        capture_output=True,
        env=env,
        timeout=timeout,
    )
    return proc.returncode, proc.stdout, proc.stderr


def must_run(
    argv: list[str],
    *,
    cwd: Path | None = None,
    stdin_text: str | None = None,
    env: dict[str, str] | None = None,
    label: str = "command",
) -> str:
    rc, out, err = run_cmd(argv, cwd=cwd, stdin_text=stdin_text, env=env)
    if rc != 0:
        detail = (err or out).strip()
        raise RuntimeError(f"{label} failed (rc={rc}): {detail}")
    return out


def default_crewmoor() -> str:
    return shutil.which("crewmoor") or str(Path.home() / ".local/bin/crewmoor")


def default_checker() -> str:
    return (
        os.environ.get("TOOL_RULE_HOOK_EXECUTABLE")
        or shutil.which("tool-rule-hook")
        or str(Path.home() / ".local/opt/tool-rule-hook/bin/tool-rule-hook")
    )


def sanitize_name(raw: str, max_len: int = 24) -> str:
    slug = re.sub(r"[^a-z0-9-]+", "-", raw.lower()).strip("-")
    slug = re.sub(r"-{2,}", "-", slug)
    slug = slug[:max_len].strip("-")
    if not slug or not re.fullmatch(r"[a-z0-9](?:[a-z0-9-]{0,22}[a-z0-9])?", slug):
        raise ValueError(f"invalid team/batch name: {raw!r}")
    return slug


def default_batch_name(repo_name: str, issue: int, iso_date: str) -> str:
    prefix = re.sub(r"[^a-z0-9]", "", repo_name.lower())[:4] or "cm"
    stamp = iso_date.replace("-", "")
    return sanitize_name(f"{prefix}{issue}-{stamp}")


def load_json(path: Path) -> dict | list:
    return json.loads(path.read_text(encoding="utf-8"))


def load_project_contract(repo: Path) -> tuple[dict, str]:
    repo_contract = repo / ".crewmoor" / "project.json"
    if repo_contract.is_file():
        return load_json(repo_contract), str(repo_contract)
    skill_contract = SKILL_DIR / "references" / "projects" / f"{repo.name}.json"
    if skill_contract.is_file():
        return load_json(skill_contract), str(skill_contract)
    return {}, "none"


def detect_contact() -> dict:
    if os.environ.get("HC_TERMINAL_ID"):
        term = os.environ["HC_TERMINAL_ID"]
        sock = os.environ.get("HC_TERMINAL_SOCKET", "")
        hint = (
            f"HC_SOCKET={shlex.quote(sock)} hc send {term} \"<message>\""
            if sock
            else f"hc send {term} \"<message>\""
        )
        return {
            "runtime": "core",
            "terminal_id": term,
            "socket": sock,
            "command_hint": hint,
        }
    if os.environ.get("HERDR_PANE_ID"):
        pane = os.environ["HERDR_PANE_ID"]
        return {
            "runtime": "tui",
            "pane_id": pane,
            "socket": os.environ.get("HERDR_SOCKET_PATH", ""),
            "command_hint": f"herdr agent prompt {pane} \"<message>\"",
        }
    return {"runtime": "unknown", "command_hint": "report to configurator"}


def check_repo_baseline(
    repo: Path,
    allow_dirty: bool,
    expected_base: str | None = None,
) -> str:
    inside = must_run(
        ["git", "-C", str(repo), "rev-parse", "--is-inside-work-tree"],
        label="git check",
    ).strip()
    if inside != "true":
        raise RuntimeError(f"not a git work tree: {repo}")
    status = must_run(["git", "-C", str(repo), "status", "--porcelain"], label="git status").strip()
    if status and not allow_dirty:
        raise RuntimeError(
            f"main repository has uncommitted changes; pass --allow-dirty-main to read HEAD only:\n{status}"
        )
    head_sha = must_run(["git", "-C", str(repo), "rev-parse", "HEAD"], label="git rev-parse HEAD").strip()
    if expected_base:
        expected_sha = must_run(
            ["git", "-C", str(repo), "rev-parse", "--verify", f"{expected_base}^{{commit}}"],
            label="git expected base",
        ).strip()
        if head_sha != expected_sha:
            raise RuntimeError(
                f"main repository HEAD ({head_sha}) differs from expected base {expected_base} ({expected_sha})"
            )
    if not allow_dirty:
        rc, upstream_ref, _ = run_cmd(
            ["git", "-C", str(repo), "rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"]
        )
        upstream = upstream_ref.strip()
        if rc == 0 and upstream:
            upstream_sha = must_run(
                ["git", "-C", str(repo), "rev-parse", upstream],
                label="git upstream rev-parse",
            ).strip()
            if head_sha != upstream_sha:
                raise RuntimeError(
                    f"main repository HEAD ({head_sha}) is not synchronized with upstream {upstream} ({upstream_sha}); sync main first or pass --allow-dirty-main"
                )
    return head_sha


def fetch_issue(
    repo: Path,
    issue_num: int,
    issue_json_file: Path | None,
    github_repo: str | None,
) -> dict:
    if issue_json_file is not None:
        data = load_json(issue_json_file)
    else:
        cmd = ["gh", "issue", "view", str(issue_num), "--json", "number,title,body,url,state,comments"]
        if github_repo:
            cmd.extend(["--repo", github_repo])
        data = json.loads(must_run(cmd, cwd=repo, label="gh issue view"))
    if not isinstance(data, dict) or not str(data.get("title", "")).strip():
        raise RuntimeError("issue snapshot is empty or missing title")
    if "number" in data and data["number"] is not None:
        if int(data["number"]) != issue_num:
            raise RuntimeError(
                f"issue snapshot number ({data['number']}) does not match requested --issue {issue_num}"
            )
    else:
        data["number"] = issue_num
    return data


def render_issue_markdown(issue: dict) -> str:
    lines = [
        f"# Issue #{issue.get('number')}: {issue.get('title')}",
        "",
        f"- URL: {issue.get('url', '-')}",
        f"- State: {issue.get('state', '-')}",
        f"- Comments: {len(issue.get('comments') or [])}",
        "",
        str(issue.get("body") or "").strip(),
    ]
    for idx, comment in enumerate(issue.get("comments") or [], start=1):
        author = (comment.get("author") or {}).get("login") or "unknown"
        lines.extend(["", f"## Comment #{idx} ({author})", "", str(comment.get("body") or "").strip()])
    return "\n".join(lines).rstrip() + "\n"


def parse_allow_specs(specs: list[str]) -> list[list[str]]:
    result: list[list[str]] = []
    for raw in specs:
        text = raw.strip()
        if not text:
            continue
        if text.startswith("["):
            parsed = json.loads(text)
            if not isinstance(parsed, list) or not all(isinstance(x, str) and x for x in parsed):
                raise ValueError(f"invalid --allow JSON argv: {raw}")
            argv = parsed
        else:
            argv = shlex.split(text)
            if not argv:
                raise ValueError(f"empty --allow command: {raw}")
        if argv not in result:
            result.append(argv)
    return result


def substitute_placeholders(value: object, role_cwd: str) -> object:
    role_web = str(Path(role_cwd) / "web")
    if isinstance(value, str):
        return value.replace("{{ROLE_CWD}}", role_cwd).replace("{{ROLE_WEB}}", role_web)
    if isinstance(value, list):
        return [substitute_placeholders(item, role_cwd) for item in value]
    if isinstance(value, dict):
        return {k: substitute_placeholders(v, role_cwd) for k, v in value.items()}
    return value


def build_role_rules(
    role_name: str,
    role_cwd: Path,
    contract: dict,
    extra_allow: list[list[str]],
) -> dict:
    asset = "release-rules.json" if role_name == "release" else "restricted-rules.json"
    doc = substitute_placeholders(load_json(SKILL_DIR / "assets" / asset), str(role_cwd))
    assert isinstance(doc, dict)
    if role_name != "release":
        overrides = contract.get("restricted_rules_overrides") or {}
        remove_prefixes = overrides.get("remove_argv_prefixes") or []
        entries = [
            entry
            for entry in doc.get("entries", [])
            if not any(
                entry.get("argv", [])[: len(prefix)] == prefix
                for prefix in remove_prefixes
            )
        ]
        existing_argvs = {tuple(e.get("argv", [])) for e in entries}
        for raw_extra in overrides.get("extra_entries") or []:
            extra = substitute_placeholders(raw_extra, str(role_cwd))
            assert isinstance(extra, dict)
            key = tuple(extra.get("argv", []))
            if key and key not in existing_argvs:
                entries.append(extra)
                existing_argvs.add(key)
        doc["entries"] = entries
        if role_name in ("dev", "audit"):
            allow = list(doc.get("allow") or [])
            contract_allow = overrides.get("extra_allow") or []
            for raw_argv in [*contract_allow, *extra_allow]:
                argv = substitute_placeholders(raw_argv, str(role_cwd))
                if isinstance(argv, list) and argv not in allow:
                    allow.append(argv)
            doc["allow"] = allow
    return doc


def resolve_probes(contract: dict, role_name: str) -> list[dict]:
    probes_cfg = contract.get("preflight_probes") or {}
    key = "release" if role_name == "release" else "restricted"
    probes = probes_cfg.get(key)
    if probes:
        return list(probes)
    if role_name == "release":
        return [
            {"command": "cargo clean --help", "expect": "deny"},
            {"command": "cargo test --help", "expect": "allow"},
        ]
    return [{"command": "cargo test --help", "expect": "deny"}]


def validate_and_probe_rules(
    checker: str,
    role_name: str,
    agent: str,
    role_cwd: Path,
    rules_path: Path,
    contract: dict,
) -> list[dict]:
    must_run([checker, "validate", str(rules_path)], label=f"validate rules ({role_name})")
    probes = resolve_probes(contract, role_name)
    sim_env = {k: v for k, v in os.environ.items() if not k.startswith("TOOL_RULE_HOOK_")}
    sim_env["TOOL_RULE_HOOK_RULES"] = str(rules_path)
    results = []
    for probe in probes:
        cmd_text = probe["command"]
        expect = probe["expect"]
        if agent == "antigravity":
            payload = {
                "hookEventName": "PreToolUse",
                "cwd": str(role_cwd),
                "toolCall": {"name": "run_command", "args": {"CommandLine": cmd_text}},
            }
            out = must_run(
                [checker, "antigravity-hook"],
                stdin_text=json.dumps(payload),
                env=sim_env,
                label=f"synthetic agy probe ({role_name})",
            )
            resp = json.loads(out) if out.strip() else {}
            denied = resp.get("decision") == "deny"
        else:
            payload = {
                "hook_event_name": "PreToolUse",
                "cwd": str(role_cwd),
                "tool_name": "Bash",
                "tool_input": {"command": cmd_text},
            }
            out = must_run(
                [checker, "hook"],
                stdin_text=json.dumps(payload),
                env=sim_env,
                label=f"synthetic codex probe ({role_name})",
            )
            resp = json.loads(out) if out.strip() else {}
            denied = (resp.get("hookSpecificOutput") or {}).get("permissionDecision") == "deny"
        actual = "deny" if denied else "allow"
        if actual != expect:
            raise RuntimeError(
                f"synthetic PreToolUse mismatch for {role_name} ({cmd_text!r}): expected {expect}, got {actual}"
            )
        results.append({"command": cmd_text, "expect": expect, "actual": actual})
    return results


def posix_single_quote(value: str) -> str:
    return "'" + value.replace("'", "'\\''") + "'"


def ensure_inside_worktree(worktree: Path, target: Path, label: str) -> None:
    if target.is_symlink():
        raise RuntimeError(f"refusing symlink {label}: {target}")
    wt_real = worktree.resolve()
    if target.exists():
        real = target.resolve()
        try:
            real.relative_to(wt_real)
        except ValueError as exc:
            raise RuntimeError(f"refusing {label} outside worktree: {target}") from exc


def ensure_local_exclude(worktree: Path, entry: str) -> tuple[bool, str]:
    rc, _, _ = run_cmd(["git", "-C", str(worktree), "check-ignore", "-q", entry])
    if rc == 0:
        return False, ""
    raw_exclude = must_run(
        ["git", "-C", str(worktree), "rev-parse", "--git-path", "info/exclude"],
        label="git info/exclude",
    ).strip()
    ex_file = Path(raw_exclude)
    if not ex_file.is_absolute():
        ex_file = (worktree / ex_file).resolve()
    ex_file.parent.mkdir(parents=True, exist_ok=True)
    raw_text = ex_file.read_text(encoding="utf-8") if ex_file.is_file() else ""
    existing_lines = raw_text.splitlines()
    if entry in existing_lines:
        return False, ""
    with ex_file.open("a", encoding="utf-8") as handle:
        if raw_text and not raw_text.endswith("\n"):
            handle.write("\n")
        handle.write(f"{entry}\n")
    return True, str(ex_file)


def merge_antigravity_hook(worktree: Path, checker: str) -> dict:
    agents_dir = worktree / ".agents"
    hooks_path = agents_dir / "hooks.json"
    ensure_inside_worktree(worktree, agents_dir, ".agents directory")
    ensure_inside_worktree(worktree, hooks_path, ".agents/hooks.json")

    desired_block = {
        "PreToolUse": [
            {
                "matcher": "^run_command$",
                "hooks": [
                    {
                        "type": "command",
                        "command": f"{posix_single_quote(checker)} antigravity-hook",
                        "timeout": 10,
                    }
                ],
            }
        ]
    }

    if hooks_path.exists():
        if not hooks_path.is_file():
            raise RuntimeError(f"existing {hooks_path} is not a regular file")
        original_content = hooks_path.read_text(encoding="utf-8")
        doc = json.loads(original_content)
        if not isinstance(doc, dict):
            raise RuntimeError(f"existing {hooks_path} must be a JSON object")
        if HOOK_BLOCK_KEY in doc:
            if doc[HOOK_BLOCK_KEY] == desired_block:
                return {
                    "action": "unchanged",
                    "worktree": str(worktree),
                    "hooks_path": str(hooks_path),
                    "created_dir": False,
                    "created_file": False,
                    "block_key": HOOK_BLOCK_KEY,
                    "original_content": original_content,
                    "written_content": original_content,
                    "added_exclude": False,
                    "exclude_path": "",
                    "exclude_entry": ".agents/hooks.json",
                }
            raise RuntimeError(
                f"conflicting {HOOK_BLOCK_KEY} block already exists in {hooks_path}; refusing to overwrite"
            )
        rc_tracked, _, _ = run_cmd(
            ["git", "-C", str(worktree), "ls-files", "--error-unmatch", ".agents/hooks.json"]
        )
        if rc_tracked == 0:
            raise RuntimeError(
                f"tracked {hooks_path} lacks {HOOK_BLOCK_KEY}; refusing to dirty worktree"
            )
        doc[HOOK_BLOCK_KEY] = desired_block
        written_content = json.dumps(doc, ensure_ascii=False, indent=2) + "\n"
        hooks_path.write_text(written_content, encoding="utf-8")
        added_exclude, exclude_path = ensure_local_exclude(worktree, ".agents/hooks.json")
        return {
            "action": "merged",
            "worktree": str(worktree),
            "hooks_path": str(hooks_path),
            "created_dir": False,
            "created_file": False,
            "block_key": HOOK_BLOCK_KEY,
            "original_content": original_content,
            "written_content": written_content,
            "added_exclude": added_exclude,
            "exclude_path": exclude_path,
            "exclude_entry": ".agents/hooks.json",
        }

    created_dir = not agents_dir.exists()
    agents_dir.mkdir(parents=True, exist_ok=True)
    written_content = json.dumps({HOOK_BLOCK_KEY: desired_block}, ensure_ascii=False, indent=2) + "\n"
    hooks_path.write_text(written_content, encoding="utf-8")
    added_exclude, exclude_path = ensure_local_exclude(worktree, ".agents/hooks.json")
    return {
        "action": "created",
        "worktree": str(worktree),
        "hooks_path": str(hooks_path),
        "created_dir": created_dir,
        "created_file": True,
        "block_key": HOOK_BLOCK_KEY,
        "original_content": None,
        "written_content": written_content,
        "added_exclude": added_exclude,
        "exclude_path": exclude_path,
        "exclude_entry": ".agents/hooks.json",
    }


def write_meta(meta_path: Path, payload: dict) -> None:
    meta_path.write_text(json.dumps(payload, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")


def toml_escape(value: str) -> str:
    return json.dumps(value, ensure_ascii=False)


def build_initial_prompt(
    role_cfg: dict,
    batch_dir: Path,
    repo: Path,
    branch: str,
    base_sha: str,
    issue_num: int,
    contact: dict,
) -> str:
    role = role_cfg["role"]
    target_dir = batch_dir / "targets" / role
    parts = [
        role_cfg["startup_message"],
        f"本批次目录为 {batch_dir}，任务简报为 {batch_dir / 'brief.md'}（仓库 {repo}，分支 {branch}，基线 {base_sha}，处理 Issue #{issue_num}），",
        f"当前角色规则为 {batch_dir / 'rules' / f'{role}.json'}，私有 CARGO_TARGET_DIR={target_dir}。",
    ]
    if role == "dispatcher":
        parts.append(
            f"配置方联系入口：{contact.get('command_hint', '配置方')}；worker 空闲压缩由你执行 crewmoor team compact，你自己空闲前联系配置方。"
        )
    agy_restriction = (
        "，禁用 invoke_subagent、run_workflow 和 swarm"
        if role_cfg["agent"] == "antigravity"
        else ""
    )
    parts.append(
        f"本轮仅做初始化：先读 brief.md、issues 文件及当前角色规则，核对任务、分支、规则和状态，交接前不做业务、不轮询，不要启用 Stop That Shit{agy_restriction}；首个业务轮次前先执行 brief.md 规定的无副作用前置自检探针。"
    )
    prompt = " ".join(p.strip() for p in parts).replace("\n", " ").replace("\r", " ")
    if len(prompt.encode("utf-8")) > 4096:
        raise RuntimeError(f"initial_prompt for {role} exceeds 4096 UTF-8 bytes")
    return prompt


def render_team_template(
    *,
    batch: str,
    issue_num: int,
    runtime: str,
    tui_socket: str | None,
    app_target: Path | None,
    feedback_registry: Path,
    roles: list[dict],
    batch_dir: Path,
    repo: Path,
    branch: str,
    base_sha: str,
    checker: str,
    codex_store: Path | None,
    contact: dict,
) -> str:
    lines = [
        f"team = {toml_escape(batch)}",
        f"task = {toml_escape(f'issue-{issue_num}')}",
        f"runtime = {toml_escape(runtime)}",
        f"feedback_registry = {toml_escape(str(feedback_registry))}",
        'evidence = "native"',
        'dispatcher = "dispatcher"',
    ]
    if runtime == "core":
        assert app_target is not None
        lines.append(f"app_target = {toml_escape(str(app_target))}")
    else:
        assert tui_socket is not None
        lines.extend(["", "[host]", f"socket = {toml_escape(tui_socket)}"])
    for role_cfg in roles:
        role = role_cfg["role"]
        agent = role_cfg["agent"]
        wt = batch_dir / "worktrees" / role
        rules_path = batch_dir / "rules" / f"{role}.json"
        prompt = build_initial_prompt(role_cfg, batch_dir, repo, branch, base_sha, issue_num, contact)
        args_toml = ", ".join(toml_escape(a) for a in role_cfg.get("agent_args", []))
        lines.extend(
            [
                "",
                "[[roles]]",
                f"role = {toml_escape(role)}",
                f"cwd = {toml_escape(str(wt))}",
                f"agent = {toml_escape(agent)}",
                f"agent_args = [{args_toml}]",
                f"trust_cwd = {'true' if role_cfg.get('trust_cwd') else 'false'}",
                f"initial_prompt = {toml_escape(prompt)}",
                f"message_constraint = {toml_escape(role_cfg['message_constraint'])}",
                "",
                "[roles.tool_policy]",
                f"checker = {toml_escape(checker)}",
                f"rules = {toml_escape(str(rules_path))}",
            ]
        )
        if agent == "codex" and codex_store is not None:
            lines.append(f"session_store = {toml_escape(str(codex_store))}")
    return "\n".join(lines) + "\n"


def format_probe_summary(contract: dict) -> list[str]:
    restricted = resolve_probes(contract, "dev")
    release = resolve_probes(contract, "release")
    r_text = "、".join(f"`{p['command']}` 预期 `{p['expect']}`" for p in restricted)
    rel_text = "、".join(f"`{p['command']}` 预期 `{p['expect']}`" for p in release)
    return [
        f"- 受限角色（`dispatcher`/`dev`/`audit`）前置探针：{r_text}。",
        f"- 发布角色（`release`）前置探针：{rel_text}。",
    ]


def format_profile_gates(profile_name: str, profile: dict, contract: dict) -> list[str]:
    lines = [
        f"- 授权阶段链：`{' -> '.join(profile['stages'])}`（终点 `{profile['terminal_stage']}`）。",
        "- 强制卡点 1：`audit` PASS 且 `release` 本地完整门禁 PASS 后暂停推送与开 PR，回调配置方独立验收。",
    ]
    if profile_name == "local":
        lines.append("- 本档位为 `local`：在配置方完成卡点 1 验收后收口停下，不推送远端、不开 PR、不执行本机发布。")
    elif profile_name == "pr":
        lines.append("- 本档位为 `pr`：获卡点 1 放行后推分支、开 PR 并等待 CI 全绿后停下汇报，不自动合并、不执行本机发布。")
    else:
        local_rel = contract.get("local_release") or {}
        rel_note = (
            "并按项目契约执行本机发布与双路径 SHA256 核验"
            if local_rel.get("enabled")
            else "（本项目未定义本机发布步骤）"
        )
        lines.append(
            f"- 本档位为 `full`：CI 全绿后 `--squash` 合并（禁 `--delete-branch`，合并后单独删远端分支）{rel_note}。"
        )
        lines.append(
            "- 强制卡点 2：合并与适用本机发布完成后回调配置方核验，获清理指令后各角色清空私有 `targets/<role>` 并核对 worktree 干净，由配置方执行 `batch-disband.py`。"
        )
    return lines


def render_brief(
    *,
    batch: str,
    iso_date: str,
    repo: Path,
    base_sha: str,
    branch: str,
    issue: dict,
    profile_name: str,
    profiles_doc: dict,
    contract: dict,
    contract_source: str,
    batch_dir: Path,
    contact: dict,
    extra_allow: list[list[str]],
) -> str:
    profile = profiles_doc["profiles"][profile_name]
    issue_num = issue.get("number")
    title = issue.get("title")
    allow_lines = [f"  - `{' '.join(a)}`" for a in extra_allow] or [
        "  - （按需报调度由配置方通过 `crewmoor team allow-rule` 精确放行）"
    ]
    gate_lines = [
        f"- **{g['name']}**：`{g['command']}`" + ("（干净子环境）" if g.get("clean_env") else "")
        for g in (contract.get("full_gates") or [])
    ] or ["- 按目标仓库标准完整门禁执行。"]
    return "\n".join(
        [
            f"# CrewMoor 批次任务简报：`{batch}`",
            "",
            f"- **绝对日期**：{iso_date}",
            f"- **目标仓库**：`{repo}`",
            f"- **基线提交（`base`）**：`{base_sha}`",
            f"- **开发分支**：`{branch}`",
            f"- **交付档位**：`{profile_name}`（{profile['label']}；终点 `{profile['terminal_stage']}`）",
            f"- **项目契约来源**：`{contract_source}`",
            f"- **Issue 快照**：`{batch_dir / 'issues' / f'{issue_num}.md'}`（Issue **#{issue_num}**：`{title}`）",
            f"- **配置方联系入口**：`{contact.get('command_hint', '配置方')}`",
            "",
            "## 独立工作树与私有 `CARGO_TARGET_DIR`",
            "",
            f"- `dispatcher`：`{batch_dir / 'worktrees/dispatcher'}`（detached，`CARGO_TARGET_DIR={batch_dir / 'targets/dispatcher'}`）",
            f"- `dev`：`{batch_dir / 'worktrees/dev'}`（分支 `{branch}`，`CARGO_TARGET_DIR={batch_dir / 'targets/dev'}`）",
            f"- `audit`：`{batch_dir / 'worktrees/audit'}`（detached 只读，`CARGO_TARGET_DIR={batch_dir / 'targets/audit'}`）",
            f"- `release`：`{batch_dir / 'worktrees/release'}`（detached 不改源码，`CARGO_TARGET_DIR={batch_dir / 'targets/release'}`）",
            "",
            "## 预放行定向命令与完整门禁",
            "",
            "- 预放行定向命令（`dev` / `audit`）：",
            *allow_lines,
            "- 完整门禁（仅 `release` 执行）：",
            *gate_lines,
            "",
            "## 首轮前置自检（Inline Pre-flight Probe）、交付档位与共同约束",
            "",
            "- 每个角色在首个业务命令前，本轮首个工具调用必须先执行下列无副作用探针；未按预期拒绝立即停机报配置方，确认生效后同轮推进业务并在交接回执附实证：",
            *format_probe_summary(contract),
            "- 开发交接必验 CRAP：凡目标仓库设有 CRAP 门禁（如 `CRAP <= 10`），`dev` 在交接送审前必须完成本次新增/修改范围的 CRAP 校验并在交接回执附上命令与达标结果（禁止用 `--base HEAD` 清空变更或跳过；缺白名单报 `dispatcher` 由配置方 `crewmoor team allow-rule` 放行）；未附 CRAP 达标实证不得转交 `audit`。",
            "- 防无声卡死双端规程：`dispatcher` 每次派单进入等待前必须挂一次性原生条件看门狗 `schedule(DurationSeconds=600~1200, TimerCondition=\"any\", Prompt=...)`（`TimerCondition=\"any\"` 不会被终端消息或 `CM-` 票据自动取消，收到回复、进入卡点、压缩或解散待命前必须显式 `manage_task(kill)` 清理；超时被唤醒后用零写入 `crewmoor team status` 与 `message query` 巡检并敲醒卡滞 worker 或报配置方）；Antigravity 角色执行可能转后台的 `run_command` 必设 `NotificationTimeoutSeconds` 且非交互命令加 `< /dev/null`，一次性超时提醒后若无新输出立即 `manage_task(kill)`，确需继续等待必挂 `schedule(DurationSeconds=300, TimerCondition=\"any\")` 复查。",
            "- 按 `crewmoor-team-flow` 全员默认优先通过 `stdin` 管道（`crewmoor message send --compact \"$BINDING\" -`）单次主动交接（仅超长正文或确需留存草稿时落消息文件），不轮询；`reply_to` 填原请求消息 ID；严禁派生子会话，Antigravity 禁用 `invoke_subagent`、`run_workflow` 和 `swarm`，不启用 Stop That Shit。",
            *format_profile_gates(profile_name, profile, contract),
            "",
        ]
    )


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", required=True, type=Path, help="Target git repository path")
    parser.add_argument("--issue", required=True, type=int, help="GitHub Issue number")
    parser.add_argument("--batch", help="Batch/team name (1-24 chars, lowercase/digits/hyphen)")
    parser.add_argument("--branch", help="Development branch name (default: feat/issue-<N>)")
    parser.add_argument("--profile", choices=["full", "pr", "local"], default="full")
    parser.add_argument("--runtime", choices=["core", "tui"], default="core")
    parser.add_argument("--tui-socket", type=Path, help="Existing Herdr TUI socket (runtime=tui)")
    parser.add_argument(
        "--allow",
        action="append",
        default=[],
        help="Exact argv (JSON array or command) to pre-allow for dev/audit",
    )
    parser.add_argument("--crewmoor", default=default_crewmoor())
    parser.add_argument("--checker", default=default_checker())
    parser.add_argument("--codex-store", type=Path, default=DEFAULT_CODEX_STORE)
    parser.add_argument("--no-codex-store", action="store_true")
    parser.add_argument("--state-root", type=Path, default=Path.home() / ".local/state/crewmoor")
    parser.add_argument("--feedback-registry", type=Path)
    parser.add_argument(
        "--issue-json-file",
        type=Path,
        help="Read issue JSON from local file (offline/test mode)",
    )
    parser.add_argument("--github-repo", help="Explicit OWNER/REPO for gh issue view")
    parser.add_argument("--expected-base", help="Optional expected baseline commit/ref SHA")
    parser.add_argument("--allow-dirty-main", action="store_true")
    parser.add_argument("--date", default=date.today().isoformat(), help="Absolute YYYY-MM-DD date")
    args = parser.parse_args(argv)

    repo = args.repo.resolve()
    if args.runtime == "tui" and not args.tui_socket:
        parser.error("--tui-socket is required when --runtime tui")

    base_sha = check_repo_baseline(repo, args.allow_dirty_main, args.expected_base)
    contract, contract_source = load_project_contract(repo)
    profiles_doc = load_json(SKILL_DIR / "references" / "delivery-profiles.json")
    roles = load_json(SKILL_DIR / "references" / "roles.json")
    assert isinstance(profiles_doc, dict) and isinstance(roles, list)

    batch = sanitize_name(args.batch) if args.batch else default_batch_name(repo.name, args.issue, args.date)
    branch = args.branch or f"feat/issue-{args.issue}"
    gh_repo = args.github_repo or contract.get("github_repo")
    issue = fetch_issue(repo, args.issue, args.issue_json_file, gh_repo)
    extra_allow = parse_allow_specs(args.allow)
    contact = detect_contact()

    state_root = args.state_root.resolve()
    feedback_registry = (args.feedback_registry or (state_root / "feedback")).resolve()
    batch_dir = state_root / "batches" / batch
    if batch_dir.exists():
        raise RuntimeError(f"batch directory already exists: {batch_dir}")

    for sub in ("config", "rules", "messages", "evidence", "reports", "issues", "worktrees", "targets"):
        (batch_dir / sub).mkdir(parents=True, exist_ok=False)
    targets_map = {r["role"]: str(batch_dir / "targets" / r["role"]) for r in roles}
    for t_dir in targets_map.values():
        Path(t_dir).mkdir(parents=True, exist_ok=False)

    issue_json_path = batch_dir / "issues" / f"{args.issue}.json"
    issue_md_path = batch_dir / "issues" / f"{args.issue}.md"
    issue_json_path.write_text(json.dumps(issue, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    issue_md_path.write_text(render_issue_markdown(issue), encoding="utf-8")

    meta_path = batch_dir / "config" / "batch-meta.json"
    worktrees: dict[str, str] = {}
    hook_records: list[dict] = []
    partial_meta = {
        "status": "preparing",
        "batch": batch,
        "date": args.date,
        "repo": str(repo),
        "base_sha": base_sha,
        "branch": branch,
        "issue": args.issue,
        "profile": args.profile,
        "runtime": args.runtime,
        "batch_dir": str(batch_dir),
        "worktrees": worktrees,
        "targets": targets_map,
        "hook_records": hook_records,
    }

    created_branch = False

    def rollback_partial(error_msg: str) -> None:
        rollback_errors: list[str] = []
        created_wts = {Path(p).resolve() for p in worktrees.values()}
        for rec in reversed(hook_records):
            try:
                hooks_path = Path(rec["hooks_path"])
                action = rec.get("action")
                if action == "created" and hooks_path.is_file() and not hooks_path.is_symlink():
                    hooks_path.unlink()
                elif action == "merged" and hooks_path.is_file() and not hooks_path.is_symlink():
                    original = rec.get("original_content")
                    if original is not None:
                        hooks_path.write_text(original, encoding="utf-8")
                if rec.get("created_dir"):
                    agents_dir = hooks_path.parent
                    if agents_dir.is_dir() and not agents_dir.is_symlink() and not any(agents_dir.iterdir()):
                        agents_dir.rmdir()
                if rec.get("added_exclude") and rec.get("exclude_path"):
                    ex_file = Path(rec["exclude_path"])
                    if ex_file.is_file() and not ex_file.is_symlink():
                        rc_wt, out_wt, _ = run_cmd(["git", "-C", str(repo), "worktree", "list", "--porcelain"])
                        still_needed = False
                        if rc_wt == 0:
                            for line in out_wt.splitlines():
                                if line.startswith("worktree "):
                                    other_wt = Path(line[len("worktree ") :].strip()).resolve()
                                    if other_wt not in created_wts and (other_wt / ".agents" / "hooks.json").is_file():
                                        still_needed = True
                                        break
                        if not still_needed:
                            entry = rec.get("exclude_entry", ".agents/hooks.json")
                            lines = ex_file.read_text(encoding="utf-8").splitlines()
                            new_lines = [line for line in lines if line != entry]
                            ex_file.write_text(("\n".join(new_lines) + "\n") if new_lines else "", encoding="utf-8")
            except Exception as exc:  # noqa: BLE001
                rollback_errors.append(f"hook rollback failed: {exc}")
        for role_name, wt_str in reversed(list(worktrees.items())):
            rc_rm, out_rm, err_rm = run_cmd(
                ["git", "-C", str(repo), "worktree", "remove", "--force", wt_str]
            )
            if rc_rm != 0:
                rollback_errors.append(f"worktree remove {role_name} failed: {(err_rm or out_rm).strip()}")
        if created_branch:
            rc_br, out_br, err_br = run_cmd(["git", "-C", str(repo), "branch", "-D", branch])
            if rc_br != 0:
                rollback_errors.append(f"branch delete {branch} failed: {(err_br or out_br).strip()}")
        partial_meta["status"] = "rolled_back"
        partial_meta["error"] = error_msg
        partial_meta["rollback_errors"] = rollback_errors
        try:
            write_meta(meta_path, partial_meta)
        except OSError:
            pass

    try:
        for role_cfg in roles:
            role = role_cfg["role"]
            wt = batch_dir / "worktrees" / role
            if role == "dev":
                must_run(
                    ["git", "-C", str(repo), "worktree", "add", "-b", branch, str(wt), base_sha],
                    label="git worktree add dev",
                )
                created_branch = True
            else:
                must_run(
                    ["git", "-C", str(repo), "worktree", "add", "--detach", str(wt), base_sha],
                    label=f"git worktree add {role}",
                )
            worktrees[role] = str(wt)
            if role_cfg["agent"] == "antigravity":
                rec = merge_antigravity_hook(wt, args.checker)
                hook_records.append(rec)
                if rec.get("added_exclude") or rec.get("action") in ("created", "merged"):
                    write_meta(meta_path, partial_meta)

        probe_summary: dict[str, list[dict]] = {}
        rules_files: dict[str, str] = {}
        for role_cfg in roles:
            role = role_cfg["role"]
            wt = Path(worktrees[role])
            rules_doc = build_role_rules(role, wt, contract, extra_allow)
            rules_path = batch_dir / "rules" / f"{role}.json"
            rules_path.write_text(json.dumps(rules_doc, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
            rules_files[role] = str(rules_path)
            probe_summary[role] = validate_and_probe_rules(
                args.checker, role, role_cfg["agent"], wt, rules_path, contract
            )

        codex_store: Path | None = None
        if not args.no_codex_store and args.codex_store.is_dir():
            codex_store = args.codex_store.resolve()

        brief_path = batch_dir / "brief.md"
        brief_path.write_text(
            render_brief(
                batch=batch,
                iso_date=args.date,
                repo=repo,
                base_sha=base_sha,
                branch=branch,
                issue=issue,
                profile_name=args.profile,
                profiles_doc=profiles_doc,
                contract=contract,
                contract_source=contract_source,
                batch_dir=batch_dir,
                contact=contact,
                extra_allow=extra_allow,
            ),
            encoding="utf-8",
        )

        app_target_path: Path | None = None
        if args.runtime == "core":
            app_target_path = batch_dir / "config" / "app-target.toml"
            app_target_cmd = [args.crewmoor, "app-target", "generate"]
            hc_sock = os.environ.get("HC_TERMINAL_SOCKET") or os.environ.get("HC_SOCKET")
            if hc_sock:
                app_target_cmd.extend(["--socket", hc_sock])
            app_target_cmd.extend(["--output", str(app_target_path)])
            must_run(app_target_cmd, label="app-target generate")

        template_path = batch_dir / "config" / "team-template.toml"
        team_toml_path = batch_dir / "config" / "team.toml"
        template_path.write_text(
            render_team_template(
                batch=batch,
                issue_num=args.issue,
                runtime=args.runtime,
                tui_socket=str(args.tui_socket.resolve()) if args.tui_socket else None,
                app_target=app_target_path,
                feedback_registry=feedback_registry,
                roles=roles,
                batch_dir=batch_dir,
                repo=repo,
                branch=branch,
                base_sha=base_sha,
                checker=args.checker,
                codex_store=codex_store,
                contact=contact,
            ),
            encoding="utf-8",
        )
        must_run(
            [args.crewmoor, "team", "generate", str(template_path), "--output", str(team_toml_path)],
            label="team generate",
        )
    except Exception as exc:
        rollback_partial(str(exc))
        raise

    manifest = {
        "status": "ready",
        "batch": batch,
        "date": args.date,
        "repo": str(repo),
        "base_sha": base_sha,
        "branch": branch,
        "issue": args.issue,
        "profile": args.profile,
        "runtime": args.runtime,
        "batch_dir": str(batch_dir),
        "brief": str(brief_path),
        "issue_json": str(issue_json_path),
        "issue_md": str(issue_md_path),
        "contract_source": contract_source,
        "contact": contact,
        "crewmoor": args.crewmoor,
        "checker": args.checker,
        "codex_store": str(codex_store) if codex_store else None,
        "app_target": str(app_target_path) if app_target_path else None,
        "team_template": str(template_path),
        "team_toml": str(team_toml_path),
        "worktrees": worktrees,
        "targets": targets_map,
        "rules": rules_files,
        "synthetic_probes": probe_summary,
        "hook_records": hook_records,
    }
    write_meta(meta_path, manifest)
    print(json.dumps(manifest, ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except Exception as exc:
        print(json.dumps({"error": str(exc)}, ensure_ascii=False), file=sys.stderr)
        raise SystemExit(1)
