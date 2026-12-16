---
name: feature-design-dev
description: >-
  Use this skill when designing and implementing new features, multi-file
  modules, or non-trivial architectural changes that require requirement
  clarification, lightweight spec/design gating, and step-by-step verified
  delivery. Skip for single-line fixes, read-only data checks, pure code
  reviews, or isolated Q&A.
---

# 功能设计与开发规范（Feature Design & Dev）

本技能将「先设计确认、再小步实现验证」固化为轻量规格驱动流程，防止中大型功能直接“盲写”导致返工或过度设计。

## 阶段 1：需求澄清与设计门禁（写代码前）
涉及跨文件新功能、核心接口变更或存在多方案取舍时，先输出**轻量设计稿**，经用户确认后再编码：
1. **目标与非目标（Goals / Non-Goals）**：明确本轮要解决什么，以及明确**不做**什么，锁死 `scope`。
2. **关键设计**：核心数据结构、对外接口/契约、模块职责边界、依赖变化（遵循简单优先，不做推测性抽象）。
3. **风险与取舍**：说明备选方案的权衡点及高风险影响；存在高影响歧义时停下来澄清。
4. **分步实施与验收计划**：拆分为可独立验证的小步骤，每步绑定明确检查项：
   ```text
   1. [步骤] -> verify: [测试/命令/预期结果]
   2. [步骤] -> verify: [测试/命令/预期结果]
   ```

> 若需求极清晰、改动仅限单模块且易回退，可直接简述假设与 2–3 步计划后开始实现，不强行写长文档。

## 阶段 2：小步实现与验证闭环
- 按确认后的计划逐步实施，优先采用“先明确验收/测试条件 → 最小实现 → 跑通验证”的节奏。
- 严格遵守 `AGENTS.md` 的精准改动原则：不顺手重构无关代码，不新增未被要求的配置项或扩展点。
- 若实现中发现原设计有阻塞或需跨 `scope` 调整，立即暂停并向用户说明，不得私自改变契约。

## 阶段 3：交付收尾
- 全量运行与本功能相关的单测/构建/静态检查，列出真实命令与结果。
- 如处于 Git 仓库协作流，按需衔接 `code-review` 与 `git-delivery-workflow`。
- 实际修改仓库文件后，按 `progress-and-docs` 追加 `progress.md` 并同步更新 `docs/`（如涉及对外行为、配置或依赖变化）。
