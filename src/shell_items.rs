//! 桌面项读取、图标提取与打开/改名。只走本项目自己的 Win32 实现。

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr;

use windows::Win32::Foundation::S_OK;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::Controls::IImageList;
use windows::Win32::UI::Shell::Common::{ITEMIDLIST, STRRET};
use windows::Win32::UI::Shell::{
    IShellFolder, SHCONTF_FOLDERS, SHCONTF_INCLUDEHIDDEN, SHCONTF_NONFOLDERS, SHGDN_FORPARSING,
    SHGDN_NORMAL, SHGetDesktopFolder, SHGetImageList, SHIL_EXTRALARGE, SHIL_JUMBO, SHIL_LARGE,
    SHIL_SMALL, StrRetToBufW,
};
use windows_sys::Win32::Foundation::{ERROR_SUCCESS, HANDLE, HWND};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, GetDC, ReleaseDC,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM, GetFileAttributesW, INVALID_FILE_ATTRIBUTES,
};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows_sys::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_PublicDesktop, FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION,
    SHFILEINFOW, SHFILEOPSTRUCTW, SHGFI_DISPLAYNAME, SHGFI_ICON, SHGFI_LARGEICON, SHGFI_PIDL,
    SHGFI_TYPENAME,
    SHGFI_SMALLICON, SHGFI_SYSICONINDEX, SHEmptyRecycleBinW, SHOP_FILEPATH, SHERB_NOCONFIRMATION,
    SHERB_NOPROGRESSUI, SHERB_NOSOUND, SHFileOperationW, SHGetFileInfoW, SHGetKnownFolderPath,
    SHObjectProperties, SHParseDisplayName, ShellExecuteW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DI_NORMAL, DestroyIcon, DrawIconEx, HICON, SW_SHOWNORMAL,
};

use crate::settings::SortKey;

#[derive(Debug, Clone)]
pub struct ShellItem {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub icon: Option<(u32, u32, Vec<u8>)>,
}

/// 桌面空白菜单可新建的文档类型；Office 模板随程序内置，未装 Office 也能生成有效文档。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewDoc {
    Text,
    Word,
    Excel,
    PowerPoint,
}

impl NewDoc {
    fn base_name(self) -> &'static str {
        match self {
            Self::Text => "新建文本文档",
            Self::Word => "新建 Word 文档",
            Self::Excel => "新建 Excel 工作表",
            Self::PowerPoint => "新建 PowerPoint 演示文稿",
        }
    }

    fn extension(self) -> &'static str {
        match self {
            Self::Text => "txt",
            Self::Word => "docx",
            Self::Excel => "xlsx",
            Self::PowerPoint => "pptx",
        }
    }

    fn template(self) -> &'static [u8] {
        match self {
            Self::Text => &[],
            Self::Word => include_bytes!("../assets/new/blank.docx"),
            Self::Excel => include_bytes!("../assets/new/blank.xlsx"),
            Self::PowerPoint => include_bytes!("../assets/new/blank.pptx"),
        }
    }
}

/// 当前用户与公共桌面的目录列表，用于文件监视。
pub fn desktop_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for id in [&FOLDERID_Desktop, &FOLDERID_PublicDesktop] {
        if let Some(dir) = known_folder(id)
            && dir.is_dir()
            && !dirs.contains(&dir)
        {
            dirs.push(dir);
        }
    }
    dirs
}

/// 当前用户桌面目录，复制与拖入的目标。
pub fn desktop_dir() -> Option<PathBuf> {
    known_folder(&FOLDERID_Desktop)
}

fn known_folder(id: &windows_sys::core::GUID) -> Option<PathBuf> {
    let mut raw: windows_sys::core::PWSTR = ptr::null_mut();
    // SAFETY: id 是常量 GUID，raw 由本函数持有并在之后释放。
    let hr = unsafe { SHGetKnownFolderPath(id, 0, ptr::null_mut(), &mut raw) };
    if hr < 0 || raw.is_null() {
        return None;
    }
    let mut units = Vec::new();
    let mut i = 0;
    // SAFETY: SHGetKnownFolderPath 返回以 NUL 结尾的 CoTaskMem 字符串。
    unsafe {
        while *raw.add(i) != 0 {
            units.push(*raw.add(i));
            i += 1;
        }
        CoTaskMemFree(raw as *const c_void);
    }
    Some(PathBuf::from(String::from_utf16_lossy(&units)))
}

/// 枚举桌面命名空间：用户桌面、公共桌面与「此电脑 / 网络 / 回收站」等虚拟项一次取全。
/// `icon_size` 为列表当前档位的图标边长，重新枚举即可换一套图标。
/// `show_hidden` 为假时隐藏隐藏项；为真时显示隐藏项，但仍排除桌面配置这类隐藏系统文件。
pub fn load(icon_size: u32, show_hidden: bool) -> Vec<ShellItem> {
    // SAFETY: COM 只在本函数内初始化，且只回退本函数自己初始化的那一次。
    let mut items = unsafe {
        // 只有 S_OK 表示本次真正初始化了 COM。S_FALSE 说明线程早已初始化（进程启动时
        // 已初始化 OLE，或 winit 建窗口时初始化过），这时 CoUninitialize 会减掉别人的
        // 引用计数，之后的 Shell 调用与拖放就会失败。
        let started = CoInitializeEx(None, COINIT_APARTMENTTHREADED) == S_OK;
        let items = enumerate_desktop(icon_size, show_hidden);
        if started {
            CoUninitialize();
        }
        items
    };
    if items.is_empty() {
        items = load_folders(icon_size);
    }
    items.retain(|item| visible_on_desktop(&item.path, show_hidden));
    add_virtual_items(&mut items, icon_size);
    items.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    items
}

/// 按资源管理器的默认规则决定桌面项是否可见：隐藏项需显式开启，
/// 隐藏且带系统属性的文件（如 desktop.ini）始终不显示。
fn visible_on_desktop(path: &Path, show_hidden: bool) -> bool {
    if path.to_string_lossy().starts_with("::") {
        return true;
    }
    // SAFETY: path 是本进程持有的合法路径，转换为以 NUL 结尾的宽字符后只读。
    let attrs = unsafe { GetFileAttributesW(wide(path).as_ptr()) };
    if attrs == INVALID_FILE_ATTRIBUTES {
        return true;
    }
    let hidden = attrs & FILE_ATTRIBUTE_HIDDEN != 0;
    if !hidden {
        return true;
    }
    show_hidden && attrs & FILE_ATTRIBUTE_SYSTEM == 0
}

/// 按指定依据排序；文件夹始终在前，同值时按名称不区分大小写。
pub fn sort_items(items: &mut [ShellItem], key: SortKey, descending: bool) {
    items.sort_by(|a, b| {
        let folders = b.is_dir.cmp(&a.is_dir);
        if folders != std::cmp::Ordering::Equal {
            return folders;
        }
        let order = match key {
            SortKey::Name => std::cmp::Ordering::Equal,
            SortKey::Size => metadata_len(a).cmp(&metadata_len(b)),
            SortKey::Kind => kind_of(a).cmp(&kind_of(b)),
            SortKey::Modified => metadata_time(a).cmp(&metadata_time(b)),
        };
        let order = order.then_with(|| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
        });
        if descending { order.reverse() } else { order }
    });
}

fn metadata_len(item: &ShellItem) -> u64 {
    std::fs::metadata(&item.path).map_or(0, |meta| meta.len())
}

fn metadata_time(item: &ShellItem) -> Option<std::time::SystemTime> {
    std::fs::metadata(&item.path)
        .ok()
        .and_then(|meta| meta.modified().ok())
}

fn kind_of(item: &ShellItem) -> String {
    if item.is_dir {
        return String::new();
    }
    item.path
        .extension()
        .map(|ext| ext.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

/// 桌面视图会额外注入「此电脑 / 网络 / 回收站」；IShellFolder 枚举不到它们，按桌面图标设置补齐。
fn add_virtual_items(items: &mut Vec<ShellItem>, icon_size: u32) {
    for clsid in [
        "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}",
        "::{F02C1A0D-BE21-4350-88B0-7367FC96EF3C}",
        "::{645FF040-5081-101B-9F08-00AA002F954E}",
    ] {
        let path = PathBuf::from(clsid);
        if items.iter().any(|item| item.path == path) || hidden_on_desktop(clsid) {
            continue;
        }
        if let Some(item) = virtual_item(clsid, icon_size) {
            items.push(item);
        }
    }
}

fn hidden_on_desktop(clsid: &str) -> bool {
    const KEY: &str =
        "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\HideDesktopIcons\\NewStartPanel";
    let key = wide(Path::new(KEY));
    let name = clsid.strip_prefix("::").unwrap_or(clsid);
    let value = wide(Path::new(name));
    let mut data = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: 键名与值名以 NUL 结尾，data 与 size 是本栈变量。
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_DWORD,
            ptr::null_mut(),
            (&mut data as *mut u32).cast(),
            &mut size,
        )
    };
    status == ERROR_SUCCESS && data == 1
}

fn virtual_item(clsid: &str, icon_size: u32) -> Option<ShellItem> {
    let name = wide(Path::new(clsid));
    let mut pidl: *mut windows_sys::Win32::UI::Shell::Common::ITEMIDLIST = ptr::null_mut();
    // SAFETY: clsid 以 NUL 结尾；pidl 由 shell 分配，读完释放。
    let hr = unsafe {
        SHParseDisplayName(
            name.as_ptr(),
            ptr::null_mut(),
            &mut pidl,
            0,
            ptr::null_mut(),
        )
    };
    if hr < 0 || pidl.is_null() {
        return None;
    }
    let mut info = SHFILEINFOW::default();
    // SAFETY: SHGFI_PIDL 时首个参数是 PIDL；info 是本栈结构。
    let _ = unsafe {
        SHGetFileInfoW(
            pidl.cast::<u16>(),
            0,
            &mut info,
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_PIDL | SHGFI_DISPLAYNAME,
        )
    };
    let icon = icon_rgba_pidl(pidl.cast(), icon_size);
    let len = info
        .szDisplayName
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(0);
    let name = if len == 0 {
        clsid.to_owned()
    } else {
        String::from_utf16_lossy(&info.szDisplayName[..len])
    };
    // SAFETY: pidl 由 SHParseDisplayName 分配。
    unsafe {
        CoTaskMemFree(pidl.cast());
    }
    Some(ShellItem {
        name,
        path: PathBuf::from(clsid),
        is_dir: true,
        icon,
    })
}

unsafe fn enumerate_desktop(icon_size: u32, show_hidden: bool) -> Vec<ShellItem> {
    // SAFETY: 调用方保证 COM 已初始化；所有 shell 指针都在本轮释放。
    let Ok(desktop) = (unsafe { SHGetDesktopFolder() }) else {
        return Vec::new();
    };
    let mut flags = (SHCONTF_FOLDERS.0 | SHCONTF_NONFOLDERS.0) as u32;
    if show_hidden {
        flags |= SHCONTF_INCLUDEHIDDEN.0 as u32;
    }
    let mut enumerator = None;
    // SAFETY: desktop 有效，enumerator 是本栈变量。
    let hr = unsafe {
        desktop.EnumObjects(
            windows::Win32::Foundation::HWND(ptr::null_mut()),
            flags,
            &mut enumerator,
        )
    };
    if hr.is_err() {
        return Vec::new();
    }
    let Some(enumerator) = enumerator else {
        return Vec::new();
    };
    let mut items = Vec::new();
    loop {
        let pidl: *mut ITEMIDLIST = ptr::null_mut();
        let mut fetched = 0u32;
        // SAFETY: pidl 与 fetched 都是本栈变量，枚举器有效。
        let hr = unsafe { enumerator.Next(&mut [pidl], Some(&mut fetched)) };
        if hr.is_err() || fetched == 0 || pidl.is_null() {
            break;
        }
        // SAFETY: pidl 属于 desktop，read_item 内部只读。
        let item = unsafe { read_item(&desktop, pidl, icon_size) };
        // SAFETY: PIDL 由 IEnumIDList 分配，读完由调用方释放。
        unsafe {
            CoTaskMemFree(pidl as *const c_void);
        }
        if let Some(item) = item {
            items.push(item);
        }
    }
    items.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    items
}

unsafe fn read_item(desktop: &IShellFolder, pidl: *mut ITEMIDLIST, icon_size: u32) -> Option<ShellItem> {
    // SAFETY: 调用方保证 pidl 在本次调用期间有效。
    let name = unsafe { display_name(desktop, pidl, SHGDN_NORMAL, 260)? };
    let parsing = unsafe { display_name(desktop, pidl, SHGDN_FORPARSING, 1024)? };
    let path = PathBuf::from(parsing);
    let is_dir = path.is_dir() || path.to_string_lossy().starts_with("::");
    Some(ShellItem {
        name,
        path,
        is_dir,
        icon: icon_rgba_pidl(pidl, icon_size),
    })
}

unsafe fn display_name(
    folder: &IShellFolder,
    pidl: *mut ITEMIDLIST,
    flags: windows::Win32::UI::Shell::SHGDNF,
    capacity: usize,
) -> Option<String> {
    let mut strret = STRRET::default();
    // SAFETY: folder 与 pidl 有效，strret 是本栈变量。
    unsafe { folder.GetDisplayNameOf(pidl, flags, &mut strret).ok()? };
    let mut buffer = vec![0u16; capacity];
    // SAFETY: strret 已填充，buffer 足够长。
    unsafe { StrRetToBufW(&mut strret, Some(pidl), &mut buffer).ok()? };
    let len = buffer
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(buffer.len());
    if len == 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&buffer[..len]))
}

fn load_folders(icon_size: u32) -> Vec<ShellItem> {
    let mut seen = Vec::new();
    let mut items = Vec::new();
    for dir in desktop_dirs() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.eq_ignore_ascii_case("desktop.ini") || seen.contains(&name.to_lowercase()) {
                continue;
            }
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            seen.push(name.to_lowercase());
            items.push(ShellItem {
                is_dir: file_type.is_dir(),
                icon: icon_rgba(&path, icon_size),
                name,
                path,
            });
        }
    }
    items.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    items
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

/// 从 shell 图像列表取最接近目标尺寸的图标，再按目标尺寸绘制；失败时回退到
/// SHGFI_SMALLICON/SHGFI_LARGEICON。
fn system_icon(index: i32, size: u32) -> Option<(u32, u32, Vec<u8>)> {
    if index < 0 {
        return None;
    }
    let list_id = if size <= 16 {
        SHIL_SMALL
    } else if size <= 32 {
        SHIL_LARGE
    } else if size <= 48 {
        SHIL_EXTRALARGE
    } else {
        // 高 DPI 下 32 逻辑像素可能对应 64 物理像素以上；JUMBO 缩小后比 48 放大更清晰。
        SHIL_JUMBO
    };
    // SAFETY: COM 已由 load 初始化；IImageList 与 HICON 用完即释放。
    unsafe {
        let list: IImageList = SHGetImageList(list_id as i32).ok()?;
        let icon = list.GetIcon(index, 1).ok()?;
        let result = dib_from_icon(icon.0, size);
        let _ = DestroyIcon(icon.0);
        result
    }
}

fn fallback_icon_rgba(
    pidl: Option<*mut ITEMIDLIST>,
    path: Option<&Path>,
    size: u32,
) -> Option<(u32, u32, Vec<u8>)> {
    let name = path.map(wide);
    let mut info = SHFILEINFOW::default();
    let scale = if size <= 16 {
        SHGFI_SMALLICON
    } else {
        SHGFI_LARGEICON
    };
    let flags = SHGFI_ICON | scale | if pidl.is_some() { SHGFI_PIDL } else { 0 };
    let first = match pidl {
        Some(pidl) => pidl.cast::<u16>(),
        None => name.as_ref().map_or(ptr::null(), |name| name.as_ptr()),
    };
    // SAFETY: 首个参数是按 flags 传入的有效路径或 PIDL；info 是本栈结构。
    let ok = unsafe {
        SHGetFileInfoW(
            first,
            0,
            &mut info,
            std::mem::size_of::<SHFILEINFOW>() as u32,
            flags,
        )
    };
    if ok == 0 || info.hIcon.is_null() {
        return None;
    }
    let result = dib_from_icon(info.hIcon, size);
    // SAFETY: SHGetFileInfoW 返回的图标由调用方销毁。
    unsafe {
        DestroyIcon(info.hIcon);
    }
    result
}

/// 用 SHGetFileInfoW 取系统图标索引，再画进 32 位 DIB 得到 RGBA 像素。
fn icon_rgba(path: &Path, size: u32) -> Option<(u32, u32, Vec<u8>)> {
    let name = wide(path);
    let mut info = SHFILEINFOW::default();
    // SAFETY: name 以 NUL 结尾，info 是本栈上的有效结构。
    let ok = unsafe {
        SHGetFileInfoW(
            name.as_ptr(),
            0,
            &mut info,
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_SYSICONINDEX,
        )
    };
    if ok != 0
        && let Some(icon) = system_icon(info.iIcon, size)
    {
        return Some(icon);
    }
    fallback_icon_rgba(None, Some(path), size)
}

fn icon_rgba_pidl(pidl: *mut ITEMIDLIST, size: u32) -> Option<(u32, u32, Vec<u8>)> {
    let mut info = SHFILEINFOW::default();
    // SAFETY: SHGFI_PIDL 时首个参数是 PIDL；info 是本栈结构。
    let ok = unsafe {
        SHGetFileInfoW(
            pidl.cast::<u16>(),
            0,
            &mut info,
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_SYSICONINDEX | SHGFI_PIDL,
        )
    };
    if ok != 0
        && let Some(icon) = system_icon(info.iIcon, size)
    {
        return Some(icon);
    }
    fallback_icon_rgba(Some(pidl), None, size)
}

/// 自下而上存储的 32 位 BGRA DIB 转成 CPUI 要的不透明 RGBA。
///
/// `CreateDIBSection` 的 `biHeight` 为正时，内存首行是图像末行；
/// 直接按内存顺序读会让整批图标上下颠倒。`DrawIconEx` 写入的是预乘 alpha，
/// 不还原会让半透明边缘压暗，看起来像图标自带黑描边。
fn rgba_from_bgra_bottom_up(bgra: &[u8], size: u32) -> Vec<u8> {
    let row_bytes = size as usize * 4;
    let mut rgba = vec![0u8; row_bytes * size as usize];
    for row in 0..size as usize {
        let source_row = size as usize - 1 - row;
        let source = &bgra[source_row * row_bytes..(source_row + 1) * row_bytes];
        let target = &mut rgba[row * row_bytes..(row + 1) * row_bytes];
        for (pixel, out) in source.chunks_exact(4).zip(target.chunks_exact_mut(4)) {
            let alpha = u32::from(pixel[3]);
            if alpha == 0 {
                continue;
            }
            let unpremultiply = |value: u8| {
                ((u32::from(value) * 255 + alpha / 2) / alpha).min(255) as u8
            };
            out[0] = unpremultiply(pixel[2]);
            out[1] = unpremultiply(pixel[1]);
            out[2] = unpremultiply(pixel[0]);
            out[3] = pixel[3];
        }
    }
    rgba
}

fn dib_from_icon(icon: HICON, size: u32) -> Option<(u32, u32, Vec<u8>)> {
    // SAFETY: 取得屏幕 DC，随后在同一函数内释放。
    let screen = unsafe { GetDC(ptr::null_mut()) };
    if screen.is_null() {
        return None;
    }
    // SAFETY: screen 是当前有效 DC。
    let dc = unsafe { CreateCompatibleDC(screen) };
    let mut bitmap_info = BITMAPINFO::default();
    bitmap_info.bmiHeader.biSize =
        std::mem::size_of::<windows_sys::Win32::Graphics::Gdi::BITMAPINFOHEADER>() as u32;
    bitmap_info.bmiHeader.biWidth = size as i32;
    bitmap_info.bmiHeader.biHeight = size as i32;
    bitmap_info.bmiHeader.biPlanes = 1;
    bitmap_info.bmiHeader.biBitCount = 32;
    bitmap_info.bmiHeader.biCompression = BI_RGB;
    let mut bits: *mut c_void = ptr::null_mut();
    // SAFETY: bitmap_info 与 bits 都是本栈变量，dc 有效。
    let bitmap = unsafe {
        CreateDIBSection(
            dc,
            &bitmap_info,
            DIB_RGB_COLORS,
            &mut bits,
            ptr::null_mut(),
            0,
        )
    };
    if bitmap.is_null() || bits.is_null() {
        // SAFETY: dc 有效，bitmap 可能为空，DeleteObject 接受空句柄。
        unsafe {
            DeleteDC(dc);
            ReleaseDC(ptr::null_mut(), screen);
        }
        return None;
    }
    // SAFETY: bitmap 已选入 dc，icon 有效。
    unsafe {
        let old = windows_sys::Win32::Graphics::Gdi::SelectObject(dc, bitmap);
        DrawIconEx(
            dc,
            0,
            0,
            icon,
            size as i32,
            size as i32,
            0,
            ptr::null_mut(),
            DI_NORMAL,
        );
        let len = (size as usize) * (size as usize) * 4;
        let bgra = std::slice::from_raw_parts(bits.cast::<u8>(), len);
        let rgba = rgba_from_bgra_bottom_up(bgra, size);
        windows_sys::Win32::Graphics::Gdi::SelectObject(dc, old);
        DeleteObject(bitmap);
        DeleteDC(dc);
        ReleaseDC(ptr::null_mut(), screen);
        Some((size, size, rgba))
    }
}

/// 用 Windows 默认程序打开一项；虚拟桌面项交给资源管理器。
pub fn open(item: &ShellItem, hwnd: HWND) {
    let verb: Vec<u16> = "open\0".encode_utf16().collect();
    let text = item.path.to_string_lossy();
    if text.starts_with("::") {
        let explorer: Vec<u16> = "explorer.exe\0".encode_utf16().collect();
        let argument: Vec<u16> = text.encode_utf16().chain([0]).collect();
        // SAFETY: 字符串都以 NUL 结尾，参数是 "::{CLSID}" 形式的命名空间项。
        unsafe {
            ShellExecuteW(
                hwnd,
                verb.as_ptr(),
                explorer.as_ptr(),
                argument.as_ptr(),
                ptr::null(),
                SW_SHOWNORMAL,
            );
        }
        return;
    }
    let file = wide(&item.path);
    // SAFETY: 字符串都以 NUL 结尾，hwnd 可为桌面窗口。
    unsafe {
        ShellExecuteW(
            hwnd,
            verb.as_ptr(),
            file.as_ptr(),
            ptr::null(),
            ptr::null(),
            SW_SHOWNORMAL,
        );
    }
}

/// 悬停提示文本：类型、大小、修改日期，多行用 CRLF 分隔，与资源管理器悬停看到的一致。
///
/// 不依赖 `IQueryInfo::GetInfoTip`：桌面文件大多没有该接口实现的提示串，
/// 取回来是空的（或错误对象），所以直接按资源管理器展示的三项组合。
pub fn info_tip(path: &Path) -> Option<String> {
    if let Some(text) = virtual_tip(path) {
        return Some(text.to_owned());
    }
    let meta = std::fs::metadata(path).ok()?;
    let mut lines = vec![format!("类型：{}", type_name(path, meta.is_dir()))];
    if !meta.is_dir() {
        lines.push(format!("大小：{}", human_size(meta.len())));
    }
    if let Ok(modified) = meta.modified()
        && let Some(text) = local_time_text(modified)
    {
        lines.push(format!("修改日期：{text}"));
    }
    Some(lines.join("\r\n"))
}

/// 「此电脑 / 网络 / 回收站」这类虚拟项没有文件系统元数据，按系统说明文字给提示。
fn virtual_tip(path: &Path) -> Option<&'static str> {
    match path.to_string_lossy().to_ascii_uppercase().as_str() {
        "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}" => {
            Some("显示连接到此计算机的驱动器和硬件。")
        }
        "::{F02C1A0D-BE21-4350-88B0-7367FC96EF3C}" => Some("显示网络上的计算机和设备。"),
        "::{645FF040-5081-101B-9F08-00AA002F954E}" => Some("显示已删除的文件和文件夹。"),
        _ => None,
    }
}

/// Shell 的类型名（如「文本文档」「快捷方式」「文件夹」）；取不到时按目录/扩展名兜底。
fn type_name(path: &Path, is_dir: bool) -> String {
    let file = wide(path);
    let mut info: SHFILEINFOW = unsafe { std::mem::zeroed() };
    // SAFETY: file 以 NUL 结尾；info 是本栈结构，只由系统填写。
    let ok = unsafe {
        SHGetFileInfoW(
            file.as_ptr(),
            0,
            &mut info,
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_TYPENAME,
        )
    };
    if ok != 0 {
        let len = info
            .szTypeName
            .iter()
            .position(|unit| *unit == 0)
            .unwrap_or(info.szTypeName.len());
        if len > 0 {
            return String::from_utf16_lossy(&info.szTypeName[..len]);
        }
    }
    if is_dir {
        return "文件夹".to_owned();
    }
    match path
        .extension()
        .map(|ext| ext.to_string_lossy().to_ascii_lowercase())
        .as_deref()
    {
        Some("lnk") => "快捷方式".to_owned(),
        Some("txt") => "文本文档".to_owned(),
        _ => "文件".to_owned(),
    }
}

/// 与资源管理器一致的大小写法：`1.23 MB (1,290,000 字节)`，小块直接给字节数。
fn human_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let value = bytes as f64;
    if value < KB {
        return format!("{bytes} 字节");
    }
    let (scaled, unit) = if value < MB {
        (value / KB, "KB")
    } else if value < GB {
        (value / MB, "MB")
    } else {
        (value / GB, "GB")
    };
    format!("{scaled:.1} {unit} ({} 字节)", group_digits(bytes))
}

/// 千位分组，只用于大小里的字节数。
fn group_digits(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// 修改时间换成本地时区文本 `YYYY-MM-DD HH:MM`，时区换算交给系统，自动处理夏令时。
fn local_time_text(modified: std::time::SystemTime) -> Option<String> {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::Time::SystemTimeToTzSpecificLocalTime;

    let since = modified
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let utc = system_time_from_unix(since.as_secs(), since.subsec_nanos());
    let mut local = SYSTEMTIME::default();
    // SAFETY: 空时区参数表示用当前时区；两个结构都是本栈变量。
    let ok = unsafe { SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) };
    if ok == 0 {
        return None;
    }
    Some(format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        local.wYear, local.wMonth, local.wDay, local.wHour, local.wMinute
    ))
}

/// Unix 秒数换成 SYSTEMTIME（UTC）；纯算术，便于单测。
fn system_time_from_unix(seconds: u64, nanos: u32) -> windows_sys::Win32::Foundation::SYSTEMTIME {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    let days = (seconds / 86_400) as i64;
    let rem = seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    SYSTEMTIME {
        wYear: year as u16,
        wMonth: month as u16,
        // SYSTEMTIME 里 0 是周日；1970-01-01 是周四。
        wDayOfWeek: ((days + 4).rem_euclid(7)) as u16,
        wDay: day as u16,
        wHour: (rem / 3_600) as u16,
        wMinute: ((rem % 3_600) / 60) as u16,
        wSecond: (rem % 60) as u16,
        wMilliseconds: (nanos / 1_000_000) as u16,
    }
}

/// 自 1970-01-01 起的天数换成公历年月日（Howard Hinnant 的 civil_from_days）。
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

/// 打开系统「属性」对话框。
///
/// 用 `SHObjectProperties` 而不是 `ShellExecuteW(..., "properties", ...)`：后者依赖文件类型
/// 是否注册了 `properties` 动词，多数桌面项（尤其虚拟项）没有，点了会毫无反应。
/// `SHObjectProperties` 是资源管理器打开属性页用的同一个 API，对任意对象都有效。
pub fn properties(path: &Path, hwnd: HWND) {
    let file = wide(path);
    // SAFETY: 字符串以 NUL 结尾，hwnd 是桌面覆盖窗口；SHOP_FILEPATH 走文件系统路径。
    unsafe {
        SHObjectProperties(hwnd, SHOP_FILEPATH as u32, file.as_ptr(), ptr::null());
    }
}

/// 移到回收站（不弹确认框，确认由调用方负责）。
pub fn move_to_recycle_bin(path: &Path) -> bool {
    let from: Vec<u16> = path.as_os_str().encode_wide().chain([0, 0]).collect();
    // SAFETY: from 以双 NUL 结尾；操作结构在调用期间有效。
    let mut operation: SHFILEOPSTRUCTW = unsafe { std::mem::zeroed() };
    operation.wFunc = FO_DELETE;
    operation.pFrom = from.as_ptr();
    operation.fFlags = (FOF_ALLOWUNDO | FOF_NOCONFIRMATION) as u16;
    // SAFETY: 路径与结构都有效。
    unsafe { SHFileOperationW(&mut operation) == 0 }
}

/// 永久删除文件或目录。
pub fn delete_permanently(path: &Path) -> std::io::Result<()> {
    if path.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
}

/// 清空回收站。
pub fn empty_recycle_bin(hwnd: HWND) -> bool {
    // SAFETY: hwnd 可为桌面窗口；所有确认都由调用方处理。
    unsafe {
        SHEmptyRecycleBinW(
            hwnd,
            ptr::null(),
            SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI | SHERB_NOSOUND,
        ) >= 0
    }
}

/// 把拖入桌面的文件复制进桌面目录；同名时追加序号。
pub fn drop_files(paths: &[PathBuf]) -> std::io::Result<Vec<PathBuf>> {
    let Some(dir) = desktop_dir() else {
        return Ok(Vec::new());
    };
    let mut copied = Vec::new();
    for path in paths.iter().filter(|path| path.is_file()) {
        let name = path.file_name().ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "拖入项没有文件名")
        })?;
        let target = unique_path(&dir.join(name));
        std::fs::copy(path, &target)?;
        copied.push(target);
    }
    Ok(copied)
}

/// 在桌面创建指定类型的空文档，同名时追加序号。Office 文档使用内置空白模板。
pub fn create_document(kind: NewDoc) -> std::io::Result<PathBuf> {
    let dir = desktop_dir().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::NotFound, "找不到桌面目录")
    })?;
    let name = format!("{}.{}", kind.base_name(), kind.extension());
    let path = unique_path(&dir.join(name));
    std::fs::write(&path, kind.template())?;
    Ok(path)
}

/// 从回收站按原始路径找回最近删除的项。
pub fn restore_deleted(original: &Path) -> std::io::Result<bool> {
    let Some(root) = std::env::var_os("SystemDrive")
        .map(|drive| PathBuf::from(drive).join("$Recycle.Bin"))
    else {
        return Ok(false);
    };
    let Ok(users) = std::fs::read_dir(&root) else {
        return Ok(false);
    };
    for user in users.flatten() {
        let Ok(entries) = std::fs::read_dir(user.path()) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with("$I") {
                continue;
            }
            let info_path = entry.path();
            let Ok(info) = std::fs::read(&info_path) else {
                continue;
            };
            let Some(path) = recycle_original_path(&info) else {
                continue;
            };
            if !path.to_string_lossy().eq_ignore_ascii_case(&original.to_string_lossy()) {
                continue;
            }
            let data_name = format!("$R{}", &name[2..]);
            let data_path = user.path().join(data_name);
            if !data_path.exists() || original.exists() {
                continue;
            }
            if let Some(parent) = original.parent() {
                std::fs::create_dir_all(parent)?;
            }
            if std::fs::rename(&data_path, original).is_err() {
                std::fs::copy(&data_path, original)?;
                let _ = std::fs::remove_file(&data_path);
            }
            let _ = std::fs::remove_file(&info_path);
            return Ok(true);
        }
    }
    Ok(false)
}

/// 解析回收站 `$I` 元数据里的原始路径；格式为版本、大小、删除时间、路径长度、UTF-16 路径。
fn recycle_original_path(info: &[u8]) -> Option<PathBuf> {
    if info.len() < 28 {
        return None;
    }
    let version = u64::from_le_bytes(info.get(0..8)?.try_into().ok()?);
    if version != 1 && version != 2 {
        return None;
    }
    let chars = u32::from_le_bytes(info.get(24..28)?.try_into().ok()?) as usize;
    if chars == 0 || chars > 32_768 {
        return None;
    }
    let end = 28usize.checked_add(chars.checked_mul(2)?)?;
    let units: Vec<u16> = info
        .get(28..end)?
        .chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect();
    let len = units.iter().position(|unit| *unit == 0).unwrap_or(units.len());
    if len == 0 {
        return None;
    }
    Some(PathBuf::from(String::from_utf16_lossy(&units[..len])))
}

/// 在桌面创建「新建文件夹」，同名时追加序号。
pub fn new_folder() -> std::io::Result<PathBuf> {
    let dir = desktop_dir().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::NotFound, "找不到桌面目录")
    })?;
    let path = unique_path(&dir.join("新建文件夹"));
    std::fs::create_dir(&path)?;
    Ok(path)
}

fn unique_path(path: &Path) -> PathBuf {
    if !path.exists() {
        return path.to_path_buf();
    }
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let extension = path
        .extension()
        .map(|ext| ext.to_string_lossy().into_owned());
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    for number in 2..1000 {
        let name = match &extension {
            Some(ext) => format!("{stem} ({number}).{ext}"),
            None => format!("{stem} ({number})"),
        };
        let candidate = parent.join(name);
        if !candidate.exists() {
            return candidate;
        }
    }
    path.to_path_buf()
}

/// 把剪贴板里的文件或文件夹复制/移动进桌面；同名时追加序号。
pub fn paste_files(paths: &[PathBuf], remove_source: bool) -> std::io::Result<()> {
    let Some(dir) = desktop_dir() else {
        return Ok(());
    };
    paste_into(&dir, paths, remove_source)
}

fn paste_into(dir: &Path, paths: &[PathBuf], remove_source: bool) -> std::io::Result<()> {
    for path in paths {
        if !path.exists() {
            continue;
        }
        if remove_source && path.parent() == Some(dir) {
            continue;
        }
        let Some(name) = path.file_name() else {
            continue;
        };
        let target = unique_path(&dir.join(name));
        if remove_source {
            if std::fs::rename(path, &target).is_err() {
                copy_any(path, &target)?;
                remove_any(path)?;
            }
        } else {
            copy_any(path, &target)?;
        }
    }
    Ok(())
}

fn copy_any(source: &Path, target: &Path) -> std::io::Result<()> {
    if source.is_dir() {
        copy_dir(source, target)
    } else {
        std::fs::copy(source, target).map(|_| ())
    }
}

fn copy_dir(source: &Path, target: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(target)?;
    for entry in std::fs::read_dir(source)? {
        let entry = entry?;
        let to = target.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &to)?;
        } else {
            std::fs::copy(entry.path(), to)?;
        }
    }
    Ok(())
}

fn remove_any(path: &Path) -> std::io::Result<()> {
    if path.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
}

/// 重命名一项。写开关由调用方检查；新名字没带扩展名时保留原扩展名，
/// 这样重命名快捷方式不会把 `.lnk` 丢掉。
pub fn rename(item: &ShellItem, new_name: &str) -> std::io::Result<()> {
    let target = renamed_path(&item.path, new_name)
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "桌面项没有父目录"))?;
    std::fs::rename(&item.path, target)
}

/// 新名字没带扩展名时保留原扩展名，重命名快捷方式不会把 `.lnk` 丢掉。
fn renamed_path(path: &Path, new_name: &str) -> Option<PathBuf> {
    let parent = path.parent()?;
    let target_name = if Path::new(new_name).extension().is_some() {
        new_name.to_owned()
    } else if let Some(extension) = path.extension() {
        format!("{new_name}.{}", extension.to_string_lossy())
    } else {
        new_name.to_owned()
    };
    Some(parent.join(target_name))
}

/// 保留 HANDLE 导入，便于以后加入目录句柄监视；当前桌面读取不需要它。
#[allow(dead_code)]
fn _handle_type(_: HANDLE) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_rows_are_flipped_out_of_the_dib() {
        // 2×2 的自下而上 DIB：内存首行是图像末行。
        // BGRA 里 [255,0,0,255] 是纯蓝，[0,0,255,255] 是纯红。
        let blue = [255u8, 0, 0, 0xff];
        let red = [0u8, 0, 0xff, 0xff];
        let bgra: Vec<u8> = [blue, blue, red, red].concat();
        let rgba = rgba_from_bgra_bottom_up(&bgra, 2);
        // 输出首行应是图像首行（红），通道也从 BGRA 转成 RGBA。
        assert_eq!(&rgba[0..4], &[0xff, 0, 0, 0xff]);
        assert_eq!(&rgba[8..12], &[0, 0, 0xff, 0xff]);
        // 全透明像素保持全零。
        let clear = [0u8; 16];
        assert_eq!(rgba_from_bgra_bottom_up(&clear, 2), vec![0u8; 16]);
        // 半透明像素还原预乘：(64×255+64)/128 = 128。
        let premultiplied = [64u8, 64, 64, 128];
        assert_eq!(
            rgba_from_bgra_bottom_up(&premultiplied, 1),
            vec![128, 128, 128, 128]
        );
    }

    #[test]
    fn human_size_matches_explorer_style() {
        assert_eq!(human_size(0), "0 字节");
        assert_eq!(human_size(1023), "1023 字节");
        assert_eq!(human_size(1024), "1.0 KB (1,024 字节)");
        assert_eq!(human_size(1_290_000), "1.2 MB (1,290,000 字节)");
        assert_eq!(human_size(3_200_000_000), "3.0 GB (3,200,000,000 字节)");
    }

    #[test]
    fn unix_seconds_convert_to_utc_calendar_date() {
        // 2026-12-09T13:41:00Z
        let time = system_time_from_unix(1_796_823_660, 0);
        assert_eq!(time.wYear, 2026);
        assert_eq!(time.wMonth, 12);
        assert_eq!(time.wDay, 9);
        assert_eq!(time.wHour, 13);
        assert_eq!(time.wMinute, 41);
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(59), (1970, 3, 1));
    }

    #[test]
    fn virtual_items_get_static_tips() {
        assert!(virtual_tip(Path::new("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}")).is_some());
        assert!(virtual_tip(Path::new("C:\\Windows")).is_none());
    }

    #[test]
    #[ignore]
    fn debug_info_tip() {
        for dir in desktop_dirs() {
            eprintln!("dir: {dir:?}");
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten().take(4) {
                let path = entry.path();
                eprintln!("  {:?} => {:?}", path, info_tip(&path));
            }
        }
    }

    #[test]
    fn rename_keeps_original_extension() {
        assert_eq!(
            renamed_path(Path::new("C:\\Desktop\\Chrome.lnk"), "Browser"),
            Some(PathBuf::from("C:\\Desktop\\Browser.lnk"))
        );
        assert_eq!(
            renamed_path(Path::new("C:\\Desktop\\note.txt"), "note.md"),
            Some(PathBuf::from("C:\\Desktop\\note.md"))
        );
    }

    #[test]
    fn recycle_info_reads_the_original_path() {
        let path = "C:\\Users\\me\\Desktop\\a.txt";
        let units: Vec<u16> = path.encode_utf16().chain([0]).collect();
        let mut info = Vec::new();
        info.extend_from_slice(&2u64.to_le_bytes());
        info.extend_from_slice(&0u64.to_le_bytes());
        info.extend_from_slice(&0u64.to_le_bytes());
        info.extend_from_slice(&(units.len() as u32).to_le_bytes());
        for unit in units {
            info.extend_from_slice(&unit.to_le_bytes());
        }
        assert_eq!(recycle_original_path(&info), Some(PathBuf::from(path)));
    }

    #[test]
    fn office_templates_are_zip_packages() {
        for kind in [NewDoc::Word, NewDoc::Excel, NewDoc::PowerPoint] {
            assert!(kind.template().starts_with(b"PK"));
        }
        assert!(NewDoc::Text.template().is_empty());
    }

    #[test]
    fn paste_copies_and_avoids_overwriting() {
        let root = std::env::temp_dir().join(format!("cpui-paste-{}", std::process::id()));
        let source = root.join("source");
        let target = root.join("target");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(&target).unwrap();
        let file = source.join("a.txt");
        std::fs::write(&file, b"one").unwrap();
        paste_into(&target, std::slice::from_ref(&file), false).unwrap();
        paste_into(&target, std::slice::from_ref(&file), false).unwrap();
        assert!(target.join("a.txt").is_file());
        assert!(target.join("a (2).txt").is_file());
        let _ = std::fs::remove_dir_all(&root);
    }

    fn item(name: &str, is_dir: bool) -> ShellItem {
        ShellItem {
            name: name.into(),
            path: PathBuf::from(name),
            is_dir,
            icon: None,
        }
    }

    #[test]
    fn sort_keeps_folders_first_and_honours_direction() {
        let mut items = vec![
            item("b.txt", false),
            item("Folder", true),
            item("a.txt", false),
            item("Zeta", true),
        ];
        sort_items(&mut items, SortKey::Name, false);
        let names: Vec<&str> = items.iter().map(|item| item.name.as_str()).collect();
        assert_eq!(names, ["Folder", "Zeta", "a.txt", "b.txt"]);

        sort_items(&mut items, SortKey::Name, true);
        let names: Vec<&str> = items.iter().map(|item| item.name.as_str()).collect();
        // 降序只反转文件与文件、文件夹与文件夹之间的顺序，文件夹仍在最前。
        assert_eq!(names, ["Zeta", "Folder", "b.txt", "a.txt"]);

        sort_items(&mut items, SortKey::Kind, false);
        let names: Vec<&str> = items.iter().map(|item| item.name.as_str()).collect();
        assert_eq!(names, ["Folder", "Zeta", "a.txt", "b.txt"]);
    }
}
