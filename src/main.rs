mod clipboard;
mod cover;
mod ctxmenu;
mod desktop_app;
mod folderwatch;
mod layout;
mod settings;
mod shell_items;
mod single_instance;
mod tray;
mod wallpaper;

use cpui::Options;

fn main() -> Result<(), cpui::Error> {
    if !single_instance::acquire() {
        eprintln!("cpui-desktop 已在运行");
        return Ok(());
    }
    let settings = settings::Settings::default();
    cpui::run_in_background(
        Options::new("cpui-desktop"),
        desktop_app::DesktopApp::new(settings),
    )
}
