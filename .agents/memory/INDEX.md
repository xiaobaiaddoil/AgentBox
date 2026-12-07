# Project Memory Index

本目录为项目本地共同记忆根目录（参见 `.agents/skills/project-memory/SKILL.md`）。

## 目录结构
- `INDEX.md`：本索引文件，记录所有长期记忆主题入口。
- `notes/YYYY-MM-DD-<topic>.md`：按主题拆分的长期记忆笔记。

## 记忆索引
<!-- 新增笔记后在此追加条目，格式：- [YYYY-MM-DD - 主题](./notes/YYYY-MM-DD-topic.md)：一句话摘要 -->
- [2026-12-06 - 架构审计与安全加固 (v1.1.0)](./notes/2026-12-06-audit-hardening.md)：托管白名单、daemon/presence 防串号隔离、无损隔离区迁移、无副作用同步与沙盒开发约束。
- [2026-12-07 - 修正多开对话串跑：摘要运行态隔离与 presence 跨窗锁共享](./notes/2026-12-07-summary-isolation-presence-lock.md)：更正 `presence` 与 `conversation_summaries.db*`/`*_summaries_proto.pb` 的共享/隔离边界，阻止多开启动时跨账号自动续跑同一对话，并支持冲突旧规则自动清理。
- [2026-12-07 - AgentBox v2.0.0 重命名与多 Agent 泛化架构](./notes/2026-12-07-agentbox-v2.md)：更名为 AgentBox，专注 Sandboxie-Plus，采用声明式 `AgentPreset` 适配 6 款主流 AI Agent 并保持 v1 无损兼容。
