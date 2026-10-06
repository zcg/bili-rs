//! 封面图片磁盘缓存：网络封面首次下载后落盘，使用过程中直接读本地文件，
//! 避免每次刷新/切页都重新走网络加载。启动时清理超过保留期的旧缓存。
//! 下载走固定并发数工作队列（单线程逐个下载首屏会明显变慢），下载完成
//! 可挂 `on_done` 回调通知 UI 重渲染（把网络 URI 换成本地 file:// 秒开）。

use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use crate::api::Service;
use crate::core::diag::diag;
use std::env::temp_dir;
use std::env::var_os;
use std::fs::create_dir_all;
use std::fs::read_dir;
use std::fs::remove_file;
use std::fs::write;
use std::rc::Rc;
use std::thread::scope;
use std::thread::spawn;
use url::Url;

/// 封面缓存保留期（天）：超过此天数未改动的缓存文件在启动时被删除。
/// 使用过程中缓存全程保留；只在"定时清除/下次启动"两个时机清理。
const MAX_AGE_DAYS: u64 = 7;

static CACHE_DIR: OnceLock<PathBuf> = OnceLock::new();

/// URL → 本地 `file://` URI 解析缓存。首页/直播/我的每次重渲染都对每张卡片
/// 调 `local_uri`（做文件系统 `is_file`），鼠标 hover 高频触发重渲染时就是
/// 每帧几十次 syscall。结果缓存后（运行中缓存文件只会增多不删除）直接查表。
static URI_CACHE: OnceLock<Mutex<HashMap<String, Option<String>>>> = OnceLock::new();

/// `URI_CACHE` 的容量上限。
///
/// 缓存本身是**纯派生数据**（结果 = 缓存文件是否存在），清掉只会让下一帧多几次
/// `is_file()`，没有任何语义损失。但它**只增不减**：每翻一页、每切一个 tab 都会
/// 新增一批封面 key，一次长会话（几小时、翻几百页）能把 map 撑到几十万条，每条
/// 还带一个 `String` key 加可能的 `String` value。这与"封面文件有 7 天保留期"
/// 的设计是脱节的——文件会被清掉，映射却全留着。
///
/// 到顶整体清空而不是维护 LRU：省掉每条记录的时间戳/链表开销，重建成本也只是一次
/// 冷启动级别的 `is_file()` 批量调用。上限取 4096：正常一屏几十张图、几十页的
/// 会话都在这个量级内，触顶只会发生在真正长时间运行的会话里。
const URI_CACHE_MAX: usize = 4096;

/// 在途下载去重：`ensure_cached_with` 可能并发触发（首页分页 + 直播列表同时
/// 拉），先查后下载有竞态——同一 URL 重复下载、重复写盘。用全局在途集合
/// 过滤，下载完成移除。
static IN_FLIGHT: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

/// 缓存目录（%LOCALAPPDATA%\bili-rs\img_cache），惰性创建
fn cache_dir() -> &'static Path {
    CACHE_DIR.get_or_init(|| {
        let dir = var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(temp_dir)
            .join("bili-rs")
            .join("img_cache");
        let _ = create_dir_all(&dir);
        dir
    })
}

/// 应用启动时调用一次：建目录 + 后台清理过期缓存。
/// 清理放后台线程——冷启动同步 read_dir + 逐文件 stat 数千个缓存文件
/// 会阻塞首帧渲染数百 ms，没必要挡在主线程上。
pub fn init() {
    let _ = cache_dir();
    spawn(cleanup);
}

/// URL → 缓存文件名：FNV-1a 64 hash（跨进程稳定，可用作 key）+ 从 URL 推断扩展名
fn file_name(url: &str) -> String {
    format!("{:016x}{}", fnv1a64(url.as_bytes()), ext_from_url(url))
}

fn fnv1a64(data: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in data {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// 从封面 URL 尾部提取扩展名（B 站封面多为 .jpg/.webp/.png；无则空串）
fn ext_from_url(url: &str) -> &str {
    let path = url.split('?').next().unwrap_or(url);
    let dot = path.rfind('.').map_or("", |i| &path[i..]);
    match dot {
        ".jpg" | ".jpeg" | ".png" | ".webp" | ".gif" | ".svg" => dot,
        _ => "",
    }
}

fn path_for(url: &str) -> PathBuf {
    cache_dir().join(file_name(url))
}

/// 协议相对 URL 归一化：B 站搜索等接口返回 `//i0.hdslb.com/...`（缺 scheme），
/// WinUI `Image.UriSource` 要求绝对 URI，直接设置报 0x80070057「不是有效绝对 URI」
/// （reactor set_prop 失败 + 图片裂 + WinUI 内部 stowed exception 风险）。
/// 统一补 `https:`（hdslb.com 支持 HTTPS）。其余 URL 原样返回。
fn normalize_cover_url(url: &str) -> Cow<'_, str> {
    let t = url.trim();
    if t.starts_with("//") {
        Cow::Owned(format!("https:{t}"))
    } else {
        Cow::Borrowed(t)
    }
}

/// 追加 B 站图片 CDN 缩略图参数，让服务端按目标尺寸降采样（PiliPlus 借鉴）。
/// 仅对 hdslb.com 域名位图 URL 生效（官方支持 `@w_h_1c.webp` 参数）；
/// 其余 URL（动态图、非 CDN 图）原样返回，安全回落。
/// 剥离已有 `@...` 参数后追加 `@480w_270h_1c.webp`：480 宽与 Image.decode_width(480)
/// 一致（显示 ~240-256 DIP，2 倍清晰度足够），下载体积比全尺寸原图小约 6 倍。
/// 注意：转换后 URL 作为缓存 key，播放窗口等不走 local_uri 的路径不受影响。
/// 输入先经 [`normalize_cover_url`] 补全 scheme —— 缓存 key、下载 URL、本地
/// 文件路径三处必须一致，否则协议相对封面下载失败、local_uri 永远不命中。
fn thumbnail_url(url: &str) -> Cow<'_, str> {
    let url = normalize_cover_url(url);
    // videoshot 雪碧图跳过缩略图参数：进度条预览的雪碧图是一张 10×10 网格图，
    // 直接追加 `@480w_270h_1c.webp` 会被 CDN 把整张网格等比缩成 480×270——
    // 100 格挤进一帧，画面静默毁掉（实测），且格子坐标换算全部失效。
    // 实测雪碧图 URL 形如 `//i0.hdslb.com/bfs/videoshot/<id>.jpg`，含
    // `/videoshot`；命中即原样返回，不参与封面缩略/缓存路径（走 sprite 模块）。
    if url.contains("/videoshot") {
        return url;
    }
    let is_hdslb = url.contains("hdslb.com");
    let is_bitmap = is_bitmap_url(&url);
    if !is_hdslb || !is_bitmap {
        return url;
    }
    let base = url.split_once('@').map_or(url.as_ref(), |(b, _)| b);
    Cow::Owned(format!("{base}@480w_270h_1c.webp"))
}

/// 位图 URL 判定（无分配）：任一图片扩展名（大小写不敏感）出现在 URL 中。
/// 旧实现 `to_ascii_lowercase()` 把整个 URL 拷贝一份小写串再 contains——
/// 首页/搜索/直播每次重渲染都对每张封面调本函数（hover/FPS/resize 高频
/// 触发），几十次 String 分配/帧纯属浪费。字节窗口扫描零分配，语义不变。
fn is_bitmap_url(url: &str) -> bool {
    const EXTS: [&str; 5] = [".jpg", ".jpeg", ".png", ".webp", ".gif"];
    let bytes = url.as_bytes();
    EXTS.iter().any(|e| {
        let eb = e.as_bytes();
        bytes.len() >= eb.len() && bytes.windows(eb.len()).any(|w| w.eq_ignore_ascii_case(eb))
    })
}

/// 封面 URL 的本地 `file://` URI（缓存已存在时）；否则 None，回落网络 URL。
/// 解析结果缓存（见 [`URI_CACHE`]）：运行期缓存文件只增不减，结果不会失效。
pub fn local_uri(url: &str) -> Option<String> {
    let cache = URI_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    // 热路径：所有卡片封面每渲染一次都调本函数（首页首屏 60 张、UP 空间
    // 2000 张），所以「命中即返回」这条路上不能有任何分配。原实现先把入参
    // 归一化成 owned key（`Cow::Owned` 时 1~2 次 String 分配），命中后再
    // `hit.clone()` 又一次 —— 一次纯查表要走 3~4 次堆分配。
    // 改成：入参原样先试一次（`thumbnail_url` 绝大多数时候是 `Cow::Borrowed`，
    // 查表零分配），未命中再落到归一化 key 的慢路径。
    if let Some(hit) = cache.lock().unwrap().get(url) {
        return hit.clone();
    }
    let key = thumbnail_url(url).into_owned();
    if let Some(hit) = cache.lock().unwrap().get(&key) {
        return hit.clone();
    }
    let path = path_for(&key);
    let result = if path.is_file() {
        Url::from_file_path(&path).ok().map(|u| u.to_string())
    } else {
        None
    };
    {
        let mut guard = cache.lock().unwrap();
        if guard.len() >= URI_CACHE_MAX {
            guard.clear();
        }
        guard.insert(key, result.clone());
    }
    result
}

/// 封面显示 URI：本地缓存命中 → `file://`（秒开）；未命中 → 归一化网络 URL
/// （补全 scheme，WinUI Image 可用）。UI 渲染统一用这个，替代
/// `local_uri(url).unwrap_or_else(|| url)`——协议相对 `//i0...` 直接回落原值
/// 会被 Image 拒收（0x80070057）。
pub fn display_uri(url: &str) -> String {
    local_uri(url).unwrap_or_else(|| normalize_cover_url(url).into_owned())
}

thread_local! {
    /// UI 线程侧的「有新一批封面开始下载」唤醒回调（根组件注册一次）。
    ///
    /// 语义与 `core::window_bus::set_waker` 一致：非 Send 的 `LocalSender` 只能存
    /// thread_local；从非 UI 线程调用时是 no-op（并写一条诊断）。
    static WAKER: std::cell::RefCell<Option<std::rc::Rc<dyn Fn()>>> =
        const { std::cell::RefCell::new(None) };
}

/// 注册唤醒器：根组件在 `create` 阶段调用一次。
pub fn set_waker(waker: impl Fn() + 'static) {
    WAKER.with(|cell| *cell.borrow_mut() = Some(Rc::new(waker)));
}

fn wake() {
    let waker = WAKER.with(|cell| cell.borrow().clone());
    match waker {
        Some(f) => f(),
        None => diag(
            "[image_cache] 唤醒器未命中（调用点在后台线程，thread_local 只能 UI 线程命中）：预期情况——续拍由 app.rs `update` 末尾的按需续拍负责，见 COVER_POLL_MS",
        ),
    }
}

/// 在途下载数量（已登记待下的 URL 数）。
///
/// 用途：根组件据此决定要不要继续按需轮询"封面完成"信号——完成信号来自后台
/// 线程（`on_done` 只能置原子位），UI 侧没有跨线程唤醒原语，于是采用**按需
/// 轮询**：有在途下载才排下一拍，没有就停链（空闲态零自唤醒重渲染）。
pub fn in_flight_count() -> usize {
    IN_FLIGHT
        .get()
        .and_then(|m| m.lock().ok().map(|g| g.len()))
        .unwrap_or(0)
}

/// 后台线程并发下载缺失封面到缓存（默认 6 并发）。主线程调用，收集后立即返回。
/// 下载完成（或全部命中缓存）后在后台线程调用 `on_done`——用于通知 UI 重渲染
/// 换本地 URI，需保证回调里只做 Send 安全的操作（如 fire 一个 mutation）。
pub fn ensure_cached_with(urls: Vec<String>, on_done: Option<Box<dyn Fn() + Send + 'static>>) {
    // 先查后下竞态去重：过滤已缓存/在途的 URL，其余登记进 IN_FLIGHT。
    // 统一先转缩略图 URL（CDN 降采样），下载与缓存 key 均用转换后值。
    let pending: Vec<String> = {
        let inflight = IN_FLIGHT.get_or_init(|| Mutex::new(HashSet::new()));
        let mut guard = inflight.lock().unwrap();
        urls.into_iter()
            .map(|u| thumbnail_url(&u).into_owned())
            .filter(|u| {
                if path_for(u).is_file() || guard.contains(u) {
                    false
                } else {
                    guard.insert(u.clone());
                    true
                }
            })
            .collect()
    };
    if pending.is_empty() {
        if let Some(f) = on_done {
            f();
        }
        return;
    }
    // 新一批下载开始：唤醒 UI 侧开始按需轮询完成信号（见 [`in_flight_count`]）。
    wake();
    spawn(move || {
        let svc = Service::get();
        let queue = Arc::new(Mutex::new(VecDeque::from(pending)));
        // 固定并发下载：封面 CDN 单个连接慢，串行逐个拖首屏明显更慢
        scope(|scope| {
            for _ in 0..DOWNLOAD_CONCURRENCY {
                let queue = queue.clone();
                scope.spawn(move || {
                    loop {
                    let url = { queue.lock().unwrap().pop_front() };
                    match url {
                        Some(url) => download_one(svc, &url),
                        None => break,
                    }
                    }
                });
            }
        });
        if let Some(f) = on_done {
            f();
        }
    });
}

/// 封面下载并发数
const DOWNLOAD_CONCURRENCY: usize = 6;

/// 单个封面下载的硬超时。
///
/// 为什么必须有：`Service::block_on` 本身没有超时——封面 CDN 若"黑洞"式挂起
/// （TCP 半开、连接建立后不回也不断），下载线程会**永久**停在这一行。后果不止
/// 是这张图没下来：
/// 1. `IN_FLIGHT` 里的 URL 只在 future 返回后才移除，挂住就等于**本会话永不
///    重试**这张封面，首页每次刷新都缺同一张图；
/// 2. `ensure_cached_with` 的 `thread::scope` 要等 6 个工作线程**全部**结束，
///    一个线程挂死 → scope 永不返回 → `on_done` 永不触发 → 依赖它的那次
///    UI 重渲染（把网络 URL 换成本地 file://）永远不发生。
///
/// 5s 的取值：一张缩略图（`@480w_270h_1c.webp`，约 20~40 KB）在 2G 网络下也
/// 能在 5s 内完成；超过这个时间基本可以判定为"这次不可用"，走失败分支让下次
/// 重试比继续等更划算。
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(5);

/// 单个封面下载：走 BpiClient（自动带 B 站默认请求头）。完成后从在途集合移除。
fn download_one(svc: &Service, url: &str) {
    let bytes = match svc.block_on_timeout(
        async {
            let resp = svc.client().get(url).send().await?;
            let bytes = resp.bytes().await?;
            Ok::<_, reqwest::Error>(bytes)
        },
        DOWNLOAD_TIMEOUT,
    ) {
        Some(Ok(bytes)) if !bytes.is_empty() => bytes,
        _ => {
            // 下载失败/超时：从在途集合移除，下次 ensure_cached 会重试
            if let Some(s) = IN_FLIGHT.get() {
                s.lock().unwrap().remove(url);
            }
            return;
        }
    };
    // 落盘成功后清掉 URI_CACHE 里可能的负缓存（None）：首次渲染发生在
    // 下载完成前时，local_uri 已把 (url → None) 写进缓存——不清除的话
    // on_done 触发的重渲染仍命中旧 None，本会话内永远回落网络 URL，
    // 预下载"下次渲染秒开"的目的落空。
    if write(path_for(url), bytes).is_ok()
        && let Some(cache) = URI_CACHE.get()
    {
        cache.lock().unwrap().remove(url);
    }
    if let Some(s) = IN_FLIGHT.get() {
        s.lock().unwrap().remove(url);
    }
}

/// 删除超过保留期未改动的缓存文件（启动清理）
fn cleanup() {
    let Ok(entries) = read_dir(cache_dir()) else {
        return;
    };
    let max_age = Duration::from_secs(MAX_AGE_DAYS * 24 * 3600);
    for entry in entries.flatten() {
        let Ok(md) = entry.metadata() else {
            continue;
        };
        if !md.is_file() {
            continue;
        }
        let stale = md
            .modified()
            .ok()
            .and_then(|m| m.elapsed().ok())
            .map(|age| age > max_age)
            .unwrap_or(false);
        if stale {
            let _ = remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumbnail_url_skips_videoshot_sprites() {
        // 实测雪碧图 URL 形态（协议相对 + hdslb + /bfs/videoshot/）：补 scheme，
        // 但**不得**追加缩略图参数——追加会把 10×10 网格整图缩成 480×270
        // 静默毁图（100 格挤进一帧）。断言返回串与期望逐字节一致。
        let sprite = "//i0.hdslb.com/bfs/videoshot/137649199.jpg";
        assert_eq!(
            thumbnail_url(sprite).as_ref(),
            "https://i0.hdslb.com/bfs/videoshot/137649199.jpg"
        );
        // 绝对 URL + 查询参数也原样
        let abs = "https://i0.hdslb.com/bfs/archive/vx/videoshot/1.jpg?is_1c=1";
        assert_eq!(thumbnail_url(abs).as_ref(), abs);
        // 回归：普通封面不受跳过逻辑影响，仍走 @480w_270h_1c.webp 缩略参数
        let cover = "https://i0.hdslb.com/bfs/archive/cover.jpg";
        assert_eq!(
            thumbnail_url(cover).as_ref(),
            "https://i0.hdslb.com/bfs/archive/cover.jpg@480w_270h_1c.webp"
        );
    }
}
