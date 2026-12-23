#![cfg(windows)]
#![allow(linker_messages)]
//! Native `IExplorerCommand` COM server for the Windows 11 modern context menu.
//! The DLL lives next to `quickcopy-desktop.exe` and launches it with the same
//! `--copy` / `--paste` arguments as the classic registry verbs.

use std::{
    ffi::{OsString, c_void},
    os::windows::{ffi::OsStringExt, process::CommandExt},
    path::PathBuf,
    process::{Command, Stdio},
    sync::atomic::{AtomicUsize, Ordering},
};
use windows::{
    Win32::{
        Foundation::{
            CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_NOTIMPL, E_OUTOFMEMORY, E_POINTER,
            HMODULE, S_FALSE, S_OK,
        },
        System::{
            Com::{CoTaskMemAlloc, CoTaskMemFree, IBindCtx, IClassFactory, IClassFactory_Impl},
            LibraryLoader::{
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
                GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW,
                GetModuleHandleExW,
            },
        },
        UI::Shell::{
            ECF_DEFAULT, ECF_HASSUBCOMMANDS, ECS_ENABLED, IEnumExplorerCommand,
            IEnumExplorerCommand_Impl, IExplorerCommand, IExplorerCommand_Impl, IShellItemArray,
            SIGDN_FILESYSPATH,
        },
    },
    core::{GUID, HRESULT, Interface, PCWSTR, PWSTR, Ref, Result, implement},
};

const MENU_CLSID: GUID = GUID::from_u128(0x6D2A4B19_8E3C_4F5D_A0B1_2C3D4E5F6A7B);
const COPY_CLSID: GUID = GUID::from_u128(0x7E3B5C2A_9F4D_4A6E_B1C2_3D4E5F6A7B8C);
const PASTE_CLSID: GUID = GUID::from_u128(0x8F4C6D3B_A05E_4B7F_C2D3_4E5F6A7B8C9D);
const MENU_CANONICAL: GUID = GUID::from_u128(0xBC7F9A6E_D381_4EA2_F5A6_7B8C9D0E1F20);
const COPY_CANONICAL: GUID = GUID::from_u128(0x9A5D7E4C_B16F_4C80_D3E4_5F6A7B8C9D0E);
const PASTE_CANONICAL: GUID = GUID::from_u128(0xAB6E8F5D_C270_4D91_E4F5_6A7B8C9D0E1F);
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Copy)]
enum Mode {
    Menu,
    Copy,
    Paste,
}

#[implement(IExplorerCommand)]
struct QuickCopyCommand {
    mode: Mode,
}

impl IExplorerCommand_Impl for QuickCopyCommand_Impl {
    fn GetTitle(&self, _psiitemarray: Ref<IShellItemArray>) -> Result<PWSTR> {
        task_string(match self.mode {
            Mode::Menu => "QuickCopy",
            Mode::Copy => "Copy with QuickCopy",
            Mode::Paste => "Paste with QuickCopy",
        })
    }

    fn GetIcon(&self, _psiitemarray: Ref<IShellItemArray>) -> Result<PWSTR> {
        match exe_path() {
            Some(path) => task_string(&format!("{},0", path.display())),
            None => Err(E_NOTIMPL.into()),
        }
    }

    fn GetToolTip(&self, _psiitemarray: Ref<IShellItemArray>) -> Result<PWSTR> {
        Err(E_NOTIMPL.into())
    }

    fn GetCanonicalName(&self) -> Result<GUID> {
        Ok(match self.mode {
            Mode::Menu => MENU_CANONICAL,
            Mode::Copy => COPY_CANONICAL,
            Mode::Paste => PASTE_CANONICAL,
        })
    }

    fn GetState(
        &self,
        _psiitemarray: Ref<IShellItemArray>,
        _foktobeslow: windows::core::BOOL,
    ) -> Result<u32> {
        Ok(ECS_ENABLED.0 as u32)
    }

    fn Invoke(&self, psiitemarray: Ref<IShellItemArray>, _pbc: Ref<IBindCtx>) -> Result<()> {
        if matches!(self.mode, Mode::Menu) {
            return Ok(());
        }
        let array = psiitemarray.ok()?;
        let mut paths = Vec::new();
        let count = unsafe { array.GetCount() }?;
        for index in 0..count {
            let Ok(item) = (unsafe { array.GetItemAt(index) }) else {
                continue;
            };
            let Ok(name) = (unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }) else {
                continue;
            };
            let text = unsafe { name.to_string() }.unwrap_or_default();
            unsafe {
                CoTaskMemFree(Some(name.0 as *const c_void));
            }
            if !text.is_empty() {
                paths.push(PathBuf::from(text));
            }
        }
        match self.mode {
            Mode::Menu => {}
            Mode::Copy => {
                if paths.is_empty() {
                    return Ok(());
                }
                let mut args: Vec<OsString> = vec![OsString::from("--copy")];
                args.extend(paths.into_iter().map(PathBuf::into_os_string));
                launch(&args);
            }
            Mode::Paste => {
                for path in paths {
                    launch(&[OsString::from("--paste"), path.into_os_string()]);
                }
            }
        }
        Ok(())
    }

    fn GetFlags(&self) -> Result<u32> {
        Ok(match self.mode {
            Mode::Menu => ECF_HASSUBCOMMANDS.0 as u32,
            Mode::Copy | Mode::Paste => ECF_DEFAULT.0 as u32,
        })
    }

    fn EnumSubCommands(&self) -> Result<IEnumExplorerCommand> {
        if !matches!(self.mode, Mode::Menu) {
            return Err(E_NOTIMPL.into());
        }
        let enumerator: IEnumExplorerCommand = CommandEnumerator {
            modes: vec![Mode::Copy, Mode::Paste],
            index: AtomicUsize::new(0),
        }
        .into();
        Ok(enumerator)
    }
}

#[implement(IEnumExplorerCommand)]
struct CommandEnumerator {
    modes: Vec<Mode>,
    index: AtomicUsize,
}

impl IEnumExplorerCommand_Impl for CommandEnumerator_Impl {
    fn Next(
        &self,
        celt: u32,
        puicommand: *mut Option<IExplorerCommand>,
        pceltfetched: *mut u32,
    ) -> HRESULT {
        if puicommand.is_null() {
            return E_POINTER;
        }
        let start = self.index.load(Ordering::Relaxed);
        let requested = celt as usize;
        let mut fetched = 0usize;
        while fetched < requested {
            let Some(mode) = self.modes.get(start + fetched).copied() else {
                break;
            };
            let command: IExplorerCommand = QuickCopyCommand { mode }.into();
            // SAFETY: the caller supplied room for `celt` interface pointers.
            unsafe {
                puicommand.add(fetched).write(Some(command));
            }
            fetched += 1;
        }
        self.index.store(start + fetched, Ordering::Relaxed);
        if !pceltfetched.is_null() {
            // SAFETY: the caller supplied an optional out-parameter.
            unsafe {
                *pceltfetched = fetched as u32;
            }
        }
        if fetched == requested { S_OK } else { S_FALSE }
    }

    fn Skip(&self, celt: u32) -> Result<()> {
        let start = self.index.load(Ordering::Relaxed);
        let remaining = self.modes.len().saturating_sub(start);
        let skipped = (celt as usize).min(remaining);
        self.index.store(start + skipped, Ordering::Relaxed);
        if skipped == celt as usize {
            Ok(())
        } else {
            Err(S_FALSE.into())
        }
    }

    fn Reset(&self) -> Result<()> {
        self.index.store(0, Ordering::Relaxed);
        Ok(())
    }

    fn Clone(&self) -> Result<IEnumExplorerCommand> {
        let enumerator: IEnumExplorerCommand = CommandEnumerator {
            modes: self.modes.clone(),
            index: AtomicUsize::new(self.index.load(Ordering::Relaxed)),
        }
        .into();
        Ok(enumerator)
    }
}

#[implement(IClassFactory)]
struct Factory {
    mode: Mode,
}

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(
        &self,
        punkouter: Ref<windows::core::IUnknown>,
        riid: *const GUID,
        ppvobject: *mut *mut c_void,
    ) -> Result<()> {
        if !punkouter.is_null() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let command: IExplorerCommand = QuickCopyCommand { mode: self.mode }.into();
        let unknown: windows::core::IUnknown = command.cast()?;
        let hr = unsafe { unknown.query(riid, ppvobject) };
        hr.ok()
    }

    fn LockServer(&self, _flock: windows::core::BOOL) -> Result<()> {
        Ok(())
    }
}

/// COM entry point used by the packaged surrogate server.
///
/// # Safety
/// `rclsid`, `riid` and `ppv` must be valid pointers supplied by COM. On
/// success `*ppv` receives a referenced interface that the caller must release.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllGetClassObject(
    rclsid: *const GUID,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if rclsid.is_null() || riid.is_null() || ppv.is_null() {
        return E_POINTER;
    }
    // SAFETY: the caller supplies valid COM pointers; null was checked above.
    unsafe {
        *ppv = std::ptr::null_mut();
    }
    let clsid = unsafe { &*rclsid };
    let mode = if *clsid == MENU_CLSID {
        Mode::Menu
    } else if *clsid == COPY_CLSID {
        Mode::Copy
    } else if *clsid == PASTE_CLSID {
        Mode::Paste
    } else {
        return CLASS_E_CLASSNOTAVAILABLE;
    };
    let factory: IClassFactory = Factory { mode }.into();
    let unknown: windows::core::IUnknown = match factory.cast() {
        Ok(unknown) => unknown,
        Err(error) => return error.code(),
    };
    unsafe { unknown.query(riid, ppv) }
}

#[unsafe(no_mangle)]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    S_FALSE
}

fn task_string(text: &str) -> Result<PWSTR> {
    let units: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = units.len() * 2;
    let ptr = unsafe { CoTaskMemAlloc(bytes) } as *mut u16;
    if ptr.is_null() {
        return Err(E_OUTOFMEMORY.into());
    }
    unsafe {
        std::ptr::copy_nonoverlapping(units.as_ptr(), ptr, units.len());
    }
    Ok(PWSTR(ptr))
}

fn dll_anchor() {}

fn exe_path() -> Option<PathBuf> {
    let mut module = HMODULE::default();
    unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(dll_anchor as *const () as *const u16),
            &mut module,
        )
    }
    .ok()?;
    let mut buffer = vec![0u16; 32768];
    let len = unsafe { GetModuleFileNameW(Some(module), &mut buffer) } as usize;
    if len == 0 || len >= buffer.len() {
        return None;
    }
    let dll = PathBuf::from(OsString::from_wide(&buffer[..len]));
    dll.parent()
        .map(|parent| parent.join("quickcopy-desktop.exe"))
}

fn launch(args: &[OsString]) {
    let Some(exe) = exe_path() else {
        return;
    };
    let mut command = Command::new(exe);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);
    let _ = command.spawn();
}
