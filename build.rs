//! 把 ListDesk 的图标与版本信息嵌入 Windows 可执行文件。

fn main() {
    println!("cargo:rerun-if-changed=assets/icon/listdesk.rc");
    println!("cargo:rerun-if-changed=assets/icon/listdesk.ico");

    embed_resource::compile("assets/icon/listdesk.rc", embed_resource::NONE)
        .manifest_optional()
        .expect("embed ListDesk icon and version info");
}
