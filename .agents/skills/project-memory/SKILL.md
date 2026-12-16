---
name: project-memory
description: >-
  Use this skill when a task needs project historical context, architectural
  decisions, or involves modifying repository files, and when recording or
  correcting long-term project knowledge in `.agents/memory/`. Skip for pure
  isolated code Q&A or read-only data checks.
---

# 项目共同记忆规范

本技能规定项目本地共同记忆的目录结构、读取时机与写入规则。

## 目录约定
- 根目录：`.agents/memory/`
- 索引文件：`.agents/memory/INDEX.md`
- 主题笔记：`.agents/memory/notes/YYYY-MM-DD-<topic>.md`

## 读取规则
- 当任务需要了解项目历史背景、架构约定，或准备执行非纯问答的仓库变更任务前，先读取 `.agents/memory/INDEX.md`，再按需读取相关主题笔记。
- 纯代码片段问答、通用概念咨询、只读数据检查不强制读取或写入共同记忆。
- 共同记忆用于补充上下文，**不替代**用户当前指令、项目规范、仓库文档或实时环境检查；发生冲突时以后者为准。
- 如果 `.agents/memory/` 不可访问或尚未初始化，必须在汇报中明确说明，并根据项目文档和实时状态重新建立上下文；不得声称已经获取记忆。
- 需要外部或用户级共同记忆时，仅作只读补充检索，不得把项目长期知识只写在外部记忆中。

## 写入与更正规则
- **写入门槛**：仅沉淀具备跨任务复用价值的长期知识（架构与技术选型决策、反复出现的踩坑根因、稳定项目约定、或用户明确要求记录的结论）；不写入单次调试过程或临时状态。
- 新增或更新项目长期知识时，必须写入 `.agents/memory/notes/YYYY-MM-DD-<topic>.md`，并在 `.agents/memory/INDEX.md` 中补充入口；**仅更新 `.agents/memory/` 本身不单独触发 `progress.md` 追加**。
- 单次任务的执行过程、测试结果和回滚信息写入 `progress.md`（参见 `progress-and-docs` 技能），不要用长期记忆替代进度日志。
- **禁止删除或改写已有历史记忆**；修正旧结论时，必须新增一条更正记录，并保留原始内容和来源。
