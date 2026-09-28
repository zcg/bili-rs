# Bili-rs 项目全景预热报告：架构、代码、Git 演进与依赖库

> ⚠️ **2026-09 订正**：本文初版把「按稳定标识缓存事件回调」的收益写成"命中 `can_skip_update`／
> 跳过 diff 与事件重挂"——**该机制在 reactor 里不存在**（全源码检索零命中），已改正为事实表述。
> 真实收益只有两项：省掉闭包构造，以及省掉一次 `SetRoutedCallback`（native 侧
> `routed_callbacks` 的表项插入/替换）。reactor **没有**"未变化子树跳过 reconcile"：每派发一条
> 消息 `ComponentStore::drain()` 就无条件把组件标脏，随后重跑 `view()` 并全量 reconcile。降渲染
> 成本只有两条路：① 少发消息（事件驱动／定时器降频）；② 少放元素（虚拟化／长列表拆子组件）。
> 权威表述见 `src/app.rs:531` 与 `src/ui/page/home.rs` 的 `CardHandlers` 文档注释。

## 执行摘要

Bili-rs 是一个用纯 Rust 编写的 B 站（bilibili.com）Windows 桌面客户端，采用 WinUI 3 Fluent 界面、Erika 自研播放内核与 bpi-rs API 客户端，构成「UI / Service / Player」三层架构。项目自 2026-08-01 起共 43 次提交，源码约 21,700 行，全部集中在 `src/` 下 32 个 `.rs` 文件，其中 `player_window.rs` 单文件 7,070 行承载整个播放与详情页。工作区当前有两个未提交文件（`src/main.rs`、`src/player_window.rs`），改动内容是评论区内存储上限（新增 `COMMENTS_CAP = 300`）与渲染路径去克隆优化，属于进行中的性能收尾工作。

项目已远超 ADR-0004 定义的 MVP 范围：除首页推荐流、视频详情、播放器、搜索、登录外，还落地了直播、UP 主空间、我的页（历史/收藏/稍后再看）、空降助手（SponsorBlock）、CDN 测速、设置页等完整模块。仓库为单分支 `main`、无远程远端，属本地单体开发。

## 背景

理解本项目的三个前提：其一，它不是一个独立生态项目，而是三个本地 Rust 仓库的集成体——`windows-rs`（UI 框架 windows-reactor）、`bpi-rs`（B 站 API 客户端）、`Erika`（播放内核），三者均以 path 依赖直接指向 `D:\Projects\` 下的源码目录；其二，它大量借鉴 PiliPlus（一个成熟的 B 站第三方客户端）的产品策略与工程取舍，代码中多处注释明确标注「PiliPlus 同款」；其三，项目在性能优化上投入极深，README 级别的注释密度极高，几乎每个关键常量都附有实测依据与权衡推理，这在 `main.rs` 的 mimalloc 调优注释中体现得最明显。

## 项目规模与 Git 演进

仓库共 43 次提交，时间分布呈现两个明显的开发波次：第一波为 2026-08-01 至 08-05，共 33 次提交（占 77%），是项目的主体建设期；第二波为 2026-08-25 至 08-26，共 10 次提交，是近期的功能修补与性能收尾。首个提交为 `482bfd9 bili-rs：首个 MVP 闭环提交`。

从提交信息可清晰读出演进脉络。骨架期（M0）完成了 workspace 初始化与路径依赖接线；随后 M1 落地首页瀑布流，经历了「规则网格 → Masonry 错落布局」的重构（`ac8e16c`），并配套封面并发下载与磁盘缓存；M2 是投入最大的阶段，播放页交互系列（点赞/投币/分享/收藏/关注）逐项接真实接口并做账号联动；M3 完成扫码登录、短信验证码登录（`4b803c0`）、弹幕与评论发布；M4 补齐评论区楼中楼（`7318035`）。此后项目进入了大量以 `perf:` / `fix:` 开头的工程化阶段：移除宿主 GPU 自愈层改用 Erika 内部 device-lost 恢复（`43ce982`）、封面解码降采样到 480px、卡片事件回调记忆化修复拖拽掉帧（`674dfec`）、首页瀑布流上限 90。近期提交则集中在直播窗口（HTTP-FLV 接入、断流误报修复、实时弹幕）、设置页完整化、UP 主空间重构、首页推荐算法 web/APP 双通道切换，以及最近一次的帧队列降容与渲染路径去 I/O（`c40c779`）。

值得注意的是，多个提交信息直接暴露了 Windows 平台的真实痛点：微信输入法候选框在打包身份下失效（`da1d2ca`）、XAML 文本输入管道超时导致 stowed exception 崩溃（`app.rs` 内联注释，WER 异常 `88000fa8`）、安全软件注入 DLL 占用 TlsAlloc 槽位、DWrite 的 `GetString` 必须含 null 终止符。这些经验被以注释形式固化在代码里，是本仓库最不可替代的知识资产。

## 架构分层

三层边界清晰，UI 层从不直接调用 bpi-rs，一律经 Service 层。

**UI 层**由 windows-reactor 驱动，渲染函数签名为 `fn(&mut RenderCx) -> Element`。主窗口外壳在 `src/app.rs`（1,719 行），承担路由与全部 hooks 声明；页面组件在 `src/ui/` 下（home / live / login / me / search / settings）；三个独立窗口分别是 `player_window.rs`（播放）、`live_window.rs`（直播）、`up_window.rs`（UP 主空间）。

**Service 层**在 `src/service/`（auth / comment / fav / live / up / video），是对 bpi-rs 的同步化封装。核心是 `service/mod.rs` 中 75 行的 `Service` 结构体，仅持有一个 `BpiClient`，通过 `OnceLock` 单例暴露。`init()` 在启动时注入持久化 cookie、补齐游客 buvid3/buvid4（缺它写接口会被 -352 风控拒绝）、注入 access_token。最有意思的是其异步模型——`block_on` **每次调用都新建一个 current-thread runtime**：

```rust
pub fn block_on<F: std::future::Future>(&self, f: F) -> F::Output {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio per-call runtime");
    rt.block_on(f)
}
```

这是刻意的取舍：tokio 的 `Runtime::block_on` 不允许并发调用同一实例，共享 runtime 会 panic 或死锁；而 `reqwest::Client` 跨 runtime 共享是线程安全的。runtime 创建开销约 50µs，相对数百毫秒的网络请求可忽略，换来的是「多线程并发调用天然安全、无需任何全局锁」。

**Player 层**在 `src/player/mod.rs`（455 行），是 Erika `PresenterRuntime` 的封装。它明确规定渲染循环必须在 UI 线程驱动——SwapChainPanel 的交换链 Present 对 XAML 合成器线程亲和，后台线程渲染的画面合成器不读取（实测表现为黑屏）。因此 `open` 的网络 IO 阻塞通过后台 HEAD 探测（probe）+ 4 秒连接超时来缓解。

## 状态管理与响应式模型

windows-reactor 提供 React 风格的 hooks：`use_state`、`use_ref`（HookRef）、`use_effect`、`use_reducer`、`use_mutation`、`use_resource`、`use_inner_size`。状态变更触发全局重渲染，根渲染函数 `app()` 整体重跑。

`app.rs` 的注释揭示了一条本项目最硬的约束：**所有 hooks 必须在顶层无条件声明，不得按路由条件调用**，因为 hook 槽位按全局顺序索引，条件调用会导致「hook called in different order」panic。`app.rs` 第 259-262 行的注释明确要求「任何页面组件内部都不得再调用 `cx.use_*`」，因此 `Route::Me` 分支里的空间视图 hooks 也全部提升到顶层，非 Me 路由时由 `enabled=false` 让 effects 空转。

数据传递的主流范式是 `Arc<Mutex<T>>` + mutation trigger 的「fire 通道」。以首页为例，`fire_feed` 是一个 `Rc<dyn Fn()>`（显式标注 trait object 以避免编译器在 `IntoUnitCallback` 处因闭包未固化报 E0525），内部调用 `trig.fire(闭包)`，闭包在后台线程执行网络请求、写入共享 `Arc<Mutex<Vec<FeedItem>>>`，再通过 mutation 状态回传触发重渲染。异步结果回到 UI 的时机由 `MutationState`（Idle / Loading / Success / Error）驱动。

高频重渲染下的性能纪律体现在「渲染路径持锁借用而非克隆」。`app.rs` 在 `Route::Home` 分支持 `feed_ref.lock()` 的 guard 直到 `home_ui` 构建完毕，注释解释得很清楚：hover、每秒 FPS 打点、窗口 resize 都会触发 `app()` 重渲染，每帧克隆 60-200 条 `FeedItem`（每条含 6-8 个堆分配 String）是无谓的分配与拷贝。这次未提交的改动把同样的手法推广到了评论区和 `VideoDetailModel`。

另一个关键技巧是**按稳定标识缓存事件回调**。首页卡片按 `bvid`、直播卡片按 `room_id` 缓存三个 `Callback`（tapped / entered / exited）：`Callback` 内部是 `Rc<dyn Fn>`，`PartialEq` 是 `Rc::ptr_eq`（或两侧 identity 相等；`Callback::new` 出来的 identity 恒为 `None`），跨渲染复用同一个 `Rc` 就让 planner 判定 `callback_changed` 为假，省掉闭包构造与一次 `SetRoutedCallback`（事件回调表项替换）。这正是拖拽与滚动掉帧的根因修复（省的是回调表写入与闭包分配，**不是**"跳过重渲染"——见文首订正）。注意 hover 态刻意不用全局索引而用 bvid/room_id，因为索引会随列表刷新与滑窗平移而失效。

## 播放器子系统

`player_window.rs` 7,070 行是本项目的绝对核心，独立窗口（`ReactorWindow::new()`，默认 1120×820，跟随主窗口背景材质）。单窗口约束通过 `thread_local!` 的 `PLAYER_WINDOW` 槽位实现——`WindowHandle` 是 `!Send`，只能存于 UI 线程；打开新窗口前先 `close()` 旧的，避免多个 `PresenterRuntime` 并存抢占同一 UI 线程。

根组件 `player_window` 在 188 行开始，hooks 区就占了数百行，状态设计相当精细。弹幕开关与倍速的真实源刻意存在 `use_ref` 而非 `PlayState` 里，因为播放轮询每 500ms 用快照重建 `PlayState`，若硬编码 `danmaku_on: true` 会覆盖用户 toggle（表现为「弹幕消失一下又重新出现」）。播放请求计数用 `use_reducer(0u32)` 而非 `use_state`，因为闭包捕获的是构建时快照，多次点击会重复设成同一值导致 effect 不重跑——这在提交历史里对应 `164d415 fix: 点播放无响应 + 播放/暂停状态脱节`。

主要组件函数按职责分布：`player_area`（3,677）承载 surface 与控制层叠放，`control_bar`（4,404）、`quality_combo`（4,824）、`danmaku_style_panel`（5,201）、`subtitle_style_panel`（4,936）、`info_section`（5,393）、`related_list`（5,336）、`side_panel`（6,039）、`comment_section`（6,174）、`comment_item`（6,465）、`thread_view`（6,568）、`danmaku_input_panel`（6,846）、`diagnostic_panel`（3,478）、`playlist_panel`（4,333）、`ended_overlay`（4,210）。

播放自愈是这套设计中最复杂的部分。open 是异步的，失败后 Erika state 回填 `Error`；宿主维护候选源队列（`retry_sources` + `retry_index`），轮询检测到 Error 就按序换源重开，而不是永远黑屏或误显示「播放中」。换源续播还要处理时序陷阱：不能在换源瞬间 `play()`，因为此刻 Erika state 仍是 Error，`Error→Playing` 是非法转换且不排队，必须等 poll 检测到 Ready 后由 `resume_after_heal` 标记补发 play 与 seek。

Erika 封装层 `player/mod.rs` 的常量取值都有实测依据：`video_frame_queue_capacity` 从 30 降到 8（软解下每帧是 CPU NV12，1080p 约 3MB，30 帧即 90MB；硬解下只是 GPU 纹理引用无害），`audio_frame_queue_capacity` 16，`audio_lead_time` 1500ms（B 站直连抖动常达数百 ms，300ms 会让音频队列周期性饥饿）。请求头刻意伪装 Safari UA——B 站 CDN 对 Chrome UA 限速，这是从 PiliPlus 借鉴并实测确认的结论。

视频流前瞻缓冲通过环境变量注入，24MB（约 1080P 45 秒）。这次未提交的 `main.rs` 改动补充了一条重要澄清：该变量只作用于视频流（diag_slot 0），DASH 音频流由 Erika 侧独立限幅为 2MB read-ahead + 1MB back（音频码率约 40-96KB/s，2MB 已是 50 秒以上缓冲），此前音频同用 24MB 纯属浪费，省下约 25MB 播放常驻内存。

直播窗口 `live_window.rs`（1,117 行）走 HTTP-FLV over HTTPS，`open_live` 用 `MediaSourceHint::HttpStream` 让 Erika 的 flv demuxer 进入 live 模式（不可 seek、无总时长）。关键常量：连接宽限 10 秒、自动重连延迟 2 秒、最多 3 次、弹幕行上限 120、弹幕面板宽 300、默认透明度 0.19、弹幕轮询 250ms。实时弹幕由 `service/live.rs` 的 `start_danmaku_stream` 提供，重连延迟 3 秒。

## Service 层与 API 集成

`service/video.rs`（1,371 行）是最大的服务模块，公开函数包括 `feed_page`、`feed_index_app_raw`、`search_by_kind`、`search_hotwords`、`video_detail`、`subtitle_tracks`、`subtitle_vtt`、`danmaku_timeline`、`play_stream_for_qn`、`probe_url`、`apply_cdn`、`video_relation`、`like_video`、`coin_video`、`send_danmaku`、`report_watch_progress`、`favorite_video`、`follow_up`、`up_followed`、`cdn_speed_test`。

鉴权体系在 `service/auth.rs`：扫码登录走 `qr_generate` → `qr_poll` 状态机（`QrPollState` 枚举），短信登录走 `sms_send_code` → `sms_login`（`SMS_CID = "86"`）。cookie 与 access_token 分别持久化，TV 扫码/短信登录会拿到 access_token 供 APP 写接口（点赞/投币）签名使用。游客态是一等公民——`guest_client()` 与 `guest_find_in_list` 专门为游客查评论设计。

播放地址获取链路最能体现工程的务实：`fetch_play_stream` 是 async 的，`play_stream_for_qn` 同步化；`probe_url` 用 `OnceLock<reqwest::Client>` 做后台 HEAD 预检，慢地址快速失败；`apply_cdn` 把直链 host 替换为选中的 CDN mirror；`friendly_play_error` 把 bpi-rs 错误翻译成用户可读文案。画质策略上，`video_detail` 首次拉流请求最高档（qn=120+fourk），服务端按账号权限降级，回填的 `actual_qn` 即本账号上限，`max_available_qn` 用于把会员专属档位置灰。

首页推荐支持 web/APP 双通道（`feed_mode.rs`）：web 走 `x/web-interface/wbi/index/top/feed/rcmd`（WBI 签名），APP 走 `app.bilibili.com/x/v2/feed/index`。APP 接口只返回 aid，需本地 `aid_to_bvid` 转换——这里有个真实的 bug 修复记录：`1ac1d76 fix: aid_to_bvid 用 MAX_AID(2^51) 做 OR（非 MASK_CODE 全1）`。APP 接口单次返回 8-10 条，首屏只调一次，循环多次会触发限频导致空响应。

## UI 页面层

首页（`ui/home.rs`, 639 行）的核心是 Masonry 瀑布流：`build_masonry_layout` 把卡片插入最矮列，`virtual_masonry` 配合 `visible_range` 做虚拟化窗口，只挂载可见区域卡片。列数随窗口宽度连续自适应——`cols = ceil((content_w + 16) / 256)`，列宽均分，封面按 16:10 随列宽缩放。resize 采用 250ms debounce（`DispatcherTimer::new_one_shot`），避免拖拽时每帧重排 240 张卡片。列表上限 `FEED_PAGE_CAP = 90`，首屏一次拉 5 页合并（`HOME_FIRST_PAGES = 5`，约 60 条），刷新走 PiliPlus 式语义：新推荐整体置顶、旧内容续尾（超过 200 条只留前 50）、交界插「上次看到这里」分隔卡。

搜索页（`ui/search.rs`, 1,204 行）按 `SearchKind` 分六类（视频/番剧/影视/直播/用户/专栏），统一映射到 `CategorySearchItem` 模型，UI 按 `kind` 取字段渲染。分页 `PAGE_SIZE = 20`。这里有一个深刻的平台教训被完整记录下来：搜索框必须**完全非受控**——绝不把输入回写成 TextBox 的 value，因为 `SetText` 会打断正在进行的 IME 中文组合，触发 WinRT stowed exception 崩溃（WER 异常 `88000fa8`，加载模块 `msctf.dll` / `textinputframework.dll`）。同理，搜索请求必须走 `std::thread::spawn` 而非在 fire 闭包内同步执行——WBI 签名偶尔慢到数秒，同步执行曾让 UI 阻塞约 18 秒。线程化引入了新竞态，因此用 `SEARCH_REQ_SEQ` 原子序号丢弃过期响应，并用 `catch_unwind` 包裹后台调用（Rust panic 跨 FFI 边界会变成 stowed exception 崩溃进程）。

「我的」页（`ui/me.rs`, 1,121 行）在未登录时显示 `login_prompt`，登录后内嵌自己的 UP 主空间，含投稿/合集/动态三个公开 Tab 与历史/收藏/稍后再看三个私密 Tab（`private_tabs`）。历史记录用游标分页（`history_list(max)` 返回 next 游标），由服务层按「原始页满页」裁决是否延续，UI 不能按 `list.is_empty()` 误判到底。

UP 主空间（`up_window.rs`, 1,684 行）既是独立窗口（`open_up_window`）也是可嵌入视图（`up_space_view`，供「我的」页复用），这是本仓库组件复用的典型手法。含 `collection_card`、`dynamic_card`、`up_video_card`、`card_grid`，以及动态评论弹窗 `open_dynamic_comments`。

设置页（`ui/settings.rs`, 635 行）可配置：背景材质（Mica / MicaAlt / Acrylic / 无）、CDN 选择与测速、偏好画质、音质、主题强调色（预设色板 6 色 + `ColorPicker` 选色盘）、首页推荐算法（web/APP）、空降助手全类别动作。

## 依赖库

全部依赖见下表，其中五个是本地 path 依赖，无远程版本约束。

| 依赖 | 来源 | 用途与关键取舍 |
|---|---|---|
| `windows-reactor` | path `D:/Projects/windows-rs/crates/libs/reactor` | 声明式 WinUI 3 UI 框架，React 风格 hooks |
| `windows` | path `D:/Projects/windows-rs/crates/libs/windows` | Win32/WinRT 绑定，启用 d3d11、dxgi、dwrite、Networking_Connectivity 等 feature |
| `windows-core` | path 同上 | COM/HRESULT 基础设施 |
| `windows-threading` | path 同上 | 线程与 Dispatcher 辅助 |
| `bpi-rs` | path `D:/Projects/bpi-rs` | B 站 API 客户端（含 WBI 签名、SponsorBlock 子客户端） |
| `erika` | path `D:/Projects/Erika/crates/erika`，feature `libass` | 播放内核。需先 `cargo run -p xtask -- deps build --all` 构建 libass/harfbuzz/freetype/fribidi |
| `better_mimalloc_rs` | path `D:/Projects/better_mimalloc_rs`，feature `config` + `secure` | 全局分配器 mimalloc v3.5.0 |
| `tokio` = 1 | crates.io | `rt-multi-thread` + `macros` + `time` |
| `reqwest` = 0.12 | crates.io | 无默认 feature，启用 stream / http2 / rustls-tls |
| `serde` / `serde_json` | crates.io | 设置持久化序列化 |
| `url` = 2 | crates.io | 生成 `file://` URI（封面缓存） |
| `qrcode` 0.14 + `image` 0.25 | crates.io | 扫码登录二维码渲染为 PNG（仅 png feature） |
| `jiff` = 0.2.35 | crates.io | 时长格式化（时/分/秒归一化进位） |
| `windows-reactor-setup` | path，build-dependencies | `as_self_contained()` 免安装部署 Windows App SDK runtime |
| `embed-resource` = 2 | crates.io，build-dependencies | 编译期把 `resources/bilibili.ico` 嵌入 exe（RT_GROUP_ICON） |

mimalloc 的配置是依赖选型中最值得记录的部分。`MiMallocConfig` 覆盖四项：`purge_delay` 1000ms → 500ms（0 会让窗口拖拽每帧触发 decommit/commit 系统调用与缺页而掉帧，500ms 让突发分配几乎全命中复用），`purge_decommits = true`（真 `MEM_DECOMMIT`，commit 配额随工作集回落），`generic_collect` 10000 → 1000（全量收集频率提高 10 倍，因为本应用线程多且生命周期短，废弃页堆积是碎片主要来源），`mi_option_page_full_retain` 2 → 0（空页尽快归还 OS）。

安全上刻意开启 `secure`（MI_SECURE=4）：地址随机化、free list 指针加密、页尾 guard 页、元数据损坏 abort。理由是进程内有大量解析不可信网络数据的 C 库——libass 渲染用户上传的字幕（还会加载内嵌字体进 freetype/harfbuzz）、FFmpeg 解封装网络流，这是真实攻击面。代价约分配性能 -10%，guard 页只占 commit 配额不占物理内存。反过来，明确**不**开 `win_direct_tls`：它只优化掉 malloc 快速路径里一个可完美预测的兜底分支（收益 < 1%），但若初始化时 TlsAlloc 槽位已被占超 64 个（安全软件注入的钩子 DLL 可能更早占用），分配器直接初始化失败，且上游 v3.5.0 已弃用。

构建侧还有两个细节：`build.rs` 输出 `/ignore:4217` 抑制 erika/soundtouch 静态库链接时的 LNK4217；`AppxManifest.xml` 与 `packaging/` 目录表明项目具备 MSIX 打包能力。

## 持久化与数据目录

所有持久化文件统一在 `%LOCALAPPDATA%\bili-rs\`（`storage.rs`，LOCALAPPDATA 不可用时回退 %TEMP%）。这个设计源于一次真实事故：文件曾散放在 `%TEMP%\bili-rs\`，磁盘清理/存储感知会定期清空它，导致用户莫名掉登录、设置全部重置。因此 `storage::init()` 内置了 11 个文件的幂等迁移（`MIGRATE_FILES`：cookie.txt、access_token.txt、danmaku_style.json、subtitle_style.json、cdn.json、backdrop.json、decode.json、danmaku_alpha.json、progress.json、last_qn.txt、search_history.txt），目标已存在则不动，源不存在则跳过。

`storage::init()` 的调用时机有一条重要约束：必须在 `Service::init()` **之前**。因为 Service 启动即从数据目录读 cookie 与 access_token 注入客户端，若先 init 后迁移，迁移首启会话会以游客态运行。

日志与临时文件仍走 %TEMP%，包括 `bili-rs-diag.log`（毫秒时间戳诊断日志，直接写文件不依赖 stderr）、`bili-rs-panic.log`、`bili-rs-open.log`（播放 open 耗时）、`bili-rs-cdn-test.log`、`bili-rs-icon.ico`、`erika_http_trace.jsonl`。`diag()` 与 `redirect_stderr_to_file()` 双保险——GUI 程序 eprintln 可能因句柄问题被丢弃。

封面图片缓存在 `%LOCALAPPDATA%\bili-rs\img_cache`，保留期 7 天，启动时后台线程清理。缓存策略有三层巧思：URL 用 FNV-1a 64 哈希作文件名（跨进程稳定）；`thumbnail_url` 追加 `@480w_270h_1c.webp` 让服务端降采样（下载体积比原图小约 6 倍，与 `Image.decode_width(480)` 一致）；`local_uri` 的解析结果进 `URI_CACHE`（避免 hover 高频重渲染时每帧几十次 `is_file` 系统调用），但下载成功后必须清除其中的负缓存 `None`，否则本会话内永远回落网络 URL。`ensure_cached_with` 用 6 并发 `thread::scope` 下载，并用 `IN_FLIGHT` 集合做在途去重。

## 性能策略总览

项目在性能上有系统性投入，可归纳为六类手法。

其一是**内存上限**：首页与搜索 90 条、评论区 300 条（本次新增）、直播弹幕 120 行、自发言弹幕 Manual 轨 32 条、一次性定时器注册表保留最近 16 个。逻辑一致——无限滚动只增不减的数据结构必须设闸。

其二是**虚拟化**：首页 `virtual_masonry`、直播 `virtual_live_grid`，都靠 `use_state(f64)` 存滚动 offset 驱动重渲染，只挂载可见窗口内的卡片。

其三是**回调与对象缓存**：卡片 `Callback` 按 bvid/room_id 记忆化、`FontFamily` 对象缓存、`URI_CACHE` 结果缓存、`my_mid` 缓存化。

其四是**渲染路径零分配**：持锁借用替代克隆（`feed_items`、`comment_items`、`detail_data`）、`soft_wrap_column` 等纯字符串处理避免中间分配。

其五是**去抖与节流**：resize 250ms debounce、渲染失败提示 5 秒一条、路由诊断日志 500ms 节流、首页负载测量每秒一行。

其六是**网络与解码调优**：24MB 视频前瞻缓冲（音频独立 2MB）、封面 480px 降采样、6 并发下载、帧队列降容（30→8/16）。

项目中还内置了完整的性能观测设施：`RenderPerfGuard`（RAII，Drop 时累计 render 耗时，每秒输出 `[perf]` 行，含 render 平均耗时、每秒 render 次数、真实 UI 帧率、帧间隔 max/avg）、`on_rendering` 帧计数、`mem_snapshot`（mimalloc 进程级快照）、`BILI_RS_MI_STATS_SECS` 环境变量开启周期内存采样、`diagnostic_panel`（播放窗口内的网络/缓冲实时诊断浮窗，视频与音频流分开显示）。

## 当前未提交改动分析

工作区有两个修改文件，共 49 行新增、12 行删除，是一次内聚的性能收尾。

`src/main.rs` 增加 4 行注释，澄清 `ERIKA_HTTP_READAHEAD_BYTES=25165824` 只作用于视频流（diag_slot 0），音频流由 Erika 侧独立限幅为 2MB，不再跟随本值，省下约 25MB 播放常驻内存。代码行为未变，是知识固化。

`src/player_window.rs` 的改动分两处。第一处新增 `COMMENTS_CAP: usize = 300` 并在三处生效：主评论追加模式下已达上限则置 `is_end` 停止拉取；楼中楼回复达上限视为到底；`comment_section` 渲染「· 已加载上限 300 条 ·」提示（否则表现为「滚到底没反应」）。注释说明主评论与楼中楼各自独立计数。

第二处是渲染路径去克隆：`detail.borrow()` 由 `.clone().expect("checked")` 改为持锁借用 `&VideoDetailModel`；`comments` 与 `thread_replies` 由 `.lock().unwrap().clone()` 改为持 guard 传 `as_slice()`。注释给出了安全性论证：渲染期间没有其他路径 lock 这两个 Mutex 或 borrow 这些 HookRef（后台 fetch 与滚动回调都在渲染函数之外执行），后台线程在渲染期间恰好写回时会被锁短暂阻塞几毫秒，无害。收益是消除每次重渲染对整个评论/回复 Vec 连同全部 String 的克隆——几百条即上千次 String 分配，且克隆结果只用于本次构建 Element。

## 结论

Bili-rs 是一个工程成熟度明显高于其提交数量的项目。它的架构分层干净（UI / Service / Player 三层，UI 层从不直接接触 bpi-rs），状态管理在 windows-reactor 的约束下形成了稳定范式（顶层无条件 hooks + `Arc<Mutex<T>>` fire 通道 + 稳定标识记忆化回调），并且在性能优化与 Windows 平台陷阱上积累了大量以注释形式固化的实测经验——这些经验（IME 组合与 SetText 的冲突、mimalloc 调优参数的取舍、SwapChainPanel 的线程亲和、DWrite 的 null 终止符要求、安全软件的 TlsAlloc 槽位占用）是仓库最有价值的资产，也是后续维护中最不应破坏的部分。

对后续工作的判断：项目当前处于「功能已超 MVP、正在做性能与稳定性收尾」的阶段。未提交的改动正是这一阶段的典型产物。若要在此基础上继续，风险点不在架构而在细节——`player_window.rs` 的 7,070 行与其中数百行 hooks 状态之间存在大量隐式时序依赖（如换源续播必须等 Ready 后才能 play），修改前需完整阅读相关段落的注释。

## 局限性

本报告基于 2026-08-29 的工作区快照。三处信息不完整：其一，五个本地 path 依赖（`windows-rs`、`bpi-rs`、`Erika`、`better_mimalloc_rs`）的内部实现未纳入分析，本报告只覆盖它们在 bili-rs 中的使用方式；其二，`player_window.rs` 的 7,070 行未逐行通读，组件清单通过符号扫描获得，各函数内部实现细节仅覆盖到被注释解释的部分；其三，项目无远程仓库、无 CI 配置、无测试代码，无法从提交历史之外验证运行时行为，所有性能结论均引自代码注释中的实测记录而非独立复现。

## References

1. [Bili-rs 项目上下文与术语表（CONTEXT.md）](d:\Projects\bili-rs\CONTEXT.md)
2. [Bili-rs 实施计划与里程碑（docs/plan.md）](d:\Projects\bili-rs\docs\plan.md)
3. [ADR-0001 播放内核用 Erika，体验必须 100% 原生](d:\Projects\bili-rs\docs\adr\0001-erika-player-core.md)
4. [ADR-0002 UI 用 windows-reactor 声明式框架](d:\Projects\bili-rs\docs\adr\0002-windows-reactor-ui.md)
5. [ADR-0003 播放器 surface 通过 SwapChainPanel 嵌入 XAML 树](d:\Projects\bili-rs\docs\adr\0003-player-surface-embedding.md)
6. [ADR-0004 第一版为 MVP 核心闭环，不做视频本地缓存](d:\Projects\bili-rs\docs\adr\0004-mvp-scope.md)
7. [依赖清单（Cargo.toml）](d:\Projects\bili-rs\Cargo.toml)
8. [入口与 mimalloc 调优（src/main.rs）](d:\Projects\bili-rs\src\main.rs)
9. [应用外壳与页面路由（src/app.rs）](d:\Projects\bili-rs\src\app.rs)
10. [Erika 播放内核封装（src/player/mod.rs）](d:\Projects\bili-rs\src\player\mod.rs)
11. [Service 层单例与异步模型（src/service/mod.rs）](d:\Projects\bili-rs\src\service\mod.rs)
12. [封面磁盘缓存策略（src/img_cache.rs）](d:\Projects\bili-rs\src\img_cache.rs)
13. [CDN 列表与设置持久化（src/cdn.rs）](d:\Projects\bili-rs\src\cdn.rs)
14. [主题与强调色（src/theme.rs）](d:\Projects\bili-rs\src\theme.rs)
15. [空降助手 SponsorBlock（src/sponsorblock.rs）](d:\Projects\bili-rs\src\sponsorblock.rs)
16. [UI 领域模型（src/model.rs）](d:\Projects\bili-rs\src\model.rs)
17. [数据目录与迁移（src/storage.rs）](d:\Projects\bili-rs\src\storage.rs)
