//! 应用数据目录：%LOCALAPPDATA%\bili-rs（登录凭据 / 用户设置 / 搜索历史等
//! 持久化文件的统一存放地；日志类临时文件仍用 %TEMP%，不经这里）。
//!
//! 历史原因：这些文件曾散放在 `%TEMP%\bili-rs\`——磁盘清理/存储感知会定期
//! 清空 %TEMP%，导致用户莫名掉登录、设置全部重置。现统一迁至
//! LOCALAPPDATA；首次运行把旧目录中的持久化文件搬过来（幂等：目标已存在
//! 则不动，源不存在则跳过；**写成功才删源文件**，见 [`init`]）。

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use crate::core::diag::diag;
use std::env::temp_dir;
use std::env::var_os;
use std::fs::create_dir_all;
use std::fs::read;
use std::fs::read_dir;
use std::fs::remove_file;
use std::fs::write;

static DATA_DIR: OnceLock<PathBuf> = OnceLock::new();

/// 迁移时认作"持久化文件"的扩展名（小写比较）。
///
/// **为什么按扩展名扫描目录而不是写死文件名清单**：清单是"第二份真源"，每加
/// 一个 `prefs::*` 就多一次漏同步的机会——漏了不会报错，只是老用户升级后
/// 静默丢掉那项设置（`%TEMP%` 随后被磁盘清理清掉，本机唯一副本消失）。此前
/// 就漏了 7 项（accent/appearance/audio_pref/feed_mode/font/playback_pref/
/// sponsorblock）。按扩展名扫描后，未来新增的持久化文件自动被覆盖。
const STATE_EXTENSIONS: &[&str] = &["json", "txt"];

/// 不迁移的名字：临时中转文件，不是用户状态（搬过去只是往数据目录里放垃圾）。
///
/// 唯一一项 `clipboard.txt` 来自 `window/player.rs::copy_to_clipboard`——每次
/// 复制链接都会覆盖重写，纯中转。反过来，漏列某个真实状态文件是有害的
/// （= 丢设置），所以这里只列"确定的临时文件"。
const NON_STATE_FILES: &[&str] = &["clipboard.txt"];

/// 应用数据目录（惰性创建）。LOCALAPPDATA 不可用时回退 %TEMP%（退化回旧行为）。
pub fn data_dir() -> &'static Path {
    DATA_DIR.get_or_init(|| {
        let dir = var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(temp_dir)
            .join("bili-rs");
        let _ = create_dir_all(&dir);
        dir
    })
}

/// 应用启动时调用一次：建目录 + 把旧 %TEMP%\bili-rs 里的持久化文件搬过来。
///
/// 迁移范围 = 旧目录**顶层**所有 `.json` / `.txt`（不递归、不含列在
/// [`NON_STATE_FILES`] 里的临时中转文件）。这样未来新增的持久化文件不需要
/// 任何清单同步；也顺带覆盖了 `decode.json` 这类历史文件——它的写入路径
/// `api::cdn::{decode_mode, select_decode}` 已随死代码清理删除（见 `api/cdn.rs`
/// 末尾的说明），但老用户机器上可能真有这个文件，搬过来无害、漏掉也无害，
/// 所以不特殊处理。
pub fn init() {
    let _ = data_dir();
    let old_dir = temp_dir().join("bili-rs");
    let Ok(entries) = read_dir(&old_dir) else {
        // 旧目录不存在 = 全新安装（或早已迁完并清理过）：无迁移可做。
        return;
    };
    for entry in entries.flatten() {
        let from = entry.path();
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        // 只要顶层普通文件：子目录（如缓存）与符号链接/目录一律跳过。
        if !from.is_file() || NON_STATE_FILES.contains(&name) {
            continue;
        }
        let is_state = from
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| STATE_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()));
        if !is_state {
            continue;
        }
        let to = data_dir().join(name);
        if to.exists() {
            // 目标已存在 = 已经迁过（或用户在旧目录同名文件之后又改过设置）：
            // 不动目标，也不删源——留给用户自己判断。
            continue;
        }
        let Ok(bytes) = read(&from) else {
            continue;
        };
        // **写成功才删源文件**：旧写法 `let _ = write(); let _ = remove();`
        // 在写盘失败（磁盘满 / 被杀软或索引器占用 / 权限 / 目录不可写）
        // 时一样会把源文件删掉——而 `cookie.txt` / `access_token.txt` 是
        // 用户凭据在**本机的唯一副本**，删掉即"莫名掉登录且无从恢复"。
        // 失败时保留源文件（下次启动还能再迁一次）并留一条诊断。
        match write(&to, bytes) {
            Ok(()) => {
                let _ = remove_file(&from);
            }
            Err(e) => diag(format!(
                "[storage] 迁移 {name} 失败，保留源文件 {}：{e}（下次启动重试）",
                from.display()
            )),
        }
    }
}
