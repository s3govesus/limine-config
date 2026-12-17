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

/// Indices of entries that boot a Linux kernel.
pub fn linux_entries(cfg: &LimineConfig) -> Vec<usize> {
    (0..cfg.entries.len())
        .filter(|&i| cfg.entries[i].get("protocol").is_some_and(|p| p.eq_ignore_ascii_case("linux")))
        .collect()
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

/// Where a `boot():/…` path lives on this machine, given the boot
/// partition's mountpoint. Other path kinds aren't resolved.
pub fn resolve_boot_path(boot_root: &Path, limine_path: &str) -> Option<PathBuf> {
    let file = limine_path.trim().strip_prefix("boot():")?;
    Some(boot_root.join(file.trim_start_matches('/')))
}

/// The mountpoint of the filesystem that holds the config (Limine's boot()).
pub fn boot_root(config_path: &Path) -> Option<PathBuf> {
    let out = Command::new("findmnt").args(["-no", "TARGET", "-T"]).arg(config_path).output().ok()?;
    let target = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !target.is_empty()).then(|| PathBuf::from(target))
}

/// Why a recovery entry can't be made from this base entry, if it can't.
pub fn unavailable_reason(base: &Entry, kind: Kind, boot_root: Option<&Path>) -> Option<String> {
    if kind != Kind::Fallback {
        return None;
    }
    let initramfs = base.options().map(|(_, o)| o).find(|o| {
        o.key.eq_ignore_ascii_case("module_path") && fallback_module(&o.value).is_some()
    });
    let Some(initramfs) = initramfs else {
        return Some("This entry has no mkinitcpio initramfs".into());
    };
    let fallback = fallback_module(&initramfs.value).expect("checked above");
    let on_disk = boot_root.and_then(|root| resolve_boot_path(root, &fallback));
    match on_disk {
        Some(p) if p.is_file() => None,
        Some(p) => {
            let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let preset = name.trim_start_matches("initramfs-").trim_end_matches("-fallback.img").to_string();
            Some(format!(
                "{name} doesn't exist. Add 'fallback' to PRESETS in /etc/mkinitcpio.d/{preset}.preset, \
                 then run sudo mkinitcpio -p {preset}"
            ))
        }
        None => None, // can't check (not a boot() path): trust it
    }
}

/// A recovery entry based on `base`, named for use inside the Recovery
/// submenu (depth 2) or at the top level (depth 1).
pub fn recovery_entry(base: &Entry, kind: Kind, depth: usize) -> Entry {
    let mut body = Vec::new();
    let mut saw_cmdline = false;
    for (_, opt) in base.options() {
        let value = if opt.key.eq_ignore_ascii_case("cmdline") {
            saw_cmdline = true;
            recovery_cmdline(&opt.value, kind)
        } else if kind == Kind::Fallback && opt.key.eq_ignore_ascii_case("module_path") {
            fallback_module(&opt.value).unwrap_or_else(|| opt.value.clone())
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
        let reason = unavailable_reason(&cfg.entries[0], Kind::Fallback, Some(&dir)).unwrap();
        assert!(reason.contains("/etc/mkinitcpio.d/linux-zen.preset"), "{reason}");
        std::fs::write(dir.join("initramfs-linux-zen-fallback.img"), "").unwrap();
        assert_eq!(unavailable_reason(&cfg.entries[0], Kind::Fallback, Some(&dir)), None);
        assert_eq!(unavailable_reason(&cfg.entries[0], Kind::Rescue, Some(&dir)), None);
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
