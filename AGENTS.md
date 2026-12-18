# Mote 项目协作与工程规范

> **定位**：面向 macOS 的本地优先、零摩擦 Markdown 笔记与 AI 共治工作台（Tauri v2 + React 19 + Rust）。

## 仓库结构
- `crates/mote-core`：共享内核（Markdown + YAML Frontmatter、原子写盘、SQLite WAL + FTS5、本地/云端 Embedding、离线 ASR、配置）
- `crates/mote-cli`：原生 `mote` CLI 与 `mote mcp serve`
- `apps/desktop`：Tauri v2 桌面端（前端 `src/` + Rust 壳层 `src-tauri/` + Swift 音频桥 `src-tauri/swift/`）
- `scripts/`：版本同步（`bump-version.mjs`）与本机一键发版（`release-local.mjs`）

## 产品北极星（所有归类、检索、AI 相关设计必须遵守）
- **核心灵魂是「写」与「搜」**：一切产品交互与底层引擎优化必须服务于「零负担写下」与「高召回找回」，不把整理、分类或目录维护做成用户负担。
- **笔记越多越好用**：设计与验收以大规模笔记库（上万条）为准，禁止只针对几十条笔记的演示效果做优化。每个功能都要回答：笔记量增长 100 倍后，它是变得更好用还是更差？
- **写入零摩擦，找回靠线索**：用户只写内容或直接开会议录音；系统在写入时自动沉淀主瀑布流、关键词 `tags` 与语义向量线索，找回时靠瀑布流筛选、全文/语义检索与 AI 对话高召回找回。
- **一篇文章只归属一个瀑布流（单流极简原则）**：全产品统一使用扁平的「瀑布流（topics）」作为唯一组织维度，不再拆分「实体」概念，也不做多流叠加组合；每篇笔记只归属 **1 个最核心的主瀑布流**（禁止造拼接名），主打简洁清晰、零分类焦虑。多维度找回交由 `tags` 关键词与搜索承接；标错或漏标只影响流内展示，绝不导致笔记在搜索中消失。
- **「全部瀑布流」克制定位为轻量浏览与回溯视图**：不将其作为复杂目录管理器，仅在需要跨流浏览、管理流名与回溯时间走势时提供辅助能力。
- **稳定优先于重算**：已有归类应当增量更新、保持名称稳定，重洗时健康已有流（簇内 ≥50% 成员同属干净流名）直接沿用原名，不轻易因全量重洗改变用户已经形成的认知。

## 核心工程红线
1. **版本号单一事实源（3 位 SemVer）**：
   - 仅允许标准 3 位 SemVer（`MAJOR.MINOR.PATCH`，如 `0.1.0`、`0.1.12`；预发布可用 `0.1.1-beta.1`），**严禁 4 位纯数字版本号**（Cargo 与 Tauri updater 均拒绝）。
   - 修改版本号必须通过 `node scripts/bump-version.mjs <version>` 同步全部 4 处配置，禁止手改单文件；前端禁止硬编码版本号，必须通过 `get_app_info` 读取。
2. **Tauri 依赖版本对齐**：
   - `apps/desktop/package.json` 的 `@tauri-apps/api` 必须与 `apps/desktop/src-tauri/Cargo.lock` 中 `tauri` crate 保持同一 minor 版本，否则打包会被 Tauri CLI 阻断。
3. **签名密钥与安全红线**：
   - 严禁将 `~/.tauri/mote.key` 或任何私钥/凭证提交至 Git 或输出到日志。
   - **已发布正式版本后禁止随意重生成 Minisign 密钥对**，否则旧版客户端将因公钥不匹配而无法自动更新。
4. **数据与录音安全**：
   - 任何退出、重启或应用内安装更新操作，必须经过录音活跃态检查与 `graceful_shutdown`，绝不允许在会议录音进行中强杀进程。
5. **发版流程**：
   - 执行版本升级、打包、签名、GitHub Release 发布或排查自动更新问题时，严格遵循 [`.agents/rules/release.md`](./.agents/rules/release.md)。
