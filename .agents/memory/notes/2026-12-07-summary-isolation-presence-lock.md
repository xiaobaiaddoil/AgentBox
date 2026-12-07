# 2026-12-07 - 修正多开对话串跑：摘要运行态隔离与 presence 跨窗锁共享

## 更正说明（更正 `2026-12-06-audit-hardening.md` 第 2 条中关于 `presence` 的归类）
原记录将 `.gemini\antigravity\presence` 与 `.gemini\antigravity\daemon` 一并归为 `WriteFilePath` 隔离，并将 `conversation_summaries.db*` / `agyhub_summaries_proto.pb` 保持为 `OpenFilePath` 共享。经 2026-12-07 实机日志与 `language_server.exe` 调用链核查，确认两者角色恰好相反：

1. **必须隔离（`WriteFilePath`）**：
   - `.gemini\antigravity\daemon`（存 `hub_*.json` 端口与 `csrfToken`，防串号）——保持隔离不变；
   - `.gemini\antigravity\conversation_summaries.db*`、`.gemini\antigravity\agyhub_summaries_proto.pb`、`.gemini\antigravity-cli\conversation_summaries.db*`、`.gemini\antigravity-cli\jetbox_summaries_proto.pb`——`jetbox_summaries_store.Init` 启动时从中读取 `CASCADE_RUN_STATUS_RUNNING` 生成 `InterruptedConversationIDs` 并触发 `ResumeConversationsFromRestart`。若多沙盒共享，沙盒 B 启动时会把沙盒 A 正在运行的对话误判为崩溃中断并自动复跑，造成双账号并发重复调用 API 与并发写坏对话库。隔离后，各沙盒仍通过 `reconcileSummaries` 与 `runWatcher` 自动索引共享的 `conversations/`、`annotations/` 与 `brain/`。
2. **必须共享（`OpenFilePath`）**：
   - `.gemini\antigravity\presence` 与 `.gemini\antigravity-cli\presence`——目录内仅包含 0 字节 Windows 独占文件锁 `<conversation_id>.lock`（不含任何凭据、Token、端口或账号信息），供 `cortex.(*presenceTracker).acquire` 跨进程识别占用并触发 `SetOpenElsewhere(true)`。
3. **规则方向切换必须自动清理冲突旧规则**：
   - 当路径在 `OpenFilePath` 与 `WriteFilePath` 之间迁移时，`get_sandbox_snapshot` 与 `apply_sync_rules_in_memory` 必须检测并删除对立方向的旧规则，避免 `Sandboxie.ini` 中残留同名冲突项；隔离区回填逻辑跳过 `.lock` 临时锁文件。
