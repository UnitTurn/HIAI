use anyhow::{Result, ensure};
use std::{
    fs::{self, Metadata},
    path::{Component, Path, PathBuf},
};
/// Validate and canonicalize a local directory before initializing it. This
/// path check does not require or create HIAI state.
pub fn local_root(path: &Path) -> Option<PathBuf> {
    let raw = path.to_str()?;
    if !path.is_absolute()
        || raw.starts_with("//")
        || raw.chars().any(char::is_control)
        || path.components().any(|c| c == Component::ParentDir)
    {
        return None;
    }
    #[cfg(windows)]
    if !local_drive(path) {
        return None;
    }

    // Inspect parents before resolving descendants so a junction cannot silently
    // redirect project discovery into another workspace or a network share.
    for dir in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let m = fs::symlink_metadata(dir).ok()?;
        if !m.is_dir() || !plain(&m) {
            return None;
        }
    }
    path.canonicalize().ok()
}

#[cfg(windows)]
fn local_drive(path: &Path) -> bool {
    use std::path::Prefix;
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        return false;
    };
    let (Prefix::Disk(drive) | Prefix::VerbatimDisk(drive)) = prefix.kind() else {
        return false;
    };
    for part in parts {
        if let Component::Normal(name) = part {
            let Some(name) = name.to_str() else {
                return false;
            };
            if name.ends_with([' ', '.']) || name.contains([':', '*', '?', '"', '<', '>', '|', '/'])
            {
                return false;
            }
        }
    }
    let root = [drive as u16, b':' as u16, b'\\' as u16, 0];
    // SAFETY: root is a live NUL-terminated UTF-16 drive root. Accept only local
    // removable, fixed and RAM drives. In particular, mapped network drives fail.
    matches!(unsafe { GetDriveTypeW(root.as_ptr()) }, 2 | 3 | 6)
}

fn plain(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return false;
        }
    }
    !meta.is_symlink()
}

pub(crate) fn unique_file(path: &Path) -> Result<String> {
    #[cfg(windows)]
    {
        use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, GetFileInformationByHandle,
        };
        let file = fs::File::options()
            .access_mode(FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: the borrowed metadata handle and output live through the call.
        let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) };
        ensure!(
            ok != 0
                && info.nNumberOfLinks == 1
                && info.dwFileAttributes
                    & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT)
                    == 0,
            "只接受无链接的普通本地文件"
        );
        Ok(format!(
            "{}-{}-{}",
            info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow
        ))
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = path.symlink_metadata()?;
        ensure!(
            metadata.is_file() && metadata.nlink() == 1,
            "只接受无链接的普通本地文件"
        );
        Ok(format!("{}-{}", metadata.dev(), metadata.ino()))
    }
    #[cfg(not(any(windows, unix)))]
    anyhow::bail!("unsupported file identity")
}
