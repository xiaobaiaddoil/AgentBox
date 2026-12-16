---
name: paper-experiment
description: >-
  Use this skill when designing, implementing, running, debugging, or analyzing
  AI/ML research paper experiments, including baselines, ablation studies,
  hyperparameter sweeps, reproducibility checks, metric aggregation, and
  claim-evidence verification. Skip for ordinary application engineering,
  read-only non-experiment checks, or pure conceptual Q&A.
---

# AI 论文实验规范（Paper Experiment）

本技能用于保障 AI/ML 论文相关实验的**可复现性、统计严谨性与论点-证据一致性**，避免数据泄露、不可复现结果和无依据结论。

## 1. 实验设计前（先对齐假设与矩阵）
- **明确研究假设（Claim）**：先写清本轮实验要验证的核心论点与对比基线（Baseline），避免无目标瞎跑。
- **防数据泄露核查（硬红线）**：
  - 严格隔离 `train / val / test` 切分；特征缩放、分词统计、采样、数据增强与超参选择严禁接触 `test` 集。
  - 若涉及时序/分组/跨被试数据，确认切分方式不产生跨集样本泄露。
- **对照与消融矩阵（Ablation Matrix）**：
  - 每次消融实验仅隔离**单一变量**（如单个损失项、模块、提示策略或超参），其余条件与基线保持完全一致。
  - 明确评估指标、主指标口径与预期对照关系。

## 2. 可复现执行规范
- **环境与依赖**：Python 实验环境统一使用 `uv` 管理，记录 Python/PyTorch/CUDA 等关键版本。
- **随机性与元数据锁定**：
  - 固定随机种子（Python / NumPy / PyTorch / DataLoader worker），并在日志中落盘：seed、代码 `git commit hash`（及是否存在未提交改动）、完整超参配置、数据集版本/路径、硬件型号与耗时。
- **快速冒烟验证（Smoke Test）**：长训练或大规模评测前，先用极小步数/小样本子集验证数据流、loss 正常下降、指标计算与 checkpoint 读写无误，再启动正式实验。
- **资源与高成本操作确认**：启动长时间 GPU 训练、大规模 API 调用评测或覆盖已有实验结果目录前，先向用户确认预计成本与输出路径。

## 3. 结果汇总与论点-证据对齐
- **统计严谨性**：
  - 核心对比与消融实验优先采用多种子重复运行（如 $N \ge 3$ 或 $N \ge 5$），报告 `mean ± std`（或置信区间），禁止拿单次最好结果冒充稳定提升；若受算力限制仅跑单次，必须显式标注。
- **严禁脑补指标**：
  - 所有表格数值、曲线趋势与结论必须直接溯源到实际落盘的原始日志/CSV/JSON 文件；不得外推、补齐或猜测未运行的实验点。
- **论点映射**：汇报结论时逐条说明「哪组实验/哪个指标 → 支撑或反驳哪个论文论点」，并客观列出负结果、失败案例与局限性。

## 4. 实验资产留痕
- 原始指标（CSV/JSON）、配置文件与绘图脚本统一归档到项目约定的实验目录或 `docs/experiments/`，保持脚本可一键重绘论文图表。
- 涉及仓库代码/配置正式改动时，按 `progress-and-docs` 在 `progress.md` 记录变更与验证；跨实验沉淀的长期结论可写入 `.agents/memory/`。
