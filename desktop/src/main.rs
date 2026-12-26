#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod clipboard;
mod explorer;
mod hook;
mod jobs;
mod paste;
mod shell;

use clipboard::ClipboardRead;
use jobs::{Controller, Notice, PreSkip, StartError, View};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        mpsc::{self, RecvTimeoutError, Sender},
    },
    thread,
    time::{Duration, Instant},
};
use tauri::{
    AppHandle, Manager, State, WindowEvent,
    menu::{CheckMenuItem, CheckMenuItemBuilder, MenuBuilder, MenuItemBuilder},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
};
use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

const MAIN_WINDOW: &str = "main";
/// How long the copy collector waits for more per-item context-menu launches
/// before it reports skipped items or clears a stale notice.
const COPY_QUIET_PERIOD: Duration = Duration::from_millis(180);
/// A gap longer than this starts a new "Copy with QuickCopy" selection.
const COPY_RESET_GAP: Duration = Duration::from_millis(1500);

static COPY_SENDER: OnceLock<Sender<Vec<PathBuf>>> = OnceLock::new();

type AppState<'a> = State<'a, Mutex<Controller>>;

#[tauri::command]
fn snapshot(state: AppState<'_>, id: Option<u64>) -> Result<View, String> {
    state.lock().unwrap().view(id)
}

#[tauri::command]
fn cancel(state: AppState<'_>, id: u64) -> Result<(), String> {
    state.lock().unwrap().cancel(id)
}

fn show_window(app: &AppHandle) {
    let Some(window) = app.get_webview_window(MAIN_WINDOW) else {
        return;
    };
    let _ = window.show();
    let _ = window.unminimize();
    let _ = window.set_skip_taskbar(false);
    let _ = window.set_focus();
    if let Ok(hwnd) = window.hwnd() {
        // SAFETY: GetForegroundWindow takes no pointers.
        let foreground = unsafe { GetForegroundWindow() };
        if foreground == hwnd.0 {
            // The WebView2 window suppresses this process's low-level keyboard
            // hook while focused, so a V key-up that happens now is invisible.
            hook::reset_key_state();
        }
    }
}

fn hide_window(app: &AppHandle) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || hide_window_now(&handle));
}

fn hide_window_now(app: &AppHandle) {
    let Some(window) = app.get_webview_window(MAIN_WINDOW) else {
        return;
    };
    let _ = window.set_skip_taskbar(true);
    let _ = window.hide();
}

fn notify_notice(app: &AppHandle, notice: Notice) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        {
            let state = handle.state::<Mutex<Controller>>();
            state.lock().unwrap().show_notice(notice);
        }
        show_window(&handle);
    });
}

fn start_paste_job(
    app: &AppHandle,
    items: Vec<PathBuf>,
    destination: PathBuf,
    origin: Option<isize>,
    skipped: Vec<PreSkip>,
) {
    let started = {
        let state = app.state::<Mutex<Controller>>();
        state
            .lock()
            .unwrap()
            .start_paste(&items, &destination, origin, skipped)
    };
    match started {
        Ok(_) => show_window(app),
        // Keep the existing job's window in front; do not replace its state.
        Err(StartError::Busy) => show_window(app),
        Err(StartError::Rejected(message)) => {
            notify_notice(app, Notice::error("Could not paste", message));
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Launch {
    Copy(Vec<PathBuf>),
    Paste(PathBuf),
    Hidden,
}

fn resolve_arg(raw: &str, cwd: &Path) -> PathBuf {
    let path = PathBuf::from(raw);
    if path.is_absolute() {
        path
    } else {
        cwd.join(path)
    }
}

fn parse_launch(args: &[String], cwd: &Path) -> Launch {
    match args {
        [flag, rest @ ..] if flag == "--copy" => {
            Launch::Copy(rest.iter().map(|item| resolve_arg(item, cwd)).collect())
        }
        [flag, folder] if flag == "--paste" => Launch::Paste(resolve_arg(folder, cwd)),
        _ => Launch::Hidden,
    }
}

fn dispatch(app: &AppHandle, args: &[String], cwd: &Path) {
    match parse_launch(args, cwd) {
        Launch::Hidden => {}
        Launch::Copy(items) => queue_copy(app, items),
        Launch::Paste(destination) => paste_with_quickcopy(app, destination),
    }
}

/// Explorer launches a static `%1` verb once per selected item. Items from
/// launches that arrive close together are one selection; a long gap or a
/// repeated item starts a new selection.
struct CopyBurst {
    items: Vec<PathBuf>,
    last: Option<Instant>,
}

impl CopyBurst {
    fn new() -> Self {
        Self {
            items: Vec::new(),
            last: None,
        }
    }

    fn accept(&mut self, incoming: &[PathBuf], now: Instant) -> bool {
        let reset = self
            .last
            .is_none_or(|last| now.saturating_duration_since(last) > COPY_RESET_GAP)
            || incoming.iter().any(|item| self.items.contains(item));
        if reset {
            self.items.clear();
        }
        self.items.extend(incoming.iter().cloned());
        self.last = Some(now);
        reset
    }

    fn items(&self) -> &[PathBuf] {
        &self.items
    }
}

fn queue_copy(app: &AppHandle, items: Vec<PathBuf>) {
    if let Some(sender) = COPY_SENDER.get() {
        let _ = sender.send(items);
    } else {
        // The collector is installed during setup; this only covers unusual
        // callers that dispatch before setup finished.
        let staged = stage_copy(&items).map(|_| ());
        finish_copy(app, &items, staged);
    }
}

fn start_copy_collector(app: AppHandle) -> Sender<Vec<PathBuf>> {
    let (sender, receiver) = mpsc::channel::<Vec<PathBuf>>();
    let worker = app.clone();
    let spawned = thread::Builder::new()
        .name("quickcopy-copy-collector".into())
        .spawn(move || {
            let mut burst = CopyBurst::new();
            while let Ok(first) = receiver.recv() {
                if first.is_empty() {
                    if burst.items().is_empty() {
                        finish_copy(&worker, &[], Ok(()));
                    }
                    continue;
                }
                burst.accept(&first, Instant::now());
                let mut last_stage = stage_copy(burst.items()).map(|_| ());
                loop {
                    match receiver.recv_timeout(COPY_QUIET_PERIOD) {
                        Ok(items) => {
                            if items.is_empty() {
                                continue;
                            }
                            burst.accept(&items, Instant::now());
                            last_stage = stage_copy(burst.items()).map(|_| ());
                        }
                        Err(RecvTimeoutError::Timeout) => {
                            finish_copy(&worker, burst.items(), last_stage);
                            break;
                        }
                        Err(RecvTimeoutError::Disconnected) => {
                            finish_copy(&worker, burst.items(), last_stage);
                            return;
                        }
                    }
                }
            }
        });
    if let Err(error) = spawned {
        notify_notice(
            &app,
            Notice::error(
                "Copy helper unavailable",
                format!("Could not start the copy collector: {error}"),
            ),
        );
    }
    sender
}

/// Stage the supported items of the current selection on the clipboard as an
/// Explorer copy list. Called after every item so the clipboard is ready even
/// while a multi-selection is still being collected.
fn stage_copy(items: &[PathBuf]) -> Result<paste::Classified, String> {
    let classified = paste::classify(items);
    if classified.supported.is_empty() {
        return Ok(classified);
    }
    clipboard::write_clipboard_copy(&classified.supported)?;
    Ok(classified)
}

/// Report the final state of one selection after the burst of per-item
/// launches has gone quiet.
fn finish_copy(app: &AppHandle, items: &[PathBuf], staged: Result<(), String>) {
    let classified = paste::classify(items);
    if classified.supported.is_empty() {
        let message = if items.is_empty() {
            "No files or folders were selected."
        } else {
            "None of the selected items can be copied with QuickCopy. The clipboard was left unchanged."
        };
        notify_notice(
            app,
            Notice::error("Nothing copied", message).with_items(classified.skipped_details()),
        );
        return;
    }
    if let Err(error) = staged {
        notify_notice(app, Notice::error("Nothing copied", error));
        return;
    }
    if classified.skipped.is_empty() {
        let cleared = {
            let state = app.state::<Mutex<Controller>>();
            state.lock().unwrap().clear_notice_for_hidden_copy()
        };
        if cleared {
            hide_window(app);
        }
    } else {
        let skipped = classified.skipped.len();
        let copied = classified.supported.len();
        let message = format!(
            "{} item{} ready to paste with QuickCopy. {} unsupported item{} left out.",
            copied,
            if copied == 1 { "" } else { "s" },
            skipped,
            if skipped == 1 { "" } else { "s" },
        );
        notify_notice(
            app,
            Notice::warning("Copied with QuickCopy", message)
                .with_items(classified.skipped_details()),
        );
    }
}

/// Context-menu "Paste with QuickCopy": paste the file-list clipboard into the
/// clicked folder, skipping unsupported top-level items with a notice.
fn paste_with_quickcopy(app: &AppHandle, destination: PathBuf) {
    let read = clipboard::read_clipboard();
    if read.is_move_or_link() {
        notify_notice(
            app,
            Notice::error(
                "Can't paste this clipboard",
                "The clipboard contains cut or linked items. QuickCopy only copies; use File Explorer for moves and links.",
            ),
        );
        return;
    }
    let items = match read {
        ClipboardRead::Unavailable => {
            notify_notice(
                app,
                Notice::error(
                    "Clipboard unavailable",
                    "QuickCopy could not read the clipboard. Try again.",
                ),
            );
            return;
        }
        ClipboardRead::Other => {
            notify_notice(
                app,
                Notice::error(
                    "Nothing to paste",
                    "The clipboard does not contain copied files or folders. File Explorer handles this paste instead.",
                ),
            );
            return;
        }
        ClipboardRead::Files { items, .. } => items,
    };
    if let Err(error) = paste::validate_destination(&destination) {
        notify_notice(app, Notice::error("Can't paste here", error));
        return;
    }
    let classified = paste::classify(&items);
    if classified.supported.is_empty() {
        notify_notice(
            app,
            Notice::error(
                "Nothing to paste",
                "None of the clipboard items can be pasted with QuickCopy.",
            )
            .with_items(classified.skipped_details()),
        );
        return;
    }
    // Prefer the Explorer frame that owned the context menu, when it is the
    // window showing the clicked folder.
    // SAFETY: GetForegroundWindow takes no pointers.
    let origin = unsafe { GetForegroundWindow() } as isize;
    start_paste_job(
        app,
        classified.supported,
        destination,
        Some(origin),
        classified.skipped,
    );
}

struct TrayItems {
    verify: CheckMenuItem<tauri::Wry>,
    report: CheckMenuItem<tauri::Wry>,
}

fn setup_tray(app: &AppHandle) -> tauri::Result<()> {
    let show = MenuItemBuilder::with_id("show", "Show QuickCopy").build(app)?;
    let verify = CheckMenuItemBuilder::with_id("verify", "Verify copies (SHA-256)")
        .checked(false)
        .build(app)?;
    let report = CheckMenuItemBuilder::with_id("report", "Save a report")
        .checked(false)
        .build(app)?;
    let exit = MenuItemBuilder::with_id("exit", "Exit").build(app)?;
    let menu = MenuBuilder::new(app)
        .item(&show)
        .item(&verify)
        .item(&report)
        .separator()
        .item(&exit)
        .build()?;
    app.manage(TrayItems {
        verify: verify.clone(),
        report: report.clone(),
    });

    let click_handle = app.clone();
    let mut builder = TrayIconBuilder::with_id("quickcopy-tray")
        .tooltip("QuickCopy")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(move |app, event| match event.id().as_ref() {
            "show" => show_window(app),
            "verify" => {
                let checked = {
                    let state = app.state::<Mutex<Controller>>();
                    state.lock().unwrap().toggle_verify()
                };
                if let Some(items) = app.try_state::<TrayItems>() {
                    let _ = items.verify.set_checked(checked);
                }
            }
            "report" => {
                let checked = {
                    let state = app.state::<Mutex<Controller>>();
                    state.lock().unwrap().toggle_report()
                };
                if let Some(items) = app.try_state::<TrayItems>() {
                    let _ = items.report.set_checked(checked);
                }
            }
            "exit" => exit_app(app),
            _ => {}
        })
        .on_tray_icon_event(move |_tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_window(&click_handle);
            }
        });
    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    builder.build(app)?;
    Ok(())
}

fn exit_app(app: &AppHandle) {
    let active = {
        let state = app.state::<Mutex<Controller>>();
        state.lock().unwrap().cancel_for_exit()
    };
    match active {
        Some(job) => {
            let app = app.clone();
            thread::spawn(move || {
                job.wait_finished();
                app.exit(0);
            });
        }
        None => app.exit(0),
    }
}

fn main() {
    let initial_args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let initial_cwd = std::env::current_dir().unwrap_or_default();

    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, argv, cwd| {
            let args = argv.get(1..).unwrap_or(&[]);
            dispatch(app, args, Path::new(&cwd));
        }))
        .manage(Mutex::new(Controller::default()))
        .invoke_handler(tauri::generate_handler![snapshot, cancel])
        .setup(move |app| {
            let handle = app.handle().clone();
            let mut registration_errors = Vec::new();
            if let Err(error) = shell::register_context_menu() {
                registration_errors.push(format!("Context menu: {error}"));
            }
            if let Err(error) = shell::register_autostart() {
                registration_errors.push(format!("Autostart: {error}"));
            }
            if !registration_errors.is_empty() {
                notify_notice(
                    &handle,
                    Notice::warning(
                        "QuickCopy registration incomplete",
                        registration_errors.join(" "),
                    ),
                );
            }
            let finish_handle = handle.clone();
            {
                let state = handle.state::<Mutex<Controller>>();
                state.lock().unwrap().set_on_finish(Arc::new(move |job_id| {
                    let handle = finish_handle.clone();
                    let _ = handle.clone().run_on_main_thread(move || {
                        let finished = {
                            let state = handle.state::<Mutex<Controller>>();
                            match state.lock() {
                                Ok(mut controller) => controller.job_finished(job_id),
                                Err(poisoned) => poisoned.into_inner().job_finished(job_id),
                            }
                        };
                        if finished.hide {
                            hide_window_now(&handle);
                        }
                        if let Some(reveal) = finished.reveal {
                            explorer::reveal_in_explorer(
                                &reveal.destination,
                                &reveal.items,
                                reveal.origin,
                            );
                        }
                    });
                }));
            }
            setup_tray(&handle)?;
            hook::spawn(handle.clone());
            let _ = COPY_SENDER.set(start_copy_collector(handle.clone()));
            dispatch(&handle, &initial_args, &initial_cwd);
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() != MAIN_WINDOW {
                return;
            }
            if let WindowEvent::CloseRequested { api, .. } = event {
                let cancel_and_hide_later = {
                    let state = window.state::<Mutex<Controller>>();
                    state.lock().unwrap().close_requested()
                };
                // Closing never ends the helper; it hides now or once an active
                // job has stopped and its summary is available.
                api.prevent_close();
                if !cancel_and_hide_later {
                    hide_window(window.app_handle());
                }
            }
        })
        .run(tauri::generate_context!())
        .expect("could not run QuickCopy");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_arguments_cover_copy_paste_relative_and_unknown_forms() {
        let cwd = Path::new(r"C:\work");
        assert_eq!(parse_launch(&[], cwd), Launch::Hidden);
        assert_eq!(
            parse_launch(
                &["--copy".into(), r"C:\a b\one.txt".into(), r"D:\two".into()],
                cwd
            ),
            Launch::Copy(vec![
                PathBuf::from(r"C:\a b\one.txt"),
                PathBuf::from(r"D:\two"),
            ])
        );
        assert_eq!(
            parse_launch(&["--copy".into(), "relative.txt".into()], cwd),
            Launch::Copy(vec![PathBuf::from(r"C:\work\relative.txt")])
        );
        assert_eq!(
            parse_launch(&["--copy".into()], cwd),
            Launch::Copy(Vec::new())
        );
        assert_eq!(
            parse_launch(&["--paste".into(), "sub folder".into()], cwd),
            Launch::Paste(PathBuf::from(r"C:\work\sub folder"))
        );
        assert_eq!(
            parse_launch(&["--paste".into(), r"E:\target".into()], cwd),
            Launch::Paste(PathBuf::from(r"E:\target"))
        );
        assert_eq!(parse_launch(&["--paste".into()], cwd), Launch::Hidden);
        assert_eq!(
            parse_launch(&["--paste".into(), r"C:\a".into(), "extra".into()], cwd),
            Launch::Hidden
        );
        assert_eq!(parse_launch(&["--unknown".into()], cwd), Launch::Hidden);
        assert_eq!(parse_launch(&["C:\\file.txt".into()], cwd), Launch::Hidden);
    }

    #[test]
    fn copy_burst_merges_per_item_launches_and_resets_on_gaps_or_repeats() {
        let a = PathBuf::from(r"C:\data\a.txt");
        let b = PathBuf::from(r"C:\data\b.txt");
        let c = PathBuf::from(r"C:\data\c.txt");
        let t0 = Instant::now();
        let mut burst = CopyBurst::new();

        assert!(burst.accept(std::slice::from_ref(&a), t0));
        assert_eq!(burst.items(), std::slice::from_ref(&a));

        assert!(!burst.accept(std::slice::from_ref(&b), t0 + Duration::from_millis(60)));
        assert_eq!(burst.items(), &[a.clone(), b.clone()]);

        // Repeating an item means the user invoked the verb again.
        assert!(burst.accept(std::slice::from_ref(&a), t0 + Duration::from_millis(120)));
        assert_eq!(burst.items(), std::slice::from_ref(&a));

        // A long gap starts a new selection.
        assert!(burst.accept(std::slice::from_ref(&c), t0 + Duration::from_secs(3)));
        assert_eq!(burst.items(), &[c]);
    }
}
