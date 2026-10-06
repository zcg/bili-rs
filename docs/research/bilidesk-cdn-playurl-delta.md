# BiliDesk × bili-rs：取流 / CDN 线路 / 播放策略差异调研

> 只读调研，产出时间 2026-10-06。
>
> **A（对照方）**：`D:\Projects\BiliDesk` — WPF / .NET 8 + **LibVLC**（整段 GET 顺序读）。
> **B（本项目）**：`D:\Projects\bili-rs` — Rust + WinUI3 + **Erika**（每 256KB 一个 Range 请求）。
>
> 与既有结论的接续关系：本报告**不推翻** `piliplus-cdn-playbook.md` §8 的任何结论；
> §8.1/§8.2 里已经落地或已经过期的部分逐条标注（见 §0.2）。
> 唯一与 §8 冲突的地方是**缓存粒度裁决**（§5-3），给出理由而不是替换 §8。

---

## 0. 阅读须知

### 0.1 标注纪律

| 标注 | 含义 |
|---|---|
| 【代码事实】 | 能在被点名的 `文件:行号` 处直接读到 |
| 【实测】 | 被引项目文档里记录的真实测量数字（我只转述，不新增） |
| 【推断】 | 我从代码/文档推出的结论，未实测 |
| 【待实测】 | 两个项目的证据互相矛盾或都不足，必须实测才能定 |

本报告**没有产生任何新的实测数字**。所有数字要么来自 BiliDesk 文档，要么来自 bili-rs 源码注释里已记录的实测，要么来自 `piliplus-cdn-playbook.md`。

### 0.2 `piliplus-cdn-playbook.md` §8.0 基线的漂移（先说清楚，避免读者按旧基线判断）

§8.0 写于 2026-09/10 前后，其中三行**已被代码推进**，本报告按**当前代码**为准：

| §8.0 原文 | 现状 | 证据 |
|---|---|---|
| 「测速时机：在 `build_cdn_candidates` 里测；该函数被 `open_streams` **在 UI 线程同步调用**」 | **已改**。候选构建已整体搬到后台 `prepare_candidates`；UI 线程只做零成本 `peek_candidates`；另有 `kick_route_prepare` 在详情就绪时预热 | `src/playback/mod.rs:549-583`（`prepare_candidates`）、`:531-542`（`peek_candidates`）、`src/window/player.rs:4477-4498`（预热）、`:6788-6818`（open 路径只 peek/等后台） |
| 「Error 自愈：`state == Error` → **立刻**跳到候选链下一个 host 重开」 | **已改**。现在第一跳是「同 URL 重开」，`retry_index` 不推进、不消耗候选链 | `src/window/player.rs:8011-8021`（阶梯一）、`:8022-8036`（才轮到换源） |
| 「缓冲深度：宿主**未设置** `read_ahead` → 用 Erika 默认 4MiB」 | **已改**。宿主按画质档设置 16MiB（1080P 及以下）/ 32MiB（4K） | `src/playback/mod.rs:85-113`、`:1331` |

**仍然成立**的 §8.0 结论：URL TTL 未接线（`src/playback/url_ttl.rs:26-42`）、候选缓存 60s 且 key 含完整签名 URL（`src/playback/mod.rs:417`、`:478-492`）、`probe_one` 64KB / 2s / 计时含建连（`:674-719`）、单候选不测速（`:822-827`）。

### 0.3 两条不同的「测速」不要混为一谈

bili-rs 有**三个互不相干**的测速实现，参数各不相同。报告里凡是说"测速"都会指明是哪一个：

| 名字 | 位置 | 谁在用 | 字节/超时/计时口径 |
|---|---|---|---|
| **播放路径探测** `probe_one` | `src/playback/mod.rs:674-719` | `build_cdn_candidates` → 候选链排序 | 64KB / 2s / **从 `send()` 前计时** |
| **自适应探测** `probe_route` | `src/api/cdn_nodes.rs:741-830` | `prefs::net_adaptive` 后台排名 | 48~96KB / 2~6s / **首字节后计时**，另给 `connect_ms`+`ttfb_ms`，冷连接 |
| **设置页测速** `measure_speed` | `src/api/video.rs:3353-3377` | 设置页「重新测速」按钮（`src/app.rs:3850-3882`） | 3MB / 6s / **从 `send()` 前计时**，视/音并行 |

BiliDesk 只有**一个**测速（`CdnService.ProbeAsync`），它同时承担播放路径排序 + 设置页报告两职。这本身就是 §5 里好几条"可吸收/不该抄"分歧的根源。

---

## 1. 取流（playurl）请求参数逐项对比

两边的**端点与鉴权完全一致**：`https://api.bilibili.com/x/player/wbi/playurl`，WBI 签名，**都没有 `access_key`、都不打 APP 接口**。

- BiliDesk 端点+签名：`ApiClient.cs:1054-1055`（`sign: true`）【代码事实】
- bili-rs 端点+签名：`bpi-rs/src/video/videostream_url.rs:6`（`PLAY_URL_ENDPOINT`）、`:195`（契约断言 `requires_wbi()`）【代码事实】

| 参数 | BiliDesk | bili-rs | bili-rs 是否有兼容/更好 | 说明 |
|---|---|---|---|---|
| `fnval` | `16`（DASH）`ApiClient.cs:1049`；durl 回退分支 `1`（`:1251`） | 播放路径 `16`（`src/api/video.rs:2272`）；测速样本 `4048`（`:3283`、`cdn_nodes.rs:690`） | **相当**（都能出 DASH） | bili-rs 样本用 4048 多要 hdr/4k 标志位但只挑 480P（`cdn_nodes.rs:587-590`），无害但没必要 |
| `fnver` | 显式 `0`（`ApiClient.cs:1050`） | **不发**（`VideoPlayUrlParams::new` 置 `None`，`bpi-rs/src/video/params.rs:164`；`query_pairs` 只在 `Some` 时 push，`:227-229`） | **bili-rs 缺** | B 站对该参数宽容（BiliDesk 的 durl 分支注释 `:1231-1233` 证明真正致命的是 `platform=html5`，不是 `fnver`）。但既然 bpi-rs 已有 `format_version()`，补一行 `.format_version(0)` 零成本 |
| `fourk` | `1`（`ApiClient.cs:1051`） | `.fourk(true)` → `fourk=1`（`video.rs:2273`；`params.rs:191-194`） | **一致** | — |
| `qn` | 调用方传入，默认 80（`ApiClient.cs:1037`） | 调用方传入，播放器按当前档（`video.rs:2271`） | **一致** | 两边都实测过"qn 不决定返回哪些流，只决定哪条带可播地址"（BiliDesk `ApiClient.cs:1318`） |
| `platform` | **不发** | 默认 `pc`（`params.rs:166`、`:233`） | **bili-rs 更稳** | BiliDesk 的 durl 分支注释明确「不要带 `platform=html5`，带了一律 -404」（`ApiClient.cs:1231-1233`）。bili-rs 固定 `pc`，天然避开这个坑 |
| `high_quality` | 不发 | 有 API 但**不用**（`params.rs:202-206`） | 平 | 未登录场景无用 |
| `try_look` + `dm_img_*` 四件套 | **有**，且是完整矩阵实测过的（`ApiClient.cs:1296-1345`） | **完全没有**（全仓 grep 无 `try_look` / `dm_img` 命中） | **bili-rs 明显缺失** | 见下方专项 |
| `otype` | 不发 | 不发 | 平 | 两边都不是用它区分端点 |
| codec 选择 | **同档优先 HEVC**：`CodecRank` hev/hvc=3 > avc=2 > av01=1（`ApiClient.cs:3193-3200`），选择逻辑 `:1094-1118` | **同档优先 avc1**：`max_by_key((codecs.starts_with("avc1") && id<=actual_qn, codecs.starts_with("avc1"), id))`（`video.rs:2394-2400`） | **bili-rs 相反** | 见 §3.4 专项：这是**唯一一个在 256KB 模型下方向明确、且 bili-rs 站在错一边**的编码决策 |
| audio 选择 | 最高 `bandwidth` 那条（`ApiClient.cs:1160-1181`） | 最高 `id` 那条，再退到首条（`video.rs:2480-2495`），并额外建一条"与主音频不同源的 backup"给自愈第二跳（`:2499-2507`） | **bili-rs 更好** | bili-rs 的 `alt_audio_url` 是 BiliDesk 没有的异源退路 |
| durl 回退分支 | **有**（`ApiClient.cs:1212-1218` → `FetchMuxedAsync:1238-1293`，且要求 `durl` 恰好一段，`:1272`） | **明确不做**（`video.rs:2551-2554`：「本客户端只走 DASH 播放，用户明确要求不使用 MP4 直链」） | **各有理由** | BiliDesk 的 durl 兜底价值有限（单段约束会让长视频 durl 直接作废）；bili-rs 的选择是用户产品决定，**不建议抄** |
| 免登录降级 | `ApplyTryLook`：仅未登录 + 开关开时加 `try_look=1` + `dm_img_list/dm_img_str/dm_cover_img_str/dm_img_inter`（`ApiClient.cs:1330-1345`），开关默认开（`SettingsStore.cs:124`） | 无 | **bili-rs 缺失（可白捡）** | 见 §5-A1 |
| PGC/番剧回退 | 无 | 有：UGC 被拒时同 cid 走 PGC 接口（`video.rs:2539-2548`） | **bili-rs 更好** | — |
| 风控退避 | 无 | 有：`risk_control::guarded("play_url", …)` 限流静默退避重放 + 人机验证后自动重放（`video.rs:2274-2281`） | **bili-rs 更好** | BiliDesk 只在 `catch` 里 `ReportError`（`ApiClient.cs:1220-1225`） |
| 质量列表来源 | `dash.video[].id` 去重 + `QnToLabel`（`ApiClient.cs:1069-1079`、`:1423-1438`） | `accept_quality` + `accept_description`（`video.rs:2298-2302`） | 口径不同，各有坑 | BiliDesk 记录了一个坑：`data.quality` 在 qn=80 时会返回 64，**必须看 `dash.video[].id`**（`ApiClient.cs:1323-1324`）。bili-rs 用 `data.quality` 作 `actual_qn`（`video.rs:2284`）—— **bili-rs 命中了这个坑**，【代码事实】+【待实测】确认是否复现 |

### 1.1 免登录 1080P：BiliDesk 的四要素矩阵（bili-rs 完全没有这层）

BiliDesk 记录的必要性矩阵（`ApiClient.cs:1300-1308`，标注"未登录，同一视频，每格重复 2 轮结果一致"）：

| 参数组合 | `dash.video` 返回的 id |
|---|---|
| 都不加 | `[16,32]` |
| 只加 `try_look=1` | `[16,32]` ← **无效** |
| 只加 4 个 `dm_img_*` | `[16,32]` ← **无效** |
| `try_look=1` + 4 个 `dm_img_*` | `[16,32,64,80]` ← **解锁 720P+1080P** |

同时实测确认**不需要**的东西（`ApiClient.cs:1314-1321`）：Cookie、UA/Referer/Origin 改写、env、app-key、`x-bili-aurora-zone`；也**不需要**把 `fnval` 改成 4048，也不动 `fourk`/`fnver`。能力上限 1080P；1080P+/60帧/4K/HDR 匿名拿不到；番剧不适用。

**这段结论在 256KB 分段模型下完全成立**（它只影响服务端返回哪些流，与读法无关），是 §5 里最便宜的一个吸收项：4 个 query 参数 + 一个随机 base64 生成器（`ApiClient.cs:1348-1354`）。

---

## 2. CDN 候选与线路选择逐项对比

| 机制 | BiliDesk | bili-rs | 差异 | 谁更好 / 为什么 |
|---|---|---|---|---|
| 候选表规模与来源 | 9 条**固定** `upos-*`/`tf-*` 厂商镜像（`CdnOption.cs:57-68`）+ 从"可换模板"派生 | 20 条**固定**（`cdn.rs:144-165`，含 `default`/`backup` 两个"不替换"项 → 18 个 host）+ **远程社区节点表**（25 地区/约 362 host，`cdn_nodes.rs:58-62`、`:100-104`）+ 用户手填 `custom` | bili-rs 表大一倍多，且多了一个**不受信的外部数据源** | **bili-rs 更强**，但为此付出了白名单校验成本（`ALLOWED_SUFFIXES`，`cdn_nodes.rs:76`、`:192-210`）与"投毒面"这个新风险类别。BiliDesk 明确写了"不要顺手加 host，加之前先跑探针"（`CdnOption.cs:48-49`）——bili-rs 的做法正是把这件事做成了自动化的、带投毒防护的版本 |
| 稳定 Id vs host 持久化 | **稳定 Id**：`CdnOption(Id, Name, Host)`，注释写明"B 站换域名时 Id 不变、只改 Host，老配置才不会失效"（`CdnOption.cs:53-56`）；读配置时 `ById(s.CdnManualId)?.Id ?? ""` 校验（`SettingsStore.cs:220`） | 同样是**稳定 name**（`Cdn{name,desc,host}`，`cdn.rs:57-61`），且读盘时 `is_selectable` 过滤 + `take(MAX_CDN)` 钳制（`cdn.rs:475-482`、`:505-513`） | 口径一致 | **平**。bili-rs 多一层"读取侧也钳制"（`cdn.rs:478-481`），比 BiliDesk 只在 `ById` 里判更严 |
| 用户可选条数 | **1 条**（`CdnManualId` 单值） | 最多 **3 条**（`MAX_CDN = 3`，`cdn.rs:447`），且语义是"在这几条里挑最快"不是"锁定一条"（`Mode::Manual` 注释 `cdn.rs:238-240`） | bili-rs 是多选 | **bili-rs 更好**：单条 = 单点故障。**但代价是 §5 里那条"单候选不测速"的坑（`playback/mod.rs:822-827`）** |
| 派生 N 家镜像 | **有**：`BuildCandidateSet` = 服务端原样候选 + 从"可换模板"派生 9 家（`CdnService.cs:296-316`） | **无派生**。候选只能来自 `names`（用户名单 ≤3）或自适应排名前 3（`cdn.rs:542-547`、`playback/mod.rs:741-753`） | bili-rs 候选池更小 | **BiliDesk 的派生在 bili-rs 里不该照抄**：bili-rs 的候选是交给 Erika 内核当"无缝换 host 候选链"用的（`playback/mod.rs:762-763`：「Erika 只按**列表顺序**取候选」），列表越长内核轮换越久越容易踩限速。派生 9 家会让 256KB 分段模型下的重试风暴更严重。【推断】 |
| **可换 host 模板判定** | **有**：`IsSwappableTemplate` = host 非空且**不含 `mcdn.`**（`CdnService.cs:334-339`）。全 mcdn 池时 `TryBuildSwapped` 返回 `null`，**绝不服气地随便换一家**（`:322-326`、`:306`） | **没有**。`replace_mirror_host` 唯一的门槛是 `url.contains("/upgcxcode/")`（`video.rs:2844-2847`），**不检查 host 是不是 mcdn**；`cdn_nodes::prepare_sample_url` 同理（`video.rs:3250-3253`） | **这是硬伤** | 见 §3.1 与 §5-A2，**P0** |
| PCDN 检测（域名） | `mcdn.` / `pcdn.`（`CdnService.cs:427-429`） | **宽得多**：`mcdn`/`.edge.`/`edge.`/`p2p` + 4 个 P2P 厂商后缀 + 1 个伪装 mirror + `302` label + 裸 IP + 非标端口（`video.rs:2713-2738`、`:2685-2693`） | bili-rs 覆盖广得多 | **bili-rs 更好**（合并了三个油猴脚本的实测清单，`video.rs:2656-2658`） |
| PCDN 检测（`os=mcdn` query） | **有**（`CdnService.cs:431-441`），并且明确说明伪装域名 `mv0bz14m.edge.mountaintoys.cn` 域名完全看不出特征（`:414-418`） | **有**：`is_pcdn_host` 的第 6 条（`video.rs:2734-2736`）；音频侧 `pick_audio_url` 也独立判一次（`video.rs:2983-2985`） | 一致 | **平**。这一条 BiliDesk 的贡献是**文档化了这个坑**，代码上两边都已覆盖 |
| PCDN 策略形态 | **过滤 + 兜底**：过滤后为空就不过滤（`CdnService.cs:130-131`）；用户可开关（`SettingsStore.cs:139` 默认 true） | **硬不变量**：无开关，`SourceClass::Pcdn` 永远排末位（`video.rs:2644-2654`、`:6772`）；`Pcdn` 主源时强制换兜底镜像（`:2428-2429`） | bili-rs 是"绝不 PCDN"，BiliDesk 是"默认不用但允许" | **bili-rs 的形态更对**（用户不该被迫去理解 PCDN），**但它的"绝不 PCDN"在 mcdn 可换性上押了一个未经实测的注**（`video.rs:2619-2621`、`:2316-2317` 都断言"mirror 域名对 mcdn 的 upgcxcode 路径同样可用/200"，无探针记录） |
| 三种模式 | `Auto` / `Manual` / `ServerDefault`（`CdnOption.cs:21-31`），默认 Auto（`SettingsStore.cs:130`） | `Auto`(自适应) / `Manual`，**无 ServerDefault**（`cdn.rs:236-241`）。"跟随服务端"只能靠手动勾 `default` 表达 | BiliDesk 三态更完整 | **BiliDesk 略好**：`ServerDefault` 是一等公民（诊断/排障时需要"完全别动 host"）。bili-rs 用 `cdn_override=Some("default")` 在播放侧临时表达（`video.rs:2365`），但**设置页没有这个选项** |
| 测速即校验 | **是**，且写进类注释当设计原则：`ProbeAsync` 必须真读出字节才算成功（`CdnService.cs:36-40`、`:354-395`），非成功码/超时/异常三路全判不可用 | **半是**：`probe_one` 非 206/非 200+CL 一律 0 分（`playback/mod.rs:691-695`），但 0 分只是**排末尾**，**不会被剔除**；`sort_by` 只比 score（`:849`） | bili-rs 是"罚分"，BiliDesk 是"除名" | **BiliDesk 更严**。3 候选时罚分够用（403 的必垫底），但**单候选时不测速**（`playback/mod.rs:822-827`）→ 0 次校验 |
| 测速字节数 | **256KB**（`CdnService.cs:47`） | 播放路径 **64KB**（`playback/mod.rs:678`）；自适应 **48~96KB**（`net_adaptive.rs:300-302`、`:336`）；设置页 **3MB**（`video.rs:3365`） | 差 4~48 倍 | 见 §3.2 与 §5-A3 |
| 测速单条超时 | 3s（`CdnService.cs:48`），客户端 connect 3s / overall 8s（`:70-80`） | 播放路径 2s（`playback/mod.rs:607`）；自适应 2s(种子)/6s(`net_adaptive.rs:304,332`) | bili-rs 更紧 | 字节数上调后超时也要跟着调（§5-A3） |
| **计时口径** | **从发起计时**：`Stopwatch.StartNew()` 在 `SendAsync` 之前（`CdnService.cs:356`、`:364`），分母含 DNS+TCP+TLS+TTFB | 播放路径**同样从发起计时**（`playback/mod.rs:686`）；自适应**首字节后计时**且额外产出 `connect_ms`/`ttfb_ms`（`cdn_nodes.rs:788-796`）；设置页**从发起计时**（`video.rs:3367`） | bili-rs **内部就不统一** | 见 §3.3 与 §5-A4 |
| 并行 vs 串行 | **并排**：`Task.WhenAll`（`CdnService.cs:227-233`），注释明说"总耗时 ≈ 最慢那条"（`:221`） | 播放路径**每候选一线程并行**（`playback/mod.rs:722-737`），且视频/音频两条链再并行（`:561-568`）；设置页测速**串行**（`app.rs:3855-3877`，注释："并行会分薄带宽"） | 一致（设置页串行也算合理） | **平**。bili-rs 修过一次真 bug：旧实现视频/音频两条链串行而等待上限按并行推 → 慢网下必然超时（`playback/mod.rs:553-557`、`:618-624`） |
| 缓存 key 与 TTL | key = `string.Join("|", pool)`，pool 是**含完整签名 URL** 的候选列表（`CdnService.cs:341`）；TTL **10 分钟**（`:57`） | key = `base`（**含完整签名**）+ `names`（`playback/mod.rs:434-443`、`:478-492`）；TTL **60s**（`:417`） | 两边 key **都含签名** | 见 §5-A5 的三方裁决 |
| 缓存失效触发 | ①「重新测速」按钮 `InvalidateCache()`（`CdnService.cs:105-113`、设置页 `SettingsTabs.xaml:307`）②改任一 CDN 设置项 → `SetCdn` 末尾失效（`SettingsStore.cs:486-498`） | ①`select_multi`/`set_mode`/`clear_custom` 三处都调 `invalidate_candidates()`（`cdn.rs:400`、`:678`、`:776`）②超时/满 64 条整体清空（`playback/mod.rs:480,500`） | 覆盖面对等 | **平**。两边都踩过/规避了同类坑（BiliDesk 的坑记录在 `SettingsStore.cs:482-484`：「改了设置根本没生效」） |
| 同速 tie-break | **有**：同速优先**服务端原样线路**（`CdnService.cs:240-247`），理由写明"它没有换 host 的 403 风险" | `sort_by` 只比 score（`playback/mod.rs:849`），同分时 `sort_by` 稳定 → 保持 `names` 顺序，**没有"优先服务端原样"这一条** | bili-rs 缺 | **BiliDesk 更好**，且在 256KB 模型下**更重要**（见 §5-A6） |
| 音轨是否单独测速 | **不测**：复用视频那次赢家，只换 host（`CdnService.cs:158-191`，理由"它只有 0.1~0.2Mbps，单独跑纯属浪费"） | **测**：视频链与音频链各跑一次完整 `build_cdn_candidates`（`playback/mod.rs:561-568`） | bili-rs 探测量翻倍 | 见 §5-A8 的裁决：**设置页保留分开测（UX 需要），播放路径不该测** |
| 候选池指纹 | 就是缓存 key（`PoolKey`），换视频自动失效（文档 `技术-CDN线路策略.md:259-260`） | 就是缓存 key 的 `base` 部分，换视频/重拉签名自动失效 | 一致 | **平**。注意：BiliDesk 的 `PoolKey` 虽叫"指纹"，**内容仍是含签名的完整 URL**，并没有做到签名无关（见 §5-A5） |
| 测速报告（UX） | **有**：`LastReport` 字符串（`CdnService.cs:83-86`、`:265-278`），格式 `14:23:05 最快 华为云 (13473KB/s); 其次 腾讯云 (2461KB/s), …`，设置页绑定（`SettingsTabs.xaml:301`） | **有等价物但形态不同**：设置页每行直接显示 `视 x / 音 y`（`settings.rs:941`、`:2062`），另有临时文件 `bili-rs-cdn-test.log`（`app.rs:3868-3875`）。**没有"一句话总结"** | bili-rs 缺"总结行" | 见 §5-A9（P2） |
| 测速样本来源 | 专用方法 `GetCdnSampleUrlsAsync`：重新取一次 playurl，**只要原始候选集**（`ApiClient.cs:1356-1420`），理由写明"复用 GetPlayUrlAsync 等于只测了当前用的这条" | 播放路径测**当前 base 的 host 变体**（`playback/mod.rs:741-753` 派生自 `base`）；自适应测**固定样本视频** `BV1fK4y1t7hj/cid=196018899`（`cdn_nodes.rs:589-590`）；设置页测**固定样本** `SPEED_TEST_BVID`（`video.rs:3276-3279`） | 三种口径 | **BiliDesk 的样本口径最"对"**（测的就是当前这条流能用的 host 集合）。bili-rs 用固定样本有个已知前提：样本必须是 `/upgcxcode/` 形态直链，否则镜像域名全替换失败（`cdn_nodes.rs:700-702`）——这是个脆弱前提 |
| 每层兜底 | 7 层，全部有代码：PCDN 过滤后为空→不过滤（`:131`）、候选全空→用原 url（`:132`）、手动线路探测失败→退回自动（`:147-151`）、一条没测通→`pool[0]`（`:211`）、全部失败→清缓存+报告（`:273-278`）、`UriBuilder` 抛→原样返回（`:404-408`）、URL 解析失败→`IsPcdn` 返 false 不误杀（`:443`） | 5 层：单候选不测速直接用（`playback/mod.rs:822-827`）、测速全超时→回落纯历史分（`:841-844`）、候选 URL 生成失败→`None` 原样（`video.rs:2909-2912`）、`set_host` 失败→原样（`video.rs:2850-2856`）、URL 解析失败→原样（`:2942-2953`）；另有"后台准备超时→按名单顺序开播"（`player.rs:6814-6817`）和"自愈耗尽→30s 重拉 play_url"（`player.rs:6536-6598`） | 数量相当，**但 bili-rs 缺"手动线路探测失败→退回自动"**（因为它根本没有 Manual 单线路探测，见 §5-A7） | — |

---

## 3. BiliDesk 的实测数据 vs bili-rs 的已知问题

### 3.1 「mcdn 一律 403（36/36）」vs bili-rs 的相反断言 —— **最严重的一处冲突**

| | 证据 | 结论 |
|---|---|---|
| BiliDesk | 模板 host 是 `*.mcdn.bilivideo.cn` → 换成 9 家**一律 403**（4 视频 × 9 家 = 36 次全败）；其它模板（`upos-*`/`estgoss`/`bcache`/`*.edge.mountaintoys.cn`）**72/72 全成功**（`CdnService.cs:22-29`、`CdnOption.cs:39-46`，探针 `.probes/bd-probe-matrix`） | `*.mcdn.bilivideo.cn` 不可换 host |
| bili-rs | `video.rs:2619-2621`：「mirror 域名对 mcdn 的 upgcxcode 路径同样可用」；`video.rs:2316-2317`：「upgcxcode 路径签名不绑 host，mirror 域名对 mcdn 路径同样 **200**」 | mcdn 可换 host |
| bili-rs 代码事实 | `replace_mirror_host` 只查 `/upgcxcode/`，**没有任何 mcdn 判定**（`video.rs:2844-2860`）；单测 `replace_mirror_host_rewrites_upgcxcode_and_clears_port` 明确把 `b-xxx.edge.mountaintoys.cn:4483/upgcxcode/...` 改写成镜像（`video.rs:818-829`） | bili-rs 会**主动**把 PCDN/mcdn 直链换成镜像 host |

**为什么这在 bili-rs 里后果更重**：BiliDesk 的 403 会被 `ProbeAsync` 立刻判死（测速即校验，`CdnService.cs:351-352`），且 `IsSwappableTemplate` 从源头上不派生。bili-rs 的 403 只会被 `probe_one` 记 0 分排末尾（`playback/mod.rs:691-695`），**不剔除**；`PCDN_FALLBACK_MIRROR` 这条"全是 PCDN 时的兜底"路径（`video.rs:2896-2898`）在 BiliDesk 的结论下**必然产出 403 URL**，而这正是"候选全 PCDN"时走的唯一分支。

**裁决：【待实测】，但按 BiliDesk 的数据应假定 mcdn 不可换。** 两点必须一起记：
- 域名后缀有差异：BiliDesk 测的是 `.cn`，bili-rs 单测里是 `.com:4483`（`video.rs:746`）。
- 探针参数不同：BiliDesk 用 256KB Range + Referer；bili-rs 会额外 `strip_bw()`（`video.rs:2937-2954`）并清掉 `:4483` 端口（`:2852`）。这两项都可能改变结论。
- **在实测之前不要改代码**：现状是「一条断言说 200、一条实测说 403」的僵局，改任何一边都是猜。

### 3.2 「各家同时吞吐差 4 倍以上：2.5~11 MB/s」

- **BiliDesk 侧**：`CdnOption.cs:12` 记"同一时刻实测 2.5MB/s ~ 11MB/s（4 倍以上），不同网络/地区/时段排名会变"（`CdnOption.cs:12-13`）。
- **bili-rs 侧**：存在**同款机制**且口径不同 —— `probe_one`（`playback/mod.rs:674-719`）、`probe_route`（`cdn_nodes.rs:741-830`）、`measure_speed`（`video.rs:3353-3377`）。所以"值得挑"这个前提**对 bili-rs 同样成立**，无需重测。
- **但排名幅度不可直接搬**：BiliDesk 的数字来自「一整段连续 GET、256KB 窗口、3s 截止」；bili-rs 的数字来自「64KB Range、2s 截止、计时含建连」。同一时刻两者不可能给出一致的排名。**排名结论必须在 256KB/64KB 口径下重测**。
- **候选规模不同**：BiliDesk 一次比 9 家，bili-rs 一次比 ≤3 家（`MAX_CDN=3`）。所以"4 倍差距"在 3 家里的**期望最大差距**更小，选路的收益量级不同。【推断】

### 3.3 「其它模板 72/72 全成功」

这条是 §3.1 的对照面：**若成立**，则 bili-rs 的"派生/替换 host"这条路对非 mcdn 模板是安全的，`prepare_sample_url` 的 `/upgcxcode/` 硬约束（`video.rs:3250-3253`）方向正确。**在 256KB 模型下仍然成立**（签名绑定与读法无关），可以直接用。唯一需要重测的是"清掉 `:4483` 端口"这一步是否也安全——BiliDesk 用 `UriBuilder{ Port = -1 }` 同样清了端口（`CdnService.cs:402`），所以这一条其实**两边做法一致、结论可迁移**。

### 3.4 「同档 hevc 省 37~50% 码率」—— bili-rs 目前站在反方向

BiliDesk 实测（限免 4K 样片 `BV1NGZtBwELa`，同一档同时给 avc 与 hevc，`ApiClient.cs:1083-1093`）：

| 档 | avc | hevc | 省 |
|---|---|---|---|
| 120 (4K) | 12.60 Mbps | 7.03 Mbps | 44% |
| 112 (1080P+) | 4.17 Mbps | 2.63 Mbps | 37% |
| 80 (1080P) | 2.67 Mbps | 1.34 Mbps | 50% |

**在 256KB 分段模型下，这条结论比在 LibVLC 下更重要**（不是更不重要）：
- LibVLC 整段顺序读，码率高只影响缓冲时长；
- 256KB 分段模型下，"少搬一半字节"意味着**请求数少一半** → 与"分段 Range 可能触发 CDN 限速"这个头号嫌疑**直接叠加**。省 50% 字节 ≈ 省 50% 请求数。

而 bili-rs 现在**明确优先 avc1**（`video.rs:2394-2400` 的 `max_by_key` 第一键就是 `codecs.starts_with("avc1")`）。这不是笔误，是有意的（大概率为 Erika/MF 硬解兼容性考虑）。**裁决：不要盲从**，但必须实测 Erika 的 hevc 硬解是否可用（硬解偏好当前是 `VideoDecodePreference::default()`，`playback/mod.rs:1105`，它**不回答 hevc 能否硬解**），能用就该把 `max_by_key` 的第一键从 `avc1` 换成 `hev1/hvc1`。见 §5-A11。

### 3.5 「屏蔽 PCDN 后吞吐高一倍以上」（`SettingsStore.cs:135-139` 注释）

bili-rs 的策略形态比 BiliDesk 更硬（无开关、永远排末位），所以**这条原则 bili-rs 已经满足，不需要吸收**。唯一残留问题是 §3.1 的"PCDN 兜底替换"那个动作。

### 3.6 BiliDesk 现在**违反了**同类原则的地方（作为反面对照）

| BiliDesk 的问题 | 证据 | bili-rs 的对应做法 |
|---|---|---|
| 候选池指纹含完整签名 URL → 换视频必失效 | `CdnService.cs:341` + `:253-258`（key 含签名 + `PoolKey` 比较） | 同样含签名（`playback/mod.rs:434-443`），但 60s TTL 短，60s 后换视频复用不了 → 每次重测 |
| 「起播路径上同步测速」 | `SelectUrlAsync` 在 `GetPlayUrlAsync` 里被 `await`（`ApiClient.cs:1143`），后者在 `LoadVideoAsync` 里（`PlayerWindow.xaml.cs:991-992`） | 已修：后台 `prepare_candidates` + UI 只 peek（`playback/mod.rs:549-583`、`player.rs:6788-6818`） |
| `probe_url` 式的"HEAD 403 视为可用" | BiliDesk 没有这个函数 | bili-rs **有**这个坑：`probe_url` 把 403 当 Ok（`video.rs:2607-2612`）。目前它只写诊断槽不参与选源（`player.rs:4154-4171` 注释"仅诊断参考，不再参与选源"），所以是**低危**——但注释里的理由「CDN 拒绝 HEAD 但 GET 可用」在 §3.1 存疑的前提下不再可靠 |
| 播放中完全没有恢复能力 | `EncounteredError` 只弹失败遮罩（`PlayerWindow.xaml.cs:463-473`）；`backups` 只在 `main` 为空时取 `backups[0]`（`:1025`、`:2274`） | 有四级阶梯（§4） |

---

## 4. 播放中恢复策略对比（对齐 playbook §8.2 的 L0~L4）

### 4.1 逐场景

| 场景 | BiliDesk / LibVLC | bili-rs / Erika | 结论 |
|---|---|---|---|
| **起播失败** | 无自动重试。`LoadVideoAsync` 里若 `main` 空且 `backups` 非空取 `backups[0]`（`PlayerWindow.xaml.cs:1024-1027`）；否则 `ShowFail`（`:1028-1032`）。`EncounteredError` 弹遮罩（`:463-473`） | `state == Error` → 阶梯一"同 URL 重开"（`player.rs:8011-8021`）→ 候选链下一条（`:8022-8036`）→ 兜底镜像（`:6763-6769`）→ 链尽则 `heal_exhausted`（`:8121-8129`） | **bili-rs 明显更完整**，且第一跳已按 §8.2.1 改成"同 URL 重开" |
| **播放中断流** | 无。LibVLC 自己续读 | 三路并存：内核自发 6s 死连判定（`policy.rs:72-78` 的 9s 判据错开内核 6s）→ `SwitchHost`；`ReopenFrozen`（位置冻结 20s，`policy.rs:48`）；预载期停滞 12s（`player.rs:8143-8199`） | **bili-rs 更强**，但也**更复杂**（三路判据 + 冷却表） |
| **EOF 提前自救** | **有**（BiliDesk 唯一的播放中恢复）：`OnEndReached` 检测"音轨先 EOF"→ 用**同一个 `_lastPlayUrl`** 重建 Media + `_resumeAfterSwitchMs` 保位置；双保险计数 + `TailQuietZoneMs` + 单文件源跳过（`PlayerWindow.xaml.cs:1939-1971`） | 无对应逻辑 | **BiliDesk 这一条值得单独学**（见 §5-A12）。它解决的是"**音视频不同步导致假 EOF**"，与限速无关，是纯逻辑 bug。Erika 是否有同类问题需要实测【待实测】 |
| **URL 过期（deadline）** | **完全没有**。LibVLC 每条流只发一个请求，403 了就是这一次失败 | 判定函数齐备（`url_ttl.rs:63-148`，实测有效期约 2h13m，`:14-16`、`:261-269`）但**零调用者**（`url_ttl.rs:26-42`）；`play_url_deadline_ms` 只写不读（`player.rs:6745-6749`） | **bili-rs 是硬伤**，且 §8.2.2 说得对：这是"唯一会导致播到一半必然失败"的缺口。**256KB 模型把它放大**（`url_ttl.rs:44-49` 讲得很清楚：PiliPlus 不处理 deadline 但代价小，bili-rs 会继续发成百上千个 403 Range） |
| **换线路** | **无**。仅在下一次 `GetPlayUrlAsync`（换视频 / 切清晰度）时重选 | L1 内核零缓存丢失换 host（`policy.rs` `SwitchHost`，冷却 10s）+ L3 换 host 重开 | **bili-rs 独有优势** |
| **换签名重拉（L0）** | **有，但是"边界的"**：每次 `LoadVideoAsync`/`SwitchQualityAsync` 都重拉 playurl（`PlayerWindow.xaml.cs:992`、`:2264`）。播放中不重拉 | 只有 `heal_exhausted` 后每 30s 重拉（`player.rs:6536-6598`），且**挂 `Some("default")` 强制官方选路**（`:6565`） | **bili-rs 缺 L0 的触发器**（见 §4.2） |
| **降档** | 无自动降档 | L4：`Downshift`，一次跳到可承载的最高档（`policy.rs:878-898`），冷却 60s（`policy.rs:56`） | **bili-rs 更强**；§8.3 建议收紧阈值到 0.4×/1s/10s |
| **提示条时机与消失** | 只有失败遮罩文字（`PlayerWindow.xaml.cs:468`），无自动消失概念 | `switch_notice` + **6s 硬淡出兜底**（`player.rs:8495-8509`）+ `recovered_ticks ≥ 10` 恢复清除（`policy.rs:863-873`）。**§8.2.3 的 6s 淡出已落地** | **bili-rs 更好**（§8.2.3 只剩"触发面收紧"未做） |
| **播放位置保持** | 切清晰度：`resumeMs = _mp.Time`，`_resumeAfterSwitchMs`，Playing 事件里 seek（`PlayerWindow.xaml.cs:2257`、`:2288`、`:446-453`）；EOF 自救同款 | 换源：`last_good_pos_ms` → `heal_resume_pos_ms`，Ready 后**先 seek 后 play**（`player.rs:8092-8101`；"先 seek 到位、再 play"的机制与顺序敏感性说明在 `player.rs:2168-2180`，发射逻辑 `:2276-2295`） | **都有，且 bili-rs 处理了"Error 态 `position()` 已归零"这个坑**（`player.rs:8089-8091`） |
| **是否设 `is_playing = false`** | 无此概念（LibVLC） | 点播换源**刻意不设**，改用 `buffering`（`player.rs:8106-8111`）；但**预载换源**（`:8117`）与**自愈耗尽**（`:8128`）仍设 | **§8.5 第 7 项已落地**；残留两处是预载/耗尽场景，用户无感，可不改 |
| **换源候选是否真的异源** | `backups` 是服务端原样候选（`ApiClient.cs:1146-1148`），异源 ✓ | 三跳：主源(镜像重写) → 服务端原备选(不重写，`video.rs:2452-2455`) → 兜底镜像(`fallback_mirror_url`，`video.rs:2932-2935`)。**但 TF 直链下 `replace_mirror_host` 原样返回**（`video.rs:2845-2847`）→ 三条塌缩成一条 | §8.2.5 已点名这条；**仍未修**（无"替换后同 URL 去重 + 诊断告警"） |

### 4.2 BiliDesk 在 L0~L4 阶梯上的位置

| 级 | BiliDesk 有吗 | 说明 |
|---|---|---|
| **L0** 重拉签名 | **边界上有** | 每次起播/切档都重拉（`PlayerWindow.xaml.cs:992`、`:2264`），但播放中从不重拉 |
| **L1** 内核换 host | ❌ | LibVLC 无此能力 |
| **L2** 同 URL 重开 | ❌ | LibVLC 内建 seek/续读，用户感知不到 |
| **L3** 换 host 重开 | ❌ | 无 |
| **L4** 降档 | ❌ | 无 |

**结论：BiliDesk 停在 L0，且只在"用户发起新一次取流"这个边界上生效。** 它的"播放流畅"不是因为恢复策略强，而是因为 **LibVLC 的故障暴露面小**：一条流一个请求 → 一次 403 就是一次干净的失败，用户点一下播放就好；不存在"同一个死签名继续发上千个请求"这回事。

### 4.3 「bili-rs 缺的 L0 是否因为 BiliDesk 的做法而更容易做」→ **是，而且更容易**

理由是**形状**而不是难度：

1. **BiliDesk 给了完整的 L0 骨架**：`SwitchQualityAsync`（`PlayerWindow.xaml.cs:2251-2312`）= 「重拉 playurl → 记位置 → 重建 Media → Ready 后 seek 回位 → 补 play」，约 40 行，一次成型。它证明了这条链在**保留播放位置**的前提下是可行的，且不需要任何内核能力。
2. **bili-rs 自己已经写了 80%**：`HealReload`（`player.rs:6536-6598`）已经完成「后台重拉 `play_stream_for_qn_with_cdn(..., Some("default"))` → 回 UI 线程更新 detail → 重新走 open」。缺的不是机制，是：
   - **触发器**：`deadline_ms_expiring()` 接进 500ms 轮询（判定已就绪，`url_ttl.rs:133`），以及 403 通道；
   - **保位置**：`HealReload` 现在**没有**写 `heal_resume_pos_ms` / `resume_pos`（对比换源分支 `player.rs:8092-8101` 会写）——需要补；
   - **不强降级**：现在硬传 `Some("default")`（`:6565`），L0 的语义应是 `keep_host: true`（playbook §8.4.2 第 2 行的 `ReloadUrl { keep_host: true }`），否则"重拉签名"会被误当成"换线路"，把 §3.1 的 mcdn 风险重新引进来。
3. **不抄 BiliDesk 的那部分**：BiliDesk 的重拉是**同步阻塞在取流链上**的（`await GetPlayUrlAsync`，`ApiClient.cs:1143` 在 `:1054` 之前已包含测速等待）。bili-rs 必须保持后台 + 原位续播（`player.rs:6551-6554` 的注释正是为此）。

---

## 5. 「可吸收项」清单

优先级：**P0 = 会导致播不出来 / 必然失败**；**P1 = 明显收益、改动可控**；**P2 = 体验/可观测性**。
"256KB 模型下是否仍成立"一栏是我对 §0.3 那条头号嫌疑的逐条判断。

| 编号 | 吸收什么 | 来源（文件:行号） | 256KB 分段模型下是否仍成立 | bili-rs 落地位置（文件:函数） | 改动量 | 需实测 | 风险 | 优先级 |
|---|---|---|---|---|---|---|---|---|
| **A1** | **免登录 1080P 四要素**（`try_look=1` + `dm_img_list/dm_img_str/dm_cover_img_str/dm_img_inter`，仅未登录+开关开时加） | `ApiClient.cs:1330-1345`（+ 矩阵 `:1300-1308`，+ `RandomBase64` `:1348-1354`，+ 开关 `SettingsStore.cs:124`） | **完全成立**（只改服务端返回哪些流，与读法无关） | `bpi-rs/src/video/params.rs::VideoPlayUrlParams`（已有 `try_look()`，缺 `dm_img_*`）；`video.rs::fetch_play_stream` 组装处 `:2270-2273`；新开关进 `prefs/` | 小（~40 行 + 一个开关） | 是（照抄矩阵即可，但建议在 bili-rs 自己的账号态下复测一遍） | 低：失败最坏退回 360P/480P，不会让播放出错 | **P0** |
| **A2** | **可换 host 模板判定**：`*.mcdn.bilivideo.*` 不可换 host；`edge.*`/`mountaintoys`/`302`/裸 IP 可换 | `CdnService.cs:334-339`（`IsSwappableTemplate`）+ `:306,322-326`（不派生/不替换）+ 实测边界 `CdnOption.cs:39-46` | **成立且更重要**（bili-rs 每次 open 都可能替换一次 host，403 会直接变成"全线起不来"） | `video.rs::replace_mirror_host:2844`（加模板判定）；`video.rs::prepare_sample_url:3250`（同）；`video.rs::finish_video_url_with:2882`（PCDN 兜底分支 `:2896-2898` 要改） | 中（判定函数 + 3 处调用点 + 兜底分支重写） | **必须**（两项目结论直接冲突，见 §3.1） | **高**：BiliDesk 测的是 `.cn`，bili-rs 代码是 `.com:4483`；改错方向会让"PCDN 兜底"这条唯一救生索失效 | **P0** |
| **A3** | **测速字节数 64KB → 256KB**，与内核 `SEEK_PREFETCH_SEGMENT_BYTES` 同量级（超时 2s → 3s） | `CdnService.cs:47`（256KB）；对照 bili-rs `playback/mod.rs:678`（64KB） | **成立**：64KB 的探测请求比任何真实分段请求小 4 倍，测不到 CDN 对"真实段大小"的反应 | `playback/mod.rs::probe_one:678`（`PROBE_BYTES`）+ `:607`（`PROBE_TIMEOUT`）+ `:625`（`PREPARE_WORST_CASE_MS` 必须跟着改，否则 `player.rs:7677` 的等待上限会失配） | 小（3 个常量，但**必须三处一起改**，有 `const _: () = assert!` 保护 `playback/mod.rs:621-624`） | 是（对比 64KB/256KB 两次排名差异） | 低：后台线程，流量 3×256KB/轮 | **P1** |
| **A4** | **计时口径统一为"首字节后计时"，同时单独保留 `connect_ms`/`ttfb_ms`** | BiliDesk 是**从发起计时**（`CdnService.cs:356`）——**这条不抄**；要抄的是 PiliNara 口径，bili-rs **自己已有**（`cdn_nodes.rs:788-796`） | **成立**，且在 256KB 模型下更关键：每段都要重新握手，握手占比更高 | `playback/mod.rs::probe_one:686`（把 `Instant::now()` 挪到首个 `read` 之后）+ 顺带记录 connect 段；与 `cdn_nodes.rs::measure_first_byte:532-556` 同款 | 小（~15 行） | 是（与 `probe_route` 的口径对齐后，看排序是否变化） | 低。注意 `probe_client()`（`playback/mod.rs:655-660`）默认开连接池，握手成本被摊薄 —— 改口径后要重新评估是否该关复用 | **P1** |
| **A5** | **缓存裁决（见下方专项）** | BiliDesk：10min + `PoolKey=join(完整URL)`（`CdnService.cs:57,341`）；bili-rs：60s + `base`(含签名)（`playback/mod.rs:417,478-492`）；§8.1 建议：host 级 5min | — | `playback/mod.rs::cached_cdn_candidates` / `cache_candidates` | 中 | 是 | 中 | **P1** |
| **A6** | **同速 tie-break：优先服务端原样线路** | `CdnService.cs:240-247` | **成立且更重要**：bili-rs 的候选默认全是 host 替换产物（`playback/mod.rs:741-753` 的 `cdn_candidate_url`），"原样线路"往往不在列表里 —— 需要先把它**加进**候选链末位，再在同分时优先它 | `playback/mod.rs::build_cdn_candidates:831-849`（`sort_by` 加第二键）+ `url_candidates:741-753`（追加 `default` 原样项） | 小~中 | 是 | 中：候选从 3 变 4，超过 `MAX_CDN` 语义，需确认内核侧无上限假设 | **P1** |
| **A7** | **手动指定的线路也要先探测，失败退回自动（不给死线路）** | `CdnService.cs:138-153`（Manual 分支调 `ProbeAsync`，失败写报告后落回 `AutoPickAsync`）；设置页文案也写明"该线路不可用时会自动改用最快线路"（`技术-CDN线路策略.md:305`） | **成立**：bili-rs 的 Manual 可以只勾 1 条，而 `build_cdn_candidates` **单候选直接跳过测速**（`playback/mod.rs:822-827`）→ 用户点名要的死线路零校验直送内核 | `playback/mod.rs::build_cdn_candidates:822-827`（去掉单候选跳过的短路，或单候选时也做一次 `probe_one`）+ `cdn.rs::Mode::Manual` 语义注释 | 小 | 是 | 低（多一次后台探测） | **P0** |
| **A8** | **音轨复用主流测速结果**（但设置页测速保留视/音分开） | `CdnService.cs:158-191`（`SelectSecondaryUrl`，理由"0.1~0.2Mbps 单独跑纯属浪费"） | **部分成立**：吞吐维度不成立该省（音频 128~320kbps）；但**可用性维度仍要验一次**（403 的音频 = 整个 input 死） | `playback/mod.rs::prepare_candidates:561-568`（音频链跳过吞吐探测，只做一次 16KB 存活校验或直接沿用视频链 host 序）；`settings.rs` 的 V/A 展示（`:941`）保持不变 | 中 | 是 | 低 | **P1** |
| **A9** | **测速总结行**："最快 X (13473KB/s); 其次 Y (…), Z (…)" | `CdnService.cs:265-278`（`Publish`）+ `:83-86`（`LastReport`）+ 设置页 `SettingsTabs.xaml:301` | 成立（纯 UX） | `ui/page/settings.rs`（在 `cdn_speeds` 之上加一行汇总，读 `app.rs:3860-3866` 已有的数据） | 小 | 否 | 低。另可吸收 BiliDesk 的坑：报告必须由"手动测速入口"也写（`CdnService.cs:214-221` 记着报告只写在自动路径时用户看到旧结果的实测事故） | **P2** |
| **A10** | **`ServerDefault` 作为一等模式**（"完全不替换 host"） | `CdnOption.cs:29-31`；`CdnService.cs:134-135` | 成立（与读法无关） | `cdn.rs::Mode`（`:236-241`）加第三态 + `mode_selection_input:592-597` / `mode_for_selection:602-607` 两处映射 + 设置页 | 中 | 否 | 低（bili-rs 播放侧已有 `cdn_override=Some("default")` 的临时表达，`video.rs:2365`；这是把它提升为用户可选） | **P2** |
| **A11** | **同档优先 HEVC**（省 37~50% 码率 ⇒ 256KB 模型下省 37~50% 请求数） | `ApiClient.cs:1083-1093`（实测表）+ `CodecRank:3193-3200`（rank 顺序） | **成立且在 256KB 模型下收益放大** | `video.rs::fetch_play_stream:2394-2400` 的 `max_by_key` 第一键从 `starts_with("avc1")` 改为 hev/hvc 优先（照抄 `CodecRank` 的 rank 结构） | 小 | **必须**（Erika/MF 的 hevc 硬解可用性 + 画面正确性） | 中：若 Erika 硬解 hevc 有问题，会从"多搬一倍字节"变成"播不出来" | **P1** |
| **A12** | **EOF 提前自救**（音轨先 EOF 导致假结束 → 同 URL 重建 + 保位置；双保险计数 + 尾部静默区 + 单文件源跳过） | `PlayerWindow.xaml.cs:1939-1971`（判据）、`:1945-1952`（三条收紧） | 成立（纯逻辑层，与限速无关）。**但是否存在于 Erika 待实测** | `window/player.rs` 的 poll 段（`Ended`/`whole_file_cached` 附近，参照 `policy.rs::StreamSide::whole_file_cached` 的处理方式） | 中 | 是（先确认 Erika 有没有这个 bug） | 低 | **P2** |
| **A13** | **候选多样性检测**（替换后与原 URL 相同就只留 1 个 + 诊断告警） | §8.2.5 / §8.5 第 10 条（已有结论，非 BiliDesk 贡献） | 成立 | `playback/mod.rs::url_candidates:741-753` | 小 | 否 | 低 | **P1**（因为 A6 会新增候选，这项必须同批做） |

### 5.1 缓存三方裁决（BiliDesk 10min vs bili-rs 60s+签名 URL vs §8.1 host 级 5min）

**裁决：采纳 §8.1 的 host 级 key，TTL 取 5 分钟；不采纳 BiliDesk 的 10 分钟；BiliDesk 的"候选池指纹"概念本身也只值一半。**

理由：

1. **BiliDesk 的 `PoolKey` 其实也不是签名无关的指纹**。`PoolKey(pool) = string.Join("|", pool)`（`CdnService.cs:341`），而 `pool` 是含签名的完整 URL。B站每次取流的 `deadline`/`upsig` 都变 ⇒ **BiliDesk 的 10 分钟缓存在实践中命中率极低**：起播一次取流 → miss；切清晰度再取流 → 新签名 → 再次 miss。【推断，基于代码】
   → 所以「10 分钟」这个数字在 BiliDesk 里其实是**未被验证的参数**，不能当作"经过实践的 TTL"来抄。文档里那句"起播路径上做一轮测速要几秒…比每次起播都慢几秒划算"（`CdnService.cs:53`）成立，但 BiliDesk 自己并没有真的避免那次测速。
2. **bili-rs 的 60s + 签名 URL 更糟**：60s 后换视频必然 miss，签名字段让"同一视频的自愈重开"也 miss（自愈会换 `retry_sources` 里的 URL，`player.rs:8024-8035`）。
3. **host 级 5min 是三者中唯一真正能命中的**：
   - 跨视频复用（不同视频的签名不同，但 host 相同）；
   - 与 `host_error_score` 的粒度一致（`video.rs:2747-2752`，按 host 计数）；
   - 与 `net_adaptive` 的 `STATS_FRESH_MS = 180s` / `SUPPLY_FRESH_MS = 120s`（`net_adaptive.rs:272,274`）同一量级，5min 不会比自适应层更"陈旧"。
   - **不能像 §8.1 最初设想那样简单地把签名从 key 里删掉**：`CachedCandidates` 的注释明确警告过（`playback/mod.rs:430-433`）——value 里的候选 URL 是从 base 派生的，命中一个**旧签名**的 base 会产出**过期 URL → 换源即 403**。所以正确形态是：**key = `names`（+ 可选 host 集合），value = (采样时刻, 各 host 的分数)，候选 URL 在读取时用当前 base 重新派生**。也就是把"排序缓存"和"URL 缓存"拆开——这正是 BiliDesk 没有做、§8.1 也没有完全说清的一步。
4. **失效触发**要跟着一起搬：BiliDesk 的 `SetCdn → InvalidateCache()`（`SettingsStore.cs:497`）与 bili-rs 的三处 `invalidate_candidates()`（`cdn.rs:400,678,776`）已经对等，host 级化之后**仍然**只在名单/模式变化时失效，采样时刻由 TTL 管。

---

## 6. 「不该抄」清单

| 不该抄 | BiliDesk 的做法（出处） | 在 bili-rs 语境下不该吸收的理由 |
|---|---|---|
| **起播路径上同步测速** | `SelectUrlAsync` 在 `GetPlayUrlAsync` 里被 `await`（`ApiClient.cs:1143`），后者在 `LoadVideoAsync`（`PlayerWindow.xaml.cs:991-992`）里；首播缓存未命中时最坏 **3s**（`CdnService.cs:48` × `Task.WhenAll` 并行） | **明确回答"会不会拖慢起播"：会。** BiliDesk 靠 10 分钟缓存让它通常免费，但如 §5.1 所述那个缓存在实践中经常 miss ⇒ 首播/切档经常付 3s。bili-rs 已经把它放到后台（`playback/mod.rs:549-583`）+ `PREPARE_MAX_WAIT_MS` 兜底（`player.rs:7677` = 2500+2500 = 5s）。**照抄会把这个已解决的问题退回去** |
| **一次派生 9 家镜像** | `BuildCandidateSet`（`CdnService.cs:296-316`） | bili-rs 的候选列表是**交给内核当无缝换 host 候选链**用的，且候选越多 ⇒ 内核轮换越多 ⇒ 256KB 分段请求数越多 ⇒ 与头号嫌疑正相关。bili-rs 的 `MAX_CDN = 3` 是有意义的收敛 |
| **测速时先发起计时** | `ProbeAsync` 的 `Stopwatch.StartNew()` 在 `SendAsync` 之前（`CdnService.cs:356`） | bili-rs 的 `probe_client()` 默认开连接池（`playback/mod.rs:655-660`），握手成本被摊薄，BiliDesk 也开 `PooledConnectionLifetime`（`:76`）——但**两边的分母都含首字节等待**。在 256KB 模型下每段都要握手，这个噪声会被放大。bili-rs 自己的 `cdn_nodes::probe_route` 已经用对了口径（`cdn_nodes.rs:788-796`），应统一过去而不是倒退 |
| **音轨复用时"直接换 host、不验证"** | `SelectSecondaryUrl` 手动分支直接返回，不探测（`CdnService.cs:176-181`） | BiliDesk 的前提是"音轨与视频同 input，用同一家反而更稳"（`:161-162`）。Erika 是**双源独立 open**（`policy.rs::StreamSide` 视频/音频两个诊断槽），音频 403 = 音频源独立失败，不影响视频 —— 但会静音。所以要**省吞吐探测**（A8），不能省存活校验 |
| **播放中完全没有恢复** | `EncounteredError` 只弹遮罩（`PlayerWindow.xaml.cs:463-473`） | 这是 LibVLC 请求模型的产物（一条流一个请求，故障暴露面小）。Erika 的 256KB 分段模型会把"同签名反复 403/失败"放大上千倍，必须保留 L1~L4 |
| **`IsPcdn` 解析失败返回 false（不误杀）** | `CdnService.cs:443` | 语义上对，但 bili-rs 的 `classify_source`（`video.rs:2659-2680`）解析失败时 `host` 为空串 ⇒ 落进 `Official` 档而不是 `Pcdn`，方向相反。这条不必抄，但**要意识到 bili-rs 现有的失败方向与 BiliDesk 不同**（bili-rs 更危险：解析失败被当官方） |
| **把"屏蔽 PCDN"做成用户开关** | `SettingsStore.cs:139` 默认 true，设置页 `SettingsTabs.xaml:283` | bili-rs 的"绝不 PCDN"硬不变量（`video.rs:2644-2654`、`:6772`）比开关更好：不提供"打开 PCDN"这个会害人的选项。**不抄** |
| **10 分钟 TTL 这个具体数字** | `CdnService.cs:57` | 见 §5.1：该数字在 BiliDesk 里未真正被验证（key 含签名 ⇒ 频繁 miss）。采纳 host 级 5min（与 `net_adaptive` 的 120~180s 同一量级） |
| **`probe_url` 把 403 当"可用"** | BiliDesk 无此函数（这是 bili-rs 自己的坑，`video.rs:2607-2612`） | 在 §3.1 存疑的前提下"HEAD 403 但 GET 可用"这个假设不再可靠。**当前它只写诊断不参与选源**（`player.rs:4154`），保持现状即可，但注释该改 |

---

## 7. 明确「有 3 个 BiliDesk 的结论在 256KB 模型下必须重新实测」的清单

> 这里只列**结论本身会因读法改变而可能翻转**的三条。其余（BiliDesk 的免登录矩阵、hevc 码率表、PCDN 双判的必要性、每层兜底的设计原则）在 256KB 模型下**不变**，可直接用。

### ① 「各家同时吞吐差 4 倍以上：2.5~11 MB/s」→ **重测排名幅度，不重测"值得挑"**

- 不变的：候选表存在多家、值得实测挑选（机制层，与读法无关）。
- 会变的：**数字与排名**。BiliDesk 的 2.5~11 MB/s 来自 256KB 窗口 / 3s 截止 / 连续 GET；bili-rs 的 64KB / 2s / 含建连计时得到的是另一个量。**如果 CDN 的限速是"per-connection 冷启动惩罚"或"per-request-size 阈值"，两套口径给出的最优线路可能不同。**
- 实验设计：同一条 URL、同一时刻、同一网络，四个格子（64KB/2s/含建连、64KB/2s/首包后、256KB/3s/含建连、256KB/3s/首包后）各跑一轮，比排名一致性与最大值。若"含建连"口径的排名与"首包后"口径**系统性不同**，A4 就是必须做的。

### ② 「mcdn 一律 403（36/36）」→ **必须重测，且这是 A2 的前置**

- 不变的：换 host 的可行性取决于模板 host，而不是 path/query（这条原理两边一致）。
- 会变的：**边界本身**。BiliDesk 测的是 `*.mcdn.bilivideo.cn`；bili-rs 的代码与单测里是 `*.mcdn.bilivideo.com:4483`（`video.rs:746`）、`*.edge.mountaintoys.cn:4483`（`:752`）、裸 IP `:4483`（`:762`）。而且 bili-rs 探针会 `strip_bw()`（`video.rs:2937`）并清端口（`:2852`），BiliDesk 探针（`CdnService.cs:361`）两者都不做 —— **`strip_bw` 会不会影响 403 的判定，这件事目前无人验证。**
- 实验设计：探针矩阵 ≥4 视频 × {`*.mcdn.bilivideo.cn`, `*.mcdn.bilivideo.com:4483`, `*.edge.mountaintoys.cn:4483`, 裸 IP, `upos-*` 正常镜像} × {9 家替换目标} × {原样 / strip_bw / 清端口}。**在矩阵出结果前，A2 的实现方向只能是"暂按 BiliDesk 结论假定 mcdn 不可换，并加诊断日志"，不能直接删掉 PCDN 兜底替换。**

### ③ 「同档 hevc 省 37~50% 码率」→ **重测解码可行性，但码率结论本身不必重测**

- 不变的：服务端下发的 hevc 流码率就是低 37~50%（这是**服务端数据**，取流即可读，与内核读法无关）。
- 会变的：**收益的兑现方式与净收益**。LibVLC 下省字节 = 少等；256KB 模型下省字节 = **请求数等比例减少**，如果限速确实是"per-request"或"高频 Range"的，这条收益会被放大数倍 —— **但前提是 Erika 能硬解 hevc**。若 Erika 硬解 hevc 有问题（回退软解、或硬件解码器缺失），净收益可能是**负的**（更高 CPU 占用 + 4K 硬解失败）。硬解偏好当前是 `VideoDecodePreference::default()`（`playback/mod.rs:1105`），它不足以回答这个问题。
- 实验设计：(a) 取流对比同一档 avc/hevc 的 `bandwidth` 与请求数比；(b) Erika 下 hevc 硬解 vs 软解的 `est_bps`/CPU/是否掉帧；(c) 两档各播 10 分钟，记录可见停顿次数。

### 附：一条**不在**三条之列但同样重要的"已过期基线"

`piliplus-cdn-playbook.md` §8.0 的「测速在 UI 线程同步调用」「Error 直接换 host」「宿主未设 read_ahead」三行已被代码推翻（§0.2）。**任何基于该文档做后续设计的人，必须先按 §0.2 更新基线**，否则会重复解决已经解决的问题、并漏掉真正剩下的洞（URL TTL / mcdn 模板判定 / Manual 单线路不探测）。

---

## 8. 未查清 / 明确标"未知"的项

| 项 | 状态 |
|---|---|
| BiliDesk 的 `.probes/bd-probe-matrix` 探针源码 | **未知**（在 `.probes/` 下，本次未读）。它是否也 `strip_bw`、是否也清端口，会直接影响 §7-② 的可比性 |
| BiliDesk 是否有任何播放中测速/换线（除 `SelectUrlAsync`） | **未知**：全仓 grep `PlayerWindow.xaml.cs` 只命中 `backups` 的两处 `backups[0]`，判定为"无"。若换线逻辑在别的文件（如 `PlayerService`），结论需修正 |
| bili-rs 的 `probe_one` 在 256KB 上调后与 Erika 实际分段请求的耦合 | **未知**：Erika 是否对同一 host 复用连接（`player.rs:8143-8199` 的注释提到"CDN 单 IP 并发限流惩罚连接"，说明确实存在 per-IP 惩罚），这会影响探测结果对真实播放的代表性 |
| `strip_bw` 是否影响 CDN 对该 URL 的接受 | **未知**，两条文档/代码注释都断言"不在签名白名单、删除不破坏签名"，但"不影响接受"与"不影响鉴权"是两件事 |
| bili-rs 是否命中了 `data.quality` 返回 64 而 `dash.video` 有 id=80 的坑（§1 末行） | **未知**，需实测 |