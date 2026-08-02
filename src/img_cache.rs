//! 封面图片磁盘缓存：网络封面首次下载后落盘，使用过程中直接读本地文件，
//! 避免每次刷新/切页都重新走网络加载。启动时清理超过保留期的旧缓存。
//! 下载走固定并发数工作队列（单线程逐个下载首屏会明显变慢），下载完成
//! 可挂 `on_done` 回调通知 UI 重渲染（把网络 URI 换成本地 file:// 秒开）。

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

/// 封面缓存保留期（天）：超过此天数未改动的缓存文件在启动时被删除。
/// 使用过程中缓存全程保留；只在"定时清除/下次启动"两个时机清理。
const MAX_AGE_DAYS: u64 = 7;

static CACHE_DIR: OnceLock<PathBuf> = OnceLock::new();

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

/// 应用启动时调用一次：建目录 + 清理过期缓存
pub fn init() {
    let _ = cache_dir();
    cleanup();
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

/// 封面 URL 的本地 `file://` URI（缓存已存在时）；否则 None，回落网络 URL。
pub fn local_uri(url: &str) -> Option<String> {
    let path = path_for(url);
    if path.is_file() {
        url::Url::from_file_path(&path).ok().map(|u| u.to_string())
    } else {
        None
    }
}

/// 后台线程并发下载缺失封面到缓存（默认 6 并发）。主线程调用，收集后立即返回。
/// 下载完成（或全部命中缓存）后在后台线程调用 `on_done`——用于通知 UI 重渲染
/// 换本地 URI，需保证回调里只做 Send 安全的操作（如 fire 一个 mutation）。
pub fn ensure_cached(urls: Vec<String>) {
    ensure_cached_with(urls, None);
}

/// 同 [`ensure_cached`]，但下载全部结束后执行 `on_done`（后台线程）。
pub fn ensure_cached_with(urls: Vec<String>, on_done: Option<Box<dyn Fn() + Send + 'static>>) {
    let pending: Vec<String> = urls
        .into_iter()
        .filter(|u| !path_for(u).is_file())
        .collect();
    if pending.is_empty() {
        if let Some(f) = on_done {
            f();
        }
        return;
    }
    std::thread::spawn(move || {
        let svc = crate::service::Service::get();
        let queue = Arc::new(Mutex::new(VecDeque::from(pending)));
        // 固定并发下载：封面 CDN 单个连接慢，串行逐个拖首屏明显更慢
        std::thread::scope(|scope| {
            for _ in 0..DOWNLOAD_CONCURRENCY {
                let queue = queue.clone();
                scope.spawn(move || loop {
                    let url = { queue.lock().unwrap().pop_front() };
                    match url {
                        Some(url) => download_one(&svc, &url),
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

/// 单个封面下载：走 BpiClient（自动带 B 站默认请求头）
fn download_one(svc: &crate::service::Service, url: &str) {
    let bytes = match svc.block_on(async {
        let resp = svc.client().get(url).send().await?;
        let bytes = resp.bytes().await?;
        Ok::<_, reqwest::Error>(bytes)
    }) {
        Ok(bytes) if !bytes.is_empty() => bytes,
        _ => return, // 下载失败静默跳过，下次 ensure_cached 会重试
    };
    let _ = std::fs::write(path_for(url), bytes);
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
