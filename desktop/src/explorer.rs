use std::{
    ffi::c_void,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, Sender, SyncSender},
    thread,
    time::Duration,
};
use windows::{
    Win32::{
        Foundation::HWND,
        System::{
            Com::{
                CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
                CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IServiceProvider,
            },
            Threading::{AttachThreadInput, GetCurrentThreadId},
            Variant::{VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_I4},
        },
        UI::{
            Shell::{
                Common::ITEMIDLIST, FOLDERID_Desktop, GPFIDL_DEFAULT, IFolderView,
                ILCreateFromPathW, ILFindLastID, ILFree, IPersistFolder2, IShellBrowser,
                IShellView, IShellWindows, IWebBrowser2, KF_FLAG_DEFAULT, SHGetKnownFolderPath,
                SHGetPathFromIDListEx, SHOpenFolderAndSelectItems, SID_STopLevelBrowser,
                SVSI_DESELECTOTHERS, SVSI_ENSUREVISIBLE, SVSI_FOCUSED, SVSI_SELECT, ShellWindows,
            },
            WindowsAndMessaging::{
                BringWindowToTop, FindWindowExW, GetClassNameW, GetForegroundWindow,
                GetWindowThreadProcessId, IsIconic, SW_RESTORE, SW_SHOW, SetForegroundWindow,
                ShowWindow,
            },
        },
    },
    core::{Interface, PCWSTR, PWSTR, w},
};

/// A low-level keyboard hook runs in an input-synchronous context where
/// out-of-process COM calls fail with RPC_E_CANTCALLOUT_ININPUTSYNCCALL. All
/// shell lookups therefore run on this dedicated STA thread; the hook waits a
/// bounded time for a reply and otherwise lets Explorer paste natively.
pub struct ShellFolders {
    sender: Option<Sender<LookupRequest>>,
}

struct LookupRequest {
    hwnd: isize,
    reply: SyncSender<Option<PathBuf>>,
}

impl ShellFolders {
    pub fn start() -> Self {
        Self {
            sender: spawn_worker(),
        }
    }

    /// Resolve the active folder of the given Explorer frame, or return None
    /// if the shell does not answer before the hook's deadline.
    pub fn folder_for_window(&mut self, hwnd: isize, timeout: Duration) -> Option<PathBuf> {
        if self.sender.is_none() {
            self.sender = spawn_worker();
        }
        let sender = self.sender.as_ref()?.clone();
        let (reply, response) = mpsc::sync_channel(1);
        if sender.send(LookupRequest { hwnd, reply }).is_err() {
            self.sender = None;
            return None;
        }
        match response.recv_timeout(timeout) {
            Ok(folder) => folder,
            Err(error) => {
                crate::hook::trace(format!("explorer: lookup wait failed: {error}"));
                // Replace a worker that missed the deadline instead of
                // queueing later lookups behind a stuck shell call.
                self.sender = None;
                None
            }
        }
    }
}

fn spawn_worker() -> Option<Sender<LookupRequest>> {
    let (sender, receiver) = mpsc::channel::<LookupRequest>();
    let spawned = thread::Builder::new()
        .name("quickcopy-shell-com".into())
        .spawn(move || worker(&receiver));
    match spawned {
        Ok(_) => Some(sender),
        Err(error) => {
            crate::hook::trace(format!("explorer: worker spawn failed: {error}"));
            None
        }
    }
}

fn worker(receiver: &Receiver<LookupRequest>) {
    let mut explorer = Explorer::new();
    explorer.warm_up();
    while let Ok(request) = receiver.recv() {
        let folder = if explorer.com {
            explorer.shell_folder(request.hwnd)
        } else {
            None
        };
        let _ = request.reply.send(folder);
    }
}

/// Shell COM helper that resolves a top-level Explorer window to its active
/// tab's file-system folder. Stays on the worker's initialized COM thread.
pub struct Explorer {
    com: bool,
    shell_windows: Option<IShellWindows>,
}

impl Explorer {
    fn new() -> Self {
        // SAFETY: called once at the start of the dedicated worker thread.
        let initialized =
            unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        Self {
            com: initialized.is_ok(),
            shell_windows: None,
        }
    }

    /// Create the ShellWindows proxy ahead of the first Ctrl+V so the hook's
    /// bounded lookup wait is spent on the folder query, not on cold RPC.
    fn warm_up(&mut self) {
        if !self.com || self.shell_windows.is_some() {
            return;
        }
        // SAFETY: ShellWindows is a registered local-server coclass.
        if let Ok(windows) = unsafe { CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER) } {
            self.shell_windows = Some(windows);
        }
    }

    /// Resolve the folder shown in the active tab of the given Explorer frame.
    fn shell_folder(&mut self, foreground: isize) -> Option<PathBuf> {
        use crate::hook::trace;
        if !self.com {
            trace("explorer: COM not initialized");
            return None;
        }
        let windows = match &self.shell_windows {
            Some(windows) => windows.clone(),
            None => {
                // SAFETY: ShellWindows is a registered local-server coclass.
                let result: windows::core::Result<IShellWindows> =
                    unsafe { CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER) };
                match result {
                    Ok(windows) => {
                        self.shell_windows = Some(windows.clone());
                        windows
                    }
                    Err(error) => {
                        trace(format!("explorer: ShellWindows CoCreateInstance: {error}"));
                        return None;
                    }
                }
            }
        };
        let count = match unsafe { windows.Count() } {
            Ok(count) if count > 0 => count,
            Ok(_) => {
                trace("explorer: ShellWindows count is 0");
                self.shell_windows = None;
                return None;
            }
            Err(error) => {
                trace(format!("explorer: ShellWindows.Count: {error}"));
                self.shell_windows = None;
                return None;
            }
        };
        let active_tab = active_tab_window(foreground);
        let mut entry_tabs = Vec::new();
        let mut entries = Vec::new();
        for index in 0..count {
            let variant = variant_i32(index);
            // SAFETY: variant is a live VT_I4 for the duration of the call.
            let dispatch = match unsafe { windows.Item(&variant) } {
                Ok(dispatch) => dispatch,
                Err(error) => {
                    trace(format!("explorer: Item({index}): {error}"));
                    continue;
                }
            };
            let browser = match dispatch.cast::<IWebBrowser2>() {
                Ok(browser) => browser,
                Err(error) => {
                    trace(format!(
                        "explorer: Item({index}) cast IWebBrowser2: {error}"
                    ));
                    continue;
                }
            };
            // SAFETY: the browser dispatch is a live Shell window object.
            let hwnd = match unsafe { browser.HWND() } {
                Ok(hwnd) => hwnd,
                Err(error) => {
                    trace(format!("explorer: Item({index}) HWND: {error}"));
                    continue;
                }
            };
            if hwnd.0 != foreground {
                continue;
            }
            let visible = match unsafe { browser.Visible() } {
                Ok(visible) => visible.0 != 0,
                Err(error) => {
                    trace(format!("explorer: Item({index}) Visible: {error}"));
                    false
                }
            };
            // Each Explorer tab registers its own IWebBrowser2 with the same
            // top-level HWND. IShellBrowser::GetWindow distinguishes the tabs.
            let tab_hwnd = match unsafe { top_level_shell_browser(&browser) } {
                Some(shell_browser) => match unsafe { shell_browser.GetWindow() } {
                    Ok(window) => window.0 as isize,
                    Err(error) => {
                        trace(format!("explorer: Item({index}) GetWindow: {error}"));
                        0
                    }
                },
                None => 0,
            };
            entry_tabs.push(tab_hwnd);
            entries.push((index, tab_hwnd, visible, browser));
        }
        let selected = select_entry(&entry_tabs, active_tab)?;
        let (index, tab_hwnd, visible, browser) = &entries[selected];
        trace(format!(
            "explorer: frame={foreground:#x} active_tab={active_tab:?} entries={entry_tabs:x?} selected={index} tab={tab_hwnd:#x} visible={visible}"
        ));
        let shell_browser = unsafe { top_level_shell_browser(browser) }?;
        let Some(folder) = (unsafe { active_view_folder(&shell_browser) }) else {
            trace(format!("explorer: Item({index}) active_view_folder failed"));
            return None;
        };
        Some(folder)
    }

    /// The user's Desktop folder, used when the desktop itself has focus.
    pub fn desktop_folder() -> Option<PathBuf> {
        // SAFETY: the returned string is owned by the shell allocator and is
        // released below with CoTaskMemFree.
        let path: PWSTR =
            unsafe { SHGetKnownFolderPath(&FOLDERID_Desktop, KF_FLAG_DEFAULT, None) }.ok()?;
        if path.is_null() {
            return None;
        }
        let text = unsafe { path.to_string() }.ok();
        unsafe {
            CoTaskMemFree(Some(path.0 as *const c_void));
        }
        text.map(PathBuf::from)
    }
}

/// Open the destination folder in Explorer and select the pasted top-level
/// items. Runs on its own STA thread so the finish hook never blocks the UI.
pub fn reveal_in_explorer(destination: &Path, items: &[PathBuf], origin: Option<isize>) {
    let destination = destination.to_path_buf();
    let items = items.to_vec();
    let spawned = thread::Builder::new()
        .name("quickcopy-reveal".into())
        .spawn(move || reveal_on_sta(&destination, &items, origin));
    if let Err(error) = spawned {
        crate::hook::trace(format!("explorer: reveal thread spawn failed: {error}"));
    }
}

struct ExistingView {
    frame: isize,
    view: IShellView,
}

fn reveal_on_sta(destination: &Path, items: &[PathBuf], origin: Option<isize>) {
    // SAFETY: this is a fresh thread dedicated to this reveal operation.
    let initialized =
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    if initialized.is_err() {
        crate::hook::trace("explorer: reveal COM initialization failed");
        return;
    }
    let folder_pidl = path_pidl(destination);
    if folder_pidl.is_null() {
        crate::hook::trace("explorer: reveal folder PIDL failed");
        // SAFETY: balances the successful CoInitializeEx above.
        unsafe {
            CoUninitialize();
        }
        return;
    }
    let mut full_pidls: Vec<*mut ITEMIDLIST> = Vec::new();
    let mut child_pidls: Vec<*const ITEMIDLIST> = Vec::new();
    for item in items {
        let Some(name) = item.file_name() else {
            continue;
        };
        let target = destination.join(name);
        if !target.exists() {
            continue;
        }
        let pidl = path_pidl(&target);
        if pidl.is_null() {
            continue;
        }
        // SAFETY: pidl is a live full PIDL; the returned pointer addresses its
        // last item ID, which is the child PIDL relative to the destination.
        let child = unsafe { ILFindLastID(pidl) };
        if child.is_null() {
            // SAFETY: pidl was allocated by ILCreateFromPathW.
            unsafe {
                ILFree(Some(pidl as *const ITEMIDLIST));
            }
            continue;
        }
        full_pidls.push(pidl);
        child_pidls.push(child as *const ITEMIDLIST);
    }
    if !child_pidls.is_empty() {
        let reused = find_existing_view(destination, origin).is_some_and(|existing| {
            crate::hook::trace(format!(
                "explorer: reusing frame={:#x} for {}",
                existing.frame,
                destination.display()
            ));
            activate_window(existing.frame);
            select_items(&existing.view, &child_pidls)
        });
        if !reused {
            // Windows 11 opens a second window at the same folder even when
            // one is already open, so this is only the no-open-window fallback.
            crate::hook::trace(format!(
                "explorer: no reusable view for {}; opening folder",
                destination.display()
            ));
            // SAFETY: folder_pidl is absolute and child_pidls are its children.
            let result = unsafe {
                SHOpenFolderAndSelectItems(folder_pidl as *const ITEMIDLIST, Some(&child_pidls), 0)
            };
            if let Err(error) = result {
                crate::hook::trace(format!("explorer: SHOpenFolderAndSelectItems: {error}"));
            }
        }
    }
    for pidl in full_pidls {
        // SAFETY: pidl was allocated by ILCreateFromPathW.
        unsafe {
            ILFree(Some(pidl as *const ITEMIDLIST));
        }
    }
    // SAFETY: folder_pidl was allocated by ILCreateFromPathW.
    unsafe {
        ILFree(Some(folder_pidl as *const ITEMIDLIST));
        CoUninitialize();
    }
}

/// Find an already-open Explorer folder view showing `destination`. Only the
/// active tab of a frame is eligible; the top-level frame came from the Ctrl+V
/// target if available, then the foreground window, then the first match.
fn find_existing_view(destination: &Path, preferred_frame: Option<isize>) -> Option<ExistingView> {
    use crate::hook::trace;
    // SAFETY: ShellWindows is a registered local-server coclass and COM is
    // initialized on this reveal thread.
    let windows: IShellWindows =
        unsafe { CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER) }.ok()?;
    let count = unsafe { windows.Count() }.ok()?;
    if count <= 0 {
        return None;
    }
    // SAFETY: GetForegroundWindow takes no pointers.
    let foreground = unsafe { GetForegroundWindow() }.0 as isize;
    let mut matches = Vec::new();
    for index in 0..count {
        let variant = variant_i32(index);
        // SAFETY: variant is a live VT_I4 for the duration of the call.
        let Ok(dispatch) = (unsafe { windows.Item(&variant) }) else {
            continue;
        };
        let Ok(browser) = dispatch.cast::<IWebBrowser2>() else {
            continue;
        };
        // SAFETY: the browser dispatch is a live Shell window object.
        let Ok(hwnd) = (unsafe { browser.HWND() }) else {
            continue;
        };
        let frame = hwnd.0;
        if !is_cabinet_window(frame) {
            continue;
        }
        let visible = matches!(unsafe { browser.Visible() }, Ok(visible) if visible.0 != 0);
        if !visible {
            continue;
        }
        let Some(shell_browser) = (unsafe { top_level_shell_browser(&browser) }) else {
            continue;
        };
        let Some(folder) = (unsafe { active_view_folder(&shell_browser) }) else {
            continue;
        };
        if !same_path(&folder, destination) {
            continue;
        }
        let tab = unsafe { shell_browser.GetWindow() }
            .map(|window| window.0 as isize)
            .unwrap_or(0);
        let active = active_tab_window(frame).is_none_or(|active| active == tab);
        let Ok(view) = (unsafe { shell_browser.QueryActiveShellView() }) else {
            continue;
        };
        trace(format!(
            "explorer: reveal candidate frame={frame:#x} tab={tab:#x} active={active} index={index}"
        ));
        matches.push((RevealCandidate { frame, active }, view));
    }
    let candidates: Vec<RevealCandidate> =
        matches.iter().map(|(candidate, _)| *candidate).collect();
    let selected = pick_reveal_candidate(&candidates, preferred_frame, Some(foreground))?;
    let (_, view) = matches.swap_remove(selected);
    Some(ExistingView {
        frame: candidates[selected].frame,
        view,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RevealCandidate {
    frame: isize,
    active: bool,
}

fn pick_reveal_candidate(
    candidates: &[RevealCandidate],
    preferred: Option<isize>,
    foreground: Option<isize>,
) -> Option<usize> {
    if let Some(preferred) = preferred
        && let Some(index) = candidates
            .iter()
            .position(|candidate| candidate.active && candidate.frame == preferred)
    {
        return Some(index);
    }
    if let Some(foreground) = foreground
        && let Some(index) = candidates
            .iter()
            .position(|candidate| candidate.active && candidate.frame == foreground)
    {
        return Some(index);
    }
    candidates.iter().position(|candidate| candidate.active)
}

fn select_items(view: &IShellView, child_pidls: &[*const ITEMIDLIST]) -> bool {
    use crate::hook::trace;
    let first =
        (SVSI_SELECT.0 | SVSI_DESELECTOTHERS.0 | SVSI_ENSUREVISIBLE.0 | SVSI_FOCUSED.0) as u32;
    let rest = (SVSI_SELECT.0 | SVSI_ENSUREVISIBLE.0) as u32;
    let mut last_error = None;
    // Explorer may not have processed the final directory-change notification
    // yet; retry briefly before falling back to opening a new window.
    for attempt in 0..8 {
        let mut ok = true;
        for (index, child) in child_pidls.iter().enumerate() {
            let flags = if index == 0 { first } else { rest };
            // SAFETY: child points into a live full PIDL for this view's folder.
            if let Err(error) = unsafe { view.SelectItem(*child, flags) } {
                last_error = Some(error);
                ok = false;
                break;
            }
        }
        if ok {
            return true;
        }
        if attempt < 7 {
            thread::sleep(Duration::from_millis(60));
        }
    }
    if let Some(error) = last_error {
        trace(format!("explorer: SelectItem failed: {error}"));
    }
    false
}

fn activate_window(frame: isize) {
    let hwnd = HWND(frame as *mut c_void);
    // SAFETY: frame is a live top-level Explorer window handle.
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        } else {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
        if !SetForegroundWindow(hwnd).as_bool() {
            // A background helper can be blocked from raising another process.
            // Attaching to the current foreground thread lifts that restriction.
            let foreground = GetForegroundWindow();
            let foreground_thread = GetWindowThreadProcessId(foreground, None);
            let current_thread = GetCurrentThreadId();
            if foreground_thread != 0
                && foreground_thread != current_thread
                && AttachThreadInput(current_thread, foreground_thread, true).as_bool()
            {
                let _ = SetForegroundWindow(hwnd);
                let _ = AttachThreadInput(current_thread, foreground_thread, false);
            }
        }
        let _ = BringWindowToTop(hwnd);
    }
}

fn is_cabinet_window(frame: isize) -> bool {
    let mut buffer = [0u16; 256];
    // SAFETY: buffer is a valid writable array for the class name.
    let len = unsafe { GetClassNameW(HWND(frame as *mut c_void), &mut buffer) };
    if len <= 0 {
        return false;
    }
    let class = String::from_utf16_lossy(&buffer[..len as usize]);
    class.eq_ignore_ascii_case("CabinetWClass") || class.eq_ignore_ascii_case("ExploreWClass")
}

fn same_path(left: &Path, right: &Path) -> bool {
    fn normalized(path: &Path) -> String {
        path.as_os_str()
            .to_string_lossy()
            .trim_end_matches(['\\', '/'])
            .to_lowercase()
    }
    normalized(left) == normalized(right)
}

fn path_pidl(path: &Path) -> *mut ITEMIDLIST {
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: wide is a NUL-terminated path for the duration of the call.
    unsafe { ILCreateFromPathW(PCWSTR(wide.as_ptr())) }
}

impl Drop for Explorer {
    fn drop(&mut self) {
        if self.com {
            // SAFETY: balances the successful CoInitializeEx in Explorer::new.
            unsafe {
                CoUninitialize();
            }
        }
    }
}

fn variant_i32(value: i32) -> VARIANT {
    VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: std::mem::ManuallyDrop::new(VARIANT_0_0 {
                vt: VT_I4,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: VARIANT_0_0_0 { lVal: value },
            }),
        },
    }
}

/// Windows 11 hosts every Explorer tab in a `ShellTabWindowClass` child of the
/// frame, with the active tab first in z-order. Legacy IE/Explorer tabs use
/// `TabWindowClass`. Frames without tabs have no such child.
fn active_tab_window(foreground: isize) -> Option<isize> {
    let frame = HWND(foreground as *mut c_void);
    for class in [w!("ShellTabWindowClass"), w!("TabWindowClass")] {
        // SAFETY: foreground is the live top-level Explorer frame handle, and
        // a null title filter returns the first matching child in z-order.
        if let Ok(tab) = unsafe { FindWindowExW(Some(frame), None, class, PCWSTR::null()) } {
            return Some(tab.0 as isize);
        }
    }
    None
}

/// Pick the shell-window entry for the frame being pasted into. When the frame
/// has tabs, only the entry whose tab control matches the active tab may be
/// used; the other tabs share the same top-level HWND. Without a tab child,
/// more than one entry is ambiguous and must not be guessed.
fn select_entry(tabs: &[isize], active_tab: Option<isize>) -> Option<usize> {
    match active_tab {
        Some(active) => tabs.iter().position(|&tab| tab == active),
        None if tabs.len() == 1 => Some(0),
        None => None,
    }
}

unsafe fn top_level_shell_browser(browser: &IWebBrowser2) -> Option<IShellBrowser> {
    use crate::hook::trace;
    let provider: IServiceProvider = match browser.cast() {
        Ok(provider) => provider,
        Err(error) => {
            trace(format!("explorer: cast IServiceProvider: {error}"));
            return None;
        }
    };
    // SAFETY: this is the documented service for the active shell view.
    // QueryService returns an owned interface reference.
    match unsafe { provider.QueryService(&SID_STopLevelBrowser) } {
        Ok(browser) => Some(browser),
        Err(error) => {
            trace(format!(
                "explorer: QueryService(top-level browser): {error}"
            ));
            None
        }
    }
}

unsafe fn active_view_folder(shell_browser: &IShellBrowser) -> Option<PathBuf> {
    use crate::hook::trace;
    let view = match unsafe { shell_browser.QueryActiveShellView() } {
        Ok(view) => view,
        Err(error) => {
            trace(format!("explorer: QueryActiveShellView: {error}"));
            return None;
        }
    };
    let folder_view: IFolderView = match view.cast() {
        Ok(folder_view) => folder_view,
        Err(error) => {
            trace(format!("explorer: cast IFolderView: {error}"));
            return None;
        }
    };
    let persist: IPersistFolder2 = match unsafe { folder_view.GetFolder() } {
        Ok(persist) => persist,
        Err(error) => {
            trace(format!("explorer: GetFolder: {error}"));
            return None;
        }
    };
    let pidl = match unsafe { persist.GetCurFolder() } {
        Ok(pidl) => pidl,
        Err(error) => {
            trace(format!("explorer: GetCurFolder: {error}"));
            return None;
        }
    };
    if pidl.is_null() {
        trace("explorer: GetCurFolder returned null");
        return None;
    }
    let mut buffer = vec![0u16; 32 * 1024];
    let ok = unsafe { SHGetPathFromIDListEx(pidl, &mut buffer, GPFIDL_DEFAULT) };
    unsafe {
        CoTaskMemFree(Some(pidl as *const c_void));
    }
    if !ok.as_bool() {
        trace("explorer: SHGetPathFromIDListEx failed");
        return None;
    }
    let Some(len) = buffer.iter().position(|&unit| unit == 0) else {
        trace("explorer: path not NUL-terminated");
        return None;
    };
    if len == 0 {
        trace("explorer: empty path");
        return None;
    }
    match String::from_utf16(&buffer[..len]) {
        Ok(path) => Some(PathBuf::from(path)),
        Err(error) => {
            trace(format!("explorer: path decode: {error}"));
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_tab_selects_its_own_shell_window_not_the_first_tab() {
        // Windows 11 with tabs: two tabs share the frame HWND. The first
        // ShellWindows entry is not necessarily the active tab.
        let tabs = [525940, 526140];
        assert_eq!(select_entry(&tabs, Some(526140)), Some(1));
        assert_eq!(select_entry(&tabs, Some(525940)), Some(0));
        assert_eq!(select_entry(&tabs, Some(999999)), None);
    }

    #[test]
    fn untabbed_frame_requires_a_single_shell_window_entry() {
        assert_eq!(select_entry(&[], None), None);
        assert_eq!(select_entry(&[1234], None), Some(0));
        // Multiple entries without a tab child are ambiguous: never guess.
        assert_eq!(select_entry(&[1234, 5678], None), None);
    }

    #[test]
    fn reveal_prefers_the_origin_window_then_foreground_and_only_active_tabs() {
        let candidates = [
            RevealCandidate {
                frame: 100,
                active: true,
            },
            RevealCandidate {
                frame: 200,
                active: false,
            },
            RevealCandidate {
                frame: 300,
                active: true,
            },
        ];
        // Origin frame wins even when another window is in front.
        assert_eq!(
            pick_reveal_candidate(&candidates, Some(100), Some(300)),
            Some(0)
        );
        // An origin frame whose matching entry is an inactive tab is skipped.
        assert_eq!(
            pick_reveal_candidate(&candidates, Some(200), Some(300)),
            Some(2)
        );
        // Without an origin match, the foreground window wins.
        assert_eq!(
            pick_reveal_candidate(&candidates, Some(999), Some(300)),
            Some(2)
        );
        // No preferred or foreground window falls back to the first active tab.
        assert_eq!(pick_reveal_candidate(&candidates, None, None), Some(0));
        // Only inactive tabs are never reused.
        assert_eq!(pick_reveal_candidate(&candidates[1..2], None, None), None);
    }

    #[test]
    fn reveal_paths_compare_case_insensitively_without_trailing_separator() {
        assert!(same_path(
            Path::new(r"C:\Users\Demo\Folder"),
            Path::new(r"c:\users\demo\folder\")
        ));
        assert!(!same_path(
            Path::new(r"C:\Users\Demo\Folder"),
            Path::new(r"C:\Users\Demo\Folder2")
        ));
    }
}
