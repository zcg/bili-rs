# bili-rs 换源 / 重开流 全路径审计（现状盘清）

> 审计对象：**未提交的工作副本**（`git HEAD = 573a29c`，2026-09-13 09:44 +0800；本次审计期间 `src/playback/policy.rs`、`src/window/player.rs` 仍在被其他代理编辑）。
> 快照时间：**2026-09-14 11:56 +0800**。所有行号以该快照为准，若文件再变会漂。
>
> | 文件 | 大小 | mtime | SHA256(前16) |
> |---|---|---|---|
> | `src/playback/policy.rs` | 40,332 B | 11:50:06 | `9A7830B7B9B261DB` |
> | `src/window/player.rs` | 546,379 B | 11:55:27 | `FDD75D004987DCCC` |
> | `src/playback/mod.rs` | 45,085 B | 10:44:01 | `7CE15C41D1156160` |
> | `src/api/video.rs` | 95,339 B | 09-13 09:59 | `F527AA034D5065DF` |
> | `src/api/cdn.rs` | 9,426 B | 09-13 | `8918E5F718A9099E` |
> | 内核 `D:/Projects/Erika/crates/erika/src/source.rs` | — | — | 本次按当前工作副本读取 |
>
> 标注约定：**【代码事实】**= 直接从当前源码读出；**【日志事实】**= 从真实日志统计；**【推断】**= 由前两者推出的判断，未直接观测。
>
> 参考（不重复其结论）：`docs/research/playback-starvation-rootcause.md`（卡顿/自动暂停/横条根因）、`research_report_cdn_switch_vs_piliplus.md`（256KB Range = "下载器"访问模型）。

---

## 0. 一句话结论

当前代码里**能让内核"新开连接 / 重开流"的路径共 11 条**（内核 1 条 + 客户端策略 5 条 + 宿主自愈/切换 4 条 + 1 条未接线的死路径）。
但在 38 分钟真实日志里，**真正跑起来的只有 2 条**：`Error → self-heal 三跳换源重开`（4 轮）与 `自愈链耗尽 → 30s 节流重拉 play_url`（2 次）。
客户端策略中枢 `decide()` 在 224 个可解析样本中输出 **223 次 `Hold` + 1 次 `NotifySlow`，`SwitchHost` / `Downshift` / `Upshift` / `ReopenFrozen` 全部为 0**——其中 `SwitchHost` 的判据（视频停滞 ≥9s 且音频停滞 <2s）在 190 次"视频确实停滞 ≥9s"的机会里 **命中 0 次**，属于结构性不可达；`Downshift`/`Upshift` 则因 `auto_quality=false` 结构性关闭。

---

## 1. 全路径清单（会新开连接 / 重开流 / 换 host）

| # | 路径 | 触发条件（确切阈值） | 代码位置 | 代价 | 冷却 | 日志实测 |
|---|---|---|---|---|---|---|
| A | **内核自发换 host** | 候选 ≥2 且（① 死连：`now-last_byte > 6000ms` 且 `now-last_read_call < 6000ms`；② 慢速：`1000 < est_bps < 25000` B/s；③ 宿主强制请求） | Erika `source.rs:1745/1748/1750`、`1962-1985` | 零缓存丢失（只换 URI）；**作废在飞预取段并按新 host 重发**（那批已下载字节浪费）；用户不可见 | 自发 4s / 强制 2s（`1752`/`1756`） | **不可观测**（见 §7） |
| B | **`Action::SwitchHost`** | `candidate_count>=2` ∧ `since_open>=10s` ∧ `video.stalled>=9s` ∧ `audio.stalled<2s` ∧ 视频缓冲<4s ∧ 距上次换 host ≥10s | 判定 `policy.rs:369-376`（常量 `:50/74/76/81/84`）；执行 `player.rs:5342-5361` | 同 A（零缓存丢失）；额外给旧 host 记失败分（`video.rs:1534`）→ 影响下次开播排序 | 10s（策略）+2s（内核） | **0 次** |
| C | **`Error` → self-heal 换源重开** | 内核 `state==Error`；`retry_index` 前移到下一候选（跳过 `opened_url` 同源） | `player.rs:4546-4650`（log 见 `4593`）；候选链构造 `3821-3845` | **整流重开**：丢全部缓冲、时钟归零；靠 `last_good_pos_ms` 续播（实测每轮 **11~12s** 才重新出画） | 无（每次 Error 一次，直到链耗尽） | **4 轮 / 8 次开流** |
| D | **自愈链耗尽 → 重拉 `play_url`** | `heal_exhausted` ∧ `Error` ∧ 距上次 ≥30s（`HEAL_RELOAD_INTERVAL_MS=30_000`） | `player.rs:3620-3680`（常量 `:79`；日志 `:3633/3635`；提示 `:3631/3644-3646`） | 一次 `play_url` 往返（后台线程，~200ms）；**拿到的是同一批 host 的新签名**；挂提示条 | 30s | **2 次**（09:33:19、09:34:03 附近） |
| E | **预载期停滞自愈** | 未点播 ∧ `Ready` ∧ 字节停涨 ≥12s ∧ `in_flight>0` ∧ `diag_trusted` | `player.rs:4680-4749`（`:4698-4703`） | 同 C（整流重开） | 15s | **0 次**（无 `[preload-heal]` 行） |
| F | **`Action::ReopenFrozen`** | `frozen_ticks>=40`（20s，500ms/tick）∧ `supply<8KB/s` ∧ 距上次重开 ≥120s | 判定 `policy.rs:351-355`（常量 `:44/64/86`）；执行 `player.rs:5408+` | 最昂贵：整流重开 + `pause_rendering`/`resume_rendering`；用户可见 10s 级停顿 | 120s | **0 次**（`frozen` 峰值仅 2/40） |
| G | **`Action::Downshift` / `Upshift`** | 需 `auto_quality=true`（用户选「自动」）；降档：饥饿 6 tick + 距上次降档 ≥60s + 距升档 ≥20s；升档：充裕 60 tick + 距降档 ≥120s + 距升档 ≥120s | 判定 `policy.rs:381-406`（常量 `:39/41/52/57/59/62`，`is_starving:208`，`is_healthy:219`）；执行 `player.rs:5363/5390` | **全量重开**（`set_qn` → `play_stream_for_qn` → `open_dash`）：丢缓冲 + seek 回位 | 60s / 120s / 120s / 20s | **0 次**，且 `playback_pref.json=80`（固定 1080P）→ `auto_quality=false`，**结构性关闭** |
| H | **手动画质切换** | 用户点画质菜单（qn 变化） | `player.rs:2475-2557` | 同 G（重开 + 续播 seek） | 无 | **0 次**（无 `[switch]` 行） |
| I | **分P 切换** | 用户切分P（cid 变化） | `player.rs:2560-2618` | 同 G | 无 | **0 次** |
| J | **URL deadline 到期重拉** | `deadline - now <= 120s` | `playback/url_ttl.rs:98/133`；**无任何非测试调用者**（模块头 `:26-49` 自述；`player.rs:3809-3817` 只写不读） | （若接线：重拉 + 重开 + seek） | — | **未接线 = 死代码** |
| K | `NotifySlow` | `is_starving` ∧ `!notice_active`；清除需 `recovered_ticks>=10`（5s） | 判定 `policy.rs:410-417`；执行 `player.rs:5477-5494`；文案 `:5489-5491` | 不新建连接，只挂浮层 | 显示一次 | **1 次**（09:33:20） |
| L | `start-gate`（非连接，但属"等待"路径） | 换源/重开后视频窗口 < 1 秒码率字节数（下限 128KB） | `player.rs:4790-4824`（门槛 `:4804`，兜底 `GATE_FALLBACK_MS=2_500` `:4805`） | 黑屏等待，`buffering=true` | 每次 reopen | **7 次**，其中 5 次等满兜底，随后 `[play] 距open提交=10774/10958/12347/12880ms` |

补充事实：

- **【代码事实】** C/D/E 之外，`maybe_open` 本身还有两条重开闸门：`player_in_error`（`player.rs:3598`）与 `opening || open_in_flight` 防双开（`player.rs:3784`）。
- **【代码事实】** 内核候选是**环形轮换** `next = (active_idx+1) % len`（Erika `source.rs:1982`），不按分数重排 → 3 个候选时每 3 次换 host 回到原点，**没有任何"坏 host 剔除 / 熔断"**。
- **【代码事实】** 失败分只在**开播时**参与排序（`player.rs:3840-3844`、`video.rs:1189-1191`），会话中途对内核轮换顺序无影响。

### 阈值阶梯（是否存在冲突）

| 层级 | 时间阈值 | 位置 |
|---|---|---|
| 内核慢速换 host | `est_bps < 25KB/s`（不等"死"） | Erika `1750` |
| 内核死连换 host | 6s 无字节 | Erika `1745` |
| 客户端换 host | 视频停滞 9s | `policy.rs:74` |
| 缓冲爬坡宽限 | 10s | `policy.rs:84` |
| 预载期停滞自愈 | 12s | `player.rs:4699` |
| 位置冻结重开 | 20s（40 tick） | `policy.rs:44` |
| 换 host 冷却 | 10s（策略）/ 2s（内核强制）/ 4s（内核自发） | `policy.rs:50`、Erika `1752/1756` |
| Erika `Error` 上报 | ~60s body 超时（注释自述） | `policy.rs:347-349` |

**【推断】** 分级（6s 内核 → 9s 客户端 → 20s 重开）在设计上确实"错开"了，但**客户端那一级在实测中一次都没成立**（见 §4），所以实际分级退化成"内核 6s 自己转圈 + 15~30s 后 Erika 报 Error 走自愈重开"，即客户端策略那一段完全是空转。

---

## 2. 候选源是怎么构造出来的（完整链路）

### 2.1 第一层：`play_url` 响应 → 主源 / 备用（`src/api/video.rs`）

1. 候选 = `base_url` + 全部 `backup_url`，剔除 TF 直链 `/v1/resource/`（`1136-1144`）→ 去重 → `truncate(4)`（`1151-1153`）。
2. 选流：`max_by_key((codecs.starts_with("avc1") && id<=actual_qn, avc1, id))`（`1157-1163`）。
3. 排序键：**`(SourceClass, host_error_score(url), rank)`**（`1189-1191`）——失败分先于 base/backup 序号，注释自述这是为了修"熔断后仍选中同一死 host"。
4. 主源 = `finish_video_url_with(primary_raw, mirror_override)`（`1202`，实现 `1649-1664`）。
5. 备用 = `ranked[1]` 原样 `strip_bw`（`1220-1223`）→ 成为自愈第二跳，也是**内核候选里唯一的异源**。
6. 镜像熔断（会话级）：所选镜像 host 失败分 ≥3 → 本视频改走官方选路（`1110-1128`）。
7. 音频：`pick_audio_url`（`1737+`）只避 PCDN、**不换 host**；TF 直链走官方代理 `proxy-tf-all-ws`（`1386/1389-1399`）。
8. 尾部兜底：TF-only 或候选全被剔除 → 取首条 `base_url` 走 `finish_video_url`（`1234-1238`）。

### 2.2 PCDN/MCDN 排除（有，且在两层都做）

- `classify_source`（`1418-1439`）分 `Mirror > Official > Pcdn`，Pcdn 但**不丢弃**，只排最后。
- `is_pcdn_host`（`1472-1497`）：`mcdn` / `.edge.` / `p2p` / 厂商后缀 `.szbdyd.com`、`.mountaintoys.cn`、`.nexusedgeio.com`、`.ahdohpiechei.com`（`1444-1449`）/ 伪装 mirror 的 `upos-sz-mirror14b`（`1452`）/ `upos-*` 首段含 `302` / **裸 IP host** / **非 80/443 端口** / `os=mcdn` 参数。
- 若主源仍落在 Pcdn → 强制替换兜底镜像 `PCDN_FALLBACK_MIRROR = upos-sz-mirrorali.bilivideo.com`（`1381`、`1193-1201`、`1660-1661`）。
- 音频同理：`finish_audio_url`（`1679-1688`）只在命中 PCDN 时替换 host。

### 2.3 第二层：交给内核的多 host 候选（`src/playback/mod.rs`）

- 入口 `open_streams`（`538-618`，`open_dash` 见 `470-472`）：`build_cdn_candidates(primary, cdn::current_names())`，视频/音频各一份，`.with_video_candidates/.with_audio_candidates`（`567-568`）。
- `build_cdn_candidates`（`312-378`）：
  - 每个 CDN 名 → `cdn_candidate_url`（`video.rs:1669-1675`）→ `replace_mirror_host`（`video.rs:1603-1619`，仅 `/upgcxcode/` 可替换，清非标端口、去 `bw=`）；
  - 去重（`316-323`）→ **1 个候选不测速直接返回**（`328-330`）；
  - ≥2 候选：并行测速 + 历史失败分加权排序；
  - 结果缓存 `CANDIDATE_CACHE`（`191-195`），key = `names|完整base`（`332`），TTL **60s**（`182`），命中即复用（`333-341`），插入前淘汰过期（`371-376`）。
- **默认配置**：`cdn.rs::load_names`（`76-101`）——无文件 / 空 / 非法 → `["default"]`（`:100`）；`default`/`backup` 的 `host` 为空串（`36-37`），即**不替换 host**。上限 `MAX_CDN = 3`（`:74`），读盘与写盘都 `take(MAX_CDN)`（`:88`、`:135`），空列表退化为 `["default"]`（`:138-140`）。
- **排序依据**：`score = 0.6 × (speed/max_speed) + 0.4 × 1/(1+host_error_score)`（`345-363`）；测速全 0 时退化为纯历史序（`355-359`）。**没有"上次实测吞吐"跨会话记忆**，只有失败分（进程内、`HASH` 表、封顶 256 host、满表清空 `video.rs:1531-1552`）。
- **日志实测**：4 次开播的 `[open-begin]` 全部是「候选 v=3 a=3」，构建耗时 **185~254ms**（`[1789349498444]`/`9556820`/`9590636`/`9600020`/`9606740`/`9643750`/`1789350121950`/`1789350167087`）。当时生效的 `cdn.json` 首项**不是** `default`（由 D 路径打出的"（镜像临时降级）"行反推，`player.rs:3631`）。

### 2.4 关键缺陷：「临时改用官方源」是名义降级

**【代码事实】** 重拉走 `play_stream_for_qn_with_cdn(..., Some("default"))`（`player.rs:3649-3653`）→ `fetch_play_stream` 里 `active_cdn = "default"` → `mirror_override = None`（`video.rs:1124-1128`）→ 主源落回 `finish_video_url_with(raw, None)`，而该函数在 `mirror_host=None` 时会**回落到 `cdn::current()`**（用户镜像，`video.rs:1656-1659`）→ 结果**仍然重写成用户镜像 host**。
**【日志事实】** 印证：09:31:37 与 09:33:19 两次拉流的 `[play_url] 主源` 都是 `upos-sz-mirror08c.bilivideo.com`（host 完全相同，只有签名/deadline 变），备用两次都是 `cn-sccd-ct-02-08.bilivideo.com`。
即：**"改用官方源播放"这句提示与它声称的行为不一致**，重拉拿到的是同一批 host。

---

## 3. 测速（probe）现状

| 问题 | 答案 | 位置 |
|---|---|---|
| 何时触发 | 仅 `build_cdn_candidates` 且候选 ≥2 且 60s 缓存未命中；另有 `warm_cdn` 在详情就绪时后台预热同函数 | `mod.rs:328-343`、`player.rs:2443-2469` |
| 缓存 | `CANDIDATE_CACHE`，TTL 60s，key = `names\|完整签名 base`（每次重拉 play_url 都是新 key） | `mod.rs:182/191/332-341/371-376` |
| 怎么测 | `GET + Range: bytes=0-65535`，`resp.take(64KB)`，客户端超时 **2s**；状态码 206 或 200+已知 `Content-Length` 才计分，其余记 0 | `mod.rs:236-281`（`PROBE_BYTES=64KB` `:240`） |
| 并发 | 每候选一个 OS 线程（`std::thread::scope`），≤3 并发 | `mod.rs:284-299` |
| 在哪个线程 | **UI 线程同步**（`open_streams` 由 `maybe_open` → `update` 内调用）；`probe_client()` 进程级复用 Client（避免每候选新建 runtime） | `mod.rs:197-221`、`player.rs:3515` |
| 阻塞多久 | **日志实测 185~254ms**（3 候选、缓存未命中）；缓存命中 <1ms（`open-begin` 打点即为此设） | `[perf][CLIENT][open-begin]` 8 条 |
| 结果怎么用 | 只用于**本次排序**（写进候选表），不写回配置、不跨会话 | `mod.rs:360-377` |

**【代码事实】** 设置页另有一套**串行**整片下载测速（最多 3MB/流，`video.rs:1990-2088`、`app.rs:3333-3342`），与播放路径无关，仅供 UI 展示。

---

## 4. 真实日志统计

**数据源**：`C:\Users\zcg\AppData\Local\Temp\bili-rs-diag.log`（611,357 B / 3,166 行，mtime 2026-09-14 09:59:05，覆盖 `1789348847476`→`1789351145193` = 09:20:47→09:59:05，约 38 分钟）；内核侧 `%TEMP%\bili-rs-stderr.log`（88,027 B）；配置 `%LOCALAPPDATA%\bili-rs\`。
**方法**：全部用 `Select-String -Pattern` + `[regex]::Match` 精确解析（命令见 §8），未做任何估算。

### 4.1 `[policy]` 动作分布（225 行，224 个可解析样本）

| 动作 | 次数 |
|---|---|
| `Hold` | **223** |
| `NotifySlow { clear: false }` | **1** |
| `SwitchHost` | **0** |
| `Downshift` | **0** |
| `Upshift` | **0** |
| `ReopenFrozen` | **0** |

> 说明：`Hold` 每 10 tick（5s）打一条心跳，非 Hold 动作立即打印（`player.rs:5335-5338`），所以"0 次"= 真的没触发。
> 其中 **188 条**是 09:43:21 之后的暂停期噪声（`state=Paused`、`vstall=945s`），有效信号集中在 09:31:38–09:43:20。

**判据命中率（224 样本）**

| 条件 | 命中样本数 |
|---|---|
| `vstall >= 9s` | **190** |
| `vstall >= 9s` **且** `astal < 2s`（SwitchHost 的双流对照） | **0** |
| `buf < 2s` | 12 |
| `buf < 2s` 且 `ratio < 0.6`（is_starving 两条件） | 5 |
| `frozen > 0` | 2（最大 **2**，阈值 40） |

### 4.2 `[net]` / `[slot]` 实测取值

- `[net]` 558 行（约 2s 一条）：**视频 speed 均值 32.3 KB/s，最大 485 KB/s；0 KB/s 占 442/557 = 79.4%；<50 KB/s 占 463/557 = 83%**。音频 0 KB/s 占 444/557。
- 视频 `cache=`（demux 窗字节）**均值 0.82 MB、最大 0.9 MB**（会话 A）——即卡顿全程窗口只有 **0.25~0.9 MB**（`[slot] V: cs=40300008 ce=40562152` = 262,144 B），而策略读到的 `buf` 却有 **11.9~12.1s**（窗口字节 ÷ 3Mbps 档需求）。
- `[slot]` 557 行：`pref`（在飞预取段）分布 `0:7 / 1:2 / 2:510 / 3:38`；`dl` 在会话 A 的每次开流后都从 0 重计（`932158B`、`996830B`…）。

### 4.3 关键事件计数

| 行/事件 | 次数 | 内容 |
|---|---|---|
| `[play_url]` | 12 | 4 批 × 3 行。每批都打"base_url 为 PCDN/MCDN 节点 → 主源改用官方 backup 直链"；**主源 4 次全是 `upos-sz-mirror08c`**；备用依次 `cn-sccd-ct-02-08` / `cn-sccd-ct-02-08` / `upos-sz-mirrorcos` / `upos-sz-mirrorbd` |
| `[open]` | 19 | 8 次 `open OK`、7 组候选登记（备用源 + 兜底镜像）、1 次镜像降级重拉 |
| `[open-begin]/[open-done]` | 8 / 8 | 每次"候选 v=3 a=3"，提交耗时 185~255ms |
| `[self-heal]` | 11 | 4 × "open 失败（state=Error），换源重试 #1/#2"；4 × "所有候选源均已失败，停止重试"；3 × "换源 Ready → 续播 @155.0/198.7/220.3/223.4s" |
| `[preload-heal]` | 0 | 预载期停滞自愈从未触发 |
| `[switch]` / `[abr]` / `[cdn]` | 0 / 0 / 0 | 无手动切画质、无自动模式、无 CDN 配置变更日志 |
| `[start-gate]` | 7 | 全部为"窗口 0.25MB <1MB → 等待自然预读，8s 兜底放行"。⚠️ 文案里的 `1MB`/`8s` 都是**旧构建的硬编码**：当前代码已改为打印真实门槛并写 `GATE_FALLBACK_MS=2_500`（`player.rs:4804-4821`），所以**日志数字与当前代码不一致**，排查时不要照抄 |
| `[perf][CLIENT][play] ok=false` | 1 | 09:34:07.409，距 open 提交 3880ms |
| `[dragtip]` / `[seek]` / `[first-frame]` | 10 / 9 / 8 | — |
| `[KERNEL][state]` | 29 | 见 §4.4 |
| 内核 `bg_open_start` / `playback_fatal` / `teardown` | 8 / 8 / 8 | fatal 原因：**5 × `av_read_frame: I/O error (-5)`，3 × `avcodec_send_packet: Invalid data (-1094995529)`** |

### 4.4 "卡住"发生时刻的前后 30 秒（会话 A，逐秒还原）

三次"卡住"结构完全一致，以 **09:32:35–09:33:00** 为例：

```
09:32:33.7  [perf] t=196.8 [net] V speed=0 cache=4.3MB pref=1   ← 视频 0 字节
09:32:36.6  KERNEL Playing→Error pos=198.80                      ← 内核报错
09:32:36.8  [open-effect] 放行 → open  (open-begin 候选 v=3, 206ms)
09:32:36.6  [self-heal] open 失败（state=Error），换源重试 #1（点播）
09:32:37.3  KERNEL Error→Opening ; 09:32:39.4 Opening→Ready pos=0      ← 换源后 ready
09:32:39.4  [start-gate] 窗口 0.25MB <1MB → 等待自然预读，8s 兜底放行   ← 文案里的 1MB/8s 均为旧构建的硬编码
09:32:47.6  [seek] 目标=198.68 当前=198.68 ; [play] ok=true 距open提交=10958ms   ← 11.0s 后才续播
09:32:48.2  KERNEL Ready→Playing pos=199.13
09:33:10.4  KERNEL Playing→Error pos=220.87                      ← 21.7s 后再次死
09:33:10.6  换源重试 #2 → 09:33:12.2 Ready → 09:33:16.3 Ready→Error（**4s 就死**）
09:33:16.3  [self-heal] 所有候选源均已失败，停止重试
09:33:19.7  [open] 自愈链耗尽 → 按 default 重拉 play_url（镜像临时降级）  ← 提示条挂上
09:33:20.0  [open-effect] 放行 → open ; 09:33:20.2 [policy] 显示网络较慢提示
09:33:20.2  [self-heal] 换源 Ready → 续播 @220.3s（补 play）      ← 续播分支**不清提示条**（§5）
09:33:26.5  KERNEL Playing→Error pos=223.48（只播了 6.3s）
09:33:29.3  start-gate → 09:33:37.3 [play] ok=true 距open提交=10774ms（等了 10.8s）
09:34:03.5  KERNEL Playing→Error pos=248.93 → 09:34:06.3 短暂 Playing
09:34:07.4  [play] ok=false ; 09:34:07.8 Error + "所有候选源均已失败"
09:34:08.8  [player-window] cleanup（用户放弃、关窗）
```

**【推断】** 用户感知的"一卡一顿"= 上表里 **Playing 段被 11~12s 的 Error→换源→start-gate→seek 周期反复打断**；"弹提示条后长时间卡住"= 09:33:19/20 两条提示（"所选镜像多次失败…" + "网络较慢…"）挂上后，**播放并未恢复正常**，下一轮 09:33:26 又 Error，直到 09:34:08 关窗。

### 4.5 "自动暂停"

**【代码事实】** `open_settled` 的 `Opening` 分支会把 `is_playing` 置 false 并置 `buffering=true`（`player.rs:3946-3966`），换源/换档的 open 是异步的，100ms 收尾时几乎必然仍在 `Opening` → 表现为"自己暂停/转圈"。
**【日志事实】** 09:42:53.512 `Playing→Paused pos=3.54`，0.5s 后 `Paused→Playing`（同一次换源收尾）；09:43:15.838 的 `Playing→Paused pos=25.05` 后紧跟 09:43:16 `[route] Home`，**那一次是用户离开播放页导致的**，之后 16 分钟 `state=Paused` 属预期（非 bug）。

### 4.6 host 使用统计

| 层 | 实际使用 |
|---|---|
| `[play_url]` 主源 | `upos-sz-mirror08c.bilivideo.com` × 4/4 |
| `[play_url]` 备用 | `cn-sccd-ct-02-08` ×2、`upos-sz-mirrorcos`、`upos-sz-mirrorbd` |
| 内核实际开流 host（`bg_open_start`，共 8 次） | video：`mirror08c` → `cn-sccd-ct-02-08` → `upos-sz-mirrorali`（→ 重拉 → `mirror08c` → `cn-sccd-ct-02-08` → `upos-sz-mirrorali`）；audio：`upos-sz-mirrorcoso1`（多数）/ `upos-sz-estgcos` / `upos-sz-mirrorhwo1` |
| 配置 | 审计时 `cdn.json = ["default","cos"]`（17B, 11:35 写入，**在日志之后**）；日志时段的首项非 `default`；同日备份 `cdn.json.bak-20260914-hw08c = ["hw08c","hw","hw08h"]`（与 `open-begin` 的 v=3 一致） |

---

## 5. 哪些路径其实是无效劳动

### 5.1 高频触发但没解决问题

1. **`SwitchHost`（结构性空转）**：190/190 次"视频停滞 ≥9s"里，`astal<2s` 命中 **0** 次。【推断】视频与音频走同一 CDN 家族、同一网络，一起死；"双流对照"只在"音频恰好走了另一条 host"时才成立——实测音频 host（`mirrorcoso1`）与视频 host（`mirror08c`）确实不同，但**停滞时刻两条一起归零**（`vstall=18s astal=18s`、`vstall=26s astal=23s`）。
2. **自愈三跳 = 同一资源的三种拼法**：`retry_sources` 只有 3 条（主源/备用/兜底镜像，`player.rs:3821-3845`），日志里第二跳 `cn-sccd-ct-02-08` 也是 0 字节、第三跳 `upos-sz-mirrorali` 4s 就 Error；链耗尽后 **30s 节流重拉 play_url 拿回同一批 host（只有签名变新）**——`[play_url] 主源: upos-sz-mirror08c` 前后完全一致。
3. **"所选镜像多次失败，本视频已临时改用官方源播放"**：文案与实际不符（§2.4，仍写回用户镜像 host）。
4. **`NotifySlow` 文案给了做不到的建议**：提示写"可降低画质或更换 CDN 镜像"（`player.rs:5489-5491`），但 `auto_qn=false` 时降档路径整条关闭，更换镜像要重开窗。

### 5.2 代价极高但触发条件过松 / 过紧

| 路径 | 判断 | 依据 |
|---|---|---|
| C（self-heal 重开） | **触发过松**：`state==Error` 即无条件换源重开，**没有次数上限/没有退避/没有区分"数据损坏"与"host 死"** | 8 次 fatal 里 **3 次是 `avcodec_send_packet: Invalid data`（解码/数据完整性）**——换 host 对此类错误无效，但照样触发整条链 |
| F（20s 重开） | **触发过紧（几乎不可能）**：要求位置冻结 20s **且** 供给 <8KB/s **且** 距上次重开 ≥120s；实测 `frozen` 峰值 2/40，且位置冻结时通常先等到 `Error` 走 C | `policy.rs:44/86`、日志 |
| G（升降档） | **结构性关闭**：`auto_quality=false`（`playback_pref.json=80`）→ 整段代码在本会话从未参与 | `policy.rs:385/395`、`player.rs:5147` |
| L（start-gate） | **代价被低估**：兜底 2.5s，但实测每轮 reopen 后 `[play] 距open提交` 10.8~12.9s（换源 open + gate + seek 叠加），且日志文案写死的"8s"会误导排查 | `player.rs:4805/4817`、7 条 `[start-gate]` |

### 5.3 从未被触发过（死代码 / 死路径）

- `Action::ReopenFrozen`（0 次）
- `Action::Downshift` / `Action::Upshift`（0 次，且被 `auto_quality` 结构性关闭）
- `Action::SwitchHost`（0 次，判据不可达）
- `预载期停滞自愈 [preload-heal]`（0 次）
- `playback::url_ttl::needs_refresh` / `deadline_ms_expiring`：**无任何非测试调用者**；仅 `earliest_deadline_ms` 被写进 `play_url_deadline_ms`，而该字段**只写不读**（`player.rs:3809-3817`、`url_ttl.rs:26-49`）
- 镜像熔断 `mirror_dead >= 3` 分支（日志无对应行）
- `cdn::select_multi` 之外的历史兼容读分支（旧单行格式，`cdn.rs:94-98`）

### 5.4 阈值冲突 / 重叠

- **内核 6s/25KB/s 与客户端 9s**：分级本意成立，但客户端那级 0 命中 → 实际只有内核在换，而内核是**环形轮换**且**不记失败分**，等于每 4s 可以在 3 个候选里转一圈。
- **`buf` 口径冲突（最要命）**：策略读 `window_bytes = demux_cache_end - cache_start`（整窗字节，`player.rs:5228`），实测卡顿时窗口 0.25~0.9MB 而读数 `buf=11.9s`；在 `is_starving` 里"缓冲<2s"这一条因此很少成立（224 样本里只有 12 次），降档/提示整体被压制。
- **`RAMP_GRACE_SEC=10s` 与 `start-gate` 兜底 2.5s**：换源后 10s 内策略完全不动作，而 `Error→Ready` 通常 2s、start-gate 再等 2.5~8s——策略的"宽限期"大部分被 start-gate 和 seek 消耗掉。
- **`SwitchHost` 冷却 10s vs 内核自发 4s**：内核可在客户端冷却期内多次换 host，客户端失败分只记在**当前 `opened_url`**（`player.rs:5369-5377`），可能给"刚换上的健康 host"记分。

---

## 6. Top 5：最该砍掉 / 最该改的

1. **重写 `SwitchHost` 判据（否则它是纯装饰）**。双流对照在实测 0/190 命中。改为单流判据：`视频缓冲 <4s ∧ 供给 < 0.5×需求 ∧ 距上次换 host ≥10s ∧ candidate_count≥2`，并把内核的 `active_idx / host_epoch / active_host` 打进 `[net]` 或 `[slot]`（当前 `player.rs` 完全不消费这三个字段，`host_epoch` 全仓 0 引用）——**不修可观测性，任何换 host 策略都无法验证**。
2. **修 `buffer_sec` 口径**：改用"播放位置之后的 demux 窗剩余字节 / 实测码率"，而不是整窗字节。这是 §5.4 里降档/饥饿/提示全部失效的共同根因；修完再谈阈值。
3. **给自愈链去重 + 退避 + 分类**：① 3 跳里前 2 跳常常同 host（日志里第 2 跳 `cn-sccd` 与第 1 跳同为"同一批 API 候选"），应改为"同 host 重试 1 次 → 直接请内核换 host → 再重拉 play_url"；② 对 `avcodec Invalid data` 这类**数据损坏型 fatal**（实测占 3/8）不应触发换源重开，而应 seek 重开或原地重传；③ 每次 Error 的链长与频次要有退避上限（现在 20s 内可以重开 3 次）。
4. **砍掉/改写「30s 节流重拉 play_url = 换一批源」的语义，并修"名义降级"**：重拉只换签名不换 host（日志已证），且 `finish_video_url_with` 在 `mirror_host=None` 时回落 `cdn::current()`，导致"改用官方源"仍是镜像。要么让 `Some("default")` 真正禁用镜像重写（把 `cdn::current()` 回落条件收紧），要么把这条路径整体删掉、把预算给"真正的第二 host"。
5. **收拾"等待与提示"**：① `start-gate` 兜底 2.5s（`player.rs:4805`），但日志文案长期写"8s / <1MB"、实测每轮 10~13s 才出画——门槛、文案、以及"它被算进重开代价"三件事都要改；② `switch_notice` 没有自动消失计时器，`[self-heal] 换源 Ready → 续播` 分支（`player.rs:4836-4840`）不清它——这正是用户反馈的"提示一小段文字后卡住"；③ `NotifySlow` 文案不要再建议"降低画质"（`auto_qn=false` 时该路径关闭）。

---

## 7. 本审计无法测量的部分（诚实记录）

1. **内核自发换 host 次数不可观测**：`mhost_switch` / `http_prefetch_abandoned_after_host_switch` 走 `http_trace_log`（Erika `source.rs:3901-3909`），需要 `ERIKA_HTTP_TRACE=1` + `ERIKA_HTTP_TRACE_FILE`；本次运行未开，`%TEMP%` 下没有 `erika_http_trace.jsonl`。**内核到底换了几次 host，本报告给不出数字。**
2. `%TEMP%\bili-rs-stderr.log` 里 225 处 "timeout" 命中全部是 `player_frame_output` 的 `timeoutMs:2000`，**没有任何 HTTP 403/超时记录**，所以"是否 403"无法从日志证实。
3. 会话 B/C 视频（`cid 42/65`、`98/85`）的 `play_url` 只有 host 与 cid 片段，未能确认其 `deadline` 是否触发过过期（该链路未接线，理论上不会）。
4. `cdn.json` 在日志之后（11:35）被改过，**日志时段的精确 CDN 列表无法从文件恢复**，只能由 `[open-begin] v=3` + "镜像临时降级"日志 + 同名备份反推。

---

## 8. 复现统计的命令

```powershell
$p="C:\Users\zcg\AppData\Local\Temp\bili-rs-diag.log"

# 1) policy 动作分布 + 判据命中率
$rx=[regex]'\[policy\] ratio=([\d\.]+) buf=([\d\.]+)s vstall=(\d+)s astal=(\d+)s frozen=(\d+) -> (.+)$'
$rows=@(); foreach($l in Get-Content $p){ $m=$rx.Match($l); if($m.Success){ $rows+=[pscustomobject]@{
  ratio=[double]$m.Groups[1].Value; buf=[double]$m.Groups[2].Value; vs=[int]$m.Groups[3].Value
  as=[int]$m.Groups[4].Value; fr=[int]$m.Groups[5].Value; act=$m.Groups[6].Value.Trim()} } }
$rows | Group-Object act | Sort-Object Count -Descending
($rows|Where-Object {$_.vs -ge 9}).Count                          # 190
($rows|Where-Object {$_.vs -ge 9 -and $_.as -lt 2}).Count         # 0   ← SwitchHost 判据
($rows|Where-Object {$_.buf -lt 2}).Count                         # 12
($rows|Where-Object {$_.buf -lt 2 -and $_.ratio -lt 0.6}).Count   # 5
($rows|Measure-Object fr -Maximum).Maximum                        # 2

# 2) net 取值
$vs=Select-String -Path $p -Pattern '\[net\] V: speed=(\d+)KB/s' | %{ [int]$_.Matches[0].Groups[1].Value }
"count=$($vs.Count) avg=$(($vs|Measure-Object -Average).Average) zero=$(($vs|Where-Object {$_ -eq 0}).Count)"
Select-String -Path $p -Pattern '\[slot\] V: .* cs=(\d+) ce=(\d+)' | %{ $_.Matches[0].Groups } | Select-Object -First 3

# 3) 关键事件计数
'play_url','open\]','self-heal','switch\]','abr\]','cdn\]','start-gate','preload-heal' |
  %{ "{0,-14} {1}" -f $_, (Select-String -Path $p -Pattern "\[$_").Count }

# 4) 内核侧
$s="$env:TEMP\bili-rs-stderr.log"
Get-Content $s | ? {$_ -match '"event":"bg_open_start"'} | %{ $o=$_|ConvertFrom-Json; "epoch=$($o.epoch) video=$(([uri]$o.uri).Host) audio=$(([uri]$o.audio).Host)" }
Get-Content $s | ? {$_ -match '"event":"playback_fatal"'} | %{ ($_|ConvertFrom-Json).reason } | Group-Object
```

**只写文档，未修改任何源码。**
