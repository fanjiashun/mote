import type { GlobalConfig, Note } from "@/types/mote";

function svgDataUrl(svg: string): string {
  return `data:image/svg+xml;charset=utf-8,${encodeURIComponent(svg)}`;
}

// 精美的极简示意图占位，保证纯浏览器模式下图片预览与缩略图完全可验证
export const MOCK_ASSETS: Record<string, string> = {
  "../assets/20261216-190630-k8f2/spotlight-layout.svg": svgDataUrl(`
    <svg xmlns="http://www.w3.org/2000/svg" width="760" height="360" viewBox="0 0 760 360">
      <rect width="760" height="360" rx="16" fill="#F5F3EE"/>
      <rect x="28" y="28" width="704" height="304" rx="14" fill="#FCFBF9" stroke="#E2DED6" stroke-width="1.5"/>
      <rect x="48" y="48" width="664" height="40" rx="10" fill="#F4F2EC"/>
      <circle cx="70" cy="68" r="6" fill="#4B6B8A" opacity="0.65"/>
      <rect x="88" y="63" width="160" height="10" rx="5" fill="#C9C4BA"/>
      <rect x="520" y="58" width="66" height="20" rx="10" fill="#4B6B8A" opacity="0.16"/>
      <rect x="596" y="58" width="66" height="20" rx="10" fill="#4B6B8A" opacity="0.12"/>
      <rect x="48" y="106" width="240" height="206" rx="10" fill="#F8F6F1"/>
      <rect x="60" y="122" width="216" height="52" rx="8" fill="#4B6B8A" opacity="0.12"/>
      <rect x="74" y="134" width="124" height="9" rx="4.5" fill="#4B6B8A"/>
      <rect x="74" y="151" width="176" height="7" rx="3.5" fill="#9E988E"/>
      <rect x="74" y="192" width="142" height="9" rx="4.5" fill="#BDB7AC"/>
      <rect x="74" y="209" width="164" height="7" rx="3.5" fill="#D5D0C7"/>
      <rect x="74" y="246" width="112" height="9" rx="4.5" fill="#BDB7AC"/>
      <rect x="74" y="263" width="170" height="7" rx="3.5" fill="#D5D0C7"/>
      <rect x="304" y="106" width="408" height="206" rx="10" fill="#FFFFFF" stroke="#ECE9E2"/>
      <rect x="328" y="130" width="190" height="12" rx="6" fill="#2A2926" opacity="0.82"/>
      <rect x="328" y="156" width="352" height="8" rx="4" fill="#D5D0C7"/>
      <rect x="320" y="174" width="372" height="28" rx="6" fill="#4B6B8A" opacity="0.15"/>
      <rect x="328" y="184" width="290" height="8" rx="4" fill="#4B6B8A"/>
      <rect x="328" y="216" width="330" height="8" rx="4" fill="#D5D0C7"/>
      <rect x="328" y="236" width="260" height="8" rx="4" fill="#E3DFD7"/>
      <text x="328" y="288" font-family="-apple-system, sans-serif" font-size="12" fill="#8C867D">⌘K Spotlight · 38% 列表 + 62% 实时命中预览</text>
    </svg>
  `),
  "../assets/20261214-211044-p3x9/desk-sketch.svg": svgDataUrl(`
    <svg xmlns="http://www.w3.org/2000/svg" width="760" height="320" viewBox="0 0 760 320">
      <rect width="760" height="320" rx="16" fill="#EFECE6"/>
      <rect x="90" y="56" width="580" height="208" rx="18" fill="#FCFBF9" stroke="#DDD8CF"/>
      <circle cx="152" cy="120" r="28" fill="#4B6B8A" opacity="0.18"/>
      <path d="M140 120 l8 8 l16 -16" stroke="#4B6B8A" stroke-width="3" fill="none" stroke-linecap="round" stroke-linejoin="round"/>
      <rect x="206" y="102" width="240" height="14" rx="7" fill="#2E2D2A" opacity="0.78"/>
      <rect x="206" y="128" width="380" height="9" rx="4.5" fill="#B8B2A7"/>
      <rect x="206" y="150" width="320" height="9" rx="4.5" fill="#CCC7BD"/>
      <rect x="124" y="196" width="136" height="30" rx="15" fill="#4B6B8A" opacity="0.14"/>
      <rect x="274" y="196" width="136" height="30" rx="15" fill="#4B6B8A" opacity="0.1"/>
      <text x="150" y="216" font-family="-apple-system, sans-serif" font-size="12" fill="#4B6B8A">WAL + FTS5</text>
      <text x="304" y="216" font-family="-apple-system, sans-serif" font-size="12" fill="#6E6A63">Zero Lock-in</text>
    </svg>
  `),
};

const now = Date.now();
const minsAgo = (m: number) => new Date(now - m * 60 * 1000).toISOString();
const hoursAgo = (h: number) => new Date(now - h * 3600 * 1000).toISOString();
const daysAgo = (d: number) => new Date(now - d * 24 * 3600 * 1000).toISOString();

export const INITIAL_MOCK_CONFIG: GlobalConfig = {
  vault_path: "~/Documents/Mote",
  trash_retention_days: 30,
  auto_check_updates: true,
  ignored_update_version: null,
  embedding_preset: "embedding-gemma300m-q4",
  hf_endpoint: "https://hf-mirror.com",
  active_topic_days: 30,
  sidebar_stream_limit: 8,
  theme: "system",
  quick_capture_shortcut: "Alt+Space",
  quick_search_shortcut: "Alt+K",
  auto_organize_enabled: true,
  audit_allow_modify_manual: false,
  audit_treat_imported_as_manual: false,
  auto_create_stream_enabled: true,
  audit_split_mixed_streams: true,
  short_note_fallback_mode: "quick_notes",
  custom_classification_prompt: "",
  pinned_streams: [],
  asr_preset: "sense-voice-small-int8",
  asr_language: "auto",
  recording_default_template: "meeting-standard",
  document_writing_style: "balanced",
  llm_base_url: "",
  llm_api_key: "",
  llm_model: "gpt-4o-mini",
  embedding_base_url: "",
  embedding_api_key: "",
  embedding_api_model: "",
};

export const INITIAL_MOCK_NOTES: Note[] = [
  {
    meta: {
      id: "20261216-190630-k8f2",
      title: "Mote ⌘K 瞬查与 Spotlight 预览交互方案",
      title_source: "user",
      created_at: hoursAgo(2),
      updated_at: minsAgo(8),
      version: 4,
      topics: ["产品设计"],
      topics_locked: true,
      tags: ["搜索", "极简", "Spotlight"],
      summary: "以 ⌘K 左右分栏实时预览为主入口，支持胶囊过滤、命中行扫光与按 Tab 综合问答。",
      has_image: true,
      has_code: false,
      has_todo: true,
      has_link: true,
    },
    path: "~/Documents/Mote/notes/20261216-190630-k8f2.md",
    body: `查笔记 90% 的真实诉求是在 **50ms 内扫到原文**，而不是等 AI 写一段冗长的小作文。

![Spotlight 左右分栏结构](../assets/20261216-190630-k8f2/spotlight-layout.svg)

## 核心体验锚点
- [x] 左 38% 命中上下文高亮列表，键盘 ↑↓ 切换零抖动
- [x] 右 62% 实时正文预览，滚动定位后给命中行 600ms 强调色扫光
- [ ] 支持中文自然时间词（如「近7天」「上周」）自动转为可删除胶囊
- [ ] 在无命中时底部展示 \`↵ 新建此笔记\`，零中断闭环

参考苹果 Human Interface Guidelines：[macOS Search Fields](https://developer.apple.com/design/human-interface-guidelines/search-fields)

#搜索 #极简 #Spotlight`,
  },
  {
    meta: {
      id: "20261216-164512-r4m1",
      title: "SQLite WAL + FTS5 中文分词检索调优笔记",
      title_source: "user",
      created_at: hoursAgo(5),
      updated_at: minsAgo(36),
      version: 3,
      topics: ["工程架构"],
      topics_locked: false,
      tags: ["SQLite", "FTS5", "jieba"],
      summary: "启用 WAL 与 busy_timeout=5000 解决 CLI/MCP/桌面端并发读写锁冲突，配合 jieba 提升中文召回。",
      has_image: false,
      has_code: true,
      has_todo: true,
      has_link: false,
    },
    path: "~/Documents/Mote/notes/20261216-164512-r4m1.md",
    body: `当桌面端、\`mote\` CLI 和 \`mote mcp serve\` 同时读写索引库时，必须打开 WAL 并统一超时参数：

\`\`\`rust
conn.pragma_update(None, "journal_mode", "WAL")?;
conn.pragma_update(None, "synchronous", "NORMAL")?;
conn.pragma_update(None, "busy_timeout", 5000)?;
\`\`\`

### 压测观察
1. 10,000 篇中英混合笔记下，FTS5 BM25 关键词检索 P95 稳定在 **4.2ms**。
2. 结合 RRF（Reciprocal Rank Fusion）合并本地向量结果，语义查全率提升约 31%。

- [x] 写入路径走临时文件 → fsync → 原子 rename
- [ ] 给 \`mote reindex\` 增加增量 hash 跳过逻辑

#SQLite #FTS5 #jieba`,
  },
  {
    meta: {
      id: "20261216-112005-a7c3",
      title: "消除分类熵增：为什么不再做文件夹树",
      title_source: "auto",
      created_at: hoursAgo(9),
      updated_at: hoursAgo(3),
      version: 2,
      topics: ["产品设计"],
      topics_locked: false,
      tags: ["极简", "信息架构"],
      summary: "物理扁平存储 + 动态活跃主题，让用户写完即结束，彻底消除待整理红点焦虑。",
      has_image: false,
      has_code: false,
      has_todo: false,
      has_link: false,
    },
    path: "~/Documents/Mote/notes/20261216-112005-a7c3.md",
    body: `传统笔记软件最大的心智税在于：**还没想好怎么写，先得决定放进哪个文件夹**。

> 写完一条想法应该像把纸条放进温热的抽屉，而不是填一张报关单。

在 Mote 里：
- 物理文件永远躺在扁平的 \`notes/\` 目录，路径永不漂移；
- 左栏只浮现近期真正活跃的主题，30 天不碰自动沉入折叠的「历史主题」；
- 一旦觉得分类发散，随时点一下「无损重洗」，只改逻辑视图，绝不动正文一字。

#极简 #信息架构`,
  },
  {
    meta: {
      id: "20261215-221840-v2n8",
      title: "Agent-Native MCP 与 SKILL.md 协作协议清单",
      title_source: "user",
      created_at: daysAgo(1),
      updated_at: hoursAgo(14),
      version: 5,
      topics: ["AI 与 Agent"],
      topics_locked: false,
      tags: ["MCP", "Skill", "安全边界"],
      summary: "人机共治必须靠协议级隔离：正文与元数据分区、乐观锁 version 校验、MCP 禁止硬删除。",
      has_image: false,
      has_code: true,
      has_todo: true,
      has_link: true,
    },
    path: "~/Documents/Mote/notes/20261215-221840-v2n8.md",
    body: `让 Claude / Cursor / Antigravity 共享同一份本地 Vault 时，必须守住三条红线：

1. **只写元数据红线**：\`organize_note\` 仅改 Frontmatter，绝不触碰正文。
2. **乐观锁防覆盖**：\`update_note_content\` 必带 \`expected_version\`，冲突则转存 \`.mote/conflicts/\`。
3. **禁止硬删除**：MCP 仅暴露 \`trash_note\` 与 \`restore_note\`，不暴露 \`purge_note\`。

\`\`\`json
{
  "mcpServers": {
    "mote": {
      "command": "mote",
      "args": ["mcp", "serve"]
    }
  }
}
\`\`\`

- [x] 提供 \`mote skill install\` 一键安装规范
- [ ] 在设置面板加入健康自检与 MCP JSON 一键复制

参考协议文档：[Model Context Protocol](https://modelcontextprotocol.io)

#MCP #Skill #安全边界`,
  },
  {
    meta: {
      id: "20261214-211044-p3x9",
      title: "本地轻量向量模型三档预设对比实测",
      title_source: "user",
      created_at: daysAgo(2),
      updated_at: daysAgo(2),
      version: 2,
      topics: ["AI 与 Agent"],
      topics_locked: false,
      tags: ["Embedding", "ONNX", "本地模型"],
      summary: "对比 EmbeddingGemma-300M、bge-small-zh 与 Qwen3-Embedding-0.6B 的体积、窗口和空闲卸载内存。",
      has_image: true,
      has_code: false,
      has_todo: false,
      has_link: false,
    },
    path: "~/Documents/Mote/notes/20261214-211044-p3x9.md",
    body: `为了让用户**不配 API Key 也能开箱用语义搜索与自动归类**，采用本体与权重分离 + 空闲 60s 自动卸载策略：

![本地向量与零锁定示意图](../assets/20261214-211044-p3x9/desk-sketch.svg)

| 预设档位 | 模型 | 体积 | 上下文 | 适用场景 |
| --- | --- | --- | --- | --- |
| 默认均衡 | EmbeddingGemma-300M (Q4) | ~220MB | 2048 | 中英混写通用推荐 |
| 极致轻量 | bge-small-zh-v1.5 (INT8) | ~25MB | 512 | 纯中文碎片速记 |
| 长文代码高精 | Qwen3-Embedding-0.6B (Q4) | ~380MB | 32K | 技术长文与代码片段 |

国内网络默认支持 \`HF_ENDPOINT=https://hf-mirror.com\` 镜像源。

#Embedding #ONNX #本地模型`,
  },
  {
    meta: {
      id: "20261213-150321-t9q4",
      title: "本周发布前打磨清单（macOS 桌面端）",
      title_source: "user",
      created_at: daysAgo(3),
      updated_at: daysAgo(1),
      version: 6,
      topics: ["日常计划"],
      topics_locked: false,
      tags: ["待办", "macOS", "动效"],
      summary: "核对 8 处 GPU 微动效、中文拼音 IME 防误触、三栏两级折叠及深浅双色视觉一致性。",
      has_image: false,
      has_code: false,
      has_todo: true,
      has_link: false,
    },
    path: "~/Documents/Mote/notes/20261213-150321-t9q4.md",
    body: `上线前逐项自查，坚持苹果原生克制感：

- [x] 38px 融合标题栏避开红绿灯 76px 留白，支持整条拖拽
- [x] 左栏 180px 毛玻璃支持 \`⌘\\\` 收起，中栏 260px 支持 \`⌘⇧\\\` 收起进入纯纸张专注
- [x] 所有输入框和快捷键拦截 \`isComposing\` 与 \`keyCode === 229\`
- [ ] 验证 \`prefers-reduced-motion\` 下零眩晕降级
- [ ] 用真实碎片笔记实测 ⌘K 命中行扫光定位速度

#待办 #macOS #动效`,
  },
  {
    meta: {
      id: "20261102-094218-h5d1",
      title: "京都秋季手冲咖啡馆散步地图",
      title_source: "user",
      created_at: daysAgo(44),
      updated_at: daysAgo(42),
      version: 2,
      topics: ["旅行灵感"],
      topics_locked: false,
      tags: ["咖啡", "京都"],
      summary: "鸭川沿线几家安静的小店记录，适合清晨带纸笔散步写字。",
      has_image: false,
      has_code: false,
      has_todo: false,
      has_link: true,
    },
    path: "~/Documents/Mote/notes/20261102-094218-h5d1.md",
    body: `清晨七点半的鸭川空气特别清透，沿着木屋町通往北走，挑了三家安静的手冲小馆：

- **Weekenders Coffee Tominokoji**：藏在停车场尽头的京都老町屋，浅烘埃塞俄比亚非常干净。
- **Kurasu Ebisugawa**：木质吧台光线很好，适合看二十分钟书。
- **Walden Woods Kyoto**：纯白空间，没有桌子，坐在阶梯上发呆很舒服。

路线收藏：[Kyoto Morning Walk](https://maps.apple.com)

#咖啡 #京都`,
  },
  {
    meta: {
      id: "20261018-203109-b6w0",
      title: "《禅与摩托车维修艺术》摘录：良质的直觉",
      title_source: "user",
      created_at: daysAgo(59),
      updated_at: daysAgo(55),
      version: 1,
      topics: ["阅读摘录"],
      topics_locked: false,
      tags: ["读书", "极简"],
      summary: "关于古典理性与浪漫美感统一的一段摘录，提醒工具设计避免过度工程化。",
      has_image: false,
      has_code: false,
      has_todo: false,
      has_link: false,
    },
    path: "~/Documents/Mote/notes/20261018-203109-b6w0.md",
    body: `> 真正让你慢下来的，往往不是工具不够强，而是工具不停提醒你去管理它。

把复杂度沉进底层内核，把界面留给呼吸、留白与当下的句子。好工具应该像一支顺手的铅笔：拿起来就能写，放下就忘掉它的存在。

#读书 #极简`,
  },
];

export const INITIAL_MOCK_TRASH: Note[] = [
  {
    meta: {
      id: "20261210-141522-z1k7",
      title: "旧版文件夹树原型草稿（已废弃）",
      title_source: "user",
      created_at: daysAgo(12),
      updated_at: daysAgo(6),
      deleted_at: daysAgo(3),
      version: 1,
      topics: ["产品设计"],
      topics_locked: false,
      tags: ["草稿"],
      summary: "早期多级嵌套文件夹方案，实测制造分类焦虑，已决定彻底放弃。",
      has_image: false,
      has_code: false,
      has_todo: false,
      has_link: false,
    },
    path: "~/Documents/Mote/.trash/20261210-141522-z1k7.md",
    body: `早期设想过 3 层目录树 + 收件箱计数红点，但自己试用了两天就觉得压迫感很强。

最终改为物理扁平 + 动态活跃主题，这份草稿移入回收站留档 30 天即可。`,
  },
  {
    meta: {
      id: "20261209-183000-q8e4",
      title: "临时测试命令碎片",
      title_source: "auto",
      created_at: daysAgo(15),
      updated_at: daysAgo(7),
      deleted_at: daysAgo(5),
      version: 1,
      topics: ["工程架构"],
      topics_locked: false,
      tags: ["CLI"],
      summary: "测试 cargo test --workspace 与 mote import 迁移的临时记录。",
      has_image: false,
      has_code: true,
      has_todo: false,
      has_link: false,
    },
    path: "~/Documents/Mote/.trash/20261209-183000-q8e4.md",
    body: `\`\`\`bash
cargo test --workspace
mote search "SQLite" --json
\`\`\``,
  },
];
