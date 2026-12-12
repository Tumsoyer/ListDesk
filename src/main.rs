//! 常驻后台的桌面覆盖层入口。

// 发布版不弹控制台窗口；调试版保留 stderr，便于开发时看日志。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod autostart;
mod bandizip;
mod clipboard;
mod cover;
mod ctxmenu;
mod desktop_app;
mod folderwatch;
mod layout;
mod menu_owner;
// 调试用菜单实验台，只在调试构建里编译。
#[cfg(debug_assertions)]
mod menu_lab;
mod settings;
mod shell_items;
mod single_instance;
mod tray;
mod wallpaper;

use cpui::Options;

fn main() -> Result<(), cpui::Error> {
    // 调试构建可以用 --menu-lab 单独弹一个菜单，排查菜单绘制问题时不必接管桌面。
    #[cfg(debug_assertions)]
    if std::env::args().any(|arg| arg == "--menu-lab") {
        menu_lab::run();
        return Ok(());
    }
    if !single_instance::acquire() {
        eprintln!("ListDesk 已在运行");
        // 第二个副本没有托盘图标，请求运行中的实例弹气泡提示。
        tray::notify_running_instance();
        return Ok(());
    }
    let settings = settings::Settings::default();
    // 桌面枚举、Shell 图标与拖放都要求主线程已完成 OLE/STA 初始化。CPUI 要到创建窗口时
    // 才调用 OleInitialize，而首次列表加载更早，先在这里初始化，第一次枚举就是完整结果。
    // SAFETY: 主线程只初始化一次；winit 创建窗口时重复调用只会返回 S_FALSE。
    unsafe {
        windows_sys::Win32::System::Ole::OleInitialize(std::ptr::null_mut());
    }
    cpui::run_in_background(
        Options::new("ListDesk"),
        desktop_app::DesktopApp::new(settings),
    )
}
