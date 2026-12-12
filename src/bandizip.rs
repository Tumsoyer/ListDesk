//! 把压缩 / 解压交给已安装的 Bandizip：本进程只负责启动它。
//!
//! 入口只出现在桌面项右键菜单里，检出安装才显示：压缩时本进程只定目标名与启动参数，
//! 进度、覆盖策略归 Bandizip；本项目不跟踪任务，也不实现任何压缩格式。
//! 安装位置取自注册表 `ProgramFolder`，可执行文件按大版本不同的文件名依次探测。

#![allow(unsafe_code)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::ptr;

use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW,
};

/// 右键菜单里那一条入口。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    /// 压缩到菜单上写明的目标文件；路径在弹出菜单时就算好，动作直接照用。
    Compress(PathBuf),
    /// Bandizip 的「自动解压」：落到哪里由它按压缩包内容决定。
    Extract,
}

impl Entry {
    /// 菜单文字：压缩时直接写目标压缩包名，解压只有固定一条。
    pub fn label(&self) -> String {
        match self {
            Entry::Compress(target) => {
                let name = target
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                format!("压缩为 {name}")
            }
            Entry::Extract => "自动解压".to_owned(),
        }
    }
}

/// Bandizip 支持的压缩包扩展名；只用于决定菜单显示「压缩」还是「解压」。
const ARCHIVE_EXTENSIONS: [&str; 12] = [
    "zip", "zipx", "7z", "rar", "tar", "gz", "tgz", "bz2", "xz", "lzh", "cab", "iso",
];

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// 读取一个安装根下的 `ProgramFolder`；值不存在时返回 `None`。
fn program_folder(root: HKEY, path: &str) -> Option<PathBuf> {
    let mut buffer = [0u16; 512];
    let mut size = std::mem::size_of_val(&buffer) as u32;
    // SAFETY: 键名、值名都以 NUL 结尾；缓冲区由本栈持有，size 与容量一致。
    let status = unsafe {
        RegGetValueW(
            root,
            wide(path).as_ptr(),
            wide("ProgramFolder").as_ptr(),
            RRF_RT_REG_SZ,
            ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    let mut units = (size as usize / 2).min(buffer.len());
    while units > 0 && buffer[units - 1] == 0 {
        units -= 1;
    }
    if units == 0 {
        return None;
    }
    let text = String::from_utf16_lossy(&buffer[..units]);
    let dir = PathBuf::from(text.trim_end_matches(['\\', '/']));
    dir.is_dir().then_some(dir)
}

fn install_dirs() -> Vec<PathBuf> {
    [
        (HKEY_LOCAL_MACHINE, "Software\\Bandizip"),
        (HKEY_LOCAL_MACHINE, "Software\\WOW6432Node\\Bandizip"),
        (HKEY_CURRENT_USER, "Software\\Bandizip"),
    ]
    .into_iter()
    .filter_map(|(root, path)| program_folder(root, path))
    .collect()
}

/// 安装目录里的命令入口：6.x 是 `bc.exe`，7.x 文档写 `bz.exe`；
/// `Bandizip.exe` 始终存在，优先用它，启动时不会带控制台窗口。
fn executable() -> Option<PathBuf> {
    install_dirs().into_iter().find_map(|dir| {
        ["Bandizip.exe", "bc.exe", "bz.exe"]
            .into_iter()
            .map(|name| dir.join(name))
            .find(|path| path.is_file())
    })
}

/// 是否检出 Bandizip；菜单据此决定是否显示入口。
pub fn installed() -> bool {
    executable().is_some()
}

/// 由选中项决定入口：单个压缩包给「自动解压」，其余给带目标文件名的「压缩」；
/// 多个压缩包不提供入口，避免把压缩包再压一层。
pub fn entry_for(paths: &[PathBuf]) -> Option<Entry> {
    if paths.is_empty() {
        return None;
    }
    if paths.iter().all(|path| is_archive(path)) {
        (paths.len() == 1).then_some(Entry::Extract)
    } else {
        archive_target(paths).map(Entry::Compress)
    }
}

pub fn is_archive(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            ARCHIVE_EXTENSIONS
                .iter()
                .any(|known| extension.eq_ignore_ascii_case(known))
        })
}

/// 压缩到桌面上的新压缩包，名称规则与资源管理器一致：
/// 单个项用主名，多个项用所在文件夹名；重名追加 (2)、(3)。
fn archive_target(paths: &[PathBuf]) -> Option<PathBuf> {
    let first = paths.first()?;
    let dir = first.parent()?;
    let stem = if paths.len() == 1 {
        first.file_stem()?.to_string_lossy().into_owned()
    } else {
        dir.file_name()?.to_string_lossy().into_owned()
    };
    let stem = if stem.is_empty() {
        "新建压缩文件夹".to_owned()
    } else {
        stem
    };
    let mut candidate = dir.join(format!("{stem}.zip"));
    let mut index = 1;
    while candidate.exists() && index < 1000 {
        index += 1;
        candidate = dir.join(format!("{stem} ({index}).zip"));
    }
    Some(candidate)
}

/// 启动 Bandizip 压缩选中的项；目标名由菜单那一条传入，不等待、不跟踪进度。
pub fn compress(paths: &[PathBuf], target: &Path) -> std::io::Result<()> {
    let exe = executable().ok_or_else(not_installed)?;
    let mut command = Command::new(exe);
    command.arg("c").arg(target).args(paths);
    if let Some(dir) = paths.first().and_then(|path| path.parent()) {
        command.current_dir(dir);
    }
    spawn(command)
}

/// 交出解压：用 Bandizip 的「自动解压」，按压缩包内容决定落到旁边的文件还是新文件夹。
pub fn extract(archive: &Path) -> std::io::Result<()> {
    let exe = executable().ok_or_else(not_installed)?;
    let mut command = Command::new(exe);
    command.arg("x").arg("-target:auto").arg(archive);
    if let Some(dir) = archive.parent() {
        command.current_dir(dir);
    }
    spawn(command)
}

fn not_installed() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::NotFound, "未安装 Bandizip")
}

fn spawn(mut command: Command) -> std::io::Result<()> {
    use std::os::windows::process::CommandExt;
    // Bandizip.exe 是 GUI 程序；回退到 bc.exe / bz.exe 时用它避免闪一个控制台窗口。
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);
    command.spawn().map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_extensions_are_recognized() {
        assert!(is_archive(Path::new("a.zip")));
        assert!(is_archive(Path::new("B.7Z")));
        assert!(is_archive(Path::new("c.tar.gz")));
        assert!(!is_archive(Path::new("d.txt")));
        assert!(!is_archive(Path::new("e")));
    }

    #[test]
    fn entry_follows_the_selection() {
        let one = [PathBuf::from("C:/no-such-dir/a.txt")];
        assert_eq!(
            entry_for(&one),
            Some(Entry::Compress(PathBuf::from("C:/no-such-dir/a.zip")))
        );

        let archive = [PathBuf::from("C:/no-such-dir/a.zip")];
        assert_eq!(entry_for(&archive), Some(Entry::Extract));

        // 多个压缩包不入口，避免再压一层。
        let archives = [
            PathBuf::from("C:/no-such-dir/a.zip"),
            PathBuf::from("C:/no-such-dir/b.7z"),
        ];
        assert_eq!(entry_for(&archives), None);

        // 压缩包与普通项混合时按普通压缩处理，名字取所在文件夹。
        let mixed = [
            PathBuf::from("C:/no-such-dir/a.zip"),
            PathBuf::from("C:/no-such-dir/b.txt"),
        ];
        assert_eq!(
            entry_for(&mixed),
            Some(Entry::Compress(PathBuf::from(
                "C:/no-such-dir/no-such-dir.zip"
            )))
        );

        assert_eq!(entry_for(&[]), None);
    }

    #[test]
    fn labels_name_the_target_or_say_auto_extract() {
        let compress = Entry::Compress(PathBuf::from("C:/no-such-dir/桌面.zip"));
        assert_eq!(compress.label(), "压缩为 桌面.zip");
        assert_eq!(Entry::Extract.label(), "自动解压");
    }

    #[test]
    fn target_name_follows_explorer_rules() {
        let single = [PathBuf::from("C:/no-such-dir/report.txt")];
        assert_eq!(
            archive_target(&single).unwrap(),
            PathBuf::from("C:/no-such-dir/report.zip")
        );

        let multiple = [
            PathBuf::from("C:/no-such-dir/a.txt"),
            PathBuf::from("C:/no-such-dir/b.txt"),
        ];
        assert_eq!(
            archive_target(&multiple).unwrap(),
            PathBuf::from("C:/no-such-dir/no-such-dir.zip")
        );
    }
}
