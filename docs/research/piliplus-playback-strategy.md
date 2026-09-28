# PiliPlus / PiliNara 播放策略调研 —— 对照 bili-rs 的可吸收清单

- 调研对象：`D:\Projects\PiliPlus`（Flutter/Dart，version 2.1.4+1，commit `1591d75bc`）、`D:\Projects\PiliNara`（同结构第三方 fork，commit `6b06266c1`）
- 对照对象：`D:\Projects\bili-rs`（Rust + Erika 内核）
- 调研目标：解释"同一台电脑、同一网络下 PiliPlus 明显更流畅"的原因，并给出**不换播放内核**也能搬到 Rust 侧的清单
- 证据标注约定：
  - `【源码】` = 本地仓库可逐行复核
  - `【依赖源码】` = PiliPlus 依赖的 media_kit fork（`My-Responsitories/media-kit` @ `73771ec38176be2d984a3049c28177bce23b54a0`，`pubspec.lock:1168-1246`），本地未落盘，经 GitHub raw 拉取核对
  - `【现状】` = bili-rs 侧现状（由只读子代理调查，行号已复核）

---

## 0. 结论速览

| 用户的抱怨 | PiliPlus/PiliNara 的真实行为 | bili-rs 的现状 |
|---|---|---|
| 播放中自己暂停 | **不存在**"自动暂停"。播放中 `pause()` 全部来自用户交互/音频中断/切页（`lib/pages/video/view.dart:390`、`lib/services/audio_session.dart:36,41,68`） | 宿主也不主动 `pause()`，但 Error 态把 `is_playing` 置 false + 重开后起播水位门槛，**视觉等价于暂停**（`src/window/player.rs:4565-4566,4583-4584,4731-4747`） |
| 弹横条提示"切换源/退回官方源" | **不存在任何自动换源**，因此也没有对应横条。唯一的"换源"是用户手动改 CDN 设置后 toast「已设置为 X，正在重载视频」（`lib/pages/video/widgets/header_control.dart:520-533`） | 有 `switch_notice` 底部胶囊 + 「所选镜像多次失败，本视频已临时改用官方源播放」（`src/window/player.rs:600,3587-3589,6594-6626`） |
| 之后卡住不动 | 失败即"同 URL 重开"，失败→重试最多每 10s 一次，重开保持播放位置并自动继续播放（`lib/plugin/pl_player/controller.dart:830-840,964-1017`） | 自愈链耗尽后 `heal_exhausted`，只每 30s 重拉一次 play_url；若根因是接口风控则永久停在 Error（`src/window/player.rs:3565-3626,4575-4585`） |
| 一卡一顿 | 内核侧靠 `network-timeout=5s` + `seg_max_retry=5` + 16s 前向缓冲 + `demuxer-hysteresis-secs` 防抖；客户端侧不做任何 ABR（`lib/utils/storage_pref.dart:831-841`、`【依赖源码】real.dart:1621-1652`） | 客户端 ABR + 多级换源阈值活跃（`src/playback/policy.rs:26-81`），反而是抖动/误判的来源 |

**一句话总结**：PiliPlus 的流畅来自"**内核稳健 + 客户端极简**"；bili-rs 的不流畅来自"**客户端策略过于主动**"（多套换源/降档在弱网下互相触发），而不是内核不够强。

---

## 1. 播放内核与配置

### 1.1 内核与插件

| 项 | 值 | 证据 |
|---|---|---|
| 播放插件 | `media_kit` 1.1.11 / `media_kit_video` 1.2.5 / `media_kit_libs_video` 1.0.5 | `pubspec.yaml:133-135` |
| 实际依赖源 | 作者 fork `My-Responsitories/media-kit`，分支 `native`（覆盖 media_kit、media_kit_video、各平台 libs） | `pubspec.yaml:189-223`、`pubspec.lock:1168-1246`（`resolved-ref: 73771ec38176be2d984a3049c28177bce23b54a0`） |
| 内核本体 | libmpv（`mpv_*` C API 直调），非自研内核 | `lib/plugin/pl_player/widgets/mpv_convert_webp.dart:14-19,44-61` |
| 是否可切换内核 | **否**。App 内只有 media_kit 一条播放链路（`pl_player` 封装），无 video_player/fvp 后备 | `lib/pages/video/view.dart:1197-1215`（`plPlayer()` 唯一入口） |
| DASH 双流合成 | 用 mpv `edl://` 把视频+音频合成一个 Media；"听视频"模式退化为纯音频 Media | `lib/plugin/pl_player/controller.dart:801-817`；`lib/pages/video/widgets/header_control.dart:578-603` |
| 超分 | Anime4K GLSL shader 链（仅番剧/`isAnim`） | `lib/plugin/pl_player/controller.dart:686-720` |

kernels 侧 fork 的关键改动（**决定了 PiliPlus 的缓冲参数为何能生效**）：

- `【依赖源码】` commit `deac6b62 opt!: remove bufferSize`（2026-06-09）：删除 `PlayerConfiguration.bufferSize`（上游默认 32MB），并删除内核硬编码的 `cache: yes`、`demuxer-max-bytes`、`demuxer-max-back-bytes`
  - 效果：**缓冲策略从"内核固定 32MB"改为"由调用方按 Media 逐个指定"**
- `【依赖源码】` commit `4d68e692 feat: loadfile options`（2025-09-28）：支持把 `Media.extras` 作为 mpv file-local options 下发
- `【依赖源码】` commit `ec7aae29 opt: more mpv leaf`、`75dfa37c/4670... update win MPV`：持续更新 Windows 侧 mpv 二进制

> 换言之：PiliPlus 之所以"缓冲可调且即时生效"，是因为它**同时改了内核 fork 的默认值语义**。bili-rs 用 Erika 时无法照抄这一点，但**同样的参数在 Erika/Erika 的 source 层有对应能力**（见 §6）。

### 1.2 缓冲 / 缓存参数（具体数值）

Dart 侧唯一的缓冲配置入口（`【源码】`）：

```dart
// lib/utils/storage_pref.dart:825-849
static double get bufferSize => _setting.get(SettingBoxKey.bufferSize, defaultValue: 4.0);   // MB
static double get bufferSec  => _setting.get(SettingBoxKey.bufferSec,  defaultValue: 16.0);  // s

static Map<String, String> initBuffer([double playbackSpeed = 1.0]) {
  final bufSec = Pref.bufferSec * playbackSpeed;
  final bufSiz = (Pref.bufferSize * 0x100000).toStringAsFixed(0);
  return {
    'cache': 'yes',
    'cache-secs': bufSec.toStringAsFixed(3),
    'demuxer-hysteresis-secs': (bufSec / 1.5).toStringAsFixed(3),
    'demuxer-max-bytes': bufSiz,
    'demuxer-max-back-bytes': bufSiz,
  };
}

static Map<String, String> initLiveBuffer() {
  return {
    'cache': 'yes',
    'demuxer-max-bytes': (Pref.bufferSize * 0x200000).toStringAsFixed(0),
    'demuxer-max-back-bytes': '0',
  };
}
```

落地后的实际数值（默认设置、1.0x 倍速）：

| mpv 参数 | 点播（默认） | 直播 | 说明 |
|---|---|---|---|
| `cache` | `yes` | `yes` | 强制启用 demuxer cache（不靠 `auto` 猜） |
| `cache-secs` | `16.000`（= bufferSec × 倍速） | 不设置 | 前向缓冲秒数上限 |
| `demuxer-hysteresis-secs` | `10.667`（= cache-secs / 1.5） | 不设置 | **抗抖动关键**：缓冲跌破该值才重新进入"缓冲中"，避免水位在阈值附近来回抖 |
| `demuxer-max-bytes` | `4194304`（4 MB） | `8388608`（8 MB） | 前向字节上限（直播全部给前向） |
| `demuxer-max-back-bytes` | `4194304`（4 MB） | `0` | 后向（可回退）缓存；直播为 0 |
| `demuxer-readahead-secs` | **未显式设置** | 未设置 | 沿用 mpv 默认；读取前瞻由上述 cache 参数共同约束 |
| `network-timeout` | `5`（秒） | 同 | **内核固定**，见 §1.4 |
| `buffer-size` / `audio-buffer` | **未设置** | 未设置 | 沿用 mpv 默认 |
| 重连次数 / 重连间隔（mpv 层） | **未设置** | 未设置 | 只有 `demuxer-lavf-o=seg_max_retry=5`（分片重试，见 §1.4） |

参数应用链路（谁调用谁）：

1. `PlPlayerController` 构造时算一次 → `lib/plugin/pl_player/controller.dart:762-763`（`late final buffer = Pref.initBuffer(_playbackSpeed.value);`、`late final liveBuffer = Pref.initLiveBuffer();`）
2. `_createVideoController()` 组装 extras → `lib/plugin/pl_player/controller.dart:792-799`
3. `player.open(Media(video, start: seekTo, extras: extras), play: false)` → `lib/plugin/pl_player/controller.dart:820-827`
4. extras 经 fork 的 `loadfile options` 变成 mpv file-local options，**每次 open 都重新生效**（含重试重开）

设置 UI 明说了对应关系，可作为"参数语义自证"：
`lib/pages/setting/models/video_settings.dart:148-161`（"缓冲大小…此选项即 mpv 的 `--demuxer-max-bytes`、`--demuxer-max-back-bytes`"；"缓冲时长…此选项即 mpv 的 `--cache-secs`"）；缓冲区大小/时长是**自由数值输入**（`lib/pages/setting/models/video_settings.dart:555-573`），无范围夹取。

### 1.3 硬解 / 多线程 / 零拷贝

| 项 | PiliPlus 配置 | 证据 |
|---|---|---|
| 硬解开关 | `Pref.enableHA` 默认 `true` | `lib/utils/storage_pref.dart:785-786` |
| 硬解模式 | 桌面默认 `HwDecType.auto`（`hwdec=auto`） | `lib/utils/storage_pref.dart:264-269`、`lib/plugin/pl_player/models/hwdec_type.dart:4,6-7` |
| 下发方式 | `VideoControllerConfiguration(enableHardwareAcceleration: hwdec != null, hwdec: hwdec)` | `lib/plugin/pl_player/controller.dart:746-753` |
| 软解兜底文案 | mpv 报 `Could not open codec` → toast「无法加载解码器, $event，可能会切换至软解」 | `lib/plugin/pl_player/controller.dart:1003-1004` |
| 多线程解码 | **未设置** `vd-lavc-threads`（全仓库无匹配），沿用 mpv 默认 | 全仓库 grep 无结果 |
| 零拷贝 | 未在 Dart 侧配置，交由 mpv/平台 VO | — |
| 音频同步 | `video-sync` 默认 `display-resample`；`autosync` 桌面 `0`（即不设）、Android `30` | `lib/utils/storage_pref.dart:271-277`；`lib/plugin/pl_player/controller.dart:724-735` |
| 音量 | `volume`/`volume-max` 随设置下发 | `lib/plugin/pl_player/controller.dart:727-730` |
| 媒体头 | `setMediaHeader(userAgent: BrowserUa.pc, referer: https://www.bilibili.com)` | `lib/plugin/pl_player/controller.dart:755` |

### 1.4 内核固定属性（决定"为什么不卡"的隐藏层）

`media_kit` 内部在 `_create()` 时写死这批 mpv property（`【依赖源码】media_kit/lib/src/player/native/player/real.dart`）：

```dart
// real.dart:1588-1594（初始化 options）
final options = <String, String>{
  if (!test) 'vid': 'no',            // 先禁视频解码，VideoController 附加后设 vid=auto
  'prefetch-playlist': 'yes',
  ...?configuration.options,          // PiliPlus 在这里注入 video-sync/autosync/volume
};

// real.dart:1621-1652（初始化后 properties）
'idle': 'yes', 'pause': 'yes', 'keep-open': 'yes', 'audio-display': 'no',
'network-timeout': '5',              // ← 网络卡死 5s 即报错，交给上层重试
'scale': 'bilinear', 'dscale': 'bilinear', 'dither': 'no',
'correct-downscaling': 'no', 'linear-downscaling': 'no',
'sigmoid-upscaling': 'no', 'hdr-compute-peak': 'no',
'subs-fallback': 'yes', 'subs-with-matching-audio': 'yes',
if (!configuration.osc) ...const {'osc': 'no', 'osd-level': '0'},
'title': configuration.title, 'vo': ?configuration.vo,
'demuxer-lavf-o': [
  'seg_max_retry=5',                 // ← HLS/分片最大重试 5 次
  'strict=experimental',
  'allowed_extensions=ALL',
  'protocol_whitelist=[udp,rtp,tcp,tls,data,file,http,https,crypto]',
].join(','),
'sub-ass': 'no', 'sub-visibility': 'no', 'secondary-sub-visibility': 'no',
```

要点：

- `network-timeout=5`：**这是 PiliPlus"卡一下就会自愈"的根本原因**——坏连接 5 秒内必定失败并抛错，进入客户端重试路径，不会无限期挂住。
- `seg_max_retry=5`：FFmpeg 层分片重试 5 次（弱网下的自愈，不需要客户端介入）。
- `keep-open=yes` + `pause=yes` + `idle=yes`：播完/异常保持最后一帧而不是黑屏，符合"看起来没坏"的观感。
- 渲染质量降级（bilinear / 无 dither / 无 downscaling 修正）：**用画质换稳定**，减少 GPU 侧卡顿来源。
- `prefetch-playlist=yes`：预取播放列表下一项（对应 bili-rs 的"预载"）。

> 注：`network-timeout=5`、`seg_max_retry=5` 经与上游 `media-kit/media-kit@main` 的 `real.dart:2462-2502` 逐行比对，属 upstream 默认值，不是 PiliPlus 私有改动。

---

## 2. 播放地址（playurl）获取与选择

### 2.1 请求参数

| 项 | PiliPlus 取值 | 证据 |
|---|---|---|
| 端点（UGC） | `/x/player/wbi/playurl`（**wbi 签名**） | `lib/http/api.dart:20`；`lib/http/video.dart:214`（`WbiSign.makSign`） |
| 端点（PGC） | `/pgc/player/web/v2/playurl` | `lib/http/api.dart:24` |
| 端点（PUGV） | `/pugv/player/web/playurl` | `lib/http/api.dart:26` |
| 平台 | **web**（`videoType.api` 三者都是 web 系端点） | `lib/models/common/video/video_type.dart:3-17` |
| `qn` | 请求时传 **`VideoQuality.hdrVivid.code = 129`（最高档）**，客户端再选实际档位 | `lib/pages/video/controller.dart:855`；`lib/models/common/video/video_quality.dart:2` |
| `fnval` | **4048** = 16(DASH) + 64(HDR) + 128(4K) + 256(杜比音频) + 512(杜比视界) + 1024(8K) + 2048(AV1) —— 一次拿全部格式 | `lib/http/video.dart:222` |
| `fnver` | `0`（**显式发送**） | `lib/http/video.dart:224` |
| `fourk` | `1` | `lib/http/video.dart:223` |
| 其他 | `try_look`、`voice_balance`、`gaia_source=pre-load`、`web_location=1315873`、dm 图片混淆串 | `lib/http/video.dart:226-236` |

**关键设计**：**一次请求拿全部画质**（`qn=129` + `fnval=4048`），随后 `data.findAvailableVideoQuality(cacheVideoQa)` 在客户端挑档（`lib/pages/video/controller.dart:930-932`），缺档再补（`lib/pages/video/controller.dart:807-814`，`lib/models/video/play/url.dart:61-69`）。播放中**不再重新请求 playurl**——这就是"画质一次选定、播放中不再动"。

### 2.2 多 CDN / 多 host 候选的取得与排序

URL 选择全部集中在 `VideoUtils.getCdnUrl`（`lib/utils/video_utils.dart:23-91`）：

```dart
static String getCdnUrl(Iterable<String> urls, {CDNService? defaultCDNService, bool isAudio = false}) {
  defaultCDNService ??= cdnService;
  if (defaultCDNService == CDNService.baseUrl) return urls.first;   // 基础URL：用返回的第一条
  String? mcdnTf; String? mcdnUpgcxcode; String last = '';
  for (final url in urls) {                    // urls = base_url + 全部 backup_url
    last = url;
    if (_mirrorRegex.hasMatch(url)) {          // upos-*.bilivideo.com/upgcxcode...
      final uri = Uri.parse(url);
      if (uri.queryParameters['os'] == 'mcdn') { mcdnUpgcxcode = url; }   // PCDN 先记下
      else {
        if (defaultCDNService == CDNService.backupUrl || (isAudio && disableAudioCDN)) return url; // 原样返回
        return uri.replace(host: defaultCDNService.host).toString();       // 否则重写 host
      }
    }
    if (_mCdnTfRegex.hasMatch(url)) { mcdnTf = url; continue; }            // ip:port/v1/resource 形态
    if (url.contains('/upgcxcode/')) { mcdnUpgcxcode = url; continue; }
    ...
  }
  // 全是被动缓存节点时的兜底：优先换 host，其次走 proxy-tf-all-ws 代理
  return mcdnUpgcxcode == null
      ? (mcdnTf == null ? last : Uri(scheme:'https', host:_proxyTf, queryParameters:{'url': mcdnTf}).toString())
      : Uri.parse(mcdnUpgcxcode).replace(host: defaultCDNService.host ?? CDNService.ali.host).toString();
}
```

候选来源：`BaseItem.playUrls` = `baseUrl` + `backupUrl` 全部（`lib/models/video/play/url.dart:304-307`；Durl 同构 `:250-253`）。

选择策略特征（与本项目差异最大的一节）：

| 问题 | PiliPlus 的做法 | 证据 |
|---|---|---|
| 运行时是否测速 | **否**。播放链路里没有任何测速代码 | 全仓库仅 `lib/pages/setting/widgets/select_dialog.dart:144-218` 有测速，且只服务于设置对话框 |
| 是否有优先级表 | 有，但是**用户手工选定的单一 CDN**（`CDNService` 枚举 20 项，默认 `backupUrl`） | `lib/models/common/video/cdn_type.dart:6-34`；`lib/utils/storage_pref.dart:279-284` |
| 默认策略 | **`CDNService.backupUrl` ＝ 原样使用 B 站调度返回的 URL，不重写 host**；只把 mcdn/PCDN 形态挑出来另走代理 | `lib/utils/storage_pref.dart:279-284`（默认值）、`lib/utils/video_utils.dart:46-57` |
| 上次成功的源记忆 | **无**（无持久化、无会话内 host 评分） | 全仓库无 host 评分/失败计数相关代码 |
| CDN 测速 | 仅设置页手动触发：样本视频取 1080P 首条流，逐 CDN 串行下载 **8MB 或 15s**，实时显示 MB/s | `lib/pages/setting/widgets/select_dialog.dart:131-218` |
| PCDN/mcdn 特殊处理 | 识别 `os=mcdn`、`ip:port/v1/resource`、`upos-*-302`、`szbdyd.com`，PCDN 一律不被选中优先位，最后才考虑 host 重写或 `proxy-tf-all-ws.bilivideo.com` 代理 | `lib/utils/video_utils.dart:13-21,42-63,80-90` |
| 音频是否跟随视频 CDN | 默认跟随；可开关「音频不跟随 CDN 设置」（开启后音频原样用官方 URL） | `lib/pages/setting/models/video_settings.dart:79-85`；`lib/utils/video_utils.dart:46-48` |

### 2.3 播放中途失败时的降级 / 换源策略

**PiliPlus 没有换源，只有"同 URL 重开"**。完整链路（`lib/plugin/pl_player/controller.dart:964-1017`）：

```dart
stream.error.listen((String event) {
  if (dataSource is FileSource && event.startsWith("Failed to open file")) return;
  if (isLive) {                                   // 直播：固定 3s 后重开
    if (event.startsWith('tcp: ffurl_read returned ') || event.startsWith("Failed to open https://") || ...) {
      Future.delayed(const Duration(milliseconds: 3000), refreshPlayer);
    }
    return;
  }
  if (event.startsWith("Failed to open https://") ||
      event.startsWith("Can not open external file https://") ||
      event.startsWith('tcp: ffurl_read returned ')) {
    EasyThrottle.throttle('controllerStream.error.listen', const Duration(milliseconds: 10000), () {
      Future.delayed(const Duration(milliseconds: 3000), () {
        if (isBuffering.value && buffered.value == 0) {      // 确实没起来才重试
          SmartDialog.showToast('视频链接打开失败，重试中', displayTime: const Duration(milliseconds: 500));
          refreshPlayer();
        }
      });
    });
  } else if (event.startsWith('Could not open codec')) {
    SmartDialog.showToast('无法加载解码器, $event，可能会切换至软解');
  } else { ... 只上报错误，不打扰用户 ... }
});
```

重开实现（`lib/plugin/pl_player/controller.dart:830-840`）：

```dart
Future<void>? refreshPlayer() {
  if (dataSource is FileSource) return null;
  if (_videoPlayerController case final ctr? when (ctr.current.isNotEmpty)) {
    var media = ctr.current.last;
    if (!isLive) media = media.copyWith(start: ctr.state.position);  // ← 保持播放位置
    return ctr.open(media, play: true);                              // ← 自动继续播放
  }
  return null;
}
```

| 问题 | 答案 | 证据 |
|---|---|---|
| 触发条件 | mpv 报出 `Failed to open https://` / `Can not open external file https://` / `tcp: ffurl_read returned ` | `lib/plugin/pl_player/controller.dart:977-981` |
| 限流 | `EasyThrottle` 10s 窗口内最多 1 次；且延迟 3s 再判断 | `:982-1002` |
| 二次确认 | 必须同时满足 `isBuffering == true && buffered == 0`（真的没起来）才重试 | `:993-999` |
| 候选顺序 | **无候选**——同一个 URL 原样重开 | `:830-840` |
| 是否保持播放位置 | **是**（`copyWith(start: state.position)`） | `:836` |
| 最多重试几次 | 无硬上限；由 10s 节流 + "确实卡住"判据自然收敛 | `:982-1002` |
| 换源后 UI | 仅一条 500ms 的 toast「视频链接打开失败，重试中」；不弹横条、不暂停、不清画面 | `:994-997` |
| 用户手动换源 | 设置页/播放器菜单改 CDN → toast「已设置为 X，正在重载视频」→ `queryVideoUrl(fromReset: true)` | `lib/pages/video/widgets/header_control.dart:520-533` |
| 用户手动重载 | 「重载视频」菜单项 → `queryVideoUrl(fromReset: true)` | `lib/pages/video/widgets/header_control.dart:461-469` |
| 用户手动改 URL | 「播放地址」菜单项 → 弹窗直接编辑 Video/Audio URL 后 `playerInit()` | `lib/pages/video/controller.dart:1516-1568`；`lib/pages/video/widgets/header_control.dart:449-459` |

**特别重要（回答用户的问题 1）**：**PiliPlus 不存在"自动切源"这一行为**，自然也**不存在"切换源"横条提示**。
唯一会打断播放的 pause 来自：
- 用户点暂停/手势（`lib/plugin/pl_player/controller.dart:1122-1130`）
- 切换页面（`lib/pages/video/view.dart:387-391`，`didPushNext`）
- 加载新数据源前的暂停（`lib/plugin/pl_player/controller.dart:629-632`）
- 移动端音频中断/拔耳机（`lib/services/audio_session.dart:36-44,67-73`）——桌面端不适用

---

## 3. 卡顿 / 饥饿的对抗手段（重点）

### 3.1 有没有卡顿检测？

**没有客户端卡顿检测**。判据全部来自 mpv 的事件：

| 信号 | 来源 | 用途 |
|---|---|---|
| `stream.buffering` | mpv `paused-for-cache` property | 驱动 `isBuffering` → 显示转圈（`lib/plugin/pl_player/controller.dart:945-952`） |
| `stream.buffer` | mpv `demuxer-cache-time` property | 显示已缓冲秒数（`:942-944`） |
| `stream.error` | mpv 日志/错误 | 触发重开（`:964-1017`） |

全仓库**没有**"播放位置长时间不前进 → 判定卡顿"之类的 watchdog（grep `stallDetect/noProgress/lastPosition` 在播放链路无匹配）。PiliPlus 不做位置冻结判定，因为 `network-timeout=5` 让内核自己会先失败。

### 3.2 有没有"卡了就换源/降清晰度"？

**没有**。全仓库无"自动降级/降清晰度/自动换源"实现（grep `降级|降清晰|自动降低|自动切换` 在播放链路无命中）。画质在播放开始时确定后不再变化；`updatePlayer()`（用户手动改画质）是唯一会重建数据源的路径（`lib/pages/video/controller.dart:681-703`）。

### 3.3 用户"播放中自己暂停"在 PiliPlus 里对应什么？

| 可能来源 | PiliPlus 是否存在 | 证据 |
|---|---|---|
| 自动暂停 + 提示切源 | **不存在** | §2.3 |
| 卡顿导致的"看起来停了" | 存在，但仅表现为**转圈 + 缓冲秒数**（画面停住、状态还是 playing） | `lib/plugin/pl_player/view/view.dart:1863-1912`（条件是 `dataStatus.loading \|\| (isBuffering && playerStatus.isPlaying)`） |
| 音频焦点丢失 | 仅移动端 | `lib/services/audio_session.dart:36-44` |
| 播放结束 | 会置 `completed`，不自动暂停 UI | `lib/plugin/pl_player/controller.dart:912-923` |

### 3.4 弱网策略总表

| 手段 | PiliPlus | 证据 |
|---|---|---|
| 网络超时 | `network-timeout=5`（mpv 层，5s 硬失败） | `【依赖源码】real.dart:1626` |
| 分片级重试 | `seg_max_retry=5`（FFmpeg lavf） | `【依赖源码】real.dart:1643-1648` |
| 前向缓冲 | `cache=yes` + `cache-secs=16s` + `demuxer-max-bytes=4MB`（取二者先到者） | `lib/utils/storage_pref.dart:831-841` |
| 防抖（反复进出缓冲） | `demuxer-hysteresis-secs = cache-secs/1.5 ≈ 10.7s` | `:837` |
| 直播缓冲 | 前向 8MB、后向 0 | `:843-849` |
| 失败重试 | 10s 节流 + 3s 延迟 + "确实没数据"判据 → 同 URL 重开并保持位置 | `lib/plugin/pl_player/controller.dart:982-1002,830-840` |
| 降清晰度 | 无自动，仅用户手动 | `lib/pages/video/widgets/header_control.dart:619-632` |
| 切片预取 | 由 mpv/FFmpeg 内建（`prefetch-playlist=yes`），客户端不介入 | `【依赖源码】real.dart:1592` |
| 画质/编码偏好 | 一次选定；`preferCodecs` 默认 `[AVC, AV1]`，蜂窝网络可另配 | `lib/utils/storage_pref.dart:248-262`；`lib/utils/video_utils.dart:98-120` |

### 3.5 针对 B 站 CDN 的特殊处理

| 处理 | 实现 | 证据 |
|---|---|---|
| 镜像 host 识别 | `_mirrorRegex = ^https?://(?:upos-\w+-(?!302)\w+\|(?:upos\|proxy)-tf-[^/]+)\.(?:bilivideo\|akamaized)\.(?:com\|net)/upgcxcode` | `lib/utils/video_utils.dart:15-17` |
| PCDN/TF 形态识别 | `_mCdnTfRegex = ^https?://(?:(?:ipv4\|[^/]+\.mcdn\.bilivideo\.(?:com\|cn\|net))(?::\d+)?/v\d/resource)` | `:19-21` |
| PCDN 处理 | 记录但**不做首选**；最终兜底才重写 host 或走 `proxy-tf-all-ws.bilivideo.com` 代理 | `:13,42-63,80-90` |
| 禁用音频走 CDN | 设置项「音频不跟随 CDN 设置」，开启后音频用官方原 URL | `lib/pages/setting/models/video_settings.dart:79-85` |
| 可选 CDN 清单 | 20 项（ali/alib/alio1/cos/cosb/coso1/hw/hwb/hwo1/08c/08h/08ct/tf_hw/tf_tx/akamai/aliov/cosov/hwov/hk_bcache + baseUrl/backupUrl），来源 BiliRoaming | `lib/models/common/video/cdn_type.dart:3-34` |
| mcdn 代理 | `proxy-tf-all-ws.bilivideo.com?url=<mcdn 原始地址>` | `lib/utils/video_utils.dart:13,83-87` |

---

## 4. 播放状态与 UI 的联动

### 4.1 缓冲 / 加载 / 失败 / 重连分别显示什么

| 状态 | 显示 | 位置 | 证据 |
|---|---|---|---|
| 数据加载中 / 播放中缓冲 | 中央圆形径向渐变底 + 白色 loading 图（25px），下方文字：缓冲为 0 时「加载中...」，否则显示已缓冲时长（如 `00:12`） | 播放器画面中央 | `lib/plugin/pl_player/view/view.dart:1863-1912` |
| 上述图标可点按 | 点一下即触发 `refreshPlayer()`（同 URL 重开、保位置） | 同上 | `:1867-1869` |
| 打开链接失败（点播） | 底部 toast「视频链接打开失败，重试中」（显示 500ms） | SmartDialog toast | `lib/plugin/pl_player/controller.dart:994-997` |
| 解码器打不开 | toast「无法加载解码器, $event，可能会切换至软解」 | 同上 | `:1003-1004` |
| 手动换 CDN 后 | toast「已设置为 X，正在重载视频」 | 同上 | `lib/pages/video/widgets/header_control.dart:531` |
| 专属视频仅试看 | toast「该视频为专属视频，仅提供试看」（3s） | 同上 | `lib/pages/video/controller.dart:882-887` |
| 无播放资源 | toast「视频资源不存在」+ 退出全屏 + 不作自动播放 | 同上 | `:918-926` |
| 直播错误 | 不提示，静默 3s 后重开 | `lib/plugin/pl_player/controller.dart:969-975` |

> 注意：PiliPlus **没有**"重连中/已切换源/退回官方源"这类横条；错误提示要么是 500ms 的轻提示，要么只在 UI 中央显示缓冲状态。

### 4.2 手动入口清单

| 入口 | 位置 | 证据 |
|---|---|---|
| 选择画质 | 播放器菜单 → 「选择画质」（副标题显示当前画质） | `lib/pages/video/widgets/header_control.dart:619-632` |
| 选择音质 | 播放器菜单（`currentAudioQa != null` 时出现） | `:633-645` |
| 播放地址（手动编辑 URL） | 播放器菜单 → 「播放地址」弹窗（Video/Audio 两个输入框） | `:449-459`；`lib/pages/video/controller.dart:1516-1568` |
| 重载视频 | 播放器菜单 → 「重载视频」 | `:461-469` |
| CDN 设置（可带样本测速） | 播放器菜单 → 「CDN 设置」；设置页也有 | `:511-535`；`lib/pages/setting/models/video_settings.dart:59-63` |
| 超分辨率 | 播放器菜单 → 「超分辨率」 | `:471-492` |
| 听视频（纯音频） | 播放器菜单 → 「听视频」；通过 `file-local-options/vid=no` 关闭视频轨，无需重开 Media | `:578-603` |
| 缓冲大小 / 缓冲时长 / 自动同步 / 视频同步 / 硬解模式 | 设置页「播放设置」 | `lib/pages/setting/models/video_settings.dart:148-179` |
| 首选解码格式（含蜂窝网络独立配置） | 设置页 | `:127-140` |

### 4.3 控制条在窗口变窄时的处理（结论）

- 进度条是自绘 RenderObject，宽度直接取 `constraints.maxWidth` 并做 constrain，不存在窄窗溢出问题：`lib/common/widgets/progress_bar/audio_video_progress_bar.dart:646-653`、`lib/common/widgets/progress_bar/video_progress_indicator.dart:112`、`lib/common/widgets/progress_bar/segment_progress_bar.dart:192,372`。
- 按钮区用 `SingleChildScrollView(horizontal)` 包裹，窄窗时横向滚动而不是挤压：`lib/pages/video/widgets/header_control.dart:536-541`。
- PiliNara 额外用 `LayoutBuilder` 动态取真实渲染约束来修正 maxWidth（窄窗口/画中画下的老 bug）：`D:\Projects\PiliNara\lib\plugin\pl_player\view\view.dart:2313-2334`。
- 移动/窄屏与桌面用 `maxWidth >= 500` 之类的阈值分支控制控件密度：`D:\Projects\PiliNara\lib\plugin\pl_player\view\view.dart:1027`。

---

## 5. PiliNara 相对 PiliPlus 的增量（可参考的"更激进但更精确"的做法）

PiliNara 是 PiliPlus 的 fork，播放主链路（`_initPlayer` / `initBuffer` / `error` 监听）**与 PiliPlus 一致**（`D:\Projects\PiliNara\lib\utils\storage_pref.dart:1340-1358`、`lib/plugin/pl_player/controller.dart` 对应段落逐行同构）。它真正多做的是**"选源"环节的精细化**：

| 增量 | 说明 | 证据 |
|---|---|---|
| 全国 CDN 节点库 | 引入 CCB 项目的 `cdn.json`（按地区→host 列表），assets 快照保底 + 多源回退在线刷新 + **host 白名单校验**（只信任 `*.bilivideo.com/.cn/.akamaized.net`，防投毒） | `D:\Projects\PiliNara\lib\utils\cdn_node_store.dart:11-45,74-110,135-150` |
| 地区/运营商标注 | `cn-sh-ct-01-01.bilivideo.com → 上海·电信 01-01`，便于人肉选源 | `:152-199` |
| 自定义节点旁路 | `VideoUtils.customCDNUrl` 优先于内置枚举，并**绕过枚举语义**（`applyCustomCDN` 开关） | `D:\Projects\PiliNara\lib\utils\video_utils.dart:11,75-107,131-150` |
| 替换白名单 | 只对媒体域 host 做替换，屏蔽 `bvc*/data*/pbp*/api*` 前缀，避免把 API 域改坏 | `:25-42` |
| 测速算法改良 | **从首包到达才开始计时**（剔除建连/首字节），下载 2MB 或 5s 即出结果（PiliPlus 是含建连的 8MB/15s） | `D:\Projects\PiliNara\lib\pages\setting\widgets\cdn_select_dialog.dart:98-156` |
| 节点点按即测 | 支持单节点即时测速，不必全量跑一遍 | `:319-340,340-400` |
| 失败文案带上下文 | 自定义节点失败时提示「…当前自定义CDN节点：$customHost，持续失败可尝试更换或清除」 | `D:\Projects\PiliNara\lib\plugin\pl_player\controller.dart:1340-1350` |
| 缓冲指示器可抑制 | `suppressBufferingIndicator`：恢复画面等内部操作期间不闪转圈 | `D:\Projects\PiliNara\lib\plugin\pl_player\controller.dart:223,2226,2287,2362,2389`；`lib/plugin/pl_player/view/view.dart:2180-2211` |

> 结论：**PiliNara 也没有自动换源**。它的改进方向是"让人更快地选到对的 CDN + 更少误报缓冲"，而不是"运行时自动切源"。这与 bili-rs 当前方向（自动换源/自动降档）是相反的。

---

## 6. 可吸收清单

### 6.1 【不换内核】可直接搬到 Rust/Erika 侧的项（按性价比排序）

| # | PiliPlus 做法 | 证据 | bili-rs 现状对应位置 | 建议 |
|---|---|---|---|---|
| 1 | 坏连接快速失败：`network-timeout=5`（5 秒必失败，交给上层重试） | `【依赖源码】real.dart:1626` | `src/playback/mod.rs:406-432`（`..Default::default()`，无网络超时项）；`src/playback/mod.rs:71-86`（宿主自认 `download_speed_bps` 不可用于策略） | **查 Erika 是否暴露网络/读超时与失败上报**；把"卡死"上限压到 5-8s，让失败成为**快速且可恢复**的事件，而不是让上层靠"位置冻结 20s"去猜（`src/playback/policy.rs:44`）。这是"卡住不动"的第一性修复 |
| 2 | 失败先"同 URL 重开 + 保位置 + 自动续播"，**不换源** | `lib/plugin/pl_player/controller.dart:830-840,982-1002` | `src/window/player.rs:4479-4586`（Error 即走三跳换源链） | **把"换源"降级为"重开的兜底"**：Error 先同 URL `open_dash` 重开（清空 Erika source 缓存即可），连续 2-3 次同源重开失败才允许换 host。bili-rs 当前"Error→换源"会在弱网抖动时反复改 host，反而引入新风险 |
| 3 | 重试前置"确实没数据"判据 + 节流：`isBuffering && buffered==0` 才重试、10s 一次 | `:982-1002` | `src/playback/policy.rs:26-64`（多套阈值/冷却并存） | 借鉴"**确认无数据才动作**"的门槛思路，避免采样噪声触发动作；现有 `SUPPLY_DEAD_BPS=8KB/s`（`policy.rs:81`）已是同思路，但缺少"必须同时处于消化停滞"的组合判据 |
| 4 | 不主动改 host：默认 `backupUrl` = 原样用官方调度 URL | `lib/utils/storage_pref.dart:279-284`、`lib/utils/video_utils.dart:46-57` | `src/api/cdn.rs:35-56`（20 项镜像 + `MAX_CDN=3`）、`src/playback/mod.rs:312-378`（host 重写候选 + 0.6 测速 + 0.4 历史加权） | 保留"用户显式选择镜像"的能力，但把**默认行为改回"官方原链优先"**；镜像只在用户勾选时才进入候选。当前默认多候选 + 测速排序，会放大"镜像失败→换源→再失败"的循环 |
| 5 | 缓冲水位与防抖：`cache-secs=16s` + `demuxer-max-bytes=4MB` + `hysteresis≈10.7s` | `lib/utils/storage_pref.dart:831-841` | `src/playback/mod.rs:406-432`（未设 `http_read_ahead_bytes`）；Erika 默认视频 4MiB / 音频 2MiB（`Erika/source.rs:1803,3833`） | 视频 4MiB 已接近 PiliPlus 的 4MB；**缺的是"秒数水位"与"防抖阈值"**。若 Erika 有等价的 buffered-seconds 目标/滞后回滞语义，按 16s + 10.7s 配置；否则至少把读前瞻提高（比如 8-16MiB）以覆盖 2 秒以上的网络抖动 |
| 6 | 起播水位门槛要"够小"：PiliPlus 没有起播门槛，直接起播 | `lib/plugin/pl_player/controller.dart:863-867` | `src/window/player.rs:4721-4747`（窗口 <8s 码率门槛则不 play，8s 兜底放行） | 8s 起播门槛 = 用户眼里的"卡住"。建议降到 1-2s 码率窗口即起播（画面先动起来，靠缓冲消耗换体感） |
| 7 | 单次拉取全部画质（`qn=129`+`fnval=4048`），客户端挑档，播放中不再动 | `lib/http/video.dart:220-224`、`lib/pages/video/controller.dart:930-932` | `src/api/video.rs:1071-1074`（`fnval=16`，仅 DASH；`qn=当前档`） | 提高 `fnval` 到 4048 一次拿全格式；**播放中不要因为 ABR 而重拉 playurl**，降低接口风控触发面 |
| 8 | 手动干预入口齐备：编辑播放地址 / 重载视频 / 一键换 CDN（带测速） | `lib/pages/video/controller.dart:1516-1568`、`header_control.dart:449-469,511-535` | `src/window/player.rs:7297-7354`（仅画质菜单）、`src/ui/page/settings.rs:60-119`（CDN 多选+测速） | 补"**立即重载当前源**"与"**立即换到下一候选**"两个按钮，把"等待 30s 自动重拉"变成用户可控动作（当前无换 host 按钮，见 `src/window/player.rs` 浮窗只读） |
| 9 | UI 上不放大换源动作：失败只给 500ms 轻提示，画面维持原状态 | `lib/plugin/pl_player/controller.dart:994-997` | `src/window/player.rs:600,3587-3589,6594-6626`（底部胶囊 `switch_notice`） | 保留横条但**收敛触发面**：仅在"换源真的成功且位置已恢复"时提示；换源失败/重开中不提示。文案避免"退回官方源"这类听起来像降级的表述 |
| 10 | 重开保持播放位置（`copyWith(start: position)`）+ 先 seek 后 play | `lib/plugin/pl_player/controller.dart:836` | `src/window/player.rs:4689-4766`（已实现：先 seek 再 play，且注释指出顺序敏感） | bili-rs 已做对，**保留**；但要把"Error 态 position 已清零"这个坑（`player.rs:4547-4562`）与"重开时用 `last_good_pos_ms`"固化成不变量 |
| 11 | URL 有效期问题不在播放层解决（PiliPlus 靠 5s 超时 + 重开自然覆盖） | 见 §2.3 | `src/playback/url_ttl.rs:26-42`（模块自述"主动刷新链路未接入宿主"，两个判定函数零调用者；`src/window/player.rs:3751-3760` 两字段只写不读） | **接上 TTL 主动刷新**（这是 bili-rs 已有能力但没接线，比 PiliPlus 更强的点）；到期前 120s 预刷新，避免"2 小时后必然 403 → 自愈链 → 耗尽" |

### 6.2 需要内核（Erika）配合才能搬的项

| # | PiliPlus 能力 | 依赖 | bili-rs/Erika 对应 |
|---|---|---|---|
| A | `demuxer-lavf-o=seg_max_retry=5`（分片级重试 5 次） | FFmpeg 协议层 | 需确认 Erika `source.rs` 是否透传 lavf 参数；这是"弱网自愈且不打扰用户"的关键 |
| B | `demuxer-hysteresis-secs`（缓冲防抖） | demuxer 支持滞后语义 | Erika 有 `PLAYBACK_STARVATION_GRACE = 500ms`（`Erika/core.rs:33`）+ `begin_buffering_at`（`core.rs:2596-2607`）；需确认是否能调大/配置 |
| C | `prefetch-playlist=yes` | 播放列表预取 | 宿主已自建预载（`src/window/player.rs:4596`，60s）；无需照搬 |
| D | `network-timeout=5` | 网络层超时 | 见 6.1#1 |
| E | 渲染质量降级策略（bilinear / dither=no / 无 downscaling 修正） | 渲染器 | Erika D3D11 renderer 已有零拷贝统计（`Erika/renderer/d3d11.rs:1549-1550`）；可评估"弱网/低端机降渲染质量"开关 |
| F | 免重开切轨：`file-local-options/vid=no` 实现"只听声音" | mpv 运行时改轨 | 对应 bili-rs 切档/切轨的 `switch_qn_request`（`src/window/player.rs:5504-5508`）；若能免重开切轨，可显著减少切档抖动 |

### 6.3 明确不建议照搬的项

| 项 | 原因 |
|---|---|
| PiliPlus 的"完全不换源"极端保守 | bili-rs 面向的是 Windows 桌面 + 镜像 CDN 场景；内核无缝换 host（`src/window/player.rs:5244-5263`）本身是**优于 PiliPlus 的能力**（零缓存丢失），应保留，只是"何时触发"要更保守 |
| 把 ABR（自动降/升档）整个删掉 | PiliPlus 没有 ABR 是"没做"，不是"做对了"；bili-rs 的 ABR 有用户价值，应保留但**提高阈值、延长冷却、并要求"确认无供给"**（当前 `DOWNSHIFT_COOLDOWN_MS=60s` 偏短，`policy.rs:52`） |
| PiliPlus 的 4MB 前向缓冲 | 对 4K/高码率（>4MB/16s ≈ 2Mbps 以上）会频繁触顶；桌面端可给更宽的 `demuxer-max-bytes`（如 16-32MB） |
| 20 项 CDN 枚举 + 全量串行测速 | PiliPlus 的测速只在设置页手动跑，且串行 8MB/15s 很慢；PiliNara 的"首包计时 + 2MB/5s"更适合作为参考实现 |

---

## 7. 附：证据索引（按调用链）

### 7.1 PiliPlus 播放调用链

```
页面进入
└─ lib/pages/video/view.dart:175/305  queryVideoUrl()
   └─ lib/pages/video/controller.dart:820-836  queryVideoUrl()
      └─ lib/pages/video/controller.dart:839-993  _queryVideoUrl()
         ├─ lib/http/video.dart:200-276  VideoHttp.videoUrl()   ← qn=129, fnval=4048, wbi 签名
         ├─ lib/models/video/play/url.dart:61-80  findAvailableVideoQuality()
         ├─ lib/utils/video_utils.dart:98-120  selectCodec()     ← preferCodecs 顺序
         ├─ lib/utils/video_utils.dart:23-91   getCdnUrl()       ← host 重写/原样返回
         └─ lib/pages/video/controller.dart:718-777  playerInit()
            └─ lib/plugin/pl_player/controller.dart:579-668  setDataSource()
               ├─ :722-760  _initPlayer()          ← PlayerConfiguration.options + hwdec
               ├─ :762-799  buffer/liveBuffer + extras 组装
               ├─ :820-827  player.open(Media(uri, start, extras))
               └─ :875-1019 _startListeners()      ← buffering/buffer/error 事件
                  └─ :964-1017 stream.error → refreshPlayer()（同 URL 重开、保位置）
                     └─ :830-840 refreshPlayer()
```

### 7.2 bili-rs 侧对照锚点（本次未修改，仅供比对）

| 主题 | bili-rs 位置 |
|---|---|
| 播放器配置 | `src/playback/mod.rs:406-432` |
| 宿主策略输入警告 | `src/playback/mod.rs:71-86` |
| CDN 候选构建/测速 | `src/playback/mod.rs:236-378` |
| 卡顿/饥饿阈值 | `src/playback/policy.rs:26-81` |
| 动作优先级 | `src/playback/policy.rs:309-386` |
| 换源链（主源→官方备用→兜底镜像） | `src/window/player.rs:3761-3791`、`:4479-4586` |
| 内核无缝换 host | `src/window/player.rs:5244-5263` |
| 整流重开 | `src/window/player.rs:5310-5378` |
| 横条 `switch_notice` | `src/window/player.rs:600`、`:3587-3589`、`:6594-6626` |
| 起播水位门槛 | `src/window/player.rs:4721-4747` |
| URL TTL（未接线） | `src/playback/url_ttl.rs:26-42` |
| 手动入口 | `src/window/player.rs:7297-7354`、`src/ui/page/settings.rs:60-119` |

---

## 8. 三条最值得先做的结论

1. **"自己暂停 + 切换源横条 + 卡住"是 bili-rs 独有行为的组合**：PiliPlus 全链路没有自动换源，因此没有这条横条；它的等价路径是"5s 超时 → 同 URL 重开 → 保位置续播"，用户只看到 500ms 的 toast。**要消除用户抱怨，第一优先是让"重开同源"取代"换源"作为默认恢复手段**。
2. **"一卡一顿"更可能来自客户端策略的过度活跃，而不是内核不够强**：bili-rs 目前有 3-4 套换源机制 + ABR 降升档并行，且宿主自己承认 `download_speed_bps` 不可靠（`src/playback/mod.rs:71-86`）。PiliPlus 的对照组是"零自动策略"，只靠内核的 16s 缓冲 + 5s 超时 + 分片重试。
3. **不换内核也有一大批可搬项**：网络超时/失败上报、缓冲水位与防抖、起播门槛、默认不重写 host、播放中重拉 playurl 的抑制、URL TTL 接线、手动重载/换源按钮——全部在 Rust/Erika 宿主侧即可落地（见 §6.1）。
