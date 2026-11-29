use std::path::Path;

use anyhow::{Context, Result};
use serde_json::{Value, json};
use winreg::{
    RegKey,
    enums::{HKEY_CURRENT_USER, KEY_READ, KEY_WRITE},
};

const LOCATIONS: [&str; 4] = ["*", "Directory", "Directory\\Background", "Drive"];
/// Old builds put every command into one `ThodHUB` cascade. New builds put the
/// commands directly into the main menu, grouped by this key prefix.
const PREFIX: &str = "ThodHUB.";
const LEGACY_GROUP: &str = "ThodHUB";
const GROUP_MARKER: &str = "ThodHubGroup";
// ECF_SEPARATORBEFORE / ECF_SEPARATORAFTER from shlobj_core.h.
const SEPARATOR_BEFORE: u32 = 0x20;
const SEPARATOR_AFTER: u32 = 0x40;
const OWNER_MARKERS: [&str; 4] = [
    "ThodOwner",
    "ThodTreeOwner",
    "ThodZIP.Owner",
    "ThodHubOwner",
];

/// Puts hub program commands into the main Explorer menu between two
/// separators, migrates the old `ThodHUB` cascade and removes stale entries.
pub fn repair(apps_root: &Path) -> Result<Value> {
    let user = RegKey::predef(HKEY_CURRENT_USER);
    let mut removed = 0_usize;
    let mut groups = 0_usize;
    for location in LOCATIONS {
        let shell_path = format!(r"Software\Classes\{location}\shell");
        let Ok(shell) = user.open_subkey_with_flags(&shell_path, KEY_READ | KEY_WRITE) else {
            continue;
        };

        removed += migrate_cascade(&user, &shell_path)?;

        let names: Vec<String> = shell.enum_keys().flatten().collect();
        for name in names {
            if is_group_verb(&shell, &name) {
                continue;
            }
            if is_legacy(&shell, &name, apps_root) {
                if promote_flat(&user, &shell_path, &name)?
                    || user
                        .delete_subkey_all(format!(r"{shell_path}\{name}"))
                        .is_ok()
                {
                    removed += 1;
                }
            }
        }

        let mut verbs = Vec::new();
        for name in shell.enum_keys().flatten() {
            if !is_group_verb(&shell, &name) {
                continue;
            }
            let path = format!(r"{shell_path}\{name}");
            if let Ok(key) = user.open_subkey_with_flags(&path, KEY_READ | KEY_WRITE) {
                if key.get_value::<u32, _>(GROUP_MARKER).ok() != Some(1) {
                    let _ = key.set_value(GROUP_MARKER, &1_u32);
                }
                verbs.push(name);
            }
        }
        verbs.sort_by_key(|name| name.to_ascii_lowercase());

        let mut seen: Vec<String> = Vec::new();
        let mut kept: Vec<String> = Vec::new();
        for name in verbs {
            let path = format!(r"{shell_path}\{name}");
            let Ok(key) = user.open_subkey(&path) else {
                continue;
            };
            let title = key
                .get_value::<String, _>("")
                .unwrap_or_default()
                .trim()
                .to_lowercase();
            if !title.is_empty() && seen.contains(&title) {
                drop(key);
                if user.delete_subkey_all(&path).is_ok() {
                    removed += 1;
                }
            } else {
                if !title.is_empty() {
                    seen.push(title);
                }
                kept.push(name);
            }
        }
        if !kept.is_empty() {
            groups += 1;
        }
        set_separators(&user, &shell_path, &kept)?;
    }
    notify();
    Ok(json!({"removed": removed, "groups": groups}))
}

/// True when the main menu already contains at least one command that belongs
/// to the installed program `id`.
pub fn app_enabled(apps_root: &Path, id: &str) -> bool {
    let user = RegKey::predef(HKEY_CURRENT_USER);
    for location in LOCATIONS {
        let shell_path = format!(r"Software\Classes\{location}\shell");
        let Ok(shell) = user.open_subkey(&shell_path) else {
            continue;
        };
        for name in shell.enum_keys().flatten() {
            if is_group_verb(&shell, &name) && command_matches(&shell, &name, apps_root, id) {
                return true;
            }
        }
        // Entries that have not been migrated yet.
        let old = format!(r"{shell_path}\{LEGACY_GROUP}\shell");
        if let Ok(children) = user.open_subkey(&old) {
            for name in children.enum_keys().flatten() {
                if command_matches(&children, &name, apps_root, id) {
                    return true;
                }
            }
        }
    }
    false
}

fn command_matches(shell: &RegKey, name: &str, apps_root: &Path, id: &str) -> bool {
    let launch = format!("--launch {id}");
    let Ok(command) = shell
        .open_subkey(name)
        .and_then(|key| key.open_subkey("command"))
        .and_then(|key| key.get_value::<String, _>(""))
    else {
        return false;
    };
    if command.to_ascii_lowercase().contains(&launch) {
        return true;
    }
    let Some(executable) = command_executable(&command) else {
        return false;
    };
    let executable = Path::new(&executable);
    let Ok(relative) = executable.strip_prefix(apps_root) else {
        return false;
    };
    relative
        .components()
        .next()
        .is_some_and(|part| part.as_os_str().to_string_lossy().eq_ignore_ascii_case(id))
}

/// Moves commands out of the old cascade into the main menu.
fn migrate_cascade(user: &RegKey, shell_path: &str) -> Result<usize> {
    let cascade_path = format!(r"{shell_path}\{LEGACY_GROUP}");
    let Ok(cascade) = user.open_subkey_with_flags(&cascade_path, KEY_READ | KEY_WRITE) else {
        return Ok(0);
    };
    if cascade.get_value::<u32, _>(GROUP_MARKER).ok() != Some(1) {
        return Ok(0);
    }
    let mut moved = 0_usize;
    if let Ok(children) = cascade.open_subkey_with_flags("shell", KEY_READ | KEY_WRITE) {
        let names: Vec<String> = children.enum_keys().flatten().collect();
        for name in names {
            let Ok(source) = children.open_subkey(&name) else {
                continue;
            };
            let target_name = if name.to_ascii_lowercase().starts_with(&PREFIX.to_ascii_lowercase())
            {
                name.clone()
            } else {
                format!("{PREFIX}{name}")
            };
            let target_path = format!(r"{shell_path}\{target_name}");
            if user.open_subkey(&target_path).is_err() {
                let (target, _) = user
                    .create_subkey(&target_path)
                    .with_context(|| format!("Не удалось создать пункт меню {target_path}"))?;
                copy_tree(&source, &target)?;
                let _ = target.set_value(GROUP_MARKER, &1_u32);
            }
            drop(source);
            let _ = children.delete_subkey_all(&name);
            moved += 1;
        }
    }
    drop(cascade);
    let _ = user.delete_subkey_all(&cascade_path);
    Ok(moved)
}

/// Renames a flat command left by an older build to the grouped name, so an
/// update of the hub alone does not remove a command of a not-yet-updated app.
/// Returns false when the key is not ours and must be deleted instead.
fn promote_flat(user: &RegKey, shell_path: &str, name: &str) -> Result<bool> {
    let path = format!(r"{shell_path}\{name}");
    let Ok(source) = user.open_subkey(&path) else {
        return Ok(false);
    };
    if !owned_by_hub(&source) {
        return Ok(false);
    }
    let alive = source
        .open_subkey("command")
        .ok()
        .and_then(|command| command.get_value::<String, _>("").ok())
        .and_then(|command| command_executable(&command))
        .is_some_and(|executable| Path::new(&executable).exists());
    if alive && !name.to_ascii_lowercase().starts_with(&PREFIX.to_ascii_lowercase()) {
        let target_path = format!(r"{shell_path}\{PREFIX}{name}");
        if user.open_subkey(&target_path).is_err() {
            let (target, _) = user
                .create_subkey(&target_path)
                .with_context(|| format!("Не удалось перенести пункт меню {target_path}"))?;
            copy_tree(&source, &target)?;
            let _ = target.set_value(GROUP_MARKER, &1_u32);
        }
    }
    drop(source);
    let _ = user.delete_subkey_all(&path);
    Ok(true)
}

fn copy_tree(source: &RegKey, target: &RegKey) -> Result<()> {
    for name in source.enum_values().flatten().map(|(name, _)| name) {
        if let Ok(value) = source.get_raw_value(&name) {
            target.set_raw_value(&name, &value)?;
        }
    }
    for name in source.enum_keys().flatten() {
        let source_child = source.open_subkey(&name)?;
        let (target_child, _) = target.create_subkey(&name)?;
        copy_tree(&source_child, &target_child)?;
    }
    Ok(())
}

fn set_separators(user: &RegKey, shell_path: &str, names: &[String]) -> Result<()> {
    for (index, name) in names.iter().enumerate() {
        let path = format!(r"{shell_path}\{name}");
        let Ok(key) = user.open_subkey_with_flags(&path, KEY_READ | KEY_WRITE) else {
            continue;
        };
        let current = key.get_value::<u32, _>("CommandFlags").unwrap_or(0);
        let mut next = current & !(SEPARATOR_BEFORE | SEPARATOR_AFTER);
        if index == 0 {
            next |= SEPARATOR_BEFORE;
        }
        if index + 1 == names.len() {
            next |= SEPARATOR_AFTER;
        }
        if next != current {
            key.set_value("CommandFlags", &next)?;
        }
    }
    Ok(())
}

fn is_group_verb(shell: &RegKey, name: &str) -> bool {
    let Ok(key) = shell.open_subkey(name) else {
        return false;
    };
    if key.get_value::<u32, _>(GROUP_MARKER).ok() == Some(1) {
        return true;
    }
    name.to_ascii_lowercase()
        .starts_with(&PREFIX.to_ascii_lowercase())
        && owned_by_hub(&key)
}

fn is_legacy(shell: &RegKey, name: &str, apps_root: &Path) -> bool {
    if name.eq_ignore_ascii_case(LEGACY_GROUP) {
        return false;
    }
    let lower = name.to_ascii_lowercase();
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
