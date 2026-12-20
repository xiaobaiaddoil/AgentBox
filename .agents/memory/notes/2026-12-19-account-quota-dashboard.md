# 2026-12-19 - 各账号只读额度查询看板（Antigravity / Codex / Claude Code）

## 背景与核心决策
- 新增第 5 顶层标签页 **「额度」** 与独立只读额度引擎 `src/quota.rs` + `src/quota/{http,codex,claude,antigravity,tests}.rs`，保持零新增第三方 crate 约束。
- **纯只读零互踢原则**：Codex（`chatgpt.com/backend-api/wham/usage`）与 Claude Code（`api.anthropic.com/api/oauth/usage`）严格只读已有 `access_token`，永不触发 OAuth Refresh Token 刷新或回写凭据文件，避免与运行中沙盒并发轮换互踢；Codex 档案支持在内存中跨宿主机与绑定沙盒比对 `last_refresh` 择优取最新 Token，且强制校验账号身份与 `account_id` 工作区双重一致。
- **Antigravity 沙盒安全查询边界**：通过 `Start.exe /box:<box> /silent /hide_window /wait agy.exe usage --json` 在沙盒内原生执行并解析 JSON，绝不在宿主机提取或解密 Google 凭据；执行前强制校验非管理员态、非沙盒内运行、权威 `Sandboxie.ini` 目录解析、只读 `antigravity_launch_isolation` 预检、活体 `security_epoch` 与 `agy.exe` 的目录锁定 + Google LLC Authenticode 核验。
- **防泄漏与并发稳态**：WinHTTP 固定域名并禁用重定向/Cookie/自动认证；所有展示字段白名单过滤凭据形态；Antigravity JSON 设分组/窗口数量与长度上限防内存放大；目标发现下沉至后台快照线程；UI 使用单持久协调线程 + 可替换待执行槽位 + `identity_fingerprint` 缓存失效，完全解耦 `is_busy`。
