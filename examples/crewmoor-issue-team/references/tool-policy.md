# 配置和验证角色工具规则

配置方按实际仓库适配规则。需要核对接口时，查 CrewMoor 的 `docs/tool-policy.md` 和独立 `tool-rule-hook` README 中对应 Agent 的章节。不要假定业务仓库包含这些文档。

## 每个角色使用自己的规则文件

| 角色 | 模板 | 测试范围 |
| --- | --- | --- |
| dispatcher、dev、audit | [restricted-rules.json](../assets/restricted-rules.json) | 禁全量和完整门禁，只放行必要的定向命令 |
| release | [release-rules.json](../assets/release-rules.json) | 允许完整门禁，保留清理和全局 MBX 限制 |

1. 从模板分别复制出四份 `rules/<角色>.json`。替换 `{{ROLE_CWD}}`、`{{ROLE_WEB}}` 为该角色的绝对路径。按项目实际 Cargo、mbx、Python、Web 测试和门禁入口补齐限制，去掉无关项。角色间不共享可写规则。
2. 在对应 `roles.tool_policy` 中填写检查器和规则路径。只对已核实的具体测试 target、filter 或 spec 在 `allow` 写完整 argv。不能靠无关参数、枚举测试或脚本变相放行全套测试。Python 多命令脚本被 AST 误拦时，先核实实际执行分支，再把该条精确命令同时写入 `allow` 和 `skip_source`。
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

仅对本次新增且未被忽略的未跟踪文件，按需通过 `git rev-parse --git-path info/exclude` 定位本地排除文件并记录本批新增项。不要改受跟踪的 `.gitignore` 或覆盖既有配置。收尾只撤回本次临时改动。

## Codex 插件

启动前核对实际安装插件的 `PLUGIN_DATA/tool-rule-hook` store。真实 SessionStart 后、首个业务工具前，用 `codex-session-bind` 绑定原生树 scope、实际调用者 session、角色规则和 verifier。用 `codex-session-show` 核对绑定和 revision。不得猜 ID、仅凭客户端环境推断隔离或代替用户信任插件。更新和结束绑定时传当前 `expected_revision`。

## 原生验证

从各角色的真实工具入口使用无副作用的探针。例如用 `cargo test --help` 验证前三个角色被检查器拒绝、发布角色获准，用 `cargo clean --help` 验证发布角色不能清理。按实际规则选择等效探针，不执行真正的清理或全套测试。区分检查器拒绝、其他权限拒绝和未加载。静态模拟不能证明宿主加载成功，命令扫描也不提供沙箱隔离。
