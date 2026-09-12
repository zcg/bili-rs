//! 封面图片磁盘缓存：网络封面首次下载后落盘，使用过程中直接读本地文件，
//! 避免每次刷新/切页都重新走网络加载。启动时清理超过保留期的旧缓存。
//! 下载走固定并发数工作队列（单线程逐个下载首屏会明显变慢），下载完成
//! 可挂 `on_done` 回调通知 UI 重渲染（把网络 URI 换成本地 file:// 秒开）。

use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// 封面缓存保留期（天）：超过此天数未改动的缓存文件在启动时被删除。
/// 使用过程中缓存全程保留；只在"定时清除/下次启动"两个时机清理。
const MAX_AGE_DAYS: u64 = 7;

static CACHE_DIR: OnceLock<PathBuf> = OnceLock::new();

/// URL → 本地 `file://` URI 解析缓存。首页/直播/我的每次重渲染都对每张卡片
/// 调 `local_uri`（做文件系统 `is_file`），鼠标 hover 高频触发重渲染时就是
/// 每帧几十次 syscall。结果缓存后（运行中缓存文件只会增多不删除）直接查表。
static URI_CACHE: OnceLock<Mutex<HashMap<String, Option<String>>>> = OnceLock::new();

/// 在途下载去重：`ensure_cached_with` 可能并发触发（首页分页 + 直播列表同时
/// 拉），先查后下载有竞态——同一 URL 重复下载、重复写盘。用全局在途集合
/// 过滤，下载完成移除。
static IN_FLIGHT: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

/// 缓存目录（%LOCALAPPDATA%\bili-rs\img_cache），惰性创建
fn cache_dir() -> &'static Path {
    CACHE_DIR.get_or_init(|| {
        let dir = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("bili-rs")
            .join("img_cache");
        let _ = std::fs::create_dir_all(&dir);
        dir
    })
}

/// 应用启动时调用一次：建目录 + 后台清理过期缓存。
/// 清理放后台线程——冷启动同步 read_dir + 逐文件 stat 数千个缓存文件
/// 会阻塞首帧渲染数百 ms，没必要挡在主线程上。
pub fn init() {
    let _ = cache_dir();
    std::thread::spawn(cleanup);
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
        bytes.len() >= eb.len()
            && bytes.windows(eb.len()).any(|w| w.eq_ignore_ascii_case(eb))
    })
}

/// 封面 URL 的本地 `file://` URI（缓存已存在时）；否则 None，回落网络 URL。
/// 解析结果缓存（见 [`URI_CACHE`]）：运行期缓存文件只增不减，结果不会失效。
pub fn local_uri(url: &str) -> Option<String> {
    let key = thumbnail_url(url).into_owned();
    let cache = URI_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(hit) = cache.lock().unwrap().get(&key) {
        return hit.clone();
    }
    let path = path_for(&key);
    let result = if path.is_file() {
        url::Url::from_file_path(&path).ok().map(|u| u.to_string())
    } else {
        None
    };
    cache.lock().unwrap().insert(key, result.clone());
    result
}

/// 封面显示 URI：本地缓存命中 → `file://`（秒开）；未命中 → 归一化网络 URL
/// （补全 scheme，WinUI Image 可用）。UI 渲染统一用这个，替代
/// `local_uri(url).unwrap_or_else(|| url)`——协议相对 `//i0...` 直接回落原值
/// 会被 Image 拒收（0x80070057）。
pub fn display_uri(url: &str) -> String {
    local_uri(url).unwrap_or_else(|| normalize_cover_url(url).into_owned())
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
    std::thread::spawn(move || {
        let svc = crate::api::Service::get();
        let queue = Arc::new(Mutex::new(VecDeque::from(pending)));
        // 固定并发下载：封面 CDN 单个连接慢，串行逐个拖首屏明显更慢
        std::thread::scope(|scope| {
            for _ in 0..DOWNLOAD_CONCURRENCY {
                let queue = queue.clone();
                scope.spawn(move || loop {
                    let url = { queue.lock().unwrap().pop_front() };
                    match url {
                        Some(url) => download_one(svc, &url),
                        None => break,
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
fn download_one(svc: &crate::api::Service, url: &str) {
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
    if std::fs::write(path_for(url), bytes).is_ok()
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
    let Ok(entries) = std::fs::read_dir(cache_dir()) else {
        return;
    };
    let max_age = std::time::Duration::from_secs(MAX_AGE_DAYS * 24 * 3600);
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
            let _ = std::fs::remove_file(entry.path());
        }
    }
}
