// 免安装部署 Windows App SDK runtime（ADR-0012：开发期 self-contained）
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    // 抑制 erika/soundtouch 静态库链接时的 LNK4217（locally defined symbol
    // imported）——第三方依赖内部符号导入方式所致，与客户端代码无关。
    println!("cargo:rustc-link-arg=/ignore:4217");
    windows_reactor_setup::as_self_contained();
}
