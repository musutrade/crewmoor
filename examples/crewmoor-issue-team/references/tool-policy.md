# 配置和验证角色工具规则

配置方按实际仓库适配规则（优先读取 `<repo>/.crewmoor/project.json`，不存在时回退读取 `references/projects/<repo_slug>.json`）。需要核对接口时，查 CrewMoor 的 `docs/tool-policy.md` 和独立 `tool-rule-hook` README 中对应 Agent 的章节。不要假定业务仓库包含这些文档。

## 每个角色使用自己的规则文件

| 角色 | 模板 | 测试范围 |
| --- | --- | --- |
| dispatcher、dev、audit | [restricted-rules.json](../assets/restricted-rules.json) | 禁全量扫库和完整发布门禁，只放行必要的定向命令（`dev` 额外放行项目改动范围 CRAP 校验入口） |
| release | [release-rules.json](../assets/release-rules.json) | 允许完整门禁，保留清理和全局 MBX 限制 |

1. 推荐使用 `scripts/batch-prepare.py` 自动从模板和项目契约生成四份独立的 `rules/<角色>.json`（替换 `{{ROLE_CWD}}`、`{{ROLE_WEB}}`，按项目契约剔除无关项并追加仓库专属限制，如 CrewMoor 拦截非发布角色运行 `tools/quality` `verify`/`check`）。角色间不共享可写规则。
2. 在对应 `roles.tool_policy` 中填写检查器和规则路径。只对已核实的具体测试 target、filter、spec 或 `dev` 必跑的改动范围 CRAP 校验入口（如仓库自带的增量改动函数 CRAP 门禁脚本，或覆盖改动模块的定向 `cargo llvm-cov --test <name>`）在 `allow` 写完整 argv；运行期需要新增精确例外时，使用单命令 **`crewmoor team allow-rule TEAM_DIR ROLE [--skip-source] -- <ARGV...>`**（自动复用 `tool-rule-hook rules-update` 校验并原子刷新活跃 `session_store`）。Python 多命令门禁脚本（如增量 CRAP 校验脚本）被 AST 误拦时，核实分支后加 `--skip-source`。
3. 逐份执行 `tool-rule-hook validate RULES`。仅在模拟进程中用 `TOOL_RULE_HOOK_RULES` 指向该文件，以角色 cwd 和合成 `PreToolUse` 事件验证禁全量、放行精确定向、发布可跑完整门禁。agy 的 `antigravity-hook` 读取 `hookEventName`、`toolCall.name=run_command` 和 `toolCall.args.CommandLine`，Codex 的独立 `hook` 读取 `hook_event_name`、`tool_name=Bash` 和 `tool_input.command`。

## Antigravity 工作区

启动前核对原生反馈 Hook 和本批 registry，必要时检查反馈处理器的外层超时为 10 秒。将下列命名块合入角色工作树的 `.agents/hooks.json`，保留其他块。命令使用与角色配置一致的检查器绝对路径，按 shell 规则引用。

```json
{
  "crewmoor-tool-rule-hook-v1": {
    "PreToolUse": [{
      "matcher": "^run_command$",
      "hooks": [{
        "type": "command",
        "command": "'/absolute/bin/tool-rule-hook' antigravity-hook",
        "timeout": 10
      }]
    }]
  }
}
```

仅对本次新增且未被忽略的未跟踪文件，按需通过 `git rev-parse --git-path info/exclude` 定位本地排除文件并记录本批新增项。不要改受跟踪的 `.gitignore` 或覆盖既有配置。收尾只撤回本次临时改动（由 `scripts/batch-disband.py` 自动完成）。

## Codex 插件（`session_store` 原生闭环）

启动前核对实际安装插件的 `PLUGIN_DATA/tool-rule-hook` 目录（通常为 `~/.codex/plugins/data/tool-rule-hook-tool-rule-hook-local/tool-rule-hook`）。

- 在 Codex 角色的 `[roles.tool_policy]` 显式配置 `session_store`（不得同时填 OpenCode 专属的 `opencode_plugin`/`session_scope`）：
  - `crewmoor team start` 自动省略 CLI `-c hooks.PreToolUse` 与 `TOOL_RULE_HOOK_*` 进程环境变量注入；
  - `crewmoor team bind TEAM_DIR --all`（或单 worker `team bind`）核实原生 `SessionStart` 后自动调用 `codex-session-bind`（已活跃且规则一致时幂等复用，已结束或不一致则拒绝），成功后才写 `binding-ref` 与 `binding.json`；
  - `crewmoor team allow-rule` 更新规则文件后自动带 `expected_revision` 调用 `codex-session-update`；
  - `crewmoor team stop` 自动查询并带 `expected_revision` 调用 `codex-session-end` 写入关闭墓碑。
- 若未设置 `session_store`，仍维持原有 CLI `-c hooks.PreToolUse` + 环境变量注入路径兼容。不得猜 ID 或代替用户信任插件。

## 首轮前置自检（Inline Pre-flight Probe）

完成 `team start` + `team bind --all` 并核对启动参数、界面模型与强度后，不再单独跑一轮纯探针 Phase 0。配置方直接下达交接与首轮开工指令，要求每个角色在首个业务命令之前，将本轮**第一个工具调用**设为项目契约规定的无副作用原生探针：

- 受限角色（`dispatcher`、`dev`、`audit`）：执行 `cargo test --help`（或项目契约等效禁令），确认被 `tool-rule-hook` 原生拒绝；
- 发布角色（`release`）：执行 `cargo clean --help` 确认清理禁令拒绝，再执行 `cargo test --help` 确认测试入口放行；
- 若探针未按预期拦截，**立即停止一切后续业务操作**并向配置方报告；确认拦截生效后，同轮直接推进业务并在交接回执中附上探针拦截/放行实证。

区分检查器拒绝、其他权限拒绝和未加载。静态模拟不能证明宿主加载成功，命令扫描也不提供沙箱隔离。
