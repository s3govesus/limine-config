//! Recovery boot entries derived from an existing Linux entry.
//!
//! * Rescue mode: systemd's single-user `rescue.target` (asks for the root
//!   password, mounts filesystems, no network or display manager).
//! * Emergency shell: `emergency.target`, a root shell with only `/`
//!   mounted read-only. For when rescue mode itself fails.
//! * Root shell without systemd: `init=/bin/sh`, the last resort when
//!   systemd will not start at all.
//! * Fallback initramfs: same kernel with mkinitcpio's `-fallback` image,
//!   which skips autodetect and includes every module. Rescues a boot
//!   broken by a missing driver.
//! * Memory test: Memtest86+ (EFI), if installed on the boot partition.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::config::{Entry, LimineConfig, Line, Opt};

pub const SUBMENU_NAME: &str = "Recovery";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Rescue,
    Emergency,
    InitShell,
    Fallback,
}

impl Kind {
    pub const ALL: [Kind; 4] = [Kind::Rescue, Kind::Emergency, Kind::InitShell, Kind::Fallback];

    pub fn title(self) -> &'static str {
        match self {
            Kind::Rescue => "Rescue mode",
            Kind::Emergency => "Emergency shell",
            Kind::InitShell => "Root shell without systemd",
            Kind::Fallback => "Fallback initramfs",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Kind::Rescue => "Single-user mode: asks for the root password, mounts your filesystems, starts nothing else",
            Kind::Emergency => "A root shell with only / mounted read-only, for when rescue mode fails",
            Kind::InitShell => "Starts /bin/sh instead of systemd. Last resort when systemd won't start",
            Kind::Fallback => "Boots with the initramfs that includes every driver, for when a missing module breaks boot",
        }
    }

    /// Selected by default in the dialog.
    pub fn default_on(self) -> bool {
        matches!(self, Kind::Rescue | Kind::Emergency | Kind::Fallback)
    }

    fn suffix(self) -> &'static str {
        match self {
            Kind::Rescue => "rescue mode",
            Kind::Emergency => "emergency shell",
            Kind::InitShell => "root shell",
            Kind::Fallback => "fallback initramfs",
        }
    }

    fn extra_arg(self) -> Option<&'static str> {
        match self {
            Kind::Rescue => Some("systemd.unit=rescue.target"),
            Kind::Emergency => Some("systemd.unit=emergency.target"),
            Kind::InitShell => Some("init=/bin/sh"),
            Kind::Fallback => None,
        }
    }
}

fn is_key(key: &str, names: &[&str]) -> bool {
    names.iter().any(|n| key.eq_ignore_ascii_case(n))
}

// Options and their aliases, from Limine's CONFIG.md.
const CMDLINE_KEYS: &[&str] = &["cmdline", "kernel_cmdline"];
const PATH_KEYS: &[&str] = &["path", "image_path", "kernel_path"];

fn get_any<'a>(e: &'a Entry, names: &[&str]) -> Option<&'a str> {
    e.options().map(|(_, o)| o).find(|o| is_key(&o.key, names)).map(|o| o.value.trim())
}

/// Whether an entry chainloads a unified kernel image (kernel, initramfs and
/// command line in one .efi file): it lives in EFI/Linux, where the Boot
/// Loader Specification puts them, or is given a `root=` argument.
pub fn is_uki(e: &Entry) -> bool {
    let chainloads = e.get("protocol").is_some_and(|p| is_key(p.trim(), &["efi", "uefi", "efi_chainload"]));
    let in_linux_dir = get_any(e, PATH_KEYS).is_some_and(|p| {
        let p = p.to_lowercase();
        p.contains(":/efi/linux/") && p.ends_with(".efi")
    });
    let has_root = get_any(e, CMDLINE_KEYS).is_some_and(|c| c.split_whitespace().any(|a| a.starts_with("root=")));
    chainloads && (in_linux_dir || has_root)
}

/// Indices of entries that boot a Linux kernel.
pub fn linux_entries(cfg: &LimineConfig) -> Vec<usize> {
    (0..cfg.entries.len())
        .filter(|&i| {
            let e = &cfg.entries[i];
            e.get("protocol").is_some_and(|p| p.trim().eq_ignore_ascii_case("linux")) || is_uki(e)
        })
        .collect()
}

/// Whether the firmware booted with Secure Boot on.
pub fn secure_boot_enabled() -> bool {
    // 4 bytes of attributes, then the value.
    std::fs::read("/sys/firmware/efi/efivars/SecureBoot-8be4df61-93ca-11d2-aa0d-00e098032b8c")
        .is_ok_and(|d| d.get(4) == Some(&1))
}

/// The kernel command line for a recovery boot: drop quiet/splash (you
/// want to see what's happening) and any existing target or init, then
/// add the recovery argument.
pub fn recovery_cmdline(cmdline: &str, kind: Kind) -> String {
    let mut args: Vec<&str> = cmdline
        .split_whitespace()
        .filter(|a| {
            !matches!(*a, "quiet" | "splash")
                && !a.starts_with("systemd.unit=")
                && !a.starts_with("init=")
                && !a.starts_with("rd.systemd.unit=")
        })
        .collect();
    if let Some(extra) = kind.extra_arg() {
        args.push(extra);
    }
    args.join(" ")
}

/// For a module path like `boot():/initramfs-linux.img`, the matching
/// fallback image `boot():/initramfs-linux-fallback.img`.
pub fn fallback_module(module: &str) -> Option<String> {
    let stem = module.strip_suffix(".img")?;
    let name = stem.rsplit(['/', ':']).next()?;
    (name.starts_with("initramfs-") && !stem.ends_with("-fallback")).then(|| format!("{stem}-fallback.img"))
}

/// The same for a unified kernel image: `arch-linux-fallback.efi`.
fn fallback_uki(path: &str) -> Option<String> {
    let stem = path.strip_suffix(".efi")?;
    (!stem.ends_with("-fallback")).then(|| format!("{stem}-fallback.efi"))
}

/// Where a `boot():/…` path lives on this machine, given the boot
/// partition's mountpoint. Other path kinds aren't resolved.
pub fn resolve_boot_path(boot_root: &Path, limine_path: &str) -> Option<PathBuf> {
    let file = limine_path.trim().strip_prefix("boot():")?;
    Some(boot_root.join(file.trim_start_matches('/')))
}

/// The mountpoint of the filesystem that holds the config (Limine's boot()).
pub fn boot_root(config_path: &Path) -> Option<PathBuf> {
    // findmnt fails on paths inside a root-only directory, so start from the
    // nearest parent we can see.
    let visible = config_path.ancestors().find(|p| std::fs::metadata(p).is_ok())?;
    let out = Command::new("findmnt").args(["-no", "TARGET", "-T"]).arg(visible).output().ok()?;
    let target = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !target.is_empty()).then(|| PathBuf::from(target))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Availability {
    Available,
    /// Can be added, but the file it needs couldn't be checked.
    Unverified(String),
    Unavailable(String),
}

/// Whether a recovery entry can be made from this base entry.
pub fn availability(base: &Entry, kind: Kind, boot_root: Option<&Path>, secure_boot: bool) -> Availability {
    use Availability::*;
    let uki = is_uki(base);
    if kind != Kind::Fallback {
        if uki && get_any(base, CMDLINE_KEYS).is_none_or(str::is_empty) {
            // Ours would replace the built-in one, losing root= and the rest.
            return Unavailable("This entry uses the command line built into its image. Add a cmdline to it first".into());
        }
        if uki && secure_boot {
            return Unavailable("With Secure Boot on, unified kernel images ignore changes to the command line".into());
        }
        return Available;
    }
    let fallback = if uki {
        get_any(base, PATH_KEYS).and_then(fallback_uki)
    } else {
        base.options()
            .map(|(_, o)| o)
            .filter(|o| o.key.eq_ignore_ascii_case("module_path"))
            .find_map(|o| fallback_module(&o.value))
    };
    let Some(fallback) = fallback else {
        return Unavailable("This entry has no mkinitcpio initramfs".into());
    };
    let Some(file) = boot_root.and_then(|root| resolve_boot_path(root, &fallback)) else {
        return Available; // can't check (not a boot() path): trust it
    };
    let name = file.file_name().unwrap_or_default().to_string_lossy().into_owned();
    match std::fs::metadata(&file) {
        Ok(m) if m.is_file() => Available,
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            Unverified(format!("Only works if {name} exists, which can't be checked without root access"))
        }
        _ => {
            let preset = name
                .trim_start_matches("initramfs-")
                .trim_start_matches("arch-")
                .trim_end_matches(".img")
                .trim_end_matches(".efi")
                .trim_end_matches("-fallback");
            Unavailable(format!(
                "{name} doesn't exist. Add 'fallback' to PRESETS in /etc/mkinitcpio.d/{preset}.preset, \
                 then run sudo mkinitcpio -p {preset}"
            ))
        }
    }
}

/// A recovery entry based on `base`, named for use inside the Recovery
/// submenu (depth 2) or at the top level (depth 1).
pub fn recovery_entry(base: &Entry, kind: Kind, depth: usize) -> Entry {
    let mut body = Vec::new();
    let mut saw_cmdline = false;
    let uki = is_uki(base);
    for (_, opt) in base.options() {
        let value = if is_key(&opt.key, CMDLINE_KEYS) {
            saw_cmdline = true;
            recovery_cmdline(&opt.value, kind)
        } else if kind == Kind::Fallback && opt.key.eq_ignore_ascii_case("module_path") {
            fallback_module(&opt.value).unwrap_or_else(|| opt.value.clone())
        } else if kind == Kind::Fallback && uki && is_key(&opt.key, PATH_KEYS) {
            fallback_uki(opt.value.trim()).unwrap_or_else(|| opt.value.clone())
        } else if opt.key.eq_ignore_ascii_case("comment") {
            continue;
        } else {
            opt.value.clone()
        };
        body.push(Line::Opt(Opt::new(&opt.key, &value, "    ")));
    }
    if !saw_cmdline
        && let Some(extra) = kind.extra_arg() {
            body.push(Line::Opt(Opt::new("cmdline", extra, "    ")));
        }
    body.push(Line::Opt(Opt::new("comment", kind.description(), "    ")));
    let mut e = Entry::new(&format!("{}: {}", base.name, kind.suffix()), body);
    e.depth = depth;
    e
}

/// Memtest86+ on the boot partition, as an absolute path within it.
pub fn find_memtest(boot_root: &Path) -> Option<String> {
    const CANDIDATES: &[&str] = &[
        "memtest86+/memtest.efi",
        "memtest86+/memtest64.efi",
        "EFI/memtest86/memtest.efi",
        "EFI/memtest86+/memtest.efi",
        "memtest.efi",
    ];
    CANDIDATES.iter().find(|c| boot_root.join(c).is_file()).map(|c| format!("/{c}"))
}

pub fn memtest_entry(file: &str, depth: usize) -> Entry {
    let mut e = Entry::new(
        "Memory test (Memtest86+)",
        vec![
            Line::Opt(Opt::new("protocol", "efi", "    ")),
            Line::Opt(Opt::new("path", &format!("boot():{file}"), "    ")),
        ],
    );
    e.depth = depth;
    e
}

/// Whether an entry that boots the same thing already exists.
pub fn already_exists(cfg: &LimineConfig, entry: &Entry) -> bool {
    let sig = |e: &Entry| {
        let mut opts: Vec<(String, String)> = e
            .options()
            .map(|(_, o)| o)
            .filter(|o| !o.key.eq_ignore_ascii_case("comment"))
            .map(|o| (o.key.to_lowercase(), o.value.clone()))
            .collect();
        opts.sort();
        opts
    };
    let want = sig(entry);
    cfg.entries.iter().any(|e| sig(e) == want)
}

/// Add recovery entries to the config, skipping ones that already exist.
/// With `submenu`, they go in a top-level "Recovery" directory (reusing
/// one that's already there). Returns how many were added.
pub fn add_to_config(cfg: &mut LimineConfig, mut entries: Vec<Entry>, submenu: bool) -> usize {
    entries.retain(|e| !already_exists(cfg, e));
    let n = entries.len();
    if n == 0 {
        return 0;
    }
    if !submenu {
        cfg.insert_entries(cfg.entries.len(), entries);
        return n;
    }
    let existing = cfg.entries.iter().position(|e| e.depth == 1 && e.is_directory() && e.name == SUBMENU_NAME);
    match existing {
        Some(dir) => {
            let at = cfg.block_end(dir);
            cfg.insert_entries(at, entries);
        }
        None => {
            let mut all = vec![Entry::new(SUBMENU_NAME, vec![])];
            all.extend(entries);
            cfg.insert_entries(cfg.entries.len(), all);
        }
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONF: &str = "\
timeout: 5
default_entry: 2

/Arch Linux (linux-zen)
    protocol: linux
    path: boot():/vmlinuz-linux-zen
    cmdline: root=PARTUUID=2c3823ad-02 rw quiet splash
    module_path: boot():/amd-ucode.img
    module_path: boot():/initramfs-linux-zen.img

/Windows
    protocol: efi
    path: guid(572231d9-a1a6-4a91-9c1b-4f2cb18df324):/EFI/Microsoft/Boot/bootmgfw.efi
";

    #[test]
    fn cmdline_rewrites() {
        assert_eq!(
            recovery_cmdline("root=X rw quiet splash systemd.unit=graphical.target", Kind::Rescue),
            "root=X rw systemd.unit=rescue.target"
        );
        assert_eq!(recovery_cmdline("root=X init=/foo", Kind::InitShell), "root=X init=/bin/sh");
        assert_eq!(recovery_cmdline("root=X quiet", Kind::Fallback), "root=X");
    }

    #[test]
    fn fallback_module_names() {
        assert_eq!(fallback_module("boot():/initramfs-linux.img").as_deref(), Some("boot():/initramfs-linux-fallback.img"));
        assert_eq!(fallback_module("boot():/initramfs-linux-fallback.img"), None);
        assert_eq!(fallback_module("boot():/amd-ucode.img"), None);
    }

    #[test]
    fn rescue_entry() {
        let cfg = LimineConfig::parse(CONF);
        let e = recovery_entry(&cfg.entries[0], Kind::Rescue, 2);
        assert_eq!(e.name, "Arch Linux (linux-zen): rescue mode");
        assert_eq!(e.depth, 2);
        assert_eq!(e.get("cmdline"), Some("root=PARTUUID=2c3823ad-02 rw systemd.unit=rescue.target"));
        assert_eq!(e.get("path"), Some("boot():/vmlinuz-linux-zen"));
    }

    #[test]
    fn fallback_entry_swaps_only_the_initramfs() {
        let cfg = LimineConfig::parse(CONF);
        let e = recovery_entry(&cfg.entries[0], Kind::Fallback, 2);
        let modules: Vec<_> = e.options().filter(|(_, o)| o.key == "module_path").map(|(_, o)| o.value.as_str()).collect();
        assert_eq!(modules, ["boot():/amd-ucode.img", "boot():/initramfs-linux-zen-fallback.img"]);
    }

    #[test]
    fn fallback_unavailable_when_image_missing() {
        let cfg = LimineConfig::parse(CONF);
        let dir = std::env::temp_dir().join(format!("limine-recovery-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let check = |kind| availability(&cfg.entries[0], kind, Some(&dir), false);
        let Availability::Unavailable(reason) = check(Kind::Fallback) else { panic!("should be unavailable") };
        assert!(reason.contains("/etc/mkinitcpio.d/linux-zen.preset"), "{reason}");
        std::fs::write(dir.join("initramfs-linux-zen-fallback.img"), "").unwrap();
        assert_eq!(check(Kind::Fallback), Availability::Available);
        assert_eq!(check(Kind::Rescue), Availability::Available);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    const UKI: &str = "\
/Arch Linux (linux-zen)
    protocol: efi
    path: boot():/EFI/Linux/arch-linux-zen.efi
    cmdline: cryptdevice=PARTUUID=07f3:root root=/dev/mapper/root rw quiet

/Built-in command line
    protocol: efi
    path: boot():/EFI/Linux/arch-linux.efi

/Windows
    protocol: efi
    path: boot():/EFI/Microsoft/Boot/bootmgfw.efi
";

    #[test]
    fn finds_unified_kernel_images() {
        assert_eq!(linux_entries(&LimineConfig::parse(UKI)), [0, 1]);
        assert_eq!(linux_entries(&LimineConfig::parse(CONF)), [0]);
    }

    #[test]
    fn uki_entries() {
        let cfg = LimineConfig::parse(UKI);
        let rescue = recovery_entry(&cfg.entries[0], Kind::Rescue, 2);
        assert_eq!(rescue.get("protocol"), Some("efi"));
        assert_eq!(rescue.get("path"), Some("boot():/EFI/Linux/arch-linux-zen.efi"));
        assert_eq!(
            rescue.get("cmdline"),
            Some("cryptdevice=PARTUUID=07f3:root root=/dev/mapper/root rw systemd.unit=rescue.target")
        );
        let fallback = recovery_entry(&cfg.entries[0], Kind::Fallback, 2);
        assert_eq!(fallback.get("path"), Some("boot():/EFI/Linux/arch-linux-zen-fallback.efi"));
    }

    #[test]
    fn unreadable_boot_is_unverified() {
        use std::os::unix::fs::PermissionsExt;
        let cfg = LimineConfig::parse(UKI);
        let dir = std::env::temp_dir().join(format!("limine-hidden-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).unwrap();
        // Root can look inside anyway, so there's nothing to check then.
        if std::fs::read_dir(&dir).is_err() {
            assert!(boot_root(&dir.join("EFI/BOOT/limine.conf")).is_some());
            let a = availability(&cfg.entries[0], Kind::Fallback, Some(&dir), false);
            assert!(matches!(a, Availability::Unverified(_)), "{a:?}");
        }
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn uki_availability() {
        let cfg = LimineConfig::parse(UKI);
        let dir = std::env::temp_dir().join(format!("limine-uki-test-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("EFI/Linux")).unwrap();
        let check = |i: usize, kind, sb| availability(&cfg.entries[i], kind, Some(&dir), sb);
        let blocked = |a| matches!(a, Availability::Unavailable(_));

        assert_eq!(check(0, Kind::Rescue, false), Availability::Available);
        assert!(blocked(check(0, Kind::Rescue, true)));
        // Adding a cmdline would replace the built-in one.
        assert!(blocked(check(1, Kind::Rescue, false)));

        let Availability::Unavailable(reason) = check(0, Kind::Fallback, false) else { panic!("should be unavailable") };
        assert!(reason.contains("/etc/mkinitcpio.d/linux-zen.preset"), "{reason}");
        std::fs::write(dir.join("EFI/Linux/arch-linux-zen-fallback.efi"), "").unwrap();
        assert_eq!(check(0, Kind::Fallback, true), Availability::Available);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn adds_submenu_at_end_and_keeps_default() {
        let mut cfg = LimineConfig::parse(CONF);
        let base = cfg.entries[0].clone();
        let new = vec![recovery_entry(&base, Kind::Rescue, 2), recovery_entry(&base, Kind::Emergency, 2)];
        assert_eq!(add_to_config(&mut cfg, new, true), 2);
        let out = cfg.render();
        assert!(out.starts_with("timeout: 5\ndefault_entry: 2\n"), "{out}");
        assert!(out.contains("bootmgfw.efi\n\n/Recovery\n//Arch Linux (linux-zen): rescue mode\n"), "{out}");
        assert!(out.contains("initramfs-linux-zen.img\n    comment: Single-user"), "{out}");
        assert!(out.contains("\n\n//Arch Linux (linux-zen): emergency shell\n"), "{out}");
        assert!(!out.ends_with("\n\n"), "{out}");
        // The submenu parses back as a directory with two children.
        let back = LimineConfig::parse(&out);
        let names: Vec<_> = back.entries.iter().map(|e| (e.depth, e.name.as_str())).collect();
        assert_eq!(names[2..], [
            (1, "Recovery"),
            (2, "Arch Linux (linux-zen): rescue mode"),
            (2, "Arch Linux (linux-zen): emergency shell"),
        ]);
        assert!(back.entries[2].is_directory());
    }

    #[test]
    fn second_add_reuses_submenu_and_skips_duplicates() {
        let mut cfg = LimineConfig::parse(CONF);
        let base = cfg.entries[0].clone();
        add_to_config(&mut cfg, vec![recovery_entry(&base, Kind::Rescue, 2)], true);
        let again = vec![recovery_entry(&base, Kind::Rescue, 2), recovery_entry(&base, Kind::InitShell, 2)];
        assert_eq!(add_to_config(&mut cfg, again, true), 1);
        let dirs = cfg.entries.iter().filter(|e| e.name == SUBMENU_NAME).count();
        assert_eq!(dirs, 1);
        assert_eq!(cfg.entries.len(), 5);
        assert_eq!(cfg.entries[4].name, "Arch Linux (linux-zen): root shell");
    }

    #[test]
    fn top_level_when_no_submenu() {
        let mut cfg = LimineConfig::parse(CONF);
        let base = cfg.entries[0].clone();
        add_to_config(&mut cfg, vec![recovery_entry(&base, Kind::Emergency, 1)], false);
        assert!(cfg.render().contains("bootmgfw.efi\n\n/Arch Linux (linux-zen): emergency shell\n"));
    }

    #[test]
    fn memtest() {
        let e = memtest_entry("/memtest86+/memtest.efi", 2);
        assert_eq!(e.get("path"), Some("boot():/memtest86+/memtest.efi"));
        assert_eq!(e.depth, 2);
    }
}
