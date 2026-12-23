//! 编译前先跑的脚本：把界面文件变成 Rust 代码，把图标塞进 exe。

fn main() {
    let config = slint_build::CompilerConfiguration::new().with_style("fluent".into());
    slint_build::compile_with_config("ui/app.slint", config).expect("app.slint 有错误");

    println!("cargo:rerun-if-changed=assets/icon.ico");
    winresource::WindowsResource::new()
        .set_icon("assets/icon.ico")
        .set("ProductName", "Modbus 桥接")
        .set("FileDescription", "Modbus 桥接")
        .compile()
        .expect("写入 exe 图标失败");
}
