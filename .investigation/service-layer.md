# bili-rs 服务层与辅助模块调查报告

## 一、总体架构与定位

bili-rs 是 B 站 Windows 桌面客户端（基于 `windows-reactor` + WinUI 3 UI，`erika` 播放内核）。服务层封装本地依赖 **bpi-rs** crate（HTTP/API 客户端），辅助模块处理 CDN、图片缓存与二维码渲染。

**职责分层**：`Service`（服务外壳，管理 bpi 客户端与 runtime）→ 各领域服务模块（auth/video/comment/fav/live/up）→ 各 `block_on` 同步化 bpi 的 async API，向上返回简单的 `Result<T, String>`。

---

## 二、服务层如何封装 B 站 API

### 1. 单一 `Service` 门面 + 全局单例（`src/service/mod.rs`）

- `Service` 结构体只持有一个 `BpiClient`（`mod.rs:17-19`）。
- `static SERVICE: OnceLock<Service>` 进程级单例（`mod.rs:21`），`Service::init()` 在 main 启动时调用一次（`main.rs:103`），`Service::get()` 用 `expect("Service::init() not called")` 取用（`mod.rs:63`）。
- 启动时按持久化登录态注入 cookie 与 access_token，并补齐游客 buvid（`mod.rs:33-56`）：
  - 用一次性 multi_thread runtime `block_on` 完成初始化，之后弃用（`mod.rs:29-32`）。
  - `if let Some(cookie) = auth::load_cookie()` → `builder.cookie(cookie)`（`mod.rs:36-38`）。
  - `client.ensure_buvid_cookies()` 补齐 buvid3/buvid4，注释明确：写接口缺它会被 B 站风控 -352 拒绝（`mod.rs:42`）。
  - 注入 `access_token`（APP 写接口凭据），缺失时仅打印警告不阻断（`mod.rs:45-54`）。

### 2. 关键设计：每调用自建 current-thread runtime（`block_on`）

`Service::block_on`（`mod.rs:77-83`）为每个 async 任务新建一个 current-thread tokio runtime 再 `block_on`。文件头与注释给出理由：
- tokio 的 `Runtime::block_on` 不允许并发调用同一 runtime 实例，共享单 runtime 并发会导致 panic/死锁（`mod.rs:72-76`）。
- 这样多后台线程并发调用天然安全，无需全局锁。
- 每个 runtime 创建开销 ~50µs，相对网络请求可忽略。
- `reqwest::Client` 跨 runtime 共享安全（连接池线程安全）。

### 3. 请求/响应模型与错误处理模式

**错误类型**：各服务函数几乎全部返回 `Result<T, String>`（错误一律 `e.to_string()` 展平为字符串），部分内部异步函数返回 `(值, Option<String>失败原因)` 元组。上游 bpi-rs 的 `BpiError` 是丰富错误枚举（`bpi-rs/src/err/error.rs`），通过 `.map_err(|e| e.to_string())?` 被降级为字符串。

**错误语义分级**：`friendly_play_error`（`video.rs:695-716`）利用 bpi-rs 的 `semantic_error()` 契约方法，把错误归类为"需登录/需大会员/风控/无权播放/网络异常"等用户可操作提示——分级：**登录 → 大会员 → 风控 → 权限 → 网络**，末位兜底业务码。这是服务层唯一对错误做语义解构的地方，其余多为透传字符串。

**参数校验前置**：每个函数先对 `Bvid`/`Cid`/`Mid`/`RoomId` 做 newtype 解析（`video.rs:400,592,657`、`comment.rs:26-28`、`up.rs:33,54`），无效立即返回 Err，不发起网络请求。

**超时/重试策略**（分层）：
- bpi-rs 客户端默认：总超时 10s + 连接超时 10s，启动 gzip/brotli 压缩与 cookie jar（`bpi-rs/src/client.rs:87-88,102-103,205-212`）。
- **业务级重试**：MP4 直链拉流按画质 `[qn, 80, 64, 32]` 降级重试（`video.rs:739-775`），dash 无法取流时兜底。
- 前端探测客户端单例 + 3s 连接/总超时（`video.rs:950-964`）。
- CDN 测速用 5s 连接 / 12s 总超时（`video.rs:1263-1266`）。
- 直播弹幕 WS 有断线自动重连（3s 间隔，`live.rs:307-367`）。
- **没有统一的通用请求重试层**（无指数退避/自动重试中间件），重试是逐场景手写的。

---

## 三、登录流程全貌（QR 扫码 + 短信）

核心：**TV 端扫码登录（passport-tv-login）** 而非 web 扫码——TV 登录返回 `access_token`（APP 写接口登录点赞/投币必需），web 扫码只有 cookie。见 `auth.rs:50-53` 详细注释。

### 1. QR 生成 → 轮询 → 会话建立
- **生成**：`qr_generate`（`auth.rs:54-76`）用 `AppSigner::android()` 构造签名参数，调 `tv_qr_generate`，把返回的 `auth_code` 作为 `qrcode_key`；URL 经 `qr.rs::render_to_file`（`qr.rs:13-23`，qrcode crate 渲染黑底白字 PNG，最小 360px）写到 `%TEMP%/bili-rs/login-qr.png` 供 UI 显示。
- **轮询**：`qr_poll`（`auth.rs:79-108`）调 `tv_qr_poll`，成功时提取 cookie 串 + access_token 并保存/应用；失败时 `classify_tv_poll_error`（`auth.rs:110-121`）把业务码映射为状态枚举 `QrPollState`（Pending/Scanned/Success/Expired/Failed），如 86038=过期、86039/86101=未扫、86090=已扫待确认。
- **短信替代**：`sms_send_code`（`auth.rs:172-199`）+ `sms_login`（`auth.rs:202-242`），先取 buvid → app_sms_code 发码 → login_with_app_sms 换 cookie，触发人机验证时提示改用扫码。

### 2. 持久化
cookie 存 `%TEMP%\bili-rs\cookie.txt`，access_token 存 `%TEMP%\bili-rs\access_token.txt`（`auth.rs:347-358`）：
- `save_cookie`/`save_access_token` 写盘（`auth.rs:263-269,361-365`）。
- `load_cookie`/`load_access_token` 读取（`auth.rs:272-276,368-372`）。
- `apply_cookie`（`auth.rs:279-284`）调 `BpiClient::set_account_from_cookie_str` 应用到运行时 client；`apply_access_token` 调 `set_access_token`（`auth.rs:375-378`）。
- `logout`（`auth.rs:334-345`）删两个文件。
- **登录态内存缓存** `LOGGED_IN: Mutex<Option<bool>>`（`auth.rs:21-26`）：`is_logged_in` 被播放/主窗口高频调用，避免每次读文件（~500ms 轮询重渲染）；首次访问懒加载，跨线程 Mutex 保护（`auth.rs:287-296`）。

### 3. Cookie 刷新策略
源码层面**没有**看到定时刷新 cookie 的机制——服务层只在登录成功时保存/重注入。`Service::init` 启动注入一次。cookie 过期后的刷新依赖重新登录（这是调查中发现的一个缺口，见第六节）。(注：刷新 auth 状态的动态获取可能在下游其他模块，不在本次调查范围。)

---

## 四、视频服务能力（`src/service/video.rs`，1297 行）

### 1. 推荐流 + 搜索
- `feed_page`（`video.rs:37-61`）：首页推荐分页，`fresh_idx` +12/`fetch_row` +1 步进（bpi 分页约定），只保留 goto=="av" 的视频卡片。
- `search_videos`（`video.rs:67-84`）：视频搜索，返回 (结果, 总数)。
- `search_by_kind`（`video.rs:88-356`）：按 `SearchKind` 路由 6 类搜索（视频/番剧/电影/直播/用户/专栏），统一映射为 `CategorySearchItem`。
- `search_suggest`（`video.rs:359-376`）：输入联想。
- `search_hotwords`（`video.rs:379-394`）：热搜榜。

### 2. 视频详情（核心，含并发优化）
`video_detail`（`video.rs:397-536`）：view 先行 → 其余四路**并发**（`tokio::join!`）：
- 简介 desc / 相关视频 / 播放地址（首 P，DASH 优先 + MP4 兜底）/ 在线人数。
- 注释明确记录了从"5 接口全串行"重构为"view 先行 + 其余并发"的性能优化，对应播放页全屏转圈的根因（`video.rs:422-426`）。
- 返回含分 P（pages）、合集（ugc_season）、画质列表、实际画质（actual_qn）等。

### 3. 拉流/播放地址解析
- `fetch_play_stream`（`video.rs:785-935`）：DASH 双流（fnval=16+fourk）取 avc1 视频流 + 最高音质音频流，处理 mcdn 节点/backup 地址选择，双流缺失时 MP4 兜底。
- `fetch_mp4_url`（`video.rs:725-776`）：MP4 直链，按 80→64→32 降级重试。
- `play_stream_for_qn`（`video.rs:939-945`）：画质切换重新拉流。
- `apply_cdn`（`video.rs:997-1017`）+ `strip_bw`（`video.rs:1020-1036`）：播放地址应用 CDN mirror 域名替换 + 清掉非标端口 + 删除 bw 带宽限速参数。
- `probe_url`（`video.rs:955-983`）：播放前 HEAD 预探测可连接性，3s 超时，403 视为可连接。
- `cdn_speed_test`（`video.rs:1208-1297`）：下载固定样本视频流测速。

### 4. 弹幕与字幕
- `danmaku_timeline`（`video.rs:654-689`）：XML 弹幕 → Erika `DanmakuTimeline`，万级条目在后台线程解析。
- `subtitle_tracks`（`video.rs:588-618`）+ `subtitle_vtt`（`video.rs:637-648`）：字幕轨道（登录走 player_info_v2，未登录回退 dmView），下载正文渲染 WEBVTT。

### 5. 互动/账号联动（均需登录）
`video_relation`（点赞/投币/收藏状态，`video.rs:1042-1054`）、`like_video`（`video.rs:1057-1072`，注意 1=赞/2=取消的语义规避）、`coin_video`（`video.rs:1075-1087`）、`send_danmaku`（`video.rs:1091-1108`）、`favorite_video`（`video.rs:1144-1157`）、`follow_up`/`up_followed`（`video.rs:1160-1203`）、`report_watch_progress`（`video.rs:1118-1140`，fire-and-forget 后台线程上报，未登录/aid=0 跳过）。

---

## 五、直播（live.rs）与 UP 主（up.rs）服务

### 直播服务（`live.rs`，472 行）
- `live_recommend`（`live.rs:28-62`）：循环 5 页合并去重，展示足量推荐卡片。
- `live_area_list`（`live.rs:68-82`）：父分区列表（页顶 tab）。
- `live_room_by_area`（`live.rs:89-185`）：按分区拉列表，**需登录**（依赖持久化 access_token）。内部处理 B 站接口两种响应形态（code 包装 vs 裸数据），记录了"旧代码静默空列表→分区卡转圈"的根因（`live.rs:116-144`）。
- `live_room_detail`（`live.rs:189-251`）：房间公开信息 + 主播/流地址/历史弹幕**并发**拉取（`tokio::try_join!`），stream_url 仅 live_status==1 时取。
- **实时弹幕**：`start_danmaku_stream`（`live.rs:307-367`）后台专用线程维持 WebSocket，断线自动重连（3s，`DANMAKU_RECONNECT_DELAY`），`tokio::select!` 同时监听 recv 与 500ms 心跳轮询以便 stop 后快速退出（防线程泄漏）。事件经共享队列（`Arc<Mutex<VecDeque>>`）由 UI DispatcherTimer 批量 drain 消费（`live.rs:286-304`）。
- `send_live_danmaku`（`live.rs:257-268`）、`format_cmd_message`（`live.rs:373-414`）把礼物/SC/进场/上舰 cmd 格式化为可读系统文本。
- 含 1 个 `#[ignore]` 的真实网络集成测试（`live.rs:425-441`）。

### UP 主服务（`up.rs`，78 行）
- `up_space`（`up.rs:30-48`）：UP 主空间信息（昵称/头像/签名/等级）。
- `up_videos`（`up.rs:51-77`）：投稿视频列表分页（每页最大 30），`page.max(1)` 防 0。

---

## 六、CDN 测速与图片缓存实现思路

### CDN（`cdn.rs`，145 行）
- `Cdn` 结构体（name/desc/host，`cdn.rs:9-14`），`CDN_LIST` 静态定义了 20 个 mirror 域名（阿里/腾讯/华为/海外等，`cdn.rs:16-37`）。
- `find` 按 name 查，找不到回退 default（`cdn.rs:39-44`）。
- **持久化**：`%TEMP%\bili-rs\cdn.json`，`OnceLock<Mutex<String>>` 惰性初始化 + 读写文件（`cdn.rs:48-82`）。
- 同一模式重复用于**背景材质**（backdrop.json，`cdn.rs:86-112`）与**解码模式**（decode.json，"hw"/"sw"，`cdn.rs:116-145`）——三者是复制粘贴的模板代码。
- 测速逻辑实际在 `video.rs:cdn_speed_test`（应用 CDN host + 去 bw 限速 + Safari UA 下载固定样本，最多 3MB/8s，`video.rs:1284-1295`）。

### 图片缓存（`img_cache.rs`，234 行）
缓存键：URL → FNV-1a 64 hash + 扩展名（`img_cache.rs:49-60`）。文件路径 `%LOCALAPPDATA%\bili-rs\img_cache\<hex><ext>`（`cache_dir`，`img_cache.rs:28-38`）。

- **降采样**：`thumbnail_url`（`img_cache.rs:97-109`）仅对 hdslb 位图 URL 追加 `@480w_270h_1c.webp` 服务端缩略参数，体积约小 6 倍，且转换后 URL 作为缓存 key。
- **URL 归一化**：补充协议相对 `//i0...` 的 scheme（`img_cache.rs:80-87`），缓存 key/下载 URL/本地路径三者保持一致。
- **两级内存缓存**：`URI_CACHE`（URL→本地 file:// URI 结果缓存，`img_cache.rs:20`）与 `IN_FLIGHT`（在途下载去重，`img_cache.rs:25`），用 `OnceLock<Mutex<HashMap/HashSet>>`。
- **并发下载**：`ensure_cached_with`（`img_cache.rs:140-184`）后台线程 + `std::thread::scope` 6 并发工作队列（`DOWNLOAD_CONCURRENCY=6`），下载完成后 `on_done` 回调通知 UI 重渲染。
- **LRU/容量上限**：**没有**真正的 LRU，用的是"保留期清理"——启动后台线程删除超过 7 天未修改的缓存文件（`MAX_AGE_DAYS=7`，`img_cache.rs:13,212-234`）；运行中缓存只增不减。
- `local_uri`/`display_uri`（`img_cache.rs:113-135`）：命中本地秒开，未命中回退网络 URL。

---

## 七、代码质量评估

### 优点
1. **注释文化极佳**：几乎所有关键决策都有说明"为什么"，尤其 `video.rs` 各接口记录了对 mcdn/backup、bw 限速、接口响应形态等反直觉坑的排查结论（如 `video.rs:810-816`、`live.rs:116-123`）。
2. **并发优化主动**：video_detail、live_room_detail 均从串行改并发，注释记录根因与收益（`video.rs:422-426`、`live.rs:200-203`）。
3. **错误语义分级**：`friendly_play_error` + bpi 的 `semantic_error()` 契约给出用户可操作提示（`video.rs:695-716`）。
4. **防竞态意识**：图片缓存 `IN_FLIGHT` 在途去重防重复下载；播放详情主动解释共享 runtime 并发风险。
5. **僵尸资源治理**：弹幕线程用 `select!` + 500ms 心跳保证 stop 后快速退出；图片缓存启动后台清理。

### 问题与风险
1. **unwrap/expect 使用**（服务层共 14 处）：
   - `Service::get()` 与 runtime 构建的 `expect`（`mod.rs:32,39,63,81`）属"不会失败"的启动期断言，可接受但会让 panic 直接崩 GUI。
   - **`Mutex::lock().unwrap()`** 共 7 处（`auth.rs:25,289`、`live.rs:301,353`、`img_cache.rs:116,125`），若持锁的线程在持锁期间 panic 会污染锁，后续全部 panic——这是潜在风险点。
   - `png_path.parent().unwrap()`/`path.parent().unwrap()` 对 `%TEMP%` 相对取父（`auth.rs:69,265,363`、`cdn.rs:79,110,142`），理论上安全但属未防护假设。
   - `unreachable!("guard 已排除双流齐全")`（`video.rs:884`）有前置保护，合理。
   - 测试代码中的 `unwrap`/`expect`（`live.rs:450` 等）正常。
2. **复制粘贴重复码**：
   - `search_by_kind` 6 个分支大量重复的 `CategorySearchItem {..}` 构造与 `.map_err(|e| e.to_string())?` 样板（`video.rs:88-356`）。
   - cdn.rs 的 CDN/背景材质/解码模式三套持久化是同一个模式复制三分（`cdn.rs:46-145`），可抽象为一个泛型持久化 key-value。
   - `extract_tv_cookie_info` 与 `extract_cookie_str` 高度重复（`auth.rs:124-141,245-260`）。
3. **错误信息被展平成 String**：bpi 丰富的 `BpiError`/分类在服务层边界全部 `.to_string()`，丢失结构（无法在 UI 侧按错误类型分支，只能解析字符串）。
4. **魔法数字/散落常量**：MP4 降级档 `[qn,80,64,32]`（`video.rs:739`）、格式标志 `fnval=16`/`fnval=1`/`fnval=4048`（`video.rs:799,742,1218`）、字符常量如 "vivo"（`auth.rs:214`）、`SPEED_TEST_BVID/CID`（`video.rs:30-31`）。多无命名常量/注释。
5. **无通用重试/限流层**：除 MP4 降级、弹幕重连外无统一重试，超时/重试策略分散在各函数。
6. **Cookie 无刷新机制**：登录后 cookie 过期无自动刷新路径，依赖重新登录（`Service::init` 仅启动注入）。
7. **并发潜在点**：
   - `report_watch_progress` 每 15s 起一个线程（`video.rs:1118-1140`），多次触发会堆积线程。
   - `Service::block_on` 每次都新建 runtime，虽有注释说明开销可忽略，但高频调用（播放 500ms 轮询 + 图片预存）下会频繁分配 runtime。
8. **隐私/安全**：cookie 与 access_token 明文存于 `%TEMP%`（非受保护用户目录），`img_cache` 用 FNV-1a（非加密哈希）作 key 无碰撞防护（仅用于文件命名，风险低）。

---

## 八、服务能力清单表

| 服务模块 | 能力 | 主要函数 | 文件:行号 |
|---|---|---|---|
| **auth** | TV 扫码登录/轮询 | `qr_generate` / `qr_poll` | auth.rs:54 / 79 |
| | 短信登录 | `sms_send_code` / `sms_login` | auth.rs:172 / 202 |
| | 登录态管理 | `save_cookie`/`load_cookie`/`apply_cookie`/`is_logged_in`/`logout` | auth.rs:263-345 |
| | 用户信息 | `nav` | auth.rs:308 |
| **video** | 首页推荐流 | `feed_page` | video.rs:37 |
| | 多类搜索/联想/热搜 | `search_videos`/`search_by_kind`/`search_suggest`/`search_hotwords` | video.rs:67-394 |
| | 视频详情（分P/简介/相关/在线/合集/画质） | `video_detail` | video.rs:397 |
| | 拉流（DASH+MP4 兜底/降档重试/CDN 应用） | `fetch_play_stream`/`fetch_mp4_url`/`play_stream_for_qn`/`apply_cdn` | video.rs:785-1017 |
| | 播放地址预探测 | `probe_url` | video.rs:955 |
| | 弹幕时间线/发送 | `danmaku_timeline`/`send_danmaku` | video.rs:654 / 1091 |
| | 字幕轨道/VTT | `subtitle_tracks`/`subtitle_vtt` | video.rs:588 / 637 |
| | 点赞/投币/收藏/关注 | `like_video`/`coin_video`/`favorite_video`/`follow_up` | video.rs:1057-1180 |
| | 观看进度云上报 | `report_watch_progress` | video.rs:1118 |
| **comment** | 评论列表/二级回复/发表 | `list`/`replies`/`add` | comment.rs:31/58/84 |
| **fav** | 收藏夹/列表 | `fav_folders`/`fav_folder_videos` | fav.rs:14 / 38 |
| | 云历史/稍后再看 | `history_list`/`toview_list`/`add_toview` | fav.rs:73 / 117 / 143 |
| **live** | 推荐/分区/详情 | `live_recommend`/`live_area_list`/`live_room_by_area`/`live_room_detail` | live.rs:28-251 |
| | 实时弹幕 WS（自动重连） | `start_danmaku_stream`/`send_live_danmaku` | live.rs:307 / 257 |
| **up** | UP 空间/投稿 | `up_space`/`up_videos` | up.rs:30 / 51 |
| **cdn** | CDN 列表/选择/持久化 | `find`/`current`/`select` + 背景/解码 | cdn.rs:39-145 |
| **video (测速)** | CDN 带宽测速 | `cdn_speed_test` | video.rs:1208 |
| **img_cache** | 封面降采样磁盘缓存 | `ensure_cached_with`/`local_uri`/`display_uri`/`cleanup` | img_cache.rs:140-234 |
| **qr** | 二维码 PNG 渲染 | `render_to_file` | qr.rs:13 |

---

## 九、核心文件引用（行号）

- 服务外壳/runtime：`src/service/mod.rs:17-83`
- 登录/持久化：`src/service/auth.rs:54-108,263-378`
- 视频（详情并发/拉流/搜索/CDN）：`src/service/video.rs:397-536,785-1037,1208-1297`
- 直播（弹幕流/分区）：`src/service/live.rs:186-367`
- 收藏/历史：`src/service/fav.rs:38-140`
- 评论：`src/service/comment.rs:31-103`
- UP 主：`src/service/up.rs:30-77`
- CDN 列表/持久化：`src/cdn.rs:16-37,48-145`
- 图片缓存：`src/img_cache.rs:13,49-60,97-234`
- 二维码：`src/qr.rs:13-23`
- 错误语义契约（bpi-rs）：`D:\Projects\bpi-rs\src\err\error.rs:274-381`
- 客户端超时（bpi-rs）：`D:\Projects\bpi-rs\src\client.rs:87-88,205-212`
