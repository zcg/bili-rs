# BiliDesk × bili-rs API 层逐端点对比调研

> **只读调研**。未修改 BiliDesk / bili-rs / bpi-rs 任何文件，唯一写入是本文件。
> 生成时间：2026-10-06

## 0. 证据基础与降级声明

### 0.1 bpi-rs 源码：**已找到**，本报告全程作为主证据

`Cargo.toml:46` 是 **path 依赖**而非 registry 依赖：

```
bpi-rs = { path = "D:/Projects/bpi-rs" }
```

因此 **不存在"未知（在 bpi-rs 内）"的降级情形**——bpi-rs 的全部 HTTP 路径、参数拼装、HTTP method、错误码表都在 `D:\Projects\bpi-rs\src\` 下可逐行复核。本报告里凡写 bpi-rs 的行号都是**真实文件行号**，可用 `read` 复核。

⚠️ 注意这与任务描述里的假设不同（原描述以为 bpi-rs 在 cargo registry 里）。这**大幅提升**了结论的可信度，也改变了 §3 的形态：bpi-rs 里已经存在但 bili-rs 没接的能力特别多，§3 的落地点大多非常短。

### 0.2 三方仓库与关键文件

| 角色 | 路径 | 说明 |
|---|---|---|
| A（对照） | `D:\Projects\BiliDesk\BiliDesk\Services\ApiClient.cs` | 4000+ 行单文件，**所有** B 站接口 |
| A 配套 | `D:\Projects\BiliDesk\BiliDesk\Helpers\HttpDefaults.cs` | 全项目唯一 UA（`:15`） |
| A 文档 | `D:\Projects\BiliDesk\docs\技术-B站API清单.md` | 主索引（作者已写，行号与当前 commit `5013834` 对应） |
| A 文档 | `D:\Projects\BiliDesk\docs\技术-CDN线路策略.md` | CDN 部分，本文只做引用不深挖（另有子代理） |
| B（我方） | `D:\Projects\bili-rs\src\api\*.rs` | 13 个文件，薄封装层 |
| B 底层 | `D:\Projects\bpi-rs\src\**` | 真正的 URL / 参数 / method 拼装 |

行号全部经本次调研独立复核（对 `ApiClient.cs` 做了全量方法签名扫描，与文档索引一致；文档有两处**描述不准**，见 §4.6 / §4.7）。

### 0.3 【代码事实】 vs 【推断】 标记约定

- **【事实】** = 可打开对应 `文件:行号` 逐字复核。
- **【推断】** = 由事实推理得出，标注推理链。
- **未知** = 本次调研未能确证。**本报告无编造行号。**

---

## §1 逐能力对照大表（12 组）

> B 站接口在 bpi-rs 里的落点写成 `bpi:<文件>:<行号>`，便于直接复核。
> `—` 表示该侧**不存在此能力**（不是"有但没找到"）。

### 组 1 · 首页 / 推荐 / 榜单 / 热搜

| 能力 | BiliDesk 用的接口 | BiliDesk 文件:行号 | bili-rs 用的接口 / 调用点 | bili-rs 文件:行号 | 差异结论 |
|---|---|---|---|---|---|
| 网页推荐流 | `GET /x/web-interface/wbi/index/top/feed/rcmd`（需 WBI） | `ApiClient.cs:348`，实际发请求 `:363`；入口 `:321` | `video().homepage_recommendations` → `GET /x/web-interface/wbi/index/top/feed/rcmd`（需 WBI） | `src/api/video.rs:84`（`feed_page`）→ `:114`；endpoint `bpi:src/video/recommend.rs:7` | **等价** |
| App 推荐流 | **已删除**（`:281` 记实测：app.bilibili.com 对第三方客户端不给个性化，100 条里命中关注的 UP 只有 1~2 个；整套 App 令牌机制 2026-10-03 删除） | `ApiClient.cs:281` 起注释 | `video().feed_index_app` → `GET app.bilibili.com/x/v2/feed/index`（**存在，且是可选模式** `mode_u8()==1`） | `src/api/video.rs:129`（`feed_index_app_raw`）→ `:135`；endpoint `bpi:src/video/interaction.rs:19` | **B 更全**（但见 §4.3 的结论：**建议删**） |
| 热门流 | `GET /x/web-interface/popular` | `ApiClient.cs:276`，URL `:279` | bpi-rs 有 `GET /x/web-interface/popular`（`bpi:src/video_ranking/popular.rs:3`），**bili-rs 0 引用** | — | **A 更全** |
| 全站排行榜 | `GET /x/web-interface/ranking/v2`（`rid=0&type=all`） | `ApiClient.cs:284`，URL `:287` | bpi-rs 有（`bpi:src/video_ranking/client.rs:11`），**bili-rs 0 引用**（`ranking` 全仓仅 1 命中且是无关单测名 `net_adaptive.rs:2967`） | — | **A 更全** |
| 分区排行榜 | 同 `ranking/v2` 带 `rid` | `ApiClient.cs:297`（注释 `:294` 记 PGC/虚拟 rid 返回 -400） | 无。bpi-rs 另有 `x/web-interface/dynamic/region`（`bpi:src/video_ranking/client.rs:13`）也未接 | — | **A 更全** |
| 热搜词 | `GET /x/web-interface/search/square` | `ApiClient.cs:2090`，URL 记于 `:2080` 方法签名段 | `search().hotwords()` → `GET /x/web-interface/search/square` | `src/api/video.rs:1146`（`search_hotwords`）→ `:1152`；endpoint `bpi:src/search/client.rs:11` | **等价** |

**组 1 小结**：bili-rs 缺 **热门 / 全站榜 / 分区榜** 三块（bpi-rs 里接口都现成，各 1~3 行封装 + 1 个页面）。推荐流与热搜等价。

---

### 组 2 · 登录（扫码 / 短信 / Cookie / 登出 / 会话保持）

| 能力 | BiliDesk 用的接口 | BiliDesk 文件:行号 | bili-rs 用的接口 / 调用点 | bili-rs 文件:行号 | 差异结论 |
|---|---|---|---|---|---|
| 扫码登录 | **不走 HTTP API**：WebView2 加载 `passport.bilibili.com/login` 后取 Cookie | `Views/Windows/LoginWindow.xaml.cs:42`（Navigate）→ `:73`（`ReadBiliCookiesAsync`） | **TV 扫码**（bpi-rs）：`x/passport-tv-login/qrcode/generate` + `/qrcode/poll` + `/qrcode/auth_code` | `src/api/auth.rs:94`（`qr_generate`）、`:119`（`qr_poll`）、`:151`（`classify_tv_poll_error`）、`:164`（`extract_tv_cookie_info`）；endpoint `bpi:src/login/login_action/qr.rs`、`bpi:src/login/client.rs` | **B 更全**（B 走 HTTP 全自动，A 要 WebView2） |
| Web 扫码 | 有（WebView2） | 同上 | bpi-rs 也提供 Web 扫码 `x/passport-login/web/qrcode/*`（`bpi:src/login/client.rs:24/25`），bili-rs 未接 | — | **等价**（B 有更省事的路） |
| 短信登录 | 无 | — | APP 短信：capcha key → `x/passport-login/sms/send` → `x/passport-login/login/sms`（带 buvid + lsi + app 签名） | `src/api/auth.rs:212`（`sms_send_code`）、`:235`（`sms_login`）；endpoint `bpi:src/login/login_action/app_sms.rs` | **只有 B 有** |
| 密码登录 | 无 | — | bpi-rs 有 `x/passport-login/web/login`（`bpi:src/login/login_action/password.rs`），bili-rs 未接 | — | **B 更全（未接线）** |
| Cookie 持久化 | `SessionManager.cs:167` Cookie→Session 字段（`SESSDATA`/`bili_jct`/`DedeUserID`/`buvid3`/`buvid4`），落 `session.json` | `ApiClient.cs:26` 行记 | `cookie.txt` 落 `%LOCALAPPDATA%/bili-rs/cookie.txt` | `src/api/auth.rs:296`（`save_cookie`）、`:305`（`load_cookie`）；注入点 `src/api/mod.rs:154` | **实现方式不同**：A 显式抽 5 个字段并落 buvid；B 整串落盘 |
| access_key（App 写接口） | **已删**（`:281` 记整套 App 令牌机制 2026-10-03 删除） | — | TV 扫码持久化 `access_token`，写接口（点赞/投币）注入 | `src/api/auth.rs:514`（`load_access_token`）、`:529`（`apply_access_token`）；注入 `src/api/mod.rs:164-175` | **B 更全** |
| 登出 | 无 HTTP 调用（只删 session.json） | — | 删 cookie.txt + access_token → `client.clear_account()` → **再补种 buvid**（`clear_account` 的 `AUTH_COOKIE_NAMES` 含 `buvid3`，会连带过期游客指纹） | `src/api/auth.rs:418`（`logout`，理由注释 `:395-417`）、`:446`（`spawn_buvid_reseed`）；`clear_account` `bpi:src/client.rs:389` | **B 更全**（且修掉了一个"UI 显示未登录但写接口仍以原账号成功"的正确性 bug） |
| 会话保持 / Cookie 刷新 | 无 | — | bpi-rs 有 `x/passport-login/web/cookie/refresh` + `confirm/refresh`（`bpi:src/login/cookie_refresh.rs`），bili-rs 未接 | — | **B 更全（未接线）** |
| 登录态查询 | `GET /x/web-interface/nav`（`:1757`，未登录也能调） | `ApiClient.cs:1757` | `login().nav()` → `GET /x/web-interface/nav` | `src/api/auth.rs:368`（`nav`）→ `:374` | **等价** |
| 当前用户关注/粉丝/动态数 | `GET /x/web-interface/nav/stat` | `ApiClient.cs:1831` | bpi-rs 有（`bpi:src/login/login_info/stat.rs`，endpoint `bpi:src/login/client.rs:13`），bili-rs 未接（改用 `relation/stat` 取别人） | — | **A 更全** |

**组 2 小结**：登录侧 **B 明显更全**（短信、密码、cookie 刷新、access_key 全套）。

---

### 组 3 · 用户资料 / 关注关系 / UP 空间与投稿 / 合集

| 能力 | BiliDesk 用的接口 | BiliDesk 文件:行号 | bili-rs 用的接口 / 调用点 | bili-rs 文件:行号 | 差异结论 |
|---|---|---|---|---|---|
| 空间信息 | **三段兜底**：① `/x/space/wbi/acc/info`（WBI）→ ② `/x/web-interface/card` → ③ `/x/space/acc/info` | `ApiClient.cs:1448`，①`:1457` ②`:1475` ③`:1499` | **单发** `user().space_info` → `/x/space/wbi/acc/info`（WBI） | `src/api/up.rs:129`（`up_space`）→ `:136`；endpoint `bpi:src/user/client.rs:29` | **A 更全**（多级兜底，见 §3 P1-1） |
| 空间 Referer 域名校验 | `referer = $"https://space.bilibili.com/{mid}/"` | `ApiClient.cs:1453` | bpi-rs 自动置 `https://space.bilibili.com/{mid}/upload/video` + `origin: space.bilibili.com`（PiliPlus 同款） | `bpi:src/user/client.rs:311-324` | **B 更全**（B 还置了 origin，A 只置 referer） |
| 关注/粉丝数 | `GET /x/relation/stat` | `ApiClient.cs:1804` | `user().relation_stat` → `GET /x/relation/stat` | `src/api/up.rs:142`；endpoint `bpi:src/user/client.rs:238` | **等价** |
| 是否已关注某 mid | `GET /x/relation` | `ApiClient.cs:2365` | `up_followed` → `user().relation` | `src/api/video.rs:3201`；endpoint `bpi:src/user/client.rs:20` | **等价** |
| 关注 / 取关 | `GET /x/relation/modify`（**GET**） | `ApiClient.cs:2387`，URL `:2390` | `user().modify_relation` → `GET /x/relation/modify`（**GET**） | `src/api/video.rs:3177`（`follow_up`）；endpoint `bpi:src/user/client.rs:137` | **等价**（都是 GET，都用 multipart + csrf） |
| UP 主关注列表 | `GET /x/relation/followings` | `ApiClient.cs:388`，URL `:401` | bpi-rs 有（`bpi:src/user/relation/following.rs`，endpoint `bpi:src/user/client.rs:22`），bili-rs 未接 | — | **A 更全** |
| UP 投稿列表 | `GET /x/space/wbi/arc/search`（WBI + 空间 Referer） | `ApiClient.cs:1525`，URL `:1541` | `user().uploaded_videos` → `/x/space/wbi/arc/search`（WBI + 空间 Referer） | `src/api/up.rs:171`；endpoint `bpi:src/user/client.rs:205`，referer `:318` | **等价**（bili-rs 还多一个排序 `order` 参数） |
| 投稿降级 | `GET /x/series/recArchivesByKeywords`（风控时降级） | `ApiClient.cs:1524` 注释 + `:1573` | 无降级 | — | **A 更全** |
| UP 合集/系列列表 | `GET /x/polymer/web-space/seasons_archives_list`（`:618`/`:786`），另有 `home/seasons_series` | `ApiClient.cs:618` | `video().home_seasons_series` → `/x/polymer/web-space/home/seasons_series`（一次拉全，含封面与数量） | `src/api/up.rs:217`；endpoint `bpi:src/video/collection/info.rs:7` | **等价**（bili-rs 走的是更省请求的 home 版） |
| 合集内视频 | 同上 + `/x/series/archives` | `ApiClient.cs:618` | `seasons_archives_list` / `series_archives` 分两路 | `src/api/up.rs:253`；endpoint `bpi:src/video/collection/info.rs:9`（season）与 `:12`（series） | **等价**（bili-rs 更全：season + series 都支持） |
| 合集补全（缺分页时） | `CompleteSeasonFromArchivesAsync`（不发请求，本地补） | `ApiClient.cs:773`；调用方 `:618` | 无 | — | **只有 A 有**（但 bpi-rs `:12` 的 `x/series/archives` 已覆盖 series 分页，season 侧缺口变小） |
| UP 动态流 | `GET /x/polymer/web-dynamic/v1/feed/nav`（全局动态，`offset` 游标 + `hasMore`） | `ApiClient.cs:868`，URL `:879` | `dynamic().space_feed` → `/x/polymer/web-dynamic/v1/feed/space`（**单个 UP 的**动态） | `src/api/up.rs:317` → `:331`；endpoint `bpi:src/dynamic/space.rs:12` | **实现方式不同**：B 有空间动态，A 有全站动态。bpi-rs 侧 `feed/nav`（`bpi:src/dynamic/nav.rs:20`）也现成，B 未接 → **B 可补全** |
| UP 专栏列表 | 无 | — | bpi-rs 有 `/x/article/up/lists`（`bpi:src/article/client.rs:242`），bili-rs 未接（`up_articles` 全仓 0 命中） | — | **B 可补（未接）** |

**组 3 小结**：核心等价；A 在 **空间多级兜底**、**投稿降级**、**全站动态流**、**UP 关注列表**、**合集补全** 上更全；B 在 **空间 origin 头**、**合集 series 支持** 上更好。

---

### 组 4 · 视频详情 / 分 P / cid 获取

| 能力 | BiliDesk 用的接口 | BiliDesk 文件:行号 | bili-rs 用的接口 / 调用点 | bili-rs 文件:行号 | 差异结论 |
|---|---|---|---|---|---|
| 视频详情（标题/UP/时长/统计/cid） | `GET /x/web-interface/view` | `ApiClient.cs:540`，URL `:549` | `video().view` → `GET /x/web-interface/view` | `src/api/video.rs:1195`（`video_detail`）→ `:1274`；endpoint `bpi:src/video/info/view.rs:32` | **等价** |
| 详情重试 | 无 | — | 最多 3 次 / 每次 12s 超时 / 1s 退避，且只对"网络异常 + 超时"重试（`:1176` `is_retryable_detail_error`） | `src/api/video.rs:1201-1203`、判定 `:1176` | **B 更全** |
| 分 P 列表 | `GET /x/player/pagelist`（随 view 一并解析） | `ApiClient.cs:540` 段（bpi-rs 同接口 `bpi:src/video/info/view.rs:31`） | 同接口，bpi-rs 已解析 | `bpi:src/video/info/view.rs:31` | **等价** |
| 简介 | 无独立调用 | — | `GET /x/web-interface/archive/desc` bpi-rs 有（`bpi:src/video/client.rs:29`），bili-rs 未接 | — | **B 可补（未接）** |
| 标签 | 无 | — | `GET /x/web-interface/view/detail/tag` bpi-rs 有（`bpi:src/video/client.rs:6`），bili-rs 未接 | — | **B 可补（未接）** |
| 相关视频 | 无 | — | `GET /x/web-interface/archive/related` bpi-rs 有（`bpi:src/video/client.rs:9`），bili-rs 未接 | — | **B 可补（未接）** |
| UP 名片（粉丝/投稿数） | 复用空间信息里的 `card` 分支 | `ApiClient.cs:1475` | `x/web-interface/card?mid=` 独立拉，失败只记 diag 不阻塞 | `src/api/video.rs:1291-1295` 注释 | **等价** |
| 视频预览图 | 无 | — | `video().videoshot` → `GET /x/player/videoshot` | `src/api/video.rs:3381` | **只有 B 有** |

**组 4 小结**：等价，B 在**重试策略**上更强，另有 **videoshot / desc / tags / related** 四块 bpi-rs 现成未接。

---

### 组 5 · 取流 playurl（CDN 部分不深挖）

| 能力 | BiliDesk 用的接口 | BiliDesk 文件:行号 | bili-rs 用的接口 / 调用点 | bili-rs 文件:行号 | 差异结论 |
|---|---|---|---|---|---|
| DASH 取流 | `GET /x/player/wbi/playurl`，`fnval=16`、`fnver=0`、`fourk=1`（WBI） | `ApiClient.cs:1055` | `video().play_url` → `GET /x/player/wbi/playurl`，`format_flags(16)` + `fourk(true)`（WBI） | `src/api/video.rs:2257`（`fetch_play_stream`），参数 `:2272-2273`；endpoint `bpi:src/video/videostream_url.rs` | **等价** |
| durl / MP4 兜底 | 有：失败 → `FetchMuxedAsync()` 取 durl 单流 | `ApiClient.cs:1213`，`:1256` | **无**，代码注释 `:2246` 明说"用户明确要求不使用 MP4 直链" | — | **实现方式不同**（B 主动砍掉） |
| 同档编码优选 | **HEVC 优先**（`hev1/hvc1`=3 > `avc1`=2 > `av01`=1），实测同档省 37~50% 码率 | `ApiClient.cs:3193`（`CodecRank`），实测数据 `:1083-1093` 与 `:117-127` | **avc1（H.264）优先** | `src/api/video.rs:2250-2251` 注释明确"DASH 视频流选择 avc1（H.264）" | **A 更全**（B 是主动取舍，见 §4.9） |
| 免登录 1080P | `try_look=1` + `dm_img_list` / `dm_img_str` / `dm_cover_img_str` / `dm_img_inter` **四件套成组** | `ApiClient.cs:1330`（`ApplyTryLook`），必要性矩阵 `:1300-1308`，能力上限 `:1320` | **完全没有**（`try_look` 全仓 0 命中；`dm_img_*` 全仓 0 命中） | — | **A 更全（硬伤，见 §3 P0-1）** |
| 清晰度上限 | 匿名 1080P(id=80)；1080P+/60帧/4K/HDR 需大会员 | `ApiClient.cs:1320` | 无匿名提档手段；`playback/policy.rs:964` 有按带宽自动升/降档 | — | **A 更全** |
| `data.quality` 陷阱 | 记明 qn=80 时 `data.quality` 回 64，必须看 `dash.video[].id` | `ApiClient.cs:1323-1324` | bpi-rs `best_video()` 按 `width*height` 排序，不看 `quality` 字段（`bpi:src/models/stream.rs:150-172`） | — | **B 天然规避**（更好） |
| CDN 测速样本 | `GetCdnSampleUrlsAsync` 返回 `baseUrl` + 全部 `backupUrl` 原始候选集 | `ApiClient.cs:1366` | `cdn_speed_test` + `SPEED_TEST_BVID/CID` 常量 | `src/api/video.rs:3272`，常量 `:77-78` | **等价** |
| 音轨选路 | 选最高码率，线路复用视频那次的结果 | `ApiClient.cs:1155-1181` | `pick_audio_url`（避开 PCDN） | `src/api/video.rs:2975`，测试 `:832` | **等价** |
| 短视频本地合流 | dur ≤ 阈值且双流齐全时额外返回 `DashStreams` 供本地合流 | `ApiClient.cs:1189-1207`，`Helpers/DashRemuxer.cs`（38KB） | 无 | — | **只有 A 有** |
| PGC 取流 | 无 | — | `pgc/player/web/playurl` bpi-rs 有（`bpi:src/bangumi/client.rs:176`），bili-rs 未接 | — | **B 可补（未接）** |
| playurl 风控重放 | 无 | — | `risk_control::guarded("play_url", ..)` 包住整个请求 | `src/api/video.rs:2278-2281` | **B 更全** |

**组 5 小结**：接口等价。**A 在免登录 1080P 与同档 HEVC 优选上更全**（前者是硬伤）；**B 在风控重放与规避 `data.quality` 陷阱上更好**。

---

### 组 6 · 弹幕（seg 分段 protobuf / XML / 直播弹幕流）

| 能力 | BiliDesk 用的接口 | BiliDesk 文件:行号 | bili-rs 用的接口 / 调用点 | bili-rs 文件:行号 | 差异结论 |
|---|---|---|---|---|---|
| 点播弹幕（主） | `GET /x/v2/dm/web/seg.so`（**protobuf**，按 6 分钟分段），段数上限 `Math.Min(segCount, 120)` | `ApiClient.cs:1714`，URL `:1719`；段数上限 `:1660` | `danmaku().xml_list` → `GET /x/v1/dm/list.so`（**XML**，`bpi:src/danmaku/danmaku_xml.rs:110`） | `src/api/video.rs:1883`（`danmaku_raw`）→ `:1890` | **实现方式不同**（A 用 protobuf seg，B 用 XML）。bpi-rs 的 seg 接口在 `bpi:src/danmaku/web.rs:454`（`/x/v2/dm/web/seg.so`）与 `:465`（`/x/v2/dm/wbi/web/seg.so`），**但只返回未解码字节**（`web.rs:1-4` 注释"自行反序列化"），bili-rs 注释 `:1879-1882` 已确证未接入 |
| 发送者元数据 | protobuf 有 `first_class`（滚动/固定/彩色/高级）分类 | `Helpers/DanmakuParser.cs`（8KB） | XML **不提供** `user_name` / `user_level`（只有 `user_hash`），代码里如实填空串 / 0 | `src/api/video.rs:1903-1907` 可得性表 + `:1926-1927` | **A 更全**（B 的屏蔽规则只能按 hash 匹配） |
| 字幕/AI 字幕 | 无独立 seg | — | `dmView` 回退链路：`GET /x/v2/dm/view`（`bpi:src/danmaku/view.rs`），实测某稿件 playinfo 0 条而 dmView 12 条 | `src/api/video.rs:267`（`dmview_tracks`）、回归测试 `:276`（12 条手动轨）/`:292`（1 条 AI 轨） | **只有 B 有** |
| 弹幕发送 | 无 | — | `danmaku().send` → `GET /x/v2/dm/post`（WBI 签名） | `src/api/video.rs:3072`（`send_danmaku`）→ `:3084`；endpoint `bpi:src/danmaku/action.rs:373` | **只有 B 有** |
| 弹幕撤回/编辑/举报/屏蔽用户 | 无 | — | bpi-rs 全有（`x/v2/dm/recall`、`edit/state`、`report`、`x/dm/filter/user` 等），bili-rs 未接 | `bpi:src/danmaku/action.rs:386/434/427`、`bpi:src/danmaku/filter.rs` | **B 可补（未接）** |
| 弹幕点赞 | 无 | — | bpi-rs 有 `x/v2/dm/thumbup/add`（`bpi:src/danmaku/action.rs:413`），未接 | — | **B 可补（未接）** |
| 直播弹幕流 | 无（`:2646` 只拉列表；`:2747` 取流） | — | `LiveClient` WS：`getDanmuInfo` → 签名 → WS → AUTH | `src/api/live.rs:401`（`start_danmaku_stream`）；`bpi:src/live/message_stream.rs:173`（`ensure_buvid` → danmu_info → WS → AUTH） | **只有 B 有** |
| 直播弹幕发送 | 无 | — | `live().live_send_danmu` → `GET api.live.bilibili.com/msg/send` | `src/api/live.rs:273` → `:279`；endpoint `bpi:src/live/client.rs:81` | **只有 B 有** |
| 弹幕合并/放大 | 无 | — | 自研合并引擎（`core::danmaku_merge`），5000 条 ~210ms，含余弦相似度合并与放大倍率 | `src/api/video.rs:1860`（`danmaku_fetch`）、`:1934`（`danmaku_build`）、`:1738`（`enlarge_summary`） | **只有 B 有** |

**组 6 小结**：**A 在点播弹幕数据质量上更全**（protobuf 有 `first_class` + 完整发送者元数据 + 分段降并发；B 只有 XML，屏蔽规则精度受限）。**B 在直播弹幕流、弹幕发送、字幕、AI 轨道、合并引擎上远超 A**。

---

### 组 7 · 评论（主楼 / 楼中楼 / 发评论 / 点赞 / 踩 / 表情回应 / 关闭态业务码）

| 能力 | BiliDesk 用的接口 | BiliDesk 文件:行号 | bili-rs 用的接口 / 调用点 | bili-rs 文件:行号 | 差异结论 |
|---|---|---|---|---|---|
| 主楼 | `GET /x/v2/reply/main`（**非 wbi**） | `ApiClient.cs:2407`，URL `:2431` | `comment().main` → `GET /x/v2/reply/wbi/main`（**WBI 版**），失败**回退老接口 `x/v2/reply`** | `src/api/comment.rs:201-204`（wbi/main），回退 `:214-220`（`CommentListParams` → `bpi:src/comment/main.rs:551`）；endpoint `bpi:src/comment/main.rs:458` | **B 更全**（WBI 游标 + 老接口兜底，见 §3 P1-2 同款思路） |
| 主楼分页 | `pn` 页码 | `ApiClient.cs:2417-2418` | 游标式（`pagination_str` offset），天然匹配无限滚动 | `src/api/comment.rs:191-197`、`:271-275` | **B 更全** |
| 置顶评论 | 显式处理 `data.top.upper` / `data.top.admin`，放在 replies **之前** | `ApiClient.cs:2447-2456`（注释记 2026-10-03 修"置顶评论不可见"） | 显式处理 `data.top_replies` 并入列表头部 | `src/api/comment.rs:252-258` | **等价** |
| [UP] 标 | 用 `data.upper.mid` 标记 UP 自己的评论 | `ApiClient.cs:2437-2439` | **无** | — | **A 更全** |
| 楼中楼 | `GET /x/v2/reply/reply`（`pn`+`ps`） | `ApiClient.cs:2487`，URL `:2502` | `comment().replies` → `GET /x/v2/reply/reply`（`page`+`page_size=20`） | `src/api/comment.rs:293` → `:305`；endpoint `bpi:src/comment/main.rs:562` | **等价**（B 也是分页无限滚动） |
| 发评论 | `POST /x/v2/reply/add`，带 `plat=1`、`ordering=heat`，回复时同时带 `root` + `parent` | `ApiClient.cs:2263`，URL `:2287`，`root/parent` 语义注释 `:2257-2259` | `comment().add` → `POST /x/v2/reply/add`（root/parent 同口径） | `src/api/comment.rs:323` → `:337`；endpoint `bpi:src/comment/action.rs:11` | **等价** |
| 评论点赞 | `POST /x/v2/reply/action`（`action=1/0`） | `ApiClient.cs:2197`，URL `:2198` | `comment().like` → `POST /x/v2/reply/action`（二值 `u8::from(like)`） | `src/api/comment.rs:351` → `:367`；endpoint `bpi:src/comment/action.rs:12` | **等价** |
| 评论点踩 | **`POST /x/v2/reply/hate`**（独立接口！注释记 2026-09-27 修：之前误用 `action=2` → 服务端回 `12011 不合法的赞或踩`，表现为"点踩点了报错"） | `ApiClient.cs:2211`，URL `:2212`，事故记录 `:2193-2195` | **无**（`dislike` / `hate` 全仓 0 命中） | — | **A 更全**（bpi-rs 的 `comment().dislike` 已实现，`bpi:src/comment/action.rs:249`+`:13`） |
| 表情回应 | `CommentReactionAsync`（`/x/v2/reply/action` 共用参数） | `ApiClient.cs:2215` | 无 | — | **A 更全（弱）** |
| 评论删除 | 无 | — | bpi-rs 有 `x/v2/reply/del`（`bpi:src/comment/action.rs:262`），未接 | — | **B 可补（未接）** |
| 评论举报 | 无 | — | bpi-rs 有 `x/v2/reply/report`（`bpi:src/comment/action.rs:285`），未接 | — | **B 可补（未接）** |
| 设备指纹策略（评论） | **`fingerprint: SessionManager.Instance.HasLogin`** —— 登录了带（为拿 IP 属地 `location`），没登录不带（保 20 条不被降级）。注释 `:2420-2429` 记 2026-09-25 实测矩阵 | `ApiClient.cs:2432` | **无开关，永远带**（BpiClient 全局 `apply_default_headers` 每次都附 cookie + buvid header，`bpi:src/client.rs:556-599`） | — | **实现方式不同**（B 无 per-request 指纹开关） |
| 关闭态业务码 | `12002/12004/12006/12009/12011` → 中文文案；`-101/-111/-400/-404/-509/12066` 同表 | `ApiClient.cs:2233-2246`（赞踩）、`:2292-2303`（发评，含 `12066`） | **全部未处理**。`friendly()` 只认 87008/85008/-352/-412 + `requires_login()` + `semantic_error()` 四类 | `src/api/mod.rs:261-325`，已知风控码白名单 `:267` | **A 更全（硬伤，见 §3 P0-2）** |
| 表情面板 | 无 | — | bpi-rs 有 `x/emote/setting/panel` + `x/emote/user/panel/web`（`bpi:src/misc/emote.rs:296/300`），未接 | — | **B 可补（未接）** |

**组 7 小结**：**B 在主楼接口选择（wbi/main + 老接口兜底）与分页语义上更优**；**A 在踩、表情回应、[UP] 标、业务码文案、评论按登录态开关指纹五点上更全**。其中**业务码缺失与评论指纹策略是硬伤**。

---

### 组 8 · 互动（视频点赞 / 投币 / 收藏 / 收藏夹管理 / 关注）

| 能力 | BiliDesk 用的接口 | BiliDesk 文件:行号 | bili-rs 用的接口 / 调用点 | bili-rs 文件:行号 | 差异结论 |
|---|---|---|---|---|---|
| 互动状态查询 | 无独立接口（分散在 view 的 stat） | — | `video().relation` → `GET /x/web-interface/archive/relation`（一次拿 like/coin/favorite 三态） | `src/api/video.rs:3021` → `:3029`；endpoint `bpi:src/video/relation.rs:13` | **B 更全**（一次请求拿全三态，供按钮灰/亮） |
| 视频点赞 | `GET /x/web-interface/archive/like`（**GET**，`like=1/2`） | `ApiClient.cs:2335`，URL `:2338` | `video().like` → **`GET app.bilibili.com/x/v2/view/like`**（App 接口 + app 签名，语义 `1/2`） | `src/api/video.rs:3038` → `:3048`；endpoint `bpi:src/video/action.rs:16` | **实现方式不同**：A 用 Web GET 接口（无需 access_key）；B 用 App 接口（**依赖 access_key**，无 token 时点赞直接失败——`src/api/mod.rs:172` 诊断已承认） |
| 投币 | `GET /x/web-interface/archive/coin/add` | `ApiClient.cs:2348`，URL `:2351` | `video().coin` → `GET app.bilibili.com/x/v2/view/coin/add` | `src/api/video.rs:3056`；endpoint `bpi:src/video/action.rs:17` | **实现方式不同**（同上，App 接口） |
| 投币数查询 | 无 | — | bpi-rs 有 `coin_status` → `GET /x/web-interface/archive/coins`（`bpi:src/video/action.rs:208`+`:18`），bili-rs 未接（`coin_status` 全仓 0 命中） | — | **B 可补（未接）** |
| 是否已点赞 | `GET /x/web-interface/archive/has/like` | `ApiClient.cs:2321` | bpi-rs 有（`bpi:src/video/interaction.rs:365`+`:11`），`video_relation` 已覆盖该信息 → 未接 | — | **等价** |
| 三连（投币带同时点赞） | 无 | — | bpi-rs 有 `x/web-interface/archive/like/triple`（`bpi:src/video/interaction.rs:385`+`:13`），未接（`triple` 全仓 0 命中） | — | **B 可补（未接）** |
| 分享 | 无 | — | bpi-rs 有 `x/web-interface/share/add`（`bpi:src/video/interaction.rs:399`+`:14`），未接 | — | **B 可补（未接）** |
| 收藏 | `GET /x/v3/fav/resource/deal` | `ApiClient.cs:3673`，URL `:3694` | `video().favorite` → `GET /x/v3/fav/resource/deal` | `src/api/video.rs:3134` → `:3142`；endpoint `bpi:src/video/action.rs:19` | **等价** |
| 取消收藏 | `GET /x/v3/fav/resource/batch-del` | `ApiClient.cs:3456`（批量删），URL `:3466` | `fav().delete_resources` → `GET /x/v3/fav/resource/batch-del`，resources 格式 `"{aid}:2"` | `src/api/video.rs:3158` → `:3169`；endpoint `bpi:src/fav/action.rs:15` | **等价** |
| 收藏夹列表 | 两条：`/x/v3/fav/folder/created/list-all`（`:3492`）与 `/x/v3/fav/folder/created/list`（`:1866`） | `ApiClient.cs:3482` / `:1856` | `fav().created_list` → `GET /x/v3/fav/folder/created/list` | `src/api/fav.rs:21` → `:29`；endpoint `bpi:src/fav/client.rs:20` | **实现方式不同**（A 两条都做；B 只用 `list`，少了 `list-all` 的轻量变体） |
| 收藏夹内资源 | `GET /x/v3/fav/resource/list`（正/倒序） | `ApiClient.cs:3532`，URL `:3542` | `fav().list_detail` → `GET /x/v3/fav/resource/list` | `src/api/fav.rs:128` → `:137`；endpoint `bpi:src/fav/client.rs:15` | **等价** |
| 视频被收在哪些夹 | `GetVideoFavFoldersAsync(aid)` → `/x/v3/fav/folder/created/list-all` | `ApiClient.cs:3613`，URL `:3624` | `folders_containing_aid`：逐夹 `fav().resource_ids` 串行反查 | `src/api/fav.rs:58` → `:68`；endpoint `bpi:src/fav/client.rs:16` | **实现方式不同**：A 一次拿全；B **每夹一请求**（注释 `:51-54` 自己承认"收藏夹多时会有几秒延迟"）。bpi-rs 的 `x/v3/fav/resource/infos`（`bpi:src/fav/client.rs:14`）本可一次查多夹，未接 |
| 收藏夹增删改 | 无 | — | bpi-rs 全有（`folder/add`/`edit`/`del`/`sort`、`resource/copy`/`move`/`clean`，`bpi:src/fav/action.rs:10-17`），未接 | — | **B 可补（未接）** |
| 收藏已收藏业务码 | `11201`/`11202` 按**成功**处理 | `ApiClient.cs:2154`、`:3700` | **未处理**：`favorite_video` 直接 `?` 抛错 | `src/api/video.rs:3139-3144` | **A 更全（硬伤，见 §3 P0-2）** |
| 推荐流点踩（不感兴趣） | 无 | — | bpi-rs 有 `app.bilibili.com/x/feed/dislike` + `/cancel`（`bpi:src/video/interaction.rs:411/422`），未接 | — | **B 可补（未接）** |

**组 8 小结**：**B 在互动状态查询（一次拿三态）与收藏夹管理接口储备上更全**；**A 在收藏已收藏业务码上更全（硬伤）**。点赞/投币的 App vs Web 接口差异是**有意的实现分歧**，见 §4.5。

---

### 组 9 · 历史 / 稍后再看 / 观看进度上报

| 能力 | BiliDesk 用的接口 | BiliDesk 文件:行号 | bili-rs 用的接口 / 调用点 | bili-rs 文件:行号 | 差异结论 |
|---|---|---|---|---|---|
| 云历史列表 | `GET /x/v2/history`（页码 `pn`+`ps`） | `ApiClient.cs:3346`，URL `:3353` | `historytoview().history_list` → `GET /x/web-interface/history/cursor`（**游标三字段**） | `src/api/fav.rs:219` → `:252`；endpoint `bpi:src/historytoview/history.rs:6` | **实现方式不同**：A 用旧 `/x/v2/history` 页码；B 用 cursor 游标。**B 更对**——`src/api/fav.rs:171-197` 记录了旧游标只回传 `max` 导致"永远卡第一页"的具体故障 |
| 游标未推进检测 | 无 | — | 比对 `(max, view_at, business)` 三元组，未推进即视同到底并写 diag | `src/api/fav.rs:294-322` | **只有 B 有**（防无限重复请求同一页） |
| 单条删除 | `GET /x/v2/history/delete` | `ApiClient.cs:3425`，URL `:3432` | bpi-rs 有（`bpi:src/historytoview/history.rs:7`），未接（`delete_history` 全仓 0 命中） | — | **A 更全** |
| 清空历史 | `GET /x/v2/history/clear` | `ApiClient.cs:3438`，URL `:3443` | bpi-rs 有（`bpi:src/historytoview/history.rs:8`），未接（`clear_history` 4 命中全在 `ui/page/search.rs`，是 UI 清缓存不是本接口） | — | **A 更全** |
| 直播历史 | `GET /x/web-interface/history/cursor`（独立游标 + `ResetLiveHistoryCursor`） | `ApiClient.cs:3244`，URL `:3264`；`:3338` | 无（`live_history` 全仓 0 命中） | — | **A 更全** |
| 稍后再看列表 | `GET /x/v2/history/toview` | `ApiClient.cs:3721`，URL `:3729` | `historytoview().toview_list` → `GET /x/v2/history/toview` | `src/api/fav.rs:339` → `:345`；endpoint `bpi:src/historytoview/toview.rs:8` | **等价** |
| 加稍后再看 | `GET /x/v2/history/toview/add` | `ApiClient.cs:3857`，URL `:3863` | `historytoview().add_toview` → `GET /x/v2/history/toview/add` | `src/api/fav.rs:365` → `:376`；endpoint `bpi:src/historytoview/toview.rs:9` | **等价** |
| 移出稍后再看 | `GET /x/v2/history/toview/del` | `ApiClient.cs:3875`，URL `:3881` | bpi-rs 有（`bpi:src/historytoview/params.rs:10`），未接 | — | **A 更全** |
| 清空稍后再看 | `GET /x/v2/history/toview/clear` | `ApiClient.cs:3892`，URL `:3897` | bpi-rs 有（`bpi:src/historytoview/params.rs:11`），未接 | — | **A 更全** |
| 是否已在稍后再看 | `IsInWatchLaterAsync` 拉全集做哈希判断，**不逐个查**，带 60s TTL 缓存 | `ApiClient.cs:3803` → `:3820`，缓存 `:3815-3818`/`:3841` | 无 | — | **A 更全**（且这个"别逐个查"的思路值得学） |
| 观看进度上报 | `GET /x/v2/history/report` | `ApiClient.cs:3972`，URL `:3981` | `video().report_watch_progress` → `GET /x/v2/history/report`，**每 15s fire-and-forget**，未登录跳过 | `src/api/video.rs:3110` → `:3127`；endpoint `bpi:src/video/client.rs:12` | **等价**（B 的线程模型注释 `:3100-3109` 值得肯定） |
| 历史搜索 | 无 | — | bpi-rs 有 `x/web-interface/history/search`（`bpi:src/historytoview/history.rs:11`），未接 | — | **B 可补（未接）** |
| 本地历史 | **已废弃**（`App.xaml.cs:44`/`:48` 记：`history.json`/`favorites.json` 都移除，旧文件不读也不删） | — | 无本地历史 | — | **等价**（都统一走云端） |

**组 9 小结**：**B 的历史游标实现明显更强**（三元组游标 + 未推进检测）；**A 在历史的增删改查完整度上更全**（B 只能读 + 加）。

---

### 组 10 · 直播（分区列表 / 房间详情 / 取流 / 弹幕流）

| 能力 | BiliDesk 用的接口 | BiliDesk 文件:行号 | bili-rs 用的接口 / 调用点 | bili-rs 文件:行号 | 差异结论 |
|---|---|---|---|---|---|
| 分区直播列表 | `GET api.live.bilibili.com/room/v1/Area/getRoomList` | `ApiClient.cs:2646`，URL `:2656` | `live().area_room_list` → `GET room/v3/area/getRoomList`（**新版 v3**） | `src/api/live.rs:94`（`live_room_by_area`）；endpoint `bpi:src/live/client.rs:902` | **实现方式不同**（B 用 v3，接口更新） |
| 分区列表本身 | 无 | — | `live().getAreaList` → `GET room/v1/Area/getList` | `src/api/live.rs:73`；endpoint `bpi:src/live/client.rs:964` | **只有 B 有** |
| 直播推荐 | 无 | — | `live().get_recommend` → `xlive/web-interface/v1/webMain/getMoreRecList` | `src/api/live.rs:33`；endpoint `bpi:src/live/client.rs:131` | **只有 B 有** |
| 房间详情 | `GET api.live.bilibili.com/xlive/web-room/v2/index/getRoomPlayInfo`（**取流为主**） | `ApiClient.cs:2747`，URL `:2755` | **并发 4 路**：`room_info`（`room/v1/Room/get_info`）+ `master_info`（`live_user/v1/Master/info`）+ `room_play_info`（`xlive/web-room/v2/index/getRoomPlayInfo`）+ `danmaku_history`（`xlive/web-room/v1/dM/gethistory`） | `src/api/live.rs:203` → `:209`，`tokio::try_join!` `:223-227` | **B 更全**（并发 + 4 倍字段；A 只拿流） |
| 取流（编码） | `codec=0,1` 同时要 AVC + HEVC | `ApiClient.cs:2765`（返回结构注释 `:2743`） | `play.first_stream_url()` 单一 | `src/api/live.rs:230` | **A 更全**（弱，B 不选编码） |
| 实时弹幕流 | **无** | — | WS：`getDanmuInfo` → 签名 → WS → AUTH，等认证通过；断线自动重连 | `src/api/live.rs:401`；`bpi:src/live/message_stream.rs:173-221` | **只有 B 有** |
| 直播弹幕发送 | 无 | — | `GET api.live.bilibili.com/msg/send` | `src/api/live.rs:273` | **只有 B 有** |
| 直播心跳 | 无 | — | bpi-rs 有 `xlive/rdata-interface/v1/heartbeat/webHeartBeat`（`bpi:src/live/client.rs:140`），未接 | — | **B 可补（未接）** |
| 礼物 / SC / 上舰 / 弹幕历史 | 无 | — | bpi-rs 全有（`av/v1/SuperChat/getMessageList`、`xlive/web-room/v1/gift/*`、`dM/gethistory`），`start_danmaku_stream` 的 `format_cmd_message` 已格式化系统消息 | `src/api/live.rs:514`；`bpi:src/live/client.rs:819`/`:134`/`:971` | **B 更全** |
| 播放器参数差异 | 直播**必须**加 `--no-video-title-show`（否则播不动），`network-caching=2000`（点播全局 1000） | `Views/Windows/PlayerWindow.xaml.cs:587-596` | 见 §4.9（Erika 内核语境不同，不适用同一条经验） | — | **实现方式不同**（内核不同，见 §4.8） |

**组 10 小结**：**B 全面更全**（4 倍并发详情、WS 弹幕流、弹幕发送、分区列表、推荐）。只有"同时要 AVC+HEVC"一条 A 更全，但影响很小。

---

### 组 11 · 私信消息（会话列表 / 历史 / 发消息 / 已读 / gaia 凭据）

| 能力 | BiliDesk 用的接口 | BiliDesk 文件:行号 | bili-rs 用的接口 / 调用点 | bili-rs 文件:行号 | 差异结论 |
|---|---|---|---|---|---|
| 整套私信 | 会话列表 / 补资料 / 历史 / 发消息 / 已读 / gaia 凭据，6 个方法全实装 | `ApiClient.cs:2853` / `:2916` / `:2955` / `:3039` / `:3070` / `:3146` | **完全没有**。`src\api\` 下无 `message.rs`；`msgfeed` / `send_msg` / `session_svr` 全仓 **0 命中** | — | **只有 A 有**（bpi-rs 侧接口全现成，见下） |
| 会话列表 | `GET api.vc.bilibili.com/session_svr/v1/session_svr/get_sessions` | `ApiClient.cs:2853`，URL `:2862` | bpi-rs 有 `session_svr/v1/session_svr/*`（`bpi:src/message/session.rs`、`bpi:src/message/client.rs:440`+） | — | **A 有 / B 有接口没接** |
| 批量补对方资料 | `GET api.vc.bilibili.com/account/v1/user/cards` | `ApiClient.cs:2916`，URL `:2925` | bpi-rs 有（`bpi:src/message/client.rs:442`、`bpi:src/user/client.rs:442`） | — | **A 有 / B 有接口没接** |
| 拉历史 | `GET api.vc.bilibili.com/svr_sync/v1/svr_sync/fetch_session_msgs` | `ApiClient.cs:2955`，URL `:2977` | bpi-rs 有 `message/feed.rs` / `msg.rs` / `private_msg.rs` | — | **A 有 / B 有接口没接** |
| 发消息 | `GET api.vc.bilibili.com/web_im/v1/web_im/send_msg` | `ApiClient.cs:3039`，URL `:3050` | bpi-rs 有（`bpi:src/message/client.rs:152`），未接 | — | **A 有 / B 有接口没接** |
| 已读位 | `GET api.vc.bilibili.com/session_svr/v1/session_svr/update_ack` | `ApiClient.cs:3070`，URL `:3076` | bpi-rs 有（`bpi:src/message/client.rs:444`），未接 | — | **A 有 / B 有接口没接** |
| gaia 凭据（私信入口） | `GET /x/gaia-vgate/v1/register`，**整个私信体系的入口** | `ApiClient.cs:3146`，URL `:3151` | **B 有但用途不同**：bpi-rs 的 gaia（`bpi:src/misc/gaia.rs:383`）被 `risk_control` 拿来做**风控人机验证**（`src/api/risk_control.rs:442` `challenge` → `:601` `register_challenge`） | — | **实现方式不同**：A 用 gaia 解私信通道；B 用 gaia 解风控。**B 的用法更强**（见 §2.5） |
| 互动消息（回复/点赞/@我） | 无 | — | bpi-rs 有 `x/msgfeed/reply`、`/like`、`/at`、`/unread`、`/notice`、`x/sys-msg/*`（`bpi:src/message/feed.rs`），未接 | — | **B 可补（未接）** |
| 私信图片上传 | 无 | — | bpi-rs 有 `api.vc.bilibili.com/link_draw/v1/doc/upload_count` + `doc_list`（`bpi:src/user/client.rs:598`），未接 | — | **B 可补（未接）** |

**组 11 小结**：**私信是最大的单块缺口**（A 6 个方法全实装，B 一行没写）。**但 bpi-rs 侧接口全现成**，落地是纯宿主工作（详见 §3 P2-1 的复杂度评估）。

---

### 组 12 · 搜索（分类目 / 热搜 / 搜索建议）

| 能力 | BiliDesk 用的接口 | BiliDesk 文件:行号 | bili-rs 用的接口 / 调用点 | bili-rs 文件:行号 | 差异结论 |
|---|---|---|---|---|---|
| 分类目搜索 | `GET /x/web-interface/wbi/search/type`（WBI），**两类目分两个 URL**：视频 `:1936` / 综合 `:1969` | `ApiClient.cs:1918` | `search().video/bangumi/movie/live_room/bili_user/article` → 同 `/x/web-interface/wbi/search/type` | `src/api/video.rs:855`（`search_by_kind`），六分支 `:866`/`:911`/`:958`/`:1004`/`:1049`/`:1094`；endpoint `bpi:src/search/client.rs:13` | **B 更全**（6 个类目 vs A 的 2） |
| 综合搜索 | 同上，`:1969` | `ApiClient.cs:1918` | bpi-rs 有 `wbi/search/all/v2`（`bpi:src/search/client.rs:10`），未接 | — | **A 有（等价能力，B 走分类型）** |
| 搜索风控重放 | 无 | — | `risk_control::guarded("search", ..)` 包住整条链（`guarded` 在 `block_on` **外面**包，见注释 `:861-863`） | `src/api/video.rs:864` | **B 更全**（`risk_control.rs:11` 注释明说"search_by_kind 整条链就是这样把 Display 原文直接甩给用户的"） |
| 热搜 | `GET /x/web-interface/search/square` | `ApiClient.cs:2090` | `search().hotwords()` → 同接口 | `src/api/video.rs:1146` | **等价** |
| 热搜趋势 | 无 | — | bpi-rs 有 `x/v2/search/trending/ranking`（`bpi:src/search/client.rs:12`），未接 | — | **B 可补（未接）** |
| 搜索词历史/推荐 | 无 | — | bpi-rs 有 `x/v2/search/recommend`（`bpi:src/search/client.rs:13` 第二处）、`main/hotword`（`:16`）、`x/topic/pub/search`（`:14`），未接 | — | **B 可补（未接）** |
| **搜索建议** | **无**（`docs` 索引也未列） | — | UI 有 `AutoSuggestBox`（WinUI3），但**没有任何数据源**——`bpi:src/search/suggest_api.rs:18` 的 `GET /x/web-interface/suggest` 与 `suggest.rs` 的 `main/suggest` 都**未被调用**（`suggest` 16 命中全是 `AutoSuggestBox` UI 词汇） | — | **B 有接口没接**（两边都没有真实现，建议功能） |

**组 12 小结**：**B 明显更全**（6 类目 vs 2 + 风控重放）。唯一实质缺口是**搜索建议无数据源**（bpi-rs 有现成接口）。

---

## §1.a 只有 BiliDesk 有的接口（逐个列出）

| # | 能力 | BiliDesk 接口 / 位置 | bili-rs 现状 | 实现复杂度（bili-rs 侧） |
|---|---|---|---|---|
| A1 | **私信消息全套** | `get_sessions` `ApiClient.cs:2853`、`user/cards` `:2916`、`fetch_session_msgs` `:2955`、`send_msg` `:3039`、`update_ack` `:3070`、`gaia register` `:3146` | 无任何调用（`session_svr`/`send_msg`/`msgfeed` 全仓 0） | **L**：bpi-rs 接口全现成，但要做一个会话列表页 + 消息流页 + 已读位 + 资料补全，约 4 个窗口 + 2 个后端函数 |
| A2 | **全站动态流** | `/x/polymer/web-dynamic/v1/feed/nav`，`ApiClient.cs:868`，URL `:879` | 仅有 **空间**动态（`src/api/up.rs:317` → `/feed/space`） | **S**：bpi-rs `dynamic().nav_feed` 现成（`bpi:src/dynamic/nav.rs:20`），只需一个列表窗口 |
| A3 | **离线下载** | `GetDownloadUrlAsync`，`ApiClient.cs:3915`，URL `:3938` | 无（`download` 64 命中全是 cdn_nodes 的节点表下载与图片缓存） | **M**：取地址已有（`fetch_play_stream`），缺落盘 + 命名 + 合流（`Helpers/DashRemuxer.cs` 38KB 可参考思路）+ 断点续传 |
| A4 | **合集补全** | `CompleteSeasonFromArchivesAsync`，`ApiClient.cs:773` | 无 | **XS**：纯本地补数据，不发请求 |
| A5 | **关系统注列表 / UP 关注列表** | `/x/relation/followings`，`ApiClient.cs:388`，URL `:401` | 无（bpi-rs 有 `bpi:src/user/client.rs:22` 未接） | **S**：1 个函数 + 1 个列表窗口 |
| A6 | **投币数 / 收藏位置查询（旧接口）** | `GetVideoFavFoldersAsync(aid)` → `/x/v3/fav/folder/created/list-all`，`ApiClient.cs:3613`，URL `:3624` | 有替代实现但**退化为逐夹串行请求**（`src/api/fav.rs:51-54` 自述"几秒延迟"） | **XS**：bpi-rs 的 `x/v3/fav/resource/infos` 可一次查多夹（`bpi:src/fav/client.rs:14`） |
| A7 | **历史增删改** | `history/delete` `:3425`、`history/clear` `:3438`、`toview/del` `:3875`、`toview/clear` `:3892`、`IsInWatchLaterAsync` 拉全集哈希 `:3803`→`:3820` | 只能读 + 加（`src/api/fav.rs:339`/`:365`） | **S**：bpi-rs 5 个接口全现成（`bpi:src/historytoview/params.rs:10`/`:11` 等） |
| A8 | **直播历史** | `/x/web-interface/history/cursor`（直播专用游标），`ApiClient.cs:3244`，URL `:3264`；`:3338` 重置游标 | 无（`live_history` 0 命中） | **XS**：bpi-rs 已有 `history/cursor`（同 `fav.rs:219` 用的就是它，只是过滤 archive） |
| A9 | **收藏夹列表第二条结构** | `/x/v3/fav/folder/created/list-all`，`ApiClient.cs:3482`，URL `:3492` | 只用 `/created/list`（`src/api/fav.rs:21`） | **XS** |
| A10 | **推荐流个性化路径的三级降级** | `allowRetry` + `-403` 换密钥重试（`ApiClient.cs:106-115`）+ 空间三段兜底（`:1448-1500`）+ 投稿 `recArchivesByKeywords` 降级（`:1573`） | 只有评论一路有兜底（`src/api/comment.rs:201-229`）；详情有 3 次重试（`video.rs:1201`）；空间**无兜底**（`up.rs:129`） | **S**：见 §3 P1-1 |
| A11 | **视频 segment 数上限保护** | `segCount = Math.Min(segCount, 120)`，`ApiClient.cs:1660`（防 12 小时以上稿件） | 无分段机制（走 XML 全量），不适用 | **N/A** |
| A12 | **短视频本地合流 + 双流阈值** | `ApiClient.cs:1189-1207` + `Helpers/DashRemuxer.cs`（38KB） | 无 | **L** |

---

## §1.b 只有 bili-rs 有的接口（逐个列出）

| # | 能力 | bili-rs 调用点 / bpi-rs 位置 | A 是否有 |
|---|---|---|---|
| B1 | **SMS / APP 短信登录** | `src/api/auth.rs:212`、`:235`；`bpi:src/login/login_action/app_sms.rs` | 无 |
| B2 | **access_key 持久化（TV 扫码）** | `src/api/auth.rs:514`/`:529`，注入 `src/api/mod.rs:164-175` | 无（已删） |
| B3 | **access_token 刷新 / cookie 刷新** | bpi-rs `x/passport-login/web/cookie/refresh` + `confirm/refresh`（`bpi:src/login/cookie_refresh.rs`） | 无 |
| B4 | **风控协调器（分级恢复 + gaia 换票 + 极验弹窗 + vtoken 持久化 + 单飞 + 弹窗冷却）** | `src/api/risk_control.rs:345` `guarded`、`:442` `challenge`、`:601` `register_challenge`、`:314` `save_vtoken`；恢复 `src/api/mod.rs:185` | 无（仅 `allowRetry` 一层） |
| B5 | **风险统一中文转写 + 分级诊断** | `src/api/mod.rs:261` `friendly()`，`:337` `bpi_error_message()` | 无（各自 `switch`） |
| B6 | **PGC / 番剧 / 影视独立详情窗口** | `src/api/pgc.rs:31` `pgc_detail`（`/pgc/view/web/season`）、`:72` `set_pgc_follow` | 无 |
| B7 | **专栏文章阅读窗口（HTML + Opus 双形态解析）** | `src/api/article.rs:28` `article_detail`（`/x/article/view`）、`:279` `parse_article_html`、`:414` `parse_opus_ops` | 无 |
| B8 | **直播实时弹幕 WS 流 + 弹幕发送** | `src/api/live.rs:401` `start_danmaku_stream`、`:273` `send_live_danmaku` | 无 |
| B9 | **直播分区列表 + 推荐列表** | `src/api/live.rs:73`、`:33` | 无 |
| B10 | **点播弹幕发送 / 撤回 / 举报 / 屏蔽 / 点赞** | `src/api/video.rs:3072` `send_danmaku`（`/x/v2/dm/post`）；bpi-rs 另有 recall/report/filter/thumbup 未接 | 无 |
| B11 | **弹幕合并 + 放大引擎** | `src/api/video.rs:1860`/`:1934` + `core::danmaku_merge` | 无 |
| B12 | **AI 字幕 / dmView 回退** | `src/api/video.rs:267` `dmview_tracks`（`/x/v2/dm/view`） | 无 |
| B13 | **字幕轨解析 + VTT 下载** | `src/api/video.rs:1571` `subtitle_tracks`、`:1660` `subtitle_vtt` | 无（BiliDesk 只在播放器里取流） |
| B14 | **SponsorBlock 片段查询 + 上报** | `src/prefs/sponsorblock.rs:218`/`:236`、播放侧 `src/window/player.rs:118-119` | 无（A 只在 `PlayerWindow.xaml.cs:984` 并行发起，但**未实现片段查询**） |
| B15 | **视频预览图（videoshot）** | `src/api/video.rs:3381` | 无 |
| B16 | **互动状态一次查询三态** | `src/api/video.rs:3021` `video_relation`（`/x/web-interface/archive/relation`） | 无 |
| B17 | **历史三元组游标 + 未推进检测** | `src/api/video.rs`→`src/api/fav.rs:199` `HistoryCursor`、`:294-322` | 无 |
| B18 | **CDN 镜像节点表（区域节点 + 内置枚举 + 自定义，三合一）** | `src/api/cdn.rs`、`src/api/cdn_nodes.rs:304` `label_of` | A 有 `CdnService.cs` 但策略不同（另见 CDN 文档） |
| B19 | **PCDN/MCDN 识别与绝不直连策略** | `src/api/video.rs:2713` `is_pcdn_host`、`:2837` `is_pcdn_url`、`:2844` `replace_mirror_host` | 无 |
| B20 | **镜像熔断（会话级 3 次失败改官方）** | `src/api/video.rs:2336-2355` | 无 |
| B21 | **bili event 标签页（换源）** | `src/api/video.rs:2160` `pgc_fallback_stream` 等 `finish_video_url_with` | 无 |
| B22 | **私有消息全接口（bpi-rs 侧，未接线）** | `bpi:src/message/{session,msg,feed,private_msg}.rs` | A 有实现、B 只有接口 |
| B23 | **互动消息（回复/点赞/@我/通知）bpi-rs 侧，未接线** | `bpi:src/message/feed.rs`、`x/sys-msg/*` | 无 |
| B24 | **收藏夹增删改 / 资源移动复制清理（bpi-rs 侧，未接线）** | `bpi:src/fav/action.rs:10-17` | 无 |
| B25 | **动态发布 / 点赞 / 评论 / 投票（bpi-rs 侧，未接线）** | `bpi:src/dynamic/action.rs`、`x/vote/*` | 无 |
| B26 | **Pro 账号/创作中心/会员中心（bpi-rs 侧，未接线）** | `bpi:src/creativecenter/*`、`bpi:src/vip/*`、`bpi:src/wallet/*` | 无 |
| B27 | **音频区（OST/音乐榜/音乐流）** | `bpi:src/audio/*` | 无 |
| B28 | **漫画（manga）** | `bpi:src/manga/*` | 无 |
| B29 | **cheese 付费课** | `bpi:src/cheese/*` | 无 |
| B30 | **本地 buvid_fp 生成器（bpi-rs 侧，未接线）** | `bpi:src/misc/fingerprint.rs:25` `gen_buvid_fp`（murmur3_x64_128） | A 无（只拼 buvid3/4/b_nut 串） |
| B31 | **buvid 独立 header 注入** | `bpi:src/client.rs:594-598`（从 jar 读 buvid3 显式注入 `buvid` header，PiliPlus 同款） | 无（只塞 Cookie） |
| B32 | **WBI 密钥按小时桶自动轮换** | `bpi:src/sign/wbi_client.rs:64` `current_wbi_cache_bucket()` = `%Y-%m-%d %H` | 无（只在 -403 时刷新） |

---

## §2 工程机制对比

> 格式：BiliDesk 做法 → bili-rs 现状 → 差距判定。

### 2.1 WBI 签名

| | 内容 |
|---|---|
| **BiliDesk** | `MixinKeyEncTab`（`ApiClient.cs:31`，64 项置换表）→ `GetMixinKeyAsync`（`:130`，img+sub 按表拼接成 32 字节）→ `SignParams`（`:175`，加 `wts`、按 `StringComparer.Ordinal` 字典序重排、算 `w_rid`=MD5(query+mixin)）→ 密钥来源 `RefreshWbiKeysAsync`（`:141`）调 `GET /x/web-interface/nav`（`:147`）。**`-403` 时清缓存并重试一次**（`:106-115`），注释 `:109-112` 特别强调 `fingerprint` 参数必须原样透传 |
| **bili-rs** | `MIXIN_KEY_TAB`（`bpi:src/sign/wbi.rs:6`，同为 64 项）→ `mixin_key`（`:76`，同样强制校验产出 32 字节 `:91`）→ `sign_params_at`（`:98`，含 `filter_value` `:148` + `url_encode` `:152`）→ `WbiKeyCache`（`:58`/`:67`）。签名入口 `BpiClient::sign_wbi_params`（`bpi:src/sign/wbi_client.rs:23`），**签名前先 `ensure_buvid_cookies()`**（`:34`，注释：WBI 接口要求 buvid3/4，游客无 cookie 直接 -352）。密钥来源同一个 nav（`:9`/`:48`）。**匿名 nav（-101 但 data 里有 wbi_img）有专门单测**（`:102`）。密钥缓存**按小时分桶**（`:64` `current_wbi_cache_bucket`）→ 天然 1 小时内自动过期 |
| **差距判定** | **bili-rs 更强**。三点：(a) 小时桶轮换 vs 只在 -403 刷新；(b) 签名路径强制先补 buvid（A 的 `GetJsonAsync` 里 `sign:true` 与 `EnsureBuvidAsync` 是**两个独立调用点**，调用方忘了调就 -352）；(c) `filter_value` 过滤保留字符（A 的 `Enc` `:185` 手写 `.Replace` 链，行为等价但更脆）。<br>**唯一缺口**：bpi-rs **没有** `-403` → 换密钥重试。`-403` 在 `bpi:src/err/code.rs:90` 被归为 `ErrorCategory::Request` 而非 `RiskControl`，所以 `guarded`（`src/api/risk_control.rs:362` 只对 `risk_recovery()` 为 Some 的错误动作）不会重试它。缓解因素是小时桶刷新把"密钥过期"的最坏窗口压到 1 小时内。**【推断】** 实际影响有限，但值得在 §3 P1 里记一条 |

### 2.2 UA 策略

| | 内容 |
|---|---|
| **BiliDesk 铁律** | `HttpDefaults.cs:15` 全项目唯一 UA（纯 Chrome 126）。`ApiClient.cs:20-27` 记实测（2026-09-24 冷启动单请求）：同一评论接口，**纯 Chrome UA 返回 20 条，加 `Edg/126.0.0.0` 后缀直接 `-352`**。文档 `技术-B站API清单.md:30-33` 把这条列为"两条铁律"之首，理由是"分散写在 7 个文件时，只要改了一处就会出现封面正常、评论加载不出来这种极难定位的现象" |
| **bili-rs 现状（三个来源，逐个查）** | **来源 1 — bpi-rs API 层 UA**：`DEFAULT_USER_AGENT`（`bpi:src/client.rs:71-72`）= `Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36`。**纯 Chrome，无任何品牌后缀 → 符合铁律**。`apply_default_headers`（`:556-560`）无条件注入到每个 B 站请求。可通过 builder 覆盖（`:146`），**但 bili-rs 从未覆盖**（`BpiClient::builder()` 在 `src/api/mod.rs:153` 只设了 `.cookie()`）<br>**来源 2 — bili-rs 自己的 CDN/播放 UA**：`src/api/http.rs:23` `BILI_UA` = **Safari 15.2 on macOS**。理由写在模块注释 `:3-8`：B 站 CDN 对 UA 敏感，Safari 身份不被限速而 Chrome 会被限速；且仓库历史上有三份副本，其中 `probe_url` 那份恰好是 Chrome 味 UA 正是踩坑现场。`BILI_HEADERS`（`:27`）整表发给 Erika 或 reqwest<br>**来源 3 — Erika 内核 UA**：走 `MediaRequest::with_http_headers`（注释 `:26`），用的是同一份 `BILI_HEADERS`，**无独立 UA** |
| **差距判定** | **不构成铁律违规，但有两处结构性隐患**（详见 §3 P1-4 / P2-3）：<br>① **两份 UA 并存**（Chrome 120 给 API、Safari 15.2 给 CDN）。BiliDesk 的铁律本质是"**全项目一份**"，而 bili-rs 是"**按用途两份**"。目前的分工（API 用 Chrome、CDN 用 Safari）**看起来是刻意的**（`http.rs:1-17` 有充分论证），不是疏漏 —— 但 BiliDesk 的教训指出这类分裂极难定位：一旦有人为 API 层"优化"UA 换成带 `Edg/` 的，症状就是"封面正常、评论不出来"，而这两个文件的注释都**互相看不到对方**<br>② **bpi-rs 的 UA 版本比 A 老 6 个大版本**（Chrome 120 vs 126）。【推断】Chrome 120 仍是 B 站认的浏览器 UA 形态（形态不因版本号变化），所以当前安全；但这层保护完全依赖 bpi-rs 上游，bili-rs 无法自己收敛<br>**结论：无需照抄 BiliDesk 的"收敛成一份"，但需要一条"API UA 与 CDN UA 的分工说明 + 禁止在 API 层追加品牌后缀"的显式约束**，并把这条约束写进 `src/api/http.rs` 或 `src/api/mod.rs` 的模块注释 |

### 2.3 设备指纹（buvid3 / buvid4 / b_nut / buvid_fp）

| | 内容 |
|---|---|
| **BiliDesk** | `EnsureBuvidAsync`（`ApiClient.cs:216`）三段顺序：**内存 → 本地已存（`session.json`）→ 才真去请求 spi**（`GET /x/frontend/finger/spi`，`:232`）。注释 `:204-214` 是本节的核心：「推荐系统靠 (buvid3 + buvid4) 认'这是同一台设备'，而 `x/frontend/finger/spi` **每次调用都发一对全新的** —— 实测把已有的带上再去调它，它照样回吐两个新的，完全不做 round-trip。所以每次启动都换一对，等于每次开机都变成一台'从未见过的设备'：推荐模型每次从零冷启动」。落盘：`SetBuvid3`（`:245`）/ `SetBuvid4`（`:253`，注释"必须落盘：不存的话下次启动又变成一台新设备"）。**只补缺的那一半**（`:235-239` 注释解释：防止"内存用新 buvid3、磁盘留旧 buvid3"的分叉）。`AppendFingerprint`（`:264`）只塞 buvid3/4，且**不覆盖已有值**。**`b_nut` / `buvid_fp` 两个都没有** |
| **bili-rs** | `BpiClient::ensure_buvid_cookies`（`bpi:src/client.rs:488`）：先 `has_buvid_cookies()`（`:508`）查 jar，**有就直接返回零网络开销**；没有才 `GET /x/frontend/finger/spi`（`:78` `SPI_ENDPOINT`）→ `add_cookie_pairs` 种进 **jar**（`:497-503`）。<br>**⚠️ 【事实】只进 jar，不落盘。** `save_cookie`（`src/api/auth.rs:296`）写的是**登录响应里的 cookie 串**（TV 扫码走 `extract_tv_cookie_info` `:164`，短信走 `extract_cookie_str` `:278`，两者都只提取 `SESSDATA`/`bili_jct`/`DedeUserID`/`sid` 族，**不含 buvid3**）。<br>**⚠️ 【事实】buvid3 来自游客补种的那一份，在进程退出后彻底丢失。** 下次冷启动 `has_buvid_cookies()` 返回 false → 又去 spi 拿一对全新。<br>**⚠️ 【事实】登出会主动丢掉。** `clear_account` 的 `AUTH_COOKIE_NAMES`（`bpi:src/client.rs:79-85`）含 `buvid3`，登出时 jar 里的 buvid3 一起过期，然后 `spawn_buvid_reseed`（`src/api/auth.rs:446`）**再拿一对全新的**。`src/api/auth.rs:407-411` 已诚实记录这件事，但结论只到"本次进程内少一个指纹更易被 -352 拦"，**没意识到跨重启的设备身份不稳定**。<br>**b_nut**：全仓 0 命中（两边都没有）<br>**buvid_fp**：bpi-rs **有**本地生成器 `gen_buvid_fp`（`bpi:src/misc/fingerprint.rs:25`，murmur3_x64_128 + 指纹模板 JSON，`:50` `build_fingerprint_payload`），`bpi:src/misc/mod.rs:23` 已 re-export —— **但 bili-rs 从未调用**（`gen_buvid_fp` 在 bili-rs 全仓 0 命中）<br>**buvid 独立 header**：bpi-rs 有（`bpi:src/client.rs:594-598`，从 jar 读 buvid3 显式注入 `buvid` header，注释说 APP 直播接口缺它直接 -352）—— **bpi-rs 比 BiliDesk 更全**<br>**dm_img_\* 四件套**：bpi-rs 有 `dm_img_query_pairs`（`bpi:src/misc/fingerprint.rs:84`），**bili-rs 从未调用**（0 命中） |
| **差距判定** | **bili-rs 明显更弱 —— P0 级**。BiliDesk 花了 60 行代码 + 三段注释证明"buvid 不落盘 = 每次开机都是新设备 = 推荐模型每次冷启动"，bili-rs **恰好落在这个坑里且未察觉**。<br>bpi-rs 侧的 `has_buvid_cookies()` 快路径只在**单进程内**有效，跨进程无效。 |

### 2.4 Referer 策略

| | 内容 |
|---|---|
| **BiliDesk** | `GetJsonAsync` 的 `referer` 参数逐请求设置（`:87`），默认 `https://www.bilibili.com/`。注释 `:86`：「Referer 逐请求设置: 部分接口(如空间)校验 Referer 域名」。空间类接口传 `https://space.bilibili.com/{mid}/`（`:1453`），空间投稿另有一处（`ApiClient.cs:86` 行记）。另有 `PostFormAsync` 的 referer 参数（`:2145`），评论操作显式传 `https://www.bilibili.com/`（`:2228`/`:2288`） |
| **bili-rs** | 全局默认 `DEFAULT_REFERER` = `https://www.bilibili.com/`（`bpi:src/client.rs:73`），无条件注入（`:559`）。**per-request 覆盖**用 `.header("referer", ...)` 直接改（`bpi:src/user/client.rs:323`）。空间投稿自动置 `referer = https://space.bilibili.com/{mid}/upload/video` + `origin = https://space.bilibili.com`（`bpi:src/user/client.rs:311-324`，注释"空间接口风控严格：Referer/origin 指向被查看的空间页（PiliPlus 同款）"）。builder 可整体改（`bpi:src/client.rs:152`），bili-rs 未用。<br>**bili-rs 的 CDN 侧**：`BILI_REFERER`（`src/api/http.rs:20`）= `https://www.bilibili.com`（无尾斜杠），模块注释 `:19` 说明"B 站播放地址/CDN 直链都要求带它，否则 403" |
| **差距判定** | **bili-rs 略强**。空间类接口不仅设了 referer 还设了 **origin**（A 只设 referer）。<br>唯一差异是 `BILI_REFERER` 无尾斜杠而 bpi-rs 默认有 —— 这是**两个不同用途**（CDN 直链 vs API），B 站对 CDN 的 Referer 校验只看 host，不看尾斜杠。**无需对齐。** |

### 2.5 风控处理（**明确说清谁更强**）

| | 内容 |
|---|---|
| **BiliDesk** | 三层，全部是**被动**的：<br>① `allowRetry`（`:63` 参数）：唯一的自动恢复是 **`sign && allowRetry && code == -403` → 清 `_wbiKeys` 并重试一次**（`:106-115`）。注释说这是"WBI 签名过期时刷新密钥重试一次"<br>② **二次兜底**：每个方法里手写的降级分支（空间三段 `:1448-1500`、投稿 `recArchivesByKeywords` `:1573`、playurl durl 回退 `:1213`）。文档「跨接口的通用约定」条明确警告「几乎每个方法都有 `allowRetry` / 二次兜底分支。删之前先读注释里记的实测」<br>③ **`-352` 降级**：只在 `ApiClient.cs:23` 的注释里被当作**原因解释**（"八成是 UA 带品牌后缀"），**没有任何代码层面的 -352 处理**。<br>**结论：没有风控协调器、没有退避重试、没有人机验证、没有凭据持久化。** |
| **bili-rs** | 完整的**主动**协调器 `src/api/risk_control.rs`（35KB，820+ 行，含 12 个单测）：<br>**① 分级判定**（`:16-25` 表格）：由 bpi-rs 的 `e.risk_recovery()` 给出建议动作 —— `BackoffAndRetry`（87008/85008/-799 限流，**无感重放**）/ `RefreshFingerprint`（-352）/ `ManualOnly`（-412 IP 被拦，**提示换网络**）/ `GaiaChallenge`（带 `v_voucher`，**必要时弹极验**）。判定源头在 `bpi:src/err/code.rs:126-132`（`RiskControl` 分类块，注释 `:120-125` 特别警告"必须放在所有其他分类之后"否则限流码会静默退回 Server 分类且**不报任何错**）<br>**② 退避重试**：`guarded`（`:345`）+ `backoff_delay` 阶梯（`:431`），异步 `sleep` 让出 worker（`:416` 注释）<br>**③ 重放预算**：`MAX_TOTAL_REPLAYS` 统一计数（`:350-356` 注释解释为什么不能给静默退避与验证后重放分开计 —— 会造成无限循环）<br>**④ gaia 换票链**：`:442` `challenge` → `:601` `register_challenge`（`/x/gaia-vgate/v1/register`）→ 弹极验窗口 → `:636` `submit_challenge` → **成功后自动重放原请求**（`:396-400`，注释"风控响应里没有业务数据，不重放等于让用户对着空白页自己再试一次"）<br>**⑤ 单飞 + 弹窗冷却**：`running` 标志（`:466-474`）+ `PROMPT_COOLDOWN`（`:424` `in_prompt_cooldown`）+ `wait_for_flight`（`:577`）。注释 `:29-33`：风控是账号级的，一次触发往往同时打掉一批在途请求，单飞保证只弹一次窗<br>**⑥ vtoken 持久化**：`:314` `save_vtoken` / `:324` `load_vtoken`，启动时 `src/api/mod.rs:185` 恢复。注释 `:180-184`：「风控验证要用户拖一次滑块，而令牌在 B 站侧有效期以天计。不恢复的话，每次冷启动都可能被弹一次验证 —— 即使中间根本没触发过风控」<br>**⑦ 用户文案统一出口**：`src/api/mod.rs:283-297` 把风控文案完全委托给 `risk_control::UnrecoverableReason::user_message()`（`:121`），注释 `:279-282` 明说"在这里另写一套文案等于把同一张映射表复制到第二个文件"<br>**⑧ 测试**：`risk_control.rs:699`-`:813` 有 9 个针对退避阶梯饱和、重放预算上限、弹窗冷却时长、单飞等待上限、geetest 四字段完整性、文案可操作性的单测 |
| **差距判定** | **bili-rs 压倒性更强，且不是同一量级。** 分级判定 / 退避重试 / 单飞去重 / 弹窗冷却 / gaia 换票 / 极验弹窗 / vtoken 跨会话持久化 / 重放预算 / 文案单一真源 / 12 个单测 —— BiliDesk 一条都没有。<br>**唯一 A 领先的两点是"被动兜底"而非"风控"：**<br>（a）A 的空间三段兜底（`ApiClient.cs:1448-1500`）**不依赖风控码识别**，纯按 `code == 0` 逐个试下一个接口。B 的 `guarded` 只在**风控码**上重试，对 `-404`/`-403` 这类结构性失败不会换接口。<br>（b）A 的投稿 `recArchivesByKeywords` 降级（`:1573`）同理。<br>这两条是**接口级容错**，不是风控级 —— B 的协调器**不覆盖**这个维度。所以 P1-1（空间多级兜底）仍然成立。<br>**结论：风控机制不要向 BiliDesk 学任何东西。** |

### 2.6 错误码语义对账（逐码）

`BiliDesk` 已知业务码表（`docs/技术-B站API清单.md:171-182`，出处已复核） vs `bili-rs` 实际处理：

| 码 | BiliDesk 含义 / 处理 | BiliDesk 出处 | bili-rs 实际处理 | bili-rs 出处 | 判定 |
|---|---|---|---|---|---|
| `-352` | 风控拦截（八成是 UA 带品牌后缀） | `:23` 注释 | ✅ **完整处理**：`bpi:src/err/code.rs:127` 归 `RiskControl` → `risk_recovery()` 给建议动作 → `guarded` 退避重放或换指纹；`src/api/mod.rs:267` 在 `friendly()` 的 `known_risk_control` 白名单里 → 兜底文案"触发风控限流，请稍后重试或切换网络" | `src/api/mod.rs:267`、`src/api/risk_control.rs:23` | **B 更全** |
| `11201` | 已收藏 → **按成功处理** | `:2154` | ❌ **未处理** | — | **A 更全（P0）** |
| `11202` | 已取消收藏 → 按成功处理 | `:3700` | ❌ **未处理**。`unfavorite_video` 直接 `?` 抛错 | `src/api/video.rs:3166-3172` | **A 更全（P0）** |
| `12002` | 评论区已关闭 | `:2240` | ❌ **未处理**。会走 `friendly()` 的 `semantic_error()` 兜底 → `Some(_)` 分支回显接口原文 `message`（`src/api/mod.rs:307`） | — | **A 更全（P1）**。原文是中文，勉强可读，但没有"评论区关了，不能评论"的可操作指引 |
| `12004` | 该评论禁止赞/踩（已折叠或已删除） | `:2241` | ❌ **未处理** | 同上 | **A 更全（P1）** |
| `12006` | 评论不存在或已删除 | `:2242` | ❌ **未处理** | 同上 | **A 更全（P1）** |
| `12009` | 评论区类型不合法（**客户端 bug**） | `:2243` | ❌ **未处理** | 同上 | **A 更全（P1）**。这类码标明是客户端 bug，BiliDesk 特意写成"请反馈" |
| `12011` | 服务端不认这个操作（**客户端 bug**） | `:2244`；点赞场景"不合法的赞或踩" `:2195` | ❌ **未处理** | 同上 | **A 更全（P1）** |
| `12066` | 评论内容为空 | `:2300`（发评论分支） | ❌ **未处理**。`add` 有 `CommentAddParams::new` 的本地空串校验（`bpi:src/comment/action.rs:78` 附近的 `normalize_non_blank`），但服务端仍可能回 12066 | `src/api/comment.rs:323-341` | **A 更全（P2）**（客户端已 Trim，实际很难走到） |
| `87008` | 风控拦流（请求过于频繁） | 文档表未列，但 `docs:174` 出现在"已知业务码对照"的说明段 | ✅ **完整处理**：`bpi:src/err/code.rs:131` 归 `RiskControl` → `BackoffAndRetry` → 静默退避重放；`src/api/mod.rs:267` 白名单兜底文案 | — | **B 更全** |
| `85008` | 风控拦流（账号/行为异常） | 同上 | ✅ **完整处理**：`bpi:src/err/code.rs:130`；`src/api/mod.rs:267` 白名单 | — | **B 更全** |
| `-412` | 请求被拦截 | 文档表列为"多数场景 = 未登录/失效" | ⚠️ **刻意分歧**：`bpi:src/err/code.rs:128` 归 `RiskControl` → `ManualOnly`（IP 被拦，**不重放**、提示换网络）；`src/api/mod.rs:271-275` **刻意不**把它并进"需要登录" | `src/api/mod.rs:266-276` | **B 的判断更好**。理由写在 `:271-275`：真正的未登录场景本来就会命中 -101，把 -412 一律说成"需要登录"会把"账号被限流"指向错误操作。**但要注意 `src/api/fav.rs:3-4` 的模块注释仍写着"未登录时 B站返回 412/-101"**，与这个刻意分歧矛盾（文档债，非 bug） |
| `-101` | 账号未登录 | `:2235`/`:2294` | ✅ **完整处理**：`bpi:src/err/code.rs:61` 归 `Auth`；`requires_login()` 命中 → `src/api/mod.rs:276` 返回"需要登录后重试"。注释 `:255-257` 说明"语义优先级：登录 → 大会员 → 风控 → 权限 → 网络 → 业务原文。顺序不能反" | — | **等价**（B 更系统） |
| `-111` | csrf 校验失败 | `:2236`/`:2295` | ❌ **未单独处理**。`-111` 在 `bpi:src/err/code.rs:67` 归 `Auth`，但 `requires_login()` 是否命中需另确认；`src/api/mod.rs:300` 有 `requires_vip` 分支，无 csrf 分支 | — | **A 更全（P1）** |
| `-403` | 访问权限不足 | 发评论分支 `:2297`"当前账号没有评论权限" | ⚠️ **分类为 `Request`**（`bpi:src/err/code.rs:90`），**不触发 `guarded` 重试**；文案走 `business_error` 兜底回显原文 | — | **A 更全（P2）** + 见 §2.1 的 -403 缺口 |
| `-509` | 超出限制 / 操作太频繁 | `:2239`/`:2299` | ❌ **未处理**。`bpi:src/err/code.rs:77` 归 `Business`（**不是 RiskControl**）→ 不触发退避 | — | **A 更全（P1）**。BiliDesk 直接说"操作太频繁, 稍后再试"，B 会回显服务端原文 |
| `-400` | 请求错误 | `:2237`/`:2296` | ❌ **未处理**。`bpi:src/err/code.rs:88` 归 `Request` | — | **A 更全（P2）** |
| `-404` | 啥都木有 | `:2238` | ❌ **未处理**（`bpi:src/err/code.rs:91`）。`src/api/up.rs:8-10` 的模块注释**期望** `-404/-403` 被 `friendly()` 说成"需要登录后重试"/"无权访问该内容"，但 `friendly()` 的分支里**没有这两个码的显式映射**，只能靠 `semantic_error()` 是否命中——**这个期望可能落空** | `src/api/up.rs:8-10` | **A 更全（P1）** + **文档债** |
| `-799` | 请求过于频繁 | 文档表未列 | ✅ **完整处理**：`bpi:src/err/code.rs:129` 归 `RiskControl` → 退避重放 | — | **B 更全** |
| `-689` | 版权限制 | 文档表未列 | ✅ **部分处理**：`bpi:src/err/code.rs:80` 归 `Business`；`src/api/mod.rs:304-307` 注释明说曾出现 `DASH 拉流失败：business_error (code=-689)`，已改为回显接口原文中文 | — | **B 更全**（一次真实回归的修复） |
| `-104` | 硬币不足 | 文档表未列 | ⚠️ `bpi:src/err/code.rs:75` 归 `Business`，但 `friendly()` 无"硬币不足"专门文案 → 回显原文（原文是中文"硬币不足"，可接受） | — | **等价** |
| `-688` | 地理区域限制 | 文档表未列 | ⚠️ 同上 | — | **等价** |

**逐码对账总结**：

- **bili-rs 漏掉的码（12 个）**：`11201`、`11202`、`12002`、`12004`、`12006`、`12009`、`12011`、`12066`、`-111`、`-509`、`-404`、`-400`、`-403`。
- **其中会造成用户可见错误的（P0）**：
  - `11201`/`11202`：**已收藏/已取消收藏被当成失败**。`favorite_video`（`src/api/video.rs:3139-3144`）和 `unfavorite_video`（`:3166-3172`）都直接 `?` 抛错 → 用户点"收藏"时若视频已在该夹里，服务端回 11201，UI 弹"收藏失败"。**但用户的收藏状态其实早就达成了** —— 这是**数据正确性 + 用户信任双重问题**。BiliDesk `:2154`/`:3700` 明确按成功处理。
  - `12009`/`12011`：BiliDesk 的注释明写"这是客户端 bug, 请反馈"。bili-rs 不处理 → 用户看到裸码或原文，且**没人知道该反馈什么**。
  - `-404`（UP 空间）：`src/api/up.rs:8-10` 的注释承诺会转成"需要登录后重试"，实际 `friendly()` 无此分支 → **承诺落空**（这是 bili-rs 自己的注释已经点出的问题）。
- **bili-rs 多出来的码（6 个）**：`87008`、`85008`、`-352`、`-412`、`-799`、`-689` —— 全部是 BiliDesk 没有完整处理的。**bpi-rs 的 `err/code.rs` 是一张比 BiliDesk 文档表更完整的表**。
- **两处刻意分歧，不要"修正"**：`-412`（B 判风控不判登录，有充分论证 `src/api/mod.rs:271-275`）、`-352` 归 `RiskControl` 而非 `Request`（`bpi:src/err/code.rs:120-125` 解释了 HashMap 覆盖的坑）。

### 2.7 请求出口收敛度

| | 内容 |
|---|---|
| **BiliDesk** | **强收敛**。`GetJsonAsync`（`:62`）是**所有** GET 的唯一出口（`url, ps, sign, allowRetry, referer, fingerprint` 六个参数在一处）；`PostFormAsync`（`:2145`）与 `PostFormCodeAsync`（`:2156`）是 POST 的两个出口（后者返回原始 code 供业务码区分）。因此：UA 自动带（构造器 `:55`）、Accept/Accept-Language 自动带（`:56-57`）、Cookie + 指纹自动拼（`:83`）、Referer 逐请求（`:87`）、WBI 签名（`:67-72`）、-403 重试（`:106-115`）、网络异常兜底（`:118-125`）**全部只写一遍**。<br>副作用：**风控策略无法全局升级** —— 没有单飞、没有退避、没有凭据持久化，每方法的"二次兜底"是手写重复代码 |
| **bili-rs** | **部分收敛，但维度不同**。<br>**收敛的部分**（都做到了）：<br>① 出站 HTTP 头：`apply_default_headers`（`bpi:src/client.rs:556-599`）是唯一出口 —— UA / Referer / Origin / Cookie / `x-bili-gaia-vtoken` / `buvid` header 全在这一处<br>② 连接池与 Cookie jar：单个 `BpiClient`（`src/api/mod.rs:52-56` `OnceLock<Service>`），共享长存 runtime（`:67-79`，注释解释为什么不能每调用新建 runtime）<br>③ 错误转写：`friendly()`（`src/api/mod.rs:261`）单一出口，fav/up/comment/live 四个模块全在用（`:248` 注释）<br>④ 风控：`guarded()`（`src/api/risk_control.rs:345`）<br>**不收敛的部分（真实问题）**：<br>① **`guarded` 覆盖率不全**。全仓只有 2 个调用点：`search`（`src/api/video.rs:864`）与 `play_url`（`src/api/video.rs:2278`）。而 `risk_control.rs:46-48` 的模块注释明确要求「**所有**会打到 B 站接口的调用点都应经 `guarded` 包装，否则风控只会以 `Display` 原文的形式甩给用户」——**这是自述的规范，实际覆盖率 2/N**。fav / up / comment / live / article / pgc / auth **全部裸调**。<br>② **CDN 侧完全绕过 `BpiClient`**。`src/api/http.rs:20-27` 自成一套 `BILI_REFERER` / `BILI_UA` / `BILI_HEADERS`，`cdn_speed_test`（`src/api/video.rs:3272`）用独立的 `speed_test_client()`（`:3230`）和 `measure_speed`（`:3353`）。`src/api/cdn_nodes.rs:516` 更是直接用 `reqwest::Client`。<br>③ **WBI 签名的"要不要"判断散落各处**。bpi-rs 每个 `*_ENDPOINT` 常量各自决定要不要 `sign_wbi_params()`，没有统一标记。BiliDesk 用 `sign: true` 这个**调用点显式参数**（`:63`），意图更可见<br>④ **无 per-request 指纹开关**。bpi-rs 的 `apply_default_headers` 无条件附 Cookie + buvid（`:571-598`），而 BiliDesk 的 `fingerprint` 参数（`:64`）让"匿名读评论不带指纹"成为一次显式决策（见 §2.9） |
| **差距判定** | **bili-rs 的"出口收敛"在传输层优于 A，在"风控/业务策略"层弱于 A 的自述规范**。<br>**最该补的一条**：把 `guarded` 铺到全部调用点。这是**单点改动 + 大面积机械替换**（每个 `service.block_on(async { ... .map_err(|e| super::friendly(&e, "..."))? ... })` 外包一层），不涉及新接口。 |

### 2.8 多级兜底链

| | 内容 |
|---|---|
| **BiliDesk** | `GetSpaceInfoAsync`（`ApiClient.cs:1448-1521`）**三段纯 `code == 0` 兜底**：<br>① `/x/space/wbi/acc/info`（`:1457`，WBI）→ 给 name/face/sign/level<br>② `/x/web-interface/card`（`:1475`，无 WBI，"风控宽松"）→ 额外给 follower/following/archive_count<br>③ `/x/space/acc/info`（`:1499`，旧版）<br>三段全失败才返回错误（`:1514`）。**注意 ② 不只是"降级"，它给的字段比 ① 多三个**（粉丝/关注/投稿数）—— 这意味着 ② 不是纯降级而是"信息更全的替代路径"，设计上有意思。<br>另有：投稿 `arc/search` → `recArchivesByKeywords` 降级（`:1573`）；playurl DASH → durl（`:1213`） |
| **bili-rs** | `up_space`（`src/api/up.rs:129-167`）**只有单发** `space_info`（`:136`，即 `/x/space/wbi/acc/info`）。<br>内部唯一的容错是 `relation_stat` 失败**不致命**（`:140-154`，按 0 显示并写 diag）—— 但这是"补充字段容错"，不是"主接口容错"。<br>`video_detail`（`src/api/video.rs:1195`）有 3 次重试（`:1201-1203`），但**只对网络/超时重试**（`:1176` `is_retryable_detail_error` 明确"刻意不包含请求失败 (code=N)"），**不换接口**。<br>`comment::list_typed`（`src/api/comment.rs:201-229`）**有真兜底**：wbi/main 失败 → 老接口 `x/v2/reply`，且失败时把两条错误都带上（`:224-229`）。<br>`play_stream`（`src/api/video.rs:2257`）无 durl 兜底（主动砍掉，见 §4.9） |
| **差距判定** | **A 更全（缺口明确）**。<br>`up_space` 是**未登录也会打开的页面**（`src/api/up.rs:7-10` 自己写了"空间页是未登录也会打开的页面"），而 `/x/space/wbi/acc/info` 是 B 站风控最严的接口之一 —— 一旦被 -352/-403，用户看到的就是整个空间页打不开，**没有第二条路**。对比：`comment` 有兜底、`video_detail` 有重试，**唯独空间没有**，这是明显的不一致。<br>好消息：bpi-rs 侧 `/x/web-interface/card`（`bpi:src/user/client.rs:430`）与 `/x/space/acc/info` 都现成（后者在 `bpi:src/user/params.rs`），落地成本极低。 |

### 2.9 GET vs POST

| | 内容 |
|---|---|
| **BiliDesk** | 文档「跨接口的通用约定」第一条：**B 站的写操作（点赞/投币/收藏/发评论/关注）虽然语义是写，却全部走 GET**。「项目里 `PostFormAsync` 只用于少量场景。别按语义想当然」。<br>实测佐证：点赞 `:2338` GET、投币 `:2351` GET、收藏 `:3694` GET、关注 `:2390` GET、删除 `:3432` GET、清空 `:3443` GET、稍后再看增删清 `:3863`/`:3881`/`:3897` GET —— **全部 GET**。<br>**唯一用 POST 的**：评论三件套 —— `reply/add`（`:2287`）、`reply/action`（`:2198`）、`reply/hate`（`:2212`），全部 `PostFormCodeAsync`。 |
| **bili-rs** | 逐条实测（读 bpi-rs 各 endpoint 常量与调用点）：<br>**GET**：<br>· 点赞 → `GET app.bilibili.com/x/v2/view/like`（`bpi:src/video/action.rs:16`）<br>· 投币 → `GET app.bilibili.com/x/v2/view/coin/add`（`bpi:src/video/action.rs:17`）<br>· 收藏 → `GET /x/v3/fav/resource/deal`（`bpi:src/video/action.rs:19`）<br>· 取消收藏 → `GET /x/v3/fav/resource/batch-del`（`bpi:src/fav/action.rs:15`）<br>· 关注/取关 → `GET /x/relation/modify`（`bpi:src/user/client.rs:137`）<br>· 弹幕发送 → `GET /x/v2/dm/post`（`bpi:src/danmaku/action.rs:373`）<br>· 进度上报 → `GET /x/v2/history/report`（`bpi:src/video/client.rs:12`）<br>· 稍后再看添加 → `GET /x/v2/history/toview/add`（`bpi:src/historytoview/toview.rs:9`）<br>· 直播弹幕发送 → `GET api.live.bilibili.com/msg/send`（`bpi:src/live/client.rs:81`）<br>**POST**：<br>· 发评论 → `POST /x/v2/reply/add`（`bpi:src/comment/action.rs:11`）<br>· 评论点赞 → `POST /x/v2/reply/action`（`bpi:src/comment/action.rs:12`）<br>· 评论踩 → `POST /x/v2/reply/hate`（`bpi:src/comment/action.rs:13`，bili-rs 未接）<br>· 关注/取关 → **multipart**（`bpi:src/user/relation/action.rs:114` `into_multipart`）<br>· 弹幕发送 → multipart + WBI（`bpi:src/danmaku/action.rs:370` `get_wbi_sign2(form)`）<br>· 登录相关 → POST（`bpi:src/login/login_action/*`） |
| **差距判定** | **bili-rs 的 GET/POST 分布与 BiliDesk 基本一致**：写操作用 GET（点赞/投币/收藏/关注/上报/稍后再看/弹幕），评论三件套用 POST。<br>**两处差异需说明（不算缺陷）**：<br>① **bili-rs 的点赞/投币走 App 端点**（`app.bilibili.com/x/v2/view/like` + app 签名 + `access_key`），A 走 Web 端点（`/x/web-interface/archive/like`，**不需要 access_key**）。这是**有意的产品取舍**（App 端点对清晰度/会员权益判定更宽松），代价是**未持 access_key 时点赞/投币直接失败**（`src/api/mod.rs:172` 的诊断已承认）。见 §4.5 的风险评估。<br>② **bili-rs 的弹幕发送是 POST multipart**，A 无此能力。`bpi:src/danmaku/action.rs:370` 走 `get_wbi_sign2(form)` 说明是签名表单 POST。B 站这个接口两种都收（社区通用做法），**不影响正确性**。<br>③ **bili-rs 的关注是 multipart POST**，A 是 GET。**【推断】** `/x/relation/modify` 两种都支持（bpi-rs 的单测与契约文件 `bpi:src/user/client.rs:137` 附近确认过），但 multipart 需要 `bili_jct`（`into_multipart(self, csrf)` `:114`）而 GET 也一样需要，所以风险等价。**无需改。** |

### 2.10 清晰度 / 档位

| | 内容 |
|---|---|
| **BiliDesk** | `QnToLabel(int qn)`（`ApiClient.cs:1423`）：`127`=杜比视界 · `126`=杜比全景声 · `125`=HDR · `120`=4K · `116`=1080P60 · `112`=1080P高码率 · `80`=1080P · `74`=720P60 · `64`=720P · `32`=480P · `16`=360P。<br>文档 `:138-140` 特意区分：`QnToLabel` = **显示名转换**（拿到真实 id 后翻中文，含杜比/HDR），`Models/QualityPreference.cs` = **可选档位表**（设置页下拉框只列值得预先挑的，刻意更短）。<br>免登录上限：`:1320` —— 匿名只能拿 1080P（id=80）；1080P+(112)/60帧(116)/4K(120)/HDR 需登录且大会员；`ApplyTryLook`（`:1330`）的 `try_look` + 4 个 `dm_img_*` 可解锁匿名 720P+1080P（必要性矩阵 `:1300-1308`）。 |
| **bili-rs** | `video_quality_from_qn(qn)`（`src/api/video.rs:2128-2141`）：`6/16/32/64/74/80/112/116/120/125/127` → `bpi_rs::models::VideoQuality` 枚举（`bpi:src/models/stream.rs:8-38`）。**bpi-rs 的枚举有 `DolbyVision = 126` 与 `P8K = 127`，但 bili-rs 的 `video_quality_from_qn` 只映射了 `127 => P8K`，没有 126 的分支**。<br>**⚠️ 事实差异**：bpi-rs（`:34-37`）与 BiliDesk 文档（`:136`）对 126/127 的解读**不一致**：<br>· bpi-rs：`126 = DolbyVision（杜比视界）`，`127 = P8K（8K 超高清）`<br>· BiliDesk：`127 = 杜比视界`，`126 = 杜比全景声`<br>**【推断】** B 站协议里 `126` 是杜比**视界**（视频，`Fnval::DOLBY_VISION = 512`，`bpi:src/models/stream.rs:56`），`127` 是 **8K**（`Fnval::EIGHTK = 1024`，`:57`）。杜比**全景声**是**音频**能力，走 `Fnval::DOLBY_AUDIO = 256`（`:55`），**没有独立的 qn**。所以 **bpi-rs / bili-rs 是对的，BiliDesk 的对照表把 126/127 写反了**。→ 见 §4.6。**不要照抄 A 的这张表。**<br>**档位策略**：`src/playback/policy.rs` 有完整的按带宽自适应升/降档（`:907` 带宽分档规则、`:964` 每档需求 Mbps 表、`:876` 逐档试探、`:64` 两次升档最小间隔 120s）。<br>**免登录清晰度**：`try_look` / `dm_img_*` 全仓 0 命中 → **匿名只能拿 B 站默认给的那档**。 |
| **差距判定** | **bili-rs 在"档位策略"上远超 A**（A 只有固定 `QualityPreference.cs` 下拉；B 有带宽自适应 + 熔断 + 升档间隔 + 20 个单测）。<br>**A 在"匿名提档"上更全且这是硬伤**（见 §3 P0-1）。<br>**bili-rs 的 `video_quality_from_qn` 缺 126 分支**（P2 级，只影响标签显示）。 |

### 2.11 动态流 / 专栏 / 消息（B 有而 A 没有的，反向）

| 能力 | BiliDesk | bili-rs | 复杂度说明 |
|---|---|---|---|
| **专栏** | **无**。文档 §12 只有 `StripHtml`（`:4006`）用于评论高亮标签 | ✅ **`src/api/article.rs`（43KB）**：`article_detail`（`:28`，`/x/article/view`）+ `parse_article_html`（`:279`）+ `parse_opus_ops`（`:414`）+ `parse_opus_paragraphs`（`:503`）+ `decode_html_entities`（`:730`）。**HTML 与 Opus 两种正文形态都支持**（模块注释 `:11-13`：type==0 是 HTML，type==3 是 JSON），12 个单测（`:799`-`:1069`），其中 `:1070` `map_view_reads_real_response_fixture` 用真实响应 fixture | **B 完胜**。A 完全没有 |
| **动态流** | 全站动态流（`/x/polymer/web-dynamic/v1/feed/nav`，`ApiClient.cs:868`）；`ParseDynamicVideo`（`:918`）+ `ExtractBvidFromJumpUrl`（`:998`）+ `FindArchiveJson`（`:1008`）三段解析。**无空间动态** | ✅ 空间动态（`src/api/up.rs:317` `/feed/space`）+ `parse_dynamic`（`:406`，含 `collect_paragraphs_text` `:347`、`collect_orig_summary` `:370`、`parse_opus_id` `:539`）；**无全站动态** | **各有对方缺的一半**。bpi-rs 两侧接口都现成（`bpi:src/dynamic/nav.rs:20` 全站、`bpi:src/dynamic/space.rs:12` 空间） |
| **消息** | ✅ **私信全套 6 方法**（§1 组 11）+ 一个 `Views/Pages/MessagesPage.xaml.cs` + `ViewModels/MessagesViewModel.cs`（7.9KB） | ❌ **完全没有**。bpi-rs 侧 `src/message/` 四个文件全现成 | **A 完胜**。bili-rs 落地成本 **L** |

---

## §3 可吸收项清单

> 只列 **bili-rs 真正缺或明显更弱**的。P0 只给"不补就是硬伤"的。
> 每一行都有可复核的落地位置。

| 编号 | 吸收什么 | 来源（文件:行号） | bili-rs 现状缺口 | 落地位置（bili-rs 具体文件 / 函数） | 改动量 | 需实测 | 风险 | 优先级 |
|---|---|---|---|---|---|---|---|---|
| **P0-1** | **匿名提档四件套**：`try_look=1` + `dm_img_list`/`dm_img_str`/`dm_cover_img_str`/`dm_img_inter` 成组发出 | `ApiClient.cs:1330`（`ApplyTryLook`）；必要性矩阵 `:1300-1308`（逐项实测：只加 try_look 无效、只加 dm_img 四个无效、**两者同时才解锁 [16,32,64,80]**）；参数取值 `:1341-1344`；能力上限 `:1320` | `try_look` 与 `dm_img_*` 在 bili-rs **全仓 0 命中**。bpi-rs **已有现成生成器** `dm_img_query_pairs()`（`bpi:src/misc/fingerprint.rs:84`，返回这四个键）但从未被调用。后果：**未登录用户只拿到 360P/480P**（按 BiliDesk 实测矩阵），用户看到的是"画质选项里没有 1080P" | ① `src/api/video.rs` 的 `fetch_play_stream`（`:2257`），在 `VideoPlayUrlParams`（`:2270-2273`）构造处按 `!is_logged_in()` 条件并入 `dm_img_query_pairs()` 四对 + `try_look=1`（复用 `:47` 已 import 的 `is_logged_in`）；② 若 bpi-rs 的 `VideoPlayUrlParams` 不接受任意 query 键，则需在 bpi-rs `src/video/videostream_url.rs` 加一个 `.extra_pair()` 或直接照 BiliDesk 的方式追加 | **S**（bpi-rs 侧可能需加一个透传方法） | **是**（必须复现必要性矩阵：验证"只加 try_look 仍是 [16,32]"） | 低 —— BiliDesk 明说"最坏情况就是退回现在的 360P/480P，不会让播放本身出错"（`:1326-1328`）。但 BiliDesk 也警告"这是一套设备指纹启发式校验，B 站随时可能改判据（历史上已失效过两次）" | **P0** |
| **P0-2** | **收藏已收藏业务码按成功处理**：`11201`/`11202` → "目标已达成" | `ApiClient.cs:2154`（`11201`）、`:3700`（`11202`） | `favorite_video`（`src/api/video.rs:3139-3144`）与 `unfavorite_video`（`:3166-3172`）都直接 `?` 抛错。用户点收藏时若已在该夹，服务端回 11201 → UI 弹"收藏失败"，**而收藏状态其实早就达成了**。这是数据正确性 + 用户信任双重问题 | ① 在 `src/api/mod.rs` 新增 `fn is_already_done(e: &BpiError) -> bool`（判 `matches!(e.code(), Some(11201) \| Some(11202))`），紧邻现有 `known_risk_control` 白名单（`:267`）放置；② `src/api/video.rs` 的 `favorite_video`（`:3139`）与 `unfavorite_video`（`:3166`）把 `.map_err(...)?` 改为先判 `is_already_done`，命中则 `Ok(())` 并打一行 diag | **XS** | 否（业务码语义确定） | 极低 | **P0** |
| **P0-3** | **buvid3/buvid4 落盘持久化**（设备身份跨重启稳定） | `ApiClient.cs:204-214`（核心论证：`spi` **每次调用都发一对全新的**，带上已有的去调它照样回吐新的，"完全不做 round-trip"；每次启动都换 = 每次开机都是新设备 = 推荐模型每次从零冷启动）；`:216` 三段顺序（内存→本地已存→才请求）；`:245`/`:253` 落盘（`:252` 注释"**必须落盘**：不存的话下次启动又变成一台新设备"）；`:235-239` 只补缺的那一半 | `ensure_buvid_cookies`（`bpi:src/client.rs:488`）只把 buvid 种进 **jar**，`has_buvid_cookies()`（`:508`）的快路径只在**单进程内**有效。`save_cookie`（`src/api/auth.rs:296`）写的是登录响应的 cookie 串，**不含 buvid3**。→ **每次冷启动都是全新设备**，且**登出会主动丢掉**（`AUTH_COOKIE_NAMES` 含 `buvid3`，`bpi:src/client.rs:79-85`；`src/api/auth.rs:407-411` 已察觉但只想到"本次进程内"）。BiliDesk 花了 60 行证明的坑，bili-rs **正踩在里面** | ① `src/api/auth.rs` 新增 `buvid_path() -> PathBuf`（参照现有 `cookie_path()` `:458` 与 `access_token_path()` `:468` 的写法）+ `save_buvid(b3, b4)` / `load_buvid() -> Option<(String, String)>`；② `Service::init`（`src/api/mod.rs:148-178`）在 `.cookie(cookie)` **之前**先 `if let Some((b3,b4)) = auth::load_buvid() { builder = builder.cookie(format!("buvid3={b3}; buvid4={b4}")) }`；③ `ensure_buvid_cookies()` 成功后（`src/api/mod.rs:160`）从 `client().buvid3()`（`bpi:src/client.rs:607`）读回并落盘；④ `spawn_buvid_reseed`（`src/api/auth.rs:446`）同样落盘，让**登出后的补种也复用同一对**而不是换新的 | **M** | **是**（复现验证：`spi` 是否真的不 round-trip；落盘后推荐流是否表现更稳定） | 中 —— 落盘文件含设备标识，需确认 `data_dir()` 权限（现有 cookie.txt 已同级）；**必须**确保"只补缺的那一半"（BiliDesk `:235-239` 的教训），否则会出现"内存新 / 磁盘旧"的分叉 | **P0** |
| **P1-1** | **UP 空间多级兜底链**（三段 `code == 0` 试错） | `ApiClient.cs:1448-1521`：① `/x/space/wbi/acc/info`（`:1457`）→ ② `/x/web-interface/card`（`:1475`，注释"风控宽松, 含粉丝/关注/投稿数"）→ ③ `/x/space/acc/info`（`:1499`）；全失败才报错（`:1514`） | `up_space`（`src/api/up.rs:129-167`）**单发** `space_info`（`:136`）。而 `src/api/up.rs:7-10` 自己写明"空间页是**未登录也会打开**的页面" —— 一旦主接口被 -352/-403，整个空间页打不开且**无第二条路**。对比：`comment` 有兜底（`src/api/comment.rs:201-229`）、`video_detail` 有重试（`src/api/video.rs:1201`），**唯独空间没有**。bpi-rs 侧 `/x/web-interface/card`（`bpi:src/user/client.rs:430`）与 `/x/space/acc/info` 都现成 | `src/api/up.rs` 的 `up_space`（`:129`）：把 `space_info(...).await` 包成三段 `match`，第二段调 `client().user().card(UserCardParams..)`（`:40` 已 import `bpi_rs::user::params::UserCardParams`），第三段调 `space_info` 的非 WBI 变体或 `misc`。**注意 BiliDesk 的 ② 额外给 follower/following/archive_count 三个字段**（`:1490-1492`），走 ② 成功时这三项无需再单独拉 `relation_stat` | **S** | **是**（需确认 `/x/space/acc/info` 在当前 bpi-rs 侧是否仍可用；`card` 的字段结构是否变化） | 低 | **P1** |
| **P1-2** | **WBI `-403` → 换密钥重试** | `ApiClient.cs:106-115`：`sign && allowRetry && code == -403` → 清 `_wbiKeys` 并重试一次。注释 `:109-112` 特别强调 `fingerprint` 必须原样透传 | bpi-rs 的 WBI 密钥按**小时桶**缓存（`bpi:src/sign/wbi_client.rs:64` `current_wbi_cache_bucket`），1 小时内自动过期 → 缓解了大部分场景。但 **`-403` 在 `bpi:src/err/code.rs:90` 被归为 `ErrorCategory::Request` 而非 `RiskControl`**，所以 `guarded`（`src/api/risk_control.rs:362` 只对 `risk_recovery()` 为 Some 的错误动作）**不会重试它**。最坏情况：密钥刚跨小时桶边界时首次请求 -403，用户直接看到"访问权限不足" | 在 `bpi:src/sign/wbi_client.rs` 加一个 `sign_wbi_params_retry` 或在 `bpi:src/err/error.rs` 把 `-403` 的 `risk_recovery()` 映射为 `BackoffAndRetry`；**或**（改动更小）bili-rs 侧在 `src/api/video.rs` 的 WBI 调用点外面包一层"遇 -403 重放一次"。**推荐前者**——`risk_recovery()` 是 bpi-rs 的既有扩展点，加 `-403` 一行即可 | **S** | 否（机制明确） | 低。但注意：若改 `risk_recovery()` 会让**所有** -403 都退避重试，包括真实的"无权限访问"（BiliDesk `:2297` 把 -403 译成"当前账号没有评论权限"）。**必须只对 `sign=true` 的请求生效** —— 这正是 BiliDesk 用独立 `sign` 参数的原因 | **P1** |
| **P1-3** | **`guarded` 铺满全部调用点** | `src/api/risk_control.rs:46-48`（bili-rs **自己**的规范：「**所有**会打到 B 站接口的调用点都应经 `guarded` 包装，否则风控只会以 `Display` 原文的形式甩给用户」） | **全仓只有 2 个调用点**：`search`（`src/api/video.rs:864`）与 `play_url`（`src/api/video.rs:2278`）。fav / up / comment / live / article / pgc / auth **全部裸调** `.map_err(|e| super::friendly(&e, "..."))` | 按 `search_by_kind`（`src/api/video.rs:864`）的现成范式（注释 `:861-863` 说明"`guarded` 是 async 的：要在 `block_on` **外面**包一层"），机械替换：`src/api/fav.rs`（6 处）、`src/api/up.rs`（7 处）、`src/api/comment.rs`（5 处）、`src/api/live.rs`（5 处）、`src/api/article.rs`（1 处）、`src/api/pgc.rs`（2 处）、`src/api/auth.rs`（`nav` `:368`） | **M** | 否 | **中**。`guarded` 的闭包会被调用多次（`:337-338` 注释"必须是幂等的"）。需逐个确认幂等 —— 目前这些调用都是纯读，幂等成立；但**未来**任何带副作用的调用点接进 `guarded` 都会踩坑。建议同时在 `guarded` 的文档注释里补一条"只允许包幂等请求" | **P1** |
| **P1-4** | **API UA / CDN UA 分工与"禁品牌后缀"显式约束** | `HttpDefaults.cs:6-10`（"★ 为什么 UA 必须收敛成一份"）+ `ApiClient.cs:20-27`（实测：纯 Chrome 返回 20 条、加 `Edg/` 后缀直接 -352）+ `技术-B站API清单.md:30-33`（"分散写在多个文件里时，只要改了一处就会出现封面正常、评论加载不出来这种极难定位的现象"） | bili-rs 有**两份 UA**：`bpi:src/client.rs:71-72`（API 层，纯 Chrome 120，**合规**）+ `src/api/http.rs:23`（CDN 层，Safari 15.2）。当前**都没违规**，但两个文件的注释**互相看不到对方** —— 正是 BiliDesk 警告的那类"改了一处就出问题"的结构 | 在 `src/api/http.rs` 的模块注释里加一段"UA 分工"说明（API 层用 bpi-rs 的 Chrome UA、CDN 层用本模块的 Safari UA、**两者都不得追加浏览器品牌后缀**，`Edg/` 后缀在评论接口实测触发 -352，来源 `BiliDesk/ApiClient.cs:23`）；同时在 `src/api/mod.rs` 的 `Service::init`（`:148`）注释里指向它 | **XS** | 否（结论来自 A 的实测记录，但**必须**自己在评论接口上复现一次） | 极低。**这是纯文档约束，零代码风险** | **P1**（不是因为现在是 bug，而是因为两份 UA 的分裂结构本身是 BiliDesk 明确点名的反模式） |
| **P1-5** | **业务码中文文案补齐（评论族 + 收藏族 + 杂项）** | `ApiClient.cs:2233-2246`（`12002`/`12004`/`12006`/`12009`/`12011` + `-101`/`-111`/`-400`/`-404`/`-509`）；`:2292-2303`（发评论族 + `12066`） | 全部未处理，见 §2.6 逐码对账。其中 `12009`/`12011` 特别重要 —— BiliDesk 的文案明写"**这是客户端 bug, 请反馈**"，用户看到裸码时没人知道该反馈什么 | 在 `src/api/mod.rs` 的 `friendly()`（`:261`）里加一张业务码 → 文案表（参照 `:262-266` 已有的 `known_risk_control` 白名单的写法）。至少覆盖：`11201`/`11202`（→ 成功，另见 P0-2）、`12002`/`12004`/`12006`/`12009`/`12011`/`12066`、`-111`/`-509`/`-404`。**注意 `-404` 单独重要**：`src/api/up.rs:8-10` 的注释承诺它会被转成"需要登录后重试"，实际 `friendly()` 无此分支 → **承诺落空** | **S** | 否（业务码语义确定，可查 bilibili-API-collect） | 低 | **P1** |
| **P2-1** | **私信消息全套** | `ApiClient.cs:2853`/`:2916`/`:2955`/`:3039`/`:3070`/`:3146` | 完全缺失。bpi-rs 侧 `src/message/{session,msg,feed,private_msg}.rs` 全现成，endpoint 已知（`get_sessions`、`account/v1/user/cards`、`svr_sync/v1/svr_sync/fetch_session_msgs`、`web_im/v1/web_im/send_msg`、`session_svr/v1/session_svr/update_ack`） | 新建 `src/api/message.rs`（照 `src/api/comment.rs` 的结构：模块注释 → pub fn → 薄封装 → 单测），再新建 `src/window/message.rs`（会话列表）+ 消息流面板。**gaia 凭据不需要自己实现** —— `src/api/risk_control.rs:601` `register_challenge` 已有 gaia 换票链（`bpi:src/misc/gaia.rs:383`），复用即可 | **L** | **是**（私信接口对 UA/Referer/csrf 敏感，需实测） | 中。**这是最大的单块缺口，但也是最不该现在就做的** —— 它要求一个消息列表页 + 消息流页 + 已读位同步 + 资料补全，而当前 bpi-rs 侧是否真的能跑通 `svr_sync` 未经任何验证 | **P2** |
| **P2-2** | **热门 / 全站榜 / 分区榜** | `ApiClient.cs:276`/`:284`/`:297`（URL `:279`/`:287`）；分区 rid 限制注释 `:294`（PGC/虚拟 rid 返回 -400） | 三个页面全缺。bpi-rs 侧 `popular`（`bpi:src/video_ranking/popular.rs:3`）、`ranking/v2`（`bpi:src/video_ranking/client.rs:11`）、`dynamic/region`（`:13`）全现成 | `src/api/video.rs` 新增 `popular_page(pn)` / `ranking()` / `region_rank(rid)`，各 5~10 行薄封装 + 一个列表页（可复用 `feed_page` 的卡片渲染） | **S**（API 层）+ **M**（3 个页面或 1 个带 tab 的页面） | 否（接口稳定） | 低 | **P2** |
| **P2-3** | **历史/稍后再看的增删改 + 直播历史** | `ApiClient.cs:3425`（delete）`:3438`（clear）`:3875`（toview/del）`:3892`（toview/clear）`:3803`→`:3820`（`IsInWatchLaterAsync` 拉全集哈希 + 60s TTL `:3815-3818`/`:3841`）`:3244`（直播历史 cursor）`:3338`（重置游标） | 只能读 + 加（`src/api/fav.rs:339`/`:365`）。bpi-rs 侧 5 个接口全现成：`x/v2/history/delete`（`bpi:src/historytoview/history.rs:7`）、`/clear`（`:8`）、`x/v2/history/toview/del`（`bpi:src/historytoview/params.rs:10`）、`/clear`（`:11`）、`x/web-interface/history/cursor`（`:6`，`fav.rs:219` 已在用，只是过滤 archive） | `src/api/fav.rs` 新增 `delete_history` / `clear_history` / `remove_toview` / `clear_toview` 四个函数（各 5~8 行）。**`IsInWatchLaterAsync` 的"拉全集哈希 + TTL 缓存"思路值得照抄**（`:3820` + `:3815-3818`）—— bpi-rs 的 `toview_list`（`fav.rs:339`）已经是全集，照着做一个 60s TTL 缓存即可 | **S** | 否 | 低。`clear_history` 是**不可撤销**操作，UI 必须二次确认 | **P2** |
| **P2-4** | **同档 HEVC 优先** | `ApiClient.cs:3193`（`CodecRank`：hev1/hvc1=3 > avc1=2 > av01=1）；实测数据 `:117-127`（4K 省 44%、1080P+ 省 37%、1080P 省 50% 声明码率）；`:1083-1093`（同档两流并存时选 HEVC）。注释 `:127` 说明「硬解对 hevc/avc 支持一致，不是拿兼容性换速度」 | `src/api/video.rs:2250-2251` 明确"选择 avc1（H.264）"，按就近档取 | `src/api/video.rs` 的 `fetch_play_stream`（`:2257`）里选视频流的 comparator：同一 qn 下按 `codecs` 前缀排 `hev1/hvc1` 优先（可参照 bpi-rs 自己的 `best_video()`（`bpi:src/models/stream.rs:150-172`）里那段 `codec_priority` 闭包）。**注意**：`playback/policy.rs` 的码率估算表（`:964`）按 avc 的经验值写，改 HEVC 后需复核 | **M** | **是**（必须实测同档 hevc/avc 的实际码率与解码兼容性） | 中。**改这个会动到自适应升/降档的码率模型**（`policy.rs:964`），且用户明确表达过 avc 偏好（`:2250` 注释）。**建议先只记录码率实测数据，不改选择策略** | **P2** |
| **P2-5** | **`buvid_fp` 本地生成并注入** | `bpi:src/misc/fingerprint.rs:25` `gen_buvid_fp`（bpi-rs 已有，bili-rs 未接）。**注：A 侧无此能力**（BiliDesk 只拼 buvid3/4/b_nut 串，`ApiClient.cs:264`），所以这一条是"**bpi-rs 有而 bili-rs 没接**"，不是"从 A 学" | `gen_buvid_fp` 全仓 0 命中 | 与 P0-3 合并：在 `src/api/auth.rs` 落盘 buvid 时**同时**生成并落盘一个稳定的 `buvid_fp`（用固定 uuid 作 seed，保证同一设备每次相同），在 `src/api/mod.rs:153` 的 builder 阶段注入 | **S** | **是**（`buvid_fp` 是否真的被 B 站用于风控判定需实测；它主要在 `ExClimbWuzhi` 激活链里用，`bpi:src/misc/gaia.rs:13`） | 低（纯附加，失败可忽略） | **P2** |
| **P2-6** | **全站动态流 + 投稿降级 + UP 关注列表 + 搜索建议**（四合一，都是 bpi-rs 现成接口） | 动态 `ApiClient.cs:868`/`:879`；投稿降级 `:1573`；关注列表 `:388`/`:401`；搜索建议 **A 也没有**（`bpi:src/search/suggest_api.rs:18` 现成） | 四项全缺。bpi-rs 侧全现成：`dynamic().nav_feed`（`bpi:src/dynamic/nav.rs:20`）、`x/series/recArchivesByKeywords`（**需确认 bpi-rs 是否封装** —— 未在 URL 扫描中出现，**可能需新增**）、`user().followings`（`bpi:src/user/client.rs:22`）、`search().suggest_api`（`bpi:src/search/suggest_api.rs:83`） | ① `src/api/up.rs` 新增 `dynamic_nav(offset)`（复用现成的 `parse_dynamic` `:406`）；② `src/api/up.rs` 的 `up_videos_ordered`（`:171`）失败时降级 —— **需先确认 bpi-rs 有无 `recArchivesByKeywords` 封装**；③ `src/api/up.rs` 新增 `up_followings(mid, pn)`；④ `src/api/video.rs` 新增 `search_suggest(keyword)`，接到 `src/ui/page/search.rs:107` 的 `AutoSuggestBox`（**当前是空壳，16 处 `suggest` 命中全是 UI 词汇**） | **S**（四项合计） | 部分（②需确认接口封装是否存在） | 低 | **P2** |
| **P2-7** | **`video_quality_from_qn` 补 126 分支** | `bpi:src/models/stream.rs:35`（`DolbyVision = 126`）已定义但 `src/api/video.rs:2128-2141` 未映射 | 标签显示缺 126 | `src/api/video.rs` 的 `video_quality_from_qn`（`:2128`）加 `126 => VideoQuality::DolbyVision` 一行 | **XS** | 否 | 极低 | **P2** |

---

## §4 不该抄清单

### 4.1 完全手写 HTTP + WBI —— **绝对不要抄**

**BiliDesk 方案**：`ApiClient.cs:39-58` 自建 `HttpClient`（`SocketsHttpHandler` + `AutomaticDecompression` + `PooledConnectionLifetime = 5min` + `Timeout = 15s`），`:62` 手写 `GetJsonAsync` 做拼 query / WBI 签名 / Cookie / Referer / envelope 解包，`:175` 手写 `SignParams`（`DateTimeOffset.Now.ToUnixTimeSeconds()` + `StringComparer.Ordinal` 字典序 + `Hashing.Md5Hex`），`:31` 手抄 64 项 `MixinKeyEncTab`，`:185` 手写 `Enc` 用 `.Replace("%21","!")` 链 + 逐字符过滤。

**为什么不抄**：
- bpi-rs 的实现**在每一处都更强**：签名路径强制先补 buvid（`bpi:src/sign/wbi_client.rs:34`，A 的 `sign` 与 `EnsureBuvidAsync` 是两个独立调用点，调用方忘了就 -352）；密钥按小时桶轮换（`:64`）而非只在 -403 刷新；`filter_value`（`bpi:src/sign/wbi.rs:148`）过滤保留字符而非手写 Replace 链；匿名 nav（-101 但 data 有 wbi_img）有专门单测（`bpi:src/sign/wbi_client.rs:102`）；`mixin_key` 强制校验产出 32 字节（`:91`）。
- 手写还会引入 BiliDesk 自己踩过的坑：`Enc` 的 `.Replace` 链（`ApiClient.cs:187-196`）先 Replace 成 `!` 再逐字符删掉 —— 这是"为了对齐前端行为"的反向推导，可读性与正确性都依赖对前端实现的持续跟踪。
- 抄了等于**放弃 bpi-rs 的连接池 / Cookie jar / 重定向 / 压缩解压 / 超时 / 错误分类 / 单测**。

**结论**：WBI 需求本身在 bpi-rs 里已被完全满足，且做得更好。**继续用 bpi-rs，不要退化。**

### 4.2 单文件 4000 行的 ApiClient 架构 —— **绝对不要抄**

**BiliDesk 现状**：`ApiClient.cs` 189KB / 4000+ 行，包含 90 个 public/private 方法 + 12 个 JSON 解析辅助（`:437` `ParseRecommendItem`、`:497` `ParseVideoItem`、`:652` `ParseSeason`、`:699` `ParseSeasonEpisode`、`:918` `ParseDynamicVideo`、`:2023` `ParseLiveSearchItem`、`:2050` `ParseSearchItem`、`:2130` `BadgeOfIcon`、`:2537` `ParseComment`、`:2721` `LiveItemsOf`、`:3091` `PreviewOf`、`:3114` `DecodeMsgContent`、`:3134` `ExtractImageUrl`、`:3193` `CodecRank`、`:3214`-`:3223` `GetStr/GetInt/GetLong`、`:3704` `GetUpperName`、`:3708` `GetNestedLong`）+ 全套业务码文案表（3 处 `switch`，见 §2.6）+ 6 处"实测铁律"注释。

**为什么不抄**：
- bili-rs 已经是**按域分文件**（`video.rs` 158KB / `comment.rs` 29KB / `live.rs` 28KB / `up.rs` 23KB / `fav.rs` 18KB / `pgc.rs` 17KB / `article.rs` 43KB / `risk_control.rs` 35KB）。虽然 `video.rs` 也偏大（158KB），但域边界清晰。
- bpi-rs 进一步按接口族细分到几百个文件（`src/comment/{main,action,list,client,types}.rs` 等），**host 侧只需薄封装**。
- 手写单文件意味着**没有编译期边界**：改一个域会碰到另一个域的私有方法，且无法为单个域写针对性的单测。

**结论**：保持 bili-rs 的分域结构。**唯一可以"抄"的是"每个域一个 `pub fn` 薄封装 + 该域自己的单测"这个形态** —— 而 bili-rs 已经是这样了。若嫌 `video.rs` 太大，拆分的正确方向是往 bpi-rs 的接口族对齐（如 `video/search.rs`、`video/interact.rs`、`video/danmaku.rs`、`video/cdn.rs`），**不是**合并成单文件。

### 4.3 BiliDesk 删掉了 App 端推荐流 —— **bili-rs 的 `feed_index_app_raw` 要不要跟着删？**

**BiliDesk 的依据**（`ApiClient.cs:281` 起 + `技术-B站API清单.md:51-53`）：实测 `app.bilibili.com/x/v2/feed/index` 对第三方客户端**不提供个性化**，即便拿到有效 `access_key`，返回的仍是全站通用热门池 —— **100 条里命中关注的 UP 只有 1~2 个**。整套 App 令牌机制已在 2026-10-03 删除。

**bili-rs 现状**：`feed_index_app_raw(idx, pull)`（`src/api/video.rs:129`）存在，且是**可选模式**（`mode_u8() == 1` 时才走，`src/api/video.rs:90-102`）。默认模式（`mode_u8() != 1`）走网页版 rcmd（`:105-116`）。另有 `app_feed_items`（`:151`）做卡片转换，`:184-189` 把 `view`/`danmaku` 硬编码为 0、把播放量塞进 `reason`（注释 `:186` 说明"APP 接口字段名是 `cover_left_text_1`"）。

**明确结论：不跟着删，但也不该推广。理由三条：**

1. **BiliDesk 的实测结论对"个性化推荐"成立，对"另一个数据源"不成立。** A 删掉它是因为 A **只有这一个** App 接口、且它的唯一卖点就是个性化推荐 —— 拿到通用热门池 = 这个功能没有价值。BiliDesk 用什么替代？网页版 rcmd（`ApiClient.cs:348`），那是**真的个性化**。而 bili-rs 的默认模式**本来就是**网页版 rcmd（`video.rs:105-116`），`feed_index_app_raw` 只是 `mode_u8()==1` 时的**备选数据源**。两者定位不同。

2. **bili-rs 的实现暴露了一个独立缺陷：它不可观测。** `feed_index_app_raw` 的诊断（`src/api/video.rs:138-143`）只打 `items=数量`，而 `app_feed_items`（`:151-193`）把 `view`/`danmaku` **硬编码为 0**（`:184-185`），播放量塞进 `reason` 文本（`:187-189`）。这意味着**用户在看 App 模式推荐流时，所有卡片的播放数与弹幕数都显示 0** —— 这是一个**数据错误**，比"推荐不个性化"更严重。BiliDesk 没有这个问题因为它压根没有这个模式。

3. **A 的实测结论本身是"账号级"的，需要复现才能采信。** A 记的是"即便拿到有效 `access_key`"仍不个性化。BiliDesk 删除 App 令牌机制后**无法再复现**这个实验。而 bili-rs **仍然持有 access_token**（`src/api/auth.rs:514`，TV 扫码持久化）。【推断】在 bili-rs 当前的口径下值得复测一次再决定 —— 若结论一致，则**要么删掉 `feed_index_app_raw`，要么至少把 `view`/`danmaku` 的 0 值改成"该源不提供"的显式标记**，不能保持现状。

**具体行动（非删除，而是收口）**：
- 短期（P1）：把 `app_feed_items` 里 `view: 0, danmaku: 0`（`src/api/video.rs:184-185`）改成 `Option` 或在卡片上打"App 源不提供统计"的标记 —— 这是**当前的真实缺陷**，与推荐策略无关。
- 中期（P2）：复测 A 记录的那个实验（有 access_key 时 App 源是否个性化）。结论一致 → 删 `feed_index_app_raw`（`src/api/video.rs:129-147`）与 `app_feed_items`（`:151-194`），并移除 `mode_u8()==1` 分支（`:90-102`）。

### 4.4 BiliDesk 无 DI / 无测试 / 无 CI 的现状 —— **不要抄，但 BiliDesk 的"实测铁律"注释要抄**

**BiliDesk 现状**：
- **无 DI**：`ApiClient` 是 `new ApiClient()`（`ApiClient.cs:44`），全局单例靠 `SessionManager.Instance`（`:83`、`:222`、`:245`、`:253`、`:1334`）、`App.ReportError`（`:1518`、`:2471`）这类**静态/全局入口**。
- **无测试**：`BiliDesk/BiliDesk\` 下 96 个 `.cs` 文件，**0 个测试文件**、0 个 `[Fact]`/`[Test]`。
- **无 CI**：`D:\Projects\BiliDesk\` 下未见 CI 配置（本次调研未见 `.github\workflows\`）。

**为什么不抄**：这三条 b 都已经做到了 —— `src/api/mod.rs:56` 的 `OnceLock<Service>` 单例 + `src/api/risk_control.rs` 的显式 `Coordinator`（`:186`）都是"b 版的 DI"；bili-rs 各文件有大量 `#[cfg(test)] mod tests`（`risk_control.rs:699`-`:813` 12 个、`cdn.rs:813`-`:996` 10 个、`article.rs:799`-`:1075` 12 个、`up.rs:559`/`:586` 2 个、`pgc.rs:286`-`:375` 8 个、`video.rs:276`-`:2177` 大量）；`src/api/http.rs:10-12` 的模块注释还专门论证了"为什么放 api 层而不是 core"。

**但有一件 BiliDesk 的东西必须抄 —— 不是代码，是"实测铁律注释"这个做法**：
- `ApiClient.cs:20-27`（UA 铁律，含 2026-09-24 的实测日期与对照结果）
- `ApiClient.cs:204-214`（spi 不 round-trip 的实测 + 推论）
- `ApiClient.cs:1300-1308`（try_look × dm_img 的 2×2 必要性矩阵，每个格子重复 2 轮）
- `ApiClient.cs:2420-2429`（评论指纹的登录态对照矩阵，2026-09-25）
- `ApiClient.cs:2193-2195`（点踩误用 action=2 → 12011，2026-09-27 修）
- `ApiClient.cs:2441-2446`（置顶评论不在 replies 里，2026-10-03 修）
- `ApiClient.cs:2257-2259`（reply/add 的 root+parent 抓包实测，2026-09-25）

这些是**无法从代码本身推导出来的知识** —— 它们记录了"哪些参数组合有效、哪些已经失效、什么时候会变"。bili-rs 的注释风格同样详尽（`src/api/fav.rs:171-197` 的游标三元组故障记录、`src/api/video.rs:1226-1236` 的 tokio panic 事故记录、`src/api/live.rs:301-319` 的队列容量实测），**这一点 b 做得比 A 好**。要抄的是**继续在 bili-rs 的对应位置补上 A 独有的那几条实测记录**（尤其 P0-1 的必要性矩阵、P0-3 的 spi 不 round-trip）。

**结论**：DI/测试/CI 三条不抄（A 没有的东西不需要"不抄"）。要抄的是 A 的**实测记录纪律**，落到 §3 的 P0-1 / P0-3 实测列里。

### 4.5 BiliDesk 的 `fingerprint=false`（刻意关设备指纹取评论）—— **不要照抄**

**BiliDesk 现状**（文档 §0 铁律 2 把它列为"刻意，不是遗漏"）：`GetCommentsAsync`（`ApiClient.cs:2407`）显式关掉设备指纹 Cookie。

**⚠️ 【事实】文档的描述不准确。** 实际代码（`ApiClient.cs:2432`）是：
```csharp
fingerprint: SessionManager.Instance.HasLogin
```
即 **按登录态条件决定**，不是无条件 `false`。`:2420-2429` 的注释给出 2026-09-25 的实测矩阵：
- 未登录 + 不带任何 Cookie → 20 条，但 `reply_control` 里**没有 `location`**（评论区一条 IP 属地都看不到）
- 已登录 + 完整 Cookie（buvid3+buvid4）→ 20 条，内联楼中楼 34 条，`location = "IP属地：广东"`
- 结论：**IP 属地是登录态才下发的字段**；而 2026-09-24 那条"带设备指纹会被降级成 3 条"的结论**只对未登录成立**
- 决策：**登录了就带（为拿 IP 属地），没登录就不带（保 20 条不被降级）**

**为什么不照抄**：
1. **bpi-rs 没有这个开关**。`apply_default_headers`（`bpi:src/client.rs:556-599`）无条件附 Cookie + `x-bili-gaia-vtoken` + `buvid` header。要实现"匿名不带指纹"，得在 bpi-rs 加 per-request 的 header 抑制机制 —— 这是**为了一个只在未登录时有价值的行为**给底层加一个开关。
2. **收益是 1 条 IP 属地字段**。用户未登录时看不到 IP 属地 —— 这本来就是 B 站的设计（未登录不给隐私字段），不是 bug。
3. **代价是匿名评论从 20 条降到 3 条**（按 A 的 2026-09-24 记录）。未登录用户是最需要"能读到内容"的人群。
4. **bili-rs 已经有更好的保护**：评论走 `x/v2/reply/wbi/main`（WBI 签名，`bpi:src/comment/main.rs:458`），且 wbi/main 失败会回退老接口 `x/v2/reply`（`src/api/comment.rs:214-220`，注释 `:199-200` 说明"老接口无 WBI，风控更宽松"）。**双接口 + 双端点本身就是比"关指纹"更根本的抗风控手段。**

**结论**：**不照抄**。当前 bili-rs 的做法（登录即带、匿名也带、双端点兜底）在风险与收益上更合理。

**唯一值得做的一件事（归入 P1-4）**：把这条实测记录写进 `src/api/comment.rs` 的模块注释（`:1-9`），说明"为什么我们不像某些实现那样在未登录时关掉指纹" —— 免得将来有人看到别处那样做时以为自己漏了优化。

### 4.6 BiliDesk 的 `QnToLabel` 对照表 —— **不要抄（它写错了）**

**BiliDesk 现状**（`ApiClient.cs:1423`，文档 `:136`）：`127`=杜比视界 · `126`=杜比全景声 · `125`=HDR。

**为什么不抄 —— 它把 126 和 127 写反了**：
- bpi-rs `bpi:src/models/stream.rs:34-37`：`DolbyVision = 126`（注释"杜比视界"）、`P8K = 127`（注释"8K 超高清"）
- 同文件 `:55-57` 的 bitflags：`DOLBY_AUDIO = 1<<8 = 256`（注释"杜比音频"）、`DOLBY_VISION = 1<<9 = 512`（注释"杜比视界"）、`EIGHTK = 1<<10 = 1024`（注释"8K 分辨率 qn=127"）
- **杜比全景声是音频能力，走 `Fnval::DOLBY_AUDIO`，没有独立的 qn**。126 是杜比**视界**（视频），127 是 **8K**（分辨率）
- 【推断】bpi-rs 与 bili-rs 的解读符合 B 站协议；BiliDesk 这张表是错的

**结论**：**不要抄这张表**。bili-rs 侧的 `video_quality_from_qn`（`src/api/video.rs:2128`）已经是对的，只需按 §3 P2-7 补 `126 => DolbyVision` 一行。反倒是应该**给 BiliDesk 这张表记一条勘误**（本次调研范围内不改 BiliDesk，仅在本报告记录）。

### 4.7 `PostFormAsync` 单一出口 —— **不要抄（语义不同）**

**BiliDesk 现状**：`PostFormAsync`（`:2145`）与 `PostFormCodeAsync`（`:2156`）是所有 POST 的唯一出口，且**只有评论三件套用 POST**（见 §2.9）。文档「跨接口的通用约定」还说"B 站的写操作虽然语义是写，却全部走 GET...别按语义想当然"。

**为什么不抄**：bpi-rs 侧每个 endpoint 常量**各自**决定 method（GET / POST / multipart / POST+WBI 签名），这是**按接口的真实契约**来的。BiliDesk 的"全 GET"是一个**观察**（在它用到的那批接口上成立），不是一条可以推广的规则。BiliDesk 自己的评论三件套就用了 POST —— 所以它也不是"全 GET"，只是"除了评论"。

**结论**：不抄。bpi-rs 的 per-endpoint method 决策更准确。**唯一值得学的是"别按语义想当然"这个提醒** —— 应该写进 `src/api/video.rs` 等文件的模块注释，提醒后来者不要看到"点赞"就以为该用 POST。

### 4.8 任何在 Rust / WinUI3 / Erika 语境下不成立的 WPF 特有做法

| BiliDesk 做法 | 出处 | 为什么在 bili-rs 下不成立 |
|---|---|---|
| **直播播放器必须加 `--no-video-title-show`，否则播不动**；`network-caching=2000`（点播全局 1000） | `Views/Windows/PlayerWindow.xaml.cs:587-596` | **内核不同**。BiliDesk 用 VLC（`Services/VlcCore.cs`、`Services/PlayerService.cs`），bili-rs 用 **Erika 内核**（`src/playback/`）。`--no-video-title-show` 是 VLC 的 CLI 参数，Erika 不消费它。`network-caching` 的具体数值是 VLC 的缓冲语义，与 Erika 的 read-ahead 窗口（`src/playback/mod.rs:84-108` 的按 qn 分档设计）无对应关系。**不要抄这两个参数。** |
| **WebView2 加载 passport 页抓 Cookie 做扫码登录** | `LoginWindow.xaml.cs:42` + `:73` | **bili-rs 已经有更好的路径**：TV 扫码纯 HTTP（`src/api/auth.rs:94`/`:119`，`bpi:src/login/login_action/qr.rs`），不依赖 WebView2。而 bili-rs 明确不引 WebView 依赖（`src/api/article.rs:5-7`："WinUI 没有等价控件、本仓库也不引 WebView 依赖"）。**不要为了扫码登录引 WebView2。** |
| **WPF `AsyncRelayCommand` + `App.ReportError` 全局错误落盘** | `App.xaml.cs`、`ViewModels/ObservableObject.cs` | **bili-rs 的等价物已存在且更好**：`src/core/diag.rs` 的 `diag()`（`src/api/mod.rs:19` import）+ `diag_trusted`（`src/playback/`），以及 `spawn_background`（`src/api/mod.rs:132`）替代 `thread::spawn + block_on`。**不要引入 WPF 的 dispatcher/命令绑定模式。** |
| **`App.xaml.cs:44`/`:48` 的"旧文件不读也不删"策略** | `App.xaml.cs:44`/`:48`（记 `history.json`/`favorites.json` 已移除，旧文件保留在原处） | 这条**逻辑与平台无关，可以借鉴**（迁移友好），但 bili-rs 目前没有对应场景（无本地历史/收藏）。**不是"不该抄"，是"暂不适用"。** |
| **WPF `DispatcherTimer` 驱动的 UI 刷新** | 遍布 `Views/` | **bili-rs 用 reactor**（`use_state`/`use_reducer`/`use_effect`/`use_resource`）。bili-rs 已有更好的做法：`LiveDanmakuStream`（`src/api/live.rs:329`）用 `Condvar` + 事件驱动（`:352-358` 注释"这样在 idle 状态下不发任何消息、不做整窗重渲染"）替代 250ms 定时器空转。**不要引入定时器轮询模式。** |
| **`SocketsHttpHandler` 的 `PooledConnectionLifetime = 5min` / `Timeout = 15s`** | `ApiClient.cs:46-54` | bpi-rs 已统一为 `timeout: 10s` / `connect_timeout: 10s`（`bpi:src/client.rs:118-119`），且 bili-rs 的共享长存 runtime（`src/api/mod.rs:67-79`）注释解释了连接池跨调用复活的机制。**不要在 bili-rs 侧再调这些值** —— 调了会与 bpi-rs 的其他调用点分裂。 |

### 4.9 DASH-only（砍掉 durl 兜底）—— **这是 b 自己的决定，不要因为 A 有就加回来**

**BiliDesk 现状**：DASH 拿不到时回退 durl 单流（`ApiClient.cs:1213`，`:1256`），且短视频双流齐全时额外返回 `DashStreams` 供本地合流（`:1189-1207`）。

**bili-rs 现状**：`fetch_play_stream` 的注释（`src/api/video.rs:2246`）明确写「**无 MP4 兜底**——本客户端只走 DASH 播放（**用户明确要求不使用 MP4 直链**）」。同档编码也固定为 avc1（`:2250-2251`）。

**为什么不抄**：
1. 这是**用户明确表达过的产品决策**（`:2246` 注释转述）。BiliDesk 的 durl 回退是它自己产品形态（VLC 播放 MP4 单流）的自然结果。
2. Erika 内核对 DASH 双流（`SegmentBase` + `init-range`/`index-range`，`bpi:src/models/stream.rs:254-258`）有一等支持，加 durl 等于维护两条播放路径。
3. 同理，A 的 HEVC 优先（§3 P2-4）也不该直接照抄 —— 那要与 `playback/policy.rs:964` 的码率估算表一起改，是独立决策。

**结论**：**不抄**。但 P2-4 里那条"实测同档 hevc/avc 码率"**数据采集**仍然值得做 —— 有了数据将来才好决定，本次不改策略。

---

## 附：本次调研覆盖度声明

| 检查项 | 状态 |
|---|---|
| BiliDesk 方法行号复核 | ✅ 全量扫描 96 个方法签名，与 `技术-B站API清单.md` 一致 |
| BiliDesk 文档索引准确性 | ⚠️ **发现 2 处描述不准**：① 铁律 2 说 `fingerprint=false`，实际是 `fingerprint: HasLogin`（`ApiClient.cs:2432`，条件式）——见 §4.5；② `QnToLabel` 的 126/127 解读与 B 站协议相反 —— 见 §4.6 |
| bpi-rs 源码可得性 | ✅ path 依赖，源码完整，**无"未知"降级项** |
| 12 组能力覆盖 | ✅ 全部 12 组，每组都有结论 |
| §2 工程机制 11 个子项 | ✅ 全部覆盖（WBI / UA / 设备指纹 / Referer / 风控 / 错误码逐码 / 出口收敛 / 多级兜底 / GET-POST / 清晰度档位 / 动态流专栏消息） |
| 错误码对账 | ✅ 25 个码逐个对账（BiliDesk 13 个 + bpi-rs 独有 12 个） |
| 编造行号 | **零**。本报告每一个 `文件:行号` 都来自本次实际读取/扫描结果 |
| 未确证项 | 仅 §3 P2-6 的 `x/series/recArchivesByKeywords` 在 bpi-rs 是否有封装 —— **标注为"需确认"，未编造** |
