//! 接口层（api/）：bpi-rs 封装（共享 tokio runtime，**调用方必须保证在后台线程调用**）
//!
//! `use_resource` 的 fetcher 在后台线程执行，经 `Service::block_on`
//! 同步化调用 bpi-rs 的 async API。
//!
//! 注意：`block_on` 是**同步阻塞**——它会把调用它的那个线程一直占住直到
//! future 完成。所以"UI 线程零阻塞"不是本模块的保证，而是**调用方的纪律**：
//! 凡是 `Service::block_on` / `Service::block_on_timeout` 的调用点，都必须已经
//! 位于后台线程（`thread::spawn` / `thread::scope` 出来的工作线程，或 UI 框架
//! 提供的后台 fetcher 线程）。在 UI 线程上直接调用会卡住消息循环。

use std::sync::OnceLock;
use std::time::Duration;

use bpi_rs::BpiClient;
use bpi_rs::err::error::ErrorCategory;
use tokio::runtime::Runtime;
use bpi_rs::RiskRecovery;
use crate::core::diag::diag;
use std::future::Future;
use tokio::runtime::Builder;
use tokio::runtime::Handle;
use tokio::time;

pub mod auth;
pub mod cdn;
/// 「点测」成绩缓存：设置页线路表唯一的数据源（见模块头）。
pub mod cdn_speed;
/// 区域节点测速：全量后台扫描 + 结果缓存 + 区域聚合（见模块头）。
pub mod node_speed;
/// 专栏文章详情 + 正文块解析（`/x/article/view`）：搜索页「专栏」结果点开后的
/// 阅读窗口全部走这里。
pub mod article;
/// CDN 区域节点表（见模块头）。
///
/// `allow(dead_code)`：数据层与校验逻辑已落地，UI 入口（设置页的"从节点列表
/// 选择" / "手动输入" / "更新列表"三个入口）待接线——接线点写在
/// `docs/research/pilinara-absorption-plan.md` §5.1，接完即可移除本属性。
#[allow(dead_code)]
pub mod cdn_nodes;
pub mod comment;
pub mod fav;
pub mod http;
pub mod live;
/// PGC（番剧 / 影视）详情（`/pgc/view/web/season`）+ 追番：
/// 搜索页「番剧」「影视」结果点开后的详情窗口全部走这里。
pub mod pgc;
/// 风控协调器：识别 → 分级恢复 → 必要时弹极验验证 → 放行原请求。
///
/// 所有会打到 B 站接口的调用点都应经 [`risk_control::guarded`] 包装，否则风控
/// 只会以 `Display` 原文的形式甩给用户。
pub mod risk_control;
pub mod up;
pub mod video;
/// 分区排行榜（首页「分区」页数据源）。端点/字段/rid 号表都在 bpi-rs 里，
/// 这里只做"调库 + 映射到 `FeedItem`"，见模块文档。
pub mod zone;
/// 全站热门流（首页顶栏「热门」tab）。与 [`zone`] 分开：数据源不同，且
/// `popular` **真的能翻页**（`ranking/v2` 是定榜，没有下一页）。
pub mod popular;
/// PGC（番剧/影视）榜单数据源。与 [`zone`] 分开：接口参数是 `season_type`
/// 而非 `rid`，卡片形态也不同（横版封面 + 评分 + 更新至第 N 话）。
pub mod season_rank;
/// 追番时间表（PGC 页顶部那条横滚日历）。与 [`season_rank`] 分开：榜单是
/// "谁最火"（不随日期变），时间表是"今天谁更新"（**每天变**）。
pub mod season_timeline;

pub struct Service {
    client: BpiClient,
}

static SERVICE: OnceLock<Service> = OnceLock::new();

/// 服务层共享的 tokio runtime（进程生命周期内长存）。
///
/// 为什么不用"每调用新建一个 current-thread runtime"：runtime 是 HTTP 连接
/// 池的实际载体——hyper 的空闲连接由 runtime 的 IO 驱动保活，runtime 一旦
/// drop，池里的连接随驱动一起消失。每调用新建 runtime 时，bpi-rs 侧配置的
/// `pool_max_idle_per_host` 永远命中不了（池还没攒到第二条请求就被整个丢
/// 弃），结果是每个 API 请求都重新走一遍 TCP + TLS 握手。共享长存 runtime
/// 之后，跨调用的空闲连接才能真正复用，同时省掉每次 ~50µs 的 runtime
/// 创建/销毁开销。
static RUNTIME: OnceLock<Runtime> = OnceLock::new();

fn shared_runtime() -> &'static Runtime {
    RUNTIME.get_or_init(|| {
        Builder::new_multi_thread()
            // ⚠️ **不要降到 1**（2026-10-24 复核）：`Service::block_on` 在 runtime
            // 内会借一条独立线程同步等待，而那个 future 仍需回到工作线程上推进 ——
            // 工作线程太少（尤其 1 条）时，"等待方"与"被等待的任务"会互相占死。
            // 2 条是下限；给 4 条是为了切视频这类并发场景（详情/play_url/弹幕/
            // 字幕/封面同时飞）留出余量，CPU 代价可以忽略（这些任务几乎全在等 IO）。
            .worker_threads(4)
            .enable_all()
            .build()
            .expect("tokio shared runtime")
    })
}

/// 当前线程已经在一个 tokio runtime 里（工作线程或 `block_on` 的调用线程）。
///
/// 判断它的唯一目的是**选路**：在 runtime 里就必须借独立线程跑，不能在本线程
/// `block_on`（理由见 [`Service::block_on`]）。
fn inside_runtime() -> bool {
    Handle::try_current().is_ok()
}

/// 把一个**不再关心结果的** async 任务丢到服务层 runtime 上执行
/// （fire-and-forget，返回值丢弃）。
///
/// 为什么需要它：`thread::spawn + block_on` 是"我只要它跑，不关心结果"的
/// 常见写法，但每调一次就创建一个 OS 线程。高频调用点（如播放中每 15s 一次
/// 的进度上报）一年下来就是几万次线程创建，纯属浪费——共享 runtime 的工作
/// 线程本来就在那里空转等任务。
///
/// 与 `block_on` 的关系：两者是**互补**的，不要混用。
/// - 本函数：调用方是同步代码、不需要结果 → task 异步跑；
/// - `block_on`：调用方是同步代码、**需要结果** → 阻塞等。
/// 绝不能在本函数产生的 task 内部再调 `block_on`（那是在 runtime 线程上
/// 嵌套阻塞，见 [`Service::block_on`] 的说明）。
///
/// 因为要交给 runtime 的工作线程执行，future 必须 `Send + 'static`
/// （`Handle::spawn` 的要求，也是 `thread::spawn` 本来就有的要求）。
pub fn spawn_background<F>(f: F)
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    if let Ok(handle) = Handle::try_current() {
        // 已经在 runtime 里：直接挂到当前 runtime，不再多起一个
        handle.spawn(f);
    } else {
        shared_runtime().spawn(f);
    }
}

impl Service {
    /// 应用启动时调用一次（main 入口）
    pub fn init() {
        let _ = SERVICE.get_or_init(|| {
            let client = {
                // 复用服务层共享 runtime（初始化本身也是一次网络 IO）
                shared_runtime().block_on(async {
                    // 已登录用户：启动即注入持久化 cookie（登录状态跨会话保持）
                    let mut builder = BpiClient::builder();
                    // ★ 设备指纹先于账号 cookie 拼进来。
                    //
                    // 顺序有讲究：`ensure_buvid_cookies()` 的快路径要求 jar 里
                    // buvid3/buvid4 **同时**非空，而 jar 是 `build()` 从 builder
                    // cookie 种出来的（`add_cookie_pairs`）。所以只有在**建 client
                    // 之前**注入落盘的那一对，这次启动才不必去 `/finger/spi` 领
                    // 新的 —— 也就是"同一台设备"能跨冷启动保持稳定。
                    //
                    // 反过来做（先补齐再注入）是没用的：补齐已经领了新对，注入只会
                    // 把它盖掉，等于白跑一次接口。
                    let mut cookie = auth::load_cookie().unwrap_or_default();
                    match auth::buvid_cookie_fragment() {
                        Some(frag) => {
                            cookie = if cookie.is_empty() {
                                frag
                            } else {
                                format!("{cookie}; {frag}")
                            };
                        }
                        None => diag("[service] 无落盘 buvid：本次启动将向 B 站申请一对"),
                    }
                    if !cookie.is_empty() {
                        builder = builder.cookie(cookie);
                    }
                    // ★ **全局请求超时（2026-10-24 修"播放结束点推荐卡 → 黑屏卡死"）**。
                    //
                    // 之前这里**没有设 timeout**：reqwest 默认不超时，一个连接被
                    // 中间设备悄悄丢弃（换视频时恰好复用了半死的连接池连接是最常见的
                    // 触发场景）会让那次请求**永久挂着**。而 `Service::block_on` 是
                    // 同步等待，调用它的后台线程就一起卡死；卡住的请求一多（切视频时
                    // 并发拉 play_url / 详情 / 弹幕 / 字幕），UI 线程的相关交互也跟着
                    // 等 → 表现为"界面停在正在缓冲、连右键退出都点不动"。
                    //
                    // 60s 是"足够慢的移动网络也能完成、又不至于让用户觉得死了"的
                    // 折中：play_url / 详情这些接口正常都在 1s 内返回，60s 只用来兜住
                    // "连接已经废了但 TCP 还没报错"这种最难缠的情况。
                    // 单独的探测请求（CDN 测速 / 节点测速）另有自己的更短超时，
                    // 它们会在 request 级别覆盖这里。
                    builder = builder.timeout(std::time::Duration::from_secs(60));
                    let client = builder.build().expect("bpi client");
                    // 补齐游客 buvid3/buvid4：登录 cookie 不含 buvid，写接口（点赞/投币/收藏）
                    // 缺它会被 B 站风控 -352 拒绝（见 memory: bili-buvid-352-fix）。
                    // 上面已注入落盘对时这里是快路径，一个请求都不发。
                    if let Err(e) = client.ensure_buvid_cookies().await {
                        diag(format!("[service] buvid cookie 补齐失败: {e}"));
                    }
                    // 首次运行（无落盘对）才需要把这次领到的写下去；有落盘对时
                    // 内容完全相同，重写只是无意义的 IO。
                    if auth::load_buvid().is_none() {
                        auth::persist_buvid(&client);
                    }
                    // APP 写接口（点赞/投币）的 access_key：TV 扫码/短信登录持久化。
                    match auth::load_access_token() {
                        Some(token) => {
                            diag(format!(
                                "[service] access_token 已注入 ({} 字符)",
                                token.len()
                            ));
                            client.set_access_token(token);
                        }
                        None => diag(
                            "[service] 无 access_token：点赞/投币需重新扫码登录获取",
                        ),
                    }
                    client
                })
            };
            let service = Service { client };
            // 恢复上次验证拿到的 gaia 通行令牌（`grisk_id`）。
            //
            // 为什么值得单独做：风控验证要用户拖一次滑块，而令牌在 B 站侧有效期
            // 以天计。不恢复的话，**每次冷启动都可能被弹一次验证**——即使中间
            // 根本没触发过风控。这正是"降低用户体验"的典型来源。
            if let Some(token) = risk_control::load_vtoken() {
                risk_control::restore_vtoken(token);
            }
            service
        });
    }

    pub fn get() -> &'static Service {
        SERVICE.get().expect("Service::init() not called")
    }

    pub fn client(&self) -> &BpiClient {
        &self.client
    }

    /// 在服务层同步执行 async 任务（供后台线程 fetcher 调用）。
    ///
    /// 复用共享的 multi_thread runtime：`Handle::block_on` 允许**多个不同的 OS
    /// 线程并发**调用——future 在各自调用线程上被 poll，IO / 定时器由 runtime 的
    /// 工作线程驱动。所以"多线程并发调用安全"成立，不需要全局锁，连接池也得以
    /// 跨调用存活（见 [`shared_runtime`]）。
    ///
    /// **会阻塞当前线程**：这是同步封装的本意，调用方必须自己在后台线程上。
    /// 正常调用点是 UI 线程的 fetcher（reactor 的 `use_resource`）或
    /// `thread::spawn` 出来的普通工作线程。
    ///
    /// # 在 runtime 内被调用时（治本写法，2026-10-16 重写）
    ///
    /// tokio 的 `Handle::block_on` **只要当前线程处于任何 runtime context 就
    /// panic**（`Cannot start a runtime from within a runtime`）——换哪个 handle
    /// 都一样。于是：
    ///
    /// - 旧实现退到"另一个 runtime 的 handle"是**无效兜底**：那个 handle 的
    ///   `block_on` 照样 panic。2026-10-16 的两次线上 abort 都栽在这条死路上
    ///   （第二次的栈里连 `fallback_runtime` 的兜底分支都进去了，照样 abort）。
    /// - 现在改为**借一条干净线程**跑：新线程没有 runtime context，
    ///   `Handle::block_on` 正常工作，IO / 定时器仍由共享 runtime 驱动。
    ///   用 `thread::scope` 而非 `thread::spawn`，因此只需要 `Send`、
    ///   **不需要 `'static`**，调用方不必把参数克隆成 owned。
    ///
    /// 所以本函数要求 `F: Send + F::Output: Send` —— **这是诚实的签名**：它可能
    /// 真的在另一条线程上跑。写调用方时优先用 async 版本；确需同步就保证 future
    /// 不捕获 `Rc` / `RefCell` 这类非 `Send` 状态。
    pub fn block_on<F>(&self, f: F) -> F::Output
    where
        F: Future + Send,
        F::Output: Send,
    {
        let handle = shared_runtime().handle();
        if !inside_runtime() {
            return handle.block_on(f);
        }
        // 已在 runtime 内：借独立线程（见上面"治本写法"）。
        std::thread::scope(|s| {
            s.spawn(|| handle.block_on(f))
                .join()
                .unwrap_or_else(|payload| std::panic::resume_unwind(payload))
        })
    }

    /// ★ **所有打 B 站接口的同步调用点的唯一收口**：`block_on` + `guarded` 一步到位。
    ///
    /// 为什么不直接用 `block_on(guarded(...))`：那个写法要写两遍，而**漏掉
    /// `guarded` 是静默的** —— 请求照发、结果照返，只是用户撞上 `-352` / `87008`
    /// 时得不到静默退避与极验弹窗，错误文案也退回未经分级的 `Display`。
    /// 2026-10-06 核对时全仓只有 2 个调用点（search / play_url）经 `guarded`，
    /// 而 `risk_control` 模块注释自己写着"所有调用点都应经 guarded"—— 规范与
    /// 现状差了一整个数量级，且没有任何机制拦得住继续漏。
    ///
    /// 本函数把两件事绑在一起之后，"漏包"必须表现为**不写这个函数**，
    /// 而不是"少写一个包装"。配合 [`Self::raw_block_on`]（给明确不需要风控
    /// 恢复的场景留的窄口），收口才是完整的。
    ///
    /// `operation` 是诊断里显示的场景名（"搜索" / "发评论" / …），
    /// 用中文短词，见各调用点。
    pub fn guarded_block_on<T, F, Fut>(
        &self,
        operation: &str,
        request: F,
    ) -> Result<T, String>
    where
        // 这三条 `Send` 由 [`Self::block_on`] 的"在 runtime 内借独立线程"决定
        // （见那里的说明）：future 可能真的在另一条线程上跑。
        T: Send,
        F: Fn() -> Fut + Send,
        Fut: Future<Output = Result<T, bpi_rs::BpiError>> + Send,
    {
        self.block_on(risk_control::guarded(operation, request))
            .map_err(|e| friendly(&e, operation))
    }

    /// 明确**不**走风控恢复的窄口。
    ///
    /// 只给两类调用使用：
    /// 1. **登录链路本身**（`qr_poll` / `sms_send_code` / `sms_login`）：风控协调器
    ///    要弹极验窗，而极验需要一个已登录的会话才有意义；让登录接口触发验证会
    ///    变成"还没登录就要你验证登录"。
    /// 2. **本地/无网络的纯计算**。
    ///
    /// 新增调用点时**不要**图省事用这个 —— 「这个接口不会触发风控」几乎总是
    /// 事后才成立。默认走 [`Self::guarded_block_on`]。
    pub fn raw_block_on<F>(&self, f: F) -> F::Output
    where
        F: Future + Send,
        F::Output: Send,
    {
        self.block_on(f)
    }

    /// 带超时的 [`Self::block_on`]：超时返回 `None`，正常完成返回 `Some(输出)`。
    ///
    /// 为什么必须有：`block_on` 只是把 future 同步化，**本身没有任何超时**。
    /// 只要对端不回也不断（TCP 半开、CDN 黑洞），调用线程就无限期挂住——
    /// 封面下载线程池、播放信息拉取都会因此永久卡死，且持锁/占用在途标记的
    /// 副作用不会被释放。超时用 `tokio::time::timeout`（依赖 runtime 的定时器
    /// 驱动，因此必须在 runtime 上跑，不能退到 `futures` executor）。
    ///
    /// 超时后**不**保证 future 里的清理逻辑已执行：future 被 drop，代码停在
    /// 第一个 `.await` 点。调用方要按"这次尝试失败"处理（移除在途标记等）。
    pub fn block_on_timeout<F>(&self, f: F, timeout: Duration) -> Option<F::Output>
    where
        F: Future + Send,
        F::Output: Send,
    {
        self.block_on(async move { time::timeout(timeout, f).await.ok() })
    }
}

// ===================== 统一错误转写 =====================

/// 这个业务码是不是「**目标状态已经达成**」，即对用户而言**等同于成功**。
///
/// 为什么需要它：B 站有一族业务码，请求本身是失败的，但用户想要的状态已经成立。
/// 最典型的是收藏夹：
/// - `11201` = **已经收藏过**（`/x/v3/fav/resource/deal`）
/// - `11202` = **已经取消收藏**（同一接口，`del_media_ids` 分支）
/// - `22002` = **已经关注过**（`/x/relation/modify`，关注分支）
///
/// `22002` 这一条直接对应关注按钮：客户端状态与服务端不同步时（本地记着
/// "未关注"，服务端其实已关注），用户点「＋ 关注」→ 服务端回 `22002` → 若按
/// 失败处理，按钮会红字显示「已关注过」之类的报错，而**用户想要的状态其实
/// 早就成立了**。这跟"点收藏报'已经收藏过'"是同一个误导，且因为关注状态是
/// 跨窗口共享的（播放页 / UP 空间页都读它），不一致会同时污染两处显示。
///
/// 不拦住的话，用户点「收藏」而视频已在该夹里 → UI 弹「收藏失败」，**而收藏状态
/// 其实早就是用户想要的了**。这是纯误导，且极难自查（用户会以为自己没点上）。
/// BiliDesk 早就按成功处理了（`Services/ApiClient.cs:2154` 与 `:3700`），本函数
/// 是同一口径的移植。
///
/// 判据用 `e.code()` 而不是 `semantic_error()`：bpi-rs 不认识这些码，
/// `semantic_error()` 会落进 `business_error`，而那条分支的文案是接口原文
/// （"已收藏"之类），拿不到"这算成功"的语义。
///
/// 扩展性：后续遇到同族码（追番已追番等）只在这里加一行，
/// 不要散落到各调用点——散落就会出现"收藏按成功处理、关注却报错"的不一致。
pub(crate) fn is_already_done(e: &bpi_rs::BpiError) -> bool {
    matches!(e.code(), Some(11201) | Some(11202) | Some(22002))
}

/// 把 [`is_already_done`] 命中的错误**降级成 `Ok(())`**。
///
/// 签名只收 `Result<(), _>`：需要"目标已达成即成功"的调用点全都返回 `()`
/// （收藏、取消收藏），没有必要为它们泛化出一个造得出 `T` 的变换。
///
/// 写成一个 `Result` 变换而不是让每个调用点自己 `if is_already_done(&e)`，
/// 是为了让"这算成功"这个决定**紧挨着判定函数**——调用点只写
/// `swallow_already_done(res, "收藏失败")`，
/// 一眼看得出这里把哪些码当成了成功，不容易漏掉或写错错误前缀。
///
/// 仍会落一行诊断（正常路径走 `log_and_format`，这里补一条）——
/// 「服务端回了 11201」需要留痕：它意味着**客户端状态与 B 站不同步**
/// （比如上次收藏成功了但本地没记住），排查"为什么按钮亮着却点不动"要看这条。
pub(crate) fn swallow_already_done(
    r: Result<(), bpi_rs::BpiError>,
    prefix: &str,
) -> Result<(), String> {
    match r {
        Ok(()) => Ok(()),
        Err(e) if is_already_done(&e) => {
            diag(format!(
                "[api] {prefix} 服务端回 {}（目标状态已达成，按成功处理）",
                e.code().unwrap_or_default()
            ));
            Ok(())
        }
        Err(e) => Err(friendly(&e, prefix)),
    }
}

/// 把 `BpiError` 转成**给用户看的中文**，并按语义分级写入诊断日志。
///
/// 抽这里的原因：`video.rs` 的 `friendly_play_error` 早就有一套分级判定，
/// 而 fav / up / comment / live 四个模块全在用 `.map_err(|e| e.to_string())`
/// ——bpi-rs 的 `Display` 是给开发者看的（`API错误: ... (code=-101)`），直接
/// 透传给用户既看不懂、也丢掉了"该去登录"这类可操作信息。更糟的是
/// `fav.rs` 的模块注释承诺"未登录返回 412 → 页面提示需要登录"，而代码里
/// **从来没有 412 / `requires_login()` 判定**，承诺一直是空的。
///
/// 语义优先级：登录 → 大会员 → 风控 → 权限 → 网络 → 业务原文。顺序不能反：
/// `requires_login()` 命中的 -101 同时也落在 `ErrorCategory::Auth` 里，先判
/// 分类就会把"去登录"说成"无权限"。
///
/// `prefix` 是场景名（"DASH 拉流失败" / "收藏夹加载失败"…），最终形如
/// `收藏夹加载失败：需要登录后重试`。
pub(crate) fn friendly(e: &bpi_rs::BpiError, prefix: &str) -> String {
    // 已知风控/限流业务码兜底：bpi-rs 的语义分类不一定覆盖这些码，不识别的话
    // 用户只会看到"接口错误 (code=87008)"这种**没法照着操作**的提示。
    //   87008 / 85008：风控拦流（请求过于频繁、账号异常），换 CDN 无用
    //   -352：风控校验失败   -412：请求被拦截（多数场景 = 未登录/失效）
    let code = e.code();
    let known_risk_control = matches!(code, Some(87008) | Some(85008) | Some(-352) | Some(-412));
    // **未登录判定只看明确的登录码**（-101 / -401 / 800501007 / HTTP 401，
    // 即 `requires_login()` 的口径）。
    //
    // 刻意**不**把 `-412` 并进来：虽然 B 站也用它表达"会话失效"，但它同时是
    // **风控拦截**的主力码（用户实际撞到的 `DASH 拉流失败: 接口错误 (code=87008)`
    // 就是同一族）。把 -412 一律说成"需要登录后重试"，会把"账号被限流"这种
    // 情况指向错误的操作（去登录 → 毫无作用），而原来那句"换线路也无效、
    // 请等 1~2 分钟"才是可执行的。真正的未登录场景本来就会命中 -101。
    if e.requires_login() {
        return log_and_format(prefix, "需要登录后重试", code);
    }
    // 风控文案**统一由 risk_control 出**：那边是"什么风控 → 用户该做什么"的唯一
    // 真源（`RiskRecovery` 与 `UnrecoverableReason` 都在那里定义）。在这里另写一套
    // 文案，等于把同一张映射表复制到第二个文件——改一处忘一处，用户就会在不同
    // 页面看到互相矛盾的建议。
    match e.risk_recovery() {
        // 按 IP 拦截：换设备指纹、换通行令牌都无效，唯一出路是换网络。
        Some(RiskRecovery::ManualOnly) => {
            return log_and_format(
                prefix,
                risk_control::UnrecoverableReason::IpBlocked.user_message(),
                code,
            );
        }
        // 带凭证的伪装成功：协调器已尝试过恢复，走到这说明验证没通过或被取消。
        Some(RiskRecovery::GaiaChallenge) => {
            return log_and_format(prefix, "安全验证未完成，请重试", code);
        }
        _ => {}
    }
    let detail = match e.semantic_error() {
        Some("requires_login") => "需要登录后重试",
        Some("requires_vip") => "该内容需要大会员",
        // 限流族：退避重试已由 risk_control::guarded 做过，走到这里说明预算用尽。
        Some("risk_control") => risk_control::UnrecoverableReason::RetriesExhausted.user_message(),
        Some("permission_denied") => "无权访问该内容",
        // business_error 落这里：**绝不能把内部英文标签回显给用户**
        // （曾出现 `DASH 拉流失败：business_error (code=-689)`）。改用接口
        // 返回的原文 `message`，它本身就是中文（如"稿件不可见"）。
        Some(_) => return log_and_format(prefix, &bpi_error_message(e), code),
        None if known_risk_control => "触发风控限流，请稍后重试或切换网络",
        None => {
            if e.category() == ErrorCategory::Network {
                "网络异常，请检查网络连接"
            } else {
                // 未识别的错误同样给接口原文，实在没有才退回带码的通用提示
                let msg = bpi_error_message(e);
                let detail = if msg.is_empty() {
                    format!("请求失败 (code={})", code.unwrap_or_default())
                } else {
                    msg
                };
                return log_and_format(prefix, &detail, code);
            }
        }
    };
    log_and_format(prefix, detail, code)
}

/// 错误转写 + 统一落一行诊断。
fn log_and_format(prefix: &str, detail: &str, code: Option<i32>) -> String {
    diag(format!(
        "[api] {prefix} {detail} (code={})",
        code.unwrap_or_default()
    ));
    format!("{prefix}：{detail}")
}

/// 从 `BpiError` 里取**给人看的原文**（多为接口返回的中文 message）。
fn bpi_error_message(e: &bpi_rs::BpiError) -> String {
    use bpi_rs::BpiError;
    match e {
        BpiError::Api { message, .. }
        | BpiError::Network { message }
        | BpiError::Parse { message }
        | BpiError::Auth { message }
        | BpiError::Authentication { message }
        | BpiError::UnsupportedResponse { message } => message.clone(),
        BpiError::InvalidParameter { field, message } => format!("{message}（参数 {field}）"),
        BpiError::Http { status } | BpiError::HttpStatus { status } => {
            format!("HTTP {status}")
        }
        BpiError::Transport { source } => source.to_string(),
        BpiError::Decode { source } => source.to_string(),
        BpiError::ResponseDecode { error } => error.to_string(),
        BpiError::RiskControl { .. } => "触发风控验证".to_string(),
        // 前置条件缺失（如缺 buvid3/cookie）。`reason` 是 bpi-rs 写好的可操作
        // 提示，直接透出——它比这里再翻译一遍更准确。
        BpiError::PrerequisiteMissing { reason } => reason.clone(),
        BpiError::MissingData => "接口未返回所需数据".to_string(),
    }
}
