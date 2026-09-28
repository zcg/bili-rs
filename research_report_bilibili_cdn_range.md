# B 站 CDN 长连接 / 大范围 Range 行为 与 成熟客户端做法 —— 对外调研报告

> 调研目标：回答「B 站 `*.bilivideo.com` CDN 在大范围 Range 长连接上到底怎么表现」以及「成熟客户端怎么做」。
> 本报告**纯调研**，未改动任何代码。
> 报告时间窗：2026-08 ~ 2026-09（引用的资料日期见各处）。
>
> **证据分级约定**（每条结论都标了级别，请按级别采信）：
> - 【一手】= 本报告作者**亲自打开**该 URL 的正文 / 该仓库源码文件读到，并摘录原文。
> - 【搜索摘要】= 只拿到搜索引擎返回的摘要，**未**打开正文核实。
> - 【推断】= 本报告作者的推理，**没有直接出处**，且已写明推理依据。
> - 【未找到】= 公开资料里没查到，请勿当成"不存在"，只表示"本次没查到"。

---

## 0. 调研过程与工具限制（先说清楚，避免误信）

- 本机 `web_fetch` 工具**不可用**（provider `tabbit-browser` 未就绪）；`web_search` 的默认引擎（deepseek）**余额不足**。
  实际可用的检索路径是：`advanced_search` 指定 `engine=ddg|exa|keenable`（`bing` 在本会话返回完全无关的结果，已弃用）；
  以及 `pwsh` + `Invoke-WebRequest` 直连抓取：
  - `raw.githubusercontent.com` ✅ 可用（读源码/README 首选）
  - `github.com` 的 HTML 页面 ✅ 可抓（但**评论区是 JS 懒加载，抓不到**，所以 GitHub issue 的**评论正文本报告未能读到**）
  - `api.github.com` ❌ 被限流（403），无法取 issue JSON
  - `codeload.github.com` ✅ 可用 → **直接下载了 5 个客户端的完整源码到本地做源码级核实**（BBDown / yutto / you-get / yt-dlp / bilibili-downloader-gui）
  - `reddit.com` ❌ 直连 403；`besthub.dev` ❌ 403；`ask.csdn.net` ❌ 521
- **凡标【一手】的，都是本报告作者确实读到了原文/源码行**。凡只有摘要没打开正文的，一律标【搜索摘要】。

---

## 1. 结论先行

### 1.1 直接回答：「B 站 CDN 每连接只给约 1MB」有出处吗？

**没有。在本次调研覆盖的全部公开资料中，找不到任何一条"B 站 CDN 单连接字节上限 = 约 1MB"的直接证据。**

具体说：

| 我们猜的机制 | 公开资料里的情况 |
|---|---|
| 「单连接字节上限 ≈1MB」 | **【未找到】** 没有任何资料提出过这个数字或这个概念 |
| 「单连接时长上限」 | **【未找到】** 没有具体秒数的公开说明 |
| 「单请求总字节上限」 | **【未找到】** |
| 「单连接被限速（rate shaping）」 | **✅ 有大量独立证据**（见 1.2）——这是**最接近的已证实现象** |
| **「CDN 会少给数据 / 提前收线」** | **✅ 有 3 个互相独立的项目各自确认**（见 1.5） |
| 「CDN 因客户端慢/空闲而重置连接」 | **✅ 有旁证**（见 1.3） |
| 「CDN 内部按固定分片切分」 | **✅ 有 B 站官方一手材料**（见 1.4）——这是「分片对齐」概念的官方依据 |
| **本次调研的独立复现尝试** | ❌ **未复现**：另一名调研者在 **8 个 CDN 节点**上用开放结尾 `Range: bytes=0-` 拉取，**没有一次被服务端在 ~1MB 处断开**；其中 `upos-sz-mirrorcos` 一次读完 **10.7 MB / 4.28 s 未断**（详见 2.3）。**这是负面证据，同样必须采信。** |

结论：**"每 ~1MB 重建一次"这个具体形态，我们没有找到任何外部先例或解释。它必须由我们自己在真机上量。**
但**"CDN 会在中途少给数据、声明了完整长度却提前结束"这个现象本身，有三个独立项目各自踩到并写进了代码/注释**（见 1.5）——这一点是**可以被外部证据支撑的**。
不要把它当成"CDN 的已知行为"写进注释——那正是用户明确零容忍的"结论建立在不存在或不成立的机制上"。

### 1.2 但确有多条**独立**证据指向「单连接被限速」——而且量化值高度一致

这是本次调研**最有价值的发现**：至少 5 条互相独立的公开记录，都指向"B 站 CDN 对**单条连接**的吞吐有明显限制，且并行多条连接能显著突破"。

| # | 证据 | 量化数字 | 级别 |
|---|---|---|---|
| 1 | `bilibili-cdn-fix`：同一主机上 **6 条并行连接 vs 1 条连接** 的对照实测 | **6 连接 ≈400 Mbps，单连接 ≈14 Mbps（约 30×）** | 【一手】 |
| 2 | `yt-dlp` issue #10849 的用户实测 verbose 日志 | 单连接恒定 **776.88 KiB/s**、**1.00 MiB/s**；标题即 "1MB/s throttled download speed" | 【一手】 |
| 3 | `bilibili-downloader-gui` 源码注释（记录了真实日志日期） | "**every reconnect, cross-CDN or not, jumped to 3–6 MB/s before decaying again**" | 【一手】 |
| 4 | V2EX t/1220943（海外，2026-06-17） | 换 CDN 节点后 **200 kbps → 6–7 Mbps** | 【一手】 |
| 5 | `bili-cdn-dns-pin` README | 澳洲千兆宽带：默认源**全线超时 0 Mbps**，钉住本地节点后 **571 Mbps** | 【一手】 |

其中第 3 条尤其重要，因为它是**另一个同类项目自己的工程结论**，而不是用户抱怨：

> `bilibili-downloader-gui` `src-tauri/src/utils/downloads.rs` 注释原文：
> *"rate shapers throttle by **connection age**, not by CDN — fresh connections re-accelerate even on the same host"*
> *"the observed slowdown is **per-connection, not per-CDN** (fresh connections re-accelerate on the same host — 2026-08-31 52MB download log: every reconnect, cross-CDN or not, jumped to 3–6 MB/s before decaying again)"*

同项目 `constants.rs` 直接把阈值钉在 1 MB/s：

```rust
pub const MIN_SPEED_THRESHOLD: u64 = 1024 * 1024; // 1MB/s
```

**注意这 5 条数字的落点**：单连接落在 **0.1 ~ 1 MB/s** 区间，而多连接能到 **6~50 MB/s**。
我们的真机观测是 **≈0.5~1 请求/秒、每请求 ~1MB**，也就是 **≈0.5~1 MB/s**——**落在同一个区间**。
所以"我们被按单连接限速"这个解释，与外部证据**在量级上是自洽的**。

### 1.3 「连接被 CDN 主动关掉」有旁证，但都不是 1MB

- **【一手】** `bilibili-downloader-gui` `constants.rs` 的限速器下限注释里直接用了这个词：
  > *"...kernel/hyper buffers can drain deep enough for **CDN write-idle resets** to churn connections."*
  > （即：客户端长时间不读 → 内核/hyper 缓冲被抽干 → **CDN 因"写空闲"把连接重置**）
  这是"停读 → 被 CDN 重置"这条链路的**第一手旁证**，说明**这个机制在 B 站 CDN 上真实存在**。
  对我们的意义极大：我们的新模型正是"缓冲满就停读（TCP 窗口背压）"，**这恰好是触发 write-idle reset 的行为**。
- **【一手】** `yt-dlp` issue #17254（Malaysia，2026-07-19）：声明了完整长度却中途断，且**重试后配额急剧递减**：
  ```
  [download] 50.0% of 99.21MiB ... Got error: 52575385 bytes read, 51458649 more expected. Retrying (1/10)...
  Retrying (2/10): 540910 bytes read, 51458649 more expected
  Retrying (3/10):  17646 bytes read, ...
  Retrying (4/10):   2286 bytes read, ...
  Retrying (5/10):   1262 bytes read, ...
  Retrying (6..10/10): 238 bytes read, ...
  ```
  注意：**它不是"每次给 1MB"，而是"第一次给到 52.5MB 才断，之后越给越少"**。
  这更像是"触发了某种惩罚/令牌耗尽"，**而不是"每连接固定字节配额"**。
- **【一手】** `bilibili-cdn-fix` benchmarks 表中，`upcdnbda2` 节点的一次读取备注为 **"one read closed body early"**（body 提前关闭），但**没给字节数**。

### 1.4 我们**拿到了 B 站官方**关于 CDN 内部分片机制的说明（这是本报告最硬的一块）

**B 站官方技术号文章**《B站下行CDN架构的探索与应用》（2024-04-23）里，罕见地直接讲了点播请求在 CDN 网关内部怎么被切：

> **点播负载均衡策略**
> 因点播文件大小普遍大于缓存组件的**分片大小**，所以在网关组件这边**根据分片大小进行切分**，并用一致性哈希方式进行负载均衡，虽然做法很糙，但也足够用。
> 这里我们**在 nginx http slice 模块上进行了改造**，原有的 `http_slice_module` 存在以下几个问题：
> 1）**对齐后的 offset 会导致读放大**（存在冗余数据），原设计是为了缓存，但我们架构有专门的缓存组件，并不需要 nginx 做缓存；
> 2）**一定是前面的子请求结束后，才能发起下一轮的子请求**，这可能导致非预期的"等待"（假设用户请求被切成 N 个请求，则需要多等待 N-1 个 http header 的结果）。
> 我们的做法是**增加预取窗口**，在 subrequest-2 收到 http header 时，会触发 subrequest-3 请求的发送，**同时控制同一时间只会存在两个 subrequest**，这样保证 nginx 内存不会过于膨胀，同时也不会对后端节点造成过大压力。

同一篇文章还写明网关的对外协议：

> 网关组件：对外提供用户的访问协议（**H1、H2、H3**），具备对访问流量进行鉴权、收敛等功能

**这段官方材料能推出什么（可证部分）**：
1. ✅ B 站 CDN 网关**确实按"分片大小"切分点播文件**，用的就是 nginx slice 那套机制（`get_slice_size`、`shrink_to_fit` 都在贴出的代码里）。
2. ✅ **"对齐（align）"这个词在 B 站 CDN 内部是真实存在的概念**——文章原话"对齐后的 offset 会导致读放大"。
3. ✅ 分片大小由 CDN 侧配置（`get_slice_size`），**客户端看不到、也无法从响应头得知**。
4. ✅ 单个客户端请求在网关内部会变成 **≥1 个子请求链**，且**同时只跑 2 个**。

**这段官方材料不能推出什么（别过度解读）**：
- ❌ 文章**没有**给出分片大小的具体数值（所以"1MB"仍然是猜的）。
- ❌ 文章讲的是**CDN 内部**（网关→缓存/回源）的切分；对客户端而言 `http_slice_module` 是**透明的**——正常情况下客户端仍收到一个连续的 206 响应。**不能**据此外推"所以客户端每 1MB 会被断一次"。
- ❌ "同时只会存在两个 subrequest"是 nginx **内存保护**，不是限速策略。

### 1.5 「CDN 少给数据 / 声明完整却提前收线」——**三个独立项目各自确认**

这是本次调研**第二重要的发现**。三个互不相关的项目，都在自己的代码/注释里记录了同一个现象：

| 项目 | 原始表述（我读到的原文） | 出处 |
|---|---|---|
| **Bili23-Downloader** (Python) | 源码注释：**"若是最后一个切片且 CDN 数据缩水，它将以实际值为准"**；另有 `"Chunk mismatch (Expected: {expected_size}, Got: {downloaded}), triggering retry."`；以及 **"服务端返回的 Content-Length 大于分片实际剩余时"** 的专门分支 | [downloader.py](https://github.com/ScottSloan/Bili23-Downloader/blob/main/src/util/download/downloader/downloader.py) L305、L360-367、L271 |
| **bilibili-downloader-gui** (Rust) | *"Size mismatch typically indicates CDN edge cache corruption or **rate-limit cutoff**. Rotate to a different CDN immediately instead of retrying the same node, which **tends to reproduce the same truncated response**."* | [downloads.rs](https://github.com/j4rviscmd/bilibili-downloader-gui/blob/main/src-tauri/src/utils/downloads.rs) |
| **yt-dlp** 用户 #17254 (Malaysia) | 完整 verbose 日志：99.21 MiB 下到 52.5MB 处断，重试 10 次配额递减至 238 字节 | [issue #17254](https://github.com/yt-dlp/yt-dlp/issues/17254) |

**这三条都指向：B 站 CDN 会在传输中途少给字节，且"重试同一个节点往往复现同样的截断"。**
但注意：
- 三者**都没有**给出"每 1MB"这个粒度；
- Bili23 的证据是"最后一个切片"（**分片末尾**）最容易出现数据缩水——这更像"**分片尾部不完整**"，而不是"每 1MB 断一次"。
- yt-dlp #17254 是在 **52.5MB** 处断的，**离 1MB 很远**。

→ 所以：**"CDN 会提前收线"可证；"CDN 每 1MB 收线"不可证。**

### 1.6 我的推断（明确标为【推断】，供实验设计用，不可当结论）

结合上面 1.2 / 1.3 / 1.4，对"每 ~1MB 收线"我给出**四个可检验的假说**，按可能性排序：

**假说 A（最可能）：「停读 → 空闲 → 被收线」，与 1MB 无关，1MB 是巧合。**
- 依据：bbgui 的 "CDN write-idle resets" 注释【一手】；我们的模型是"缓冲满即停读"。
- 检验方法：读代码里环形缓冲的**填满阈值**，和真机测"每请求平均字节数"对比。若"每请求字节数 ≈ 缓冲窗口字节数"，则成立。
- 反证条件：若在**持续不间断读**（缓冲永不填满）的情况下仍每 ~1MB 断，则 A 不成立。

**假说 B：CDN 内部 slice 子请求链在中途失败 → 响应头已发出（完整 Content-Range）→ 只能断连。**
- 依据：1.4 的官方 nginx slice 机制【一手】+ 官方承认"原来是串行子请求，会等待"。
- 若某节点的缓存/回源在第 k 个 slice 上超时或失败，nginx 已经发出了 206 头和完整 `Content-Range`，**无法再改状态码，只能中断 body**——这**精确匹配**我们观测到的"声明完整长度却提前收线"。
- 检验方法：观察"断点位置"是否**落在某些固定边界上**（比如都是 1MiB 整数倍偏移）。这是**假说 B 的判决性实验**，见第 4 节。
- 若断点位置随机、且与缓冲区大小相关 → B 不成立。

**假说 C：单连接被限速到极低速率 → 触发我们自己的读超时/重连，而不是 CDN 断我们。**
- 依据：1.2 的 5 条限速证据【一手】。
- 检验方法：我们的分桶计数里 `early_close` vs `reset` vs `empty` 的比例。若 `early_close` 主导且伴随"读到的是 body 传输错乱"，更偏 B；若主要是超时后我们自己 reset，更偏 C。

**假说 D（必须排除，否则前面的推断全部作废）：请求数放大来自 **demux 层的 seek/跳读**，根本不是 CDN 断连。**
- 依据【一手】：`blog.dreamfever.me` 那篇《排查 FFmpeg 请求过多的问题》记录了一个**形态几乎一样**的案例：
  一个 **22 MB** 的 mp4，产生了 **1585 个** `Range: bytes=X-` 请求，每个请求一个**一次性 TCP 连接**（日志里是 `Connection: close`）。
  根因**不是** CDN：而是 **MP4 的 interleave（音视频交错）不良**，demuxer 需要**前后跳读**，每次跳读就新开一条连接。
  作者抓到的 Range 起点是 **来回跳动**的：`1562133 → 1999391 → 1577362`（"成前后跳跃形式前进"，**不是单调递增**）。
  出处：https://blog.dreamfever.me/posts/2024-06-09-poor-performance-of-ffmpeg-i-url/
- **这条对我们的杀伤力**：我们的内核同样跑 FFmpeg demux；B 站的 m4s 里视频/音频**是分离的两条流**（DASH），单条流理论上 interleave 压力小，**但不能先验假设**。
  另外：FFmpeg 的 HTTP 层**默认就发 `Connection: close`**，也就是"每个 Range 请求 = 一条新连接"是它的固有行为。
- **判决方法（极其便宜）**：把每一次发请求时的 `Range` 起点往下打一条日志，然后看**起点序列**：
  - **单调递增**（大致按断点前进）→ 真的是"连接被断、我们从断点续" → 假说 A/B/C 成立；
  - **前后跳跃** → 是 demux 在 seek → **假说 D 成立，前面的 CDN 结论全部不适用**，该修的是读取窗口/交错，不是请求模型。
- **辅助判据**：真机上 `stream_reconnects_reset` 是否真的为 0。
  ⚠️ 目前 `early_close=7 / reset=0` 这个数据是 **mock 服务器**产生的，**不能代表真机**。真机上必须先确认这个比例，再谈 CDN。

---

## 2. 逐家对比表：成熟客户端到底怎么请求

**全部数据为源码级【一手】核实**（源码已下载到本地逐个文件读过，文件路径随行给出）。

### 2.1 总表

| 客户端 | 单次请求粒度 | 并发 | 续传/失败策略 | 特殊头 | 出处（可点开） |
|---|---|---|---|---|---|
| **BBDown** (.NET) | **每片 20 MiB**（`perSize = 20*1024*1024`），**显式有界** `Range: bytes=X-Y`；**最后一片用开放结尾** `bytes=X-` | 默认 `MultiThread=true`，`Parallel.ForEachAsync`（并行度=CPU 核数，无显式上限）；`-cmcc-` 域名**强制单线程** | 长度不符 → `throw "Retry..."`，最多 3 次重新下整片 | `Referer: https://www.bilibili.com`（android 平台不加）、`UA: Mozilla/5.0`、**`If-Range`（用本地 .tmp 的 LastWriteTimeUtc）**、Cookie | [BBDownDownloadUtil.cs](https://github.com/nilaoda/BBDown/blob/master/BBDown/BBDownDownloadUtil.cs) · [MyOption.cs](https://github.com/nilaoda/BBDown/blob/master/BBDown/MyOption.cs) · [Program.Methods.cs](https://github.com/nilaoda/BBDown/blob/master/BBDown/Program.Methods.cs) |
| **yt-dlp** (Python) | **默认「一个请求读到底」**：`http_chunk_size` 默认 **`None`**，且 bilibili extractor **未设置**它 | 单连接（除非 `-N` / 外挂下载器） | 失败重试 10 次（`--retries`），续传靠 `Range: bytes=<pos>-` + **校验 `Content-Range` 匹配** | `_HEADERS` 含 `Referer: https://www.bilibili.com/` | [options.py](https://github.com/yt-dlp/yt-dlp/blob/master/yt_dlp/options.py)（`default=None`）· [downloader/http.py](https://github.com/yt-dlp/yt-dlp/blob/master/yt_dlp/downloader/http.py) · [extractor/bilibili.py](https://github.com/yt-dlp/yt-dlp/blob/master/yt_dlp/extractor/bilibili.py) |
| **you-get** (Python) | **开放结尾** `Range: bytes=<received>-`，**无分片上限** | 单线程 | 循环里重新设 `Range` 从 `received` 继续 | 每个 extractor 自己的 `Referer` | [common.py](https://github.com/soimort/you-get/blob/develop/src/you_get/common.py) |
| **yutto** (Python) | 有界 `Range: bytes=<start>-<end>`（测试断言 `bytes={resume_offset}-{len(payload)-1}`） | 见其 planner（本报告未逐行核实并发常量） | **明确模拟并处理三类故障**：`IGNORE`（忽略 Range 返回 200）、`TRUNCATE`（截断）、`WRONG_CONTENT_RANGE`（Content-Range 起点错） | 未逐行核实 | [tests/helpers/http_range_server.py](https://github.com/yutto-dev/yutto/blob/main/tests/helpers/http_range_server.py) · [tests/test_processor/test_downloader.py](https://github.com/yutto-dev/yutto/blob/main/tests/test_processor/test_downloader.py) |
| **bilili** | **本报告未取到**（仓库 `yutto-dev/bilili` 当前 `master`/`main` 均 404，未定位到可用分支） | — | — | — | 【未找到】 |
| **aria2**（B 站场景常用配置） | `-k` 最小分片；**社区推荐 `-k1M`** | **`-x16 -s16`**（16 连接/16 分片） | aria2 自带 | 由 yt-dlp 传 | [yt-dlp #14498](https://github.com/yt-dlp/yt-dlp/issues/14498) · [bilibili-cdn-fix README](https://github.com/chrisliu298/bilibili-cdn-fix) |
| **mpv + yt-dlp** | **依赖 yt-dlp 给的 URL，自己一个 GET 顺序读到尾**（`libavformat` 的 http 协议，不分片） | 每条流 1 连接（DASH 双轨=2 连接） | 无换源逻辑；缓冲配置 `cache-secs` / `demuxer-max-bytes` 决定能扛多久 | yt-dlp 注入的 header（mpv `ytdl_hook` 有 header 传递的历史 bug，见 #9973） | [mpv #9973](https://github.com/mpv-player/mpv/issues/9973) · [mpv #16591](https://github.com/mpv-player/mpv/issues/16591) |
| **PiliPlus** (Flutter) | **mpv/libavformat 单 GET 读到尾**；EDL 合成音视频两路 | 2 | **只有"重开同一个 URL"，没有任何换源/换 CDN/多候选轮换** | 注入 `UA` + `Referer` | 见 2.2（本仓库既有报告对 `D:\Projects\PiliPlus` 的源码分析） |
| **官方网页端** | **DASH 顺序 Range 请求**，粒度由 `sidx` 索引算出（**有界**）；见 2.3 | **每条轨道 ~1 条 TCP 连接** | MSE 缓冲 + 播放器内部重试 | 浏览器原生 | 见 2.3 |
| **Bili23-Downloader** (Python) | **每片 4 MiB**（`self.chunk_size = 4*1024*1024`），**显式有界** `Range: bytes={chunk_start+written}-{chunk_end-1}`；分片起点 = `chunk_index × chunk_size`（**从 0 自然对齐**） | 连接池 `MAX_CONNECTIONS=48` / `MAX_KEEPALIVE=24`（进程级，非单任务并发）；任务级并发由调度器管 | 片内断点续传（`written` 保留，最多 `max_retries` 次）；**服务端忽略 Range 返非 206 → 整片从头重来**；**同 CDN 不轮换**（bbGUI 注释点名："**Bili23-Downloader avoids this by never switching CDN mid-download**"） | 探测文件大小用 **`Range: bytes=0-0`**（1 字节！） | [downloader.py](https://github.com/ScottSloan/Bili23-Downloader/blob/main/src/util/download/downloader/downloader.py) · [download_url.py](https://github.com/ScottSloan/Bili23-Downloader/blob/main/src/util/network/download_url.py) |
| **bilibili-downloader-gui** (Tauri/Rust) | **每片 32 MiB 显式有界** `Range: bytes={s}-{e}`（`DEFAULT_SEGMENT_MB = 32`）；**并发默认 1** | 默认 **1**（注释：曾被硬编码为 1，因为"Bilibili CDN is unstable with parallel range requests"；后改为可配置） | 极精细：同 CDN 续传 ×2 → 换 CDN 全片重下；跨 CDN **禁止**拼接；续传前**重取尾部 64 KiB 比对**；1 MB/s 低速判定 + 同 CDN 重连 ×3 | `Referer`；`pool_idle_timeout=120s`、`tcp_keepalive=60s`、`timeout=120s`、`connect_timeout=10s` | [constants.rs](https://github.com/j4rviscmd/bilibili-downloader-gui/blob/main/src-tauri/src/constants.rs) · [downloads.rs](https://github.com/j4rviscmd/bilibili-downloader-gui/blob/main/src-tauri/src/utils/downloads.rs) · [cdn_selector.rs](https://github.com/j4rviscmd/bilibili-downloader-gui/blob/main/src-tauri/src/utils/cdn_selector.rs) |

### 2.1b 补充：第二轮的源码级核实（覆盖了更多客户端，**并修正上面的部分印象**）

第二轮核实把源码又逐个文件读了一遍，有几处**必须修正上面的印象**，也补上了几个漏掉的客户端。

#### ① yutto 已经重写成 Rust 内核 `haya`——**它的选择与 BBDown 完全不同，而且是最新、最认真的一个**

`yutto` 现在默认参数（`src/yutto/cli/settings.py` / `cli.py`）：

```python
num_workers: Annotated[int, Field(8, gt=0)]
block_size:  Annotated[float, Field(0.5)]     # CLI 帮助："分块下载时各块大小，单位为 MiB，默认为 0.5MiB"
```
Rust 侧常量（`rust/crates/haya/src/model.rs`）：
```rust
pub const DEFAULT_PAGE_SIZE: usize = 64 * 1024;
pub const DEFAULT_BLOCK_SIZE: usize = 512 * 1024;   // 0.5 MiB
pub const DEFAULT_WINDOW_PAGES: usize = 128;
pub const DEFAULT_WORKERS: usize = 8;
pub const DEFAULT_MAX_ATTEMPTS: usize = 3;
source_cooldown: Duration::from_millis(250),
attempt_timeout: Duration::from_secs(30),
```
Range 形式（`rust/crates/haya-http/src/lib.rs`）——**封闭结尾**：
```rust
request.headers_mut().insert(
    RANGE,
    HeaderValue::from_str(&format!("bytes={}-{}", range.start, range.end - 1))
);
request.headers_mut().insert(ACCEPT_ENCODING, HeaderValue::from_static("identity"));
```
**而且它主动把 `If-Range` 剥掉**（原注释）：
```rust
/// The client's default headers must not contain `If-Range`: reqwest adds
/// missing default headers when executing a request, after this adapter has
/// deliberately stripped any per-source `If-Range` value.
request.headers_mut().remove(IF_RANGE);
```
其它：探测用 `bytes=0-1`；**必须看到 `Content-Range` 才接受响应**（`satisfied_content_range`，否则报 `Protocol` 错误）；有**动态二分拆分**（`split_range` 按 `page_size` 二分）；源健康度按 `(failures, in_flight, id)` 排序并做**最多 8 倍冷却**。

> ⚠️ **这条与我方建议直接相关**：yutto 是**封闭分片 + 8 并发 + 强制 identity + 剥离 If-Range + 强校验 Content-Range**。**其中"剥离 If-Range"和"强制 identity"与我们在用的做法相反。**

#### ② yt-dlp 的真实默认：**全新下载根本不发 `Range`**

`yt_dlp/downloader/http.py`：
```python
        if ctx.resume_len > 0:
            range_start = ctx.resume_len
        elif req_start is not None:
            range_start = req_start
        elif ctx.chunk_size > 0:
            range_start = 0
        else:
            range_start = None          # ← 全新下载：没有 Range
        has_range = range_start is not None
        if has_range:
            request.headers['Range'] = f'bytes={int(range_start)}-{int_or_none(range_end) or ""}'
```
- `--http-chunk-size` 官方帮助原文：*"Size of a chunk for chunk-based HTTP downloading, e.g. 10485760 or 10M (**default is disabled**). May be useful for **bypassing bandwidth throttling imposed by a webserver** (experimental)"* → 默认 `None`。
- `--retries` 默认 **10**；读块 `block_size` 1024 起步自适应（上限 4 MB）；`_TEST_FILE_SIZE = 10241`。
- `extractor/bilibili.py` 全文 2671 行 **grep 不到任何 `Range` 代码、也没有 `downloader_options`**，只有 `_HEADERS = {'Referer': 'https://www.bilibili.com/'}`。
- **yt-dlp 内建给 aria2c 的固定参数**（`downloader/external.py`）：`-x16 -j16 -s16 --min-split-size 1M --always-resume=false --http-accept-gzip=true`。

#### ③ bilili（上次 404 是我找错分支了——在 `main` 分支）

`src/bilili/handlers/downloader.py` 全文 97 行：
```python
def __init__(self, url, local_path, mirrors=[], range=(0, "")):
...
    while not downloaded:
        headers["Range"] = f"bytes={self.size + self.range[0]}-{self.range[1]}"   # 开放结尾
        ...
        # size 检验，因为有时明明没下完仍然会停止下载
```
→ **开放结尾 + `while not downloaded` 无限重试 + 多 mirror 随机选**。源码注释本身承认「**明明没下完仍然会停止下载**」。

#### ④ aria2 官方默认值与被忽略的关键机制

官方手册原文：`-x` **默认 1**、`-s` **默认 5**、`-k` **默认 20M**、`--max-tries` **默认 5**、`--lowest-speed-limit` 默认 0。
- **关键**：*"aria2 does not split less than **2×SIZE** byte range"* → 默认 `-k 20M` 时，**小于 40 MB 的文件根本不会分片**，`-x`/`-s` 调多大都没用。
- 社区配置（`fsaimon/aria2.conf`、`P3TERX/aria2.conf`）都把 `-x` 提到 16、`-k` 降到 1M~4M，**正是为了让中小文件也能切多片并发**。

#### ⑤ 其余补齐

| 客户端 | 粒度 | 并发 | 摘要 |
|---|---|---|---|
| **PiliPlus**（离线下载器，非播放器） | **开放结尾** `headers: {'range': 'bytes=$received-'}`，HTTP/1.1、纯 stream、**零分块** | 每流 1 连接；DASH 视频+音频 = 2 个独立 DownloadManager | 建连失败**删文件**，流中途失败**保留残片**可续 |
| **AsyncBilibiliDownloader** | **0.5 MiB 封闭分片**（`chunk_size = 524288`），探测 `bytes=0-1` | **默认 6** asyncio worker | 单块 TimeoutError **无限重试**；多 backup URL 轮换 |
| **bilitoolkit** | **固定 `Range: bytes=0-`** | 单连接 | 按本地 size 定位写；失败切 backup_url 或重解析过期直链 |

#### ⑥ **两种流派**（这是第二轮最重要的结论）

| 流派 | 谁 | 请求形态 | 怎么对待"服务端提前收线" |
|---|---|---|---|
| **A. 分片下载器** | BBDown（20 MiB）、yutto/haya（**0.5 MiB**）、AsyncBilibiliDownloader（0.5 MiB）、aria2（`-k 1M~4M -x16`） | 持续发**封闭** `bytes=X-Y` | 每片都是**独立可重试的小工作单元**，断片只重下这一片 |
| **B. 流式/单连接** | yt-dlp 默认（**连 Range 都不发**）、you-get、bilili、PiliPlus、bilitoolkit | **开放结尾** `bytes=<n>-` 长连接 | **把"提前收线"当成常规事件吸收**：读不到字节就立刻用新偏移重连（you-get 甚至不抛错，直接 `continue`） |

→ **对我们是双重启示**：
1. **开放结尾长连接本身不是错**——B 流派的成熟实现在用，且它们**不靠"让一条连接活得更久"取胜，而靠"重连的成本极低"**（不重下、不重建缓冲、不打断播放）。
2. 但 **A 流派（尤其是最新的 yutto）选择把连接的寿命做成明确的小单元**，而且 yutto 的 0.5 MiB 与"~1MB 一条连接寿命"是**同一量级**。

#### ⑦ 关于并发，**证据是互相矛盾的**（必须如实说）

- 反对并发：bbGUI 注释 *"Parallel Range requests have been observed to **destabilize** Bilibili's CDN"*，因此它把并发**钉死在 1**，连 CDN 探测并发都提醒"不要超过 2"；BBDown 对 `-cmcc-` 域名**强制单线程**（作者显然知道某些 CDN 不能多线程）。
- 支持并发：yutto 默认 **8 workers** + 多镜像源；BBDown 默认 CPU 核数并发；AsyncBilibiliDownloader 默认 6；aria2 社区配置普遍 16。
- **无法从资料判定谁对**——因为这取决于**限速是 per-connection 还是 per-IP**（见第 4 节疑问 3）。**在测出这一点之前，不要照搬任何一家的并发数。**

### 2.2 PiliPlus（仓库：[bggRGjQaUbCoE/PiliPlus](https://github.com/bggRGjQaUbCoE/PiliPlus)；下列结论来自本仓库既有的**源码级静态分析**，不是外部文章）

本仓库已存在一份对 `D:\Projects\PiliPlus` 的源码级对照报告，其结论摘录如下（**出处是本仓库的 `research_report_cdn_switch_vs_piliplus.md`，属源码静态分析，不是外部文章**）：

- 播放源：默认 `CDNService.backupUrl` → **原样使用 B 站调度返回的 URL，不做 host 替换**。
- 明确**跳过 `os == 'mcdn'` 与 `*.mcdn.bilivideo.*`** 的 PCDN 节点。
- 播放器是 **libmpv**，DASH 双流用 mpv 的 `edl://` 合成，每条流各自顺序读取。
- 缓冲配置：`cache-secs=16`、`demuxer-max-bytes=4 MiB`、`demuxer-max-back-bytes=4 MiB`；**未设置** `demuxer-readahead-secs` / `network-timeout` / `stream-buffer-size`。
- **全项目没有任何"换下一个 CDN / 记失败分 / 多候选轮换"逻辑**；唯一的失败恢复是"重开同一个 URL"。
- 请求数对照：一小时 1080P，mpv 侧约 **2 个** HTTP 请求；旧的分段模型约 **5400 个**。

### 2.3 官方网页端播放器：用什么 Range、多大粒度

> **本节证据强度最高**：以下不仅有分析文章，还有**官方播放器 bundle 的源码**、以及一次**独立实调 playurl + 解析 sidx + 跨 8 个 CDN 节点实测 Range** 的结果。

**【一手·最强】官方播放器 bundle 里就是「精确结尾 Range」：**
下载并阅读 `https://s1.hdslb.com/bfs/static/player/main/core.f1e5e488.js` 可读到：

```js
// XHR 加载器 —— 注意是 i-1，即精确结尾
o.setRequestHeader("Range", "bytes=".concat(r, "-").concat(i - 1))
// fetch / axios 路径
u.range && l.append("Range", "bytes=" + u.range)
```

同 bundle 里还查到：
- **首请求是探测式小 Range**：`{ init:!0, range:{ start:0, end:1500 }, bytesToLoad:1500 }` → 首次发 **`bytes=0-1500`**，未命中就按 1500 递增再要，直到拿到 `ftyp`+`moov`。
- **完整 sidx box 解析器**：`_boxProcessors.sidx = function () { this._procFullBox(); this._procField("reference_ID","uint",32); ... }`，分片边界完全由 `sidx.references[].referenced_size` 驱动（代码里有 `R.range.end = R.range.start + E.size` 与按 `referenced_size` 迭代的循环）。
- **`segment_base` 被直接映射**为内部 MPD 的 `SegmentBase{ Initialization, indexRange, indexRangeExact:"true" }`。
- **内核是改造版 dash.js**：bundle 内可读到 `__dashjs_factory_name = "SegmentBaseLoader"`、`K.INIT_SEGMENT_TYPE`、`K.INDEX_SEGMENT_TYPE`、`K.MEDIA_SEGMENT_TYPE`。
- **首屏预取**（秒开机制）用硬编码分段：视频 `["0-8000","8001-100000","100001-200000","200001-300000"]`、音频 `["0-4000","4001-50000","50000-100000","100001-150000"]`，**串行 fetch**。
- **缓冲目标**：`stableBufferTime: 60`，动态下限 `20` 秒。

**【一手】实测 sidx 得到的分片粒度**（av969628065 / cid=244954665，`fnval=4048`）：
- `video[0].segment_base.initialization = 0-1163`，`index_range = 1164-2023`
- sidx 共 **69 段**，`subsegment_duration=80000 / timescale=16000` → **每段 5 秒**
- 360P HEVC：min 24328 / max 344743 / **avg 154643 字节**
- 360P AVC：min 21711 / max 932302 / avg 394570 字节
- 音频：每段 4.992 秒，avg 19591 / 47257 / 95788 字节
- **4 条视频流的 segment 尺寸无一条对齐整 MB**——分片大小是"码率 × 5 秒"的产物，**不是固定字节数**。

→ **结论：官方网页端 = 精确结尾 `bytes=X-Y`、粒度由 sidx 驱动（本例约每 5 秒 / 150KB~400KB），不是开放结尾长连接，也不是固定 1MB 分块。**

**【一手】独立实测：本调研**没有**复现「约 1MB 被收线」**（这条是负面证据，同样重要）：

| 主机 | 请求 | 结果 |
|---|---|---|
| `upos-sz-mirrorcos.bilivideo.com` | `Range: bytes=0-` | 206，读完**完整 10,672,415 字节**，4.28 s，**未断开** |
| mirrorcosb / estgcos / estghw / mirror08c / mirrorhwb / estgoss | `Range: bytes=0-` | 均 206，读到 3,010,560~3,014,656 字节（自设上限）**均未被服务端断开** |
| `xy113x6x91x135xy.mcdn.bilivideo.cn` | `Range: bytes=0-`（覆盖全文件） | **异常：status=200 但带 `Content-Range: bytes 0-3309817/3309818`**（非标准）；换成 `bytes=0-99` / `bytes=100000-200000` 则正常 206 |

（采集者说明：走 `advanced_search` + `pwsh Invoke-WebRequest`，未使用不可用的 `web_fetch`。）

**【一手】其它实测到的头部语义**：
- **`Referer` 是硬性防盗链**：只带 UA 不带 Referer → **403**；两者都不带 → 403；用 `https://bilibili.com/`（少 `www`）也能过 → 206。
- **`Accept-Encoding`**：带 `gzip, deflate, br` 请求 m4s → `Content-Encoding` 为空，**CDN 不压缩媒体体** → "必须 identity"在本场景**无实证必要性**（但 RFC 规则本身成立，见下）。
- **HTTP/2**：强制 h2 → 响应 `2.0` 且 206；默认协商 → `1.1`。**CDN 支持 h2**。
- **`If-Range` 实测危险**：带一个**假校验值** + `Range: bytes=0-99` → 服务器返回 **`200` + `Content-Length: 10672415`（整个文件！）**。这正是 RFC 9110 §13.1.5 / RFC 7233 §3.2 规定的行为 —— **用错 `If-Range` 会让"续传"退化成"从 0 重下整个文件"**。
- 越界 Range（`bytes=99000000-99999999`）→ 416；不带 Range → 200 整文件。

**【一手】结构层**（实测 `window.__playinfo__` 的分析文章）：
B 站 DASH 用的是 **`SegmentBase` + `Initialization` + `indexRange`** 的**单文件 + byte range** 形式，而不是"清单里列出所有分片 URL"：

```json
"firstVideo": { "mimeType":"video/mp4", "codecs":"hev1.1.6.L120.90",
                "init":"0-1021",      "indexRange":"1022-5985" },
"firstAudio": { "mimeType":"audio/mp4", "codecs":"mp4a.40.2",
                "bandwidth":68646, "init":"0-932",  "indexRange":"933-5908" }
```
来源：[掘金《m3u8 视频怎么下载？为什么 B 站只给你一个 blob》](https://juejin.cn/post/7629524163645145151)（2026-04）

播放器取数流程（同文）：`playinfo → representation → init range → 读 indexRange 拿到 sidx → 算出媒体 byte range → Range 请求 → appendBuffer`。
→ **即网页端发的是「有界 Range」`bytes=X-Y`，粒度由 `sidx` 里的分片时长×码率决定，不是开放结尾长连接。**

**【一手】行为层**：

> *"The in-browser HTML5 player streams each track (video, audio) over essentially **one TCP connection at a time** (DASH sequential range requests). Over a long international path ... a single TCP flow ramps slowly and is often **per-flow shaped**, so it caps far below the available pipe."*
> —— [chrisliu298/bilibili-cdn-fix README](https://github.com/chrisliu298/bilibili-cdn-fix)

→ 网页端**是"一次一条 TCP 连接 + 顺序 Range"**，这一点和我方新模型**同构**；差别在于它的 Range 是**有界**的（一段一段要），不是开放结尾读到尾。

**【搜索摘要 / 可信度低】一次抓包的请求大小**：某 CSDN 文章给出示例 `Content-Range: bytes 13965476-14514678/44620616`（=549,203 字节 ≈ 536 KiB），但示例请求行写的是 `GET /video.mp4`（明显脱敏的通用示例）。
来源：[CSDN《揭秘B站视频秒播技术：m4s与SourceBuffer的奥秘》](https://blog.csdn.net/QQ2861104332/article/details/147855786)。
**经二次核实，这篇文章属 AI 拼凑的二手文，该 `Content-Range` 数值无法溯源到任何真实请求。请不要引用，也不要把它当成"网页端一次请求 536KB"的证据。**

> ⚠️ **一个必须避开的误引坑**：网上流传的 B 站"1 MiB 对齐 Range"示例 `bytes=2097152-3145727`，**其实是「知乎」的案例**，不是 B 站。
> 原文出自《通过调试技术，我理清了 b 站视频播放很快的原理》（[掘金](https://juejin.cn/post/7255110638154072120) / [腾讯云社区同文](https://cloud.tencent.com/developer/article/2319020)）：文章明确写的是"**知乎视频**是通过 range 来请求部分视频片段…"，对 B 站只有一句截图旁的模糊观察"**大概 600k 一个片段**"。
> → **不要把 `2097152-3145727` 当作 B 站的分片对齐数据。**

**【一手】网页端不做"每 N 秒换请求"**：没有任何资料显示存在按时间换请求的机制；换请求的驱动是 **DASH 的 `sidx` 分片边界**和 **MSE 缓冲水位**。

### 2.4 关于 `bilibili-API-collect`

**【一手】该仓库已于 2026-01-30 被作者归档并删除全部文档/源码**，README 里写明：2026-01-28 收到 B 站委托律所的律师函，指控其"系统性收集、整理并传播非公开 API 及其调用逻辑"。
→ **后续不要再把 `bilibili-API-collect` 当作可查阅的出处**（部分 fork/镜像还在，但引用时要说明是镜像）。
来源：[github.com/SocialSisterYi/bilibili-API-collect](https://github.com/SocialSisterYi/bilibili-API-collect)

---

## 3. 可直接落地的建议（按 收益/风险 排序）

> 每条都写清：**怎么改 / 依据 / 怎么验证 / 风险**。
> 提醒：依据里的【推断】项意味着"值得试，但别把理由写死进注释"。

### 建议 1（最高优先）：把开放结尾 `bytes=X-` 改成**显式有界** `bytes=X-(X+CHUNK-1)`

- **怎么改**：`Range: bytes=<start>-` → `Range: bytes=<start>-<start+CHUNK-1>`，读到片尾后按 `stream_chunk_resumes` 语义自然续下一片。`CHUNK` 建议做成 env 可调，先试 **1 MiB / 4 MiB / 8 MiB** 三档。
- **依据**：
  - 【一手】BBDown **20 MiB** 有界分片（最后一片才用开放结尾）；
  - 【一手】yutto/haya **0.5 MiB** 有界分片 + `bytes={start}-{end-1}`；
  - 【一手】AsyncBilibiliDownloader **0.5 MiB** 有界分片；
  - 【一手】bilibili-downloader-gui **32 MiB** 有界分片；
  - 【一手】Bili23-Downloader **4 MiB** 有界分片；
  - 【一手】官方网页端**全程有界 Range**（sidx 驱动，本例每段 5 秒）；
  - 【一手】B 站官方文章证实网关内部就是按分片切分（nginx slice），**大范围请求会在网关内部变成子请求链**；一个合理的推论是：与其让 CDN 在内部替我们切，不如我们自己按片要，把"跨越子请求链"这件事的风险从"响应中途断"降级为"每个请求都是独立可重试的"。
- ⚠️ **必须同时知道的平衡事实（否则会误判）**：
  - **"开放结尾长连接"本身不是错**。yt-dlp 默认（甚至**连 Range 都不发**）、you-get、bilili、PiliPlus、bilitoolkit **全都在用开放结尾 `bytes=<n>-`**（见 2.1b）。它们的取胜点**不是"让一条连接活得更久"，而是"断线后重连成本极低"**（you-get 读到 0 字节就原样重发 Range 并 `continue`，连异常都不抛）。
  - **没有任何一手证据表明"有界比开放结尾更快/更稳"。** 有界的实际收益是**把一次不可控的"中途断"变成一次可控的"这一片失败重试"**，属于**风险工程**，不是性能优化。
  - 因此这一条的正确定位是：**先做第 4 节疑问 0 的判决实验**；若确认是"连接被断 + 从断点续"，再改有界分片；若确认是 demux 跳读（假说 D），改了也没用。
- **CHUNK 取多少？** 公开资料**没有**任何 chunk 大小对比实测。已知的实证取值是 **0.5 MiB（yutto / AsyncBilibiliDownloader）/ 4 MiB（Bili23）/ 20 MiB（BBDown）/ 32 MiB（bbGUI）**——跨度 64 倍，说明**没有共识**。建议从 **1 MiB 和 4 MiB 两档**开始做 A/B。
- **怎么验证**：
  1. `http_requests / 片段数`：看**每请求平均字节数**是否稳定等于 `CHUNK`（读到 `http_request_bytes / http_requests`）；
  2. `stream_reconnects_early_close` 的**每 MB 发生次数**：改前 vs 改后对比（分母用 `downloaded_bytes`）；
  3. 播放 30 分钟，统计 `http_requests` 总量与 `stream_reconnects_total` 的比值。
- **风险**：**请求数会必然上升**（从"理论上 1 个/段"变成"每 CHUNK 一个"）。若 CDN 的限速是 **per-connection**（1.2 的证据支持这一点），那么**更多请求 = 更多次重新加速 = 可能反而更快**；但若限速是 **per-IP/per-URL**，则纯粹变差。**这正是第 4 节要做的判决性实验。**

### 建议 2：同 CDN 续传优先，跨 CDN 绝不拼接

- **怎么改**：断线后用**同一个 host** 从断点续（`bytes=<断点>-`）；只有在同 host 多次失败后才换 host，且**换 host 时整片重下**（丢弃已收到的字节）。
- **依据**（全部【一手】）：
  - bilibili-downloader-gui：`MAX_SAME_CDN_RETRIES = 2`，之后才轮换；
  - 同项目注释：*"Bilibili CDN mirrors can serve a **different byte stream** for the same path (edge sync lag) ... Stitching CDN #0 bytes then CDN #1 bytes broke the moov atom"*；
  - 同项目还要求续传前**重取尾部 64 KiB 并逐字节比对**（`SAME_STREAM_VERIFY_BYTES`）才敢拼接；
  - 同项目另注：*"Some Bilibili CDN mirrors answer 206 with a **DIFFERENT Content-Range start** than requested (clamped to 0 or **own chunk alignment**)"* → **续传必须校验 `Content-Range` 的 start 是否等于请求的 start**。
- **怎么验证**：断线后校验 `Content-Range` start == 请求 start 的比例；文件完整性（ffmpeg `-f null` 解一遍）；`cold_hits`/重下字节量。
- **风险**：几乎无风险，属于纯正确性修复。唯一的代价是"换 host 时浪费已下载字节"。

### 建议 3：并发——**证据互相矛盾，必须先做实验再定**

- **反对并发（强警告）**：
  - 【一手】bilibili-downloader-gui `constants.rs` 原话：*"**Parallel Range requests have been observed to destabilize Bilibili's CDN** — the same root cause that pins segment concurrency to 1 in downloads.rs"*，且 `CDN_PROBE_CONCURRENCY` **上限被硬性提醒"不要超过 2"**；
  - 【一手】同项目 `downloads.rs`：*"...(**concurrency pinned to 1** because Bilibili's CDN is unstable with parallel range requests)"*；
  - 【一手】BBDown 对含 `-cmcc-` 的域名**强制单线程**并打日志"检测到cmcc域名cdn, 已经禁用多线程"——作者显然知道某些 CDN 不能多线程；
  - 【一手】yt-dlp #14498 用户实测：即便用 `aria2c -x16 -s16 -k1M`，**慢的 CDN 依旧慢**，快慢取决于**选了哪个节点**，不是下载器并发。
- **支持并发（同样是一手）**：
  - yutto/haya 默认 **8 workers**，还有动态二分拆分把空闲并行度补满；
  - BBDown 默认 `Parallel.ForEachAsync`（并行度≈CPU 核数）；
  - AsyncBilibiliDownloader 默认 **6**；aria2 社区配置普遍 **16**。
- **结论**：两边都是成熟项目、都是一手源码，**无法从资料判定谁对**——因为答案取决于**限速是 per-connection 还是 per-IP/per-URL**（第 4 节疑问 3）。
  **在测出这一点之前，不要照搬任何一家的并发数。** 若限速是 per-connection（1.2 的证据倾向于此），并发能"重新加速"；若是 per-IP/per-URL，并发只是在抢同一个令牌桶，还更快触及死连判定。
- **怎么验证**：`stream_reconnects_total` 的分布；并发 1 vs 2 vs 4 下 `reset` 分桶与总吞吐的对比。
- **风险**：与直觉相反——"多连接聚合被限速的单连接"可能不但无效，还会 destabilize（bbGUI 的直接警告）。

### 建议 4：HTTP 头（逐项给结论，不臆造必要性）

| 头 | 结论 | 依据 |
|---|---|---|
| `Referer: https://www.bilibili.com` | **必需（已实测）**：带 UA 不带 Referer → **403**；两者都不带 → 403；用 `https://bilibili.com/`（少 `www`）也能过 → 206 | 实测 + BBDown 无条件加 + bbGUI `REFERER` 注释 + yt-dlp `_HEADERS` |
| `User-Agent` 伪装 | **建议保留**（BBDown 用 `Mozilla/5.0`，bbgui 用完整 Chrome UA） | 【一手】同上 |
| `Cookie` | 取决于画质/番剧，与断流无关 | 【一手】BBDown 发 Cookie；yt-dlp 通过 `--cookies` |
| `If-Range` | **BBDown 在用**（`Headers.IfRange = LastWriteTimeUtc`），且**正确实现了 If-Range 失败时的 200 分支**（回退到 0 重写） | 【一手】BBDown `BBDownDownloadUtil.cs` L45、L50-55 |
| ⚠️ **`If-Range` 用错的代价（实测）** | 带一个**假校验值** + `Range: bytes=0-99` → 服务器返回 **`200` + `Content-Length: 10672415`（整个文件）**。即：**`If-Range` 一旦不匹配，"续传"就退化成"从 0 重下整个文件"**——这正是 RFC 9110 §13.1.5 / RFC 7233 §3.2 规定的行为。**我们已在用 `If-Range`，必须确认 ETag/Last-Modified 的来源可靠，且 200 分支真的会重置写指针。** | 实测 + RFC 9110 §13.1.5 |
| `Accept-Encoding: identity` | **【未找到】任何资料支持这是必需的。实测也证明不必要**：带 `gzip, deflate, br` 请求 m4s → 响应 **`Content-Encoding` 为空**，即 **B 站 CDN 不压缩媒体体**。规范侧的规则仍然成立（**RFC 9110 §14.1.1**：*"If the representation data has a content coding applied, each byte range is calculated with respect to the encoded sequence of bytes…"*），但对 m4s 这条路径无实际影响。 | 实测 + RFC 9110 §14.1.1 —— **不建议作为"修复"写入，可留作可选实验** |
| HTTP/2 复用同一 TCP | **【未找到】证据表明 h2 能减少"重建"**。B 站网关**支持 H1/H2/H3**（【一手】官方文章），**实测强制 h2 → 响应 `2.0` 且 206**（默认协商走 1.1）。且**实测在 HTTP/1.1 下用开放结尾 `bytes=0-` 也能一次读完 10.7 MB 不断**（见 2.3）。若 CDN 侧是按连接限速，**h2 单连接复用反而可能把多条流的限速叠加在同一连接上**。 | 【一手】官方文章 + 实测；【推断】最后半句 |
| 空闲/写超时值 | **【未找到】B 站「客户端↔边缘」空闲超时的任何公开数值**。已查到的云厂商超时**全部是"回源侧"超时，不是我们要找的那个**：阿里云 CDN 全链路默认 **30s**（最大 150s）、腾讯云 CDN 回源 TCP 超时 **5s** / 回源数据超时 **10s**、华为云 CDN 回源 **30s**、CloudFront origin response timeout **30s**。**这些数字不能当作"客户端↔边缘空闲超时"来用。** | ⚠️ 见左列警告；另【一手】bbGUI 注释确认"**CDN write-idle resets**"这一机制存在 |

### 建议 5：不要长时间"停读"，或者干脆主动断开

- **怎么改（两条路，二选一）**：① 缓冲满时**不要**把 TCP 窗口压到 0 并保持 N 分钟——若预计要停很久，主动关闭连接，恢复时重新取；② 或保持极低速率持续消费（bbgui 的做法，见下）。
- **依据**（【一手】）：bbgui `constants.rs` 的限速器下限注释：
  > *"...the limiter paces by delaying chunk reads ... the kernel/hyper buffers can drain deep enough for **CDN write-idle resets** to churn connections. 100 KB/s keeps every sleep sub-second and the buffers shallow by construction."*
  即：**这个项目已经因为"客户端读得慢/不读"而被 CDN 重置过连接，它们的对策是保证不出现长睡眠。**
- **怎么验证**：`stream_reconnects_early_close` 与"缓冲满停读时长"的相关性；记录每次重建前"距上次读 socket 的毫秒数"。**如果重建都发生在停读 >N 秒之后，假说 A 成立。**
- **风险**：主动断开会导致更多请求数（与建议 1 的代价相同）。需要权衡。

### 建议 6：CDN 节点用"B 站调度给的"，只把 mcdn/PCDN 排除掉

- **依据**（全部【一手】）：
  - bbGUI：`is_p2p_cdn_host` = host 含 `mcdn`，注释写 *"`*.mcdn.bilivideo.cn`, a P2P/MCDN node that is **frequently bandwidth-limited** and is the main cause of ..."*，策略是**静态过滤 + 前置探测**；
  - 【一手】PiliPlus 默认 `CDNService.backupUrl` = **原样用调度结果**，并跳过 `os=mcdn`；
  - 【一手】V2EX t/893068 多条回复直指 pcdn；t/834673 标题即"怎么能让 B 站 CDN 不分发 mcdn.bilivideo.cn 节点"；
  - 【一手】`bilibili-cdn-fix` 实测表：**同一批节点在不同时间排名剧烈翻转**（`upcdnbda2` 从 ~119 Mbps 崩到 ~10 Mbps；两个 Akamai 节点直接 **HTTP 403**）。
- **怎么验证**：`active_host` 与 `fill_throughput_bps` 的分组统计（按 host 聚合每请求平均字节与吞吐）。
- **风险**：手动换 host 会**绕过 B 站 GSLB 调度**——在本仓库既有报告里已被标为"稳定性预期下降"的做法。建议**默认用调度结果**，仅在探测到明显更优时才换。

---

## 4. 仍未解决的疑问，以及「必须我们自己量」的具体方法

以下问题**公开资料里查不到**，只能真机测。每条给出**要观测哪个字段**、**和什么对比**。

### 疑问 0（最优先，先做这个）：请求是"从断点续"还是"在跳读"？（判决假说 D）

- **怎么量**：在 `fetch_http_range` 里加一条 debug 日志，输出**每一次真实发出的 `Range` 起点**，播放 3 分钟，导出序列。
- **看什么**：
  1. 起点序列是否**单调递增**；
  2. 相邻两次请求的**起点差**分布（≈每次收到的字节数？还是随机跳？）；
  3. 同一个 `Range` 起点是否被**重复请求**（重复 = 本地作废/重试，不是 CDN 断）。
- **判据**：**只要出现明显的前后跳跃，就先别改请求模型**——先去看 demux 的读模式。
- **为什么排第一**：如果假说 D 成立，那么"改成有界分片"（建议 1）对请求数**没有任何帮助**，甚至会更糟（因为 seek 依然会发生，只是分片更小、请求更多）。

### 疑问 1：断点位置是否落在**固定边界**上？（判决假说 B）

- **怎么量**：在每次重建时，记录 `(本次连接持续字节数, 断点绝对偏移 % 1MiB, % 512KiB, % 4MiB)` 的分布。
- **看什么**：`stream_reconnects_early_close` 触发时的**本次连接字节数直方图**（1 秒级分辨率）。
- **判据**：
  - 若直方图**集中在某个常数附近**（如 1.0 MiB）→ 支持"CDN 固定分片/配额"（假说 B）。
  - 若直方图**随缓冲窗口大小变化**（改 `ERIKA_HTTP_WINDOW_MEMORY_BYTES` 后峰值跟着变）→ 支持"停读导致"（假说 A）。
  - 若直方图是**长尾/指数分布** → 更像限速+超时（假说 C）。

### 疑问 2：CDN 的 slice（分片）大小到底是多少？

- **【未找到】** 公开资料无此数值。
- **怎么量**：用 `Range: bytes=X-Y` 发**不等长**的请求（例如 64KiB / 256KiB / 1MiB / 4MiB / 16MiB），每个长度测 N 次，记录**完成时间**与**是否断流**。
  - 若某个长度的完成时间出现**台阶**（跨越 slice 边界需要等下一个子请求），台阶位置能反推 slice 大小。
  - 参照：bbgui 用 `Range: bytes=0-(4MiB-1)` 做探测，超时 5s，判据"低于 ~820 KB/s 即淘汰"。
- **额外线索**：bbgui 注释提到 CDN 会返回"**own chunk alignment**"的 `Content-Range` ——**主动构造一个不按 1MiB 对齐的请求，看服务器是否把 start 改写成对齐值**，这能直接暴露对齐粒度。

### 疑问 3：限速是 per-connection / per-IP / per-URL？

- **【一手】有一手旁证偏 per-connection**（bbgui："fresh connections re-accelerate on the same host"），但**没有权威结论**。
- **怎么量**（本仓库既有报告也提过同一实验，这里给出可执行版本）：
  1. **单连接恒定速率裸读**：对同一个 URL，不受缓冲水位影响地持续读 5 分钟，画吞吐-时间曲线。若掉到某个固定值并保持 → 存在服务端限速。
  2. **同 host 两条连接**（请求不同偏移区间）→ 若**总吞吐 ≈ 2×单条**，则限速是 **per-connection**；若总吞吐仍 ≈ 单条，则限速是 **per-IP/per-URL**。
  3. **同 host 两条连接 + 一个用 h2（复用）、一个用 h1**，看是否不同。
- **判据**：这决定了建议 1/建议 3 到底是正收益还是负收益。

### 疑问 4：`early_close` 到底是不是 CDN 主动 FIN？还是中间设备？

- **怎么量**：在重建路径上记录 **TCP 层的结束方式**：干净 FIN / RST / TLS `close_notify` / 还是我们自己的超时。
  用户已知的观测是"body 传输错乱/提前收线，不是干净 EOF"——需要把**具体是哪种**分桶（当前有 `early_close` / `reset` / `empty` 三桶，建议再加"TLS/HTTP 层错误码"细分）。
- **判据**：RST vs FIN 指向不同责任方（CDN 主动重置 vs 中间链路/NAT 超时）。

### 疑问 5：不同 CDN 厂商对长连接/大 Range 的友好度排序

- **【未找到】** 没有任何一手资料给出"哪家对长连接友好"的排序。
  现有材料只有**吞吐量排名**（且**随地点、时段剧烈变化**）：
  【一手】`bilibili-cdn-fix` 2026-06-11 US 单连接实测（Mbps）：`mirrorhwo1` ~113 / `mirror08c` ~110 / `mirror08h` ~104 / `mirrorhw` ~38 / `mirrorbos` ~36 / `mirrorali` ~35 / `upcdnbda2` ~10 / `mirroraliov` ~5.2 / `mirrorcos` ~3.1 / `mirrorcosov` ~2.6；Akamai 两个 host **HTTP 403**。
  【一手】厂商→host 映射表见 [cdn-reference.md](https://github.com/chrisliu298/bilibili-cdn-fix/blob/main/cdn-reference.md)。
- **怎么量**：对同一份 playurl 返回的所有候选 host，做**等长 Range 请求**（例如各 4 MiB）N 次，记录成功率、TTFB、吞吐、**断流率**。**断流率**才是我们要的指标，公开资料里没有。

### 疑问 6：`Content-Range` 声明的 total 与真实文件长度是否总是一致？（用于识别"假声明"）

- **怎么量**：对每个响应，比对 `Content-Range` 的 total 与 `playurl` 返回的 `size`（如果有）。
- **判据**：如果发现"声明 total 与实际可读字节数不符"，那就不是"CDN 提前收线"，而是**URL/内容本身有问题**，需要换判定逻辑。

---

## 5. 完整出处清单

### 5.1 客户端源码（全部【一手】，已下载仓库核实）

1. BBDown — `BBDown/BBDownDownloadUtil.cs`（分片 20MiB、Range、If-Range、User-Agent/Referer、重试）· https://github.com/nilaoda/BBDown/blob/master/BBDown/BBDownDownloadUtil.cs
2. BBDown — `BBDown/MyOption.cs`（`MultiThread = true` 默认）· https://github.com/nilaoda/BBDown/blob/master/BBDown/MyOption.cs
3. BBDown — `BBDown/Program.Methods.cs`（`-cmcc-` 走单线程）· https://github.com/nilaoda/BBDown/blob/master/BBDown/Program.Methods.cs
4. yt-dlp — `yt_dlp/options.py`（`http_chunk_size` 默认 `None`）· https://github.com/yt-dlp/yt-dlp/blob/master/yt_dlp/options.py
5. yt-dlp — `yt_dlp/downloader/http.py`（Range 构造、`Content-Range` 校验）· https://github.com/yt-dlp/yt-dlp/blob/master/yt_dlp/downloader/http.py
6. yt-dlp — `yt_dlp/extractor/bilibili.py` · https://github.com/yt-dlp/yt-dlp/blob/master/yt_dlp/extractor/bilibili.py
7. you-get — `src/you_get/common.py`（`Range: bytes=<received>-` 开放结尾）· https://github.com/soimort/you-get/blob/develop/src/you_get/common.py
8. you-get — `src/you_get/extractors/bilibili.py` · https://github.com/soimort/you-get/blob/develop/src/you_get/extractors/bilibili.py
9. yutto — `tests/helpers/http_range_server.py`（`IGNORE` / `TRUNCATE` / `WRONG_CONTENT_RANGE` 三类故障）· https://github.com/yutto-dev/yutto/blob/main/tests/helpers/http_range_server.py
10. yutto — `tests/test_processor/test_downloader.py`（`bytes={resume_offset}-{len(payload)-1}`）· https://github.com/yutto-dev/yutto/blob/main/tests/test_processor/test_downloader.py
11. bilibili-downloader-gui — `src-tauri/src/constants.rs`（`MIN_SPEED_THRESHOLD=1MB/s`、`SEGMENT_STALL_TIMEOUT_SECS=10`、`CDN_PROBE_BYTES=4MiB`、并行 Range 警告、**write-idle reset** 注释）· https://github.com/j4rviscmd/bilibili-downloader-gui/blob/main/src-tauri/src/constants.rs
12. bilibili-downloader-gui — `src-tauri/src/utils/downloads.rs`（32MiB 分片、concurrency=1、**per-connection 限速**、跨 CDN 拼接损坏、64KiB 尾部校验、`own chunk alignment`）· https://github.com/j4rviscmd/bilibili-downloader-gui/blob/main/src-tauri/src/utils/downloads.rs
13. bilibili-downloader-gui — `src-tauri/src/utils/cdn_selector.rs`（mcdn/P2P 过滤与降级）· https://github.com/j4rviscmd/bilibili-downloader-gui/blob/main/src-tauri/src/utils/cdn_selector.rs
14. bilibili-downloader-gui — PR #528 / commit `f574d389`（`Content-Range` 校验、分桶与轮换预算拆分）· https://github.com/j4rviscmd/bilibili-downloader-gui/pull/528

### 5.2 B 站官方材料（【一手】）

15. 《B站下行CDN架构的探索与应用》，哔哩哔哩技术，2024-04-23 —— **nginx http slice 改造 / 按分片切分 / 对齐 offset / 两个 subrequest 预取 / 网关支持 H1/H2/H3** · https://www.bilibili.com/opus/923445482234052759
16. 《视频CDN 融合资源的调度策略探索落地》，哔哩哔哩技术，2025-01-24（弱保障资源 / 成本调度）· https://www.bilibili.com/opus/1025864968860336129

### 5.3 社区实测与记录（【一手】）

17. yt-dlp issue #10849 — "bilibili.com **1MB/s throttled** download speed(?)"（verbose 实测 776.88KiB/s、1.00MiB/s；同帖提到 BBDown/aria2 更快）· https://github.com/yt-dlp/yt-dlp/issues/10849
18. yt-dlp issue #17254 — "[Bilibili] Video downloading fails in the middle"（52.5MB 处断；重试后 540910 → 17646 → 2286 → 1262 → 238 字节递减）· https://github.com/yt-dlp/yt-dlp/issues/17254
19. yt-dlp issue #14498 — "[Feature Request] Option to select Bilibili CDN"（Vietnam；`aria2c -x16 -s16 -k1M` 仍慢，瓶颈是 CDN 选择）· https://github.com/yt-dlp/yt-dlp/issues/14498
20. yt-dlp issue #13316 — "[BiliBili] HTTPSConnectionPool Read Timed out" · https://github.com/yt-dlp/yt-dlp/issues/13316
21. yt-dlp issue #14830 — "[BiliBili] HTTP Error 412: Precondition Failed" · https://github.com/yt-dlp/yt-dlp/issues/14830
22. chrisliu298/bilibili-cdn-fix — README（**6 连接 400 Mbps vs 单连接 ~14 Mbps**；"per-flow shaped"；"one TCP connection at a time"）· https://github.com/chrisliu298/bilibili-cdn-fix
23. chrisliu298/bilibili-cdn-fix — `benchmarks.md`（各 host 单连接 Mbps 排名："one read closed body early"；排名时段性翻转）· https://github.com/chrisliu298/bilibili-cdn-fix/blob/main/benchmarks.md
24. chrisliu298/bilibili-cdn-fix — `cdn-reference.md`（4 类 CDN、厂商→host 映射、PCDN 建议屏蔽）· https://github.com/chrisliu298/bilibili-cdn-fix/blob/main/cdn-reference.md
25. V2EX t/1220943 — 换 CDN 插件（**200 kbps → 6–7 Mbps**）· https://www.v2ex.com/t/1220943
26. V2EX t/893068 — "有人感觉这几天 B 站很卡吗"（"原因：pcdn"；"明明缓存跑在前面…画面却卡住了"）· https://www.v2ex.com/t/893068
27. V2EX t/884869 — "如何解决 Chrome 浏览器访问 Bilibili 网页端页面播放视频的卡顿"（"事实就是冷门视频有限速"；冷启动回源猜想）· https://www.v2ex.com/t/884869
28. V2EX t/834673 — "怎么能让 B 站 CDN 不分发 mcdn.bilivideo.cn 节点呢？" · https://www.v2ex.com/t/834673
29. V2EX t/1184975 — 海外直播 CDN 对 web 端限速的讨论 · https://www.v2ex.com/t/1184975
30. V2EX t/991228 / t/1066400 — B 站 CDN/4K 卡顿讨论 · https://www.v2ex.com/t/991228 · https://www.v2ex.com/t/1066400
31. zizhenliu0427/bili-cdn-dns-pin — README（澳洲千兆：默认源 0 Mbps → 钉节点 **571 Mbps**）· https://github.com/zizhenliu0427/bili-cdn-dns-pin
32. zk39/bilibili-cdn-switcher — README（"海外被限速"；`upsig` 不含 host，换 host 签名仍有效）· https://github.com/zk39/bilibili-cdn-switcher
33. zhangkun.dev — 《B 站海外加速：劫持 playurl 换 CDN 节点(一)》（B 站按真实 IP 把海外用户分到限速节点）· https://zhangkun.dev/posts/bili-cdn
34. stabruriss/bilibili-accelerator — README（DASH 分片间歇超时；用两条 256 KiB Range 串行测速；PCDN 降级）· https://github.com/stabruriss/bilibili-accelerator
35. zzvsjs1/BiliCDN-Pilot — README（`CDNBenchmarkBytes = 262144`，即 256 KiB）· https://github.com/zzvsjs1/BiliCDN-Pilot
36. 掘金《m3u8 视频怎么下载？为什么 B 站只给你一个 blob》— `window.__playinfo__` 中 `SegmentBase.Initialization` / `indexRange` 实测值 · https://juejin.cn/post/7629524163645145151
37. CSDN《揭秘B站视频秒播技术：m4s与SourceBuffer的奥秘》— `Content-Range` 示例（**疑似脱敏示例，低可信**）· https://blog.csdn.net/QQ2861104332/article/details/147855786
38. SocialSisterYi/bilibili-API-collect — **已归档删除**（律师函）· https://github.com/SocialSisterYi/bilibili-API-collect
39. mpv issue #9973 — ytdl_hook 未透传 yt-dlp 的 header 导致 B 站无法播放 · https://github.com/mpv-player/mpv/issues/9973
40. mpv issue #16591 — MPV + yt-dlp 播放 B 站 EDL 加载错误 · https://github.com/mpv-player/mpv/issues/16591
41. BiliTools issue #77 — 请求"不要从 PCDN 和 B 站自建 CDN 下载"（含 uBlock 规则）· https://github.com/btjawa/BiliTools/issues/77

### 5.4 本仓库内部材料（源码静态分析，非外部文章）

42. `research_report_cdn_switch_vs_piliplus.md`（本仓库）—— 对 `D:\Projects\PiliPlus` 的源码级对照：`getCdnUrl` / 默认 `backupUrl` / libmpv EDL / 缓冲配置 / 唯一失败恢复是"重开同一 URL"。

### 5.5 关键补充（【一手】）

43. 《排查 FFmpeg 请求过多的问题》· Hanaasagi — **22 MB 文件产生 1585 个 `Range: bytes=X-` 请求、每个一个 `Connection: close` 一次性连接、根因是 MP4 interleave 不良导致前后跳读**（Range 起点序列 `1562133 → 1999391 → 1577362`）· https://blog.dreamfever.me/posts/2024-06-09-poor-performance-of-ffmpeg-i-url/
44. 《B站自动分辨率落地实战》· 哔哩哔哩技术 — 官方说明客户端把"下载视频的过程进行分段…每隔几秒调用一次 ABR 算法，决策下一分片的分辨率" · https://www.bilibili.com/opus/694857367237427236
45. ScottSloan/Bili23-Downloader — `src/util/download/downloader/downloader.py`（**每片 4 MiB**、显式有界 `Range`、片内断点续传、服务端忽略 Range 则整片重来、**"CDN 数据缩水"** 与 `Chunk mismatch` 注释）· https://github.com/ScottSloan/Bili23-Downloader/blob/main/src/util/download/downloader/downloader.py
46. ScottSloan/Bili23-Downloader — `src/util/network/download_url.py`（用 `Range: bytes=0-0` 探测文件大小；`PROBE_CONCURRENCY = 4`）· https://github.com/ScottSloan/Bili23-Downloader/blob/main/src/util/network/download_url.py

---

### 5.6 第二轮源码核实新增（【一手】，全部逐文件读过）

47. yutto — `src/yutto/cli/settings.py` / `cli.py`（`num_workers=8`、`block_size=0.5` MiB）· https://github.com/yutto-dev/yutto/blob/main/src/yutto/cli/settings.py
48. yutto — Rust 内核 `rust/crates/haya/src/model.rs`（`DEFAULT_BLOCK_SIZE=512*1024`、`DEFAULT_WORKERS=8`、`DEFAULT_PAGE_SIZE=64*1024`、`DEFAULT_MAX_ATTEMPTS=3`、`source_cooldown=250ms`）· https://github.com/yutto-dev/yutto/blob/main/rust/crates/haya/src/model.rs
49. yutto — `rust/crates/haya-http/src/lib.rs`（封闭 Range `bytes={start}-{end-1}`、**强制 `Accept-Encoding: identity`**、**主动 `remove(IF_RANGE)`**）· https://github.com/yutto-dev/yutto/blob/main/rust/crates/haya-http/src/lib.rs
50. yutto — `rust/crates/haya/src/downloader.rs`（`split_range` 动态二分拆分、队列上限 `workers*2`）· https://github.com/yutto-dev/yutto/blob/main/rust/crates/haya/src/downloader.rs
51. yutto — `rust/crates/haya/src/source_pool.rs`（源健康度排序与最多 8 倍冷却）· https://github.com/yutto-dev/yutto/blob/main/rust/crates/haya/src/source_pool.rs
52. bilili — `src/bilili/handlers/downloader.py`（**在 `main` 分支**；开放结尾、`while not downloaded` 无限重试、"明明没下完仍然会停止下载"注释）· https://github.com/yutto-dev/bilili/blob/main/src/bilili/handlers/downloader.py
53. yt-dlp — `yt_dlp/downloader/external.py`（内建 aria2c 参数 `-x16 -j16 -s16 --min-split-size 1M`）· https://github.com/yt-dlp/yt-dlp/blob/master/yt_dlp/downloader/external.py
54. aria2 官方手册（`-x` 默认 1、`-s` 默认 5、`-k` 默认 20M、"does not split less than 2*SIZE"）· https://aria2.github.io/manual/en/html/aria2c.html
55. AsyncBilibiliDownloader — `asyn_downloader.py`（`chunk_size=524288`、`max_tasks=6`）· https://github.com/changmenseng/AsyncBilibiliDownloader/blob/master/asyn_downloader.py
56. bilitoolkit — `common-downloader.ts`（固定 `Range: bytes=0-`）· https://github.com/hzhilong/bilitoolkit/blob/master/src/main/modules/download/downloader/common-downloader.ts
57. PiliPlus — `lib/services/download/download_manager.dart`（`headers: {'range': 'bytes=$received-'}`、`http11Dio`、流中途失败保留残片）· https://github.com/bggRGjQaUbCoE/PiliPlus/blob/main/lib/services/download/download_manager.dart
58. **B 站官方播放器 bundle**（精确结尾 Range、`bytes=0-1500` 首探测、sidx 解析器、首屏预取分段、`stableBufferTime:60`）· https://s1.hdslb.com/bfs/static/player/main/core.f1e5e488.js
59. bilibili-API-collect **fork 镜像**（`SegmentBase.initialization`/`index_range` 字段表、防盗链四条规则）· https://raw.githubusercontent.com/rownix101/bilibili-API-collect/master/docs/video/videostream_url.md
60. bilibili-API-collect **web.archive 快照** · https://web.archive.org/web/2024/https://github.com/SocialSisterYi/bilibili-API-collect/blob/master/docs/video/videostream_url.md
61. RFC 9110（§14.1.1 内容编码与 Range 的字节语义；§14.2 `A server MAY ignore the Range header field.`）· https://www.rfc-editor.org/rfc/rfc9110.txt
62. RFC 7233 §3.2（`If-Range` 语义）· https://www.rfc-editor.org/rfc/rfc7233.txt
63. 云厂商 CDN 超时文档（**均为"回源侧"超时，不是客户端↔边缘空闲超时**）：
    阿里云 · https://help.aliyun.com/zh/cdn/user-guide/configure-a-timeout-period-for-back-to-origin-http-requests ｜ 腾讯云 · https://www.tencentcloud.com/zh/document/product/228/35227 ｜ 华为云 · https://support.huaweicloud.com/intl/zh-cn/usermanual-cdn/cdn_01_0214.html ｜ AWS CloudFront · https://docs.aws.amazon.com/AmazonCloudFront/latest/DeveloperGuide/DownloadDistValuesOrigin.html

---

## 6. ⚠️ 来源可信度警示（请务必转达）

本次检索命中的中文技术文章里，**有相当一部分是 AI 生成的内容农场**，其"实测数字"是编的，**绝不能引用**。已识别并排除的典型：

- `codechina.net` 的《B站流媒体分段爬取技术解析与优化实践》
  · https://codechina.net/article/weixin_29250573/329033
  **问题**：声称"B 站的流媒体分发采用动态分段策略，普通 720P 视频通常被切成 **4-6 秒的 TS 片段**"——B 站用的是 **DASH/m4s**，不是 HLS/TS；又称"分片地址隐藏在 API 返回的 **durl** 字段中"——`durl` 是 FLV/MP4 老接口的字段，与 DASH 无关。文中给出的"局域网 2MB / 百兆宽带 1MB / 移动 512KB"分片表也**没有任何测量方法**。
  **结论：该文所有数字与机制描述均不可采信。**
- 类似地，`blog.gitcode.com` 的《B站视频下载工具深度应用指南》给出的"线程数 r=0.72 / 分块大小 r=0.68 / 服务器节点 r=0.81"这类相关系数表格，**没有说明数据集与测量方法**，同样不建议引用。
  · https://blog.gitcode.com/42eb282259d868e7668137119c9b71c6.html

**判别经验**：凡是给出"漂亮的相关系数 r=0.xx"、或"分片大小按网络环境自动取 2MB/1MB/512KB"这类整齐表格，却又说不出测量方法与样本量的，基本都是生成物。
**本报告 5.1~5.5 中所有【一手】条目，都是本报告作者实际打开读到了原文/源码行**，可作为工程决策依据；其余标【搜索摘要】的请自行复核。

---

## 附：一句话总结

**「B 站 CDN 每连接只给 ~1MB」在公开资料里查无实据，本次调研的两条独立链路也没能复现（8 个节点上 `bytes=0-` 均未在 1MB 处被断，其中一个一次读完 10.7MB）。**
**但「B 站 CDN 会中途少给数据 / 提前收线」有三个独立项目各自写进代码注释确认；「单连接被限速、新连接会重新加速」有五条独立一手证据，量级 0.1–1 MB/s 与我们真机观测吻合；B 站官方文章还证实 CDN 网关内部确实按"分片"切分（nginx slice 改造）。**
**最关键的一步不是改请求模型，而是先做一个判决实验：把每次请求的 `Range` 起点打出来，看它是"单调递增（真被断线）"还是"前后跳跃（demux 在 seek）"——后者是 FFmpeg 的已知形态（22MB 文件 1585 个开放结尾请求，根因是 interleave 而非 CDN），若是它，前面所有 CDN 推断都不适用。**
