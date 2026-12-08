//! CPUI 应用：常驻后台，首帧打开桌面覆盖窗口，绘制并转发桌面交互。

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use cpui::{
    App, AppControl, Bitmap, Color, Font, Frame, Key, KeyCode, Rect, Sizing, TextDirection, Ui,
    Waker, Window,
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
/// 剪切中的图标整体降透明度，视觉上与资源管理器一致。
fn dim_rgba(rgba: &[u8]) -> Vec<u8> {
    let mut pixels = rgba.to_vec();
    for pixel in pixels.chunks_exact_mut(4) {
        pixel[3] = (u16::from(pixel[3]) * 45 / 100) as u8;
    }
    pixels
}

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

/// 字符下标转字节下标；越界时取字符串末尾。
fn byte_at(text: &str, index: usize) -> usize {
    text.char_indices()
        .nth(index)
        .map_or(text.len(), |(byte, _)| byte)
}

fn char_slice(text: &str, from: usize, to: usize) -> &str {
    &text[byte_at(text, from)..byte_at(text, to)]
}

/// 重命名时默认选中的长度：文件夹选整个名字，文件只选最后一个扩展名之前的主名。
fn rename_base_len(name: &str, is_dir: bool) -> usize {
    let total = name.chars().count();
    if is_dir {
        return total;
    }
    match name.rfind('.') {
        Some(byte) if byte > 0 && byte + 1 < name.len() => name[..byte].chars().count(),
        _ => total,
    }
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn word_left(name: &str, caret: usize) -> usize {
    let chars: Vec<char> = name.chars().collect();
    let mut index = caret.min(chars.len());
    while index > 0 && !is_word_char(chars[index - 1]) {
        index -= 1;
    }
    while index > 0 && is_word_char(chars[index - 1]) {
        index -= 1;
    }
    index
}

fn word_right(name: &str, caret: usize) -> usize {
    let chars: Vec<char> = name.chars().collect();
    let mut index = caret.min(chars.len());
    while index < chars.len() && !is_word_char(chars[index]) {
        index += 1;
    }
    while index < chars.len() && is_word_char(chars[index]) {
        index += 1;
    }
    index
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
    pending_keys: Vec<(Key, bool)>,
    pending_text: String,
    pending_drops: Vec<PathBuf>,
    pending_paste: bool,
    preedit: String,
    rename_caret: usize,
    rename_anchor: usize,
    rename_dragging: bool,
    rename_epoch: Instant,
    rename_hit: Option<(Rect, Vec<f32>)>,
    pending_rename_press: Option<(f32, f32)>,
    pending_rename_move: Option<(f32, f32)>,
    pending_rename_release: bool,
    rename_last_press: Option<(f32, f32, Instant)>,
    rename_blink: Arc<std::sync::atomic::AtomicU64>,
    cut_path: Option<PathBuf>,
    last_delete: Option<PathBuf>,
    redo_delete: Option<PathBuf>,
    pending_refresh: bool,
    pending_shift_delete: bool,
    pending_properties: bool,
    pending_copy_path: Option<bool>,
    pending_icon_size: Option<crate::settings::IconSize>,
    pending_menu: Option<(PathBuf, bool)>,
    pending_menu_pos: Option<(f32, f32)>,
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
            rename_caret: 0,
            rename_anchor: 0,
            rename_dragging: false,
            rename_epoch: Instant::now(),
            rename_hit: None,
            pending_rename_press: None,
            pending_rename_move: None,
            pending_rename_release: false,
            rename_last_press: None,
            rename_blink: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            cut_path: None,
            last_delete: None,
            redo_delete: None,
            pending_refresh: false,
            pending_shift_delete: false,
            pending_properties: false,
            pending_copy_path: None,
            pending_icon_size: None,
            pending_menu: None,
            pending_menu_pos: None,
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
        let tier = self.settings.icon_size;
        let font = tier.font_px();
        let (tiles, _) = layout::list_layout(
            &names,
            self.window_size,
            tier.icon_px() as f32,
            tier.row_height(),
            tier.row_gap(),
            8.0,
            16.0,
            110.0,
            |name| {
                name.chars()
                    .map(|c| if c.is_ascii() { font * 0.6 } else { font })
                    .sum()
            },
        );
        self.tiles = tiles;
    }

    fn refresh(&mut self) {
        self.items = shell_items::load(self.settings.icon_size.icon_px());
        self.selected = None;
        self.renaming = None;
        self.rename_dragging = false;
        self.rename_last_press = None;
        self.stop_blink();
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
            let caret = rename_base_len(&item.name, item.is_dir);
            self.renaming = Some((index, item.name.clone()));
            // 与资源管理器一致：文件先选中主名（不含扩展名和点），文件夹选中整个名字。
            self.rename_anchor = 0;
            self.rename_caret = caret;
            self.rename_dragging = false;
            self.rename_last_press = None;
            self.rename_epoch = Instant::now();
            self.start_blink();
        }
    }

    fn commit_rename(&mut self) {
        self.stop_blink();
        self.rename_dragging = false;
        self.rename_last_press = None;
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
                Err(error) => {
                    action_log(&format!("rename_fail name={} error={error}", name.trim()))
                }
            }
        }
        self.refresh();
    }

    /// 光标每 530ms 闪一次；重命名期间由后台线程按需唤醒重绘。
    fn start_blink(&mut self) {
        let Some(waker) = self.waker.clone() else {
            return;
        };
        let generation = self
            .rename_blink
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel)
            + 1;
        let blink = Arc::clone(&self.rename_blink);
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(std::time::Duration::from_millis(90));
                if blink.load(std::sync::atomic::Ordering::Acquire) != generation {
                    return;
                }
                waker.wake();
            }
        });
    }

    fn stop_blink(&mut self) {
        self.rename_blink
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }

    fn rename_selection(&self) -> (usize, usize) {
        (
            self.rename_caret.min(self.rename_anchor),
            self.rename_caret.max(self.rename_anchor),
        )
    }

    fn rename_replace(&mut self, name: &mut String, text: &str) {
        let (start, end) = self.rename_selection();
        let start_byte = byte_at(name, start);
        let end_byte = byte_at(name, end);
        name.replace_range(start_byte..end_byte, text);
        let caret = start + text.chars().count();
        self.rename_caret = caret;
        self.rename_anchor = caret;
        self.rename_epoch = Instant::now();
    }

    fn rename_delete(&mut self, name: &mut String, forward: bool) {
        let (mut start, mut end) = self.rename_selection();
        if start == end {
            if forward {
                end = (start + 1).min(name.chars().count());
            } else if start > 0 {
                start -= 1;
            }
        }
        if start == end {
            return;
        }
        let start_byte = byte_at(name, start);
        let end_byte = byte_at(name, end);
        name.replace_range(start_byte..end_byte, "");
        self.rename_caret = start;
        self.rename_anchor = start;
        self.rename_epoch = Instant::now();
    }

    fn rename_move(&mut self, name: &str, key: Key, shift: bool) {
        let len = name.chars().count();
        let (selection_start, selection_end) = self.rename_selection();
        let has_selection = selection_start != selection_end;
        let mut caret = self.rename_caret.min(len);
        match key {
            Key::Left => {
                caret = if has_selection && !shift {
                    selection_start
                } else {
                    caret.saturating_sub(1)
                };
            }
            Key::Right => {
                caret = if has_selection && !shift {
                    selection_end
                } else {
                    (caret + 1).min(len)
                };
            }
            Key::WordLeft => caret = word_left(name, caret),
            Key::WordRight => caret = word_right(name, caret),
            Key::Home => caret = 0,
            Key::End => caret = len,
            _ => {}
        }
        self.rename_caret = caret;
        if !shift {
            self.rename_anchor = caret;
        }
        self.rename_epoch = Instant::now();
    }

    /// 把横坐标映射到最近的字符边界；拖选时允许越出输入框，按两端收敛。
    fn rename_index_at(&self, x: f32) -> Option<usize> {
        let (_, name) = self.renaming.as_ref()?;
        let (box_rect, offsets) = self.rename_hit.as_ref()?;
        if offsets.len() != name.chars().count() + 1 {
            return None;
        }
        let right = *offsets.last()?;
        let relative = (x - (box_rect.x + 3.0)).clamp(0.0, right);
        let mut best = 0;
        let mut best_distance = f32::MAX;
        for (index, offset) in offsets.iter().enumerate() {
            let distance = (offset - relative).abs();
            if distance < best_distance {
                best_distance = distance;
                best = index;
            }
        }
        Some(best)
    }

    /// 点在重命名框内时按真实字形位置定位光标，不提交也不重新选中图标。
    fn rename_caret_at(&self, point: (f32, f32)) -> Option<usize> {
        let (box_rect, _) = self.rename_hit.as_ref()?;
        if point.0 < box_rect.x
            || point.0 > box_rect.x + box_rect.w
            || point.1 < box_rect.y
            || point.1 > box_rect.y + box_rect.h
        {
            return None;
        }
        self.rename_index_at(point.0)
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

    fn copy_selected(&mut self, cut: bool) {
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
        let path = item.path.clone();
        let written = clipboard::set_files(std::slice::from_ref(&path), mode);
        action_log(&format!(
            "clipboard_set cut={cut} written={written} path={}",
            path.display()
        ));
        if written {
            self.cut_path = cut.then_some(path);
        }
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
                if remove {
                    self.cut_path = None;
                }
                self.refresh();
            }
            Err(error) => action_log(&format!("paste_fail error={error}")),
        }
    }

    fn rows_per_column(&self) -> usize {
        let Some(first) = self.tiles.first() else {
            return 1;
        };
        self.tiles
            .iter()
            .take_while(|tile| tile.index == 0 || tile.x == first.x)
            .count()
            .max(1)
    }

    fn delete_selected(&mut self, permanent: bool) {
        let Some(index) = self.selected else {
            return;
        };
        let Some(item) = self.items.get(index) else {
            return;
        };
        if item.path.to_string_lossy().starts_with("::") {
            return;
        }
        let path = item.path.clone();
        if permanent {
            let hwnd = cover::find_cover_window().unwrap_or(std::ptr::null_mut());
            // SAFETY: owner 是本进程窗口，文案是静态 UTF-16。
            let answer = unsafe {
                windows::Win32::UI::WindowsAndMessaging::MessageBoxW(
                    Some(windows::Win32::Foundation::HWND(hwnd)),
                    windows::core::w!("确定永久删除选中项吗？此操作不可撤销。"),
                    windows::core::w!("永久删除"),
                    windows::Win32::UI::WindowsAndMessaging::MB_YESNO
                        | windows::Win32::UI::WindowsAndMessaging::MB_ICONWARNING,
                )
            };
            if answer != windows::Win32::UI::WindowsAndMessaging::IDYES {
                return;
            }
            match shell_items::delete_permanently(&path) {
                Ok(()) => {
                    action_log(&format!("delete_permanent_ok path={}", path.display()));
                    self.last_delete = None;
                    self.redo_delete = None;
                }
                Err(error) => {
                    action_log(&format!("delete_permanent_fail error={error}"));
                }
            }
        } else if shell_items::move_to_recycle_bin(&path) {
            action_log(&format!("delete_recycle_ok path={}", path.display()));
            self.last_delete = Some(path);
            self.redo_delete = None;
        }
        self.refresh();
    }

    fn undo_delete(&mut self) {
        let Some(path) = self.last_delete.clone() else {
            return;
        };
        match shell_items::restore_deleted(&path) {
            Ok(true) => {
                action_log(&format!("undo_delete_ok path={}", path.display()));
                self.last_delete = None;
                self.redo_delete = Some(path);
            }
            Ok(false) => action_log(&format!("undo_delete_missing path={}", path.display())),
            Err(error) => action_log(&format!("undo_delete_fail error={error}")),
        }
        self.refresh();
    }

    fn redo_delete(&mut self) {
        let Some(path) = self.redo_delete.clone() else {
            return;
        };
        if !path.exists() {
            action_log(&format!("redo_delete_missing path={}", path.display()));
            self.redo_delete = None;
            return;
        }
        if shell_items::move_to_recycle_bin(&path) {
            action_log(&format!("redo_delete_ok path={}", path.display()));
            self.last_delete = Some(path);
            self.redo_delete = None;
            self.refresh();
        }
    }

    fn copy_selected_path(&mut self, quoted: bool) {
        let Some(index) = self.selected else {
            return;
        };
        let Some(item) = self.items.get(index) else {
            return;
        };
        let path = item.path.display().to_string();
        let text = if quoted {
            format!("\"{path}\"")
        } else {
            path
        };
        if clipboard::set_text(&text) {
            action_log(&format!("copy_path_ok quoted={quoted}"));
        }
    }

    fn apply_icon_size(&mut self, size: crate::settings::IconSize) {
        if self.settings.icon_size == size {
            return;
        }
        self.settings.icon_size = size;
        action_log(&format!("icon_size_set size={size:?}"));
        if let Err(error) = self.settings.save() {
            action_log(&format!("settings_save_fail error={error}"));
        }
        self.refresh();
    }

    fn open_keyboard_menu(&mut self) {
        if let Some(index) = self.selected {
            if let Some(item) = self.items.get(index) {
                let position = self
                    .tiles
                    .iter()
                    .find(|tile| tile.index == index)
                    .map(|tile| (tile.x + 8.0, tile.y + tile.height));
                self.pending_menu = Some((item.path.clone(), false));
                self.pending_menu_pos = position;
                return;
            }
        }
        if let Some(dir) = shell_items::desktop_dir() {
            self.pending_menu = Some((dir, true));
            self.pending_menu_pos = None;
        }
    }

    fn show_pending_menu(&mut self) {
        let Some((path, background)) = self.pending_menu.take() else {
            return;
        };
        let position = self.pending_menu_pos.take();
        let hwnd = cover::find_cover_window().unwrap_or(std::ptr::null_mut());
        let action = ctxmenu::show(
            &path,
            background,
            windows::Win32::Foundation::HWND(hwnd),
            self.settings.write,
            self.settings.icon_size,
            self.last_delete.is_some(),
            self.redo_delete.is_some(),
            position,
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
            Action::NewFolder => {
                if self.settings.write {
                    match shell_items::new_folder() {
                        Ok(path) => action_log(&format!("new_folder_ok path={}", path.display())),
                        Err(error) => {
                            action_log(&format!("new_folder_fail error={error}"));
                        }
                    }
                    self.refresh();
                }
            }
            Action::NewDocument(kind) => {
                if self.settings.write {
                    match shell_items::create_document(kind) {
                        Ok(path) => action_log(&format!("new_doc_ok path={}", path.display())),
                        Err(error) => {
                            action_log(&format!("new_doc_fail error={error}"));
                        }
                    }
                    self.refresh();
                }
            }
            Action::Deleted(path) => {
                self.last_delete = Some(path);
                self.redo_delete = None;
                self.refresh();
            }
            Action::UndoDelete => self.undo_delete(),
            Action::RedoDelete => self.redo_delete(),
            Action::SetIconSize(size) => self.apply_icon_size(size),
            Action::None => {}
        }
    }

    fn process_input(&mut self) {
        if self.renaming.is_none() && std::mem::take(&mut self.pending_paste) {
            self.paste();
        }
        if let Some(point) = self.pending_rename_press.take()
            && let Some(caret) = self.rename_caret_at(point)
        {
            let now = Instant::now();
            let double = self.rename_last_press.is_some_and(|(x, y, at)| {
                now.duration_since(at) < DOUBLE_CLICK
                    && (point.0 - x).abs() <= 4.0
                    && (point.1 - y).abs() <= 4.0
            });
            if double {
                // 双击重命名框：选中整个主名，不含扩展名和点。
                if let Some((index, name)) = self.renaming.clone() {
                    let is_dir = self.items.get(index).is_some_and(|item| item.is_dir);
                    self.rename_anchor = 0;
                    self.rename_caret = rename_base_len(&name, is_dir);
                }
                self.rename_dragging = false;
                self.rename_last_press = None;
            } else {
                // 记下起点，随后按住拖动即可选择多个字符。
                self.rename_anchor = caret;
                self.rename_caret = caret;
                self.rename_dragging = true;
                self.rename_last_press = Some((point.0, point.1, now));
            }
            self.rename_epoch = Instant::now();
            self.want_focus = true;
            self.last_click = None;
        }
        if self.rename_dragging {
            if let Some(point) = self.pending_rename_move.take()
                && let Some(caret) = self.rename_index_at(point.0)
            {
                self.rename_caret = caret;
                self.rename_epoch = Instant::now();
            }
            if self.pending_rename_release {
                self.rename_dragging = false;
            }
        } else {
            self.pending_rename_move = None;
        }
        self.pending_rename_release = false;
        if let Some(point) = self.pending_click.take() {
            if let Some(caret) = self.rename_caret_at(point) {
                // 点在重命名框中：像原生输入框一样定位光标，不提交也不重选图标。
                self.rename_caret = caret;
                self.rename_anchor = caret;
                self.rename_epoch = Instant::now();
                self.want_focus = true;
                self.last_click = None;
            } else {
                let was_renaming = self.renaming.is_some();
                if was_renaming {
                    self.commit_rename();
                }
                let hit = layout::hit_test(&self.tiles, point);
                let was_selected = hit.is_some() && self.selected == hit;
                self.selected = hit;
                // 点在图标上要让桌面拿到键盘，F2 / 方向键才可用。
                self.want_focus |= hit.is_some();
                let now = Instant::now();
                let double = hit.is_some()
                    && self.last_click.is_some_and(|(index, at)| {
                        Some(index) == hit && now.duration_since(at) < DOUBLE_CLICK
                    });
                if double {
                    self.open_selected();
                    self.last_click = None;
                } else {
                    // 已选中项上再单击一次（慢双击）进入重命名。
                    if was_selected && !was_renaming {
                        self.start_rename();
                    }
                    self.last_click = hit.map(|index| (index, now));
                }
            }
        }

        if let Some(point) = self.pending_right_click.take() {
            if self.renaming.is_some() {
                self.commit_rename();
            }
            let hit = layout::hit_test(&self.tiles, point);
            self.selected = hit;
            let Some(dir) = shell_items::desktop_dir() else {
                return;
            };
            let (path, background) = match hit.and_then(|index| self.items.get(index)) {
                Some(item) => (item.path.clone(), false),
                None => (dir, true),
            };
            // 延后一帧显示菜单，让新选中项的底色先画出来。
            self.pending_menu = Some((path, background));
        }

        let keys = std::mem::take(&mut self.pending_keys);
        let text = std::mem::take(&mut self.pending_text);
        if let Some((index, mut name)) = self.renaming.take() {
            if !text.is_empty() {
                self.rename_replace(&mut name, &text);
            }
            let mut keep = true;
            let mut commit = false;
            for (key, shift) in keys {
                match key {
                    Key::Escape => {
                        keep = false;
                        self.rename_dragging = false;
                        self.rename_last_press = None;
                        self.stop_blink();
                        break;
                    }
                    Key::Enter => {
                        keep = false;
                        commit = true;
                        break;
                    }
                    Key::Backspace => self.rename_delete(&mut name, false),
                    Key::Delete => self.rename_delete(&mut name, true),
                    Key::Left
                    | Key::Right
                    | Key::WordLeft
                    | Key::WordRight
                    | Key::Home
                    | Key::End => {
                        self.rename_move(&name, key, shift);
                    }
                    Key::SelectAll => {
                        self.rename_anchor = 0;
                        self.rename_caret = name.chars().count();
                        self.rename_epoch = Instant::now();
                    }
                    _ => {}
                }
            }
            if commit {
                self.renaming = Some((index, name));
                self.commit_rename();
            } else if keep {
                self.renaming = Some((index, name));
            }
            return;
        }
        if std::mem::take(&mut self.pending_shift_delete) {
            self.delete_selected(true);
            return;
        }
        if std::mem::take(&mut self.pending_properties) {
            self.show_properties();
            return;
        }
        if let Some(quoted) = self.pending_copy_path.take() {
            self.copy_selected_path(quoted);
            return;
        }
        if let Some(size) = self.pending_icon_size.take() {
            self.apply_icon_size(size);
        }
        if std::mem::take(&mut self.pending_refresh) {
            self.refresh();
        }
        for (key, shift) in keys {
            match key {
                Key::Left | Key::Right | Key::Up | Key::Down => {
                    let move_key = match key {
                        Key::Left => Move::Left,
                        Key::Right => Move::Right,
                        Key::Up => Move::Up,
                        _ => Move::Down,
                    };
                    let current = self.selected.unwrap_or(0);
                    self.selected = Some(layout::move_index(
                        current,
                        self.rows_per_column(),
                        self.items.len(),
                        move_key,
                    ));
                }
                Key::Home => {
                    if !self.items.is_empty() {
                        self.selected = Some(0);
                    }
                }
                Key::End => {
                    if !self.items.is_empty() {
                        self.selected = Some(self.items.len() - 1);
                    }
                }
                Key::PageUp => {
                    let rows = self.rows_per_column();
                    let current = self.selected.unwrap_or(0);
                    self.selected = Some(current.saturating_sub(rows));
                }
                Key::PageDown => {
                    if !self.items.is_empty() {
                        let rows = self.rows_per_column();
                        let current = self.selected.unwrap_or(0);
                        self.selected = Some((current + rows).min(self.items.len() - 1));
                    }
                }
                Key::Delete => self.delete_selected(false),
                Key::Undo => self.undo_delete(),
                Key::Redo => self.redo_delete(),
                Key::F10 if shift => self.open_keyboard_menu(),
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

    fn show_properties(&self) {
        let Some(index) = self.selected else {
            return;
        };
        let Some(item) = self.items.get(index) else {
            return;
        };
        let hwnd = cover::find_cover_window().unwrap_or(std::ptr::null_mut());
        shell_items::properties(&item.path, hwnd);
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
                if self.rename_caret_at(pointer).is_some() {
                    // 按在重命名框里：交给 process_input 开始拖选。
                    self.pending_rename_press = Some(pointer);
                } else {
                    self.pending_click = Some(pointer);
                }
            }
        }
        if input.down
            && let Some(pointer) = ui.pointer().or_else(cover::cursor_position)
        {
            self.pending_rename_move = Some(pointer);
        }
        if input.released {
            self.pending_rename_release = true;
        }
        if input.secondary {
            let pointer = ui.pointer().or_else(cover::cursor_position);
            if let Some(pointer) = pointer {
                self.pending_right_click = Some(pointer);
            }
        }
        self.pending_keys
            .extend(input.keys.iter().map(|key| (*key, input.shift)));
        for shortcut in &input.shortcuts {
            let mods = shortcut.mods;
            match shortcut.key {
                KeyCode::Named(Key::Delete) if mods.shift && !mods.ctrl => {
                    self.pending_shift_delete = true;
                }
                KeyCode::Named(Key::Enter) if mods.alt && !mods.ctrl => {
                    self.pending_properties = true;
                }
                KeyCode::Char('r') if mods.ctrl && !mods.alt => {
                    self.pending_refresh = true;
                }
                KeyCode::Char('c') if mods.ctrl && mods.shift && !mods.alt => {
                    self.pending_copy_path = Some(false);
                }
                KeyCode::Char('c') if mods.ctrl && mods.alt && !mods.shift => {
                    self.pending_copy_path = Some(true);
                }
                KeyCode::Char(c) if mods.ctrl && mods.shift => match c {
                    '2' | '@' => {
                        self.pending_icon_size = Some(crate::settings::IconSize::Large);
                    }
                    '3' | '#' => {
                        self.pending_icon_size = Some(crate::settings::IconSize::Medium);
                    }
                    '4' | '$' => {
                        self.pending_icon_size = Some(crate::settings::IconSize::Small);
                    }
                    _ => {}
                },
                _ => {}
            }
        }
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
                || self.pending_rename_press.is_some()
                || self.pending_rename_move.is_some()
                || self.pending_rename_release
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
            if let Some((index, name)) = &self.renaming
                && let Some(tile) = self.tiles.iter().find(|tile| tile.index == *index)
            {
                let caret = self.rename_caret.min(name.chars().count());
                let offset = self
                    .rename_hit
                    .as_ref()
                    .and_then(|(_, offsets)| offsets.get(caret).copied())
                    .unwrap_or(caret as f32 * 8.0);
                let box_height = (self.settings.icon_size.font_px() + 9.0).max(20.0);
                let (box_x, box_y) = self
                    .rename_hit
                    .as_ref()
                    .map(|(rect, _)| (rect.x, rect.y))
                    .unwrap_or((
                        tile.x + self.settings.icon_size.icon_px() as f32 + 6.0,
                        tile.y + (tile.height - box_height) / 2.0,
                    ));
                ui.set_ime_caret(
                    &area,
                    Rect::new(
                        box_x + 3.0 + offset,
                        box_y + 3.0,
                        1.0,
                        box_height - 6.0,
                    ),
                );
            }
        });
        if self.pending_menu.is_some()
            && let Some(waker) = &self.waker
        {
            // 本帧先把新选中项画出来，下一帧再弹菜单。
            waker.wake();
        }
    }

    fn paint(&mut self, tag: u32, frame: &mut Frame<'_>, rect: Rect) {
        if tag != RENAME_TAG {
            return;
        }
        let clip = rect;
        let tier = self.settings.icon_size;
        let font = Font::ui(tier.font_px());
        let icon_px = tier.icon_px() as f32;
        let metrics = frame.metrics(font);
        self.rename_hit = None;
        for (tile, item) in self.tiles.iter().zip(self.items.iter()) {
            if self.selected == Some(tile.index) {
                frame.rounded(
                    Rect::new(tile.x, tile.y, tile.width, tile.height),
                    3.0,
                    Color::hex(0x2563eb).alpha(0.35),
                );
            }
            let cut = self.cut_path.as_ref() == Some(&item.path);
            if let Some((width, height, rgba)) = &item.icon {
                let icon_x = tile.x + 2.0;
                let icon_y = tile.y + (tile.height - *height as f32) / 2.0;
                if cut {
                    let dimmed = dim_rgba(rgba);
                    frame.pixels((icon_x, icon_y), *width, *height, &dimmed, clip);
                } else {
                    frame.pixels((icon_x, icon_y), *width, *height, rgba, clip);
                }
            }
            let text_x = tile.x + icon_px + 6.0;
            let baseline =
                tile.y + (tile.height - (metrics.ascent + metrics.descent)) / 2.0 + metrics.ascent;
            let ink = if item.is_dir {
                Color::hex(0xdbeafe)
            } else {
                Color::hex(0xffffff)
            };
            let ink = if cut { ink.alpha(0.4) } else { ink };
            // 浅色壁纸上也要看得清：四周加一圈深色描边，再画主文字。
            let shadow = if cut {
                Color::hex(0x000000).alpha(0.3)
            } else {
                Color::hex(0x000000).alpha(0.85)
            };
            for (dx, dy) in [(-1.0, 0.0), (1.0, 0.0), (0.0, -1.0), (0.0, 1.0), (1.0, 1.0)] {
                frame.text(font, (text_x + dx, baseline + dy), &item.name, shadow, clip);
            }
            frame.text(font, (text_x, baseline), &item.name, ink, clip);
            if self
                .renaming
                .as_ref()
                .is_some_and(|(index, _)| *index == tile.index)
            {
                let name = &self.renaming.as_ref().unwrap().1;
                let name_len = name.chars().count();
                let caret = self.rename_caret.min(name_len);
                let selection = self.rename_selection();
                let (selected_from, selected_to) =
                    (selection.0.min(name_len), selection.1.min(name_len));
                let text_start = text_x + 3.0;
                // 用真实字形位置定位选区、光标与点击命中，和原生输入框一致。
                let mut offsets = Vec::with_capacity(name_len + 1);
                for index in 0..=name_len {
                    let byte = byte_at(name, index);
                    offsets.push(frame.caret_x(font, name, TextDirection::Ltr, byte));
                }
                let name_width = offsets[name_len];
                let preedit_width = if self.preedit.is_empty() {
                    0.0
                } else {
                    frame.measure(font, &self.preedit)
                };
                let box_width = (3.0 + name_width + preedit_width + 15.0).max(72.0);
                let box_height = (tier.font_px() + 9.0).max(20.0);
                let box_y = tile.y + (tile.height - box_height) / 2.0;
                frame.rect(
                    Rect::new(text_x, box_y, box_width, box_height),
                    Color::hex(0xffffff),
                );
                let border = Color::hex(0x2563eb);
                frame.rect(Rect::new(text_x, box_y, box_width, 1.0), border);
                frame.rect(
                    Rect::new(text_x, box_y + box_height - 1.0, box_width, 1.0),
                    border,
                );
                frame.rect(Rect::new(text_x, box_y, 1.0, box_height), border);
                frame.rect(
                    Rect::new(text_x + box_width - 1.0, box_y, 1.0, box_height),
                    border,
                );
                // 与资源管理器一致：选中段蓝底白字。IME 组合文字插在光标处，
                // 光标之后的文字整体右移。
                let shift = if selected_from >= caret {
                    preedit_width
                } else {
                    0.0
                };
                if selected_from < selected_to {
                    frame.rect(
                        Rect::new(
                            text_start + offsets[selected_from] + shift,
                            box_y + 2.0,
                            offsets[selected_to] - offsets[selected_from],
                            box_height - 4.0,
                        ),
                        border,
                    );
                }
                let draw_segment = |frame: &mut Frame<'_>, from: usize, to: usize, x: f32| {
                    if from >= to {
                        return;
                    }
                    frame.text(
                        font,
                        (x, baseline),
                        char_slice(name, from, to),
                        Color::hex(0x000000),
                        clip,
                    );
                    let white_from = from.max(selected_from);
                    let white_to = to.min(selected_to);
                    if white_from < white_to {
                        frame.text(
                            font,
                            (x + offsets[white_from] - offsets[from], baseline),
                            char_slice(name, white_from, white_to),
                            Color::hex(0xffffff),
                            clip,
                        );
                    }
                };
                draw_segment(frame, 0, caret, text_start);
                let preedit_x = text_start + offsets[caret];
                if preedit_width > 0.0 {
                    frame.text(
                        font,
                        (preedit_x, baseline),
                        &self.preedit,
                        Color::hex(0x1d4ed8),
                        clip,
                    );
                    frame.rect(
                        Rect::new(preedit_x, baseline + metrics.descent, preedit_width, 1.0),
                        Color::hex(0x1d4ed8),
                    );
                }
                draw_segment(frame, caret, name_len, preedit_x + preedit_width);
                // 光标与原生一致：1 物理像素竖线，约 530ms 闪一次，操作后立即显示。
                if self.rename_epoch.elapsed().as_millis() / 530 % 2 == 0 {
                    let scale = frame.scale();
                    let caret_left = ((preedit_x + preedit_width) * scale).round() / scale;
                    frame.rect(
                        Rect::new(caret_left, box_y + 3.0, 1.0 / scale, box_height - 6.0),
                        Color::hex(0x111827),
                    );
                }
                self.rename_hit = Some((Rect::new(text_x, box_y, box_width, box_height), offsets));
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
            // 菜单延后到下一帧，右键时新选中项的底色已经显示出来。
            self.show_pending_menu();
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

#[cfg(test)]
mod tests {
    use super::*;
    use cpui::{Context, Offscreen, Theme};

    fn app() -> DesktopApp {
        let mut app = DesktopApp::new(Settings {
            takeover: false,
            write: true,
            icon_size: crate::settings::IconSize::Large,
        });
        app.window_size = (420.0, 300.0);
        app.items = vec![
            ShellItem {
                name: "test.txt".into(),
                path: PathBuf::from("test.txt"),
                is_dir: false,
                icon: None,
            },
            ShellItem {
                name: "folder.name".into(),
                path: PathBuf::from("folder.name"),
                is_dir: true,
                icon: None,
            },
        ];
        app.relayout();
        app
    }

    fn pixel(target: &Offscreen, x: f32, y: f32) -> u32 {
        let snapshot = target.snapshot();
        snapshot.pixels[y as usize * snapshot.width as usize + x as usize] & 0x00ff_ffff
    }

    /// 光标是 1px 黑线，位置可能落在两个像素之间；在附近找暗色像素。
    fn dark_near(target: &Offscreen, x: f32, y: f32) -> bool {
        (-2..=2).any(|dx| {
            let value = pixel(target, x + dx as f32, y);
            (value >> 16) & 0xff < 0x40 && (value >> 8) & 0xff < 0x40 && value & 0xff < 0x40
        })
    }

    fn dark_in_column(target: &Offscreen, x: f32, y0: f32, y1: f32) -> bool {
        (y0 as usize..y1 as usize).any(|y| dark_near(target, x, y as f32))
    }

    fn dark_count_column(target: &Offscreen, x: f32, y0: f32, y1: f32) -> usize {
        (y0 as usize..y1 as usize)
            .filter(|&y| dark_near(target, x, y as f32))
            .count()
    }

    fn count_color(target: &Offscreen, x0: f32, x1: f32, y0: f32, y1: f32, color: u32) -> usize {
        let mut count = 0;
        for y in y0 as usize..y1 as usize {
            for x in x0 as usize..x1 as usize {
                if pixel(target, x as f32, y as f32) == color {
                    count += 1;
                }
            }
        }
        count
    }

    #[test]
    fn rename_starts_with_the_base_name_selected() {
        let mut app = app();
        app.selected = Some(0);
        app.start_rename();
        assert_eq!(app.rename_selection(), (0, 4));
        assert_eq!(app.renaming.as_ref().unwrap().1, "test.txt");

        let (_, mut name) = app.renaming.take().unwrap();
        app.rename_replace(&mut name, "new");
        assert_eq!(name, "new.txt");
        assert_eq!(app.rename_selection(), (3, 3));

        // 文件夹没有扩展名，整个名字默认选中。
        app.selected = Some(1);
        app.start_rename();
        assert_eq!(app.rename_selection(), (0, "folder.name".chars().count()));
    }

    #[test]
    fn rename_edits_follow_the_caret_like_a_text_field() {
        let mut app = app();
        app.selected = Some(0);
        app.start_rename();
        let (_, mut name) = app.renaming.take().unwrap();

        app.rename_move(&name, Key::Home, false);
        assert_eq!(app.rename_selection(), (0, 0));
        app.rename_delete(&mut name, true);
        assert_eq!(name, "est.txt");
        app.rename_delete(&mut name, false);
        assert_eq!(name, "est.txt");

        app.rename_move(&name, Key::End, false);
        assert_eq!(app.rename_selection(), (7, 7));
        app.rename_delete(&mut name, false);
        assert_eq!(name, "est.tx");

        // Shift + ← 扩展选区，随后输入替换选区。
        app.rename_move(&name, Key::Left, true);
        assert_eq!(app.rename_selection(), (5, 6));
        app.rename_replace(&mut name, "X");
        assert_eq!(name, "est.tX");
        assert_eq!(app.rename_selection(), (6, 6));

        // 点击输入框内按真实字形位置定位光标。
        app.renaming = Some((0, name));
        app.rename_hit = Some((
            Rect::new(100.0, 40.0, 100.0, 20.0),
            vec![0.0, 6.0, 12.0, 18.0, 24.0, 30.0, 36.0],
        ));
        assert_eq!(app.rename_caret_at((115.8, 50.0)), Some(2));
        assert_eq!(app.rename_caret_at((300.0, 50.0)), None);
        // 拖选越出输入框时按两端收敛。
        assert_eq!(app.rename_index_at(50.0), Some(0));
        assert_eq!(app.rename_index_at(300.0), Some(6));
    }

    #[test]
    fn rename_base_name_excludes_the_dot_and_extension() {
        assert_eq!(rename_base_len("test.txt", false), 4);
        assert_eq!(rename_base_len("a.b.txt", false), 3);
        assert_eq!(rename_base_len(".gitignore", false), 10);
        assert_eq!(rename_base_len("folder.name", true), 11);
    }

    #[test]
    fn rename_draws_selection_and_blinking_caret() {
        let mut app = app();
        app.selected = Some(0);
        app.start_rename();
        app.rename_epoch = Instant::now();

        let mut target = Offscreen::new(420.0, 300.0, 1.0).unwrap();
        let mut ctx = Context::new(Theme::dark());
        ctx.frame(&mut target, &mut app);
        let (box_rect, offsets) = app.rename_hit.clone().unwrap();
        let left = box_rect.x + 3.0;
        let caret_x = left + offsets[4];
        let box_x = left + offsets[6];
        let top = box_rect.y + 2.0;
        let caret_top = box_rect.y + 3.0;
        let caret_bottom = box_rect.y + 18.0;
        assert!(
            count_color(
                &target,
                left,
                left + offsets[4],
                top,
                box_rect.y + 21.0,
                0x2563eb
            ) > 20
        );
        assert!(dark_in_column(&target, caret_x, caret_top, caret_bottom));
        assert_eq!(pixel(&target, box_x, box_rect.y + 1.5), 0xffffff);
        let caret_on = dark_count_column(&target, caret_x, caret_top, caret_bottom);

        // 半个周期后光标隐藏，选区仍在；同一列暗像素应减少。
        app.rename_epoch = Instant::now() - std::time::Duration::from_millis(600);
        target.invalidate();
        ctx.frame(&mut target, &mut app);
        let caret_off = dark_count_column(&target, caret_x, caret_top, caret_bottom);
        assert!(caret_on > caret_off);
        assert!(
            count_color(
                &target,
                left,
                left + offsets[4],
                top,
                box_rect.y + 19.0,
                0x2563eb
            ) > 20
        );
    }
}
