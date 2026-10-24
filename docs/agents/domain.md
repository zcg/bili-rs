# 领域文档

Engineering skills 探索 codebase 时，应如何消费这个 repo 的 domain documentation。

## 布局：multi-context

这个 repo 的布局是 **multi-context**：每个 context（子项目）目录下有自己的一份 `CONTEXT.md`，repo 根目录的 `CONTEXT-MAP.md` 指向它们。

## 探索前先读取这些

- repo 根目录的 **`CONTEXT-MAP.md`**（如果存在）：它指向每个 context 的一份 `CONTEXT.md`。读取与当前话题相关的每个文件。
- repo 根目录的 **`CONTEXT.md`**（如果存在）：根级术语表，放跨 context 共用的词。
- **`docs/adr/`**：读取与你即将处理区域相关的 ADRs。在 multi-context repos 中，也检查各 context 下 `docs/adr/` 中的 context-scoped decisions。

如果这些文件不存在，**静默继续**。不要标记缺失；不要提前建议创建。`/domain-modeling` skill（经由 `/grill-with-docs` 和 `/improve-codebase-architecture` 调用）会在 terms 或 decisions 实际被解决时懒创建它们。

## 文件结构

Multi-context repo：

```
/
├── CONTEXT-MAP.md                      ← 指向每个 context 的 CONTEXT.md
├── CONTEXT.md                          ← 根级术语表
├── docs/adr/                           ← system-wide decisions
└── <context>/
    ├── CONTEXT.md                      ← context 级术语表
    └── docs/adr/                       ← context-specific decisions
```

本 repo 现状：根目录的 `CONTEXT.md` 与 `docs/adr/`（ADR-0001 到 ADR-0004）已经存在；`CONTEXT-MAP.md` 与各 context 的 `CONTEXT.md` 尚未创建，留到第一次真正写下词条时再建 —— 届时由根目录的 `CONTEXT-MAP.md` 指向它们。

## 使用术语表里的词汇

当你的输出命名某个 domain concept 时（issue title、refactor proposal、hypothesis、test name），使用 `CONTEXT.md` 中定义的 term。不要漂移到术语表明确避免的 synonyms。

如果你需要的概念还不在术语表中，这是一个信号：要么你正在发明项目没有使用的语言（重新考虑），要么确实存在缺口（为 `/domain-modeling` 记录）。

## 标记 ADR 冲突

如果你的输出与现有 ADR 矛盾，明确指出，而不是静默覆盖：

> _与 ADR-0003（播放器 surface 通过 SwapChainPanel 嵌入 XAML 树）矛盾，但值得重新讨论，因为……_
