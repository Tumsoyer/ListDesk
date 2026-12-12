//! CPUI 应用：常驻后台，首帧打开桌面覆盖窗口，绘制并转发桌面交互。

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use cpui::{
    App, AppControl, Bitmap, Color, Font, Frame, Key, KeyCode, Rect, Sizing, TextDirection, Ui,
    Waker, Window,
};

use crate::bandizip;
use crate::clipboard;
use crate::cover;
use crate::ctxmenu::{self, Action};
use crate::folderwatch;
use crate::layout::{self, Move};
use crate::settings::Settings;
use crate::shell_items::{self, ShellItem};
use crate::tray;
use crate::wallpaper;

const DOUBLE_CLICK: Duration = Duration::from_millis(500);
const RENAME_TAG: u32 = 1;
/// 悬停后延迟多久显示信息提示，与资源管理器接近。
const HOVER_DELAY: Duration = Duration::from_millis(450);

/// 悬停提示的共享状态：主线程在 relayout 时更新 targets，轮询线程更新命中与文本。
#[derive(Default)]
struct HoverState {
    /// 命中区域快照：(矩形, 项路径)，按 tiles 顺序。
    targets: Vec<(Rect, PathBuf)>,
    /// 当前悬停的项序号与鼠标逻辑坐标。
    hover: Option<(usize, (f32, f32))>,
    /// 已解析的信息提示文本（多行）。
    tip: Option<String>,
    /// 是否已过延迟可以显示。
    shown: bool,
    /// 重命名等编辑态暂停提示。
    paused: bool,
}

/// 空白处按住左键拖出的选框。`moved` 为假时只是候选：没动起来的按下仍按单击处理。
struct Marquee {
    anchor: (f32, f32),
    current: (f32, f32),
    /// 按 Ctrl 拖动时记住按下前的选择，命中项并入它。
    base: Vec<usize>,
    additive: bool,
    moved: bool,
}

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
    let path = std::env::temp_dir().join("listdesk-actions.log");
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "{message}");
    }
}

/// 剪贴板序号：每次复制/剪切都会递增，用来判断「刷新」后剪贴板是否已更新。
fn clipboard_sequence() -> u32 {
    // SAFETY: 只读取当前窗口站的剪贴板序号，不修改任何状态。
    unsafe { windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber() }
}

/// 序号与「刷新」时一致则粘贴失效；重新复制/剪切后序号变化，粘贴自动恢复。
fn paste_blocked(invalid: Option<u32>, current: u32) -> bool {
    invalid == Some(current)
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

/// 提示浮层位置：默认在指针右下，越界则翻到另一侧并夹在区域内。
/// 指针落在哪一项上；空快照或落在空白处返回 None。
fn hit_targets(targets: &[(Rect, PathBuf)], point: (f32, f32)) -> Option<usize> {
    targets.iter().position(|(rect, _)| {
        point.0 >= rect.x
            && point.0 < rect.x + rect.w
            && point.1 >= rect.y
            && point.1 < rect.y + rect.h
    })
}

fn tip_position(mx: f32, my: f32, width: f32, height: f32, area_w: f32, area_h: f32) -> (f32, f32) {
    let max_x = (area_w - width - 4.0).max(4.0);
    let max_y = (area_h - height - 4.0).max(4.0);
    let mut x = mx + 14.0;
    let mut y = my + 18.0;
    if x + width > area_w - 4.0 {
        x = mx - width - 14.0;
    }
    if y + height > area_h - 4.0 {
        y = my - height - 18.0;
    }
    (x.clamp(4.0, max_x), y.clamp(4.0, max_y))
}

/// 壁纸的绘制尺寸：宽度撑满整屏，高度按位图原比例换算。
///
/// 这是「以横向为准」：宽度一定等于屏幕宽，所以左右不留黑边也不需要横向压缩。
/// 高度由原比例决定——超出屏幕时上下对称裁掉，不足时垂直居中留边；两种情况都不产生形变。
/// 窗口只铺工作区，任务栏那一侧由窗口边界裁掉，绘制尺寸仍按整屏算。
fn wallpaper_draw_size(bitmap: (u32, u32), screen: (f32, f32)) -> (f32, f32) {
    let (bw, bh) = (bitmap.0 as f32, bitmap.1 as f32);
    let (sw, sh) = screen;
    if bw <= 0.0 || bh <= 0.0 || sw <= 0.0 || sh <= 0.0 {
        return (sw.max(0.0), sh.max(0.0));
    }
    // 宽度对齐屏幕，高度保持原比例；不取 min，避免退回拉伸或压扁。
    (sw, (bh * sw / bw).max(1.0))
}

/// 壁纸在窗口客户区里的绘制偏移：先按整屏居中，再把屏幕原点换算到客户区。
///
/// 窗口只铺工作区，客户区原点通常不在屏幕原点上（任务栏在左/上时偏几十像素），
/// 减掉 `origin` 之后壁纸仍按整屏坐标落位，被窗口边界裁掉多出来的部分，画面不位移。
fn wallpaper_offset(draw: (f32, f32), screen: (f32, f32), origin: (f32, f32)) -> (f32, f32) {
    (
        (screen.0 - draw.0) / 2.0 + origin.0,
        (screen.1 - draw.1) / 2.0 + origin.1,
    )
}

/// 提示浮层已显示时是否还要重绘：只有指针真的移动才跟随。
///
/// 静止不动却每轮轮询都重绘，会让整屏每 40ms 画一帧，并让整屏呈现缓冲一直常驻。
fn tip_follows(shown: bool, previous: Option<(f32, f32)>, point: (f32, f32)) -> bool {
    shown && previous.is_some_and(|previous| previous != point)
}

/// 光标闪烁的半周期，与绘制侧的相位换算保持一致。
const BLINK: Duration = Duration::from_millis(530);

/// 改名框静置多久之后停止闪烁。
///
/// 每闪一次就要整屏重绘一帧，4K 下那块约 32MB 的呈现缓冲因此一直常驻；静置够久改成常亮，
/// 帧停下来，缓冲才会被释放。
const BLINK_IDLE: Duration = Duration::from_secs(5);

/// 光标此刻是否可见：静置够久就常亮，否则按半周期翻转。
fn caret_visible(elapsed: Duration) -> bool {
    elapsed >= BLINK_IDLE || elapsed.as_millis() as u64 / BLINK.as_millis() as u64 % 2 == 0
}

/// 光标下一次翻转还要等多久；静置够久返回 `None`，表示不用再唤醒。
fn next_blink_wake(elapsed: Duration) -> Option<Duration> {
    if elapsed >= BLINK_IDLE {
        return None;
    }
    let half = BLINK.as_millis() as u64;
    let phase = elapsed.as_millis() as u64 % (half * 2);
    let wait = if phase < half { half - phase } else { half * 2 - phase };
    // 多等 1ms：睡早了会在没有翻转的时刻白画一帧。
    Some(Duration::from_millis(wait + 1))
}

/// 工作区（物理像素）在窗口客户区里的逻辑矩形。
///
/// `origin` 是客户区原点在屏幕上的物理坐标，工作区先减掉它再换算成逻辑像素；
/// 结果夹进窗口范围，窗口尺寸与工作区不一致时也不会越界。
fn work_rect_in_window(
    work: (i32, i32, i32, i32),
    origin: (i32, i32),
    window: (f32, f32),
    scale: f32,
) -> Rect {
    let (left, top, right, bottom) = work;
    let x = ((left - origin.0) as f32 / scale).max(0.0);
    let y = ((top - origin.1) as f32 / scale).max(0.0);
    let width = ((right - left) as f32 / scale).min(window.0 - x).max(0.0);
    let height = ((bottom - top) as f32 / scale).min(window.1 - y).max(0.0);
    if width > 0.0 && height > 0.0 {
        Rect::new(x, y, width, height)
    } else {
        // 读不到工作区时退回整窗，至少不会把列表排成 0 尺寸。
        Rect::new(0.0, 0.0, window.0, window.1)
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
    /// 首次列表加载推迟到第一帧的 `ui()`：那时窗口已建好、OLE 已初始化，尺寸也已知。
    load_pending: bool,
    window_size: (f32, f32),
    /// 主屏在逻辑像素下的尺寸。壁纸按整屏坐标绘制，窗口只铺工作区，两者不能混用。
    screen_size: (f32, f32),
    /// 屏幕原点在窗口客户区里的逻辑坐标（通常是负值）：壁纸按整屏坐标绘制时减掉它。
    screen_origin: (f32, f32),
    /// 工作区在窗口内的逻辑矩形 `(x, y, w, h)`：窗口铺满工作区，列表只排在这块里。
    work_rect: Rect,
    items: Vec<ShellItem>,
    tiles: Vec<layout::Tile>,
    selected: Option<usize>,
    selection: Vec<usize>,
    selection_anchor: Option<usize>,
    marquee: Option<Marquee>,
    renaming: Option<(usize, String)>,
    pending_click: Option<(f32, f32, bool, bool)>,
    pending_right_click: Option<(f32, f32)>,
    pending_keys: Vec<(Key, bool)>,
    pending_text: String,
    pending_drops: Vec<PathBuf>,
    pending_paste: bool,
    preedit: String,
    rename_caret: usize,
    rename_anchor: usize,
    rename_dragging: bool,
    /// 光标闪烁的相位起点，重命名开始、光标移动都从这里重新计时；闪烁线程也要读它。
    rename_epoch: Arc<Mutex<Instant>>,
    rename_hit: Option<(Rect, Vec<f32>)>,
    pending_rename_press: Option<(f32, f32)>,
    pending_rename_move: Option<(f32, f32)>,
    pending_rename_release: bool,
    rename_last_press: Option<(f32, f32, Instant)>,
    rename_blink: Arc<std::sync::atomic::AtomicU64>,
    cut_paths: Vec<PathBuf>,
    last_delete: Vec<PathBuf>,
    redo_delete: Vec<PathBuf>,
    pending_refresh: bool,
    /// 右键「刷新」时记下的剪贴板序号；序号未变化则不再提供粘贴。
    paste_invalid: Option<u32>,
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
    write_flag: Arc<AtomicBool>,
    show_hidden_flag: Arc<AtomicBool>,
    painted: Arc<AtomicBool>,
    tray_started: bool,
    waker: Option<Waker>,
    notified: bool,
    want_focus: bool,
    hover: Arc<Mutex<HoverState>>,
}

impl DesktopApp {
    pub fn new(settings: Settings) -> Self {
        Self {
            started: false,
            stop: Arc::new(AtomicBool::new(false)),
            load_pending: false,
            window_size: (0.0, 0.0),
            screen_size: (0.0, 0.0),
            screen_origin: (0.0, 0.0),
            work_rect: Rect::new(0.0, 0.0, 0.0, 0.0),
            items: Vec::new(),
            tiles: Vec::new(),
            selected: None,
            selection: Vec::new(),
            selection_anchor: None,
            marquee: None,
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
            rename_epoch: Arc::new(Mutex::new(Instant::now())),
            rename_hit: None,
            pending_rename_press: None,
            pending_rename_move: None,
            pending_rename_release: false,
            rename_last_press: None,
            rename_blink: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            cut_paths: Vec::new(),
            last_delete: Vec::new(),
            redo_delete: Vec::new(),
            pending_refresh: false,
            paste_invalid: None,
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
            write_flag: Arc::new(AtomicBool::new(settings.write)),
            show_hidden_flag: Arc::new(AtomicBool::new(settings.show_hidden)),
            painted: Arc::new(AtomicBool::new(false)),
            tray_started: false,
            waker: None,
            notified: false,
            want_focus: false,
            hover: Arc::new(Mutex::new(HoverState::default())),
        }
    }

    /// 按工作区算出列表可用的区域与偏移，并重新排布。
    ///
    /// 窗口铺满工作区，列表就排在工作区落在窗口内的那一块；客户区原点不再是屏幕原点，
    /// 所以工作区要先减掉它。任务栏在上下左右任意一边时，这块区域的位置随之变化，
    /// 列数与行数也按可用宽高算。
    fn sync_work_rect(&mut self) {
        let scale = cover::dpi_scale();
        let origin = self.sync_screen_origin();
        let next = work_rect_in_window(
            cover::work_area_physical(),
            origin,
            self.window_size,
            scale,
        );
        if next != self.work_rect {
            self.work_rect = next;
        }
    }

    /// 刷新屏幕尺寸与「屏幕原点在客户区里的位置」，返回客户区原点的物理坐标。
    ///
    /// 窗口可能只挪位置、尺寸不变（任务栏从底部换到顶部、从左边换到右边都是如此），
    /// 那种情况不会触发 `relayout`，所以原点要单独按帧更新，壁纸才不会被画偏。
    fn sync_screen_origin(&mut self) -> (i32, i32) {
        let scale = cover::dpi_scale();
        let origin = cover::client_origin_physical();
        self.screen_size = cover::screen_size_logical();
        self.screen_origin = (-(origin.0 as f32) / scale, -(origin.1 as f32) / scale);
        origin
    }

    fn relayout(&mut self) {
        // 布局重排后旧坐标失效，进行中的框选直接作废。
        self.marquee = None;
        self.sync_work_rect();
        let area = (self.work_rect.w, self.work_rect.h);
        let origin = (self.work_rect.x, self.work_rect.y);
        let names: Vec<String> = self.items.iter().map(|item| item.name.clone()).collect();
        let tier = self.settings.icon_size;
        let font = tier.font_px();
        let (mut tiles, _) = layout::list_layout(
            &names,
            area,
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
        // 布局按 (0,0) 起算，这里整体平移到工作区左上角。
        if origin != (0.0, 0.0) {
            for tile in &mut tiles {
                tile.x += origin.0;
                tile.y += origin.1;
            }
        }
        self.tiles = tiles;
        // 悬停命中用的快照，与 tiles 一一对应。
        let targets = self
            .tiles
            .iter()
            .zip(self.items.iter())
            .map(|(tile, item)| {
                (
                    Rect::new(tile.x, tile.y, tile.width, tile.height),
                    item.path.clone(),
                )
            })
            .collect();
        if let Ok(mut state) = self.hover.lock() {
            state.targets = targets;
            // 布局变了，旧的悬停项与提示立即失效。
            state.hover = None;
            state.tip = None;
            state.shown = false;
        }
    }

    fn refresh(&mut self) {
        // 图标按物理像素取图，再画进逻辑尺寸的行里，高 DPI 下保持清晰。
        let scale = cover::dpi_scale();
        let icon_px = (self.settings.icon_size.icon_px() as f32 * scale)
            .round()
            .max(1.0) as u32;
        self.items = shell_items::load(icon_px, self.settings.show_hidden);
        shell_items::sort_items(
            &mut self.items,
            self.settings.sort,
            self.settings.descending,
        );
        self.marquee = None;
        self.clear_selection();
        self.renaming = None;
        self.rename_dragging = false;
        self.rename_last_press = None;
        self.stop_blink();
        self.relayout();
    }

    /// 壁纸按整屏物理尺寸解码，CPUI 就不会再为它常驻一份缩小的副本。
    /// 解码目标是整屏而不是窗口：窗口只铺工作区，按窗口尺寸解码会把图压扁，再按整屏比例画就走形。
    /// 窗口尺寸未知（首帧 ui 还没运行）时先不加载，等尺寸确定后再取。
    fn load_wallpaper(&mut self) {
        if self.window_size.0 <= 0.0 || self.window_size.1 <= 0.0 {
            return;
        }
        let (width, height) = cover::screen_size_physical();
        let target = (width.max(1) as u32, height.max(1) as u32);
        self.wallpaper = wallpaper::load(Some(target));
    }

    fn clear_selection(&mut self) {
        self.selected = None;
        self.selection.clear();
        self.selection_anchor = None;
    }

    fn is_selected(&self, index: usize) -> bool {
        self.selection.contains(&index)
    }

    fn select_only(&mut self, index: Option<usize>) {
        self.selected = index;
        self.selection.clear();
        if let Some(index) = index {
            self.selection.push(index);
        }
        self.selection_anchor = index;
    }

    fn toggle_selection(&mut self, index: usize) {
        if let Some(position) = self.selection.iter().position(|item| *item == index) {
            self.selection.remove(position);
            if self.selected == Some(index) {
                self.selected = self.selection.last().copied();
            }
        } else {
            self.selection.push(index);
            self.selection.sort_unstable();
            self.selected = Some(index);
        }
        self.selection_anchor = Some(index);
    }

    fn select_range_to(&mut self, index: usize) {
        if self.items.is_empty() {
            return;
        }
        let anchor = self
            .selection_anchor
            .or(self.selected)
            .unwrap_or(index)
            .min(self.items.len() - 1);
        let (from, to) = if anchor <= index {
            (anchor, index)
        } else {
            (index, anchor)
        };
        self.selection = (from..=to.min(self.items.len() - 1)).collect();
        self.selected = Some(index.min(self.items.len() - 1));
    }

    fn select_all(&mut self) {
        if self.items.is_empty() {
            return;
        }
        self.selection = (0..self.items.len()).collect();
        if self.selected.is_none() {
            self.selected = Some(0);
        }
        self.selection_anchor = Some(0);
    }

    /// 框选：拖动超过 4px 才生效，之后按矩形重算；Ctrl 拖动把命中项并入按下前的选择。
    fn drag_marquee(&mut self, pointer: (f32, f32)) {
        let Some(marquee) = self.marquee.as_mut() else {
            return;
        };
        marquee.current = pointer;
        if !marquee.moved {
            let (dx, dy) = (pointer.0 - marquee.anchor.0, pointer.1 - marquee.anchor.1);
            if dx * dx + dy * dy < 16.0 {
                return;
            }
            marquee.moved = true;
        }
        let anchor = marquee.anchor;
        let base = marquee.base.clone();
        let hits = layout::marquee_hits(&self.tiles, anchor, pointer);
        self.selection = base;
        for index in hits {
            if !self.selection.contains(&index) {
                self.selection.push(index);
            }
        }
        self.selection.sort_unstable();
        self.selected = self.selection.last().copied();
        self.selection_anchor = self.selected;
    }

    /// 抬起：拖动过就保留结果；在空白处只是 Ctrl+单击时清空，与原来的行为一致。
    fn finish_marquee(&mut self) {
        let Some(marquee) = self.marquee.take() else {
            return;
        };
        if !marquee.moved && marquee.additive {
            self.clear_selection();
        }
    }

    fn selected_paths(&self) -> Vec<PathBuf> {
        self.selection
            .iter()
            .filter_map(|index| self.items.get(*index))
            .filter(|item| !item.path.to_string_lossy().starts_with("::"))
            .map(|item| item.path.clone())
            .collect()
    }

    fn move_cursor(&mut self, target: usize, shift: bool) {
        if shift {
            self.select_range_to(target);
        } else {
            self.select_only(Some(target));
        }
    }

    fn start_rename(&mut self) {
        if !self.settings.write || self.selection.len() != 1 {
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
            self.reset_rename_epoch();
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

    /// 光标每 530ms 闪一次；重命名期间由后台线程在翻转时刻唤醒重绘。
    ///
    /// 每次唤醒都要重画整帧，按固定短周期轮询会让 4K 桌面每秒白画十几次。
    /// 静置满 `BLINK_IDLE` 后不再唤醒，光标常亮，帧停下来，呈现缓冲才会被释放。
    fn start_blink(&mut self) {
        let Some(waker) = self.waker.clone() else {
            return;
        };
        let generation = self.rename_blink.fetch_add(1, Ordering::AcqRel) + 1;
        let blink = Arc::clone(&self.rename_blink);
        let epoch = Arc::clone(&self.rename_epoch);
        std::thread::spawn(move || loop {
            // 锁只取相位，读完即放，以免光标移动时被睡着的线程挡住。
            let elapsed = match epoch.lock() {
                Ok(at) => at.elapsed(),
                Err(_) => return,
            };
            let wait = match next_blink_wake(elapsed) {
                Some(wait) => wait,
                // 静置够久：不再出帧，隔一秒看一眼有没有新输入把相位复位。
                None => Duration::from_secs(1),
            };
            std::thread::sleep(wait);
            if blink.load(Ordering::Acquire) != generation {
                return;
            }
            if elapsed < BLINK_IDLE {
                waker.wake();
            }
        });
    }

    /// 光标闪烁的相位起点：重命名开始、移动光标、编辑都从这里重新计时。
    fn reset_rename_epoch(&self) {
        if let Ok(mut at) = self.rename_epoch.lock() {
            *at = Instant::now();
        }
    }

    fn stop_blink(&mut self) {
        self.rename_blink
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }

    /// 悬停轮询：CPUI 不因鼠标停留而重绘，这里定时读光标位置，
    /// 命中项变化时唤醒重绘，停留超过 HOVER_DELAY 后取系统提示文本再唤醒。
    fn start_hover_watch(&self) {
        let Some(waker) = self.waker.clone() else {
            return;
        };
        let hover = Arc::clone(&self.hover);
        let stop = Arc::clone(&self.stop);
        std::thread::spawn(move || {
            let mut entered: Option<Instant> = None;
            loop {
                if stop.load(Ordering::Acquire) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(40));
                // 被别的窗口盖住的桌面区域不算悬停：命中不该发生在看不见的地方。
                let pointer = if cover::cursor_over_cover() {
                    cover::cursor_position()
                } else {
                    None
                };
                let mut changed = false;
                let mut resolve = None;
                if let Ok(mut state) = hover.lock() {
                    // 命中与状态更新在同一把锁内，避免 relayout 换 targets 后索引失效。
                    let hit = pointer.and_then(|point| hit_targets(&state.targets, point));
                    match (hit, pointer) {
                        (Some(index), Some(point)) => {
                            let same = state.hover.is_some_and(|(old, _)| old == index);
                            // 鼠标在同一项内移动也更新坐标，让浮层跟随指针。
                            if !same {
                                state.hover = Some((index, point));
                                state.tip = None;
                                state.shown = false;
                                entered = Some(Instant::now());
                                changed = true;
                            } else {
                                let previous = state.hover.map(|(_, point)| point);
                                state.hover = Some((index, point));
                                // 浮层只在指针真的移动时跟随；静止时按 40ms 唤醒会让整屏一直重画。
                                if tip_follows(state.shown, previous, point) {
                                    changed = true;
                                }
                            }
                            if !state.shown
                                && !state.paused
                                && entered.is_some_and(|at| at.elapsed() >= HOVER_DELAY)
                            {
                                resolve = state.targets.get(index).map(|(_, path)| path.clone());
                            }
                        }
                        _ => {
                            if state.hover.is_some() || state.shown {
                                state.hover = None;
                                state.tip = None;
                                state.shown = false;
                                changed = true;
                            }
                            entered = None;
                        }
                    }
                }
                if let Some(path) = resolve {
                    // 在轮询线程解析 Shell 提示，不阻塞 UI；COM 在 info_tip 内自初始化。
                    let tip = shell_items::info_tip(&path).filter(|text| !text.trim().is_empty());
                    if let Ok(mut state) = hover.lock() {
                        // 期间悬停项可能已变化，只有仍是同一项才显示。
                        let still_same = state
                            .hover
                            .map(|(index, _)| {
                                state.targets.get(index).is_some_and(|(_, p)| *p == path)
                            })
                            .unwrap_or(false);
                        if still_same {
                            state.tip = tip;
                            state.shown = true;
                            changed = true;
                        }
                    }
                }
                if changed {
                    waker.wake();
                }
            }
        });
    }

    /// 画原生风格的信息提示浮层：浅黄底、细边框、黑字，位置跟随鼠标并避开屏幕边缘。
    fn draw_hover_tip(&self, frame: &mut Frame<'_>, clip: Rect) {
        let Ok(state) = self.hover.lock() else {
            return;
        };
        let (Some(tip), Some((_, (mx, my)))) = (state.tip.as_deref(), state.hover) else {
            return;
        };
        if !state.shown || tip.is_empty() {
            return;
        }
        let font = Font::ui(12.0);
        let metrics = frame.metrics(font);
        let line_h = metrics.ascent + metrics.descent + 2.0;
        let lines: Vec<&str> = tip.lines().filter(|line| !line.trim().is_empty()).collect();
        if lines.is_empty() {
            return;
        }
        let text_w = lines
            .iter()
            .map(|line| frame.measure(font, line))
            .fold(0.0_f32, f32::max);
        let pad_x = 9.0;
        let pad_y = 6.0;
        let width = text_w + pad_x * 2.0;
        let height = line_h * lines.len() as f32 + pad_y * 2.0;
        let (x, y) = tip_position(mx, my, width, height, clip.w, clip.h);
        let box_rect = Rect::new(x, y, width, height);
        frame.rounded(box_rect, 3.0, Color::hex(0xffffe1));
        let border = Color::hex(0x8a8a68);
        frame.rect(Rect::new(x, y, width, 1.0), border);
        frame.rect(Rect::new(x, y + height - 1.0, width, 1.0), border);
        frame.rect(Rect::new(x, y, 1.0, height), border);
        frame.rect(Rect::new(x + width - 1.0, y, 1.0, height), border);
        for (index, line) in lines.iter().enumerate() {
            let baseline = y + pad_y + index as f32 * line_h + metrics.ascent;
            frame.text(font, (x + pad_x, baseline), line, Color::hex(0x1a1a1a), clip);
        }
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
        self.reset_rename_epoch();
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
        self.reset_rename_epoch();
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
        self.reset_rename_epoch();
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
        let paths = self.selected_paths();
        if paths.is_empty() {
            action_log("copy_skip no_selection");
            return;
        }
        let mode = if cut {
            clipboard::Mode::Move
        } else {
            clipboard::Mode::Copy
        };
        let written = clipboard::set_files(&paths, mode);
        action_log(&format!(
            "clipboard_set cut={cut} written={written} count={}",
            paths.len()
        ));
        if written {
            self.cut_paths = if cut { paths } else { Vec::new() };
        }
    }

    fn paste(&mut self) {
        if !self.settings.write {
            action_log("paste_skip readonly");
            return;
        }
        if self.paste_invalidated() {
            action_log("paste_skip invalidated");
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
                    self.cut_paths.clear();
                }
                self.refresh();
            }
            Err(error) => action_log(&format!("paste_fail error={error}")),
        }
    }

    /// 当前剪贴板是否仍处于「刷新」时刻的内容；是则粘贴不再可用。
    fn paste_invalidated(&self) -> bool {
        paste_blocked(self.paste_invalid, clipboard_sequence())
    }

    /// 桌面右键「刷新」：刷新视图并让当前剪贴板不再可粘贴。
    fn invalidate_paste_and_refresh(&mut self) {
        self.paste_invalid = Some(clipboard_sequence());
        action_log("paste_invalidated");
        self.refresh();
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

    fn delete_selection(&mut self, permanent: bool, confirm: bool) {
        if !self.settings.write {
            action_log("delete_skip readonly");
            return;
        }
        let paths = self.selected_paths();
        if paths.is_empty() {
            return;
        }
        if confirm {
            let hwnd = cover::find_cover_window().unwrap_or(std::ptr::null_mut());
            let text = if permanent {
                windows::core::w!("确定永久删除选中项吗？此操作不可撤销。")
            } else {
                windows::core::w!("确定把选中项移到回收站吗？")
            };
            // SAFETY: owner 是本进程窗口，文案是静态 UTF-16。
            let answer = unsafe {
                windows::Win32::UI::WindowsAndMessaging::MessageBoxW(
                    Some(windows::Win32::Foundation::HWND(hwnd)),
                    text,
                    windows::core::w!("删除"),
                    windows::Win32::UI::WindowsAndMessaging::MB_YESNO
                        | windows::Win32::UI::WindowsAndMessaging::MB_ICONWARNING,
                )
            };
            if answer != windows::Win32::UI::WindowsAndMessaging::IDYES {
                return;
            }
        }
        let mut removed = Vec::new();
        for path in paths {
            if permanent {
                match shell_items::delete_permanently(&path) {
                    Ok(()) => {
                        action_log(&format!("delete_permanent_ok path={}", path.display()));
                        removed.push(path);
                    }
                    Err(error) => {
                        action_log(&format!("delete_permanent_fail error={error}"));
                    }
                }
            } else if shell_items::move_to_recycle_bin(&path) {
                action_log(&format!("delete_recycle_ok path={}", path.display()));
                removed.push(path);
            }
        }
        if permanent {
            self.last_delete.clear();
            self.redo_delete.clear();
        } else if !removed.is_empty() {
            self.last_delete = removed;
            self.redo_delete.clear();
        }
        self.refresh();
    }

    fn undo_delete(&mut self) {
        if !self.settings.write || self.last_delete.is_empty() {
            return;
        }
        let paths = std::mem::take(&mut self.last_delete);
        let mut restored = Vec::new();
        for path in paths {
            match shell_items::restore_deleted(&path) {
                Ok(true) => {
                    action_log(&format!("undo_delete_ok path={}", path.display()));
                    restored.push(path);
                }
                Ok(false) => action_log(&format!("undo_delete_missing path={}", path.display())),
                Err(error) => action_log(&format!("undo_delete_fail error={error}")),
            }
        }
        if !restored.is_empty() {
            self.redo_delete = restored;
        }
        self.refresh();
    }

    fn redo_delete(&mut self) {
        if !self.settings.write || self.redo_delete.is_empty() {
            return;
        }
        let paths = std::mem::take(&mut self.redo_delete);
        let mut redone = Vec::new();
        for path in paths {
            if !path.exists() {
                action_log(&format!("redo_delete_missing path={}", path.display()));
                continue;
            }
            if shell_items::move_to_recycle_bin(&path) {
                action_log(&format!("redo_delete_ok path={}", path.display()));
                redone.push(path);
            }
        }
        if !redone.is_empty() {
            self.last_delete = redone;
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
        self.refresh();
    }

    fn apply_sort(&mut self, sort: crate::settings::SortKey) {
        if self.settings.sort == sort {
            return;
        }
        self.settings.sort = sort;
        action_log(&format!("sort_set key={sort:?}"));
        self.refresh();
    }

    fn apply_sort_order(&mut self, descending: bool) {
        if self.settings.descending == descending {
            return;
        }
        self.settings.descending = descending;
        action_log(&format!("sort_order_set descending={descending}"));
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
        // 只有可写、有文件剪贴板，且没有因「刷新」失效时才提供「粘贴」。
        let can_paste =
            self.settings.write && !self.paste_invalidated() && clipboard::files().is_some();
        // 只有可写时才给 Bandizip 入口：压缩与解压都会往桌面写文件。
        let bandizip_entry = if self.settings.write && !background {
            self.bandizip_entry()
        } else {
            None
        };
        let action = ctxmenu::show(
            &path,
            background,
            windows::Win32::Foundation::HWND(hwnd),
            self.settings.write,
            self.settings.icon_size,
            self.settings.sort,
            self.settings.descending,
            !self.last_delete.is_empty(),
            !self.redo_delete.is_empty(),
            can_paste,
            self.selection.len() > 1,
            bandizip_entry,
            position,
        );
        action_log(&format!("menu_action={action:?}"));
        match action {
            Action::Open => self.open_selected(),
            Action::Rename => self.start_rename(),
            Action::Copy => self.copy_selected(false),
            Action::Cut => self.copy_selected(true),
            Action::Refresh => self.refresh(),
            Action::RefreshAndInvalidatePaste => self.invalidate_paste_and_refresh(),
            Action::Paste => self.paste(),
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
            Action::Delete => self.delete_selection(false, true),
            Action::BandizipCompress(target) => self.bandizip_compress(&target),
            Action::BandizipExtract => self.bandizip_extract(),
            Action::UndoDelete => self.undo_delete(),
            Action::RedoDelete => self.redo_delete(),
            Action::SetIconSize(size) => self.apply_icon_size(size),
            Action::SetSort(sort) => self.apply_sort(sort),
            Action::SetSortOrder(descending) => self.apply_sort_order(descending),
            Action::None => {}
        }
    }

    /// 这一帧是否收到了待处理的输入；有就当场处理，避免多等一帧。
    fn has_pending_input(&self) -> bool {
        self.pending_click.is_some()
            || self.pending_right_click.is_some()
            || self.pending_rename_press.is_some()
            || self.pending_rename_move.is_some()
            || self.pending_rename_release
            || !self.pending_keys.is_empty()
            || self.pending_paste
            || !self.pending_text.is_empty()
            || self.pending_refresh
            || self.pending_icon_size.is_some()
            || self.pending_properties
            || self.pending_copy_path.is_some()
            || self.pending_shift_delete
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
            self.reset_rename_epoch();
            self.want_focus = true;
            self.last_click = None;
        }
        if self.rename_dragging {
            if let Some(point) = self.pending_rename_move.take()
                && let Some(caret) = self.rename_index_at(point.0)
            {
                self.rename_caret = caret;
                self.reset_rename_epoch();
            }
            if self.pending_rename_release {
                self.rename_dragging = false;
            }
        } else {
            self.pending_rename_move = None;
        }
        self.pending_rename_release = false;
        if let Some((x, y, ctrl, shift)) = self.pending_click.take() {
            let point = (x, y);
            if let Some(caret) = self.rename_caret_at(point) {
                // 点在重命名框中：像原生输入框一样定位光标，不提交也不重选图标。
                self.rename_caret = caret;
                self.rename_anchor = caret;
                self.reset_rename_epoch();
                self.want_focus = true;
                self.last_click = None;
            } else {
                let was_renaming = self.renaming.is_some();
                if was_renaming {
                    self.commit_rename();
                }
                let hit = layout::hit_test(&self.tiles, point);
                // 点在图标上要让桌面拿到键盘，F2 / 方向键才可用。
                self.want_focus |= hit.is_some();
                let now = Instant::now();
                if ctrl {
                    match hit {
                        Some(index) => self.toggle_selection(index),
                        // Ctrl+空白单击清空；Ctrl+拖动框选时保留原选择当累加底，抬起再决定。
                        None => {
                            if !self.marquee.as_ref().is_some_and(|marquee| marquee.additive) {
                                self.clear_selection();
                            }
                        }
                    }
                    self.last_click = None;
                } else if shift {
                    if let Some(index) = hit {
                        self.select_range_to(index);
                    }
                    self.last_click = None;
                } else {
                    let was_selected = hit.is_some_and(|index| self.is_selected(index));
                    let double = hit.is_some()
                        && self.last_click.is_some_and(|(index, at)| {
                            Some(index) == hit && now.duration_since(at) < DOUBLE_CLICK
                        });
                    if double {
                        if let Some(index) = hit {
                            // 与资源管理器一致：双击只打开被点的项，并收拢为单选。
                            self.select_only(Some(index));
                            self.open_item(index);
                        }
                        self.last_click = None;
                    } else {
                        // 已选中项上再单击一次（慢双击）进入重命名；多选时先收拢为单项。
                        if was_selected && !was_renaming && self.selection.len() == 1 {
                            self.start_rename();
                        } else {
                            self.select_only(hit);
                        }
                        self.last_click = hit.map(|index| (index, now));
                    }
                }
            }
        }

        if let Some(point) = self.pending_right_click.take() {
            if self.renaming.is_some() {
                self.commit_rename();
            }
            let hit = layout::hit_test(&self.tiles, point);
            if let Some(index) = hit {
                if !self.is_selected(index) {
                    self.select_only(Some(index));
                }
            } else {
                self.clear_selection();
            }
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
                        self.reset_rename_epoch();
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
            self.delete_selection(true, true);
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
                    let target = layout::move_index(
                        current,
                        self.rows_per_column(),
                        self.items.len(),
                        move_key,
                    );
                    self.move_cursor(target, shift);
                }
                Key::Home => {
                    if !self.items.is_empty() {
                        self.move_cursor(0, shift);
                    }
                }
                Key::End => {
                    if !self.items.is_empty() {
                        let last = self.items.len() - 1;
                        self.move_cursor(last, shift);
                    }
                }
                Key::PageUp => {
                    let rows = self.rows_per_column();
                    let current = self.selected.unwrap_or(0);
                    self.move_cursor(current.saturating_sub(rows), shift);
                }
                Key::PageDown => {
                    if !self.items.is_empty() {
                        let rows = self.rows_per_column();
                        let current = self.selected.unwrap_or(0);
                        let target = (current + rows).min(self.items.len() - 1);
                        self.move_cursor(target, shift);
                    }
                }
                Key::SelectAll => self.select_all(),
                Key::Delete => self.delete_selection(false, false),
                Key::Undo => self.undo_delete(),
                Key::Redo => self.redo_delete(),
                Key::F10 if shift => self.open_keyboard_menu(),
                Key::Enter => self.open_selected(),
                Key::Copy => self.copy_selected(false),
                Key::Cut => self.copy_selected(true),
                Key::F2 => self.start_rename(),
                Key::F5 => self.refresh(),
                Key::Escape => {
                    self.marquee = None;
                    self.clear_selection();
                }
                _ => {}
            }
        }
    }

    fn open_item(&self, index: usize) {
        let Some(item) = self.items.get(index) else {
            return;
        };
        let hwnd = cover::find_cover_window().unwrap_or(std::ptr::null_mut());
        shell_items::open(item, hwnd);
    }

    fn open_selected(&self) {
        for index in &self.selection {
            self.open_item(*index);
        }
    }

    /// 交给 Bandizip 的选中项：含虚拟项时不提供入口，避免只处理一部分。
    fn handoff_paths(&self) -> Option<Vec<PathBuf>> {
        let mut paths = Vec::with_capacity(self.selection.len());
        for index in &self.selection {
            let item = self.items.get(*index)?;
            if item.path.to_string_lossy().starts_with("::") {
                return None;
            }
            paths.push(item.path.clone());
        }
        (!paths.is_empty()).then_some(paths)
    }

    /// 检出 Bandizip 才给入口；单个压缩包是「解压」，其余是「压缩」。
    fn bandizip_entry(&self) -> Option<bandizip::Entry> {
        if !bandizip::installed() {
            return None;
        }
        bandizip::entry_for(&self.handoff_paths()?)
    }

    fn bandizip_compress(&self, target: &Path) {
        let Some(paths) = self.handoff_paths() else {
            return;
        };
        match bandizip::compress(&paths, target) {
            Ok(()) => action_log(&format!(
                "bandizip_compress target={} paths={}",
                target.display(),
                paths.len()
            )),
            Err(error) => action_log(&format!("bandizip_compress_fail error={error}")),
        }
    }

    fn bandizip_extract(&self) {
        let Some(path) = self.handoff_paths().and_then(|paths| paths.into_iter().next()) else {
            return;
        };
        match bandizip::extract(&path) {
            Ok(()) => action_log(&format!("bandizip_extract path={}", path.display())),
            Err(error) => action_log(&format!("bandizip_extract_fail error={error}")),
        }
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
        // 编辑态与框选进行中暂停悬停提示，避免提示框跟着拖动跳。
        if let Ok(mut state) = self.hover.lock() {
            let paused = self.renaming.is_some()
                || self.marquee.as_ref().is_some_and(|marquee| marquee.moved);
            if paused != state.paused {
                state.paused = paused;
                if paused {
                    state.hover = None;
                    state.tip = None;
                    state.shown = false;
                }
            }
        }
        let writable = self.write_flag.load(std::sync::atomic::Ordering::Acquire);
        if writable != self.settings.write {
            self.settings.write = writable;
            if !writable {
                self.cut_paths.clear();
            }
        }
        let show_hidden = self
            .show_hidden_flag
            .load(std::sync::atomic::Ordering::Acquire);
        if show_hidden != self.settings.show_hidden {
            self.settings.show_hidden = show_hidden;
            self.refresh();
        }
        let size = ui.window_size();
        if size != self.window_size {
            self.window_size = size;
            self.relayout();
            // 首帧 ui 运行后才知道窗口尺寸；此前壁纸按全尺寸解码会多占一份副本。
            if self.started {
                self.load_wallpaper();
            }
        }
        // 首次加载放在尺寸确定之后：第一帧就按真实窗口排出列表，不会先画一帧空列表。
        if std::mem::take(&mut self.load_pending) {
            self.refresh();
        }
        // ui() 每帧可能多遍，只有第一遍会给出输入；这里只做事件转交。
        let input = ui.input();
        if input.pressed {
            let pointer = ui.pointer().or_else(cover::cursor_position);
            // 上一次拖动没收到抬起时（例如在窗口外松开），按下的这一下先作废旧选框。
            self.marquee = None;
            if let Some(pointer) = pointer {
                if self.rename_caret_at(pointer).is_some() {
                    // 按在重命名框里：交给 process_input 开始拖选。
                    self.pending_rename_press = Some(pointer);
                } else {
                    self.pending_click = Some((pointer.0, pointer.1, input.command, input.shift));
                    // 空白处按下先记候选：真的拖出 4px 才算框选，Shift 不参与。
                    if self.renaming.is_none()
                        && !input.shift
                        && layout::hit_test(&self.tiles, pointer).is_none()
                    {
                        self.marquee = Some(Marquee {
                            anchor: pointer,
                            current: pointer,
                            base: if input.command {
                                self.selection.clone()
                            } else {
                                Vec::new()
                            },
                            additive: input.command,
                            moved: false,
                        });
                    }
                }
            }
        }
        if input.down
            && let Some(pointer) = ui.pointer().or_else(cover::cursor_position)
        {
            self.pending_rename_move = Some(pointer);
            self.drag_marquee(pointer);
        }
        if input.released {
            self.pending_rename_release = true;
            if self.marquee.is_some() {
                if let Some(pointer) = ui.pointer().or_else(cover::cursor_position) {
                    self.drag_marquee(pointer);
                }
                self.finish_marquee();
            }
        }
        if input.secondary {
            self.marquee = None;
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
        // 输入当帧处理：选中、改名、按键的反馈直接画进这一帧，不再多等一次唤醒。
        if self.has_pending_input() {
            self.process_input();
        }
        if !self.notified && !self.pending_drops.is_empty() {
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
                // 按整屏坐标画：宽度撑满屏幕，高度按原比例算。
                // 高度超出屏幕时上下对称裁掉，不压缩形变、不留黑边；不足时垂直居中留边。
                // 窗口只铺工作区，任务栏那一侧由窗口边界裁掉，画面不跟着窗口位移。
                let (bitmap_width, bitmap_height) = wallpaper.size();
                let (draw_width, draw_height) =
                    wallpaper_draw_size((bitmap_width, bitmap_height), self.screen_size);
                // 高度超出屏幕时偏移为负：上下各溢出同样多，由窗口边界裁掉。
                let (offset_x, offset_y) = wallpaper_offset(
                    (draw_width, draw_height),
                    self.screen_size,
                    self.screen_origin,
                );
                ui.image(wallpaper)
                    .size(draw_width, draw_height)
                    .offset(offset_x, offset_y);
            }
            // 声明 IME 才能收到输入法键入/候选提交的字符；也让点击列表时区域获得焦点。
            // 保持常开：关掉再开会破坏搜狗的组字与候选，且无法卸载其常驻堆，接受这份开销。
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
            if self.is_selected(tile.index) {
                frame.rounded(
                    Rect::new(tile.x, tile.y, tile.width, tile.height),
                    3.0,
                    Color::hex(0x2563eb).alpha(0.35),
                );
            }
            let cut = self.cut_paths.iter().any(|path| path == &item.path);
            if let Some((width, height, rgba)) = &item.icon {
                // 图标按物理像素取图，绘制时缩放到逻辑尺寸，才不会挤到文字上。
                let icon_x = tile.x + 2.0;
                let icon_y = tile.y + (tile.height - icon_px) / 2.0;
                let rect = Rect::new(icon_x, icon_y, icon_px, icon_px);
                if cut {
                    let dimmed = dim_rgba(rgba);
                    frame.pixels_scaled(rect, *width, *height, &dimmed, clip);
                } else {
                    frame.pixels_scaled(rect, *width, *height, rgba, clip);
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
            // 浅色壁纸上也要看得清：极淡的一圈描边加右下方投影，接近系统桌面的柔和效果。
            let shadow = if cut {
                Color::hex(0x000000).alpha(0.10)
            } else {
                Color::hex(0x000000).alpha(0.16)
            };
            for (dx, dy) in [
                (-1.0, 0.0),
                (1.0, 0.0),
                (0.0, -1.0),
                (0.0, 1.0),
                (-1.0, -1.0),
                (1.0, -1.0),
                (-1.0, 1.0),
            ] {
                frame.text(font, (text_x + dx, baseline + dy), &item.name, shadow, clip);
            }
            let drop = if cut {
                Color::hex(0x000000).alpha(0.25)
            } else {
                Color::hex(0x000000).alpha(0.50)
            };
            frame.text(font, (text_x + 1.0, baseline + 1.0), &item.name, drop, clip);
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
                // 光标与原生一致：1 物理像素竖线，约 530ms 闪一次，操作后立即显示；
                // 静置 5 秒后常亮，好让整屏呈现缓冲随帧停下来一起释放。
                let visible = self
                    .rename_epoch
                    .lock()
                    .map(|at| caret_visible(at.elapsed()))
                    .unwrap_or(true);
                if visible {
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
        if let Some(marquee) = &self.marquee
            && marquee.moved
        {
            let left = marquee.anchor.0.min(marquee.current.0);
            let right = marquee.anchor.0.max(marquee.current.0);
            let top = marquee.anchor.1.min(marquee.current.1);
            let bottom = marquee.anchor.1.max(marquee.current.1);
            let (width, height) = (right - left, bottom - top);
            if width > 0.0 && height > 0.0 {
                // 与系统接近的浅色选框：极淡填充 + 1 物理像素边，深色壁纸上也看得清。
                let px = 1.0 / frame.scale();
                frame.rect(
                    Rect::new(left, top, width, height),
                    Color::hex(0xffffff).alpha(0.10),
                );
                let edge = Color::hex(0xffffff).alpha(0.60);
                frame.rect(Rect::new(left, top, width, px), edge);
                frame.rect(Rect::new(left, bottom - px, width, px), edge);
                frame.rect(Rect::new(left, top, px, height), edge);
                frame.rect(Rect::new(right - px, top, px, height), edge);
            }
        }
        self.draw_hover_tip(frame, rect);
        self.painted
            .store(true, std::sync::atomic::Ordering::Release);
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
                Arc::clone(&self.write_flag),
                Arc::clone(&self.show_hidden_flag),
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
        // 窗口可能只挪位置不变尺寸（任务栏换边常常如此），屏幕原点按帧刷新，壁纸才不会画偏。
        self.sync_screen_origin();
        let just_opened = !self.started && self.settings.takeover;
        if just_opened {
            self.started = true;
            app.open_window(Window::MAIN, cover::options());
            let stop = Arc::clone(&self.stop);
            let waker = app.waker();
            std::thread::spawn(move || cover::attach_and_watch(stop, waker));
            let painted = Arc::clone(&self.painted);
            std::thread::spawn(move || {
                // 覆盖层插到桌面宿主上方且至少画出过一帧，才提示启动成功。
                while !(cover::is_ready()
                    && painted.load(std::sync::atomic::Ordering::Acquire))
                {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                // 留一点时间让首帧真正呈现到屏幕。
                std::thread::sleep(std::time::Duration::from_millis(150));
                tray::notify("列表桌面 ListDesk", "已启动，桌面已切换为列表视图。");
            });
            // 列表推迟到第一帧的 `ui()` 里加载：那之前窗口还没建好，Shell 与 DPI 都未必可用。
            self.load_pending = true;
            self.start_hover_watch();
            if let Some(waker) = &self.waker {
                self.watch = shell_items::desktop_dirs()
                    .into_iter()
                    .filter_map(|dir| {
                        folderwatch::start(&dir, waker.clone(), Arc::clone(&self.stop))
                    })
                    .collect();
                self.wallpaper_watch = wallpaper::watch(waker.clone(), Arc::clone(&self.stop));
            }
            self.load_wallpaper();
        } else if self.started {
            // 桌面刚确认接管：重载一次列表，等价于用户手动「刷新」，不留下空桌面。
            if cover::take_reload() {
                self.refresh();
                if let Some(waker) = &self.waker {
                    waker.wake();
                }
            }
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
                self.load_wallpaper();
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

    #[test]
    fn blink_wakes_only_at_the_flip() {
        // 前 530ms 显示、后 530ms 隐藏；唤醒必须落在翻转之后，避免白画一帧。
        assert_eq!(
            next_blink_wake(Duration::from_millis(0)),
            Some(Duration::from_millis(531))
        );
        assert_eq!(
            next_blink_wake(Duration::from_millis(529)),
            Some(Duration::from_millis(2))
        );
        assert_eq!(
            next_blink_wake(Duration::from_millis(530)),
            Some(Duration::from_millis(531))
        );
        assert_eq!(
            next_blink_wake(Duration::from_millis(1059)),
            Some(Duration::from_millis(2))
        );
        assert_eq!(
            next_blink_wake(Duration::from_millis(1060)),
            Some(Duration::from_millis(531))
        );
        // 静置够久就不再唤醒，否则整屏每秒白画两帧、呈现缓冲一直常驻。
        assert_eq!(next_blink_wake(BLINK_IDLE), None);
        assert_eq!(next_blink_wake(BLINK_IDLE + Duration::from_secs(30)), None);
    }

    #[test]
    fn caret_goes_steady_after_a_pause() {
        // 闪烁阶段按半周期翻转；静置够久改成常亮，任何相位都不再隐藏。
        assert!(caret_visible(Duration::from_millis(0)));
        assert!(!caret_visible(Duration::from_millis(600)));
        assert!(caret_visible(Duration::from_millis(1100)));
        assert!(caret_visible(BLINK_IDLE));
        // 常亮之后不管落在原相位的哪一半都可见。
        let mut elapsed = BLINK_IDLE;
        while elapsed < BLINK_IDLE + Duration::from_millis(2000) {
            assert!(caret_visible(elapsed));
            elapsed += Duration::from_millis(53);
        }
    }

    #[test]
    fn tip_redraws_only_when_the_pointer_moves() {
        // 已显示时指针没动就不重绘：否则每 40ms 重画整屏，整屏缓冲一直常驻。
        assert!(!tip_follows(true, Some((10.0, 20.0)), (10.0, 20.0)));
        assert!(tip_follows(true, Some((10.0, 20.0)), (11.0, 20.0)));
        assert!(tip_follows(true, Some((10.0, 20.0)), (10.0, 21.0)));
        // 还没显示时首次显示由浮层自己的状态变化触发，不走这条跟随路径。
        assert!(!tip_follows(false, Some((10.0, 20.0)), (11.0, 20.0)));
        assert!(!tip_follows(true, None, (11.0, 20.0)));
    }

    #[test]
    fn hit_test_matches_item_bounds() {
        let targets = vec![
            (Rect::new(8.0, 16.0, 100.0, 30.0), PathBuf::from("a")),
            (Rect::new(8.0, 46.0, 100.0, 30.0), PathBuf::from("b")),
        ];
        assert_eq!(hit_targets(&targets, (50.0, 20.0)), Some(0));
        assert_eq!(hit_targets(&targets, (50.0, 46.0)), Some(1));
        // 边界：右/下边缘不属于该项；空白、越界与空快照都不命中。
        assert_eq!(hit_targets(&targets, (108.0, 20.0)), None);
        assert_eq!(hit_targets(&targets, (50.0, 76.0)), None);
        assert_eq!(hit_targets(&[], (50.0, 20.0)), None);
    }

    #[test]
    fn marquee_drag_selects_the_tiles_it_touches() {
        let mut app = app();
        let first = app.tiles[0];
        let last = *app.tiles.last().unwrap();
        let start = (first.x + 1.0, first.y + 1.0);
        app.marquee = Some(Marquee {
            anchor: start,
            current: start,
            base: Vec::new(),
            additive: false,
            moved: false,
        });
        // 不到 4px 仍算单击，不产生框选。
        app.drag_marquee((start.0 + 2.0, start.1 + 2.0));
        assert!(app.selection.is_empty());
        assert!(!app.marquee.as_ref().unwrap().moved);

        app.drag_marquee((last.x + last.width - 1.0, last.y + last.height - 1.0));
        assert!(app.marquee.as_ref().unwrap().moved);
        assert!(app.is_selected(first.index));
        assert!(app.is_selected(last.index));
        assert_eq!(app.selected, Some(last.index));

        app.finish_marquee();
        assert!(app.marquee.is_none());
        assert_eq!(app.selection.len(), 2);
    }

    #[test]
    fn ctrl_marquee_adds_to_the_existing_selection() {
        let mut app = app();
        app.select_only(Some(0));
        let last = *app.tiles.last().unwrap();
        app.marquee = Some(Marquee {
            anchor: (last.x + 1.0, last.y + 1.0),
            current: (last.x + 1.0, last.y + 1.0),
            base: app.selection.clone(),
            additive: true,
            moved: false,
        });
        app.drag_marquee((last.x + last.width - 1.0, last.y + last.height - 1.0));
        assert_eq!(app.selection, vec![0, 1]);

        // Ctrl+空白单击（没有拖起来）抬起后仍然清空选择。
        app.marquee = Some(Marquee {
            anchor: (last.x + 1.0, last.y + 1.0),
            current: (last.x + 1.0, last.y + 1.0),
            base: app.selection.clone(),
            additive: true,
            moved: false,
        });
        app.finish_marquee();
        assert!(app.selection.is_empty());
    }

    #[test]
    fn hover_tip_stays_inside_and_flips_near_edges() {
        // 指针在中间：落在右下偏移处。
        assert_eq!(tip_position(100.0, 100.0, 120.0, 60.0, 800.0, 600.0), (114.0, 118.0));
        // 靠近右下：翻到左上。
        let (x, y) = tip_position(780.0, 580.0, 120.0, 60.0, 800.0, 600.0);
        assert!(x < 780.0 && y < 580.0);
        assert!(x + 120.0 <= 800.0 && y + 60.0 <= 600.0);
        // 极小区域：夹在 4px 边距内，不会出现负坐标。
        let (x, y) = tip_position(10.0, 10.0, 400.0, 300.0, 200.0, 150.0);
        assert!(x >= 4.0 && y >= 4.0);
    }

    #[test]
    fn wallpaper_width_fills_screen_without_distortion() {
        // 16:9 源图与 1920×1080 屏幕一致：宽度撑满，高度恰好等于屏幕，零裁剪。
        let (w, h) = wallpaper_draw_size((3840, 2160), (1920.0, 1080.0));
        assert_eq!((w, h), (1920.0, 1080.0));
        // 1920×1200 (1.6) 撑满 1920 宽后高 1200 > 1080：上下各溢出 60，由窗口裁掉，不压缩。
        let (w, h) = wallpaper_draw_size((1920, 1200), (1920.0, 1080.0));
        assert_eq!((w, h), (1920.0, 1200.0));
        assert!((w / h - 1920.0 / 1200.0).abs() < 0.001, "宽高比必须保持");
        // 超宽源图撑满后高度不足：仍按原比例，垂直居中留边。
        let (w, h) = wallpaper_draw_size((3840, 1600), (1920.0, 1080.0));
        assert_eq!((w, h), (1920.0, 800.0));
        // 屏幕尺寸未知时不产生非法值。
        assert_eq!(wallpaper_draw_size((800, 600), (0.0, 0.0)), (0.0, 0.0));
    }

    #[test]
    fn wallpaper_is_drawn_at_screen_coordinates() {
        let screen = (1920.0, 1080.0);
        let draw = wallpaper_draw_size((3840, 2160), screen);
        // 任务栏在底部：客户区原点就是屏幕原点，壁纸从 (0,0) 起画。
        assert_eq!(wallpaper_offset(draw, screen, (0.0, 0.0)), (0.0, 0.0));
        // 任务栏在左侧：客户区从屏幕 x=48 起，壁纸仍按屏幕坐标画，左边一截由窗口裁掉。
        assert_eq!(wallpaper_offset(draw, screen, (-48.0, 0.0)), (-48.0, 0.0));
        // 任务栏在顶部：纵向同理。
        assert_eq!(wallpaper_offset(draw, screen, (0.0, -40.0)), (0.0, -40.0));
        // 源图比屏幕高：上下对称溢出，窗口裁掉多出来的部分。
        let tall = wallpaper_draw_size((1920, 1200), screen);
        assert_eq!(wallpaper_offset(tall, screen, (0.0, 0.0)), (0.0, -60.0));
    }

    #[test]
    fn work_rect_covers_the_window_at_each_taskbar_edge() {
        // 窗口铺在工作区上：四种任务栏位置下工作区都正好等于窗口，列表从 (0,0) 起排。
        let scale = 2.0_f32; // 200%
        let cases = [
            // (工作区物理矩形, 客户区原点, 窗口逻辑尺寸, 期望逻辑矩形)
            ((0, 0, 3840, 2080), (0, 0), (1920.0, 1040.0)), // 任务栏在底部
            ((0, 80, 3840, 2160), (0, 80), (1920.0, 1040.0)), // 任务栏在顶部
            ((80, 0, 3840, 2160), (80, 0), (1880.0, 1080.0)), // 任务栏在左侧
            ((0, 0, 3760, 2160), (0, 0), (1880.0, 1080.0)), // 任务栏在右侧
        ];
        for (work, origin, window) in cases {
            let rect = work_rect_in_window(work, origin, window, scale);
            assert_eq!(
                (rect.x, rect.y, rect.w, rect.h),
                (0.0, 0.0, window.0, window.1),
                "工作区 {work:?}"
            );
        }
        // 外框还没校正到工作区（仍是整屏）时按实际偏移排，列表同样不会进任务栏。
        let rect = work_rect_in_window((0, 80, 3840, 2160), (0, 0), (1920.0, 1080.0), scale);
        assert_eq!((rect.x, rect.y, rect.w, rect.h), (0.0, 40.0, 1920.0, 1040.0));
        // 工作区读不到时退回整窗，不会排成 0 尺寸。
        let rect = work_rect_in_window((0, 0, 0, 0), (0, 0), (1920.0, 1080.0), scale);
        assert_eq!((rect.x, rect.y, rect.w, rect.h), (0.0, 0.0, 1920.0, 1080.0));
    }

    fn app() -> DesktopApp {
        let mut app = DesktopApp::new(Settings {
            takeover: false,
            write: true,
            icon_size: crate::settings::IconSize::Large,
            ..Settings::default()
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
    fn hover_tip_paints_near_the_pointer() {
        let mut app = app();
        app.relayout();
        if let Ok(mut state) = app.hover.lock() {
            state.tip = Some("类型：文本文档\r\n大小：1.0 KB (1,024 字节)".to_owned());
            state.hover = Some((0, (40.0, 60.0)));
            state.shown = true;
        }
        let mut target = Offscreen::new(420.0, 300.0, 1.0).unwrap();
        let mut ctx = Context::new(Theme::dark());
        ctx.frame(&mut target, &mut app);
        // 指针在 (40,60)，提示框从右下偏移 (54,78) 起，浅黄底放在这一段里。
        assert!(count_color(&target, 54.0, 200.0, 78.0, 140.0, 0xffffe1) > 200);
        // 框内应有深色文字像素。
        let dark = (80..135)
            .flat_map(|y| (55..250).map(move |x| (x, y)))
            .filter(|&(x, y)| {
                let value = pixel(&target, x as f32, y as f32);
                (value >> 16) & 0xff < 0x40 && (value >> 8) & 0xff < 0x40 && value & 0xff < 0x40
            })
            .count();
        assert!(dark > 30, "tooltip text pixels: {dark}");

        // 撤掉提示后同一区域恢复，说明浮层不是常驻。
        if let Ok(mut state) = app.hover.lock() {
            state.shown = false;
            state.tip = None;
        }
        target.invalidate();
        ctx.frame(&mut target, &mut app);
        assert_eq!(count_color(&target, 54.0, 200.0, 78.0, 140.0, 0xffffe1), 0);
    }

    #[test]
    fn paste_invalidation_only_blocks_the_same_clipboard_sequence() {
        // 序号与「刷新」时相同才失效；重新复制/剪切后序号变化即恢复。
        assert!(paste_blocked(Some(7), 7));
        assert!(!paste_blocked(Some(7), 8));
        assert!(!paste_blocked(None, 7));
    }

    #[test]
    fn rename_starts_with_the_base_name_selected() {
        let mut app = app();
        app.select_only(Some(0));
        app.start_rename();
        assert_eq!(app.rename_selection(), (0, 4));
        assert_eq!(app.renaming.as_ref().unwrap().1, "test.txt");

        let (_, mut name) = app.renaming.take().unwrap();
        app.rename_replace(&mut name, "new");
        assert_eq!(name, "new.txt");
        assert_eq!(app.rename_selection(), (3, 3));

        // 文件夹没有扩展名，整个名字默认选中。
        app.select_only(Some(1));
        app.start_rename();
        assert_eq!(app.rename_selection(), (0, "folder.name".chars().count()));
    }

    #[test]
    fn write_switch_guards_rename_and_delete() {
        // 关闭写开关后，改名与删除（含键盘 Delete 与 Shift+Delete）都不得触碰文件。
        let mut app = app();
        app.settings.write = false;
        app.select_only(Some(0));

        app.start_rename();
        assert!(app.renaming.is_none());

        app.delete_selection(false, false);
        assert!(app.last_delete.is_empty());
        app.delete_selection(true, false);
        assert!(app.last_delete.is_empty());

        // 重新打开后改名照常进入。
        app.settings.write = true;
        app.start_rename();
        assert!(app.renaming.is_some());
    }

    #[test]
    fn rename_edits_follow_the_caret_like_a_text_field() {
        let mut app = app();
        app.select_only(Some(0));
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
        app.select_only(Some(0));
        app.start_rename();
        app.rename_epoch = Arc::new(Mutex::new(Instant::now()));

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
        app.rename_epoch =
            Arc::new(Mutex::new(Instant::now() - std::time::Duration::from_millis(600)));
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
