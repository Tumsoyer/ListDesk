//! CPUI 应用：常驻后台，首帧打开桌面覆盖窗口，绘制并转发桌面交互。

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use cpui::{
    App, AppControl, Bitmap, Color, Font, Frame, Key, KeyCode, Rect, Sizing, Ui, Waker, Window,
};

use crate::clipboard;
use crate::cover;
use crate::ctxmenu::{self, Action};
use crate::folderwatch;
use crate::layout::{self, Move};
use crate::settings::Settings;
use crate::shell_items::{self, ShellItem};
use crate::tray;
use crate::wallpaper;

const DOUBLE_CLICK: std::time::Duration = std::time::Duration::from_millis(500);
const RENAME_TAG: u32 = 1;

/// 轻量动作日志，便于在真机上定位键盘与剪贴板链路问题；只记动作，不记输入文本。
fn action_log(message: &str) {
    use std::io::Write;
    let path = std::env::temp_dir().join("cpui-desktop-actions.log");
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "{message}");
    }
}

pub struct DesktopApp {
    started: bool,
    stop: Arc<AtomicBool>,
    window_size: (f32, f32),
    items: Vec<ShellItem>,
    tiles: Vec<layout::Tile>,
    selected: Option<usize>,
    renaming: Option<(usize, String)>,
    pending_click: Option<(f32, f32)>,
    pending_right_click: Option<(f32, f32)>,
    pending_keys: Vec<Key>,
    pending_text: String,
    pending_drops: Vec<PathBuf>,
    pending_paste: bool,
    preedit: String,
    rename_select_all: bool,
    last_click: Option<(usize, Instant)>,
    settings: Settings,
    watch: Vec<folderwatch::Watch>,
    wallpaper: Option<Bitmap>,
    wallpaper_watch: Option<wallpaper::Watch>,
    quit: Arc<AtomicBool>,
    repair: Arc<AtomicBool>,
    tray_started: bool,
    waker: Option<Waker>,
    notified: bool,
    want_focus: bool,
}

impl DesktopApp {
    pub fn new(settings: Settings) -> Self {
        Self {
            started: false,
            stop: Arc::new(AtomicBool::new(false)),
            window_size: (0.0, 0.0),
            items: Vec::new(),
            tiles: Vec::new(),
            selected: None,
            renaming: None,
            pending_click: None,
            pending_right_click: None,
            pending_keys: Vec::new(),
            pending_text: String::new(),
            pending_drops: Vec::new(),
            pending_paste: false,
            preedit: String::new(),
            rename_select_all: false,
            last_click: None,
            settings,
            watch: Vec::new(),
            wallpaper: None,
            wallpaper_watch: None,
            quit: Arc::new(AtomicBool::new(false)),
            repair: Arc::new(AtomicBool::new(false)),
            tray_started: false,
            waker: None,
            notified: false,
            want_focus: false,
        }
    }

    fn relayout(&mut self) {
        let names: Vec<String> = self.items.iter().map(|item| item.name.clone()).collect();
        let (tiles, _) = layout::list_layout(
            &names,
            self.window_size,
            16.0,
            22.0,
            2.0,
            8.0,
            16.0,
            110.0,
            |name| name.chars().count() as f32 * 12.0,
        );
        self.tiles = tiles;
    }

    fn refresh(&mut self) {
        self.items = shell_items::load();
        self.selected = None;
        self.renaming = None;
        self.relayout();
    }

    fn start_rename(&mut self) {
        if !self.settings.write {
            return;
        }
        if let Some(index) = self.selected
            && let Some(item) = self.items.get(index)
        {
            action_log(&format!("rename_start index={index} name={}", item.name));
            self.renaming = Some((index, item.name.clone()));
            // 与资源管理器一致：首次输入直接替换旧名字。
            self.rename_select_all = true;
        }
    }

    fn commit_rename(&mut self) {
        self.rename_select_all = false;
        let Some((index, name)) = self.renaming.take() else {
            return;
        };
        if !self.settings.write || name.trim().is_empty() {
            action_log("rename_cancel empty_or_readonly");
            return;
        }
        if let Some(item) = self.items.get(index) {
            match shell_items::rename(item, name.trim()) {
                Ok(()) => action_log(&format!("rename_ok name={}", name.trim())),
                Err(error) => action_log(&format!("rename_fail name={} error={error}", name.trim())),
            }
        }
        self.refresh();
    }

    fn process_drops(&mut self) {
        let paths = std::mem::take(&mut self.pending_drops);
        if paths.is_empty() || !self.settings.write {
            return;
        }
        if shell_items::drop_files(&paths).is_ok() {
            self.refresh();
        }
    }

    fn copy_selected(&self, cut: bool) {
        let Some(index) = self.selected else {
            action_log("copy_skip no_selection");
            return;
        };
        let Some(item) = self.items.get(index) else {
            action_log(&format!("copy_skip index={index} out_of_range"));
            return;
        };
        if item.path.to_string_lossy().starts_with("::") {
            action_log(&format!("copy_skip virtual index={index}"));
            return;
        }
        let mode = if cut {
            clipboard::Mode::Move
        } else {
            clipboard::Mode::Copy
        };
        let written = clipboard::set_files(std::slice::from_ref(&item.path), mode);
        action_log(&format!(
            "clipboard_set cut={cut} written={written} path={}",
            item.path.display()
        ));
    }

    fn paste(&mut self) {
        if !self.settings.write {
            action_log("paste_skip readonly");
            return;
        }
        let Some(files) = clipboard::files() else {
            action_log("paste_skip empty_clipboard");
            return;
        };
        let remove = files.mode == clipboard::Mode::Move;
        action_log(&format!(
            "paste_start count={} move={remove}",
            files.paths.len()
        ));
        match shell_items::paste_files(&files.paths, remove) {
            Ok(()) => {
                action_log("paste_ok");
                self.refresh();
            }
            Err(error) => action_log(&format!("paste_fail error={error}")),
        }
    }

    fn process_input(&mut self) {
        if self.renaming.is_none() && std::mem::take(&mut self.pending_paste) {
            self.paste();
        }
        if let Some(point) = self.pending_click.take() {
            if self.renaming.is_some() {
                self.commit_rename();
            }
            let hit = layout::hit_test(&self.tiles, point);
            self.selected = hit;
            // 点在图标上要让桌面拿到键盘，F2 / 方向键才可用。
            self.want_focus |= hit.is_some();
            let now = Instant::now();
            let double = hit.is_some()
                && self.last_click.is_some_and(|(index, at)| index == hit.unwrap() && now.duration_since(at) < DOUBLE_CLICK);
            self.last_click = hit.map(|index| (index, now));
            if double {
                self.open_selected();
            }
        }

        if let Some(point) = self.pending_right_click.take() {
            let hit = layout::hit_test(&self.tiles, point);
            self.selected = hit;
            if let Some(dir) = shell_items::desktop_dir() {
                let (path, background) = match hit.and_then(|index| self.items.get(index)) {
                    Some(item) => (item.path.clone(), false),
                    None => (dir, true),
                };
                let hwnd = cover::find_cover_window().unwrap_or(std::ptr::null_mut());
                let action = ctxmenu::show(
                    &path,
                    background,
                    windows::Win32::Foundation::HWND(hwnd),
                    self.settings.write,
                );
                action_log(&format!("menu_action={action:?}"));
                match action {
                    Action::Open => self.open_selected(),
                    Action::Rename => self.start_rename(),
                    Action::Copy => self.copy_selected(false),
                    Action::Cut => self.copy_selected(true),
                    Action::Refresh => self.refresh(),
                    Action::Repair => {
                        if let Some(hwnd) = cover::find_cover_window() {
                            cover::reinsert(hwnd);
                        }
                    }
                    Action::Quit => self.quit.store(true, std::sync::atomic::Ordering::Release),
                    Action::None => {}
                }
            }
        }

        let keys = std::mem::take(&mut self.pending_keys);
        let text = std::mem::take(&mut self.pending_text);
        if let Some((_, name)) = &mut self.renaming {
            if !text.is_empty() {
                if self.rename_select_all {
                    name.clear();
                    self.rename_select_all = false;
                }
                name.push_str(&text);
            }
        }
        for key in keys {
            if let Some((_, name)) = &mut self.renaming {
                match key {
                    Key::Escape => {
                        self.renaming = None;
                        self.rename_select_all = false;
                    }
                    Key::Enter => self.commit_rename(),
                    Key::Backspace => {
                        if self.rename_select_all {
                            name.clear();
                            self.rename_select_all = false;
                        } else {
                            name.pop();
                        }
                    }
                    Key::SelectAll => {
                        name.clear();
                        self.rename_select_all = false;
                    }
                    _ => {}
                }
                continue;
            }
            match key {
                Key::Left | Key::Right | Key::Up | Key::Down => {
                    let move_key = match key {
                        Key::Left => Move::Left,
                        Key::Right => Move::Right,
                        Key::Up => Move::Up,
                        _ => Move::Down,
                    };
                    let current = self.selected.unwrap_or(0);
                    let rows = self
                        .tiles
                        .iter()
                        .take_while(|tile| tile.index == 0 || tile.x == self.tiles[0].x)
                        .count()
                        .max(1);
                    self.selected = Some(layout::move_index(current, rows, self.items.len(), move_key));
                }
                Key::Enter => self.open_selected(),
                Key::Copy => self.copy_selected(false),
                Key::Cut => self.copy_selected(true),
                Key::F2 => self.start_rename(),
                Key::F5 => self.refresh(),
                Key::Escape => self.selected = None,
                _ => {}
            }
        }
    }

    fn open_selected(&self) {
        let Some(index) = self.selected else {
            return;
        };
        let Some(item) = self.items.get(index) else {
            return;
        };
        let hwnd = cover::find_cover_window().unwrap_or(std::ptr::null_mut());
        shell_items::open(item, hwnd);
    }
}

impl App for DesktopApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        let size = ui.window_size();
        if size != self.window_size {
            self.window_size = size;
            self.relayout();
        }
        // ui() 每帧可能多遍，只有第一遍会给出输入；这里只做事件转交。
        let input = ui.input();
        if input.pressed {
            let pointer = ui.pointer().or_else(cover::cursor_position);
            if let Some(pointer) = pointer {
                self.pending_click = Some(pointer);
            }
        }
        if input.secondary {
            let pointer = ui.pointer().or_else(cover::cursor_position);
            if let Some(pointer) = pointer {
                self.pending_right_click = Some(pointer);
            }
        }
        self.pending_keys.extend(input.keys.iter().copied());
        if input.shortcuts.iter().any(|shortcut| {
            matches!(shortcut.key, KeyCode::Char('v' | 'V'))
                && (shortcut.mods.ctrl || shortcut.mods.cmd)
        }) {
            self.pending_paste = true;
        }
        if !input.dropped.is_empty() {
            self.pending_drops.extend(input.dropped.iter().cloned());
        }
        if !input.text.is_empty() {
            self.pending_text.push_str(&input.text);
        }
        self.preedit.clone_from(&input.preedit);
        if !self.notified
            && (self.pending_click.is_some()
                || self.pending_right_click.is_some()
                || !self.pending_keys.is_empty()
                || self.pending_paste
                || !self.pending_text.is_empty()
                || !self.pending_drops.is_empty())
        {
            if let Some(waker) = &self.waker {
                waker.wake();
            }
            self.notified = true;
        }
        if self.want_focus {
            ui.focus_window();
            self.want_focus = false;
        }
        ui.stack().fill().bg(Color::hex(0x000000)).children(|ui| {
            if let Some(wallpaper) = &self.wallpaper {
                ui.image(wallpaper)
                    .size(self.window_size.0, self.window_size.1);
            }
            // 声明 IME 才能收到输入法键入/候选提交的字符；也让点击列表时区域获得焦点。
            let area = ui
                .custom_area(RENAME_TAG, Sizing::FILL, Sizing::FILL)
                .ime()
                .response();
            if let Some((index, _)) = &self.renaming
                && let Some(tile) = self.tiles.iter().find(|tile| tile.index == *index)
            {
                ui.set_ime_caret(&area, Rect::new(tile.x + 22.0, tile.y + 2.0, 1.0, 16.0));
            }
        });
    }

    fn paint(&mut self, tag: u32, frame: &mut Frame<'_>, rect: Rect) {
        if tag != RENAME_TAG {
            return;
        }
        let clip = rect;
        let font = Font::ui(12.0);
        for (tile, item) in self.tiles.iter().zip(self.items.iter()) {
            if self.selected == Some(tile.index) {
                frame.rounded(
                    Rect::new(tile.x, tile.y, tile.width, tile.height),
                    3.0,
                    Color::hex(0x2563eb).alpha(0.35),
                );
            }
            if let Some((width, height, rgba)) = &item.icon {
                frame.pixels((tile.x, tile.y), *width, *height, rgba, clip);
            }
            let text_x = tile.x + 22.0;
            let baseline = tile.y + 14.0;
            let ink = if item.is_dir {
                Color::hex(0xdbeafe)
            } else {
                Color::hex(0xffffff)
            };
            frame.text(font, (text_x + 1.0, baseline + 1.0), &item.name, Color::hex(0x000000).alpha(0.8), clip);
            frame.text(font, (text_x, baseline), &item.name, ink, clip);
            if self.renaming.as_ref().is_some_and(|(index, _)| *index == tile.index) {
                let name = &self.renaming.as_ref().unwrap().1;
                let width =
                    (name.chars().count() + self.preedit.chars().count()) as f32 * 8.0 + 18.0;
                let box_width = width.max(72.0);
                let box_height = 20.0;
                frame.rect(
                    Rect::new(text_x, tile.y, box_width, box_height),
                    Color::hex(0xffffff),
                );
                let border = Color::hex(0x2563eb);
                frame.rect(Rect::new(text_x, tile.y, box_width, 1.0), border);
                frame.rect(
                    Rect::new(text_x, tile.y + box_height - 1.0, box_width, 1.0),
                    border,
                );
                frame.rect(Rect::new(text_x, tile.y, 1.0, box_height), border);
                frame.rect(
                    Rect::new(text_x + box_width - 1.0, tile.y, 1.0, box_height),
                    border,
                );
                frame.text(font, (text_x + 3.0, baseline + 2.0), name, Color::hex(0x000000), clip);
                if !self.preedit.is_empty() {
                    let preedit_x = text_x + 3.0 + name.chars().count() as f32 * 8.0;
                    let preedit_width = self.preedit.chars().count() as f32 * 8.0;
                    frame.text(
                        font,
                        (preedit_x, baseline + 2.0),
                        &self.preedit,
                        Color::hex(0x1d4ed8),
                        clip,
                    );
                    frame.rect(
                        Rect::new(preedit_x, baseline + 13.0, preedit_width, 1.0),
                        Color::hex(0x1d4ed8),
                    );
                }
            }
        }
    }

    fn update(&mut self, app: &mut AppControl<'_>) {
        if self.waker.is_none() {
            self.waker = Some(app.waker());
        }
        if !self.tray_started {
            tray::start(
                app.waker(),
                Arc::clone(&self.quit),
                Arc::clone(&self.repair),
            );
            self.tray_started = true;
        }
        if self.quit.load(std::sync::atomic::Ordering::Acquire) {
            app.quit();
            return;
        }
        if self.repair.swap(false, std::sync::atomic::Ordering::AcqRel)
            && let Some(hwnd) = cover::find_cover_window()
        {
            cover::reinsert(hwnd);
        }
        self.notified = false;
        let just_opened = !self.started && self.settings.takeover;
        if just_opened {
            self.started = true;
            app.open_window(Window::MAIN, cover::options());
            let stop = Arc::clone(&self.stop);
            std::thread::spawn(move || cover::attach_and_watch(stop));
            self.refresh();
            if let Some(waker) = &self.waker {
                self.watch = shell_items::desktop_dirs()
                    .into_iter()
                    .filter_map(|dir| {
                        folderwatch::start(&dir, waker.clone(), Arc::clone(&self.stop))
                    })
                    .collect();
                self.wallpaper = wallpaper::load();
                self.wallpaper_watch = wallpaper::watch(waker.clone(), Arc::clone(&self.stop));
            }
        } else if self.started {
            self.process_drops();
            self.process_input();
            let mut changed = false;
            for watch in &self.watch {
                changed |= watch.take_changed();
            }
            if changed {
                self.refresh();
            }
            if self
                .wallpaper_watch
                .as_ref()
                .is_some_and(wallpaper::Watch::take_changed)
            {
                self.wallpaper = wallpaper::load();
            }
            if self.quit.load(std::sync::atomic::Ordering::Acquire) {
                app.quit();
                return;
            }
        }
        if self.settings.takeover && !just_opened && app.windows().is_empty() {
            app.quit();
        }
    }
}

impl Drop for DesktopApp {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        tray::shutdown();
    }
}
