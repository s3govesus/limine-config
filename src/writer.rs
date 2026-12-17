//! Saving limine.conf, which usually lives on a root-owned /boot.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const BACKUP_SUFFIX: &str = ".limine-config.bak";

pub fn backup_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(BACKUP_SUFFIX);
    path.with_file_name(name)
}

/// Write `text` to `path`, keeping a backup of the previous file.
///
/// Writes directly if allowed, otherwise escalates with pkexec (which
/// shows the desktop's polkit password prompt). Returns the backup path.
pub fn save(path: &Path, text: &str) -> Result<PathBuf, String> {
    let backup = backup_path(path);

    match std::fs::copy(path, &backup).and_then(|_| std::fs::write(path, text)) {
        Ok(()) => return Ok(backup),
        Err(e) if e.kind() == ErrorKind::PermissionDenied => {}
        Err(e) => return Err(e.to_string()),
    }

    // Stage the new contents somewhere private, then copy into place as root.
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let tmp = dir.join(format!("limine-config-{}.conf", std::process::id()));
    std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;

    // One pkexec call (one password prompt) for backup + install.
    let result = Command::new("pkexec")
        .args(["/bin/sh", "-c", r#"cp -p -- "$1" "$2" && install -m 0644 -- "$3" "$1""#, "sh"])
        .arg(path)
        .arg(&backup)
        .arg(&tmp)
        .output();
    let _ = std::fs::remove_file(&tmp);

    let out = result.map_err(|e| format!("pkexec: {e}"))?;
    match out.status.code() {
        Some(0) => Ok(backup),
        Some(126) => Err("Authorization was cancelled.".into()),
        code => {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            Err(if stderr.is_empty() { format!("pkexec exited with {code:?}") } else { stderr })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_directly_with_backup() {
        let dir = std::env::temp_dir().join(format!("limine-config-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let conf = dir.join("limine.conf");
        std::fs::write(&conf, "timeout: 5\n").unwrap();

        let backup = save(&conf, "timeout: 10\n").unwrap();
        assert_eq!(backup, dir.join("limine.conf.limine-config.bak"));
        assert_eq!(std::fs::read_to_string(&conf).unwrap(), "timeout: 10\n");
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), "timeout: 5\n");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
