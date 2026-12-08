mod cover;
mod desktop_app;

use cpui::Options;

fn main() -> Result<(), cpui::Error> {
    cpui::run_in_background(Options::new("cpui-desktop"), desktop_app::DesktopApp::new())
}
