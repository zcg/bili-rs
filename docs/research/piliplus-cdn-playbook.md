# PiliPlus / PiliNara 测速·选源·播放中恢复 —— 完整实现规格（可直接照做）

> **调研对象**
> - **PiliPlus** `D:\Projects\PiliPlus`（Flutter/Dart，上游 `bggRGjQaUbCoE/PiliPlus`）
> - **PiliNara** `D:\Projects\PiliNara`（同结构第三方 fork，`Starfallan/PiliNara`）
> - **对照组**：`D:\Projects\bili-rs`（Rust + WinUI3 + Erika 内核）
>
> **本文档的定位**：在已有三份资料（`piliplus-playback-strategy.md`、`pilinara-deltas.md`、`research_report_cdn_switch_vs_piliplus.md`）之上**补完"测速/选源/播放中恢复"的全部可实现细节**，并在 §8 给出可直接翻译成 Rust 的落地方案。
>
> **证据标注**
> - 【代码事实】= 本地仓库可逐行复核，给出 `文件:行号`
> - 【推断】= 由代码事实推导，源码里没有直接写
> - 【建议】= 给 bili-rs 的设计，非 PiliPlus/PiliNara 既有行为
> - 【依赖源码】= PiliPlus 依赖的 media_kit fork（本地未落盘，沿用既有资料结论）
>
> **本次未修改任何源码**（三个仓库均为只读）。

---

## 0. 结论速览（先回答作者最关心的两件事）

| 问题 | PiliPlus / PiliNara 的真实答案 | 证据 |
|---|---|---|
| 播放前自动测速吗？ | **不测**。全仓库唯一的测速入口是 **CDN 设置对话框打开时** | `select_dialog.dart:92-114`、`cdn_select_dialog.dart:291-306` |
| 播放中会测速吗？ | **不会**（但播放中打开 CDN 设置对话框会立刻开始串行测 21 个 CDN，此时视频还在播——这是唯一会抢带宽的场景） | `header_control.dart:520-527` |
| 有"首次自动测一次"/"定时重测"/"切网络后重测"吗？ | **没有**。切网络只重置 HTTP 连接池，且仅 iOS 注册 | `lib/http/init.dart:119-134,251` |
| 测速结果会自动选最快的吗？ | **不会**。结果只是显示在每行副标题里，点哪行由用户决定；无排序、无比较 | `select_dialog.dart:215-218,252-267` |
| 播放中会换源吗？ | **从不换源**。唯一恢复动作是"**同一个 URL 重开 + 保持播放位置 + 自动续播**" | `controller.dart:976-1010,830-840` |
| 会弹"切换源/退回官方源"提示条吗？ | **不存在这样的提示条**。最重的一条是 500ms 的 toast「视频链接打开失败，重试中」 | `controller.dart:993-1000`（toast 在 `:995`） |
| 会自己暂停吗？ | **不会**。全链路无自动 `pause()`（除用户手势/切页/移动端音频焦点） | 见 `piliplus-playback-strategy.md` §4.1 |
| 会播放中自动降清晰度吗？ | **不会**。画质在开播时一次选定，播放中不再变 | `pages/video/controller.dart:681-703` |
| 网速差怎么办？ | 什么都不做，靠 `cache-secs=16s` + `demuxer-max-bytes=4MB` + `demuxer-hysteresis-secs≈10.7s` 熬过去 | `storage_pref.dart:825-841` |

**一句话**：PiliPlus 的流畅不是因为它"更会换源"，而是因为它**根本不换源**，只做了三件事——**够深的缓冲、够快的失败（5s）、够便宜的重开（同 URL + 保位置）**。

---

# 1. 测速的触发时机

## 1.1 唯一触发点：CDN 设置对话框的 `initState`

【代码事实】PiliPlus：

```dart
// lib/pages/setting/widgets/select_dialog.dart:86-115
class _CdnSelectDialogState extends State<CdnSelectDialog> {
  late final List<ValueNotifier<String?>> _cdnResList;
  late final List<CancelToken?> _tokens;
  late final bool _cdnSpeedTest;

  @override
  void initState() {
    _cdnSpeedTest = Pref.cdnSpeedTest;          // ① 开关（默认 true）
    if (_cdnSpeedTest) {
      _dio = Dio(BaseOptions(
        connectTimeout: const Duration(seconds: 15),
        receiveTimeout: const Duration(seconds: 15),
      ))..options.headers = {'user-agent': BrowserUa.pc, 'referer': HttpString.baseUrl};
      final length = CDNService.values.length;
      _cdnResList = List.generate(length, (_) => ValueNotifier<String?>(null));
      _tokens     = List.generate(length, (_) => CancelToken());
      _startSpeedTest();                        // ② 打开即开测
    }
    super.initState();
  }
```

【代码事实】PiliNara 完全同构：`lib/pages/setting/widgets/cdn_select_dialog.dart:290-306`（`if (_cdnSpeedTest) { _tester = CdnSpeedTester(sample: widget.sample); ... _testAll(); }`）。

**全仓库搜索确认**：grep `测速|speedTest|SpeedTest` 在 PiliPlus `lib/` 只有 3 个文件命中——`storage_pref.dart`（开关定义）、`select_dialog.dart`（实现）、`video_settings.dart`（设置项）。**播放链路（`lib/plugin/pl_player/`）零命中**。

## 1.2 对话框可以从哪些入口打开（决定"什么时候会测"）

| 入口 | 位置 | 是否带样本视频 | 后果 |
|---|---|---|---|
| 设置页 → 播放设置 → 「CDN 设置」 | PiliPlus `pages/setting/models/video_settings.dart:58-64`，实现 `:182-192` | 否（`const CdnSelectDialog()`） | 会先请求固定样本视频 `BV1fK4y1t7hj` / cid `196018899` / 1080P（`select_dialog.dart:131-142`） |
| **播放器菜单 → 「CDN 设置」** | PiliPlus `pages/video/widgets/header_control.dart:511-535` | **是**（`sample: videoInfo.dash?.video?.firstOrNull`） | **播放中打开，测速与播放同时抢带宽**；选完立刻 `queryVideoUrl(fromReset: true)` 重载 |
| PiliNara 额外：节点列表里对单个节点点「测速」图标 | `cdn_node_dialog.dart:70-88,106-143` | 用同一个 sample | 单节点即时测，不必全量跑 |

## 1.3 逐条回答

| 问题 | 答案 | 证据 |
|---|---|---|
| 只在设置页手动点？ | **是**（含播放器菜单里的同一入口，等价手动） | 上表 |
| 播放前自动测？ | **没有** | 全仓库无 `initState`/`main()` 中的测速调用 |
| 播放中会测吗？ | **不会主动测**；但用户播放中打开 CDN 设置就会测，且不暂停播放 | `header_control.dart:520-527` |
| "首次使用自动测一次"？ | **没有这个机制** | grep `测速/speedTest` 仅 3 文件 |
| "定时重测"？ | **没有这个机制** | 无 `Timer`/`periodic` 关联测速 |
| "切网络后重测"？ | **没有这个机制**。`Connectivity().onConnectivityChanged` 监听只调用 `_resetAdaptersForNetworkChange()`（重建 HTTP 连接池），且**仅 iOS 注册**（`lib/main.dart`/`init.dart:251`） | `lib/http/init.dart:119-134`、`:251` |
| 并发还是串行？ | **串行**（`for` + `await`） | PiliPlus `select_dialog.dart:153-158`；PiliNara `cdn_select_dialog.dart:322-334` |
| 几个并发？ | 枚举全量 **21 项**串行（`CDNService.values.length`）；PiliNara 的节点列表是"点一个测一个"（真正并发数为 1） | `cdn_type.dart:6-34`（21 项）、`cdn_node_dialog.dart:119` |
| 播放中测速会抢带宽吗？ | **会**，且量很大：PiliPlus 每项最多 8MB → 21×8MB = **最坏 168MB / 最坏 21×15s ≈ 5 分钟**；PiliNara 每项 2MB/5s → 最坏 **42MB / 105s** | `select_dialog.dart:175,198`；`cdn_select_dialog.dart:99-100` |

> 【推断】PiliNara 把单项从 8MB/15s 砍到 2MB/5s、并把"全量跑"改成"点按单个测"，动机很可能正是**降低播放中抢带宽的影响**——但它的对话框仍然是 `initState` 全量跑，所以这个动机只完成了一半。

---

# 2. 测速的方法（具体到可实现）

## 2.1 测的是什么 URL

【代码事实】两个版本都是**真实的播放地址**（不是固定小文件、不是 HEAD）：

```dart
// PiliPlus select_dialog.dart:160-170
Future<void> _testSingleCdn(CDNService item, BaseItem videoItem) async {
  final cdnUrl = VideoUtils.getCdnUrl(videoItem.playUrls, defaultCDNService: item);
  await _measureDownloadSpeed(cdnUrl, item.index);
}
```

- 样本 URL 取自固定测试视频：`cid: 196018899, bvid: 'BV1fK4y1t7hj', qn: VideoQuality.high1080.code`（`select_dialog.dart:132-138`；PiliNara `cdn_select_dialog.dart:85-91`，且 `getSample()` 有 session 内缓存 `:82-84`）。
- `playUrls` = `baseUrl` + 全部 `backupUrl`（`models/video/play/url.dart:304-307`）。
- `getCdnUrl(..., defaultCDNService: item)` 做的事：遍历 playUrls，找到第一条匹配镜像正则的 URL，**把 host 替换成被测算的 CDN host**（或其原样返回，见 §3.1）。
- PiliNara 的 `_testAll` 显式加 `applyCustomCDN: false`（`cdn_select_dialog.dart:326-330`），注释写明：*"显式绕过全局自定义节点，否则每行测到的都是同一个自定义 host"*。

## 2.2 请求方式与截止条件

| 项 | PiliPlus | PiliNara |
|---|---|---|
| 方法 | `dio.get(url)` 全量 GET（无 Range、无 HEAD） | 同 |
| 客户端超时 | `connectTimeout=15s`、`receiveTimeout=15s` | 同（`:70-79`） |
| 截止条件 | `downloaded >= maxSize` 或 `duration > 15_000_000µs` → `cancelToken.cancel()` | `count - baseline >= 2MB` 或 `now - dataStart > 5_000_000µs` → `token.cancel()` |
| 样本量 | **8 × 1024 × 1024 = 8 MiB** | **2 × 1024 × 1024 = 2 MiB** |
| 时间上限 | **15 s** | **5 s** |
| 计时起点 | **发起请求之前**（`:179` `start` 在 `_dio.get` 之前）→ **含建连 + TLS + 首字节** | **首个 `onReceiveProgress` 回调时**（`:127-133`）→ **剔除建连与 TTFB** |
| 请求头 | `user-agent: BrowserUa.pc`、`referer: https://www.bilibili.com` | 同 |
| 取消 | 每项一个 `CancelToken`，`dispose()` 全量 cancel | 同（`CdnSpeedTester.dispose()` `:167-173`） |

【代码事实】PiliNara 的核心计时代码（这是与 PiliPlus 最重要的差异）：

```dart
// PiliNara cdn_select_dialog.dart:97-156
/// 从首包到达开始计时（剔除建连与首字节耗时），下载 2MB 或 5s 即出结果
Future<String> measure(String url) async {
  const maxSize = 2 * 1024 * 1024;
  const maxDuration = 5000000;               // µs
  int received = 0, baseline = 0;
  int? dataStart;
  final requestStart = DateTime.now().microsecondsSinceEpoch;
  String format(int bytes, int duration) =>
      '${(bytes / duration).toStringAsPrecision(3)}MB/s';
  // 首包后无增量（如单包完成）时退回全程计时
  String? snapshot() {
    final now = DateTime.now().microsecondsSinceEpoch;
    final bytes = received - baseline;
    if (bytes > 0 && dataStart != null && now > dataStart!) {
      return format(bytes, now - dataStart!);
    }
    if (received > 0 && now > requestStart) {
      return format(received, now - requestStart);
    }
    return null;
  }
  await dio.get(url, cancelToken: token, onReceiveProgress: (count, total) {
    if (dataStart == null) {                 // ← 首包：只记基准，不记耗时
      dataStart = DateTime.now().microsecondsSinceEpoch;
      baseline  = count;
      received  = count;
      return;
    }
    received = count;
    if (count - baseline >= maxSize ||
        DateTime.now().microsecondsSinceEpoch - dataStart! > maxDuration) {
      result ??= snapshot();
      token.cancel();
    }
  });
```

⚠️ 注意一个实现细节：这里的 `'MB/s'` 实际是 **bytes/µs**（数值上恰好等于 MB/s），因为分子是字节、分母是微秒。

## 2.3 分数怎么算、阈值怎么定、怎么排序

| 环节 | PiliPlus | PiliNara |
|---|---|---|
| 分数 | `speed = downloaded / duration`（bytes/µs），`toStringAsPrecision(3)` → `'12.3MB/s'`（`select_dialog.dart:215-218`） | 同（`cdn_select_dialog.dart:108-109`） |
| 首包延迟 | **不单独计分**（已混在总时长里） | 不单独计分，但**被剔除**（只算稳态吞吐） |
| 加权 | **无** | **无** |
| 通过/不通过阈值 | **无阈值**——只显示数字 | 同 |
| 错误分类 | DioException 4xx → `'此视频可能无法替换为该CDN'`；其余 → `error.toString()`；空 → `'测速失败'`（`select_dialog.dart:220-244`） | 4xx → 同文案（`_describeError` `:158-165`）；CancelToken 取消 → `'测速超时'`（`:144-149`） |
| **排序 / 选最佳** | **完全没有** | 同 |

【代码事实】测速结果的使用只有一处——渲染成每行的副标题：

```dart
// PiliPlus select_dialog.dart:252-267
subtitleBuilder: _cdnSpeedTest ? (context, index) {
  final item = _cdnResList[index];
  return ValueListenableBuilder(
    valueListenable: item,
    builder: (context, value, _) => Text(value ?? '---', style: const TextStyle(fontSize: 13)),
  );
} : null,
```

> 【推断】为什么不做排序：这个对话框的产物是**一个枚举值**（用户选中的 CDN），不是一条候选链。要排序就必须先定义"多候选怎么用"，而 PiliPlus 的运行时策略里**没有多候选**（见 §3.2）。

---

# 3. 测速结果的使用与记忆

## 3.1 结果存在哪、如何持久化

| 数据 | 存储 | 生命周期 | 证据 |
|---|---|---|---|
| 测速数字 | 内存 `List<ValueNotifier<String?>>` | **关掉对话框即丢**，不落盘 | `select_dialog.dart:87,107-110` |
| 用户选中的 CDN | `GStorage.setting` → `SettingBoxKey.CDNService`（枚举名，如 `'backupUrl'`） | 永久（全局，不区分视频） | `video_settings.dart:189`、`header_control.dart:530` |
| 自定义 host | `SettingBoxKey.customCDNUrl` | 永久 | `cdn_select_dialog.dart:51-54` |
| 节点列表（PiliNara） | `LocalCacheKey.cdnNodeList`（JSON 字符串）+ `cdnNodeListTime`（ms 时间戳） | 永久，直到下次刷新 | `cdn_node_store.dart:93-100` |
| 上次浏览的地区（PiliNara） | `LocalCacheKey.cdnNodeRegion` | 永久 | `cdn_node_dialog.dart:58-68` |

**没有任何"上次成功的节点/失败计数/延迟历史"的表。** 【代码事实】PiliPlus 全仓库 grep 无 host 评分、无失败计数、无 `lastGood`/`preferredHost` 之类状态。

## 3.2 "选一个最好的" 还是 "排一个候选链"

**都不是——是"用户钉死一个"。**

【代码事实】`getCdnUrl` 的行为（`lib/utils/video_utils.dart:23-91`，PiliNara 版在 `pilinara/lib/utils/video_utils.dart:77-161`）：

```dart
// PiliPlus video_utils.dart:42-63（节选）
for (final url in urls) {                       // urls = baseUrl + 全部 backupUrl
  last = url;
  if (_mirrorRegex.hasMatch(url)) {
    final uri = Uri.parse(url);
    if (uri.queryParameters['os'] == 'mcdn') {
      mcdnUpgcxcode = url;                      // PCDN，先记下不用
    } else {
      if (defaultCDNService == CDNService.backupUrl || (isAudio && disableAudioCDN)) {
        return url;                             // ← 默认：原样返回第一条正规镜像
      }
      return uri.replace(host: defaultCDNService.host).toString();   // 否则统一重写 host
    }
  }
  if (_mCdnTfRegex.hasMatch(url)) { mcdnTf = url; continue; }        // ip:port/v1/resource
  if (url.contains('/upgcxcode/')) { mcdnUpgcxcode = url; continue; }
  ...
}
```

- 每次只返回**一条** URL。
- 默认 `CDNService.backupUrl`（`storage_pref.dart:279-284`）→ **原样接受 B 站 GSLB 调度结果**，`replace(host:...)` 分支根本不走。
- 没有任何"第二条候选"的概念，因此播放中"换到下一个源"在结构上不存在。

## 3.3 跨视频复用 / 播放中失败降权

| 问题 | 答案 | 证据 |
|---|---|---|
| 会记忆"上次成功的节点"吗？ | **不会**（无持久化、无会话内记忆） | 全仓库无相关代码 |
| 跨视频复用吗？ | 复用的是**用户选的枚举值**（全局设置），不是"自动学到的"节点 | `SettingBoxKey.CDNService` 全局键 |
| 播放中失败的节点会被标记/降权吗？ | **不会**。失败只触发"同 URL 重开"，不改任何状态、不改默认值、不换 host | `controller.dart:964-1017` |

---

# 4. 播放中的行为（最关键一节）

## 4.1 播放中是否换源：**从不**

【代码事实】唯一的恢复逻辑（PiliPlus `lib/plugin/pl_player/controller.dart:964-1017`，PiliNara 同构 `:1311-1369`）：

```dart
stream.error.listen((String event) {
  if (dataSource is FileSource && event.startsWith("Failed to open file")) return;
  if (isLive) {                                    // 直播：固定 3s 后重开
    if (event.startsWith('tcp: ffurl_read returned ') || ...) {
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
          refreshPlayer();                                    // ← 同一个 URL
        }
      });
    });
  } else if (event.startsWith('Could not open codec')) { ... }
});
```

**触发条件（完整清单）**：mpv 错误流字符串匹配到以下三者之一
1. `Failed to open https://`
2. `Can not open external file https://`
3. `tcp: ffurl_read returned `（含 `0xdfb9b0bb` / `0xffffff99` 等，见 `PiliNara controller.dart:1326-1328`）

**四道限制条件**（这是它"不打扰用户"的全部秘密）：
| 限制 | 值 | 位置 |
|---|---|---|
| 节流窗口 | 10 s 内最多 1 次 | `EasyThrottle.throttle(..., 10000ms)` `:982` |
| 延迟观察 | 报错后**先等 3 s** 再判断要不要重试 | `Future.delayed(3000ms)` `:983` |
| 二次确认 | 必须**同时**满足 `isBuffering == true && buffered == 0` | `:993-999` |
| 候选顺序 | **无候选**——`ctr.current.last` 就是原 Media | `:830-840` |

## 4.2 换源（重开）时用户看到什么

| 现象 | PiliPlus | PiliNara |
|---|---|---|
| 提示条 | **无** | **无** |
| Toast | 「视频链接打开失败，重试中」，**500ms** | 同上；**若设置了自定义节点**则换成 3s 并附上下文：「视频链接打开失败，重试中\n当前自定义CDN节点：`$host`，持续失败可尝试更换或清除」（`controller.dart:1341-1349`） |
| 画面 | 保持不变（不黑屏、不清画面、不弹出模态） | 同上，且 `suppressBufferingIndicator` 抑制内部操作期间的转圈闪烁（`:223,2226,2287,2362,2389`；渲染侧 `view/view.dart:2180-2211`） |
| 是否暂停 | **否** | **否** |
| 播放位置 | **保持**（见下） | **保持** |

## 4.3 换源（重开）时播放位置如何保持

【代码事实】`refreshPlayer()`（PiliPlus `controller.dart:830-840`；PiliNara `:1176-1186`）：

```dart
Future<void>? refreshPlayer() {
  if (dataSource is FileSource) return null;
  if (_videoPlayerController case final ctr? when (ctr.current.isNotEmpty)) {
    var media = ctr.current.last;
    if (!isLive) media = media.copyWith(start: ctr.state.position);  // ← 注入起播位置
    return ctr.open(media, play: true);                              // ← 自动继续播放
  }
  return null;
}
```

- `start: position` 交给 mpv 作为 `Media` 的起始位置（media_kit fork 把它变成 loadfile 的 `start` 选项）。
- `play: true` → **不等用户点播放**，直接续播。
- 位置取自 `ctr.state.position`（当前播放器的实时位置），不是本地保存的进度。

> 【推断】这就是"用户无感"的核心：3 秒的观察期 + 保位置重开，用户看到的是"画面卡了一下、底下闪了一行字"，而不是"播放器停了、弹出提示、要重新点播放"。

## 4.4 有"降清晰度"的自动行为吗？

**没有。** 【代码事实】
- 全仓库 grep `降级|降清晰|自动降低|自动切换` 在播放链路零命中。
- 画质在 `queryVideoUrl` 时一次选定（`pages/video/controller.dart:906-947`），之后只有用户手动改画质会重建数据源（`controller.dart:681-703`）。
- PiliPlus 一次请求拿全画质（`qn=129` + `fnval=4048`，`lib/http/video.dart:220-224`），客户端挑档，**播放中不再重拉 playurl**。

## 4.5 缓冲水位 / 卡顿判定 / 恢复策略

| 环节 | 实现 | 证据 |
|---|---|---|
| 缓冲水位 | mpv demuxer cache：`cache=yes`、`cache-secs=16s`、`demuxer-max-bytes=4MiB`（取先到者）；后向同样 4MiB | `storage_pref.dart:831-841` |
| 防抖（反复进出缓冲） | `demuxer-hysteresis-secs = cache-secs / 1.5 ≈ 10.667s` | `storage_pref.dart:837` |
| 直播 | 前向 8MiB、后向 0，不设 `cache-secs` | `storage_pref.dart:843-849` |
| 卡顿判定 | **客户端没有任何卡顿检测**。全部来自 mpv 事件：`stream.buffering`（= mpv `paused-for-cache`）驱动转圈，`stream.buffer`（= `demuxer-cache-time`）显示已缓冲秒数 | `controller.dart:942-952` |
| 恢复策略 | 内核层：`network-timeout=5`（5s 硬失败）+ `demuxer-lavf-o=seg_max_retry=5`（分片重试 5 次）；客户端层：上面那套 10s/3s/`buffered==0` 的重开 | 【依赖源码】`real.dart:1621-1652` |
| 起播门槛 | **无**（`player.open(media, play: false)` 后立即 `playIfExists()`） | `controller.dart:863-867` |

---

# 5. 节点列表与"添加"

## 5.1 节点列表来自哪里

| 版本 | 来源 | 条目 | 证据 |
|---|---|---|---|
| PiliPlus | **无节点表**，只有硬编码 `CDNService` 枚举（来自 BiliRoaming 的 `arrays.xml`） | 21 项（含 `baseUrl`/`backupUrl` 两个非 host 项，实为 19 个 host） | `lib/models/common/video/cdn_type.dart:6-34`（PiliNara 同文件逐行相同） |
| PiliNara | `assets/cdn_nodes.json`（本地快照）+ 在线刷新 | **25 个地区 / 362 个 host**，文件 14,636 字节 | `assets/cdn_nodes.json`；`cdn_node_store.dart:11` |

数据结构：`{ "地区": ["host", ...] }`（`cdn_node_store.dart:10` 注释）。

实测各地区节点数（脚本统计）：广东 55、浙江 28、四川 27、湖北 24、外建 22、山东 20、天津 17、江苏 15、福建 14、河北 12、深圳 12、湖南 11、河南/山西/江西/陕西/新疆 各 10、上海 9、辽宁 9、香港 8、内蒙 7、重庆 7、黑省 6、北京 5、海外 4。

## 5.2 加载与刷新（降级策略）

【代码事实】`cdn_node_store.dart:57-110`：

```dart
static Future<Map<String, List<String>>> _load() async {
  final cached = GStorage.localCache.get(LocalCacheKey.cdnNodeList);
  if (cached is String) {                       // ① 本地缓存优先
    try { final parsed = parseNodes(jsonDecode(cached)); if (parsed != null) return _nodes = parsed; } catch (_) {}
  }
  final raw = await rootBundle.loadString('assets/cdn_nodes.json');
  return _nodes = parseNodes(jsonDecode(raw))!;  // ② assets 快照保底
}

static const _sources = [                        // ③ 在线刷新 3 源回退
  'https://cdn.jsdelivr.net/gh/Kanda-Akihito-Kun/ccb@main/data/cdn.json',
  'https://gh-proxy.com/https://raw.githubusercontent.com/Kanda-Akihito-Kun/ccb/main/data/cdn.json',
  'https://raw.githubusercontent.com/Kanda-Akihito-Kun/ccb/main/data/cdn.json',
];

static Future<String?> refresh() async {
  final dio = Dio(BaseOptions(connectTimeout: 10s, receiveTimeout: 10s, responseType: ResponseType.plain, headers: {'user-agent': BrowserUa.pc}));
  for (final url in _sources) {                  // 逐个尝试，成功即落缓存并返回 null
    try { ... _nodes = parsed; 落 cdnNodeList + cdnNodeListTime; return null; } catch (_) { continue; }
  }
  return '更新失败，请检查网络后重试';
}
```

## 5.3 "白名单校验"具体是什么

【代码事实】`cdn_node_store.dart:112-150`：

```dart
static Map<String, List<String>>? parseNodes(dynamic json) {
  if (json is! Map) return null;
  final out = <String, List<String>>{};
  for (final entry in json.entries) {
    final region = entry.key; final value = entry.value;
    if (region is! String || region.isEmpty || value is! List) continue;
    final hosts = [ for (final host in value) if (host is String && isValidNodeHost(host)) host ];
    if (hosts.isNotEmpty) out[region] = hosts;
  }
  return out.isEmpty ? null : out;              // 全非法 → null（触发快照兜底）
}

static final _hostRegex = RegExp(r'^[\w-]+(?:\.[\w-]+)+$');

// 远程数据只信任 B 站系媒体域，防上游列表被投毒后重定向流量
static const _allowedSuffixes = ['.bilivideo.com', '.bilivideo.cn', '.akamaized.net'];

static bool isValidNodeHost(String host) {
  if (!_hostRegex.hasMatch(host)) return false;
  final lower = host.toLowerCase();
  return _allowedSuffixes.any(lower.endsWith);
}
```

四层防护：① 必须是合法 DNS 形态（点分、只含 `\w-`）；② 必须是三个白名单后缀之一；③ 地区名必须是非空字符串、值必须是数组；④ **解析结果为空则整体判失败**（`return null`），不落缓存、不用脏数据。

> 【推断】这是为"在线刷新"这个功能专门加的安全边界：列表来自第三方 GitHub 仓库（CCB 项目），一旦上游被投毒成任意 host，用户流量就会被重定向。

## 5.4 用户能不能自己添加节点

**能，两条路径**（PiliNara）：

| 路径 | 交互 | 校验 | 存储 |
|---|---|---|---|
| ① 手动输入 | CDN 设置 → 「手动输入」→ 输入 host 或完整 URL（hint: `upos-sz-mirrorali.bilivideo.com`，helper: "支持输入完整 URL，自动提取 host"） | `normalizeCustomCDNHost`：完整 URL 取 `uri.host`；纯 host 不得含 `/ ? # 空格`；空 → null。非法时红字 `'请输入有效的 host 或完整 URL'` | `SettingBoxKey.customCDNUrl` |
| ② 从地区列表选 | CDN 设置 → 「从节点列表选择」→ 选地区 → 点节点 | 表内条目已在 `parseNodes` 过白名单 | 同 |

【代码事实】`normalizeCustomCDNHost`（`pilinara/lib/utils/video_utils.dart:44-64`）：

```dart
static String? normalizeCustomCDNHost(String? value) {
  final trimmed = value?.trim();
  if (trimmed == null || trimmed.isEmpty) return null;
  final uri = Uri.tryParse(trimmed);
  if (uri == null) return null;
  if (uri.hasScheme) return uri.host.isEmpty ? null : uri.host;
  if (trimmed.contains('/') || trimmed.contains('?') || trimmed.contains('#') || trimmed.contains(' ')) return null;
  return trimmed;
}
```

保存的唯一入口是 `applyCdnSelectResult`（`cdn_select_dialog.dart:40-60`）：写存储 + 同步运行时静态变量 `VideoUtils.customCDNUrl` + toast（`'已设置自定义 CDN：$host'` / `'已清除自定义 CDN'`）。

**自定义 host 的生效范围被严格限制**（`pilinara/lib/utils/video_utils.dart:25-42,106-108,147-149`）：

```dart
static const _mediaHostSuffixes = ['.bilivideo.com', '.bilivideo.cn', '.acgvideo.com', '.akamaized.net'];
// host 首段为 API/上报类前缀的域名不参与自定义节点替换
static final _blockedHostPrefix = RegExp(r'^(?:bvc|data|pbp|api)\w*\.');

static bool _isReplaceableMediaHost(String host) {
  final lower = host.toLowerCase();
  if (_blockedHostPrefix.hasMatch(lower)) return false;
  return lower == 'edge.mountaintoys.cn' || _mediaHostSuffixes.any(lower.endsWith);
}
```

> 【推断】"屏蔽 `bvc*/data*/pbp*/api*` 前缀"是一个**必须抄**的护栏：这些是 B 站 API / 上报域名，被当成媒体域替换会把请求打到错误的地方（登录、播放地址接口全废）。

## 5.5 "区域"概念（25 地区表）

【代码事实】`cdn_node_store.dart:12-39` 硬编码了 25 个地区的**固定显示顺序**（来自 CCB 上游 `region.json`），未知地区排末尾：

`北京 上海 广东 深圳 福建 河北 黑省 河南 湖北 湖南 江苏 江西 辽宁 内蒙 山东 山西 陕西 四川 重庆 天津 新疆 浙江 外建 香港 海外`

- 排序函数 `sortedRegions()`（`:152-159`）。
- 第 26 个来源的显示：`ispOf(host)` 从 host 里解析运营商（`bcache`→B站自建、`gotcha`→外建、`-ct-`→电信、`-cu-`→联通、`-cm-`→移动、`-cc-`→长城宽带、`-fx-`→方正宽带、`-gd-`→鹏博士、`-se-`→世纪互联、`-wasu-`→华数），`nodeTitleOf(host)` 拼成 `电信 01-01` 这样的短标签（`:161-184`）。
- 反查：`labelOf(host)` → `上海·电信 01-01`（`:186-199`），用于 CDN 设置页当前值显示与自定义节点行的标题。
- 预选规则（`cdn_node_dialog.dart:52-63`）：当前 host 在表里 → 用它所在地区；否则用上次记住的地区（`LocalCacheKey.cdnNodeRegion`）；否则第一个地区。
- 地区提示：直播时说「列表节点对直播的有效性未经验证，无法观看请清除设置」；`外建` 组提示「该分组多为直播节点，点播大概率无效」（`cdn_node_dialog.dart:243-246`）。
- 底部显示「更新于 yyyy-MM-dd HH:mm」或「内置快照，可在线更新」+「更新列表」按钮（`:268-295`）。

---

# 6. 设置项清单

## 6.1 与源 / CDN / 缓冲有关的全部设置项

| # | 名称 | 类型 | 默认值 | 取值范围 | 用户可见文案（原文） | 证据 |
|---|---|---|---|---|---|---|
| 1 | CDN 设置 | 对话框 | `backupUrl` | 21 枚举 + 自定义 host | 副标题：`当前使用：{desc}，部分 CDN 可能失效，如无法播放请尝试切换` | PiliPlus `video_settings.dart:58-64`；PiliNara `:60-66`（副标题改用 `VideoUtils.effectiveCdnDesc()`，能显示 `上海·电信 01-01` 或 `自定义：host`） |
| 2 | 直播 CDN 设置 | 对话框 | `null`（默认） | 任意 host（自动补 `https://`） | 副标题：`当前使用：{Pref.liveCdnUrl ?? "默认"}` | PiliPlus `:65-70`；PiliNara `:67-72`、实现 `:232-294` |
| 3 | **CDN 测速** | Switch | **true** | on/off | `测速通过模拟加载视频实现，注意流量消耗，结果仅供参考` | PiliPlus `:71-77`；PiliNara `:73-79`；`storage_pref.dart:446-447` |
| 4 | 音频不跟随 CDN 设置 | Switch | **false** | on/off | `直接采用备用 URL，可解决部分视频无声` | 两边 `:78-85` / `:80-87` |
| 5 | 缓冲大小 | 数值输入 | **4.0 MB** | **自由输入，无范围夹取** | `当前：{n}MB。同时为前向和后向缓冲区大小。对于直播流，无后向缓冲大小，全部转给前向（此选项即mpv的--demuxer-max-bytes，--demuxer-max-back-bytes）` | PiliPlus `:148-161`+`:555-563`；PiliNara `:187-193`+`:588-629`；默认值 `storage_pref.dart:825-826` |
| 6 | 缓冲时长 | 数值输入 | **16.0 s** | 自由输入 | `当前：{n}s。实际缓冲为二者最小值。对于直播流，该选项无效（此选项即mpv的--cache-secs）` | 同上 |
| 7 | 自动同步 | 下拉 | 桌面 `0`（不设）/ Android `30` | — | `当前：{n}（此项即mpv的--autosync）` | `storage_pref.dart:271-277` |
| 8 | 视频同步 | 下拉 | `display-resample` | — | `当前：{v}（此项即mpv的--video-sync）` | 同上 |
| 9 | 硬解模式 | 下拉 | 桌面 `auto` | `auto/hw/…` | `当前：{v}（此项即mpv的--hwdec）` | `storage_pref.dart:264-269`、`:785-786` |
| 10 | 首选解码格式 | 多选 | `[AVC, AV1]` | 编码枚举 | `首选解码格式：{list}，请根据设备支持情况与需求调整` | `storage_pref.dart:248-262` |
| 11 | 蜂窝网络首选解码格式 | 多选 | 同 | — | 同 | 同上 |
| 12 | 默认画质 / 蜂窝网络画质 / 默认音质 / 蜂窝网络音质 | 下拉 | — | 画质枚举 | `当前画质：{desc}` | PiliPlus `:86-110` |
| 13 | 全屏/半屏默认画质（PiliNara 新增） | 下拉 | 半屏 `null`=跟随全屏 | — | `半屏实际画质 = min(半屏设置, 当前网络的全屏画质)`，被夹持时提示实际值 | PiliNara `:88-119` |
| 14 | 独立缓冲相关（PiliNara 未新增） | — | — | — | PiliNara **没有**新增缓冲相关开关 | `git diff` 对比 |

## 6.2 哪些给普通用户、哪些藏在高级设置里

【代码事实】
- **没有"高级设置"折叠**。上面全部 13 项都平铺在「设置 → 播放设置」一页里（`video_settings.dart` 的 `List<NormalModel/SwitchModel>`）。
- 真正"藏起来"的是**二级对话框**：CDN 节点选择器（地区 → 节点 → 测速）藏在「CDN 设置」里面；直播 CDN 藏在「直播 CDN 设置」里。
- 「CDN 测速」开关是唯一用来**降级**的开关（默认开，关闭后对话框里不再显示速度列、不再发测速请求）——相当于把"流量消耗"这个副作用交给用户决定。
- 「音频不跟随 CDN 设置」是唯一面向"排障"的开关（文案明说是为了解决"部分视频无声"）。

## 6.3 PiliNara 相对 PiliPlus 的净增量（设置层面）

| 增量 | 说明 | 证据 |
|---|---|---|
| 自定义视频 CDN 域名 | 新键 `SettingBoxKey.customCDNUrl` | `storage_key.dart:50` |
| CDN 节点选择器 | 新页面 `cdn_node_dialog.dart` + 新数据源 `assets/cdn_nodes.json` | — |
| 「CDN 设置」副标题改为 `effectiveCdnDesc()` | 能显示地区·运营商 | `video_settings.dart:63-64`、`video_utils.dart:66-73` |
| 测速口径改良 | 2MB/5s + 首包后计时 | `cdn_select_dialog.dart:97-156` |
| 失败 toast 附自定义节点上下文 | — | `controller.dart:1341-1349` |
| 缓冲指示器可抑制 | `suppressBufferingIndicator` | `controller.dart:223` |
| 缓冲默认值 | **未变**（4MB / 16s） | `storage_pref.dart` 对应段落 |

---

# 7. 与播放器内核的配合

## 7.1 选定 URL 后如何交给内核

【代码事实】PiliPlus `lib/plugin/pl_player/controller.dart`：

| 步骤 | 代码 | 行号 |
|---|---|---|
| 请求头注入（fork 独有方法） | `player.setMediaHeader(userAgent: BrowserUa.pc, referer: HttpString.baseUrl)` | `:755` |
| 缓冲参数组装成 `extras` | `final Map<String,String> extras = { if (dataSource is FileSource) 'cache':'no' else if (isLive) ...liveBuffer else ...buffer };` | `:792-799` |
| **DASH 双流合成**（EDL） | `video = 'edl://!no_chapters;%${len}%$video;!new_stream;!no_chapters;%${len}%$audio'` | `:801-817` |
| 提交 | `await player.open(Media(video, start: seekTo, extras: extras), play: false)` | `:820-827` |
| extras 如何生效 | 经 media_kit fork 的 `loadfile options` 变成 mpv **file-local options**，**每次 open 都重新生效**（含重试重开） | 【依赖源码】commit `4d68e692` |
| 硬解 | `VideoControllerConfiguration(enableHardwareAcceleration: hwdec != null, hwdec: hwdec)` | `:746-753` |

> 【代码事实】`play: false` 是刻意的：先 `open` 建立管线，再由 `_initializePlayer()` 的 `playIfExists()` 起播（`:1189-1214`）。这样"重开"与"首次开播"走同一条路，没有特例。

## 7.2 内核侧的失败信号如何回传给 CDN 层

【代码事实】**只回传一层，而且是非结构化的字符串**：

```
mpv 日志/错误 → media_kit stream.error(String) → controller.dart 里 startsWith 匹配 → refreshPlayer()
```

- 没有 HTTP 状态码回传（不知道是 403 还是 404 还是超时）。
- 没有把失败写回 CDN 层：**不降权、不换 host、不改默认设置**（§3.3）。
- 唯一的"联动"是 PiliNara 的**文案联动**：如果当前用的是自定义节点，toast 会多带一行上下文（`controller.dart:1341-1349`），**提醒人去改**。
- 另有 `EasyThrottle` 做去重（10s 窗口，`controller.dart:982`），避免 mpv 反复报同一个错导致重开风暴。

【推断】这套"内核报错 → 字符串匹配 → 同 URL 重开"的设计之所以够用，是因为内核把"失败"做得足够**早**（`network-timeout=5`）且足够**便宜**（重开保位置、4MB 缓冲还在）。它不需要知道失败原因，因为它不做任何"因失败而改变策略"的事。

---

# 8. 给 bili-rs 的落地设计（重点产出）

> 下面每条都标注：**【建议】**（设计本身）、**依据**（PiliPlus 做法 / 本次推理）、**内核依赖**（是否需要改 Erika）。

## 8.0 bili-rs 当前现状（写设计前的基线，全部【代码事实】）

| 机制 | 现状 | 位置 |
|---|---|---|
| 测速时机 | 候选 ≥2 时，在 `build_cdn_candidates` 里测；该函数被 `open_streams` **在 UI 线程同步调用**（另有 `warm_cdn` 预热钩子） | `src/playback/mod.rs:312-378`；预热见 `:310-311` 注释 |
| 测速方法 | `Range: bytes=0-65535`（64KB），2s 超时，**计时含建连**，206 或 200+Content-Length 才计分 | `src/playback/mod.rs:236-281` |
| 测速并发 | 每候选一线程，并行（总耗时≈单次超时） | `:284-299` |
| 排序权重 | `0.6 × 归一化测速 + 0.4 × 历史成功率`（`hist = 1/(1+失败分)`） | `:342-363` |
| 结果缓存 | 按 `names + 完整带签名 base` 缓存 **60s** | `:182`、`:331-341` |
| 失败计分 | `host_error_score` 进程内累加，上限 99，表满 256 整体清空 | `src/api/video.rs:1531-1561` |
| 决策 | 单一纯函数 `policy::decide`：`ReopenFrozen > SwitchHost > Downshift > Upshift > NotifySlow` | `src/playback/policy.rs:331-406` |
| 换 host | 内核零缓存丢失切换（Erika 已做）；宿主判据：video stalled ≥9s **且** audio stalled <2s **且** 冷却 10s | `policy.rs:74-76,356-363` |
| 真失败自愈 | `state == Error` → 立刻跳到候选链下一个 host 重开（同 tick 内，最多 3 跳） | `src/window/player.rs:4520-4626` |
| 自愈耗尽 | 每 **30s** 按 `default` 重拉 play_url，并挂提示「所选镜像多次失败，本视频已临时改用官方源播放」 | `:3602-3626`、`:79` |
| 起播门槛 | 窗口 < 1 秒码率（下限 128KB）→ 等，**2.5s 兜底放行** | `:4751-4797` |
| 提示条 | `switch_notice` 胶囊，由策略显示「网络较慢…」；清除条件 `recovered_ticks ≥ 10 tick (5s)` | `:5461-5469`；`policy.rs:46,402-404` |
| URL TTL | 判定函数已有但**未接线**（`needs_refresh`/`deadline_ms_expiring` 零调用者） | `src/playback/url_ttl.rs:26-42` |
| 缓冲深度 | 宿主**未设置** `read_ahead` → 用 Erika 默认 4MiB（视频）/ 2MiB（音频） | `src/playback/mod.rs:415-427`（`..Default::default()`）；Erika `source.rs:1803` |
| 内核并发 | 2 个并行预取段 + 512MB 预载桶 + 音频单段 | Erika `source.rs:3857-3863`、`:1815` |
| 内核自愈 | 死连判定 6s（`MULTI_HOST_STALL_MS`），预取 join 上限 5~8s | Erika `source.rs:1745`、`:1820,1825` |

## 8.1 问题一：播放前要不要测速？什么时候测？测几个？花多久？

**【建议】要测，但必须满足四个硬约束：不在 UI 线程、不阻塞起播、候选 ≤3、单候选不测。**

| 决策 | 取值 | 依据 |
|---|---|---|
| 测不测 | **候选数 ≥2 才测**；单候选（默认 `["default"]`）**不测** | PiliPlus 对照组：PiliPlus 根本不在播放前测；bili-rs 的多候选是自己的扩展能力，测速只服务于"多候选排序"这一件事。单候选测速是纯开销 |
| 什么时候测 | **①详情页就绪时后台预热**（`warm_cdn` 已有钩子）；**②`open` 时只读缓存**；**③缓存未命中且已有可用候选序 → 先开播，后台补测** | 推理：现有代码在 `open_streams`（UI 线程）同步测，这就是"点播放没反应"的来源（`playback/mod.rs:202-205` 的注释自认）。PiliPlus 从不测速 → 零起播延迟，这是它的基线优势 |
| 测几个 | **≤3**（`MAX_CDN = 3` 已封顶，`src/api/cdn.rs:74`） | 对照 PiliPlus 的 21 项串行：那是"给用户看的对比表"，不是"运行时候选"。两者目的不同，**不要把 21 项照搬到播放路径** |
| 花多久 | 单候选 **`min(2MB, 2 秒码率)` 字节 / 5s 截止 / 首包后计时**；3 候选并行 → 最坏 5s，正常 200~600ms | PiliNara `cdn_select_dialog.dart:97-156`（2MB/5s/首包计时）；样本量最小 512KB 的推理：2MB 在 3Mbps 链路上要 5.3s，会被 5s 截止误杀，所以要按码率自适应 |
| 计时口径 | **首包之后开始计时**（剔除建连 + TLS + TTFB） | PiliNara 的明确改良，注释写明"剔除建连与首字节耗时"。bili-rs 现在 `start` 在 `send()` 之前（`playback/mod.rs:248`），2s 超时下慢网测到的其实是 RTT 不是带宽 |
| 缓存 key | **按 host 缓存，不按带签名的完整 URL**；TTL 从 60s 提到 **5 分钟** | 现状 `CANDIDATE_CACHE_TTL=60s` + key 含完整 base（`playback/mod.rs:182,332`）→ 每个视频、每次自愈、每次预热都产生一个永远命中不到的新 key（代码里 `:365-370` 的注释自认这个问题）。host 级缓存可跨视频复用，且与 `host_error_score` 的粒度一致 |
| 权重 | 保留 `0.6 测速 + 0.4 历史`，但历史权重**按时间衰减**（建议半衰期 30 分钟） | 推理：现状的 `host_error_score` 是进程内累加且永不衰减（`api/video.rs:1550-1551`），一次网络瞬断会把一个好节点永久压到候选链末尾 |

**为什么这样比现在好**：现在是"在 UI 线程同步测 2s × 候选数"，用户点播放后有一段无反馈的冻结；改成"后台预热 + 开播只读缓存"后，起播路径上没有任何网络探测，最坏情况也只是用旧排序开播。**这是不换内核就能做的最大收益项。**

## 8.2 问题二：播放中要不要换源？什么时候换？换的时候 UI 怎么表现？

**【建议】要，但要改造成"四级阶梯"，并且最低两级是 bili-rs 现在缺的。**

阶梯（从便宜到昂贵）：

| 级 | 动作 | 代价 | bili-rs 现状 |
|---|---|---|---|
| **L0** | **重拉 play_url（同 host、新签名）** | 一次接口往返 + 一次 `open_dash` 重开（丢缓冲、保位置） | **缺失**（`url_ttl.rs` 判定函数未接线） |
| **L1** | **内核换 host**（Erika `maybe_switch_host` / `request_host_switch`） | 零缓存丢失，几十~几百 ms | **已有**，判据：双流对照 |
| **L2** | **同 URL 重开 + 保位置 + 自动续播** | 丢缓冲，~1-3s 可见 | **缺失**（现在 Error 直接跳 L3） |
| **L3** | **换 host 重开**（客户端级 `open_dash` 到下一候选） | 丢缓冲 + 20s 级可见停顿 | **已有**，但被用在第一跳 |
| **L4** | **降档** | 丢缓冲 + 画质下降 | **已有**，阈值偏激进 |

### 8.2.1 必改项：把 Error 自愈链的**第一跳**从"换 host"改成"同 URL 重开"

| 现状 | 建议 |
|---|---|
| `state == Error` → 立刻 `retry_sources[++idx]` 换到**下一个 host** 重开（`player.rs:4542-4580`） | `state == Error` → **第 1 次：同 URL 重开（L2）**；第 2 次：重拉 play_url 换签名（L0）；第 3 次：换 host（L3）；第 4 次：降档（L4）；第 5 次：`heal_exhausted` |

**依据**：PiliPlus 的等价路径只有"同 URL 重开"，而且它流畅。反过来看 bili-rs：**弱网抖动时 Error 的第一反应就是换 host，换 host 是一次新连接，新连接在弱网下更容易失败 → 连续换、连续失败 → 用户看到"自己暂停 + 提示条"**。把第一跳改成"最便宜且最可能成功"的同 URL 重开，能直接消掉绝大部分抖动触发的换源。

**实现要点（Rust 侧，不需要改内核）**：
- 新增字段 `heal_step: AtomicU32`（0..=4），`Error` 时 `fetch_add(1)`。
- 重开同一 URL 就是 `p.open_dash(&same_v, &same_a)` —— **不需要任何内核改动**。
- 关键不变量：重开前把 `last_good_pos_ms` 写进 `heal_resume_pos_ms`（已有），Ready 后**先 seek 后 play**（已有，`player.rs:4734-4743` 的注释解释了顺序敏感性）。
- `heal_step` 在"播放稳定 60s"后归零（否则一次网络抖动会把阶梯永久停在 L3）。

### 8.2.2 必改项：补 L0 —— URL 过期/403 的处理

| 现状 | 建议 |
|---|---|
| 播到 2 小时后全线 403；自愈链三跳都是同一个签名，全部 403，链耗尽停在 Error | ①**提前 120s 主动重拉**：`deadline_ms_expiring()` 接进 500ms 轮询（`url_ttl.rs:57` 的 `REFRESH_LEAD_SECS = 120` 就是为这个写的）；②**403 通道**：任何一跳拿到 403 → 直接跳到 L0 |

**依据**：PiliPlus 不处理 deadline（因为它一条流只有一个请求，过期后重开即可），bili-rs 的 256KB 分段模型会放大这个缺口（`url_ttl.rs:44-49` 的注释把这点讲得很清楚）。**这是 bili-rs 体系里唯一会导致"播到一半必然失败"的硬伤，优先级应高于所有调参。**

**内核依赖**：无。重拉 play_url 是接口层，重开是宿主层 `open_dash`。（唯一需要的是"播放中后台重拉 + 原位续播"这条新路径的接线。）

### 8.2.3 必改项：提示条的触发面与超时

| 现状 | 建议 |
|---|---|
| 提示由策略显示（「网络较慢，正在缓冲，稍后自动继续播放…可降低画质或更换 CDN 镜像」），清除条件是 `recovered_ticks >= 10 tick`。**若供给一直不恢复，这条提示会一直挂在底部** | ①加 `notice_since_ms`，**最长 6s 自动淡出**（与恢复无关）；②显示条件收紧为"`supply < 0.5 × demand` **且** `buffer_sec < 2s` 持续 **5s**"；③**只在"换源真的成功且位置已恢复"时**才显示换源类文案；④文案删掉"退回官方源"这类听起来像降级的表达 |
| 「所选镜像多次失败，本视频已临时改用官方源播放」 | 改成中性表述，如「已切换到更稳定的线路」，并且**只在成功续播后**显示（现在是"决定要重拉"时就挂上，`player.rs:3624-3626`） |

**依据**：PiliPlus 的最重提示是 500ms 的 toast，且只在"确实没起来（`isBuffering && buffered==0`）"时才出现（`controller.dart:993-997`）。用户抱怨的"长时间卡在切源提示上"在 bili-rs 侧有明确的代码成因：**提示的清除依赖"供给恢复"，而不是"时间到"**。

### 8.2.4 换源时 UI 怎么表现（统一规范）

| 事件 | UI | 时长 | 依据 |
|---|---|---|---|
| 内核换 host（L1） | **什么都不显示** | — | PiliPlus 零缓存丢失的等价操作不提示 |
| 同 URL 重开（L2） | 播放器内**保留最后一帧**，右下角小转圈；不弹胶囊、不改 `is_playing` | ≤3s | PiliPlus：`keep-open=yes` + 中央转圈 + 缓冲秒数；**关键：不要像现在那样设 `is_playing = false`**（`player.rs:4606,4624`），那在控制条上视觉等价于"暂停" |
| 换 host 重开（L3） | 同上 + 结束后**可选**一条 500ms 轻提示（默认关） | — | 同上 |
| 重拉签名（L0） | 同上（用户视角与 L2 无差别） | — | 推理 |
| 降档（L4） | 保留现有「网速不足，自动降到 720P」类提示，3s 自动消失 | 3s | 推理：降档是"用户会注意到画质变了"的事件，必须解释，但不必常驻 |
| 极差网络（提示） | 底部胶囊，**6s 自动淡出**，不遮挡控制条、不吃点击 | 6s | 本设计 8.2.3 |

### 8.2.5 明确**不建议**做的

| 项 | 原因 |
|---|---|
| 照搬 PiliPlus 的"完全不换源" | 内核无缝换 host 是 bili-rs 相对 PiliPlus 的**能力优势**（零缓存丢失），应当保留，只是"何时触发"要更保守。已由既有报告 `research_report_cdn_switch_vs_piliplus.md` §6.3 论证 |
| 删掉 ABR 升降档 | PiliPlus 没有 ABR 是"没做"不是"做对了"。建议**保留但大幅降频**（见 8.3） |
| 播放中做"多候选轮换" | 现状的候选链在 TF 直链下会退化成同一条 URL（`replace_mirror_host` 对 `/v1/resource/` 原样返回，`api/video.rs:1603-1606`），轮换等于空转。**先修候选多样性**（检测"候选取值后是否同 URL"，同 URL 只保留 1 个候选并提示配置问题），再谈轮换 |
| 起播前测 21 个 CDN 选最快的 | 20 项 × 8MB = 160MB 起播流量，且串行要几分钟。PiliPlus 这么干是因为它把测速当"给人看的对比表" |

## 8.3 问题三：网速差怎么办？网速极差怎么办？

| 场景 | 定义（bili-rs 现有信号可算） | 建议动作 | 依据 |
|---|---|---|---|
| **健康** | `supply ≥ 1.0 × demand` | 不做任何事（`Hold`） | PiliPlus：`ratio ≈ 1.0` 是稳态，不该触发任何动作 |
| **偏慢** | `0.6 × demand ≤ supply < 1.0 × demand` 持续 | **只加深缓冲，不动作**：`read_ahead` 4MiB → 8MiB（`MediaRequest::with_http_read_ahead_bytes`，**内核已支持，宿主未用**，Erika `core.rs:259-266`）；音频保持 2MiB | PiliPlus 的对策就是"缓冲够深、等得起"（16s/4MB + 10.7s 防抖）。bili-rs 当前 0.6× 就开始累计 starving（`policy.rs:26`），3s 就降档 |
| **慢（真饥饿）** | `supply < 0.6 × demand` **且** `buffer_sec < 2s` 持续 **≥5s** | 顺序：L0 → L1 → L4（降档）。**降档前必须先试 L0/L1** | 推理 + PiliPlus：它的 `demuxer-hysteresis-secs=10.667` 明确就是为了"不要在水位阈值附近来回抖"；bili-rs 的 `STARVE_TICKS=6`（3s）明显更抖 |
| **极差（枯竭）** | `supply < 0.4 × demand` **且** `buffer_sec < 1s` 持续 **≥10s**；或位置冻结 | L4 降档（一次跳到能覆盖的最高档，不逐档试探）+ 底部提示「网络较慢…」6s 自动消失 | 现状的 `downshift_target` 已经是"一次跳到位"（`policy.rs:238-258`），这点做对了，保留 |
| **无供给** | `supply < SUPPLY_DEAD_BPS (8KB/s)` 且位置冻结 20s | `ReopenFrozen`（但要先做 L0 一次） | `policy.rs:74-81,346-351` 已有；补 L0 前置 |
| **升档（恢复）** | `supply ≥ 1.3 × demand` 且 `buffer_sec ≥ 12s` | **降频**：`HEALTHY_TICKS 60 (30s) → 120 (60s)`；`UPSHIFT_COOLDOWN 120s → 300s` | PiliPlus **完全不升档**。每次升档 = 一次重开 = 丢缓冲，对"从头到尾流畅"是净负面。要保留是为了高码率用户的画质收益 |
| **多连接聚合反噬** | 总吞吐 < 单连接吞吐 | 内核侧把并行预取从 2 降到 1，观察 | 【推断/待实验】既有报告 §4.2 第四条：若限速是 per-IP 而非 per-connection，2 段并发是纯负收益。**需要先做"恒定速率裸下载 vs 播放吞吐"对照实验**（同报告 §5.1） |

### 8.3.1 缓冲相关参数的目标值（宿主可设的部分）

| 参数 | 现状 | 建议 | 落地方式 | 依据 |
|---|---|---|---|---|
| 视频 read-ahead | 4MiB（Erika 默认，宿主未设） | **健康 4MiB / 偏慢 8MiB / 极差 16MiB** | `MediaRequest::with_http_read_ahead_bytes()`（宿主每次 open 可设，**零内核改动**） | PiliPlus `demuxer-max-bytes=4MiB` 是"最小"而非"最优"；1080P 4MiB ≈ 11s，8MiB ≈ 22s |
| 后向缓冲 | 4MiB（Erika 默认） | 保持 | `ERIKA_HTTP_BACK_BYTES` 或等价 API | PiliPlus 后向也是 4MiB |
| 音频 read-ahead | 2MiB | 保持 2MiB | 同上 | Erika 的 `AUDIO_DEFAULT_READ_AHEAD_BYTES` 是专门调过的 |
| 预取段大小 | 256KB | 保持 | Erika `SEEK_PREFETCH_SEGMENT_BYTES` | Erika `source.rs:1808-1814` 的注释解释了为什么不能变大 |
| 饥饿判定窗口 | 3s（6 tick） | **5s（10 tick）** | `policy.rs:39` | 对照 PiliPlus 的 10.7s 防抖 |
| 起播门槛 | 1 秒码率 / 2.5s 兜底 | **保持**（已经很接近 PiliPlus 的"无门槛"） | `player.rs:4751-4797` | 该段注释记录了从 8s 砍到 1s 的实测依据 |
| 提示显示阈值 | `is_starving` 即显示 | **`supply < 0.5×demand` 且 `buffer<2s` 持续 5s** + 6s 自动淡出 | `policy.rs:396-398` | 见 8.2.3 |

## 8.4 状态机 / 决策表（可直接翻译成 Rust 的 `match`）

### 8.4.1 输入信号（全部至少可在宿主侧算出）

| 信号 | 现状 | 说明 |
|---|---|---|
| `diag_trusted` | 有 | 多窗口/直播并存时诊断槽不可信 → 一律 Hold |
| `playing`, `seek_locked` | 有 | |
| `supply_bps`, `demand_bps` | 有 | 供给来自 Erika `est_bps`（字节/s）× 8 |
| `buffer_sec` | 有 | `video.window_bytes / (video_demand_bps/8)` |
| `video.stalled_sec`, `audio.stalled_sec` | 有 | 双流对照 |
| `frozen_ticks` | 有 | 位置冻结 tick 数 |
| `candidate_count` | 有 | <2 时换 host 直接跳过 |
| `since_open_sec` | 有 | 爬坡宽限，10s |
| `since_switch_ms / since_downshift_ms / since_upshift_ms / since_reopen_ms` | 有 | 四档冷却 |
| **`heal_step`** | **新增** | 0=正常，1=已同源重开，2=已重拉签名，3=已换 host，4=已降档；稳定播放 60s 归零 |
| **`deadline_left_sec`** | **新增（判定函数已有）** | `url_ttl::earliest_deadline_ms()` |
| **`http_403_seen`** | **新增** | 任何一次拉流拿到 403 |
| **`notice_since_ms`** | **新增** | 提示条已显示时长 |

### 8.4.2 决策表（按优先级从上到下，第一条命中即返回）

| # | 输入（全部满足） | 输出动作 | 依据 | 需改内核？ |
|---|---|---|---|---|
| 0 | `!diag_trusted` 或 `!playing` 或 `seek_locked` | `Hold` | 现状，保留 | 否 |
| 1 | `notice_active && notice_since_ms >= 6000` | `DismissNotice`（**新增动作**） | 【建议】修"提示条永久挂屏" | 否 |
| 2 | `http_403_seen` 或 `deadline_left_sec <= 120` | `ReloadUrl { keep_host: true }`（L0） | 【建议】补 2 小时失效硬伤；`url_ttl.rs:57` 的 120s 就是为此写的 | 否 |
| 3 | `frozen_ticks >= 40 (20s) && supply < 8KB/s && since_reopen >= 120s && heal_step <= 1` | `ReopenSameUrl`（L2） | 【建议】把"最便宜的重开"放在换源之前（PiliPlus 唯一的恢复动作就是它） | 否 |
| 4 | `heal_step >= 2 && frozen_ticks >= 40 && supply < 8KB/s && since_reopen >= 120s` | `ReopenFrozen`（L3，换 host） | 现状 `ReopenFrozen`；阶梯化后只在 L0/L2 都无效时才用 | 否 |
| 5 | `candidate_count >= 2 && since_open >= 10s && video.stalled_sec >= 9 && audio.stalled_sec < 2 && since_switch >= 10s` | `SwitchHost { note_host_error: true }` | 现状，**保留**（内核零缓存丢失，是全系统最便宜的"换整条链路"手段） | 否（Erika 已有） |
| 6 | `auto_quality && supply < 0.4×demand && buffer_sec < 1.0 && starving_ticks >= 20 (10s) && since_downshift >= 60s && since_upshift >= 20s` | `Downshift { to_qn }`（L4） | 现状阈值太松（0.6×/2s/3s），收紧到极差才降；一次跳到位保留 | 否 |
| 7 | `auto_quality && supply >= 1.3×demand && buffer_sec >= 12 && healthy_ticks >= 120 (60s) && since_downshift >= 120s && since_upshift >= 300s` | `Upshift { to_qn }` | 降频（PiliPlus 完全不升档） | 否 |
| 8 | `supply < 0.5×demand && buffer_sec < 2.0 && starving_ticks >= 10 (5s) && !notice_active` | `NotifySlow { clear: false }` | 收紧触发面 + 自动淡出 | 否 |
| 9 | `notice_active && recovered_ticks >= 20 (10s)` | `NotifySlow { clear: true }` | 现状 5s → 10s（避免闪一下又出现） | 否 |
| 10 | 其他 | `Hold` | 绝大多数 tick 的正确答案 | 否 |

**`heal_step` 语义（避免与 §8.2 的 L 级混淆）**：`0` = 尚未自愈；`1` = 已做过同源重开（L2）→ 第 3 行仍允许再来一次（**同源重开最多 2 次**）；`2` = 已重拉签名（L0）→ 第 4 行起才可以换 host（L3）；`3` = 已换 host；`4` = 已降档。**任何一级成功续播且稳定播放 60s 后 `heal_step` 归零**，否则一次网络抖动会把阶梯永久停在 L3。

**【建议】决策表的实现形态**：直接扩展现有 `policy::decide`（`src/playback/policy.rs:331`）——它是纯函数 + 表驱动单测（`:408-770`），加信号与动作的成本最低，且能继续用现有测试框架守住不变量。

**【建议】新增动作的 Rust 签名**：

```rust
pub enum Action {
    Hold,
    SwitchHost { note_host_error: bool },   // 已有：内核换 host
    ReopenSameUrl,                          // 新增：同 URL 重开（L2），保位置续播
    ReloadUrl { keep_host: bool },          // 新增：重拉 play_url（L0/L1 签名刷新）
    Downshift { to_qn: u64 },               // 已有
    Upshift { to_qn: u64 },                 // 已有
    ReopenFrozen,                           // 已有：换 host 重开（L3）
    NotifySlow { clear: bool },             // 已有
    DismissNotice,                          // 新增：提示超时淡出
}
```

## 8.5 逐条"为什么比现在好"对照表

| # | 改动 | 现状问题 | 改后收益 | 依据来源 | 内核依赖 |
|---|---|---|---|---|---|
| 1 | 测速移出 UI 线程（预热 + 开播只读缓存） | 点播放后同步测 2s×N，界面无反馈 | 起播零探测延迟 | PiliPlus 从不测速（基线） | **无** |
| 2 | 测速口径改"首包后计时 + 按码率自适应样本" | 64KB/2s 数字含建连，慢网下全是噪声（测的是 RTT） | 排序更准，弱网下不再把好节点排末尾 | PiliNara 的明确改良 | **无** |
| 3 | 测速缓存改 host 粒度 + TTL 5min | 现在 key 含签名，命中率≈0，等于每次都测 | 跨视频复用、自愈不再重复测 | 【推理】+ 代码注释自认 | **无** |
| 4 | Error 第一跳改"同 URL 重开" | 抖动 → 立刻换 host → 新连接也失败 → 连环 | 弱网下的换源次数大幅下降 | PiliPlus 唯一恢复路径 | **无** |
| 5 | 补 L0（提前 120s 重拉签名 / 403 通道） | 长视频播到 2 小时必然全线 403，自愈链空转 | 消除唯一的"必然失败" | 【建议】+ `url_ttl.rs` 已有判定 | **无** |
| 6 | 提示条 6s 自动淡出 + 触发面收紧 | 清除依赖"供给恢复"，弱网下永久挂屏 | 直接消除"长时间卡在切源提示" | PiliPlus 提示最长 500ms | **无** |
| 7 | 换源期间不置 `is_playing = false` | 控制条视觉上等价于"暂停" | 消除"自己暂停"的观感 | PiliPlus 从不自动 pause | **无** |
| 8 | 偏慢（0.6×~1.0×）时只加深缓冲、不动作 | 3s 就降档 = 一次重开 = 丢缓冲，越降越卡 | 稳态不折腾 | PiliPlus 靠 16s/4MB + 10.7s 防抖 | 缓冲深度：**宿主可设**（`MediaRequest::with_http_read_ahead_bytes`）；防抖阈值：**需内核提供** |
| 9 | 升档大幅降频（30s→60s，冷却 120s→300s） | 每次升档 = 重开 = 丢缓冲 | 减少一次可见停顿 | PiliPlus 完全不升档 | **无** |
| 10 | 候选多样性检测（替换后同 URL 只保留 1 个） | TF 直链下三候选塌缩成一条，换 host 形同虚设且无诊断 | 避免"宣称换源、实际没换" | 既有报告 §4.3 | **无** |
| 11 | 单连接读取模型 | 256KB 分段 + 2 并发，对 CDN 像"下载器" | 可能从根本上减少限速 | 既有报告 §4.2 第一/四条 | **需内核**（架构级，不建议短期动） |
| 12 | 分片级重试 `seg_max_retry=5` 等价能力 | Erika 无 lavf 参数透传 | 弱网自愈且不打扰用户 | PiliPlus | **需内核** |
| 13 | 缓冲防抖（`demuxer-hysteresis-secs` 等价） | Erika `PLAYBACK_STARVATION_GRACE` 硬编码 500ms（`core.rs:33`） | 减少"缓冲中"反复进出 | PiliPlus 的 10.667s | **需内核** |

## 8.6 【重点标注】不换播放内核就能落地的清单

以下全部只改 bili-rs（宿主侧），**不动 Erika**，且都有明确的落点：

| 优先级 | 项 | 落点 |
|---|---|---|
| **P0** | Error 自愈阶梯化（L2 → L0 → L3 → L4），第一跳同 URL 重开 | `src/window/player.rs:4520-4626` |
| **P0** | 提示条 6s 自动淡出 + 触发面收紧 + 换源期间不置 `is_playing=false` | `player.rs:5461-5469`、`:4606,4624`；`policy.rs:396-404` |
| **P0** | 接上 URL TTL（提前 120s 重拉 / 403 通道） | `src/playback/url_ttl.rs`（判定已就绪）+ 500ms 轮询 |
| **P1** | 测速移出 UI 线程（预热 + 只读缓存 + host 粒度缓存 + 5min TTL） | `src/playback/mod.rs:182,312-378` |
| **P1** | 测速口径：首包后计时 + 自适应样本（`min(2MB, 2s 码率)` / 5s 截止） | `src/playback/mod.rs:236-281` |
| **P1** | 缓冲深度按网络状态动态设（4/8/16MiB） | `src/playback/mod.rs:415-427` 用 `MediaRequest::with_http_read_ahead_bytes`（Erika `core.rs:259-266` 已公开） |
| **P1** | 阈值阶梯：`STARVE_TICKS 6→10`、降档收紧到 `0.4×/1s/10s`、升档降频到 `120 tick / 300s` | `src/playback/policy.rs:39,26,33,41,62` |
| **P1** | 候选多样性检测（替换后同 URL 去重 + 诊断告警） | `src/playback/mod.rs:312-323` |
| **P2** | 手动"重载当前源 / 换到下一候选"按钮 | 播放器菜单（现在只有诊断浮窗只读显示"N/M 候选"，`player.rs:6298`） |
| **P2** | 节点表 / 自定义 host / 区域选择（PiliNara 那套） | 新增模块，参考 `cdn_node_store.dart` 的白名单校验与三源回退 |
| **P2** | 失败计分时间衰减（半衰期 30min） | `src/api/video.rs:1531-1561` |

**必须改内核才能做的**（短期不做，仅在文档中记录）：单连接顺序读取模型、分片级重试参数透传、缓冲滞后（hysteresis）阈值可配。

## 8.7 验证方法（照抄既有报告的低成本实验）

1. **恒定速率裸下载对照**（先做，决定后面所有方向）：对同一条 URL 做等速读完即丢的下载，持续几分钟。若恒定读取也掉到固定值 → 存在服务端限速；若恒定读取一直高速 → 播放中的"速度下降"是**缓冲水位驱动的正常收敛**，换源策略在应对一个不存在的问题（既有报告 §5.1）。
2. **限速压制测试**：用 Clumsy 把带宽压到 200KB/s，播 30 分钟以上的视频，开 `BILI_RS_KERNEL_TRACE=1`，从 `diag.log` 的 `[policy]` 行统计 `SwitchHost / Downshift / Upshift / Reopen*` 的**实际次数与间隔**。
3. **验收指标【建议】**：
   - 30 分钟视频、健康网络下：`Reopen*` = 0 次，`Downshift` = 0 次，提示条 = 0 次。
   - 200KB/s 限速下：换源（L3）≤ 1 次/10 分钟，提示条单次显示 ≤ 6s，**播放位置不回退、不需重新点播放**。
   - 2 小时以上视频：不出现 403 死锁（L0 生效）。
4. **对照实验**：同一台机器、同一网络，bili-rs vs PiliPlus 播同一个视频，记录"可见停顿次数 / 总停顿毫秒 / 是否出现过提示"。PiliPlus 是现成的对照组基线。

---

# 附录 A：证据索引（按文件）

## A.1 PiliPlus

| 主题 | 位置 |
|---|---|
| 测速对话框（全流程） | `lib/pages/setting/widgets/select_dialog.dart:74-270` |
| └ 触发与初始化 | `:86-115` |
| └ 样本视频 | `:131-142`（cid 196018899 / BV1fK4y1t7hj / high1080） |
| └ 串行遍历 | `:153-158` |
| └ 下载测速（8MB/15s） | `:174-213` |
| └ 分数与错误 | `:215-244` |
| 测速开关 | `lib/pages/setting/models/video_settings.dart:71-77`；`lib/utils/storage_pref.dart:446-447` |
| CDN 设置项 | `lib/pages/setting/models/video_settings.dart:58-64`、`:182-192` |
| 播放器菜单中的 CDN 设置 | `lib/pages/video/widgets/header_control.dart:511-535` |
| URL 选择 | `lib/utils/video_utils.dart:13-21,23-91` |
| 默认 CDN | `lib/utils/storage_pref.dart:279-284` |
| CDN 枚举（21 项） | `lib/models/common/video/cdn_type.dart:6-34` |
| 缓冲参数 | `lib/utils/storage_pref.dart:825-849` |
| 播放器配置 / EDL / open | `lib/plugin/pl_player/controller.dart:722-760,792-827` |
| 失败恢复（同 URL 重开） | `lib/plugin/pl_player/controller.dart:830-840,964-1017` |
| 内核固定属性 | 【依赖源码】media_kit fork `real.dart:1621-1652`（`network-timeout=5`、`seg_max_retry=5`） |
| 网络变化监听（仅 iOS） | `lib/http/init.dart:119-134,251` |

## A.2 PiliNara

| 主题 | 位置 |
|---|---|
| 测速器（2MB/5s/首包计时） | `lib/pages/setting/widgets/cdn_select_dialog.dart:62-174` |
| 对话框与全量测速 | `:278-436`（`initState` `:295-306`、`_testAll` `:319-338`、`applyCustomCDN:false` `:326-330`） |
| 自定义输入与校验 | `:438-502`；`lib/utils/video_utils.dart:44-64` |
| 节点列表数据源与白名单 | `lib/utils/cdn_node_store.dart:11-45,57-110,113-150` |
| 运营商/区域标签 | `lib/utils/cdn_node_store.dart:161-213` |
| 节点选择对话框 | `lib/pages/setting/widgets/cdn_node_dialog.dart:27-302` |
| 节点数据 | `assets/cdn_nodes.json`（14,636 B / 25 地区 / 362 host） |
| CDN URL 选择（含自定义旁路） | `lib/utils/video_utils.dart:9-13,25-42,77-161` |
| 播放失败恢复 | `lib/plugin/pl_player/controller.dart:1176-1186,1311-1369` |
| 缓冲指示器抑制 | `lib/plugin/pl_player/controller.dart:223,2226,2287,2362,2389`；`lib/plugin/pl_player/view/view.dart:2180-2211` |
| 免重开切轨（`file-local-options/vid`） | `lib/plugin/pl_player/controller.dart:2204-2250` |
| 设置项 | `lib/pages/setting/models/video_settings.dart:60-87,187-218,588-629` |
| CHANGELOG 对 CDN 功能的描述 | `CHANGELOG.md:108-111` |

## A.3 bili-rs（基线，全部只读）

| 主题 | 位置 |
|---|---|
| CDN 列表 / MAX_CDN / 持久化 | `src/api/cdn.rs:35-56,74,76-101,107-124,131-145` |
| 候选构建与测速 | `src/playback/mod.rs:182,191-195,210-221,236-281,284-299,312-378` |
| 策略常量与决策 | `src/playback/policy.rs:22-81,105-177,187-258,305-317,331-406` |
| host 失败分 | `src/api/video.rs:1531-1561` |
| 镜像替换 | `src/api/video.rs:1603-1619,1629-1635,1649-1697` |
| 自愈阶梯（现状） | `src/window/player.rs:4520-4626` |
| 自愈耗尽重拉 | `src/window/player.rs:3571-3659`；间隔 `:79` |
| 换源续播 + 起播门槛 | `src/window/player.rs:4730-4817` |
| 提示条 | `src/window/player.rs:5452-5470`、`:6658-6702` |
| URL TTL（未接线） | `src/playback/url_ttl.rs:26-42,57` |
| Player 配置（未设 read_ahead） | `src/playback/mod.rs:399-432` |

## A.4 Erika（内核能力边界）

| 能力 | 位置 | 宿主是否可用 |
|---|---|---|
| `MediaRequest::with_http_read_ahead_bytes` | `crates/erika/src/core.rs:259-266`（字段 `:189`，消费点 `playback.rs:915-921`） | **可用**，bili-rs 目前未使用 |
| 视频/音频 read-ahead 默认值 | `source.rs:1803`（4MiB）/ `:3870` | — |
| 后向缓冲默认 4MiB | `source.rs:1807` | 可设 |
| 内核无缝换 host | `source.rs:1745`（`MULTI_HOST_STALL_MS=6000`）、`:2004`（`host_epoch`）、`:2355-2381`（预取期可切换） | 已用 |
| 预取 join 上限 5~8s | `source.rs:1820,1825` | 部分可调（`ERIKA_HTTP_*`） |
| 播放饥饿宽限 500ms | `core.rs:33`（`PLAYBACK_STARVATION_GRACE`） | **不可调**（需内核改） |
| 并行预取段数（默认 2） | `source.rs:3857-3863` | 可用 `ERIKA_HTTP_PREFETCH_PARALLEL` 覆盖 |

---

# 附录 B：搜索过的关键词 与 "不存在的机制" 清单

为了明确回答"某个机制到底有没有"，以下是实际执行的搜索与结论：

| 想确认的机制 | 搜索范围 / 关键词 | 结论 |
|---|---|---|
| 首次使用自动测速 | PiliPlus 全 `lib/`：`测速\|speedTest\|SpeedTest` | **没有这个机制**（仅 3 个文件命中，全部是"设置项定义 + 对话框实现"） |
| 定时重测 | PiliPlus/PiliNara：`Timer.*测速`、`periodic` + speed | **没有这个机制** |
| 切网络后重测 | 两仓库：`Connectivity\|onConnectivityChanged` | **没有这个机制**（`init.dart:119-134` 只重置 HTTP 连接池，且仅 iOS 注册 `:251`） |
| 播放中自动换源 | PiliPlus/PiliNara 全 `lib/`：`换源\|切换源\|自动切换\|自动降级\|降清晰\|nextCdn\|fallbackUrl` | **没有这个机制**（命中都在无关上下文：小窗的"自动切换系统PiP"、设置页的"自动切换侧边栏"） |
| 播放中自动降清晰度 | 同上 + `降级\|降清晰\|自动降低` | **没有这个机制** |
| host 评分 / 上次成功节点记忆 | 两仓库：`host_score\|preferredHost\|lastGood\|successHost` | **没有这个机制** |
| 客户端卡顿检测（位置冻结 watchdog） | 两仓库播放链路：`stallDetect\|noProgress\|lastPosition` | **没有这个机制**（判据全部来自 mpv 事件） |
| 测速结果自动选最优 | `select_dialog.dart` / `cdn_select_dialog.dart` 全文 | **没有这个机制**（结果只用于显示） |
| 测速结果持久化 | 两仓库：`cdnSpeedTest` 相关的 `GStorage` 写入 | **没有这个机制**（只在内存 `ValueNotifier`） |

**这些"不存在"本身就是结论**：PiliPlus 的流畅来自"**不做**"，而不是"做得更聪明"。bili-rs 要追上它，靠的是**把主动策略的触发面收小、把恢复动作的成本降低**，而不是再加一套更复杂的换源逻辑。
