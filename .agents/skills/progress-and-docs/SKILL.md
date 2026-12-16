---
name: progress-and-docs
description: >-
  Use this skill whenever repository files are modified (created, edited,
  deleted, moved, or renamed), formal deliverables are generated, project
  behavior/config/dependencies change, or the user explicitly asks to log
  progress or update documentation. Skip for pure Q&A, read-only checks, or
  read-only code reviews.
---

# 验证、进度日志与文档同步规范

本技能规定变更任务的验证证据留痕、`progress.md` 追加格式以及 `docs/` 目录维护规则。

## 触发条件
- **必须记录**：对仓库产生实质性改动（新增功能/模块、修 Bug、修改配置/依赖、生成正式交付文档），或用户明确要求记录。
- **不强制记录**：纯问答、只读检查、纯代码审查、配置解释、方案讨论、极小非功能改动（如拼写/注释微调、临时探索脚本），以及**仅更新 `.agents/memory/` 本身**（除非用户明确要求落文件）。

## `docs/` 目录规范
- 项目级扩展文档统一放入根目录 `docs/`；**仅在需要新增/同步正式文档或项目初始化时主动创建 `docs/`**，不为单点脚本微调强行新建空目录。
- 当行为、配置、依赖发生正式改动，且该改动影响后续使用、部署、验证或协作时，必须同步更新 `docs/` 下对应文档。

## `progress.md` 追加规范
- 进度日志统一使用根目录 `progress.md`，**仅在末尾追加，不改写历史记录**；若文件不存在则在首次触发记录时创建。
- 多分支并行开发时，为减少 `progress.md` 末尾合并冲突，可按仓库约定在分支合入阶段统一追加本轮汇总记录。
- 实际改动必须有对应验证，验证证据写入 `### Testing`；若无可信验证入口，须明确说明缺口，不得把“未验证”说成“已可用”。
- 每完成一个需记录的任务追加一轮（多任务按顺序连续追加），固定格式如下：

```markdown
## YYYY-MM-DD - Task: <description>

### What was done
- 按业务动作或结果概括本轮完成了什么，不按文件逐个展开。

### Testing
- 列出实际执行的验证命令/检查方式及结果；若无法验证须明确说明缺口。

### Notes
- 改动文件清单（每个文件后用一句简要说明本轮改了什么）：
  - `path/to/file`: 简要说明
- 回滚方式：给出可执行的回滚命令或明确的回滚点。
```
