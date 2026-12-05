# 2026-12-06 - 架构审计与安全加固 (v1.1.0)

## 核心长期约定
1. **托管白名单 (`managedBoxes`)**：本工具只允许读写 `config.json` 中 `managedBoxes` 白名单内的沙盒段落，绝不可全局扫描并改写 `Sandboxie.ini` 中的无关沙盒。
2. **防串号最小隔离集**：除凭据库和 `AppData\Roaming\Antigravity*` 外，`.gemini\antigravity\daemon`、`presence` 以及 `.gemini\antigravity-cli\{installation_id,jetski_state.pbtxt,presence}` 必须保持 `WriteFilePath` 隔离，避免读取宿主机的 `hub_*.json` (`csrfToken`) 导致跨账号复用 `language_server`。
3. **无损影子清理原则**：严禁直接 `remove_dir_all` 删除沙盒影子文件；必须先整目录移入 `<box_dir>\_agbm_quarantine\<ts>\`，仅对宿主机不存在的文件做只增不覆回写。
4. **无副作用同步与测试**：`sync_all_sandboxes` 不得隐式修改宿主机注册表（HKCU http/https 修复改为手动确认按钮）；所有冲突 DLL 目录由 `config.json` 的 `conflictDllDirs` 驱动，不得硬编码本机盘符。
5. **沙盒内开发环境约束**：若 Agent 会话本身运行在某个 Antigravity 沙盒内（加载了 `SbieDll.dll`），仅可进行源码编辑、`cargo test` 与 `cargo build --release`，涉及 `Sandboxie.ini` 与真实沙盒运行的端到端验证必须由用户在宿主机完成。
