# CDN 源切换能否全程无感 —— bili-rs/Erika 与 PiliPlus/mpv 对照研究

## 执行摘要

对两个代码库的完整核查给出了一个反直觉的结论：bili-rs 的"无感换源"机制本身**在技术上已经成立**（2026-09-02 的 P0 内核改造 K1~K4 与 P1 策略中枢 C1~C4 全部落地），但它解决的是"源已经死了之后怎么换"的问题；而 PiliPlus 之所以流畅，是因为它**在源这一侧几乎不给 CDN 制造可被限速的行为特征**——mpv 对每条流只发一个 HTTP GET 顺序读到尾，一个两小时视频也就两三个请求，而 Erika 每 256KB 就发起一个独立 Range 请求并 spawn 一个线程，一小时的 1080P 视频会产生约五千个请求、三路并发连接。两者对 CDN 而言一个是"一个观众在看视频"，另一个是"一个下载器在扒文件"。

具体到三个问题：换 host 这一类切换**可以做到用户无感知**，且改造后已基本具备条件；换画质与整流重开在现有 `open()` 语义下**架构上不可能无感**，只能靠降低触发频率来掩盖；PiliPlus 的源"不会死"，最主要的原因是它默认**原样使用 B 站调度返回的 URL**（`CDNService.backupUrl` 为默认值，不做 host 替换），而你当前的 `cdn.json` 配置是 `["cos","hw08h","tf_hw"]`——等于绕过了 B 站的 GSLB 调度，把三种性质不同的节点（腾讯云镜像 / 华为云融合 CDN / TF 汇聚域名）当成等价候选轮换，其中 `hw08h` 在此前的排查中已被标记为应避开的不稳节点。

研究同时发现一个必须澄清的认知风险：你观察到的"爬坡后速度下降"，存在一大部分是**缓冲水位驱动的读取所导致的正常收敛**（起播猛灌缓冲时速率高，缓冲满后自然收敛到约 1× 码率），它并不是限速。在排除这一点之前，整套换源策略可能在应对一个不存在的问题。文末给出了低成本的判别实验。

---

## 一、bili-rs / Erika 侧：改造到底落地了多少

先核对 2026-09-02 改造方案的落地情况，这是判断"能否无感"的前提。核查结果是：**方案中的 P0（K1~K4）与 P1（K5、C1~C4）在代码层面已全部落地，且落地质量高于方案描述**（多处补了方案没要求的重入护栏与失败分前置校验）。

`D:\Projects\Erika\crates\erika\src\source.rs` 中：`host_epoch` 字段与换 host 时撤销在飞预取段并重发的逻辑（`self.prefetch.clear()` 后按被作废段的最小起点重新铺预取窗口）已实现，并有单测断言 `host_epoch == 1`；`PREFETCH_JOIN_TIMEOUT` 已收紧为常量区间 `[5s, 8s]`（`:1157`、`:1162`），不再随 `est_bps` 反向放大到 30s；`take_prefetch` 已改成 250ms 分片轮询，每片超时后调用一次 `maybe_switch_host`，若 epoch 已变则返回 `None` 让 `read_range` 走同步 fetch 打到新 host——这正是"卡住时换不了 host"这个最关键缺口的修复；`request_host_switch(slot)` 公共 API 与 `demux_cache_end` / `host_epoch` 诊断字段已就位，`in_flight_segments()` 已修正为在 demux 活跃（桶让路）时返回 0。

客户端侧同样完成：`src/player/policy.rs` 作为单一决策器已存在并带表驱动单测，`player_window.rs` 的 poll 已切换到调用 `policy::decide`，旧的 `abr_reopened_this_tick` / `starve_index` / `age_rotated` / `stall_since` 等僵尸状态在文件中已零命中。阈值全部改到秒与倍率空间：`STARVE_RATIO = 0.6`、`STARVE_BUFFER_SEC = 2.0`、`REOPEN_FREEZE_TICKS = 40`（20s）、`HOST_DEAD_VIDEO_STALLED_SEC = 9.0`（刻意大于内核自发的 6s，形成"内核先自救、客户端后介入"的分级）。

唯一未落地的是 P2：`core.rs` 的 `open()` 仍然是丢弃整个 playback runtime 并把时钟重置到零，所以**换画质与整流重开这两类动作必然可见**。

由此，"能否无感"这个问题的答案已经很清晰，而且是分层的：

| 切换类型 | 实现位置 | 是否可无感 | 当前状态 |
|---|---|---|---|
| 同一媒体换 mirror host | 内核 `maybe_switch_host`，只替换 URI | **可以**，缓存零丢失 | 已具备条件，残余风险见第五节 |
| 换画质（ABR 升降档） | `set_qn` → `open` 重开 | **不可能** | 只能靠 60s/120s 冷却压成低频 |
| 换整条 URL 重开 | `open_dash` | **不可能** | 单次最坏可见停顿 20s 量级 |
| URL 签名过期后的恢复 | 需重新拉 `play_url` | 取决于是否识别 | **当前未处理**，见第五节风险一 |

---

## 二、PiliPlus 侧：它到底是怎么做的

### 2.1 播放源获取：原样使用 B 站调度结果

`lib/http/video.dart:200-276` 发起的是 Wbi 签名的 Web 接口（`/x/player/wbi/playurl`），参数为 `fnval=4048`、`fourk=1`、`fnver=0`、`qn ?? 80`、`voice_balance`、`gaia_source=pre-load`、`isGaiaAvoided=true` 等。这里 `qn` 恒定 80 并不影响实际画质——`fnval=4048` 让服务端返回完整的 `dash.video` 数组与 `support_formats`，画质由 `lib/pages/video/controller.dart:906-947` 在本地按 `Pref.defaultVideoQa` 从数组中选出（`acceptQuality.findClosestTarget` + `VideoUtils.selectCodec` 选编码），**一次选定，播放中不再动**。

URL 的选取在 `lib/utils/video_utils.dart:23-91` 的 `getCdnUrl`，这是整个对比中最关键的一段代码。它遍历 `baseUrl + backupUrl` 合成列表，用正则 `^https?://(?:upos-\w+-(?!302)\w+|(?:upos|proxy)-tf-[^/]+)\.(?:bilivideo|akamaized)\.(?:com|net)/upgcxcode` 识别正规镜像，并显式跳过 `os == 'mcdn'` 的 PCDN 节点与 `*.mcdn.bilivideo.*` 的 mcdn 边缘节点。

默认行为由 `lib/utils/storage_pref.dart:279-284` 决定：

```dart
static CDNService get defaultCDNService {
  if (_setting.get(SettingBoxKey.CDNService) case final String cdnName) {
    return CDNService.values.byName(cdnName);
  }
  return CDNService.backupUrl;
}
```

默认值是 `backupUrl`，而在 `getCdnUrl` 里这一分支的行为是**原样返回匹配到的第一个正规镜像 URL，不做任何 host 替换**：

```dart
if (defaultCDNService == CDNService.backupUrl || (isAudio && disableAudioCDN)) {
  return url;
}
return uri.replace(host: defaultCDNService.host).toString();
```

也就是说，**PiliPlus 的默认策略是"完全信任 B 站的调度"**。用户当然可以手动从 19 个镜像里挑一个（`lib/models/common/video/cdn_type.dart` 枚举了 ali / alib / alio1 / cos / cosb / coso1 / hw / hwb / hwo1 / 08c / 08h / 08ct / tf_hw / tf_tx / akamai / aliov / cosov / hwov / hk_bcache），但那不是默认值。音频流另有 `disableAudioCDN` 开关，默认走官方直链不换 host。

### 2.2 播放器内核：libmpv + EDL 合成双流

`pubspec.yaml:189-223` 的 `dependency_overrides` 把 media_kit 全套覆盖到 `bggRGjQaUbCoE/media-kit` 的 `version_1.2.5` 分支（作者自己的 fork）。用的是 `media_kit_libs_*_video` 系列，即 **libmpv 后端**，Windows 桌面端是 `media_kit_libs_windows_video`。硬证据在 `lib/plugin/pl_player/widgets/mpv_convert_webp.dart`，它直接 import `package:media_kit/generated/libmpv/bindings.dart` 并调用 `NativePlayer.mpv` / `mpv_command()`。

DASH 的音视频双流是用 mpv 的 EDL 合成的一个"媒体"（`lib/plugin/pl_player/controller.dart:799-815`）：

```dart
video = ('edl://'
    '!no_chapters;'
    '%${video.length}%$video;'
    '!new_stream;!no_chapters;'
    '%${audio.length}%$audio');
```

两条流各自是 mpv/FFmpeg `libavformat` 的一个独立输入，各自顺序读取。请求头通过 fork 独有的 `player.setMediaHeader(userAgent: BrowserUa.pc, referer: HttpString.baseUrl)`（`controller.dart:753`）注入——这个方法在上游 media_kit 1.2.5 中并不存在。

### 2.3 缓冲配置：只有四个选项，且是字节与时间双上限

`lib/utils/storage_pref.dart:825-841`，点播路径：

```dart
static double get bufferSize => _setting.get(SettingBoxKey.bufferSize, defaultValue: 4.0);
static double get bufferSec  => _setting.get(SettingBoxKey.bufferSec,  defaultValue: 16.0);

static Map<String, String> initBuffer([double playbackSpeed = 1.0]) {
  final bufSec = Pref.bufferSec * playbackSpeed;
  final bufSiz = (Pref.bufferSize * 0x100000).toStringAsFixed(0);
  return {
    'cache': 'yes',
    'cache-secs': bufSec.toStringAsFixed(3),                    // 16.000
    'demuxer-hysteresis-secs': (bufSec / 1.5).toStringAsFixed(3), // 10.667
    'demuxer-max-bytes': bufSiz,                                 // 4194304 (4 MiB)
    'demuxer-max-back-bytes': bufSiz,                            // 4194304 (4 MiB)
  };
}
```

值得注意的是它**没有**设置 `demuxer-readahead-secs`、`network-timeout`、`force-seekable`、`stream-buffer-size` 中的任何一个，这些全部走 mpv 默认值。`PlayerConfiguration.options`（`controller.dart:722-740`）里只有 `video-sync`、`ao`、`volume`、`volume-max`、`autosync`、`logLevel`，与网络无关。

### 2.4 失败处理：只有"重开同一个 URL"，没有换源

全项目唯一的恢复逻辑在 `controller.dart:977-999`：监听 mpv 的错误日志流，字符串匹配 `Failed to open https://` / `Can not open external file https://` / `tcp: ffurl_read returned `，然后 10 秒节流 + 延迟 3 秒后若仍在 buffering 且 `buffered == 0`，弹一个"视频链接打开失败，重试中"的 toast 并调 `refreshPlayer()`。

**`refreshPlayer()` 重新打开的是同一个 URL，不是换源。** 整个 PiliPlus 不存在任何"换下一个 CDN""记失败分""多候选轮换"的逻辑。这一点已由完整搜索确认。

---

## 三、五维对照

| 维度 | bili-rs / Erika | PiliPlus / mpv |
|---|---|---|
| 源选取 | 用户指定的固定镜像做 host 替换（当前 `cdn.json = ["cos","hw08h","tf_hw"]`）；PCDN/MCDN 已排除 | 默认原样使用 B 站调度返回的 URL（`backupUrl`），不改 host；PCDN/MCDN 已排除 |
| 连接模型 | 自定义 AVIO + 分段预取：每 256KB 一个独立 Range 请求、一个 spawn 线程；并行 2 段 + 512MB 整片预载桶 = 3 路并发 | `libavformat` HTTP：每条流一个 GET 顺序读到尾；seek 才新建；EDL 合成 2 路 |
| 一小时的 1080P 请求数 | 约 5400 个（1.35GB ÷ 256KB），外加桶的请求 | 2 个（video + audio） |
| 前向缓冲 | 视频 2MB（1080P ≈ 5.3s），音频 2MB | `demuxer-max-bytes` 4 MiB（1080P ≈ 11s） |
| 后向缓冲 | 视频 4MB，音频 1MB | 4 MiB |
| 带宽聚合手段 | 2 个并行段 + 桶，意图聚合被限速的单连接 | 无，单连接 |
| 播放中换源 | 内核换 host（无感，冷却 4s / 强制 2s）+ 客户端换 URL 重开（20s 级） | 无 |
| 播放中降档 | 有（`policy.rs` Downshift，冷却 60s，动作本身是一次重开） | 无（开播时一次选定） |
| 失败恢复 | self-heal 候选链三跳 + 镜像降级重拉 play_url | 仅"重开同一 URL" |
| URL 过期处理 | **无**（未识别 `deadline`，见第五节） | 无（但也没有制造过期的条件） |

---

## 四、三个问题的回答

### 4.1 这套机制能不能在长视频上做到全程无感

**换 host 这一类：能，而且条件已经具备。** 内核只替换 URI 字符串，字节偏移缓存、预载桶、prefetch 队列全部保留，demuxer 与 decoder 不动，播放时钟不动。补齐撤销在飞段、join 超时有界、阻塞期可切换这三件事之后，一次 host 轮换的物理代价就是"新 host 上的第一个 256KB 段到达的时间"，在正常网络下是几十到几百毫秒，用户不可能感知。当前残余的短板是：换 host 只在同一份 `base` 的镜像间轮换，候选在 source 构造时固定（K5 记的失败分只影响下次开播），所以**如果整条候选链的三个镜像恰好都不健康，内核会一直在死候选里打转**，直到客户端级 `SwitchHost`（9s 判据 + 10s 冷却）或 `Reopen`（20s 冻结 + 120s 冷却）介入——后者是可见的。

**换画质与重开：不可能，只能压频率。** 这是架构约束而非调参问题。`core.rs` 的 `open()` 丢弃 playback runtime 并把时钟归零，换档与换源走的都是这条路。当前策略已经用 60s / 120s / 120s 三档冷却把它压成低频事件，方向正确。

**因此"全程无感"的现实目标是：把可见事件的期望次数压到接近零，而不是消除它们的代价。** 按当前阈值，一小时长视频在健康网络下 `Reopen` 应为 0 次；在慢网下的主要风险不是 Reopen，而是 Downshift（它本身就是一次重开）。

### 4.2 PiliPlus 为什么没有这套策略却播得流畅

四个原因，按贡献从大到小：

**第一，也是最重要的：它的连接模型对 CDN 而言是"正常观众"，Erika 的更像"下载器"。** mpv 打开一个 m4s 就是一个 GET 从头读到尾，整段视频总共两三个 HTTP 请求，与浏览器、官方客户端的行为完全一致。Erika 每 256KB 一个 Range 请求、每请求一个 OS 线程，一小时约五千个请求，还叠加一个 512MB 的整片预载桶在 demux 阻塞或暂停时持续拉取。任何 CDN 的风控与限速策略都是按请求模式与流量特征识别的，这两种模式的待遇不可能相同。这是"PiliPlus 的源不会死"最可能的一阶解释。

**第二，缓冲深度是其两倍。** 4 MiB 对 1080P（约 3 Mbps）约合 11 秒，而 Erika 的视频 read-ahead 是 2MB 约合 5.3 秒。多出来的一倍缓冲足以吸收绝大多数秒级的 CDN 抖动，而这些抖动在 Erika 侧会直接顶到 2 秒的 `STARVE_BUFFER_SEC` 饥饿线上。

**第三，它从不主动制造新连接。** 没有 ABR、没有换源、没有重开，画质在 `playurl` 时一次选定。对 CDN 来说，反复断连重连（尤其是重连风暴）通常比一条长连接持续读更敏感。Erika 的每一次降档、每一次重开、每一次换 host 都是一次新连接，而"换源"本身正是用户想要用来对抗限速的手段——这在特定条件下会形成正反馈。

**第四，没有"多连接聚合"的反噬。** Erika 用 2 个并行段去聚合被 per-connection 限速的单连接带宽，这个策略在限速是 per-connection 时有效；但如果限速是 per-IP 或 per-URL，三条连接只是在抢同一个令牌桶，结果是每条都变慢、每条都更快触及 6 秒的死连判定，进而进入换 host 循环。PiliPlus 的单连接不存在这个问题——它拿到的就是那条连接能给的全部，而那条连接通常够用。

需要补充的是，PiliPlus 并非"更聪明"，而是**主动放弃了自适应能力**：它在弱网下会卡住并只能等，只是它的缓冲够深，等得起。

### 4.3 为什么 PiliPlus 的 CDN 源不会遇到"死掉"

**最主要的原因是它用的是 B 站调度给它的原配 URL。** `playurl` 返回的 `baseUrl` 是 B 站 GSLB 按你的 IP、运营商、地域、节点负载算出来的最优节点，理论上就是为你选的。`getCdnUrl` 默认分支（`backupUrl`）原样返回，不替换 host——**它接受调度**。手动换 host 是绕过调度，这个技巧在海外、跨运营商、或 B 站调度明显出错时有价值，但在国内正常网络下，它把一个"为你选的节点"换成了"你自己猜的节点"，稳定性预期是下降的。

你当前的 `cdn.json` 是 `["cos","hw08h","tf_hw"]`，三个候选分别是 `upos-sz-mirrorcos.bilivideo.com`（腾讯云镜像）、`upos-sz-mirror08h.bilivideo.com`（华为云融合 CDN）、`upos-tf-all-hw.bilivideo.com`（TF 汇聚域名）。这里有两个具体问题：**其一**，`hw08h` 在此前的排查结论中被明确标记为"不稳的 hw08h，应避开"，它现在却在候选链里；**其二**，`upos-tf-all-*` 与 `upos-sz-mirror*` 不是同一类节点（TF 是 B 站的汇聚/回源层，mirror 是边缘分发层），把两者放进同一条按 `(active_idx + 1) % len` 循环轮换的候选链，等于假设它们性质等价，而 `replace_mirror_host` 只对 `/upgcxcode/` 路径生效、对 TF 真正的 `/v1/resource/` 路径原样返回——这意味着**当源是 TF 直链时，三个候选会退化成同一个 URL，候选多样性直接塌缩为零**，内核换 host 形同虚设。

**第二个原因是它主动排除了 PCDN/MCDN。** `getCdnUrl` 跳过 `os=mcdn`，也跳过 `*.mcdn.bilivideo.*` 与 IP 直连形式。PCDN 节点（用户贡献上行）的上行带宽与在线率天然不稳定，是"源会死"的主要来源。这一点 bili-rs 已经完整移植（`src/service/video.rs:1050-1167` 的注释明确写了参考 PiliPlus `getCdnUrl` 与四个油猴脚本，`pick_audio_url` 对音频同样避开 mcdn），两边在这个维度上是一致的。

**第三个原因是它从不重连，所以不会暴露在重连相关的失败模式里。** 这条与 4.2 的第三条是同一件事的两面。

---

## 五、一个必须先排除的认知风险，与长视频的两个真实风险

### 5.1 "爬坡后归零"很可能是观测假象

任何由缓冲水位驱动的拉流内核（包括 Erika 的 AVIO 预取）都会呈现同一条曲线：**起播时尽力灌满缓冲，速率很高；缓冲满后读取速率自然收敛到约 1× 码率；若缓冲一直不空，速率就停在 1× 附近。** 这条曲线与"CDN 爬坡限速"在 est_bps 图上几乎无法区分。

在投入更多工程量之前，强烈建议先做一个成本极低的判别实验：对同一条 URL 发起一个**恒定速率、读完即丢**的裸下载（完全不按缓冲水位节流），持续几分钟并记录吞吐曲线。如果恒定读取同样在若干秒后掉到某个固定值，说明存在服务端限速，可进一步测量；如果恒定读取能一直维持高速，那么你在播放中看到的"速度下降"就是缓冲水位的正常收敛，**换源策略在应对一个不存在的问题**，真正需要修的是别的东西。

本研究在外部资料检索上必须如实说明：**没有找到任何一手文档、源码注释或可信技术博客，能够证实 B 站 CDN 的限速是 per-connection / per-IP / per-URL，也没找到"N 倍码率"这一说法的出处。** 社区里流传的相关描述（BBDown 用户观察、贴吧旧帖、大量 AI 生成的营销文）要么自述为推测，要么判定为不可信，不应作为工程决策依据。

### 5.2 长视频风险一：URL 签名有效期约两小时，且当前未处理

这是本次研究在长视频场景下最重要的新发现。从 `%TEMP%\bili-rs-erika-trace.log`（2026-09-02 20:11）中的实际 play_url 可以看到 URL 携带 `deadline=1788358265`，换算后比拉取时刻晚约 **2 小时 13 分**；同一条 URL 的 `uparams` 白名单为 `e,mid,nbs,gen,os,og,trid,deadline,oi,uipk,platform`，**签名 `upsig` 覆盖的参数里没有 host**——这从线上数据证实了"host 替换不影响签名"（代码注释里的说法成立）。

但对长视频的含义是：**URL 会在约两小时后过期，过期后 CDN 返回 403。** 而当前的自愈路径（`Reopen`、self-heal、镜像降级）复用的都是已经拿在手里的旧 URL 或它的镜像变体，**没有一条路径会因为 403 而回到 `play_url` 重新取流**。这意味着：一个超过两小时的长视频（或累计暂停超过两小时）播到某个点会突然全线 403，然后自愈链在三个同源镜像间空转直至耗尽。这一条应当作为独立的 P0 缺口补上——识别 403 / `deadline` 临近，直接重拉 `play_url`。

### 5.3 长视频风险二：候选多样性在 TF 直链下塌缩

如 4.3 所述，当 `baseUrl` 是 `/v1/resource/` 形式的 TF 直链时，`replace_mirror_host` 会原样返回（该函数的守卫是 `if !url.contains("/upgcxcode/") { return strip_bw(url); }`），三个候选变成同一个，内核 `maybe_switch_host` 的"≥2 个候选"前提不成立，整条无感换源链路静默失效，只剩下客户端昂贵的重开。当前没有任何诊断会提示这件事。

---

## 六、可执行建议（按性价比排序）

第一，**先跑 5.1 的判别实验**，再决定是否继续投入。这一步决定后面所有工作的方向。

第二，**修正当前 CDN 配置**。把 `cdn.json` 从 `["cos","hw08h","tf_hw"]` 改为 `["default","cos"]` 之类——即把 B 站调度结果作为首选（`default` 模式下 `cdn_candidate_url` 原样返回 base，不换 host），只保留一个高质量镜像作为无感换 host 的第二候选。这同时解决 4.3 里"绕过调度"与"候选多样性塌缩"两个问题，且不需要改代码。

第三，**补 `deadline` 过期处理**（5.2）。在自愈路径里识别 403 与 `deadline` 临近，直接重拉 `play_url` 而非在旧 URL 的镜像间空转。这是长视频场景下唯一会导致"播到一半全线失效"的硬伤。

第四，**把视频 read-ahead 从 2MB 提到 4MB**（对齐 PiliPlus 的 `demuxer-max-bytes` 4 MiB）。`source.rs:1140` 处有 `ERIKA_HTTP_READAHEAD_BYTES` 环境变量可直接验证，改动成本极低，风险是常驻内存增加约 22MB（音频侧此前正是按这个量级做过取舍）。这一条的收益是把 1080P 下的缓冲从 5.3 秒提到约 11 秒，直接削掉一大部分会顶到 2 秒饥饿线的抖动。

第五，**重新评估"2 个并行段 + 512MB 桶"的并发策略**。如果 5.1 的实验表明限速是 per-IP 而非 per-connection，那么并发聚合就是纯负收益：三条连接抢一个令牌桶，且每条都更快触及 6 秒死连判定。建议在诊断里加一条"总吞吐 vs 单连接吞吐"的对照测量，用数据决定保留还是收敛到单连接。

不建议现在做的：影子缓冲双会话（P2）。在 5.1 的实验结论出来之前，投入产出比无法评估。

---

## 局限性

本报告的 bili-rs 与 PiliPlus 结论均来自对当前工作副本的静态代码分析，未做运行时对照测量；唯一的运行时数据来自 2026-09-02 20:11 的 `bili-rs-erika-trace.log`，该次会话的视频时长仅 218.56 秒，不是长视频样本，且日志中未包含 HTTP trace 事件（该文件是 `erika-open-trace` / `erika-playback-trace` / `erika-presenter-trace` 的混合流，存在并发写入导致的行交错）。`bili-rs-diag.log` 当前为空，无法用 `[policy]` 行交叉验证策略的实际触发序列。

外部资料方面，B 站 CDN 限速的具体机理未能取得可证实的一手来源，报告中所有相关论断都已标注为推测或已明确说明"未找到可靠资料"。mpv 的默认选项值（`demuxer-readahead-secs` 等）未从手册中逐条核实，仅确认 PiliPlus 未显式设置。

建议的下一步验证：按 5.1 做恒定速率裸下载对照；用 Clumsy 限速到 200KB/s 播放一个超过 30 分钟的视频，开启 `BILI_RS_KERNEL_TRACE=1`，从 `diag.log` 的 `[policy]` 行统计 `SwitchHost` / `Downshift` / `Reopen` 的实际次数与间隔。

---

## 参考资料

1. [mpv 官方手册（选项与配置）](https://mpv.io/manual/master/)
2. [BiliTools issue #77：请求添加"不要从 PCDN 和 B 站自建 CDN 下载"的选项（含实际的 uBlock 屏蔽规则）](https://github.com/btjawa/BiliTools/issues/77)
3. [yt-dlp issue #13316：B 站下载先快后慢直至 Read timed out（一手用户报告）](https://github.com/yt-dlp/yt-dlp/issues/13316)
4. [B 站海外加速：劫持 playurl 换 CDN 节点](https://zhangkun.dev/posts/bili-cdn/)
5. [bilibili-cdn-switcher：拦截 playurl 换节点 + 内置测速面板](https://github.com/zk39/bilibili-cdn-switcher)
6. [ExoPlayer DefaultLoadErrorHandlingPolicy API 参考（区分 location fallback 与 track fallback）](https://developer.android.com/reference/androidx/media3/exoplayer/upstream/DefaultLoadErrorHandlingPolicy)
7. [DASH-IF Interoperability Points](https://dashif.org/guidelines/iop-v4.2/)
8. [RFC 8216 - HTTP Live Streaming](https://datatracker.ietf.org/doc/html/rfc8216)

## 代码引用

PiliPlus（`D:\Projects\PiliPlus`）：
- `lib/http/video.dart:200-276` playurl 请求参数；`lib/http/api.dart:20-26` 接口路径
- `lib/utils/video_utils.dart:23-91` `getCdnUrl`（CDN 选取与 PCDN/MCDN 排除）；`:13-21` 镜像与 mcdn 正则
- `lib/models/common/video/cdn_type.dart:6-34` 19 个镜像枚举
- `lib/utils/storage_pref.dart:279-284` `defaultCDNService` 默认 `backupUrl`；`:825-841` `initBuffer` 缓冲配置
- `lib/plugin/pl_player/controller.dart:722-740` 播放器选项；`:753` `setMediaHeader`；`:790-824` EDL 合成与 `player.open`；`:977-999` 唯一的失败重试
- `pubspec.yaml:189-223` media_kit git fork 覆盖
- `lib/pages/video/controller.dart:796-947` 画质与编码选择

bili-rs（`d:\Projects\bili-rs`）：
- `src/player/policy.rs:20-81` 全部阈值常量；`:397-656` 表驱动单测
- `src/cdn.rs:16-37` CDN 列表；`:55` `MAX_CDN`；`:57-78` `load_names` 默认 `["default"]`
- `src/service/video.rs:1049-1228` 源选择策略（移植 PiliPlus）；`:1328-1356` PCDN 兜底与 TF 代理；`:1493-1568` `replace_mirror_host` / `apply_cdn` / `cdn_candidate_url`；`:1570-1581` `finish_audio_url`
- `src/player/mod.rs:151-268` 候选构建与并行测速
- 运行时配置：`%LOCALAPPDATA%\bili-rs\cdn.json` 当前为 `["cos","hw08h","tf_hw"]`

Erika（`D:\Projects\Erika\crates\erika`）：
- `src/source.rs:635/2238-2272` ureq agent 与超时配置；`:786-932` 整片预载桶（含 floor 前移与让路）；`:934-947` 桶容量 512MB 与让路常量；`:1089-1102` 换 host 阈值与冷却；`:1140-1165` 缓冲窗口与段大小常量；`:1397-1402`、`:1576` 预取段 spawn；`:2097-2099` 单次读取上限；`:3084-3087` 音频缓冲
- `src/core.rs:1270-1289` `open()` 丢弃 playback runtime；`:1353` 时钟归零
