//! Reading and saving limine.conf as root, since it usually lives on a
//! root-owned (and sometimes root-only) /boot.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const BACKUP_SUFFIX: &str = ".limine-config.bak";

pub fn backup_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(BACKUP_SUFFIX);
    path.with_file_name(name)
}

/// Prints the path of the first argument that is a file, then its contents.
/// Exits with 3 if none of them is.
const READ_SCRIPT: &str =
    r#"for p; do if [ -f "$p" ]; then printf '%s\n' "$p" && exec cat -- "$p"; fi; done; exit 3"#;

/// Read the first of `paths` that exists, as root through pkexec. Blocks
/// while the password prompt is open. `Ok(None)` means none of them exist.
pub fn read_as_root(paths: &[PathBuf]) -> Result<Option<(PathBuf, String)>, String> {
    read_first(Command::new("pkexec").arg("/bin/sh"), paths)
}

fn read_first(shell: &mut Command, paths: &[PathBuf]) -> Result<Option<(PathBuf, String)>, String> {
    // Root's working directory differs, so relative paths must be resolved here.
    let paths = paths.iter().map(std::path::absolute).collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?;
    let out = shell.args(["-c", READ_SCRIPT, "sh"]).args(&paths).output().map_err(|e| format!("pkexec: {e}"))?;
    match out.status.code() {
        Some(0) => {
            let text = String::from_utf8(out.stdout).map_err(|_| "The file is not valid UTF-8.".to_string())?;
            let (path, text) = text.split_once('\n').ok_or("Unexpected output from pkexec.")?;
            Ok(Some((PathBuf::from(path), text.to_string())))
        }
        Some(3) => Ok(None),
        code => Err(pkexec_error(code, &out.stderr)),
    }
}

fn pkexec_error(code: Option<i32>, stderr: &[u8]) -> String {
    let stderr = String::from_utf8_lossy(stderr).trim().to_string();
    match code {
        Some(126) => "Authorization was cancelled.".into(),
        _ if stderr.is_empty() => format!("pkexec exited with {code:?}"),
        _ => stderr,
    }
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
        code => Err(pkexec_error(code, &out.stderr)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_first_existing_file_exactly() {
        let dir = std::env::temp_dir().join(format!("limine-config-read-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let conf = dir.join("it's a $limine.conf");
        let text = "\ntimeout: 5\n\n/Arch\n    protocol: efi\n\n";
        std::fs::write(&conf, text).unwrap();
        let missing = dir.join("missing.conf");

        let read = |paths: &[PathBuf]| read_first(&mut Command::new("/bin/sh"), paths);
        assert_eq!(read(&[missing.clone(), conf.clone()]), Ok(Some((conf, text.to_string()))));
        assert_eq!(read(&[missing]), Ok(None));
        std::fs::remove_dir_all(&dir).unwrap();
    }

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
