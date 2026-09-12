//! 应用数据目录：%LOCALAPPDATA%\bili-rs（登录凭据 / 用户设置 / 搜索历史等
//! 持久化文件的统一存放地；日志类临时文件仍用 %TEMP%，不经这里）。
//!
//! 历史原因：这些文件曾散放在 `%TEMP%\bili-rs\`——磁盘清理/存储感知会定期
//! 清空 %TEMP%，导致用户莫名掉登录、设置全部重置。现统一迁至
//! LOCALAPPDATA；首次运行把旧目录中的持久化文件搬过来（幂等：目标已存在
//! 则不动，源不存在则跳过）。

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

static DATA_DIR: OnceLock<PathBuf> = OnceLock::new();

/// 旧 %TEMP%\bili-rs 目录中需要迁移的持久化文件名
const MIGRATE_FILES: &[&str] = &[
    "cookie.txt",
    "access_token.txt",
    "danmaku_style.json",
    "subtitle_style.json",
    "cdn.json",
    "backdrop.json",
    "decode.json",
    "danmaku_alpha.json",
    "progress.json",
    "last_qn.txt",
    "search_history.txt",
];

/// 应用数据目录（惰性创建）。LOCALAPPDATA 不可用时回退 %TEMP%（退化回旧行为）。
pub fn data_dir() -> &'static Path {
    DATA_DIR.get_or_init(|| {
        let dir = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("bili-rs");
        let _ = std::fs::create_dir_all(&dir);
        dir
    })
}

/// 应用启动时调用一次：建目录 + 把旧 %TEMP%\bili-rs 里的持久化文件搬过来。
pub fn init() {
    let _ = data_dir();
    let old_dir = std::env::temp_dir().join("bili-rs");
    for name in MIGRATE_FILES {
        let from = old_dir.join(name);
        let to = data_dir().join(name);
        if !to.exists()
            && let Ok(bytes) = std::fs::read(&from)
        {
            // **写成功才删源文件**：旧写法 `let _ = write(); let _ = remove();`
            // 在写盘失败（磁盘满 / 被杀软或索引器占用 / 权限 / 目录不可写）
            // 时一样会把源文件删掉——而 `cookie.txt` / `access_token.txt` 是
            // 用户凭据在**本机的唯一副本**，删掉即"莫名掉登录且无从恢复"。
            // 失败时保留源文件（下次启动还能再迁一次）并留一条诊断。
            match std::fs::write(&to, bytes) {
                Ok(()) => {
                    let _ = std::fs::remove_file(&from);
                }
                Err(e) => crate::core::diag::diag(format!(
                    "[storage] 迁移 {name} 失败，保留源文件 {}：{e}（下次启动重试）",
                    from.display()
                )),
            }
        }
    }
}
