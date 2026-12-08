//! CPUI 应用：常驻后台，首帧打开桌面覆盖窗口。

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use cpui::{App, AppControl, Ui, Window};

use crate::cover;

pub struct DesktopApp {
    started: bool,
    stop: Arc<AtomicBool>,
}

impl DesktopApp {
    pub fn new() -> Self {
        Self {
            started: false,
            stop: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl Default for DesktopApp {
    fn default() -> Self {
        Self::new()
    }
}

impl App for DesktopApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        // M1 验证用高对比色块，确认透明窗口确实由 CPUI 光栅化。
        ui.canvas(160, 60).paint(|painter| {
            let (width, height) = painter.size();
            painter.rect(
                cpui::Rect::new(0.0, 0.0, width, height),
                cpui::Color::hex(0x16a34a),
            );
        });
    }

    fn update(&mut self, app: &mut AppControl<'_>) {
        let just_opened = !self.started;
        if just_opened {
            self.started = true;
            app.open_window(Window::MAIN, cover::options());
            let stop = Arc::clone(&self.stop);
            std::thread::spawn(move || cover::attach_and_watch(stop));
        }
        // 首帧的 windows() 还是打开前的快照，不能据此退出。
        if !just_opened && app.windows().is_empty() {
            app.quit();
        }
    }
}

impl Drop for DesktopApp {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
    }
}
