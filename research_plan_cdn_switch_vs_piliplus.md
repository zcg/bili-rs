# 研究计划：CDN 无感切换可行性 与 PiliPlus 流畅播放的原因

## 用户问题（原文拆解）

1. bili-rs 现有的「CDN 多源 + 无感切换」机制，在播放长视频时能否做到全程无感、全程流畅？
2. PiliPlus（D:\Projects\PiliPlus）为什么**没有**这套策略，却能较为流畅地播放？
3. PiliPlus 的 CDN 源为什么不会「爬坡后死掉」（限速到无流量/无速度）？

## 查询类型判定

**混合型：深度优先 + 广度优先。**
- 深度优先：核心问题只有一个（"为什么一边卡一边不卡"），但需要从网络层、播放器内核层、CDN 服务端限速机制、协议层（DASH/Range/单连接 vs 多连接）四个角度交叉论证。
- 广度优先：两个独立代码库（bili-rs/Erika 与 PiliPlus/media_kit）需要并行独立调查，再对照。

## 研究子任务划分（4 路并行）

### S1 — PiliPlus 播放源与 CDN 选取（code-explorer）
- 目标：查清 PiliPlus 从 `playurl`/`playurlProj` 拿到 URL 到交给播放器的完整链路
- 关键点：`lib/http/video.dart`、`lib/models/common/video/cdn_type.dart`、`lib/utils/video_utils.dart`、
  `lib/pages/video/controller.dart`、`lib/models_new/video/`
- 要回答：
  - 请求参数（fnval / qn / fourk / prefer_codec / platform）取什么？是 DASH 还是 mp4/flv？
  - 是否做 CDN 测速/排序？是否用 `backup_url`？是否多 CDN 冗余？
  - URL 是否做 host 替换？请求头（Referer / UA / Range）怎么配？
  - 是否有任何"换源 / 重试 / 失败切换"逻辑？

### S2 — PiliPlus 播放器内核与网络参数（code-explorer）
- 目标：查清 `lib/plugin/pl_player/` 与 media_kit fork 的底层配置
- 关键点：mpv 属性（`cache` / `demuxer-readahead-secs` / `network-timeout` / `stream-buffer-size`）、
  是否自定义 AVIO/HTTP、是否分段并发 Range、seek 与缓冲策略、错误处理
- 要回答：为什么它不需要客户端层换源也能扛住慢网？内核自带哪些容错？

### S3 — bili-rs / Erika 当前实现核对（research_subagent）
- 目标：核对 2026-09-02 报告中的 P0 改造（`source.rs` K1~K5、`src/player/policy.rs`）是否已落地
- 关键点：`D:\Projects\Erika\crates\erika\src\source.rs`、`bili-rs/src/player/policy.rs`、
  `bili-rs/src/player/mod.rs`、`bili-rs/src/cdn.rs`、`bili-rs/src/player_window.rs` poll 段
- 要回答：现状与目标的差距；长视频（>30min）场景下哪些环节仍会暴露卡顿

### S4 — 外部资料：B 站 CDN 限速/爬坡机制与业界做法（research_subagent）
- 目标：从外部验证"B 站 CDN 爬坡限速"的真实机制，以及业界播放器对慢连接的通用答案
- 方法：`wechat-article-search` skill（微信公众号，中文一手资料，务必带时间参数）+ `web_search` + `web_fetch`
- 关键词：B站 CDN 限速 爬坡 / upos 镜像 域名 / 视频CDN 单连接限速 1倍码率 / mpv cache-secs 卡顿 /
  dash.js BOLA / ExoPlayer DefaultLoadErrorHandlingPolicy / HTTP Range 多段并发 下载
- 要回答：限速是按连接、按 IP、按 URL 还是按时间？多段并发能否规避？长连接是否会被主动掐断？

## 综合与产出

- 对照表：bili-rs vs PiliPlus 在「源选择 / 连接模型 / 缓冲模型 / 失败处理 / 限速应对」五个维度的差异
- 回答三问：能否无感、PiliPlus 为何流畅、为何其源不死
- 给出可执行的改造建议（基于已有 design_playback_source_rework.md 做增量）
- 输出：`research_report_cdn_switch_vs_piliplus.md`
