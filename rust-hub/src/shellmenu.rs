use std::path::Path;

use anyhow::{Context, Result};
use serde_json::{Value, json};
use winreg::{
    RegKey,
    enums::{HKEY_CURRENT_USER, KEY_READ, KEY_WRITE},
};

const LOCATIONS: [&str; 4] = ["*", "Directory", "Directory\\Background", "Drive"];
const GROUP: &str = "ThodHUB";
const GROUP_MARKER: &str = "ThodHubGroup";
const OWNER_MARKERS: [&str; 4] = [
    "ThodOwner",
    "ThodTreeOwner",
    "ThodZIP.Owner",
    "ThodHubOwner",
];

/// Rebuilds the single "ThodHUB" cascade in the Explorer context menu and
/// removes legacy flat entries left by older hub programs.
pub fn repair(apps_root: &Path) -> Result<Value> {
    let user = RegKey::predef(HKEY_CURRENT_USER);
    let exe = crate::util::process_path();
    let mut removed = 0_usize;
    let mut groups = 0_usize;
    for location in LOCATIONS {
        let shell_path = format!(r"Software\Classes\{location}\shell");
        let Ok(shell) = user.open_subkey_with_flags(&shell_path, KEY_READ | KEY_WRITE) else {
            continue;
        };
        let group_path = format!(r"{shell_path}\{GROUP}");
        let has_children = user
            .open_subkey(format!(r"{group_path}\shell"))
            .map(|group| group.enum_keys().flatten().next().is_some())
            .unwrap_or(false);
        if has_children {
            if ensure_group(&user, &group_path, &exe)? {
                groups += 1;
            }
        } else {
            remove_empty_group(&user, &group_path)?;
        }
        let names: Vec<String> = shell.enum_keys().flatten().collect();
        for name in names {
            if name.eq_ignore_ascii_case(GROUP) {
                continue;
            }
            if is_legacy(&shell, &name, apps_root) {
                if user.delete_subkey_all(format!(r"{shell_path}\{name}")).is_ok() {
                    removed += 1;
                }
            }
        }
        removed += dedupe_group(&user, &format!(r"{shell_path}\{GROUP}\shell"))?;
    }
    if removed != 0 {
        notify();
    }
    Ok(json!({"removed": removed, "groups": groups}))
}

/// True when the shared cascade already contains at least one command that
/// belongs to the installed program `id`.
pub fn app_enabled(apps_root: &Path, id: &str) -> bool {
    let user = RegKey::predef(HKEY_CURRENT_USER);
    let launch = format!("--launch {id}");
    for location in LOCATIONS {
        let path = format!(r"Software\Classes\{location}\shell\{GROUP}\shell");
        let Ok(shell) = user.open_subkey(&path) else {
            continue;
        };
        for name in shell.enum_keys().flatten() {
            let Ok(command) = shell
                .open_subkey(&name)
                .and_then(|key| key.open_subkey("command"))
                .and_then(|key| key.get_value::<String, _>(""))
            else {
                continue;
            };
            if command.to_ascii_lowercase().contains(&launch) {
                return true;
            }
            if let Some(executable) = command_executable(&command) {
                let executable = Path::new(&executable);
                let Ok(relative) = executable.strip_prefix(apps_root) else {
                    continue;
                };
                if relative
                    .components()
                    .next()
                    .is_some_and(|part| part.as_os_str().to_string_lossy().eq_ignore_ascii_case(id))
                {
                    return true;
                }
            }
        }
    }
    false
}

fn ensure_group(user: &RegKey, path: &str, exe: &str) -> Result<bool> {
    let existing = user.open_subkey_with_flags(path, KEY_READ | KEY_WRITE).ok();
    if let Some(key) = &existing {
        let ours = key.get_value::<u32, _>(GROUP_MARKER).ok() == Some(1);
        let verb = key.open_subkey("command").is_ok();
        if !ours && verb {
            // A real command named ThodHUB belongs to the user; leave it alone.
            return Ok(false);
        }
    }
    let (key, _) = user
        .create_subkey(path)
        .with_context(|| format!("Не удалось создать раздел меню {path}"))?;
    key.set_value(GROUP_MARKER, &1_u32)?;
    key.set_value("MUIVerb", &GROUP)?;
    key.set_value("SubCommands", &"")?;
    key.set_value("Icon", &format!("\"{exe}\",0"))?;
    Ok(true)
}

fn is_legacy(shell: &RegKey, name: &str, apps_root: &Path) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("thodhub.") {
        return true;
    }
    let Ok(key) = shell.open_subkey(name) else {
        return false;
    };
    if owned_by_hub(&key) {
        return true;
    }
    let Some(command) = key
        .open_subkey("command")
        .ok()
        .and_then(|command| command.get_value::<String, _>("").ok())
    else {
        return false;
    };
    let Some(executable) = command_executable(&command) else {
        return false;
    };
    let executable = Path::new(&executable);
    if executable.starts_with(apps_root) {
        return true;
    }
    // A stale entry of a hub program whose files were removed long ago.
    !executable.exists()
        && matches!(
            lower.as_str(),
            "copyall"
                | "thodtree"
                | "forcedelete"
                | "forcedeletehelper"
                | "thodzip"
                | "thodzip.newzip"
                | "thodshot"
                | "thodview"
        )
}

fn owned_by_hub(key: &RegKey) -> bool {
    for marker in OWNER_MARKERS {
        if let Ok(value) = key.get_value::<String, _>(marker)
            && (value.starts_with("ThodHUB.") || value == "ThodProd.ThodTree")
        {
            return true;
        }
    }
    key.get_value::<u32, _>("ThodZIP.Owner").ok() == Some(1)
}

fn remove_empty_group(user: &RegKey, path: &str) -> Result<()> {
    let Ok(key) = user.open_subkey_with_flags(path, KEY_READ | KEY_WRITE) else {
        return Ok(());
    };
    let ours = key.get_value::<u32, _>(GROUP_MARKER).ok() == Some(1);
    let empty = key
        .open_subkey("shell")
        .map(|shell| shell.enum_keys().flatten().next().is_none())
        .unwrap_or(true);
    if ours && empty {
        drop(key);
        let _ = user.delete_subkey_all(path);
    }
    Ok(())
}

/// Removes repeated children with the same visible title, keeping the first one.
fn dedupe_group(user: &RegKey, path: &str) -> Result<usize> {
    let Ok(group) = user.open_subkey_with_flags(path, KEY_READ | KEY_WRITE) else {
        return Ok(0);
    };
    let mut seen: Vec<String> = Vec::new();
    let mut removed = 0_usize;
    let names: Vec<String> = group.enum_keys().flatten().collect();
    for name in names {
        let Ok(child) = group.open_subkey(&name) else {
            continue;
        };
        let Ok(title) = child.get_value::<String, _>("") else {
            continue;
        };
        if title.trim().is_empty() {
            continue;
        }
        let title = title.trim().to_lowercase();
        if seen.contains(&title) {
            if user.delete_subkey_all(format!(r"{path}\{name}")).is_ok() {
                removed += 1;
            }
        } else {
            seen.push(title);
        }
    }
    Ok(removed)
}

fn command_executable(command: &str) -> Option<String> {
    let command = command.trim();
    if let Some(rest) = command.strip_prefix('"') {
        return rest.find('"').map(|end| rest[..end].to_string());
    }
    let end = command.find(char::is_whitespace).unwrap_or(command.len());
    (!command[..end].is_empty()).then(|| command[..end].to_string())
}

#[link(name = "shell32")]
unsafe extern "system" {
    fn SHChangeNotify(
        event: i32,
        flags: u32,
        first: *const std::ffi::c_void,
        second: *const std::ffi::c_void,
    );
}

fn notify() {
    unsafe { SHChangeNotify(0x0800_0000, 0, std::ptr::null(), std::ptr::null()) };
}

#[cfg(test)]
mod tests {
    use super::command_executable;

    #[test]
    fn extracts_executable_from_registry_commands() {
        assert_eq!(
            command_executable(r#""C:\Program Files\Thod\app.exe" --menu "%1""#).as_deref(),
            Some(r"C:\Program Files\Thod\app.exe")
        );
        assert_eq!(
            command_executable("C:\\Thod\\app.exe --flag").as_deref(),
            Some("C:\\Thod\\app.exe")
        );
        assert_eq!(command_executable("  "), None);
    }
}
