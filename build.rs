// 免安装部署 Windows App SDK runtime（ADR-0012：开发期 self-contained）
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    windows_reactor_setup::as_self_contained();
}
