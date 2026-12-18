---
trigger: model_decision
description: >-
  Mote 桌面端发版、版本号升级、Tauri Minisign 签名打包、GitHub Release 发布与自动更新排查规范。
  在用户要求升级版本号、打包构建安装包、发布新版本（Release）、生成 latest.json 或排查自动更新问题时必须读取并严格执行。
---

# Mote 发版与自动更新规范

## 1. 版本号规范（单一事实源）

- **格式要求**：严格遵守 3 位语义化版本 `MAJOR.MINOR.PATCH`（每段为任意非负整数，如 `0.1.0` → `0.1.1` → `0.1.10` → `0.2.0`；内测可用 `0.1.1-beta.1`）。**禁止使用 4 位纯数字**（如 `0.1.0.1`），否则 Cargo 与 `tauri-plugin-updater` 会直接报错。
- **必须同步的 4 个文件**：
  1. `Cargo.toml`（`[workspace.package].version`）
  2. `apps/desktop/src-tauri/Cargo.toml`（`[package].version`）
  3. `apps/desktop/src-tauri/tauri.conf.json`（`version`）
  4. `apps/desktop/package.json`（`version`）
- **标准操作命令**：
  ```bash
  # 升级全部 4 处版本号
  node scripts/bump-version.mjs 0.1.1

  # 校验 4 处版本号是否完全一致（CI 也会强制检查）
  node scripts/bump-version.mjs --check
  ```

## 2. 签名密钥与更新端点约定

- **公开仓库与更新源**：
  - 仓库：`https://github.com/fanjiashun/mote`（必须保持 Public，客户端免鉴权访问）
  - 更新清单：`https://github.com/fanjiashun/mote/releases/latest/download/latest.json`
- **Minisign 免费更新签名**：
  - 本机私钥：`~/.tauri/mote.key`（权限 `600`，无密码保护，**绝不提交进 Git**）
  - 公钥：已写入 `apps/desktop/src-tauri/tauri.conf.json` 的 `plugins.updater.pubkey`
  - GitHub Actions Secret：`TAURI_SIGNING_PRIVATE_KEY`（与本机 `~/.tauri/mote.key` 一致；因采用无密码私钥，无需配置 `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`）
- **铁律**：一旦向用户发布了任意正式版，**严禁随意重生成密钥对**，否则已安装的旧版客户端验签必然失败。

## 3. 发版前必检清单

每次发版前必须全部通过：
```bash
# 1. 版本一致性检查
node scripts/bump-version.mjs --check

# 2. 前端类型检查与生产构建
cd apps/desktop && pnpm typecheck && pnpm build && cd ../..

# 3. Rust 内核与桌面端单元测试
cargo test -p mote-core config
cd apps/desktop/src-tauri && cargo test --lib && cd ../../..
```

## 4. 标准发版流程（双路径）

### 路径 A：本机一键编译签名发版（推荐，0 排队，约 2~3 分钟）
适用于本机为 Apple Silicon Mac、或 GitHub Actions macOS runner 排队拥堵时：

```bash
# 1. 升版本号并提交推送代码
node scripts/bump-version.mjs 0.1.1
git add -A
git commit -m "chore: release v0.1.1"
git push origin main

# 2. 本机编译、Minisign 签名、生成 latest.json 并上传为 GitHub Release 草稿
node scripts/release-local.mjs --notes "本次更新摘要"

# 如确认无需草稿审核，可加 --publish 直接正式发布：
# node scripts/release-local.mjs --publish --notes "本次更新摘要"
```

脚本会自动产出并上传以下 **4 个标准附件**（无空格命名，与 `latest.json` URL 严格对应）：
- `Mote_<ver>_aarch64.dmg`（首次安装包）
- `Mote_<ver>_aarch64.app.tar.gz`（Tauri 应用内自动更新包）
- `Mote_<ver>_aarch64.app.tar.gz.sig`（Minisign 签名）
- `latest.json`（含 `version`、`notes`、`pub_date` 与 `platforms["darwin-aarch64"]`）

### 路径 B：GitHub Actions 自动发版（备选）
当需要 CI 自动构建（或未来配置了 Apple Developer ID 云端公证 Secrets）时：

```bash
node scripts/bump-version.mjs 0.1.1
git add -A
git commit -m "chore: release v0.1.1"
git tag v0.1.1
git push origin main --tags
```
工作流 `.github/workflows/release.yml`（使用 `macos-latest`）会自动校验 tag 与版本号一致、编译签名并创建草稿 Release。

> ⚠️ 若 GitHub macOS arm64 托管机池出现容量不足导致任务排队超时被取消，直接改走 **路径 A** 即可，产物格式完全一致。

## 5. 发布收口与验证

1. 打开 `https://github.com/fanjiashun/mote/releases`，确认目标草稿的 4 个附件齐全且 Release Notes 准确，点击 **Publish release**。
2. 确认公开端点已生效：
   ```bash
   curl -fsSL https://github.com/fanjiashun/mote/releases/latest/download/latest.json
   ```
   核对返回的 `version`、`url` 与 `signature` 均与新版本一致。
3. 在旧版本 Mote 中验证：右上角更新图标与「设置 → 关于与更新」正确检测到新版本，且录音状态下重启安装会被安全拦截。

## 6. 常见问题速查

- **报错 `Found version mismatched Tauri packages`**：升级 `apps/desktop/package.json` 的 `@tauri-apps/api` 与 Rust `tauri` crate 到同一 minor 版本，运行 `pnpm install` 更新 `pnpm-lock.yaml`。
- **无 Apple Developer ID 首次安装拦截**：未公证构建首次从浏览器下载 `.dmg` 打开时，macOS 会拦截；需在「系统设置 → 隐私与安全性」点击「仍要打开」或执行 `xattr -cr /Applications/Mote.app`。放行一次后，后续通过应用内自动更新不再触发 Gatekeeper 拦截（注：更新后麦克风/系统音频 TCC 权限可能需要重新授权一次）。
- **未来接入 Apple 公证**：无需修改业务代码，仅需在 GitHub Secrets 中补充 `APPLE_CERTIFICATE`、`APPLE_CERTIFICATE_PASSWORD`、`APPLE_SIGNING_IDENTITY`、`APPLE_ID`、`APPLE_PASSWORD`、`APPLE_TEAM_ID`，工作流即自动启用签名与公证。
