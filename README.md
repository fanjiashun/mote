# Mote

一款给 macOS 做的本地极简 Markdown 笔记与会议录音工具。打开就写，写完就走，找的时候搜出来。

[![Release](https://img.shields.io/github/v/release/fanjiashun/mote?label=Download&color=111827)](https://github.com/fanjiashun/mote/releases/latest)
[![macOS](https://img.shields.io/badge/macOS-Apple%20Silicon-000000?logo=apple)](https://github.com/fanjiashun/mote/releases/latest)

![Mote 主界面瀑布流](docs/images/stream.png)

## 为什么做它

用过 Obsidian、Notion 这类工具的人大概率都有过同一种挫败感：**目录搭得越工整，平时随手记两句话的门槛就越高。** 还没开始写，先得想放进哪级文件夹、起什么标题、打几个标签；想完一圈，干脆不记了。

后来想通了一件事——两类需求本来就不该硬塞在一起：

- 复杂的长文工程、多级目录归档，继续留在 Obsidian 里挺好；
- **日常一闪而过的想法、随手记、开会录音和纪要**，需要一个零负担的地方：不建文件夹、不起标题也能存，记了几千上万条依然搜得出来。

Mote 就是为这后一半场景做的。

## 几个很固执的设计决定

- **一篇笔记只待在一个「瀑布流」里**：界面上没有文件夹树，也不搞多标签叠加组合。每条笔记只归属 1 个最核心的主瀑布流，省去“它既像 A 又像 B 怎么办”的内耗。跨维度的线索交给自动提取的 `tags` 和搜索，哪怕某篇分错了，也绝不会搜不到。
- **AI 帮你干杂活，但不抢方向盘**：
  - 写两三个字的碎片，零延迟直接进「随手记」；写长了再自动补标题、摘要和归流。
  - 你手动改过的流默认锁定，AI 绝不乱动；你删掉的流会记住，以后不再反复贴回。
  - 想统一整理旧笔记时，跑一次「分类体检」——先给你看改动账单，勾完再应用，不满意一键撤销。
- **开会录音免折腾**：直接用 macOS 原生音频桥同时录麦克风和系统声音（不用装虚拟声卡），离线转写逐字稿、一键出纪要。录音进行中会拦住误退、更新重启和删除操作，保底不丢数据。
- **笔记都在你本地，也给 AI Agent 留了口子**：所有内容都是普通 `.md` 文件（YAML Frontmatter）+ 本地音频/图片，随时能搬走。同时自带 `mote` CLI 和原生 MCP Server，方便 Claude、Cursor 等工具直接查你的笔记，但 MCP 层禁掉了硬删除。

## 界面一览

### ⌘K 瞬查：选定瀑布流直接搜，也能直接问笔记

支持全文 + 语义混合检索，在搜索框前选定某个瀑布流就能只搜这个流里的内容，也可以按会议纪要、待办、图片、代码一键过滤。

![⌘K 搜索与单流筛选](docs/images/search.png)

### 全部瀑布流：轻量总览与时光回放

不想把它做成沉重的目录管理器，只保留星海总览、单星预览、按时间轴回放记录轨迹，以及把两颗星拖到一起合并流。

![全部瀑布流与时光回放](docs/images/explorer.png)

## 安装（macOS）

直接去 [Releases](https://github.com/fanjiashun/mote/releases/latest) 下载 `Mote_<version>_aarch64.dmg` 拖进「应用程序」。

> 独立构建暂未走 Apple 公证，首次打开若提示无法验证开发者，在「系统设置 → 隐私与安全性」点「仍要打开」，或终端执行一次 `xattr -cr /Applications/Mote.app`。放行后，后续版本可在应用内「设置 → 关于与更新」直接升级。

## 本地开发与 MCP

```bash
# 跑一遍 Rust 核心与万级压测
cargo test --workspace

# 启动桌面端（Tauri v2 + React 19）
cd apps/desktop && pnpm install && pnpm dlx @tauri-apps/cli dev
```

接入原生 MCP Server（先 `cargo build --release --bin mote`，再加到你的 MCP 宿主配置）：

```json
{
  "mcpServers": {
    "mote": {
      "command": "/path/to/note/target/release/mote",
      "args": ["mcp", "serve"]
    }
  }
}
```
