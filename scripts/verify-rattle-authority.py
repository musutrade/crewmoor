#!/usr/bin/env python3
"""Fail-closed end-to-end verifier for CrewMoor Rattle Authority (CMRA v4).

Steps (any failure aborts fail-closed with a non-zero exit code):
1. Build `//cli:crewmoor-rattle-authority` via Bazel (`-O3` pure Linux x86-64 Rattle ELF).
2. Run all Rattle kernel unit/proof test suites (`bazel test //...`).
3. Verify `bazel-bin/cli/crewmoor_rattle_authority.verdict` exists and is non-empty.
4. Verify zero `.axioms` files were emitted under `bazel-bin/`.
5. Compute SHA-256 of `bazel-bin/cli/crewmoor_rattle_authority` and verify `.verdict` digest match.
6. Execute `cargo test --locked --test rattle_authority_differential` pinned to the built ELF + SHA-256.
7. Execute `cargo test --locked --test rattle_authority_runtime` and `hooks/tool-rule-hook` tests under both
   `CREWMOOR_RATTLE_AUTHORITY_MODE=enforce` and `shadow`.
8. Emit a machine-readable JSON receipt (`schema: "crewmoor-rattle-authority-verify/v4"`).
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
from pathlib import Path
from typing import Any


REPO_ROOT = Path(__file__).resolve().parents[1]
AUTHORITY_DIR = REPO_ROOT / "rattle-authority"
BINARY_REL = Path("bazel-bin") / "cli" / "crewmoor_rattle_authority"
VERDICT_REL = Path("bazel-bin") / "cli" / "crewmoor_rattle_authority.verdict"
EXPECTED_BAZEL_TESTS = (
    "//lifecycle:lifecycle_test",
    "//message_protocol:message_protocol_test",
    "//policy_kernel:policy_kernel_test",
    "//journal_repair:journal_repair_test",
    "//capability_matrix:capability_matrix_test",
)
BAZEL_TEST_LINE_RE = re.compile(r"^(//[^\s]+)\s+(?:\(cached\)\s+)?([A-Z_]+)\b")


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        while True:
            chunk = fh.read(65536)
            if not chunk:
                break
            h.update(chunk)
    return h.hexdigest()


def count_axioms_files(bazel_bin: Path) -> tuple[int, list[str]]:
    if not bazel_bin.exists():
        return 0, []
    found: list[str] = []
    root_real = bazel_bin.resolve()
    for dirpath, _dirnames, filenames in os.walk(root_real):
        for name in filenames:
            if name.endswith(".axioms"):
                full = Path(dirpath) / name
                try:
                    rel = str(full.relative_to(root_real))
                except ValueError:
                    rel = str(full)
                found.append(rel)
    found.sort()
    return len(found), found


def parse_bazel_tests(stdout: str, stderr: str) -> list[dict[str, str]]:
    results: list[dict[str, str]] = []
    seen: set[str] = set()
    for line in (stdout + "\n" + stderr).splitlines():
        m = BAZEL_TEST_LINE_RE.match(line.strip())
        if m and m.group(1) not in seen:
            seen.add(m.group(1))
            results.append({"target": m.group(1), "status": m.group(2)})
    return results


def run_step(
    cmd: list[str],
    *,
    cwd: Path,
    env: dict[str, str] | None = None,
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        cmd,
        cwd=str(cwd),
        env=env,
        stdin=subprocess.DEVNULL,
        text=True,
        capture_output=True,
        check=False,
    )


def write_receipt(output: str | None, receipt: dict[str, Any]) -> None:
    payload = json.dumps(receipt, indent=2, sort_keys=True) + "\n"
    if output:
        out_path = Path(output)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(payload, encoding="utf-8")


def verify(rattle_repo: str | None, bazel_bin_cmd: str) -> dict[str, Any]:
    receipt: dict[str, Any] = {
        "schema": "crewmoor-rattle-authority-verify/v4",
        "protocol": "CMRA/v4",
        "modules": [
            "lifecycle",
            "message_protocol",
            "policy_kernel",
            "journal_repair",
            "capability_matrix",
        ],
        "passed": False,
        "binary_sha256": None,
        "verdict_bytes": 0,
        "axioms_count": 0,
        "bazel_tests": [],
        "differential_passed": False,
        "runtime_enforce_passed": False,
        "runtime_shadow_passed": False,
        "hook_enforce_passed": False,
        "hook_shadow_passed": False,
    }

    if not AUTHORITY_DIR.is_dir():
        receipt["error"] = f"authority directory not found: {AUTHORITY_DIR}"
        return receipt

    override_args: list[str] = []
    if rattle_repo:
        resolved_rattle = Path(rattle_repo).resolve()
        if not resolved_rattle.is_dir():
            receipt["error"] = f"--rattle-repo directory does not exist: {resolved_rattle}"
            return receipt
        override_args.append(f"--override_module=rattle={resolved_rattle}")

    # 1. Build the end-to-end verified Rattle authority ELF.
    try:
        build_proc = run_step(
            [
                bazel_bin_cmd,
                "build",
                "--remote_download_outputs=all",
                *override_args,
                "//cli:crewmoor-rattle-authority",
            ],
            cwd=AUTHORITY_DIR,
        )
    except OSError as exc:
        receipt["error"] = f"failed to invoke bazel build: {exc}"
        return receipt
    if build_proc.returncode != 0:
        receipt["error"] = f"bazel build failed (exit {build_proc.returncode})"
        receipt["build_stderr"] = build_proc.stderr[-4000:]
        return receipt

    # 2. Run all Rattle kernel unit/proof tests.
    try:
        test_proc = run_step(
            [
                bazel_bin_cmd,
                "test",
                "--remote_download_outputs=all",
                *override_args,
                "//...",
            ],
            cwd=AUTHORITY_DIR,
        )
    except OSError as exc:
        receipt["error"] = f"failed to invoke bazel test: {exc}"
        return receipt
    receipt["bazel_tests"] = parse_bazel_tests(test_proc.stdout, test_proc.stderr)
    if test_proc.returncode != 0:
        receipt["error"] = f"bazel test //... failed (exit {test_proc.returncode})"
        receipt["test_stderr"] = test_proc.stderr[-4000:]
        return receipt
    status_by_target = {entry["target"]: entry["status"] for entry in receipt["bazel_tests"]}
    missing_tests = [t for t in EXPECTED_BAZEL_TESTS if t not in status_by_target]
    non_passing = [
        f"{entry['target']}={entry['status']}"
        for entry in receipt["bazel_tests"]
        if entry["status"] != "PASSED"
    ]
    if not receipt["bazel_tests"] or missing_tests or non_passing:
        receipt["error"] = (
            f"unexpected bazel test results: missing={missing_tests}, non_passing={non_passing}"
        )
        return receipt

    # 3. Verify non-empty .verdict artifact and executable binary.
    binary_path = AUTHORITY_DIR / BINARY_REL
    verdict_path = AUTHORITY_DIR / VERDICT_REL
    if not binary_path.is_file():
        receipt["error"] = f"built authority binary missing: {binary_path}"
        return receipt
    if not verdict_path.is_file():
        receipt["error"] = f"verdict certificate missing: {verdict_path}"
        return receipt

    verdict_bytes = verdict_path.stat().st_size
    receipt["verdict_bytes"] = verdict_bytes
    if verdict_bytes <= 0:
        receipt["error"] = f"verdict certificate is empty: {verdict_path}"
        return receipt

    # 4. Verify zero foreign .axioms files anywhere under bazel-bin/.
    axioms_count, axioms_files = count_axioms_files(AUTHORITY_DIR / "bazel-bin")
    receipt["axioms_count"] = axioms_count
    if axioms_count != 0:
        receipt["axioms_files"] = axioms_files
        receipt["error"] = f"unexpected .axioms files found ({axioms_count}): {axioms_files}"
        return receipt

    # 5. Hash the exact built binary and verify the published ELF matches its .verdict.
    binary_sha256 = sha256_file(binary_path)
    verdict_sha256 = sha256_file(verdict_path)
    receipt["binary_sha256"] = binary_sha256
    receipt["verdict_sha256"] = verdict_sha256
    if verdict_sha256 != binary_sha256:
        receipt["error"] = (
            f"verdict digest mismatch: binary={binary_sha256} verdict={verdict_sha256}"
        )
        return receipt

    # 6. Execute live differential parity suite pinned to the exact binary SHA-256.
    diff_env = os.environ.copy()
    diff_env["CREWMOOR_RATTLE_AUTHORITY"] = str(binary_path.resolve())
    diff_env["CREWMOOR_RATTLE_AUTHORITY_SHA256"] = binary_sha256
    diff_env.pop("CREWMOOR_RATTLE_AUTHORITY_MODE", None)
    try:
        diff_proc = run_step(
            [
                "cargo",
                "+stable",
                "test",
                "--locked",
                "--test",
                "rattle_authority_differential",
            ],
            cwd=REPO_ROOT,
            env=diff_env,
        )
    except OSError as exc:
        receipt["error"] = f"failed to invoke cargo test (differential): {exc}"
        return receipt

    if diff_proc.returncode != 0:
        receipt["error"] = (
            f"rattle_authority_differential failed (exit {diff_proc.returncode})"
        )
        receipt["differential_stderr"] = diff_proc.stderr[-4000:]
        return receipt

    receipt["differential_passed"] = True

    # 7. Execute live runtime wiring tests under both `enforce` and `shadow` modes.
    for mode, receipt_key in (
        ("enforce", "runtime_enforce_passed"),
        ("shadow", "runtime_shadow_passed"),
    ):
        rt_env = diff_env.copy()
        rt_env["CREWMOOR_RATTLE_AUTHORITY_MODE"] = mode
        try:
            rt_proc = run_step(
                [
                    "cargo",
                    "+stable",
                    "test",
                    "--locked",
                    "--test",
                    "rattle_authority_runtime",
                ],
                cwd=REPO_ROOT,
                env=rt_env,
            )
        except OSError as exc:
            receipt["error"] = f"failed to invoke cargo test ({mode}): {exc}"
            return receipt
        if rt_proc.returncode != 0:
            receipt["error"] = (
                f"rattle_authority_runtime ({mode}) failed (exit {rt_proc.returncode})"
            )
            receipt[f"runtime_{mode}_stderr"] = rt_proc.stderr[-4000:]
            return receipt
        receipt[receipt_key] = True

    # 8. Execute tool-rule-hook integration regressions under live `enforce` and `shadow` modes.
    for mode, receipt_key in (
        ("enforce", "hook_enforce_passed"),
        ("shadow", "hook_shadow_passed"),
    ):
        hk_env = diff_env.copy()
        hk_env["CREWMOOR_RATTLE_AUTHORITY_MODE"] = mode
        try:
            hk_proc = run_step(
                [
                    "cargo",
                    "+stable",
                    "test",
                    "--locked",
                    "--manifest-path",
                    "hooks/tool-rule-hook/Cargo.toml",
                    "--test",
                    "security_regressions",
                ],
                cwd=REPO_ROOT,
                env=hk_env,
            )
        except OSError as exc:
            receipt["error"] = f"failed to invoke hook cargo test ({mode}): {exc}"
            return receipt
        if hk_proc.returncode != 0:
            receipt["error"] = (
                f"tool-rule-hook security_regressions ({mode}) failed (exit {hk_proc.returncode})"
            )
            receipt[f"hook_{mode}_stderr"] = hk_proc.stderr[-4000:]
            return receipt
        receipt[receipt_key] = True

    receipt["passed"] = True
    return receipt


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Build, verify (.verdict / 0 axioms), and differential-test CrewMoor Rattle Authority."
    )
    parser.add_argument(
        "--rattle-repo",
        default=None,
        help="Optional path to Rattle repo passed via --override_module=rattle=PATH.",
    )
    parser.add_argument(
        "--bazel",
        default=os.environ.get("BAZEL", "bazel"),
        help="Bazel binary path or command name (default: $BAZEL or 'bazel').",
    )
    parser.add_argument(
        "--output",
        default=None,
        help="Optional path to write the crewmoor-rattle-authority-verify/v1 JSON receipt.",
    )
    args = parser.parse_args(argv)

    receipt = verify(args.rattle_repo, args.bazel)
    write_receipt(args.output, receipt)

    print(
        json.dumps(
            {
                "schema": receipt["schema"],
                "protocol": receipt["protocol"],
                "passed": receipt["passed"],
                "binary_sha256": receipt["binary_sha256"],
                "verdict_bytes": receipt["verdict_bytes"],
                "axioms_count": receipt["axioms_count"],
                "bazel_tests": len(receipt["bazel_tests"]),
                "differential_passed": receipt["differential_passed"],
                "runtime_enforce_passed": receipt["runtime_enforce_passed"],
                "runtime_shadow_passed": receipt["runtime_shadow_passed"],
                "hook_enforce_passed": receipt["hook_enforce_passed"],
                "hook_shadow_passed": receipt["hook_shadow_passed"],
                **({"error": receipt["error"]} if "error" in receipt else {}),
            },
            sort_keys=True,
        )
    )
    return 0 if receipt["passed"] else 1


if __name__ == "__main__":
    sys.exit(main())
