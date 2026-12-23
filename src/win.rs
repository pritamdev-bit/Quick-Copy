//! Win32 boundary. All paths reaching the copy and stream APIs are absolute.
use crate::Progress;
use std::{
    ffi::{OsStr, OsString, c_void},
    fs::{File, OpenOptions},
    io,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::OpenOptionsExt,
        io::AsRawHandle,
    },
    path::Path,
    ptr,
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
};
use windows_sys::Win32::{
    Foundation::{ERROR_MORE_DATA, HANDLE},
    Storage::FileSystem::*,
    System::WindowsProgramming::DRIVE_FIXED,
};

fn wide(path: &Path) -> io::Result<Vec<u16>> {
    let mut units: Vec<_> = path.as_os_str().encode_wide().collect();
    if units.contains(&0) {
        return Err(io::Error::other("embedded NUL in path"));
    }
    units.push(0);
    Ok(units)
}

fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub fn require_local_ntfs(root: &Path) -> io::Result<()> {
    let root = wide(root)?;
    let mut fs = [0u16; 32];
    // SAFETY: root is terminated; only the filesystem-name output is requested.
    unsafe {
        if GetDriveTypeW(root.as_ptr()) != DRIVE_FIXED {
            return Err(io::Error::other("expected a fixed local drive"));
        }
        check(GetVolumeInformationW(
            root.as_ptr(),
            ptr::null_mut(),
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            fs.as_mut_ptr(),
            fs.len() as u32,
        ))?;
    }
    if !fs.starts_with(&"NTFS\0".encode_utf16().collect::<Vec<_>>()) {
        return Err(io::Error::other("only NTFS volumes are supported"));
    }
    Ok(())
}

pub fn available(dir: &Path) -> io::Result<u64> {
    let path = wide(dir)?;
    let mut free = 0;
    // SAFETY: the caller-available byte count is the only requested output.
    unsafe {
        check(GetDiskFreeSpaceExW(
            path.as_ptr(),
            &mut free,
            ptr::null_mut(),
            ptr::null_mut(),
        ))?;
    }
    Ok(free)
}

pub fn attributes(path: &Path) -> io::Result<Option<u32>> {
    let name = wide(path)?;
    // SAFETY: the path is NUL-terminated. This queries the entry itself, including
    // the reparse flag, without opening a separate metadata handle for each parent.
    let flags = unsafe { GetFileAttributesW(name.as_ptr()) };
    if flags != INVALID_FILE_ATTRIBUTES {
        return Ok(Some(flags));
    }
    let err = io::Error::last_os_error();
    if err.kind() == io::ErrorKind::NotFound {
        Ok(None)
    } else {
        Err(err)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Id(u32, u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FileInfo {
    pub id: Id,
    pub len: u64,
    pub modified: u64,
    pub attributes: u32,
}

fn handle_info(handle: HANDLE) -> io::Result<FileInfo> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: callers supply a live file or directory handle.
    unsafe { check(GetFileInformationByHandle(handle, &mut info))? };
    Ok(FileInfo {
        id: Id(
            info.dwVolumeSerialNumber,
            (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        ),
        len: (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow),
        modified: (u64::from(info.ftLastWriteTime.dwHighDateTime) << 32)
            | u64::from(info.ftLastWriteTime.dwLowDateTime),
        attributes: info.dwFileAttributes,
    })
}

pub fn file_info(file: &File) -> io::Result<FileInfo> {
    handle_info(file.as_raw_handle())
}

pub fn id(path: &Path) -> io::Result<Id> {
    let file = OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    file_id(&file)
}

pub fn file_id(file: &File) -> io::Result<Id> {
    file_info(file).map(|info| info.id)
}

/// Open a staged file for a handle-based rename. DELETE access is required by
/// `FileRenameInfo`; sharing delete lets the rename proceed while this handle
/// stays open.
pub fn open_for_rename(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(DELETE | FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

/// Rename an open staged file to `target` without replacing an existing entry.
/// `ReplaceIfExists` is false, so a racing target makes the call fail instead
/// of overwriting it.
pub fn commit_handle(file: &File, target: &Path) -> io::Result<()> {
    let name: Vec<u16> = target.as_os_str().encode_wide().collect();
    if name.contains(&0) {
        return Err(io::Error::other("embedded NUL in path"));
    }
    let name_bytes = name.len() * 2;
    let size = std::mem::size_of::<FILE_RENAME_INFO>() + name_bytes + 2;
    let mut buffer = vec![0u8; size];
    // SAFETY: buffer is large enough for FILE_RENAME_INFO plus the name.
    let info = buffer.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    unsafe {
        std::ptr::write(
            info,
            FILE_RENAME_INFO {
                Anonymous: FILE_RENAME_INFO_0 { Flags: 0 },
                RootDirectory: ptr::null_mut(),
                FileNameLength: name_bytes as u32,
                FileName: [0; 1],
            },
        );
        std::ptr::copy_nonoverlapping(
            name.as_ptr(),
            std::ptr::addr_of_mut!((*info).FileName).cast::<u16>(),
            name.len(),
        );
    }
    // SAFETY: file is a live handle with DELETE access; buffer is valid.
    unsafe {
        check(SetFileInformationByHandle(
            file.as_raw_handle(),
            FileRenameInfo,
            buffer.as_ptr().cast(),
            size as u32,
        ))
    }
}

#[cfg(test)]
pub fn commit(temp: &Path, target: &Path) -> io::Result<()> {
    let (from, to) = (wide(temp)?, wide(target)?);
    // SAFETY: both strings remain live. Zero flags forbid replacement and copy/delete.
    unsafe { check(MoveFileExW(from.as_ptr(), to.as_ptr(), 0)) }
}

struct Attempt<'a> {
    progress: &'a Progress,
    previous: AtomicU64,
    created: &'a OnceLock<Id>,
}

unsafe extern "system" fn progress_callback(
    _: i64,
    transferred: i64,
    _: i64,
    _: i64,
    _: u32,
    _: u32,
    _: HANDLE,
    output: HANDLE,
    data: *const c_void,
) -> u32 {
    // SAFETY: copy() owns this context until synchronous CopyFileExW returns.
    let attempt = unsafe { &*data.cast::<Attempt<'_>>() };
    if attempt.created.get().is_none()
        && let Ok(info) = handle_info(output)
    {
        let _ = attempt.created.set(info.id);
    }
    let total = transferred.max(0) as u64;
    let previous = attempt.previous.fetch_max(total, Relaxed);
    attempt
        .progress
        .transferred
        .fetch_add(total.saturating_sub(previous), Relaxed);
    #[cfg(test)]
    if attempt
        .progress
        .cancel_after_transfer
        .is_some_and(|limit| total >= limit)
    {
        attempt.progress.cancel();
    }
    if attempt.progress.stopping() {
        PROGRESS_CANCEL
    } else {
        PROGRESS_CONTINUE
    }
}

pub fn copy(
    src: &Path,
    temp: &Path,
    progress: &Progress,
    created: &OnceLock<Id>,
) -> io::Result<()> {
    let (src, temp) = (wide(src)?, wide(temp)?);
    let attempt = Attempt {
        progress,
        created,
        previous: AtomicU64::new(0),
    };
    // SAFETY: the callback borrows only this stack frame; no pointers escape.
    // COPY_SYMLINK + FAIL_IF_EXISTS also rejects a dangling link at the temp name.
    unsafe {
        check(CopyFileExW(
            src.as_ptr(),
            temp.as_ptr(),
            Some(progress_callback),
            ptr::from_ref(&attempt).cast(),
            ptr::null_mut(),
            COPY_FILE_FAIL_IF_EXISTS | COPY_FILE_COPY_SYMLINK,
        ))
    }
}

#[cfg(test)]
struct Search(HANDLE);
#[cfg(test)]
impl Drop for Search {
    fn drop(&mut self) {
        // SAFETY: this owns exactly one successful stream search.
        unsafe {
            FindClose(self.0);
        }
    }
}

#[cfg(test)]
pub fn streams(path: &Path, progress: &Progress) -> io::Result<Vec<(OsString, u64)>> {
    use windows_sys::Win32::Foundation::{ERROR_HANDLE_EOF, INVALID_HANDLE_VALUE};
    let path = wide(path)?;
    let mut data = WIN32_FIND_STREAM_DATA::default();
    // SAFETY: the output type corresponds to FindStreamInfoStandard.
    let handle = unsafe {
        FindFirstStreamW(
            path.as_ptr(),
            FindStreamInfoStandard,
            ptr::from_mut(&mut data).cast(),
            0,
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let search = Search(handle);
    let mut streams = Vec::new();
    loop {
        progress.check()?;
        let len = data
            .cStreamName
            .iter()
            .position(|&c| c == 0)
            .ok_or_else(|| io::Error::other("unterminated NTFS stream name"))?;
        let name = OsString::from_wide(&data.cStreamName[..len]);
        let suffix = if name == OsStr::new("::$DATA") {
            OsString::new()
        } else {
            name
        };
        streams.push((
            suffix,
            data.StreamSize.try_into().map_err(io::Error::other)?,
        ));
        // SAFETY: search is live and the buffer matches the initial search type.
        if unsafe { FindNextStreamW(search.0, ptr::from_mut(&mut data).cast()) } == 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_HANDLE_EOF as i32) {
                break;
            }
            return Err(err);
        }
    }
    streams.sort_unstable();
    Ok(streams)
}

/// Enumerate NTFS streams on an already-open handle, avoiding a second open of
/// the source path. The returned names and sizes match `streams`.
pub fn streams_handle(file: &File, progress: &Progress) -> io::Result<Vec<(OsString, u64)>> {
    let mut buffer = vec![0u8; 4096];
    loop {
        progress.check()?;
        // SAFETY: buffer is writable and file is a live handle.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileStreamInfo,
                buffer.as_mut_ptr().cast(),
                buffer.len() as u32,
            )
        };
        if ok != 0 {
            break;
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(ERROR_MORE_DATA as i32) && buffer.len() < 1024 * 1024 {
            buffer.resize(buffer.len() * 2, 0);
            continue;
        }
        return Err(err);
    }
    let mut streams = Vec::new();
    let mut offset = 0usize;
    loop {
        progress.check()?;
        let header = std::mem::offset_of!(FILE_STREAM_INFO, StreamName);
        if offset + header > buffer.len() {
            return Err(io::Error::other("invalid stream information"));
        }
        // SAFETY: offset is within buffer and points to a FILE_STREAM_INFO header.
        let info = unsafe { &*buffer.as_ptr().add(offset).cast::<FILE_STREAM_INFO>() };
        let name_bytes = info.StreamNameLength as usize;
        if offset + header + name_bytes > buffer.len() {
            return Err(io::Error::other("invalid stream information"));
        }
        let name_ptr = std::ptr::addr_of!(info.StreamName).cast::<u16>();
        // SAFETY: the name is inline in the buffer and bounds were checked above.
        let name_slice = unsafe { std::slice::from_raw_parts(name_ptr, name_bytes / 2) };
        let name = OsString::from_wide(name_slice);
        let suffix = if name == OsStr::new("::$DATA") {
            OsString::new()
        } else {
            name
        };
        streams.push((
            suffix,
            info.StreamSize.try_into().map_err(io::Error::other)?,
        ));
        if info.NextEntryOffset == 0 {
            break;
        }
        offset += info.NextEntryOffset as usize;
        if offset >= buffer.len() {
            return Err(io::Error::other("invalid stream information"));
        }
    }
    streams.sort_unstable();
    Ok(streams)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use windows_sys::Win32::Foundation::ERROR_REQUEST_ABORTED;

    #[test]
    fn copy_callback_counts_cumulative_bytes_once() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("input");
        let temp = dir.path().join("staged");
        let size = 3 * 1024 * 1024 + 7;
        fs::write(&source, vec![1; size])?;
        let job = Progress::default();
        let created = OnceLock::new();
        copy(&source, &temp, &job, &created)?;
        assert_eq!(job.transferred(), size as u64);
        assert_eq!(created.get(), Some(&id(&temp)?));
        Ok(())
    }

    #[test]
    fn cancellation_at_first_native_callback_removes_partial() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("input");
        let temp = dir.path().join("staged");
        fs::write(&source, vec![1; 65536])?;
        let job = Progress::default();
        job.cancel();
        // Exercise CopyFileExW directly, bypassing the normal preflight cancel.
        let err = copy(&source, &temp, &job, &OnceLock::new()).unwrap_err();
        assert_eq!(err.raw_os_error(), Some(ERROR_REQUEST_ABORTED as i32));
        assert!(!temp.exists());
        assert_eq!(fs::metadata(source)?.len(), 65536);
        Ok(())
    }

    #[test]
    fn streams_handle_matches_path_streams() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("input");
        fs::write(&path, b"hello")?;
        fs::write(dir.path().join("input:ReviewMetadata"), b"data")?;
        let job = Progress::default();
        let file = File::open(&path)?;
        assert_eq!(streams_handle(&file, &job)?, streams(&path, &job)?);
        let rename_file = open_for_rename(&path)?;
        assert_eq!(streams_handle(&rename_file, &job)?, streams(&path, &job)?);
        Ok(())
    }

    #[test]
    fn commit_handle_renames_without_replacing() -> io::Result<()> {
        use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS};
        let dir = tempfile::tempdir()?;
        let temp = dir.path().join("temp");
        let target = dir.path().join("target");
        fs::write(&temp, b"new")?;
        let file = open_for_rename(&temp)?;
        commit_handle(&file, &target)?;
        drop(file);
        assert_eq!(fs::read(&target)?, b"new");
        assert!(!temp.exists());

        let temp2 = dir.path().join("temp2");
        fs::write(&temp2, b"other")?;
        let file2 = open_for_rename(&temp2)?;
        let err = commit_handle(&file2, &target).unwrap_err();
        assert!(matches!(
            err.raw_os_error().map(|n| n as u32),
            Some(ERROR_ALREADY_EXISTS | ERROR_FILE_EXISTS)
        ));
        drop(file2);
        assert_eq!(fs::read(&target)?, b"new");
        assert_eq!(fs::read(&temp2)?, b"other");
        Ok(())
    }

    #[test]
    fn commit_handle_renames_read_only_file() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let temp = dir.path().join("temp");
        let target = dir.path().join("target");
        fs::write(&temp, b"new")?;
        let mut perms = fs::metadata(&temp)?.permissions();
        perms.set_readonly(true);
        fs::set_permissions(&temp, perms)?;
        let file = open_for_rename(&temp)?;
        commit_handle(&file, &target)?;
        drop(file);
        assert_eq!(fs::read(&target)?, b"new");
        assert!(!temp.exists());
        Ok(())
    }
}
