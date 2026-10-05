//! 二维码渲染：登录 URL → PNG 临时文件（reactor Image 显示本地文件）

use std::path::Path;

use image::Rgba;
use qrcode::QrCode;
use image::ImageFormat;

/// 把文本渲染成二维码 PNG 写入 `path`。
///
/// 黑色模块、白底、最小 320×320（扫码 4 quiet zone 由 crate 默认
/// 开启，清晰度足够）。B站扫码登录 URL 约 120 字符，QR 版本 ≤ 5，
/// 无二维码过大风险。
pub fn render_to_file(text: &str, path: &Path) -> Result<(), String> {
    let code = QrCode::new(text).map_err(|e| e.to_string())?;
    // 保留默认 quiet zone（白边，扫码必需）；min_dimensions 保证最小 360px
    let image = code
        .render::<Rgba<u8>>()
        .min_dimensions(360, 360)
        .build();
    image
        .save_with_format(path, ImageFormat::Png)
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env::temp_dir;
    use std::fs::create_dir_all;
    use std::fs::remove_file;

    #[test]
    fn renders_png_that_decodes() {
        let dir = temp_dir().join("bili-rs-test");
        create_dir_all(&dir).unwrap();
        let path = dir.join("qr-test.png");
        render_to_file(
            "https://passport.bilibili.com/h5-app/passport/login/scan?navhide=1&qrcode_key=test",
            &path,
        )
        .unwrap();
        // 用 image crate 重新解码，确认是有效 PNG 且尺寸达标
        let img = image::open(&path).unwrap();
        assert!(img.width() >= 360 && img.height() >= 360);
        remove_file(&path).unwrap();
    }
}
