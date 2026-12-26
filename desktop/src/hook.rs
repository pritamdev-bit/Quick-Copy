//! Low-level keyboard hook on a dedicated message-loop thread. The hook only
//! reads; Ctrl+C is never swallowed and Explorer stays the clipboard owner.
//! Ctrl+V is swallowed only after every preflight check succeeded and a paste
//! job has been queued on the Tauri main thread.
use crate::{
    clipboard::{ClipboardCache, ClipboardRead, is_move_or_link_effect},
    explorer::{Explorer, ShellFolders},
    jobs::{Controller, Notice},
    paste,
};
use std::{
    ffi::c_void,
    mem::size_of,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    ptr,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicPtr, Ordering},
    },
    thread,
    time::Duration,
};
use tauri::{AppHandle, Manager};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HWND, LPARAM, LRESULT, WPARAM},
    System::{
        DataExchange::AddClipboardFormatListener,
        LibraryLoader::GetModuleHandleW,
        Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW},
    },
    UI::{
        Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent},
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU,
            VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT, VK_V,
        },
        WindowsAndMessaging::{
            CREATESTRUCTW, CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow,
            DispatchMessageW, EVENT_SYSTEM_FOREGROUND, GUI_INMENUMODE, GUI_POPUPMENUMODE,
            GUI_SYSTEMMENUMODE, GUITHREADINFO, GWLP_USERDATA, GetClassNameW, GetForegroundWindow,
            GetGUIThreadInfo, GetMessageW, GetParent, GetWindowLongPtrW, GetWindowThreadProcessId,
            HC_ACTION, HWND_MESSAGE, KBDLLHOOKSTRUCT, LLKHF_INJECTED, LLKHF_LOWER_IL_INJECTED, MSG,
            RegisterClassExW, SetWindowLongPtrW, SetWindowsHookExW, TranslateMessage,
            UnhookWindowsHookEx, WH_KEYBOARD_LL, WINEVENT_OUTOFCONTEXT, WM_CLIPBOARDUPDATE,
            WM_KEYDOWN, WM_KEYUP, WM_NCCREATE, WM_SYSKEYDOWN, WM_SYSKEYUP, WNDCLASSEXW,
        },
    },
};

static HOOK_STATE: AtomicPtr<HookState> = AtomicPtr::new(ptr::null_mut());
/// Set when QuickCopy's own window has become foreground. Chromium/WebView2
/// registers raw keyboard input, so Windows stops calling this process's
/// low-level hook while that window has focus and the matching V key-up is
/// never seen. The next key event after returning to Explorer clears the stale
/// swallow state so the next Ctrl+V is not mistaken for auto-repeat.
static RESET_KEY_STATE: AtomicBool = AtomicBool::new(false);

pub(crate) fn reset_key_state() {
    RESET_KEY_STATE.store(true, Ordering::Release);
}

const LISTENER_CLASS: &str = "QuickCopyClipboardListener";
const INJECTED: u32 = LLKHF_INJECTED | LLKHF_LOWER_IL_INJECTED;
/// Stay below the default low-level hook timeout while giving a warm shell
/// worker time to answer. A late reply makes the key pass through natively.
const SHELL_FOLDER_TIMEOUT: Duration = Duration::from_millis(150);

/// Debug builds can trace hook decisions to the file named by
/// QUICKCOPY_DEBUG_LOG; release builds compile this out.
#[cfg(debug_assertions)]
pub(crate) fn trace(message: impl AsRef<str>) {
    use std::io::Write;
    if let Some(path) = std::env::var_os("QUICKCOPY_DEBUG_LOG")
        && let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
    {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_millis() % 1_000_000);
        let _ = writeln!(file, "[{stamp:06}] {}", message.as_ref());
    }
}

#[cfg(not(debug_assertions))]
pub(crate) fn trace(_: impl AsRef<str>) {}

struct HookState {
    app: AppHandle,
    cache: ClipboardCache,
    shells: ShellFolders,
    desktop_folder: Option<PathBuf>,
    v_down: bool,
    swallow_v_until_up: bool,
    /// Explorer frame that owned the swallowed Ctrl+V. Chromium/WebView2
    /// registers raw keyboard input, so Windows stops calling this process's
    /// low-level hook while QuickCopy's own window has focus and the matching
    /// V key-up is never seen. A foreground change away from this frame clears
    /// the swallow state so the next Ctrl+V is not mistaken for auto-repeat.
    swallow_foreground: isize,
}

fn injectable(code: i32) -> bool {
    code == HC_ACTION as i32
}

/// Automated UI tests inject keyboard events, which carry an injected flag in
/// release. Debug builds may opt in through an environment variable so the
/// complete hook path can still be exercised end to end.
#[cfg(debug_assertions)]
fn test_injected_allowed() -> bool {
    static ALLOW: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ALLOW.get_or_init(|| std::env::var_os("QUICKCOPY_TEST_INJECTED").is_some())
}

#[cfg(not(debug_assertions))]
fn test_injected_allowed() -> bool {
    false
}

pub fn spawn(app: AppHandle) {
    let worker = app.clone();
    let spawned = thread::Builder::new()
        .name("quickcopy-hook".into())
        .spawn(move || run(worker));
    if let Err(error) = spawned {
        report_failure(
            &app,
            format!("Could not start the shortcut helper: {error}"),
        );
    }
}

fn run(app: AppHandle) {
    let state = Box::new(HookState {
        app: app.clone(),
        cache: ClipboardCache::default(),
        shells: ShellFolders::start(),
        desktop_folder: Explorer::desktop_folder(),
        v_down: false,
        swallow_v_until_up: false,
        swallow_foreground: 0,
    });
    let state_ptr = Box::into_raw(state);
    HOOK_STATE.store(state_ptr, Ordering::Release);
    // SAFETY: state_ptr stays allocated until after install_and_pump returns,
    // and the hook/window callbacks run only on this thread's message loop.
    let result = unsafe { install_and_pump(state_ptr) };
    HOOK_STATE.store(ptr::null_mut(), Ordering::Release);
    // SAFETY: state_ptr came from Box::into_raw above and no callback can run
    // after the hook has been removed and the message loop has returned.
    drop(unsafe { Box::from_raw(state_ptr) });
    if let Err(message) = result {
        report_failure(&app, message);
    }
}

fn report_failure(app: &AppHandle, message: String) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        crate::notify_notice(
            &handle,
            Notice::error(
                "Background shortcuts unavailable",
                format!("{message}. Context-menu copy and paste still work."),
            ),
        );
    });
}

unsafe fn install_and_pump(state_ptr: *mut HookState) -> Result<(), String> {
    let instance = unsafe { GetModuleHandleW(ptr::null()) };
    if instance.is_null() {
        return Err(format!(
            "Could not read the program module: {}",
            std::io::Error::last_os_error()
        ));
    }
    let class_name: Vec<u16> = LISTENER_CLASS
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: a zeroed WNDCLASSEXW is a valid starting point before field init.
    let mut class: WNDCLASSEXW = unsafe { std::mem::zeroed() };
    class.cbSize = size_of::<WNDCLASSEXW>() as u32;
    class.lpfnWndProc = Some(clipboard_window_proc);
    class.hInstance = instance;
    class.lpszClassName = class_name.as_ptr();
    // SAFETY: class is fully initialized and the class name is NUL-terminated.
    if unsafe { RegisterClassExW(&class) } == 0 {
        return Err(format!(
            "Could not register the clipboard listener: {}",
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: the class is registered; state_ptr is passed through WM_NCCREATE
    // into GWLP_USERDATA for the lifetime of the window.
    let window = unsafe {
        CreateWindowExW(
            0,
            class_name.as_ptr(),
            class_name.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            ptr::null_mut(),
            instance,
            state_ptr as *const c_void,
        )
    };
    if window.is_null() {
        return Err(format!(
            "Could not create the clipboard listener: {}",
            std::io::Error::last_os_error()
        ));
    }
    // A listener failure is not fatal: reads fall back to direct clipboard
    // access whenever the sequence number does not match the cache.
    unsafe {
        AddClipboardFormatListener(window);
    }
    // SAFETY: instance identifies this executable containing keyboard_proc.
    let hook = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), instance, 0) };
    if hook.is_null() {
        let error = std::io::Error::last_os_error();
        unsafe {
            DestroyWindow(window);
        }
        return Err(format!("Could not install the keyboard hook: {error}"));
    }
    // SAFETY: out-of-context WinEvent callbacks are delivered to this thread's
    // message loop, the same thread that owns HookState.
    let foreground_hook = unsafe {
        SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            ptr::null_mut(),
            Some(foreground_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        )
    };
    if foreground_hook.is_null() {
        trace("foreground watcher unavailable");
    }
    // SAFETY: msg is a valid MSG buffer for the lifetime of the loop.
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    loop {
        // SAFETY: a NULL hwnd filter retrieves this thread's messages.
        let result = unsafe { GetMessageW(&mut msg, ptr::null_mut(), 0, 0) };
        if result == 0 {
            break;
        }
        if result < 0 {
            let error = std::io::Error::last_os_error();
            unsafe {
                if !foreground_hook.is_null() {
                    UnhookWinEvent(foreground_hook);
                }
                UnhookWindowsHookEx(hook);
                DestroyWindow(window);
            }
            return Err(format!("Shortcut helper message loop failed: {error}"));
        }
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    unsafe {
        if !foreground_hook.is_null() {
            UnhookWinEvent(foreground_hook);
        }
        UnhookWindowsHookEx(hook);
        DestroyWindow(window);
    }
    Ok(())
}

/// A foreground change away from the Explorer frame whose Ctrl+V we swallowed
/// means the matching key-up will not reach the hook (for example because
/// QuickCopy's WebView2 window took focus). Clear the swallow state so the
/// next Ctrl+V in Explorer is treated as a fresh press.
unsafe extern "system" fn foreground_proc(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    let state = HOOK_STATE.load(Ordering::Acquire);
    if state.is_null() {
        return;
    }
    // SAFETY: WinEvent callbacks run on the hook thread's message loop, the
    // same thread that owns HookState and runs keyboard_proc.
    let state = unsafe { &mut *state };
    if state.swallow_v_until_up && hwnd as isize != state.swallow_foreground {
        trace("foreground changed -> clear swallow state");
        state.v_down = false;
        state.swallow_v_until_up = false;
    }
}

unsafe extern "system" fn clipboard_window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_NCCREATE => {
            // SAFETY: WM_NCCREATE carries a CREATESTRUCTW whose lpCreateParams
            // is the HookState pointer passed to CreateWindowExW.
            let create = unsafe { &*(lparam as *const CREATESTRUCTW) };
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
        }
        WM_CLIPBOARDUPDATE => {
            // SAFETY: GWLP_USERDATA holds the live HookState pointer set above.
            let state = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut HookState;
            if !state.is_null() {
                // SAFETY: callbacks are serialized on the hook thread's loop.
                unsafe { (*state).cache.refresh() };
            }
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if injectable(code) {
        let state = HOOK_STATE.load(Ordering::Acquire);
        if !state.is_null() {
            // SAFETY: state is alive on this thread while the hook is installed.
            let state = unsafe { &mut *state };
            // SAFETY: for HC_ACTION, lparam points to a KBDLLHOOKSTRUCT.
            if unsafe { state.on_key(wparam, lparam) } {
                return 1;
            }
        }
    }
    // SAFETY: forwarding an unhandled hook event to the next hook is required.
    unsafe { CallNextHookEx(ptr::null_mut(), code, wparam, lparam) }
}

impl HookState {
    /// Returns true when the key event must be swallowed.
    unsafe fn on_key(&mut self, wparam: WPARAM, lparam: LPARAM) -> bool {
        // SAFETY: the hook procedure is called with a valid KBDLLHOOKSTRUCT.
        let info = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
        if RESET_KEY_STATE.swap(false, Ordering::AcqRel) {
            self.v_down = false;
            self.swallow_v_until_up = false;
        }
        if info.vkCode != VK_V as u32 {
            return false;
        }
        // Ignore synthetic input (automation, macros, remote tools).
        let injected = info.flags & INJECTED != 0;
        trace(format!(
            "V event wparam={wparam:#x} flags={:#x} injected_allowed={} v_down={} swallow={}",
            info.flags,
            test_injected_allowed(),
            self.v_down,
            self.swallow_v_until_up
        ));
        if injected && !test_injected_allowed() {
            return false;
        }
        let is_down = wparam == WM_KEYDOWN as usize || wparam == WM_SYSKEYDOWN as usize;
        let is_up = wparam == WM_KEYUP as usize || wparam == WM_SYSKEYUP as usize;
        if is_down {
            if self.v_down {
                // Auto-repeat: keep the whole press hidden once it was taken over.
                return self.swallow_v_until_up;
            }
            self.v_down = true;
            self.swallow_v_until_up = false;
            // Alt+V arrives as WM_SYSKEYDOWN and is never taken over.
            if wparam == WM_KEYDOWN as usize && self.take_over() {
                self.swallow_v_until_up = true;
                return true;
            }
            false
        } else if is_up {
            // Clearing on both key-up variants prevents a stuck swallow state
            // if a modifier changes while the key is held.
            self.v_down = false;
            let swallow = self.swallow_v_until_up;
            self.swallow_v_until_up = false;
            swallow
        } else {
            false
        }
    }

    fn take_over(&mut self) -> bool {
        if !modifiers_are_plain_ctrl_v() {
            trace("not plain Ctrl+V");
            return false;
        }
        // Do not queue another takeover while a job is already active.
        {
            let state = self.app.state::<Mutex<Controller>>();
            let busy = match state.lock() {
                Ok(controller) => controller.is_busy(),
                Err(poisoned) => poisoned.into_inner().is_busy(),
            };
            if busy {
                trace("busy");
                return false;
            }
        }
        let Some((folder, items)) = self.ready_folder_and_items() else {
            trace("not ready");
            return false;
        };
        trace(format!(
            "takeover {} items -> {}",
            items.len(),
            folder.display()
        ));
        // SAFETY: still inside the hook callback, so the foreground window is
        // the Explorer frame that passed preflight.
        self.swallow_foreground = unsafe { GetForegroundWindow() } as isize;
        let app = self.app.clone();
        let origin = self.swallow_foreground;
        let queued = self
            .app
            .run_on_main_thread(move || {
                crate::start_paste_job(&app, items, folder, Some(origin), Vec::new());
            })
            .is_ok();
        trace(format!("queued={queued}"));
        queued
    }

    fn ready_folder_and_items(&mut self) -> Option<(std::path::PathBuf, Vec<std::path::PathBuf>)> {
        // SAFETY: these query functions take no pointers and are safe to call
        // from the hook thread.
        let foreground = unsafe { GetForegroundWindow() };
        if foreground.is_null() {
            return None;
        }
        let window_class = class_name(foreground)?;
        let desktop = is_desktop_class(&window_class);
        let cabinet = is_cabinet_class(&window_class);
        if !desktop && !cabinet {
            trace(format!("foreground class {window_class}"));
            return None;
        }
        if !foreground_is_explorer(foreground) {
            trace("foreground not explorer.exe");
            return None;
        }
        // SAFETY: GUITHREADINFO is initialized with its size for thread 0,
        // which selects the foreground thread.
        let mut info: GUITHREADINFO = unsafe { std::mem::zeroed() };
        info.cbSize = size_of::<GUITHREADINFO>() as u32;
        if unsafe { GetGUIThreadInfo(0, &mut info) } == 0 {
            trace("GetGUIThreadInfo failed");
            return None;
        }
        if info.flags & (GUI_INMENUMODE | GUI_SYSTEMMENUMODE | GUI_POPUPMENUMODE) != 0 {
            trace(format!("menu mode flags={:#x}", info.flags));
            return None;
        }
        if !focus_is_shell_view(foreground, info.hwndFocus) {
            trace(format!(
                "focus not shell view: hwnd={} class={:?}",
                info.hwndFocus as isize,
                class_name(info.hwndFocus)
            ));
            return None;
        }
        let read = self.cache.current();
        let ClipboardRead::Files { items, effect } = read else {
            trace("clipboard not files");
            return None;
        };
        if is_move_or_link_effect(effect) {
            trace(format!("effect {effect} is move/link"));
            return None;
        }
        let classified = paste::classify(&items);
        if classified.supported.is_empty() || !classified.skipped.is_empty() {
            trace(format!(
                "classification supported={} skipped={}",
                classified.supported.len(),
                classified.skipped.len()
            ));
            return None;
        }
        // Only touch the shell helper after the cheap local checks passed.
        let folder = if desktop {
            self.desktop_folder.clone()
        } else {
            self.shells
                .folder_for_window(foreground as isize, SHELL_FOLDER_TIMEOUT)
        };
        let Some(folder) = folder else {
            trace("active folder unresolved");
            return None;
        };
        if let Err(error) = paste::validate_destination(&folder) {
            trace(format!("destination rejected: {error}"));
            return None;
        }
        Some((folder, classified.supported))
    }
}

fn key_down(vk: u16) -> bool {
    // SAFETY: GetAsyncKeyState takes a virtual-key code and no pointers.
    unsafe { (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0 }
}

fn modifiers_are_plain_ctrl_v() -> bool {
    let ctrl = key_down(VK_CONTROL) || key_down(VK_LCONTROL) || key_down(VK_RCONTROL);
    let shift = key_down(VK_SHIFT) || key_down(VK_LSHIFT) || key_down(VK_RSHIFT);
    let alt = key_down(VK_MENU) || key_down(VK_LMENU) || key_down(VK_RMENU);
    let win = key_down(VK_LWIN) || key_down(VK_RWIN);
    ctrl && !shift && !alt && !win
}

fn is_desktop_class(class: &str) -> bool {
    class.eq_ignore_ascii_case("Progman") || class.eq_ignore_ascii_case("WorkerW")
}

fn is_cabinet_class(class: &str) -> bool {
    class.eq_ignore_ascii_case("CabinetWClass") || class.eq_ignore_ascii_case("ExploreWClass")
}

fn class_name(hwnd: HWND) -> Option<String> {
    let mut buffer = [0u16; 256];
    // SAFETY: buffer is a valid writable array of the given length.
    let len = unsafe { GetClassNameW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32) };
    if len <= 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&buffer[..len as usize]))
}

fn foreground_is_explorer(hwnd: HWND) -> bool {
    let mut pid = 0u32;
    // SAFETY: hwnd is a live window handle and pid is a valid out pointer.
    unsafe {
        GetWindowThreadProcessId(hwnd, &mut pid);
    }
    if pid == 0 {
        return false;
    }
    // SAFETY: OpenProcess requests only query access to the existing process.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return false;
    }
    let mut buffer = [0u16; 1024];
    let mut len = buffer.len() as u32;
    // SAFETY: process is a valid handle and buffer/len describe writable storage.
    let read = unsafe { QueryFullProcessImageNameW(process, 0, buffer.as_mut_ptr(), &mut len) };
    // SAFETY: closes the handle opened above, regardless of the query result.
    unsafe {
        CloseHandle(process);
    }
    if read == 0 || len as usize >= buffer.len() {
        return false;
    }
    let image = std::ffi::OsString::from_wide(&buffer[..len as usize]);
    Path::new(&image)
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("explorer.exe"))
}

/// The focused control must be the shell view itself, not an address bar,
/// search box, rename/edit field, navigation tree, or menu/menu-adjacent UI.
fn focus_is_shell_view(foreground: HWND, focus: HWND) -> bool {
    if focus.is_null() {
        return false;
    }
    let Some(focus_class) = class_name(focus) else {
        return false;
    };
    if !focus_class.eq_ignore_ascii_case("DirectUIHWND")
        && !focus_class.eq_ignore_ascii_case("SysListView32")
    {
        return false;
    }
    let mut current = focus;
    let mut saw_def_view = false;
    for _ in 0..16 {
        // SAFETY: GetParent accepts any window handle and returns null if none.
        let parent = unsafe { GetParent(current) };
        if parent.is_null() {
            return false;
        }
        if let Some(parent_class) = class_name(parent)
            && parent_class.eq_ignore_ascii_case("SHELLDLL_DefView")
        {
            saw_def_view = true;
        }
        current = parent;
        if saw_def_view && current == foreground {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_explorer_window_classes_are_recognized() {
        assert!(is_desktop_class("Progman"));
        assert!(is_desktop_class("WORKERW"));
        assert!(is_cabinet_class("CabinetWClass"));
        assert!(is_cabinet_class("ExploreWClass"));
        assert!(!is_cabinet_class("ApplicationFrameWindow"));
        assert!(!is_desktop_class("Progman2"));
        assert!(!injectable(-1));
        assert!(injectable(0));
    }
}
