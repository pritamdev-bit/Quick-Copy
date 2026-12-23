use std::{io, ptr};
use windows_sys::Win32::{
    Foundation::ERROR_SUCCESS,
    System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ, REG_VALUE_TYPE,
        RegCloseKey, RegCreateKeyExW, RegSetValueExW,
    },
};

const COPY_VERBS: [&str; 2] = [
    r"Software\Classes\*\shell\QuickCopyCopy",
    r"Software\Classes\Directory\shell\QuickCopyCopy",
];
const PASTE_ITEM_VERB: &str = r"Software\Classes\Directory\shell\QuickCopyPaste";
const PASTE_BACKGROUND_VERB: &str = r"Software\Classes\Directory\Background\shell\QuickCopyPaste";
const AUTOSTART_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const AUTOSTART_VALUE: &str = "QuickCopy";

pub const COPY_LABEL: &str = "Copy with QuickCopy";
pub const PASTE_LABEL: &str = "Paste with QuickCopy";

pub struct VerbCommands {
    pub copy: String,
    pub paste_item: String,
    pub paste_background: String,
}

/// Registry command lines. Explorer expands `%1` to one selected item and, for
/// a multi-selection with MultiSelectModel=Player, launches the verb once per
/// item. `%*` is not expanded for unpackaged static verbs on Windows 11, so the
/// app collects the per-item invocations itself. `%1`/`%V` are quoted to keep
/// spaces together.
pub fn verb_commands(executable: &str) -> VerbCommands {
    VerbCommands {
        copy: format!("\"{executable}\" --copy \"%1\""),
        paste_item: format!("\"{executable}\" --paste \"%1\""),
        paste_background: format!("\"{executable}\" --paste \"%V\""),
    }
}

/// Command stored in the per-user Run key so the hidden helper starts at
/// sign-in. No arguments means a hidden launch.
pub fn autostart_command(executable: &str) -> String {
    format!("\"{executable}\"")
}

fn current_executable() -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|err| format!("executable path: {err}"))?;
    let raw = exe.to_string_lossy();
    Ok(raw.strip_prefix(r"\\?\").unwrap_or(&raw).to_owned())
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn reg_error(action: &str, status: u32) -> String {
    format!("{action}: {}", io::Error::from_raw_os_error(status as i32))
}

struct Key(HKEY);

impl Key {
    fn create(subkey: &str) -> Result<Self, String> {
        let path = wide(subkey);
        let mut key: HKEY = ptr::null_mut();
        // SAFETY: path is NUL-terminated; the output handle is closed by Drop.
        let status = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                path.as_ptr(),
                0,
                ptr::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                ptr::null(),
                &mut key,
                ptr::null_mut(),
            )
        };
        if status != ERROR_SUCCESS {
            return Err(reg_error("could not open registry key", status));
        }
        Ok(Self(key))
    }

    fn set(&self, name: Option<&str>, value: &str) -> Result<(), String> {
        let name = name.map(wide);
        let data = wide(value);
        let name_ptr = name.as_ref().map_or(ptr::null(), |name| name.as_ptr());
        // SAFETY: both pointers are valid for the duration of the call. REG_SZ
        // data includes its terminating NUL and is sized in bytes.
        let status = unsafe {
            RegSetValueExW(
                self.0,
                name_ptr,
                0,
                REG_SZ as REG_VALUE_TYPE,
                data.as_ptr().cast::<u8>(),
                (data.len() * size_of::<u16>()) as u32,
            )
        };
        if status != ERROR_SUCCESS {
            return Err(reg_error("could not write registry value", status));
        }
        Ok(())
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: this owns the handle returned by RegCreateKeyExW.
        unsafe {
            RegCloseKey(self.0);
        }
    }
}

fn write_verb(
    subkey: &str,
    label: &str,
    icon: &str,
    command: &str,
    multi_select: bool,
) -> Result<(), String> {
    let key = Key::create(subkey)?;
    key.set(None, label)?;
    key.set(Some("MUIVerb"), label)?;
    key.set(Some("Icon"), icon)?;
    if multi_select {
        key.set(Some("MultiSelectModel"), "Player")?;
    }
    drop(key);
    let command_key = Key::create(&format!(r"{subkey}\command"))?;
    command_key.set(None, command)?;
    Ok(())
}

/// Re-create the per-user Explorer verbs on every launch so the executable
/// path and labels stay current. Old verbs are overwritten, never duplicated.
pub fn register_context_menu() -> Result<(), String> {
    let executable = current_executable()?;
    let commands = verb_commands(&executable);
    let icon = format!("\"{executable}\",0");
    for key in COPY_VERBS {
        write_verb(key, COPY_LABEL, &icon, &commands.copy, true)?;
    }
    write_verb(
        PASTE_ITEM_VERB,
        PASTE_LABEL,
        &icon,
        &commands.paste_item,
        false,
    )?;
    write_verb(
        PASTE_BACKGROUND_VERB,
        PASTE_LABEL,
        &icon,
        &commands.paste_background,
        false,
    )?;
    Ok(())
}

/// Register the hidden helper to start at sign-in for the current user. The
/// value is rewritten on every launch so moving the executable keeps it valid.
pub fn register_autostart() -> Result<(), String> {
    let executable = current_executable()?;
    let command = autostart_command(&executable);
    let key = Key::create(AUTOSTART_KEY)?;
    key.set(Some(AUTOSTART_VALUE), &command)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_quote_each_selected_item_and_folder() {
        let commands = verb_commands(r"C:\Program Files\QuickCopy\quickcopy-desktop.exe");
        assert_eq!(
            commands.copy,
            r#""C:\Program Files\QuickCopy\quickcopy-desktop.exe" --copy "%1""#
        );
        assert_eq!(
            commands.paste_item,
            r#""C:\Program Files\QuickCopy\quickcopy-desktop.exe" --paste "%1""#
        );
        assert_eq!(
            commands.paste_background,
            r#""C:\Program Files\QuickCopy\quickcopy-desktop.exe" --paste "%V""#
        );
    }

    #[test]
    fn registry_paths_cover_files_folders_and_background() {
        assert!(
            COPY_VERBS
                .iter()
                .any(|key| key.starts_with(r"Software\Classes\*\"))
        );
        assert!(
            COPY_VERBS
                .iter()
                .any(|key| key.starts_with(r"Software\Classes\Directory\"))
        );
        assert!(PASTE_ITEM_VERB.starts_with(r"Software\Classes\Directory\shell\"));
        assert!(PASTE_BACKGROUND_VERB.contains(r"\Directory\Background\shell\"));
        assert_eq!(
            AUTOSTART_KEY,
            r"Software\Microsoft\Windows\CurrentVersion\Run"
        );
        assert_eq!(AUTOSTART_VALUE, "QuickCopy");
    }

    #[test]
    fn autostart_command_quotes_the_executable() {
        assert_eq!(
            autostart_command(r"C:\Program Files\QuickCopy\quickcopy-desktop.exe"),
            r#""C:\Program Files\QuickCopy\quickcopy-desktop.exe""#
        );
    }
}
