use std::{
    ffi::OsString,
    io,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::PathBuf,
    ptr,
    sync::OnceLock,
    thread,
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::{GlobalFree, HGLOBAL},
    System::{
        DataExchange::{
            CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
            OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
        },
        Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock},
        Ole::{CF_HDROP, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE},
    },
    UI::Shell::{DragQueryFileW, HDROP},
};

const PREFERRED_DROP_EFFECT: &str = "Preferred DropEffect";
const CLIPBOARD_OPEN_ATTEMPTS: usize = 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipboardRead {
    Files { items: Vec<PathBuf>, effect: u32 },
    Other,
    Unavailable,
}

impl ClipboardRead {
    pub fn is_move_or_link(&self) -> bool {
        matches!(self, Self::Files { effect, .. } if is_move_or_link_effect(*effect))
    }
}

/// Explorer advertises a normal copy as DROPEFFECT_COPY | DROPEFFECT_LINK (5);
/// only a move bit, or a link with no copy option, is not a copy.
pub fn is_move_or_link_effect(effect: u32) -> bool {
    effect & DROPEFFECT_MOVE != 0
        || (effect & DROPEFFECT_COPY == 0 && effect & DROPEFFECT_LINK != 0)
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn drop_effect_format() -> u32 {
    static FORMAT: OnceLock<u32> = OnceLock::new();
    *FORMAT
        .get_or_init(|| unsafe { RegisterClipboardFormatW(wide(PREFERRED_DROP_EFFECT).as_ptr()) })
}

fn read_effect_locked() -> u32 {
    let format = drop_effect_format();
    if format == 0 {
        return DROPEFFECT_COPY;
    }
    // SAFETY: the clipboard is open on this thread for the duration of the read.
    unsafe {
        let handle = GetClipboardData(format);
        if handle.is_null() || GlobalSize(handle) < 4 {
            return DROPEFFECT_COPY;
        }
        let data = GlobalLock(handle);
        if data.is_null() {
            return DROPEFFECT_COPY;
        }
        let effect = (data as *const u32).read_unaligned();
        GlobalUnlock(handle);
        effect
    }
}

fn read_files_locked() -> ClipboardRead {
    // SAFETY: the caller holds the clipboard open on this thread.
    unsafe {
        let handle = GetClipboardData(CF_HDROP as u32);
        if handle.is_null() {
            return ClipboardRead::Other;
        }
        let drop = handle as HDROP;
        let count = DragQueryFileW(drop, u32::MAX, ptr::null_mut(), 0);
        if count == 0 {
            return ClipboardRead::Other;
        }
        let mut items = Vec::with_capacity(count as usize);
        for index in 0..count {
            let len = DragQueryFileW(drop, index, ptr::null_mut(), 0);
            if len == 0 {
                continue;
            }
            let mut buffer = vec![0u16; len as usize + 1];
            let copied = DragQueryFileW(drop, index, buffer.as_mut_ptr(), buffer.len() as u32);
            if copied == 0 {
                continue;
            }
            let path = PathBuf::from(OsString::from_wide(&buffer[..copied as usize]));
            if !path.as_os_str().is_empty() {
                items.push(path);
            }
        }
        if items.is_empty() {
            ClipboardRead::Other
        } else {
            ClipboardRead::Files {
                items,
                effect: read_effect_locked(),
            }
        }
    }
}

/// Read the current clipboard once, with a few short-lived open retries.
pub fn read_clipboard() -> ClipboardRead {
    for attempt in 0..CLIPBOARD_OPEN_ATTEMPTS {
        // SAFETY: a null owner opens the clipboard for the current task.
        if unsafe { OpenClipboard(ptr::null_mut()) } != 0 {
            let result = read_files_locked();
            // SAFETY: matched with the successful OpenClipboard above.
            unsafe {
                CloseClipboard();
            }
            return result;
        }
        if attempt + 1 < CLIPBOARD_OPEN_ATTEMPTS {
            thread::sleep(Duration::from_millis(5));
        }
    }
    ClipboardRead::Unavailable
}

fn encode_dropfiles(paths: &[PathBuf]) -> Result<Vec<u8>, String> {
    if paths.is_empty() {
        return Err("No items to place on the clipboard.".into());
    }
    let mut bytes = Vec::with_capacity(20 + paths.len() * 64);
    bytes.extend_from_slice(&20u32.to_ne_bytes()); // pFiles: byte offset to the file list
    bytes.extend_from_slice(&0i32.to_ne_bytes()); // pt.x
    bytes.extend_from_slice(&0i32.to_ne_bytes()); // pt.y
    bytes.extend_from_slice(&0i32.to_ne_bytes()); // fNC
    bytes.extend_from_slice(&1i32.to_ne_bytes()); // fWide
    for path in paths {
        let units: Vec<u16> = path.as_os_str().encode_wide().collect();
        if units.contains(&0) || units.is_empty() {
            return Err(format!("Invalid clipboard path '{}'.", path.display()));
        }
        for unit in units {
            bytes.extend_from_slice(&unit.to_ne_bytes());
        }
        bytes.extend_from_slice(&0u16.to_ne_bytes());
    }
    bytes.extend_from_slice(&0u16.to_ne_bytes());
    Ok(bytes)
}

fn alloc_global(bytes: &[u8]) -> Result<HGLOBAL, String> {
    // SAFETY: the size is nonzero because callers pass a header or a DWORD.
    unsafe {
        let handle = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
        if handle.is_null() {
            return Err(format!(
                "Could not allocate clipboard memory: {}",
                io::Error::last_os_error()
            ));
        }
        let data = GlobalLock(handle);
        if data.is_null() {
            let error = io::Error::last_os_error();
            GlobalFree(handle);
            return Err(format!("Could not lock clipboard memory: {error}"));
        }
        ptr::copy_nonoverlapping(bytes.as_ptr(), data as *mut u8, bytes.len());
        GlobalUnlock(handle);
        Ok(handle)
    }
}

/// Stage file-system items as an Explorer copy list (CF_HDROP + copy DropEffect).
pub fn write_clipboard_copy(paths: &[PathBuf]) -> Result<(), String> {
    let drop_bytes = encode_dropfiles(paths)?;
    let effect_format = drop_effect_format();
    if effect_format == 0 {
        return Err("Could not register the preferred clipboard format.".into());
    }
    let drop_memory = alloc_global(&drop_bytes)?;
    let effect_memory = match alloc_global(&DROPEFFECT_COPY.to_ne_bytes()) {
        Ok(memory) => memory,
        Err(err) => {
            // SAFETY: drop_memory has not been handed to the clipboard.
            unsafe {
                GlobalFree(drop_memory);
            }
            return Err(err);
        }
    };
    let mut open = false;
    for attempt in 0..12 {
        // SAFETY: a null owner opens the clipboard for the current task.
        if unsafe { OpenClipboard(ptr::null_mut()) } != 0 {
            open = true;
            break;
        }
        if attempt + 1 < 12 {
            thread::sleep(Duration::from_millis(15));
        }
    }
    if !open {
        // SAFETY: neither allocation has been handed to the clipboard.
        unsafe {
            GlobalFree(drop_memory);
            GlobalFree(effect_memory);
        }
        return Err("The clipboard is busy. Try again.".into());
    }
    // SAFETY: the clipboard is open on this thread. Every early return closes it.
    unsafe {
        if EmptyClipboard() == 0 {
            let error = io::Error::last_os_error();
            GlobalFree(drop_memory);
            GlobalFree(effect_memory);
            CloseClipboard();
            return Err(format!("Could not clear the clipboard: {error}"));
        }
        let dropped = SetClipboardData(CF_HDROP as u32, drop_memory);
        if dropped.is_null() {
            let error = io::Error::last_os_error();
            GlobalFree(drop_memory);
            GlobalFree(effect_memory);
            CloseClipboard();
            return Err(format!("Could not place files on the clipboard: {error}"));
        }
        // The clipboard owns drop_memory from here on.
        let marked = SetClipboardData(effect_format, effect_memory);
        if marked.is_null() {
            let error = io::Error::last_os_error();
            GlobalFree(effect_memory);
            CloseClipboard();
            return Err(format!(
                "Files were placed on the clipboard, but the copy marker could not be set: {error}"
            ));
        }
        CloseClipboard();
    }
    Ok(())
}

/// Last successful clipboard read and its sequence number, refreshed by the
/// listener window and revalidated on every paste while the hook is active.
#[derive(Default)]
pub struct ClipboardCache {
    sequence: u32,
    valid: bool,
    value: Option<ClipboardRead>,
}

impl ClipboardCache {
    pub fn refresh(&mut self) {
        // Bracket the read with sequence numbers so a change during the read
        // cannot be cached under the newer sequence.
        let before = unsafe { GetClipboardSequenceNumber() };
        let value = read_clipboard();
        let after = unsafe { GetClipboardSequenceNumber() };
        if before != 0 && before == after && !matches!(value, ClipboardRead::Unavailable) {
            self.sequence = after;
            self.valid = true;
            self.value = Some(value);
        } else {
            self.sequence = 0;
            self.valid = false;
            self.value = None;
        }
    }

    pub fn current(&mut self) -> ClipboardRead {
        let before = unsafe { GetClipboardSequenceNumber() };
        if before != 0
            && self.valid
            && self.sequence == before
            && let Some(value) = &self.value
        {
            return value.clone();
        }
        let value = read_clipboard();
        let after = unsafe { GetClipboardSequenceNumber() };
        if before != 0 && before == after && !matches!(value, ClipboardRead::Unavailable) {
            self.sequence = after;
            self.valid = true;
            self.value = Some(value.clone());
            return value;
        }
        self.valid = false;
        self.value = None;
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explorer_copy_with_link_allowed_is_still_a_copy() {
        assert!(!is_move_or_link_effect(DROPEFFECT_COPY));
        assert!(!is_move_or_link_effect(DROPEFFECT_COPY | DROPEFFECT_LINK));
        assert!(!is_move_or_link_effect(0));
        assert!(is_move_or_link_effect(DROPEFFECT_MOVE));
        assert!(is_move_or_link_effect(DROPEFFECT_MOVE | DROPEFFECT_COPY));
        assert!(is_move_or_link_effect(DROPEFFECT_LINK));
    }

    #[test]
    fn dropfiles_header_and_wide_list_are_well_formed() {
        let paths = vec![
            PathBuf::from(r"C:\data\one.txt"),
            PathBuf::from("D:\\Ünïcode\\two.bin"),
        ];
        let bytes = encode_dropfiles(&paths).unwrap();
        assert_eq!(&bytes[..4], &20u32.to_ne_bytes());
        assert_eq!(&bytes[16..20], &1i32.to_ne_bytes());
        let units: Vec<u16> = bytes[20..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_ne_bytes(*pair))
            .collect();
        let expected: Vec<u16> = r"C:\data\one.txt"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        assert_eq!(&units[..expected.len()], &expected[..]);
        assert_eq!(units[expected.len()], b'D' as u16);
        assert_eq!(&units[units.len() - 2..], &[0, 0]);
        assert!(encode_dropfiles(&[]).is_err());
    }
}
