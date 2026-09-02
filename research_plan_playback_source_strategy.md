# 研究计划：bili-rs 播放源策略全局梳理（客户端 → 内核）

## 用户问题
1. 能否做到真正的「无感连续播放」（含 CDN 源切换也无感、不转圈）？可行性边界在哪？
2. 现有源选择与切换策略是否合理、是否足够优秀？当前策略被打补丁式修改后是否有结构性问题？

## 查询类型判定
混合型：广度（客户端策略层 + 内核源层 + 业界方案三条独立线）+ 深度（"无感"这一核心命题需多视角论证：内核能力边界、缓冲模型、协议/工程实现、业界实践）。

## 研究任务分解（并行）

### A. 客户端侧（bili-rs）源策略全貌 — code-explorer
- `src/player_window.rs`（8273 行）poll 循环：ABR 升降档、starve 换源、stall 重开、self-heal、Error 恢复
- `src/player/mod.rs`（Erika 封装 API 面）、`src/cdn.rs`（候选源构建/测速/缓存）、`src/service/video.rs`（playurl、CDN 测速）
- 输出：状态机与阈值清单、信号来源、各路切换的触发条件与冷却、游标管理、已知耦合点

### B. 内核侧（Erika）源与缓冲机制 — code-explorer
- `crates/erika/src/source.rs`（3953 行）：open / prefetch / maybe_switch_host / est_bps / 段管理
- `crates/erika/src/playback.rs`：状态机、缓冲水位、饥饿/下溢、seek 与 position 语义
- `crates/erika/src/core.rs`、`presenter.rs`：换源时的 demuxer/decoder 重建与队列处置
- 输出：换源到底发生什么（是否重建解码器、是否清空缓冲、是否 seek、是否阻塞调用线程）

### C. 业界方案与可行性论证 — research_subagent（web）
- HLS/DASH 多 CDN 无缝切换、buffer-based ABR（BOLA）、Netflix/YouTube/Spotify 做法
- 商业播放器（ExoPlayer、AVPlayer、Shaka、hls.js、PiliPlus/ijkplayer）的 failover 语义
- 中文技术文章（微信公众号：wechat-article-search 技能，时间范围 2024-2026）关于「多 CDN 容灾/无缝切源/秒开」的实践
- 输出：可借鉴的机制清单 + 每项的代价与适用条件

## 综合与产出
- 交叉验证 A/B 的事实（换源语义必须落到内核实现，不能凭客户端代码推断）
- 回答「无感」的物理下限：缓冲预算 vs 切换成本（重建连接+解码器+起速）的模型
- 给出现状评估、问题清单（含优先级）、以及分阶段改造路线
- 报告落盘：`research_report_playback_source_strategy.md`
