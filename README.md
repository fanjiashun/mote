# Mote

一款面向 macOS 的 **零摩擦记录 + 消除分类熵增 + 人机共治（Agent-Native）** 极简本地 Markdown 笔记。

> **核心理念**：物理完全扁平、界面无文件夹、免强制命名。你只管新建往下倒想法，系统与 AI 负责把当下相关的主题浮到水面，乱了随时一键无损重洗。

## 项目结构

```text
.
├── crates/
│   ├── mote-core/    # 单一共享内核（Markdown + YAML Frontmatter、原子写盘、SQLite WAL + FTS5 中文搜索、向量接口、自动归类与无损重洗）
│   └── mote-cli/     # 原生 `mote` CLI + `mote mcp serve` (stdio JSON-RPC 2.0) + `mote skill install`
└── skill/
    └── SKILL.md      # 配套 Agent 操作规范
```

## 快速开始（Phase 1：CLI + MCP + Skill）

```bash
# 编译与测试
cargo test --workspace

# 初始化 Vault（默认 ~/Documents/Mote，或用 --vault 指定路径）
cargo run --bin mote -- init

# 零摩擦新建（支持参数、--file 或管道输入）
cargo run --bin mote -- new "今天对齐了 Redis 缓存过期策略 #架构"
echo "买一个显示器增高架缓解脖子酸痛" | cargo run --bin mote -- new

# 毫秒级中文搜索（带上下文高亮与命中行号）
cargo run --bin mote -- search "缓存"
cargo run --bin mote -- search "" --has-todo

# 自动归类、纠偏锁定与一键无损重洗
cargo run --bin mote -- taxonomy
cargo run --bin mote -- organize <id> --topics "系统架构" --lock
cargo run --bin mote -- recluster
cargo run --bin mote -- recluster --merge "产品想法,灵感=产品设计"

# 回收站与维护
cargo run --bin mote -- trash <id>
cargo run --bin mote -- restore <id>
cargo run --bin mote -- purge <id> --force
cargo run --bin mote -- reindex
cargo run --bin mote -- gc --dry-run
cargo run --bin mote -- import /path/to/old/markdowns

# 安装配套 Agent Skill
cargo run --bin mote -- skill install
```

## 接入原生 MCP Server

编译发布版：

```bash
cargo build --release --bin mote
```

在 Claude Desktop / Cursor / Antigravity 等 MCP 宿主中配置（安全红线：MCP 层默认禁用硬删除，保护 `topics_locked` 与正文版本乐观锁）：

```json
{
  "mcpServers": {
    "mote": {
      "command": "/Users/jason/code/note/target/release/mote",
      "args": ["mcp", "serve"]
    }
  }
}
```
